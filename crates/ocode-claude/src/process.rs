//! One `claude` child process: line-based pipes, a stderr tail and process-group cleanup.

use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ocode_core::{OcodeError, Result};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const STDERR_TAIL: usize = 4096;
const TERM_GRACE: Duration = Duration::from_millis(500);

/// Credentials that would make the CLI bill an API account instead of the plan.
const REMOVED_ENV: [&str; 2] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

pub(crate) fn command(bin: &str) -> Command {
    let mut command = Command::new(bin);
    for key in REMOVED_ENV {
        command.env_remove(key);
    }
    command
}

pub(crate) fn spawn_error(bin: &str, error: std::io::Error) -> OcodeError {
    if error.kind() == std::io::ErrorKind::NotFound {
        OcodeError::NotFound(format!(
            "`{bin}` is not installed; install Claude Code and run `claude auth login`"
        ))
    } else {
        OcodeError::Llm(format!("failed to start `{bin}`: {error}"))
    }
}

pub(crate) struct Process {
    child: Child,
    stdin: Option<mpsc::UnboundedSender<String>>,
    lines: mpsc::UnboundedReceiver<String>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_task: JoinHandle<()>,
}

pub(crate) enum Output {
    Line(String),
    /// The process is gone or closed its stdout.
    Closed,
}

impl Process {
    pub(crate) fn spawn(mut command: Command, bin: &str) -> Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(|error| spawn_error(bin, error))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(OcodeError::Internal("claude pipes are missing".into()));
        };
        let (stdin_tx, stdin_rx) = mpsc::unbounded_channel();
        let (lines_tx, lines_rx) = mpsc::unbounded_channel();
        let tail = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn(write_lines(stdin, stdin_rx));
        tokio::spawn(read_lines(stdout, lines_tx));
        let stderr_task = tokio::spawn(keep_tail(stderr, Arc::clone(&tail)));
        Ok(Self {
            child,
            stdin: Some(stdin_tx),
            lines: lines_rx,
            stderr: tail,
            stderr_task,
        })
    }

    /// Queues one message. A dead process is reported by [`Process::recv`], not here.
    pub(crate) fn send(&self, message: &Value) {
        if let Some(stdin) = &self.stdin {
            let _ = stdin.send(format!("{message}\n"));
        }
    }

    /// Cancel safe.
    pub(crate) async fn recv(&mut self) -> Output {
        let exited = tokio::select! {
            biased;
            line = self.lines.recv() => return line.map_or(Output::Closed, Output::Line),
            status = self.child.wait(), if self.child.id().is_some() => status.is_ok(),
        };
        // A leftover grandchild may hold stdout open after the CLI died.
        if exited {
            match tokio::time::timeout(TERM_GRACE, self.lines.recv()).await {
                Ok(Some(line)) => return Output::Line(line),
                _ => return Output::Closed,
            }
        }
        Output::Closed
    }

    pub(crate) fn try_recv(&mut self) -> Option<String> {
        self.lines.try_recv().ok()
    }

    /// Exit status and stderr tail of a process that closed its output.
    pub(crate) async fn crash_report(mut self) -> String {
        let status = tokio::time::timeout(TERM_GRACE, self.child.wait()).await;
        let _ = tokio::time::timeout(TERM_GRACE, &mut self.stderr_task).await;
        let status = match status {
            Ok(Ok(status)) => status.to_string(),
            _ => "output closed".into(),
        };
        let tail = self
            .stderr
            .lock()
            .map(|tail| String::from_utf8_lossy(&tail).into_owned())
            .unwrap_or_default();
        match redact(tail.trim()) {
            tail if tail.is_empty() => status,
            tail => format!("{status}: {tail}"),
        }
    }

    /// Closes stdin so the CLI can finish writing its session, then kills what is left.
    pub(crate) async fn shutdown(mut self, grace: Duration) {
        self.stdin = None;
        let _ = tokio::time::timeout(grace, self.child.wait()).await;
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let Some(pid) = self.child.id() else {
            // Already reaped: only descendants can still be in the group.
            return;
        };
        // SIGTERM first: the CLI stops the shells its tools started.
        signal_tree(pid, Signal::Terminate);
        let started = Instant::now();
        while matches!(self.child.try_wait(), Ok(None)) && started.elapsed() < TERM_GRACE {
            std::thread::sleep(Duration::from_millis(10));
        }
        signal_tree(pid, Signal::Kill);
    }
}

#[derive(Clone, Copy)]
enum Signal {
    Terminate,
    Kill,
}

#[cfg(unix)]
fn signal_tree(pid: u32, signal: Signal) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let Ok(group) = i32::try_from(pid) else {
        return;
    };
    let number = match signal {
        Signal::Terminate => 15,
        Signal::Kill => 9,
    };
    // SAFETY: kill takes plain integers and does not dereference pointers.
    unsafe {
        kill(-group, number);
    }
}

#[cfg(windows)]
fn signal_tree(pid: u32, signal: Signal) {
    if matches!(signal, Signal::Terminate) {
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(any(unix, windows)))]
fn signal_tree(_pid: u32, _signal: Signal) {}

async fn write_lines(mut stdin: ChildStdin, mut lines: mpsc::UnboundedReceiver<String>) {
    while let Some(line) = lines.recv().await {
        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            break;
        }
    }
}

async fn read_lines(stdout: ChildStdout, lines: mpsc::UnboundedSender<String>) {
    let mut reader = BufReader::new(stdout);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if lines
                    .send(String::from_utf8_lossy(&buffer).into_owned())
                    .is_err()
                {
                    break;
                }
            }
        }
    }
}

async fn keep_tail(mut stderr: ChildStderr, tail: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0u8; 1024];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let Ok(mut tail) = tail.lock() else { break };
                tail.extend_from_slice(&chunk[..read]);
                let excess = tail.len().saturating_sub(STDERR_TAIL);
                tail.drain(..excess);
            }
        }
    }
}

/// Keeps anything that looks like a token or an address out of error messages.
pub(crate) fn redact(text: &str) -> String {
    text.split_inclusive(char::is_whitespace)
        .map(|word| {
            let bare = word.trim_end();
            let secret = bare.contains("sk-ant-")
                || bare.contains("Bearer")
                || (bare.contains('@') && bare.contains('.'));
            if secret {
                format!("[redacted]{}", &word[bare.len()..])
            } else {
                word.to_string()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_keeps_the_message_and_drops_secrets() {
        assert_eq!(
            redact("token sk-ant-abc123 for a@b.example failed\nretry"),
            "token [redacted] for [redacted] failed\nretry"
        );
    }

    #[test]
    fn api_credentials_are_removed_from_the_child_environment() {
        let command = command("claude");
        let removed: Vec<_> = command
            .as_std()
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .filter_map(|(key, _)| key.to_str())
            .collect();
        for key in REMOVED_ENV {
            assert!(removed.contains(&key), "{key}");
        }
    }
}
