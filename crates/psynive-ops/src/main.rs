//! Runs persona management commands with terminal I/O and cancellation.

use psynive_core::Cancel;
use std::{
    env,
    io::{self, Write},
    process::ExitCode,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> psynive_ops::Result<()> {
    let args = env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .map_err(|_| "Command arguments must be valid UTF-8.")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let cancel = Cancel::new();
    #[cfg(unix)]
    if matches!(args.first().map(String::as_str), Some("learn" | "reset")) {
        install_sigint(cancel.clone())?;
    }
    psynive_ops::execute_cli(args.into_iter(), &cancel)
}

#[cfg(unix)]
fn install_sigint(cancel: Cancel) -> io::Result<()> {
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        thread,
        time::Duration,
    };

    static INTERRUPTED: AtomicBool = AtomicBool::new(false);

    extern "C" fn interrupt(_: libc::c_int) {
        INTERRUPTED.store(true, Ordering::Relaxed);
    }

    // SAFETY: The handler has the SIGINT ABI, lives for the process lifetime
    // and only stores to a lock-free atomic. Cancel runs on a normal thread.
    let previous =
        unsafe { libc::signal(libc::SIGINT, interrupt as *const () as libc::sighandler_t) };
    if previous == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    if previous == libc::SIG_IGN {
        // SAFETY: SIG_IGN is the inherited disposition for SIGINT.
        if unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
        return Ok(());
    }
    thread::Builder::new().spawn(move || {
        while !INTERRUPTED.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(25));
        }
        // SAFETY: SIG_DFL is valid for SIGINT and lets a second Ctrl-C terminate the process.
        let restored = unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
        let error = (restored == libc::SIG_ERR).then(io::Error::last_os_error);
        cancel.cancel();
        if let Some(error) = error {
            let _ = writeln!(io::stderr(), "Cannot restore SIGINT handling. {error}");
        }
    })?;
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn second_sigint_terminates_after_cancellation() {
    use std::{
        os::unix::process::ExitStatusExt,
        process::Command,
        time::{Duration, Instant},
    };
    const CHILD: &str = "PSYNIVE_TEST_SIGINT_CHILD";
    if env::var_os(CHILD).is_none() {
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "second_sigint_terminates_after_cancellation",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert_eq!(output.status.signal(), Some(libc::SIGINT), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("cancelled"));
        return;
    }
    // SAFETY: Only this isolated test process changes its own SIGINT disposition.
    let previous = unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
    assert_ne!(previous, libc::SIG_ERR);
    let cancel = Cancel::new();
    install_sigint(cancel.clone()).unwrap();
    // SAFETY: raise sends a valid signal to the current thread.
    assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
    let start = Instant::now();
    while !cancel.is_cancelled() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    }
    eprintln!("cancelled");
    // SAFETY: The default action terminates this child only.
    unsafe { libc::raise(libc::SIGINT) };
    panic!("second SIGINT was ignored");
}
