//! End-to-end evals: direct Q&A, targeted patch, parallel subagents, PR cycle, cancel, and serve protocol.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ocode_config::Config;
use ocode_core::{PrDecision, TaskStatus, WorkflowMode};
use ocode_protocol::Event;
use ocode_runtime::{RecordingSink, StartTask, TaskManager};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

type Responder = dyn Fn(&Value, &mut HashMap<String, usize>) -> Reply + Send + Sync;

struct Reply {
    content_type: &'static str,
    body: String,
    delay: Option<Duration>,
}

impl Reply {
    fn sse(body: String) -> Self {
        Self {
            content_type: "text/event-stream",
            body,
            delay: None,
        }
    }

    fn json(body: String) -> Self {
        Self {
            content_type: "application/json",
            body,
            delay: None,
        }
    }

    fn delayed(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }
}

struct MockServer {
    base_url: String,
    _requests: Arc<Mutex<Vec<Value>>>,
}

impl MockServer {
    async fn start(
        responder: impl Fn(&Value, &mut HashMap<String, usize>) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let requests_for_loop = requests.clone();
        let responder: Arc<Responder> = Arc::new(responder);
        let counts = Arc::new(Mutex::new(HashMap::new()));
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let responder = responder.clone();
                let counts = counts.clone();
                let requests = requests_for_loop.clone();
                tokio::spawn(async move {
                    let Some(body) = read_http_body(&mut socket).await else {
                        return;
                    };
                    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    if let Ok(mut recorded) = requests.lock() {
                        recorded.push(request.clone());
                    }
                    let reply = {
                        let mut counts = counts.lock().unwrap();
                        responder(&request, &mut counts)
                    };
                    if let Some(delay) = reply.delay {
                        tokio::time::sleep(delay).await;
                    }
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        reply.content_type,
                        reply.body.len(),
                        reply.body
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self {
            base_url: format!("http://{addr}/v1"),
            _requests: requests,
        }
    }
}

async fn read_http_body(socket: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position;
        }
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_ascii_lowercase();
    let content_length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let end = (body_start + content_length).min(buffer.len());
    Some(buffer[body_start..end].to_vec())
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn sse_text(text: &str) -> String {
    let chunk = json!({
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "mock",
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": text}, "finish_reason": null}]
    });
    let stop = json!({
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "mock",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
    });
    sse_body(&[&chunk, &stop])
}

fn sse_tool_calls(calls: &[(&str, &str, Value)]) -> String {
    let tool_calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(index, (id, name, args))| {
            json!({
                "index": index,
                "id": id,
                "type": "function",
                "function": {"name": name, "arguments": args.to_string()}
            })
        })
        .collect();
    let chunk = json!({
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "mock",
        "choices": [{"index": 0, "delta": {"role": "assistant", "tool_calls": tool_calls}, "finish_reason": null}]
    });
    let stop = json!({
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "mock",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
    });
    sse_body(&[&chunk, &stop])
}

fn sse_body(chunks: &[&Value]) -> String {
    let mut out = String::new();
    for chunk in chunks {
        out.push_str(&format!("data: {chunk}\n\n"));
    }
    let usage = json!({
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "mock",
        "choices": [],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    });
    out.push_str(&format!("data: {usage}\n\n"));
    out.push_str("data: [DONE]\n\n");
    out
}

fn json_completion(content: &str) -> String {
    json!({
        "id": "r1",
        "object": "chat.completion",
        "created": 0,
        "model": "reviewer-model",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })
    .to_string()
}

fn project_toml(base_url: &str, gh_cli: &str) -> String {
    format!(
        r#"
[providers.mock]
dialect = "openai"
base_url = "{base_url}"
api_key_env = "OCODE_TEST_API_KEY"
max_tokens_field = "max_tokens"
supports_temperature = true
stream_include_usage = true

[providers.mock.pricing]
input_per_1m_usd = 1.0
output_per_1m_usd = 1.0

[roles.worker]
provider = "mock"
model = "worker-model"
context_window = 100000
max_tokens = 512

[roles.subagent]
provider = "mock"
model = "subagent-model"
context_window = 100000
max_tokens = 512

[roles.reviewer]
provider = "mock"
model = "reviewer-model"
context_window = 100000
max_tokens = 512

[github]
cli = "{gh_cli}"
default_base = "main"

[runtime]
sessions_db = ".ocode/sessions.db"

[taste]
global_db = ".ocode/taste-global.db"
"#
    )
}

fn build_config(base_url: &str, gh_cli: &str) -> Arc<Config> {
    Arc::new(Config::from_toml_str("", &project_toml(base_url, gh_cli)).unwrap())
}

fn test_key() {
    // SAFETY: the value is constant for every test in this binary.
    unsafe {
        std::env::set_var("OCODE_TEST_API_KEY", "test-key");
    }
}

fn first_file_write_script(
    worker_calls: usize,
) -> impl Fn(&Value, &mut HashMap<String, usize>) -> Reply {
    move |request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        match model {
            "worker-model" => {
                let count = counts.entry("worker-model".to_owned()).or_insert(0);
                *count += 1;
                if *count == 1 {
                    Reply::sse(sse_tool_calls(&[(
                        "call_1",
                        "write_file",
                        json!({"path": "hello.txt", "content": "hello world"}),
                    )]))
                } else {
                    Reply::sse(sse_text("done"))
                }
            }
            "reviewer-model" => Reply::json(json_completion(
                r#"{"verdict":"PASS","verified":["file written"],"issues":[],"nuances":[]}"#,
            )),
            _ => {
                let _ = worker_calls;
                Reply::sse(sse_text("ok"))
            }
        }
    }
}

#[tokio::test]
async fn eval_direct_answer_without_edits() {
    test_key();
    let mock = MockServer::start(|_, _| Reply::sse(sse_text("The answer is 42."))).await;
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(RecordingSink::new());
    let manager = TaskManager::new(
        build_config(&mock.base_url, "gh"),
        dir.path().to_path_buf(),
        sink.clone(),
    )
    .unwrap();
    let task_id = manager
        .start(StartTask {
            task_id: None,
            prompt: "What is the answer?".into(),
            mode: Some(WorkflowMode::Direct),
            cwd: None,
            agent: None,
        })
        .unwrap();
    let status = manager.wait(&task_id).await.unwrap();
    assert_eq!(status, TaskStatus::Completed);
    assert!(
        sink.events()
            .iter()
            .any(|event| matches!(event, Event::TaskCompleted { .. }))
    );
    assert!(!dir.path().join("hello.txt").exists());
}

#[tokio::test]
async fn eval_targeted_patch_creates_file() {
    test_key();
    let mock = MockServer::start(first_file_write_script(2)).await;
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(RecordingSink::new());
    let manager = TaskManager::new(
        build_config(&mock.base_url, "gh"),
        dir.path().to_path_buf(),
        sink.clone(),
    )
    .unwrap();
    let task_id = manager
        .start(StartTask {
            task_id: None,
            prompt: "Create hello.txt".into(),
            mode: Some(WorkflowMode::Direct),
            cwd: None,
            agent: None,
        })
        .unwrap();
    let status = manager.wait(&task_id).await.unwrap();
    assert_eq!(status, TaskStatus::Completed);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
        "hello world"
    );
}

#[tokio::test]
async fn eval_parallel_subagents_both_write_files() {
    test_key();
    let mock = MockServer::start(|request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        match model {
            "worker-model" => {
                let count = counts.entry("worker-model".to_owned()).or_insert(0);
                *count += 1;
                match *count {
                    1 => Reply::sse(sse_tool_calls(&[
                        ("s1", "spawn_subagent", json!({"goal": "write a.txt file"})),
                        ("s2", "spawn_subagent", json!({"goal": "write b.txt file"})),
                    ])),
                    2 => Reply::sse(sse_tool_calls(&[("w1", "wait_subagents", json!({}))])),
                    _ => Reply::sse(sse_text("all subagents finished")),
                }
            }
            "subagent-model" => {
                let has_tool_result = request["messages"]
                    .as_array()
                    .map(|messages| messages.iter().any(|message| message["role"] == "tool"))
                    .unwrap_or(false);
                let goal = request.to_string();
                if has_tool_result {
                    Reply::sse(sse_text("subagent finished"))
                } else if goal.contains("write a.txt") {
                    Reply::sse(sse_tool_calls(&[(
                        "sa",
                        "write_file",
                        json!({"path": "a.txt", "content": "A"}),
                    )]))
                } else {
                    Reply::sse(sse_tool_calls(&[(
                        "sb",
                        "write_file",
                        json!({"path": "b.txt", "content": "B"}),
                    )]))
                }
            }
            _ => Reply::sse(sse_text("ok")),
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(RecordingSink::new());
    let manager = TaskManager::new(
        build_config(&mock.base_url, "gh"),
        dir.path().to_path_buf(),
        sink.clone(),
    )
    .unwrap();
    let task_id = manager
        .start(StartTask {
            task_id: None,
            prompt: "Write a.txt and b.txt with two subagents".into(),
            mode: Some(WorkflowMode::Direct),
            cwd: None,
            agent: None,
        })
        .unwrap();
    let status = manager.wait(&task_id).await.unwrap();
    assert_eq!(status, TaskStatus::Completed);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
        "A"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("b.txt")).unwrap(),
        "B"
    );
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("README.md"), "init\n").unwrap();
    git(dir.path(), &["add", "-A"]);
    git(
        dir.path(),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "init",
        ],
    );
    dir
}

fn write_fake_gh(dir: &Path, log_path: &Path) -> PathBuf {
    let script = dir.join("fake-gh.sh");
    let content = format!(
        "#!/bin/sh\necho \"$@\" >> {}\necho \"https://github.com/example/repo/pull/1\"\n",
        log_path.display()
    );
    std::fs::write(&script, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script, permissions).unwrap();
    }
    script
}

#[tokio::test]
async fn eval_pr_cycle_waits_for_confirmation_then_opens() {
    test_key();
    let dir = init_repo();
    let gh_log = dir.path().join("gh.log");
    let fake_gh = write_fake_gh(dir.path(), &gh_log);
    let mock = MockServer::start(first_file_write_script(2)).await;
    let sink = Arc::new(RecordingSink::new());
    let config = build_config(&mock.base_url, fake_gh.to_str().unwrap());
    let manager = TaskManager::new(config, dir.path().to_path_buf(), sink.clone()).unwrap();
    let task_id = manager
        .start(StartTask {
            task_id: None,
            prompt: "Add hello.txt".into(),
            mode: Some(WorkflowMode::Pr),
            cwd: None,
            agent: None,
        })
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(Event::PrReady { .. }) = sink
            .events()
            .iter()
            .find(|event| matches!(event, Event::PrReady { .. }))
        {
            break;
        }
        if let Some(status) = manager.status_of(&task_id)
            && matches!(status, TaskStatus::Failed | TaskStatus::Cancelled)
        {
            let reason = sink.events().into_iter().find_map(|event| match event {
                Event::TaskFailed { error, .. } => Some(error),
                _ => None,
            });
            panic!("task ended before pr.ready: {status:?}: {reason:?}");
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pr.ready"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!gh_log.exists(), "gh must not run before confirmation");
    assert!(manager.confirm_pr(&task_id, PrDecision::Open));
    let status = manager.wait(&task_id).await.unwrap();
    assert_eq!(status, TaskStatus::Completed);
    let log = std::fs::read_to_string(&gh_log).unwrap();
    assert!(log.contains("pr create"), "{log}");
    assert!(log.contains("--base main"), "{log}");
    assert!(log.contains("Add hello.txt"), "{log}");
}

#[tokio::test]
async fn eval_cancel_stops_running_task() {
    test_key();
    let mock =
        MockServer::start(|_, _| Reply::sse(sse_text("late")).delayed(Duration::from_secs(5)))
            .await;
    let dir = tempfile::tempdir().unwrap();
    let sink = Arc::new(RecordingSink::new());
    let manager = TaskManager::new(
        build_config(&mock.base_url, "gh"),
        dir.path().to_path_buf(),
        sink.clone(),
    )
    .unwrap();
    let task_id = manager
        .start(StartTask {
            task_id: None,
            prompt: "slow".into(),
            mode: Some(WorkflowMode::Direct),
            cwd: None,
            agent: None,
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(manager.cancel(&task_id));
    let status = manager.wait(&task_id).await.unwrap();
    assert_eq!(status, TaskStatus::Cancelled);
}

#[tokio::test]
async fn serve_protocol_drives_task_and_replays_session() {
    test_key();
    let mock = MockServer::start(|_, _| Reply::sse(sse_text("hello from serve"))).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .arg("serve")
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();

    stdin
        .write_all(b"{\"type\":\"task.start\",\"task_id\":\"serve-1\",\"prompt\":\"say hi\"}\n")
        .await
        .unwrap();
    stdin.flush().await.unwrap();

    let mut events: Vec<Value> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let line = tokio::time::timeout(Duration::from_secs(15), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        events.push(value.clone());
        if value["type"] == "task.completed" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for task.completed"
        );
    }
    assert_eq!(events[0]["type"], "session.started");
    for pair in events.windows(2) {
        let previous = pair[0]["seq"].as_u64().unwrap();
        let next = pair[1]["seq"].as_u64().unwrap();
        assert_eq!(next, previous + 1, "seq must increment by one");
    }

    stdin
        .write_all(b"{\"type\":\"session.resume\",\"session_id\":\"s-x\",\"last_seq\":1}\n")
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let mut resumed = false;
    for _ in 0..50 {
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["type"] == "session.resumed" {
            assert!(value["replayed"].as_u64().unwrap() > 0);
            resumed = true;
            break;
        }
    }
    assert!(resumed, "expected a session.resumed event");

    stdin.write_all(b"{\"type\":\"shutdown\"}\n").await.unwrap();
    stdin.flush().await.unwrap();
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

async fn wait_for_requests(mock: &MockServer, expected: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if mock._requests.lock().unwrap().len() >= expected {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for request {expected}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn chat_keeps_context_between_turns() {
    test_key();
    let mock = MockServer::start(|_, _| Reply::sse(sse_text("noted"))).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .arg("chat")
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"remember the word pineapple\n")
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    wait_for_requests(&mock, 1).await;
    stdin.write_all(b"what word did I say?\n").await.unwrap();
    stdin.flush().await.unwrap();
    wait_for_requests(&mock, 2).await;
    stdin.write_all(b"/exit\n").await.unwrap();
    stdin.flush().await.unwrap();
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;

    let requests = mock._requests.lock().unwrap();
    assert!(requests.len() >= 2, "expected two model requests");
    let second = requests[1].to_string();
    assert!(second.contains("remember the word pineapple"), "{second}");
    assert!(
        second.contains("what did I say?") || second.contains("what word did I say?"),
        "{second}"
    );
    assert!(second.contains("noted"), "{second}");
}

#[tokio::test]
async fn run_command_shows_prefixed_tool_line_and_prints_answer_once() {
    test_key();
    let mock = MockServer::start(first_file_write_script(2)).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();

    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["run", "create hello.txt"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("⊹ Write hello.txt"), "stdout was: {stdout}");
    assert_eq!(stdout.matches("done").count(), 1, "stdout was: {stdout}");
    assert!(!stdout.contains("Completed:"), "stdout was: {stdout}");
}

#[tokio::test]
async fn run_command_truncates_long_command_with_ellipsis() {
    test_key();
    let long_command = format!("echo {}", "a".repeat(200));
    let expected_prefix = format!("⊹ Run {}", &long_command[..60]);
    let command_for_reply = long_command.clone();
    let mock = MockServer::start(move |request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        if model != "worker-model" {
            return Reply::sse(sse_text("ok"));
        }
        let count = counts.entry("worker-model".to_owned()).or_insert(0);
        *count += 1;
        if *count == 1 {
            Reply::sse(sse_tool_calls(&[(
                "call_1",
                "exec_cmd",
                json!({"cmd": command_for_reply}),
            )]))
        } else {
            Reply::sse(sse_text("done"))
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["run", "run a long command"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&expected_prefix)
            && stdout.contains('…')
            && !stdout.contains(&long_command),
        "stdout was: {stdout}"
    );
}

#[tokio::test]
async fn chat_formats_tool_calls_with_prefix() {
    test_key();
    let mock = MockServer::start(|request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        if model != "worker-model" {
            return Reply::sse(sse_text("ok"));
        }
        let count = counts.entry("worker-model".to_owned()).or_insert(0);
        *count += 1;
        if *count == 1 {
            Reply::sse(sse_tool_calls(&[(
                "call_1",
                "write_file",
                json!({"path": "note.txt", "content": "hi"}),
            )]))
        } else {
            Reply::sse(sse_text("noted"))
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .arg("chat")
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"make a note\n").await.unwrap();
    stdin.flush().await.unwrap();
    wait_for_requests(&mock, 2).await;
    stdin.write_all(b"/exit\n").await.unwrap();
    stdin.flush().await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("\u{22b9} Write note.txt"),
        "stdout was: {stdout}"
    );
    assert!(!stdout.contains("-> write_file"), "stdout was: {stdout}");
    assert_eq!(stdout.matches("noted").count(), 1, "stdout was: {stdout}");
}

#[tokio::test]
async fn agent_nudges_past_decision_menu_instead_of_stopping() {
    test_key();
    let mock = MockServer::start(|request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        if model != "worker-model" {
            return Reply::sse(sse_text("ok"));
        }
        let count = counts.entry("worker-model".to_owned()).or_insert(0);
        *count += 1;
        if *count == 1 {
            Reply::sse(sse_text(
                "One decision:\n\n**A.** squash\n**B.** keep\n\nWhich do you want?",
            ))
        } else {
            Reply::sse(sse_text("All done, single commit pushed."))
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["run", "just do it"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("All done"), "stdout was: {stdout}");
    let requests = mock._requests.lock().unwrap();
    assert!(
        requests.len() >= 2,
        "expected the agent to be nudged into a second turn"
    );
    let second = requests[1].to_string();
    assert!(
        second.contains("Do not end your turn with a menu"),
        "{second}"
    );
}

fn sse_text_and_tool_call(text: &str, id: &str, name: &str, args: Value) -> String {
    let text_chunk = json!({
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "mock",
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": text}, "finish_reason": null}]
    });
    let tool_chunk = json!({
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "mock",
        "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}]}, "finish_reason": null}]
    });
    let stop = json!({
        "id": "c1",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "mock",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
    });
    sse_body(&[&text_chunk, &tool_chunk, &stop])
}

#[tokio::test]
async fn chat_pauses_on_question_without_running_tools() {
    test_key();
    let mock = MockServer::start(|request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        if model != "worker-model" {
            return Reply::sse(sse_text("ok"));
        }
        let count = counts.entry("worker-model".to_owned()).or_insert(0);
        *count += 1;
        if *count == 1 {
            Reply::sse(sse_text_and_tool_call(
                "Which option do you want?\n\n**A.** red\n**B.** blue",
                "call_1",
                "write_file",
                json!({"path": "color.txt", "content": "red"}),
            ))
        } else if *count == 2 {
            Reply::sse(sse_tool_calls(&[(
                "call_2",
                "write_file",
                json!({"path": "color.txt", "content": "red"}),
            )]))
        } else {
            Reply::sse(sse_text("wrote red"))
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .arg("chat")
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"pick a color\n").await.unwrap();
    stdin.flush().await.unwrap();
    wait_for_requests(&mock, 1).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !dir.path().join("color.txt").exists(),
        "tool call from a question turn must not run"
    );
    stdin.write_all(b"A\n").await.unwrap();
    stdin.flush().await.unwrap();
    wait_for_requests(&mock, 3).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    stdin.write_all(b"/exit\n").await.unwrap();
    stdin.flush().await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Which option do you want?"),
        "stdout was: {stdout}"
    );
    assert!(
        dir.path().join("color.txt").exists(),
        "tool call must run after the user answered"
    );
    let requests = mock._requests.lock().unwrap();
    assert!(requests.len() >= 2);
    let second = requests[1].to_string();
    assert!(second.contains("Which option do you want?"), "{second}");
    assert!(
        !second.contains("tool_calls"),
        "the answered turn must be text only: {second}"
    );
}

#[tokio::test]
async fn chat_sessions_persist_and_resume() {
    test_key();
    let mock = MockServer::start(|_, _| Reply::sse(sse_text("noted"))).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .arg("chat")
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"remember the word pineapple\n")
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    wait_for_requests(&mock, 1).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    stdin.write_all(b"/exit\n").await.unwrap();
    stdin.flush().await.unwrap();
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();

    let listed = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["session", "list", "--json"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(listed.status.success());
    let sessions: Value = serde_json::from_slice(&listed.stdout).unwrap();
    let list = sessions.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["title"], "remember the word pineapple");
    let session_id = list[0]["id"].as_str().unwrap().to_owned();

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["chat", "--resume", &session_id])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"what word did I say?\n").await.unwrap();
    stdin.flush().await.unwrap();
    wait_for_requests(&mock, 2).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    stdin.write_all(b"/exit\n").await.unwrap();
    stdin.flush().await.unwrap();
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();

    let requests = mock._requests.lock().unwrap();
    assert!(requests.len() >= 2);
    let resumed = requests[1].to_string();
    assert!(resumed.contains("remember the word pineapple"), "{resumed}");
    assert!(resumed.contains("what word did I say?"), "{resumed}");
    assert!(resumed.contains("noted"), "{resumed}");
}

#[tokio::test]
async fn plan_profile_blocks_edits_and_agents_md_is_injected() {
    test_key();
    let mock = MockServer::start(first_file_write_script(2)).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "PROJECT-RULE-XYZ: never write outside src.\n",
    )
    .unwrap();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["run", "--agent", "plan", "write hello.txt"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !dir.path().join("hello.txt").exists(),
        "plan profile must not allow write_file"
    );
    let requests = mock._requests.lock().unwrap();
    let first = requests[0].to_string();
    assert!(first.contains("PROJECT-RULE-XYZ"), "{first}");
    assert!(first.contains("plan mode"), "{first}");
    let tool_result = requests[1].to_string();
    assert!(
        tool_result.contains("unknown tool"),
        "{}",
        &tool_result[..tool_result.len().min(400)]
    );
}

#[tokio::test]
async fn skill_tool_loads_skill_markdown() {
    test_key();
    let mock = MockServer::start(|request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        if model != "worker-model" {
            return Reply::sse(sse_text("ok"));
        }
        let count = counts.entry("worker-model".to_owned()).or_insert(0);
        *count += 1;
        if *count == 1 {
            Reply::sse(sse_tool_calls(&[("sk1", "skill", json!({"id": "demo"}))]))
        } else {
            Reply::sse(sse_text("loaded"))
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode/skills/demo")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    std::fs::write(
        dir.path().join(".ocode/skills/demo/SKILL.md"),
        "SKILL-CONTENT-ABC: do the demo.\n",
    )
    .unwrap();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["run", "use the demo skill"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = mock._requests.lock().unwrap();
    assert!(requests.len() >= 2);
    let second = requests[1].to_string();
    assert!(second.contains("SKILL-CONTENT-ABC"), "{second}");
}

#[tokio::test]
async fn project_permission_rules_deny_one_shell_command_and_allow_the_other() {
    test_key();
    let mock = MockServer::start(|request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        if model != "worker-model" {
            return Reply::sse(sse_text("ok"));
        }
        let count = counts.entry("worker-model".to_owned()).or_insert(0);
        *count += 1;
        match *count {
            1 => Reply::sse(sse_tool_calls(&[(
                "c1",
                "shell",
                json!({"cmd": "echo blocked"}),
            )])),
            2 => Reply::sse(sse_tool_calls(&[(
                "c2",
                "shell",
                json!({"cmd": "echo allowed"}),
            )])),
            _ => Reply::sse(sse_text("done")),
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    let toml = format!(
        "{}\n[policy]\nrules = [\"deny shell: echo blocked*\", \"allow shell: echo allowed*\"]\n",
        project_toml(&mock.base_url, "gh")
    );
    std::fs::write(dir.path().join(".ocode/config.toml"), toml).unwrap();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["run", "run two commands"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = mock._requests.lock().unwrap();
    let results = requests[2].to_string();
    assert!(results.contains("policy denied"), "{results}");
    assert!(results.contains("allowed"), "{results}");
}

#[tokio::test]
async fn chat_undo_restores_the_working_tree_before_the_turn() {
    test_key();
    let mock = MockServer::start(|request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        if model != "worker-model" {
            return Reply::sse(sse_text("ok"));
        }
        let count = counts.entry("worker-model".to_owned()).or_insert(0);
        *count += 1;
        if *count == 1 {
            Reply::sse(sse_tool_calls(&[(
                "c1",
                "write_file",
                json!({"path": "note.txt", "content": "after"}),
            )]))
        } else {
            Reply::sse(sse_text("edited"))
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "test"]);
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    std::fs::write(dir.path().join("note.txt"), "before").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "init"]);

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .arg("chat")
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"edit the note\n").await.unwrap();
    stdin.flush().await.unwrap();
    wait_for_requests(&mock, 2).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "after"
    );
    stdin.write_all(b"/undo\n").await.unwrap();
    stdin.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    stdin.write_all(b"/exit\n").await.unwrap();
    stdin.flush().await.unwrap();
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("restored the working tree"),
        "stdout was: {stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
        "before"
    );
}

#[tokio::test]
async fn run_with_session_continues_a_saved_chat_and_session_rename_works() {
    test_key();
    let mock = MockServer::start(|_, _| Reply::sse(sse_text("noted"))).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .arg("chat")
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"remember the word pineapple\n")
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    wait_for_requests(&mock, 1).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    stdin.write_all(b"/exit\n").await.unwrap();
    stdin.flush().await.unwrap();
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let listed = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["session", "list", "--json"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    let sessions: Value = serde_json::from_slice(&listed.stdout).unwrap();
    let session_id = sessions.as_array().unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let continuation = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["run", "--session", &session_id, "what word did I say?"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        continuation.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&continuation.stderr)
    );
    {
        let requests = mock._requests.lock().unwrap();
        let resumed = requests[1].to_string();
        assert!(resumed.contains("remember the word pineapple"), "{resumed}");
        assert!(resumed.contains("what word did I say?"), "{resumed}");
    }

    let rename = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["session", "rename", &session_id, "pineapple talk"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        rename.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&rename.stderr)
    );
    let listed = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["session", "list", "--json"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    let sessions: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(sessions.as_array().unwrap()[0]["title"], "pineapple talk");
}

#[tokio::test]
async fn background_subagent_reports_back_into_the_conversation() {
    test_key();
    let mock = MockServer::start(|request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        if model == "subagent-model" {
            return Reply::sse(sse_text("did the side job"));
        }
        if model != "worker-model" {
            return Reply::sse(sse_text("ok"));
        }
        let count = counts.entry("worker-model".to_owned()).or_insert(0);
        *count += 1;
        match *count {
            1 => Reply::sse(sse_tool_calls(&[(
                "c1",
                "spawn_subagent",
                json!({"goal": "do the side job", "background": true}),
            )])),
            2 => Reply::sse(sse_tool_calls(&[(
                "c2",
                "shell",
                json!({"cmd": "sleep 1"}),
            )])),
            _ => Reply::sse(sse_text("notified")),
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["run", "delegate the side job"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = mock._requests.lock().unwrap();
    let notified = requests.iter().any(|request| {
        request["model"] == "worker-model"
            && request.to_string().contains("finished with outcome")
            && request.to_string().contains("did the side job")
    });
    assert!(
        notified,
        "no worker request carried the subagent notification: {}",
        requests.len()
    );
}
#[tokio::test]
async fn run_writes_an_event_journal_for_each_task() {
    test_key();
    let mock = MockServer::start(|_, _| Reply::sse(sse_text("journal note"))).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["run", "say hello"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let journal_dir = dir.path().join(".ocode/journal");
    let files: Vec<_> = std::fs::read_dir(&journal_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "expected one journal file, got {files:?}");
    let content = std::fs::read_to_string(&files[0]).unwrap();
    assert!(content.contains("journal note"), "{content}");
    assert!(
        content
            .lines()
            .all(|line| serde_json::from_str::<Value>(line).is_ok()),
        "journal lines must be json"
    );
}
#[tokio::test]
async fn run_nudges_the_model_when_it_claims_it_cannot_search() {
    test_key();
    let mock = MockServer::start(|request, counts| {
        let model = request["model"].as_str().unwrap_or("");
        if model != "worker-model" {
            return Reply::sse(sse_text("ok"));
        }
        let count = counts.entry("worker-model".to_owned()).or_insert(0);
        *count += 1;
        if *count == 1 {
            Reply::sse(sse_text(
                "I can't check the weather right now, I don't have a weather tool.",
            ))
        } else {
            Reply::sse(sse_text("It is +3C and raining."))
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    std::fs::write(
        dir.path().join(".ocode/config.toml"),
        project_toml(&mock.base_url, "gh"),
    )
    .unwrap();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(dir.path())
        .args(["run", "weather by my ip"])
        .env("OCODE_TEST_API_KEY", "test-key")
        .env("OCODE_HOME", dir.path().join("home"))
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = mock._requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "expected a second model call after the nudge"
    );
    let second = requests[1].to_string();
    assert!(second.contains("web_search"), "{second}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("It is +3C and raining."),
        "stdout: {stdout}"
    );
}

#[tokio::test]
async fn serve_exits_after_a_shutdown_command() {
    let project = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_ocode"))
        .arg("--project")
        .arg(project.path())
        .arg("serve")
        .env("OCODE_HOME", project.path().join("home"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"{\"type\":\"shutdown\"}\n").await.unwrap();
    // stdin stays open: the command itself must end the process.
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("serve kept running after shutdown")
        .unwrap();
    assert!(status.success());
}
