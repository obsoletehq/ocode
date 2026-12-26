//! Newline-delimited JSON-RPC with a child process.

use std::collections::{HashMap, VecDeque};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ocode_config::McpServerConfig;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::process::{ProcessTree, isolate};
use crate::protocol::{self, RpcError};
use crate::secrets::Secrets;
use crate::transport::{Failure, Inbound, lock};

const STDERR_TAIL: usize = 2048;
const GRACE: Duration = Duration::from_millis(1000);

/// Variables a server needs to run at all. Everything else, API keys included, is left out.
const INHERITED: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TZ",
    "TMPDIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "SystemRoot",
    "SystemDrive",
    "ComSpec",
    "PATHEXT",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "TEMP",
    "TMP",
];

type Reply = std::result::Result<Value, Failure>;

#[derive(Default)]
struct Pending {
    waiting: HashMap<u64, oneshot::Sender<Reply>>,
    /// Set once the server is gone; later requests fail with it.
    lost: Option<String>,
}

struct Shared {
    pending: Mutex<Pending>,
    outgoing: mpsc::UnboundedSender<Value>,
    inbound: Arc<Inbound>,
}

impl Shared {
    fn send(&self, message: Value) {
        // A closed channel means the server is gone, which the pending entry reports.
        let _ = self.outgoing.send(message);
    }

    fn fail_all(&self, failure: &Failure) {
        for (_, sender) in lock(&self.pending).waiting.drain() {
            let _ = sender.send(Err(failure.clone()));
        }
    }

    fn dispatch(&self, message: Value) {
        if let Some(method) = message["method"].as_str() {
            match message.get("id") {
                Some(id) => self.send(protocol::reply(id, method)),
                None => self.inbound.notification(method, &message["params"]),
            }
            return;
        }
        let Some(id) = message["id"].as_u64() else {
            return;
        };
        let Some(sender) = lock(&self.pending).waiting.remove(&id) else {
            return;
        };
        let reply = match message.get("error") {
            Some(error) => Err(Failure::Rpc(RpcError::from_value(error))),
            None => Ok(message["result"].clone()),
        };
        let _ = sender.send(reply);
    }
}

pub(crate) struct StdioTransport {
    shared: Arc<Shared>,
    next_id: AtomicU64,
    /// Cancelled to ask the server to stop.
    closing: CancellationToken,
    /// Cancelled once the server is gone.
    closed: CancellationToken,
}

/// Removes a request nobody waits for any more and tells the server to stop working on it.
struct Abandon<'a> {
    shared: &'a Shared,
    id: u64,
    notify: bool,
}

impl Drop for Abandon<'_> {
    fn drop(&mut self) {
        let unanswered = lock(&self.shared.pending)
            .waiting
            .remove(&self.id)
            .is_some();
        if unanswered && self.notify {
            self.shared.send(protocol::notification(
                "notifications/cancelled",
                json!({"requestId": self.id, "reason": "the client stopped waiting"}),
            ));
        }
    }
}

impl StdioTransport {
    pub fn spawn(
        config: &McpServerConfig,
        program: &str,
        secrets: &mut Secrets,
        inbound: Arc<Inbound>,
        max_message: usize,
    ) -> std::result::Result<Self, String> {
        let env = secrets.expand(&config.env, |name| std::env::var(name).ok())?;
        let mut command = Command::new(program);
        command
            .args(&config.args)
            .env_clear()
            .envs(
                INHERITED
                    .iter()
                    .filter_map(|key| Some((*key, std::env::var_os(key)?))),
            )
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        isolate(&mut command);
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot start {program}: {error}"))?;
        let tree = ProcessTree::attach(&child);
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(format!("cannot open the pipes of {program}"));
        };

        let (outgoing, mut queue) = mpsc::unbounded_channel::<Value>();
        let shared = Arc::new(Shared {
            pending: Mutex::default(),
            outgoing,
            inbound,
        });
        let closing = CancellationToken::new();
        let closed = CancellationToken::new();

        let stop_writing = closing.clone();
        tokio::spawn(async move {
            loop {
                let message = tokio::select! {
                    biased;
                    message = queue.recv() => message,
                    () = stop_writing.cancelled() => None,
                };
                let Some(message) = message else { break };
                let line = format!("{message}\n");
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
            // Dropping stdin is how a stdio server is told to exit.
        });

        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_task = tokio::spawn(collect_tail(stderr, Arc::clone(&tail)));
        let reader = tokio::spawn(read_messages(stdout, Arc::clone(&shared), max_message));

        let supervisor = Supervisor {
            child,
            tree,
            shared: Arc::clone(&shared),
            closing: closing.clone(),
            closed: closed.clone(),
            secrets: secrets.clone(),
        };
        tokio::spawn(supervisor.run(reader, stderr_task, tail));

        Ok(Self {
            shared,
            next_id: AtomicU64::new(1),
            closing,
            closed,
        })
    }

    pub fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub async fn request(
        &self,
        id: u64,
        method: &str,
        params: Value,
    ) -> std::result::Result<Value, Failure> {
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = lock(&self.shared.pending);
            if let Some(reason) = &pending.lost {
                return Err(Failure::Lost(reason.clone()));
            }
            pending.waiting.insert(id, sender);
        }
        let _abandon = Abandon {
            shared: &self.shared,
            id,
            // The handshake must not be cancelled.
            notify: method != "initialize" && method != "server/discover",
        };
        self.shared.send(protocol::request(id, method, params));
        receiver
            .await
            .unwrap_or_else(|_| Err(Failure::Lost("the server is gone".into())))
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.shared.send(protocol::notification(method, params));
    }

    /// A request whose answer nobody awaits.
    pub fn notify_request(&self, id: u64, method: &str, params: Value) {
        self.shared.send(protocol::request(id, method, params));
    }

    pub async fn closed(&self) {
        self.closed.cancelled().await;
    }

    pub fn lost_reason(&self) -> Option<String> {
        lock(&self.shared.pending).lost.clone()
    }

    pub async fn close(&self) {
        self.closing.cancel();
        self.closed.cancelled().await;
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.closing.cancel();
    }
}

struct Supervisor {
    child: Child,
    tree: ProcessTree,
    shared: Arc<Shared>,
    closing: CancellationToken,
    closed: CancellationToken,
    secrets: Secrets,
}

impl Supervisor {
    async fn run(
        mut self,
        mut reader: tokio::task::JoinHandle<()>,
        mut stderr: tokio::task::JoinHandle<()>,
        tail: Arc<Mutex<VecDeque<u8>>>,
    ) {
        let status = tokio::select! {
            status = self.child.wait() => status.ok(),
            // A server that closed stdout can no longer answer.
            _ = &mut reader => self.stop().await,
            () = self.closing.cancelled() => self.stop().await,
        };
        // Whatever the server started must not outlive it.
        self.tree.kill();
        // Let the last answers and error lines arrive.
        if !reader.is_finished() {
            let _ = tokio::time::timeout(Duration::from_millis(200), &mut reader).await;
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), &mut stderr).await;
        reader.abort();
        stderr.abort();

        let reason = self.describe(status, &tail);
        lock(&self.shared.pending).lost = Some(reason.clone());
        self.shared.fail_all(&Failure::Lost(reason));
        self.closing.cancel();
        self.closed.cancel();
    }

    /// Waits for a voluntary exit, then asks, then forces.
    async fn stop(&mut self) -> Option<ExitStatus> {
        self.closing.cancel();
        if let Ok(status) = tokio::time::timeout(GRACE, self.child.wait()).await {
            return status.ok();
        }
        self.tree.terminate();
        if let Ok(status) = tokio::time::timeout(GRACE, self.child.wait()).await {
            return status.ok();
        }
        self.tree.kill();
        let _ = self.child.start_kill();
        self.child.wait().await.ok()
    }

    fn describe(&self, status: Option<ExitStatus>, tail: &Mutex<VecDeque<u8>>) -> String {
        let status = status.map_or_else(|| "unknown status".into(), |status| status.to_string());
        let bytes: Vec<u8> = lock(tail).iter().copied().collect();
        let stderr = self.secrets.redact(&String::from_utf8_lossy(&bytes));
        match stderr.trim() {
            "" => format!("server exited ({status})"),
            text => format!("server exited ({status}): {text}"),
        }
    }
}

async fn collect_tail(mut stderr: ChildStderr, tail: Arc<Mutex<VecDeque<u8>>>) {
    let mut chunk = [0u8; 1024];
    while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
        let mut tail = lock(&tail);
        tail.extend(&chunk[..read]);
        let excess = tail.len().saturating_sub(STDERR_TAIL);
        tail.drain(..excess);
    }
}

enum Line {
    Complete,
    TooLong,
    End,
}

/// Reads one line, discarding the rest of one that exceeds `limit` without buffering it.
async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<Line> {
    line.clear();
    let mut too_long = false;
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            return Ok(Line::End);
        }
        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let part = &buffer[..newline.unwrap_or(buffer.len())];
        if !too_long && line.len() + part.len() <= limit {
            line.extend_from_slice(part);
        } else {
            too_long = true;
            line.clear();
        }
        let consumed = newline.map_or(buffer.len(), |index| index + 1);
        reader.consume(consumed);
        if newline.is_some() {
            return Ok(if too_long {
                Line::TooLong
            } else {
                Line::Complete
            });
        }
    }
}

async fn read_messages(stdout: ChildStdout, shared: Arc<Shared>, limit: usize) {
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        match read_line(&mut reader, &mut line, limit).await {
            // Anything that is not JSON is a stray log line.
            Ok(Line::Complete) => {
                if let Ok(message) = serde_json::from_slice::<Value>(&line) {
                    shared.dispatch(message);
                }
            }
            // Which request it answered cannot be known, so none may keep waiting.
            Ok(Line::TooLong) => shared.fail_all(&Failure::Other(format!(
                "the server sent a message larger than {limit} bytes"
            ))),
            Ok(Line::End) | Err(_) => return,
        }
    }
}
