use psynive_core::Cancel;
use std::{
    env,
    io::{self, IsTerminal, Write},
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
    let stdin = io::stdin();
    let interactive = stdin.is_terminal() && io::stdout().is_terminal();
    psynive_ops::execute_with_io(
        args.into_iter(),
        &mut io::stdout(),
        &mut io::stderr(),
        None,
        &cancel,
        &mut stdin.lock(),
        interactive,
    )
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
        cancel.cancel();
        // SAFETY: SIG_DFL is valid for SIGINT and lets a second Ctrl-C terminate the process.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
    })?;
    Ok(())
}
