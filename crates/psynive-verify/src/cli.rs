use crate::Credentials;
use psynive_core::{ApiError, ApiErrorKind};
use serde_json::Value;
use std::{
    fmt::Write,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

pub const TIMEOUT: Duration = Duration::from_secs(600);

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(provider: &str) -> io::Result<Self> {
        let id = crate::measure::run_id(provider).map_err(|e| io::Error::other(e.to_string()))?;
        let root = std::env::temp_dir().join(format!("psynive-{id}"));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&root)?;
        Ok(Self(root))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn execute(
    mut command: Command,
    root: &Path,
    input: &str,
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    // Files keep large prompts and event streams from blocking the timeout check.
    let stdin = root.join("stdin");
    let stdout = root.join("stdout");
    fs::write(&stdin, input)?;
    let mut child = command
        .stdin(File::open(stdin)?)
        .stdout(File::create(&stdout)?)
        .stderr(File::create(root.join("stderr"))?)
        .spawn()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return fs::read(stdout),
            Ok(Some(status)) => return Err(io::Error::other(status.to_string())),
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(50)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(result
                    .err()
                    .unwrap_or_else(|| io::ErrorKind::TimedOut.into()));
            }
        }
    }
}

pub fn transport_error(program: &str, error: io::Error) -> ApiError {
    eprintln!("Failed to run {program}. {error}");
    ApiError::new(if error.kind() == io::ErrorKind::TimedOut {
        ApiErrorKind::Timeout
    } else {
        ApiErrorKind::Connection
    })
}

pub fn transcript(mut text: String, messages: &[Value]) -> Option<String> {
    for message in messages {
        if message.as_object()?.len() != 2 {
            return None;
        }
        let role = message["role"].as_str()?;
        let content = message["content"].as_str()?;
        writeln!(text, "<message role=\"{role}\">\n{content}\n</message>").unwrap();
    }
    text.push_str("</messages>");
    Some(text)
}

pub fn print_tail(label: &str, text: &str, credentials: &Credentials) {
    let safe = credentials.redact(text);
    let tail = safe.char_indices().rev().nth(499).map_or(0, |(i, _)| i);
    eprintln!("Tail of {label}: {}", &safe[tail..]);
}

pub fn print_stderr(program: &str, root: &Path, credentials: &Credentials) {
    if let Ok(bytes) = fs::read(root.join("stderr")) {
        print_tail(
            &format!("{program} stderr"),
            &String::from_utf8_lossy(&bytes),
            credentials,
        );
    }
}
