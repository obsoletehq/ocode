//! A scripted OpenAI-compatible server and an isolated ocode home for tests of the binary.
// Each test binary uses its own part of this.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

pub struct Reply {
    body: String,
    delay: Duration,
}

impl Reply {
    fn of(delta: Value, finish: &str) -> Self {
        let chunk = |delta: &Value, finish: Value| {
            json!({"id": "c", "object": "chat.completion.chunk", "created": 0, "model": "m",
                   "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
        };
        let usage = json!({"id": "c", "object": "chat.completion.chunk", "created": 0,
            "model": "m", "choices": [],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}});
        Self {
            body: format!(
                "data: {}\n\ndata: {}\n\ndata: {usage}\n\ndata: [DONE]\n\n",
                chunk(&delta, Value::Null),
                chunk(&json!({}), json!(finish)),
            ),
            delay: Duration::ZERO,
        }
    }

    pub fn text(text: &str) -> Self {
        Self::of(json!({"role": "assistant", "content": text}), "stop")
    }

    pub fn thinking(thought: &str, text: &str) -> Self {
        Self::of(
            json!({"role": "assistant", "reasoning_content": thought, "content": text}),
            "stop",
        )
    }

    pub fn tool(name: &str, arguments: Value) -> Self {
        Self::of(
            json!({"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1",
                "type": "function",
                "function": {"name": name, "arguments": arguments.to_string()}}]}),
            "tool_calls",
        )
    }

    pub fn after(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

/// A project and an `OCODE_HOME` of their own, pointed at a mock model.
pub struct Sandbox {
    pub dir: tempfile::TempDir,
    pub requests: Arc<Mutex<Vec<Value>>>,
}

impl Sandbox {
    /// `script` gets the request body, so it can answer by what the model was sent.
    pub fn new(script: impl Fn(&Value) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let recorded = requests.clone();
        let script = Arc::new(script);
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let (script, recorded) = (script.clone(), recorded.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(socket);
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let lower = line.to_ascii_lowercase();
                        if let Some(value) = lower.strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap_or(0);
                        }
                        if line == "\r\n" {
                            break;
                        }
                    }
                    let mut body = vec![0; length];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    recorded.lock().unwrap().push(request.clone());
                    let reply = script(&request);
                    std::thread::sleep(reply.delay);
                    let _ = write!(
                        reader.get_mut(),
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        reply.body.len(),
                        reply.body
                    );
                });
            }
        });
        let sandbox = Self {
            dir: tempfile::tempdir().unwrap(),
            requests,
        };
        std::fs::create_dir_all(sandbox.home()).unwrap();
        std::fs::create_dir_all(sandbox.project()).unwrap();
        std::fs::write(
            sandbox.home().join("config.toml"),
            format!(
                r#"
[providers.mock]
base_url = "http://{address}/v1"
api_key_env = "OCODE_TEST_API_KEY"
reasoning_field = "reasoning_content"
stream_include_usage = true

[roles.worker]
provider = "mock"
model = "worker-model"

[runtime]
sessions_db = "{db}"

[taste]
global_db = "{taste}"
"#,
                db = sandbox.home().join("sessions.db").display(),
                taste = sandbox.home().join("taste.db").display(),
            ),
        )
        .unwrap();
        sandbox
    }

    pub fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    pub fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ocode"));
        command
            .arg("--project")
            .arg(self.project())
            .args(args)
            .env("OCODE_HOME", self.home())
            .env("OCODE_TEST_API_KEY", "test-key")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
}

/// The last user or tool message of a request.
pub fn last_message(request: &Value) -> String {
    request["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .map(Value::to_string)
        .unwrap_or_default()
}
