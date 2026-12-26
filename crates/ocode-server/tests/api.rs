//! The real server on a free port, talking to a mock OpenAI-compatible model.

use std::path::Path;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use futures_util::StreamExt;
use ocode_server::{Server, ServerOptions, Tuning};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::Message;

const WAIT: Duration = Duration::from_secs(30);

/// Points every ocode path at a scratch directory, so the developer's files are never touched.
fn setup() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let home = tempfile::tempdir().unwrap().keep();
        // SAFETY: set once, before any test of this binary reads the environment.
        unsafe {
            std::env::set_var("OCODE_HOME", home);
            std::env::set_var("OCODE_TEST_API_KEY", "test-key-value");
        }
    });
}

// ---- mock model -------------------------------------------------------------------------------

struct Mock {
    base_url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

fn chunk(delta: Value, finish: Value) -> String {
    let body = json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "mock",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    });
    format!("data: {body}\n\n")
}

fn finish(reason: &str) -> String {
    let usage = json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "mock",
        "choices": [],
        "usage": {"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120},
    });
    format!(
        "{}data: {usage}\n\ndata: [DONE]\n\n",
        chunk(json!({}), json!(reason))
    )
}

fn text_reply(parts: &[&str]) -> String {
    let mut body: String = parts
        .iter()
        .map(|part| chunk(json!({"content": part}), Value::Null))
        .collect();
    body.push_str(&finish("stop"));
    body
}

/// What the model answers, chosen by the last thing the user said.
fn script(request: &Value) -> (Duration, String) {
    let messages = request["messages"].as_array().cloned().unwrap_or_default();
    let after_tool = messages.last().is_some_and(|m| m["role"] == "tool");
    let user = messages
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .map(|m| match &m["content"] {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    let none = Duration::ZERO;
    if request.to_string().contains("handover summary") {
        return (none, text_reply(&["the user sent long turns"]));
    }
    if user.starts_with("write") {
        if after_tool {
            return (none, text_reply(&["written"]));
        }
        let path = user.split_whitespace().nth(1).unwrap_or("hello.txt");
        let arguments = json!({"path": path, "content": "hello world\n"}).to_string();
        let call = json!({"tool_calls": [{
            "index": 0, "id": "call_1", "type": "function",
            "function": {"name": "write_file", "arguments": arguments},
        }]});
        return (
            none,
            format!("{}{}", chunk(call, Value::Null), finish("tool_calls")),
        );
    }
    if user.starts_with("think") {
        let mut body = chunk(json!({"reasoning_content": "let me "}), Value::Null);
        body.push_str(&chunk(json!({"reasoning_content": "see"}), Value::Null));
        body.push_str(&text_reply(&["The ", "answer ", "is 42."]));
        return (none, body);
    }
    if user.starts_with("slow") {
        return (Duration::from_secs(60), text_reply(&["too late"]));
    }
    if user.starts_with("pause") {
        return (Duration::from_millis(1500), text_reply(&["after a pause"]));
    }
    (none, text_reply(&["echo: ", &user]))
}

async fn answer(mut socket: TcpStream, requests: Arc<Mutex<Vec<Value>>>) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head, body_start) = loop {
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break (
                String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase(),
                end + 4,
            );
        }
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    };
    let length: usize = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    while buffer.len() < body_start + length {
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    }
    let (delay, content_type, body) = if head.starts_with("get /v1/models") {
        let listing = json!({"data": [{"id": "worker-model"}, {"id": "other-model"}]});
        (Duration::ZERO, "application/json", listing.to_string())
    } else {
        let request: Value = serde_json::from_slice(&buffer[body_start..]).unwrap_or_default();
        let (delay, body) = script(&request);
        requests.lock().unwrap().push(request);
        (delay, "text/event-stream", body)
    };
    tokio::time::sleep(delay).await;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
}

async fn mock() -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
    let recorded = requests.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(answer(socket, recorded.clone()));
        }
    });
    Mock { base_url, requests }
}

// ---- harness ----------------------------------------------------------------------------------

struct Project {
    dir: tempfile::TempDir,
    mock: Mock,
}

impl Project {
    async fn new() -> Self {
        setup();
        let mock = mock().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".ocode")).unwrap();
        let config = format!(
            r#"
[providers.mock]
dialect = "openai"
base_url = "{}"
api_key_env = "OCODE_TEST_API_KEY"
stream_include_usage = true
reasoning_field = "reasoning_content"

[roles.worker]
provider = "mock"
model = "worker-model"
context_window = 100000
max_tokens = 512

[runtime]
sessions_db = ".ocode/sessions.db"
"#,
            mock.base_url
        );
        std::fs::write(dir.path().join(".ocode/config.toml"), config).unwrap();
        // The mock provider is a project setting, which only a trusted project may make.
        ocode_config::trust::trust(dir.path()).unwrap();
        Self { dir, mock }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    async fn start(&self) -> App {
        self.start_with(Tuning::default(), None).await
    }

    async fn start_with(&self, tuning: Tuning, assets: Option<&Path>) -> App {
        let options = ServerOptions {
            project_root: self.root().to_path_buf(),
            port: 0,
            open_browser: false,
            assets: assets.map(Path::to_path_buf),
        };
        let server = Server::bind(&options, tuning).await.unwrap();
        let (address, token) = server.url().split_once("/#token=").unwrap();
        let (address, token) = (address.to_owned(), token.to_owned());
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(server.run(async {
            let _ = stopped.await;
        }));
        let client = reqwest::Client::new();
        let signed_in = client
            .post(format!("{address}/api/auth"))
            .json(&json!({"token": token}))
            .send()
            .await
            .unwrap();
        assert_eq!(signed_in.status(), StatusCode::NO_CONTENT);
        let cookie = signed_in.headers()["set-cookie"].to_str().unwrap();
        let cookie = cookie.split(';').next().unwrap().to_owned();
        App {
            address,
            token,
            cookie,
            client,
            stop,
            task,
        }
    }

    fn git(&self, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(self.root())
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
}

struct App {
    address: String,
    token: String,
    cookie: String,
    client: reqwest::Client,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<ocode_core::Result<()>>,
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

impl App {
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.address))
            .header("cookie", &self.cookie)
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut request = self.request(method, path);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let body = response.bytes().await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call(Method::GET, path, None).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }

    async fn create(&self, body: Value) -> String {
        let (status, body) = self.call(Method::POST, "/api/sessions", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_str().unwrap().to_owned()
    }

    async fn send(&self, id: &str, text: &str) -> Value {
        let path = format!("/api/sessions/{id}/messages");
        let (status, body) = self
            .call(Method::POST, &path, Some(json!({"text": text})))
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        body
    }

    async fn session(&self, id: &str) -> Value {
        self.get(&format!("/api/sessions/{id}")).await
    }

    fn socket_request(
        &self,
        path: &str,
        origin: Option<&str>,
        cookie: bool,
    ) -> tokio_tungstenite::tungstenite::handshake::client::Request {
        let url = format!("{}{path}", self.address.replacen("http", "ws", 1));
        let mut request = url.into_client_request().unwrap();
        if let Some(origin) = origin {
            request
                .headers_mut()
                .insert("origin", HeaderValue::from_str(origin).unwrap());
        }
        if cookie {
            request
                .headers_mut()
                .insert("cookie", HeaderValue::from_str(&self.cookie).unwrap());
        }
        request
    }

    async fn socket(&self, path: &str) -> Socket {
        let request = self.socket_request(path, Some(&self.address), true);
        tokio_tungstenite::connect_async(request).await.unwrap().0
    }

    /// A stream of the session's events after the current state.
    async fn follow(&self, id: &str) -> Socket {
        let seq = self.session(id).await["seq"].as_u64().unwrap();
        self.socket(&format!("/api/ws?session={id}&after={seq}"))
            .await
    }

    async fn shutdown(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("the server must stop")
            .unwrap()
            .unwrap();
    }
}

async fn next(socket: &mut Socket) -> Value {
    loop {
        let message = tokio::time::timeout(WAIT, socket.next())
            .await
            .expect("no event")
            .expect("stream ended")
            .unwrap();
        if let Message::Text(text) = message {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

/// Reads up to and including the first event of type `kind`.
async fn until(socket: &mut Socket, kind: &str) -> Vec<Value> {
    let mut events = Vec::new();
    loop {
        let event = next(socket).await;
        let done = event["type"] == kind;
        events.push(event);
        if done {
            return events;
        }
    }
}

fn of_kind<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == kind).collect()
}

fn joined(events: &[Value], kind: &str) -> String {
    of_kind(events, kind)
        .iter()
        .map(|e| e["text"].as_str().unwrap())
        .collect()
}

fn kinds(session: &Value) -> Vec<&str> {
    session["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["kind"].as_str().unwrap())
        .collect()
}

// ---- tests ------------------------------------------------------------------------------------

#[tokio::test]
async fn a_turn_streams_thinking_and_text_in_sequence() {
    let project = Project::new().await;
    let app = project.start().await;
    let id = app.create(json!({})).await;
    let mut socket = app.follow(&id).await;

    assert_eq!(app.send(&id, "think about it").await["steered"], false);
    let events = until(&mut socket, "turn.completed").await;

    assert_eq!(joined(&events, "thinking.delta"), "let me see");
    assert_eq!(joined(&events, "agent.delta"), "The answer is 42.");
    assert_eq!(of_kind(&events, "thinking.done").len(), 1);
    assert_eq!(of_kind(&events, "user.message").len(), 1);
    assert_eq!(of_kind(&events, "context.usage").len(), 1);
    assert_eq!(
        of_kind(&events, "session.renamed")[0]["title"],
        "think about it"
    );
    assert_eq!(events.last().unwrap()["stop"], "completed");
    let seqs: Vec<u64> = events.iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert!(
        seqs.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{seqs:?}"
    );

    let session = app.session(&id).await;
    assert_eq!(kinds(&session), ["user", "thinking", "assistant"]);
    assert!(session["items"][1]["duration_ms"].is_u64());
    assert_eq!(session["running"], false);
    assert_eq!(session["title"], "think about it");
    assert_eq!(session["context"]["context_window"], 100000);
    let list = app.get("/api/sessions").await;
    assert_eq!(list["sessions"][0]["id"], id.as_str());
    app.shutdown().await;
}

#[tokio::test]
async fn an_approval_survives_a_reload_and_approving_always_stores_the_rule() {
    let project = Project::new().await;
    let app = project.start().await;
    let id = app.create(json!({"mode": "ask"})).await;
    let mut socket = app.follow(&id).await;

    app.send(&id, "write made.txt").await;
    let events = until(&mut socket, "approval.request").await;
    let request = events.last().unwrap();
    let request_id = request["request_id"].as_str().unwrap().to_owned();
    assert_eq!(request["tool"], "write_file");
    assert!(!project.root().join("made.txt").exists());

    // A reloaded page finds the question in the snapshot and in the list.
    drop(socket);
    let session = app.session(&id).await;
    assert_eq!(
        session["pending_approvals"][0]["request_id"],
        request_id.as_str()
    );
    assert_eq!(session["needs_approval"], true);
    assert_eq!(
        app.get("/api/sessions").await["sessions"][0]["needs_approval"],
        true
    );

    let mut socket = app.follow(&id).await;
    let path = format!("/api/approvals/{request_id}");
    let (status, _) = app
        .call(
            Method::POST,
            &path,
            Some(json!({"decision": "approve_always"})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let events = until(&mut socket, "turn.completed").await;
    assert_eq!(
        of_kind(&events, "approval.resolved")[0]["decision"],
        "approve_always"
    );
    assert_eq!(of_kind(&events, "tool.result")[0]["is_error"], false);
    assert_eq!(
        std::fs::read_to_string(project.root().join("made.txt")).unwrap(),
        "hello world\n"
    );
    let rules = std::fs::read_to_string(ocode_config::trust::user_rules_path(
        &ocode_config::trust::user_rules_dir(),
        project.root(),
    ))
    .unwrap();
    assert!(rules.contains("allow write_file: made.txt"), "{rules}");
    let session = app.session(&id).await;
    assert_eq!(session["pending_approvals"], json!([]));
    assert_eq!(kinds(&session), ["user", "tool", "assistant"]);
    assert_eq!(session["items"][1]["status"], "done");

    let (status, body) = app
        .call(Method::POST, &path, Some(json!({"decision": "approve"})))
        .await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::NOT_FOUND, &json!("not_found"))
    );
    app.shutdown().await;
}

#[tokio::test]
async fn interrupt_stops_a_waiting_model_and_a_waiting_approval() {
    let project = Project::new().await;
    let app = project.start().await;
    let id = app.create(json!({"mode": "ask"})).await;
    let interrupt = format!("/api/sessions/{id}/interrupt");
    let mut socket = app.follow(&id).await;

    app.send(&id, "slow one").await;
    until(&mut socket, "turn.started").await;
    let (status, body) = app.call(Method::POST, &interrupt, None).await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"interrupted": true}))
    );
    let events = until(&mut socket, "turn.completed").await;
    assert_eq!(events.last().unwrap()["stop"], "cancelled");

    app.send(&id, "write never.txt").await;
    until(&mut socket, "approval.request").await;
    app.call(Method::POST, &interrupt, None).await;
    let events = until(&mut socket, "turn.completed").await;
    assert_eq!(of_kind(&events, "approval.resolved")[0]["decision"], "deny");
    assert!(!project.root().join("never.txt").exists());
    let (_, body) = app.call(Method::POST, &interrupt, None).await;
    assert_eq!(body, json!({"interrupted": false}));
    app.shutdown().await;
}

#[tokio::test]
async fn a_message_sent_during_a_turn_steers_it_and_is_answered() {
    let project = Project::new().await;
    let app = project.start().await;
    let id = app.create(json!({})).await;
    let mut socket = app.follow(&id).await;

    app.send(&id, "pause please").await;
    until(&mut socket, "turn.started").await;
    assert_eq!(app.send(&id, "also this").await["steered"], true);
    let busy = app
        .call(
            Method::POST,
            &format!("/api/sessions/{id}/compact"),
            Some(json!({})),
        )
        .await;
    assert_eq!(
        (busy.0, &busy.1["error"]["code"]),
        (StatusCode::CONFLICT, &json!("busy"))
    );

    let mut events = until(&mut socket, "turn.completed").await;
    // The reply had no tool call, so the message is handled by a follow-up turn.
    events.extend(until(&mut socket, "turn.completed").await);
    let said: Vec<_> = of_kind(&events, "user.message")
        .iter()
        .map(|e| (e["text"].as_str().unwrap(), e["steered"].as_bool()))
        .collect();
    assert_eq!(said, [("pause please", None), ("also this", Some(true))]);
    let seen = project
        .mock
        .requests
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(seen.contains("also this"), "{seen}");
    let session = app.session(&id).await;
    assert_eq!(kinds(&session), ["user", "user", "assistant", "assistant"]);
    assert_eq!(session["running"], false);
    app.shutdown().await;
}

#[tokio::test]
async fn a_reconnect_replays_what_was_missed_or_sends_a_snapshot() {
    let project = Project::new().await;
    let tuning = Tuning {
        event_log: 8,
        ..Tuning::default()
    };
    let app = project.start_with(tuning, None).await;
    let id = app.create(json!({})).await;
    let mut socket = app.follow(&id).await;

    app.send(&id, "hello").await;
    let events = until(&mut socket, "turn.completed").await;
    drop(socket);
    // The turn went on without anybody listening.
    app.send(&id, "think").await;
    tokio::time::timeout(WAIT, async {
        while app.session(&id).await["items"].as_array().unwrap().len() < 5 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    let head = app.session(&id).await["seq"].as_u64().unwrap();
    let mut replay = app
        .socket(&format!("/api/ws?session={id}&after={}", head - 3))
        .await;
    for expected in head - 2..=head {
        assert_eq!(next(&mut replay).await["seq"], expected);
    }

    // Older than the log, and from a different life of the server.
    for after in [events[0]["seq"].as_u64().unwrap(), 5] {
        let mut late = app
            .socket(&format!("/api/ws?session={id}&after={after}"))
            .await;
        let snapshot = next(&mut late).await;
        assert_eq!(snapshot["type"], "snapshot");
        assert_eq!(snapshot["seq"], head);
        assert_eq!(snapshot["session"]["items"].as_array().unwrap().len(), 5);
    }
    let mut fresh = app.socket(&format!("/api/ws?session={id}")).await;
    assert_eq!(next(&mut fresh).await["type"], "snapshot");
    app.shutdown().await;
}

#[tokio::test]
async fn sessions_run_in_parallel_and_the_list_stream_follows_them() {
    let project = Project::new().await;
    let app = project.start().await;
    let mut list = app.socket("/api/ws").await;
    assert_eq!(
        next(&mut list).await,
        json!({"type": "sessions", "sessions": []})
    );
    let first = app.create(json!({})).await;
    let second = app.create(json!({})).await;
    assert_eq!(next(&mut list).await["type"], "session.created");

    app.send(&first, "slow a").await;
    app.send(&second, "slow b").await;
    let sessions = app.get("/api/sessions").await;
    let running = sessions["sessions"].as_array().unwrap();
    assert!(running.iter().all(|s| s["running"] == true), "{sessions}");
    tokio::time::timeout(WAIT, async {
        // Both models are asked at once, neither waiting for the other to answer.
        while project.mock.requests.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();

    let (status, _) = app
        .call(Method::DELETE, &format!("/api/sessions/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    loop {
        let event = next(&mut list).await;
        if event["type"] == "session.deleted" {
            assert_eq!(event["id"], first.as_str());
            break;
        }
    }
    let (status, _) = app
        .call(Method::GET, &format!("/api/sessions/{first}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(app.session(&second).await["running"], true);
    app.shutdown().await;
}

#[tokio::test]
async fn settings_of_a_session_and_an_interrupted_turn_survive_a_restart() {
    let project = Project::new().await;
    std::fs::create_dir_all(project.root().join("sub")).unwrap();
    let app = project.start().await;
    let cwd = project.root().join("sub");
    let id = app.create(json!({"cwd": cwd})).await;
    let cwd = app.session(&id).await["cwd"].clone();
    let path = format!("/api/sessions/{id}");
    let (status, body) = app
        .call(
            Method::PATCH,
            &path,
            Some(json!({
                "mode": "plan", "effort": "high", "model": "other-model", "title": "My work",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut socket = app.follow(&id).await;
    app.send(&id, "slow question").await;
    until(&mut socket, "turn.started").await;
    // Shutting down must interrupt the turn and keep what was said.
    app.shutdown().await;

    let app = project.start().await;
    let listed = &app.get("/api/sessions").await["sessions"][0];
    assert_eq!(listed["cwd"], cwd);
    assert_eq!(listed["mode"], "plan");
    assert_eq!(listed["effort"], "high");
    assert_eq!(listed["model"], "other-model");
    assert_eq!(listed["title"], "My work");
    let session = app.session(&id).await;
    assert_eq!(session["items"][0]["text"], "slow question");
    let mut socket = app.follow(&id).await;
    app.send(&id, "again").await;
    until(&mut socket, "turn.completed").await;
    let request = project
        .mock
        .requests
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(request["model"], "other-model");
    app.shutdown().await;
}

#[tokio::test]
async fn an_unloaded_session_comes_back_from_the_store() {
    let project = Project::new().await;
    let tuning = Tuning {
        idle_unload: Duration::from_millis(100),
        ..Tuning::default()
    };
    let app = project.start_with(tuning, None).await;
    let id = app.create(json!({})).await;
    let mut socket = app.follow(&id).await;
    app.send(&id, "hello").await;
    until(&mut socket, "turn.completed").await;
    let before = app.session(&id).await;
    drop(socket);
    tokio::time::sleep(Duration::from_millis(600)).await;

    let after = app.session(&id).await;
    assert_eq!(after["items"], before["items"]);
    // A new log: its numbers start above the old ones.
    assert!(after["seq"].as_u64() > before["seq"].as_u64());
    app.shutdown().await;
}

#[tokio::test]
async fn bad_host_origin_token_and_input_are_refused() {
    let project = Project::new().await;
    let app = project.start().await;
    let code = |body: &Value| body["error"]["code"].as_str().unwrap_or("").to_owned();

    let cases = [
        (
            "host",
            "evil.example",
            StatusCode::FORBIDDEN,
            "forbidden_host",
        ),
        (
            "host",
            "127.0.0.1:1",
            StatusCode::FORBIDDEN,
            "forbidden_host",
        ),
        (
            "origin",
            "http://evil.example",
            StatusCode::FORBIDDEN,
            "forbidden_origin",
        ),
        ("origin", "null", StatusCode::FORBIDDEN, "forbidden_origin"),
    ];
    for (header, value, status, expected) in cases {
        let response = app
            .request(Method::GET, "/api/state")
            .header(header, value)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{header}: {value}");
        assert_eq!(code(&response.json().await.unwrap()), expected);
    }

    let anonymous = app
        .client
        .get(format!("{}/api/sessions", app.address))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    for token in [app.token.as_str(), "guess"] {
        let again = app
            .client
            .post(format!("{}/api/auth", app.address))
            .json(&json!({"token": token}))
            .send()
            .await
            .unwrap();
        assert_eq!(again.status(), StatusCode::UNAUTHORIZED, "one-time token");
    }

    for (origin, cookie) in [
        (None, true),
        (Some("http://evil.example"), true),
        (Some(app.address.as_str()), false),
    ] {
        let request = app.socket_request("/api/ws", origin, cookie);
        assert!(
            tokio_tungstenite::connect_async(request).await.is_err(),
            "{origin:?} {cookie}"
        );
    }

    let response = app.request(Method::GET, "/api/state").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["cache-control"], "no-store");
    let policy = headers["content-security-policy"].to_str().unwrap();
    assert!(
        policy.contains("default-src 'self'; script-src 'self';"),
        "{policy}"
    );

    let (status, body) = app
        .call(
            Method::POST,
            "/api/sessions",
            Some(json!({"cwd": project.root().join("missing")})),
        )
        .await;
    assert_eq!(
        (status, code(&body).as_str()),
        (StatusCode::BAD_REQUEST, "invalid_request")
    );
    let (status, body) = app
        .call(
            Method::POST,
            "/api/sessions",
            Some(json!({"provider": "nope"})),
        )
        .await;
    assert_eq!(
        (status, code(&body).as_str()),
        (StatusCode::BAD_REQUEST, "invalid_request")
    );
    let huge = json!({"text": "x".repeat(3 * 1024 * 1024)});
    let (status, body) = app
        .call(Method::POST, "/api/sessions/c-1/messages", Some(huge))
        .await;
    assert_eq!(
        (status, code(&body).as_str()),
        (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large")
    );
    // Far above what the server reads: refused from the headers, without waiting for the body.
    let authority = app.address.trim_start_matches("http://");
    let mut socket = tokio::net::TcpStream::connect(authority).await.unwrap();
    let head = format!(
        "POST /api/sessions HTTP/1.1\r\nHost: {authority}\r\nCookie: {}\r\n\
         Content-Type: application/json\r\nContent-Length: 1000000000\r\n\r\n",
        app.cookie
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    let mut answer = [0u8; 12];
    tokio::time::timeout(Duration::from_secs(5), socket.read_exact(&mut answer))
        .await
        .expect("answered before the body arrived")
        .unwrap();
    assert_eq!(&answer, b"HTTP/1.1 413");

    let (status, body) = app.call(Method::GET, "/api/nothing", None).await;
    assert_eq!(
        (status, code(&body).as_str()),
        (StatusCode::NOT_FOUND, "not_found")
    );
    let (status, body) = app.call(Method::PUT, "/api/state", None).await;
    assert_eq!(
        (status, code(&body).as_str()),
        (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
    );
    assert_eq!(app.get("/api/sessions").await["sessions"], json!([]));
    app.shutdown().await;
}

#[tokio::test]
async fn assets_come_from_the_override_directory_with_spa_fallback() {
    let project = Project::new().await;
    let assets = tempfile::tempdir().unwrap();
    std::fs::write(assets.path().join("index.html"), "<p>dev</p>").unwrap();
    std::fs::write(assets.path().join("app.js"), "1").unwrap();
    std::fs::write(project.root().join("secret.txt"), "s").unwrap();
    let app = project
        .start_with(Tuning::default(), Some(assets.path()))
        .await;
    let fetch = async |path: &str| {
        let response = app
            .client
            .get(format!("{}{path}", app.address))
            .send()
            .await
            .unwrap();
        let status = response.status();
        let kind = response
            .headers()
            .get("content-type")
            .map(|value| value.to_str().unwrap().to_owned());
        (status, kind, response.text().await.unwrap())
    };
    let (status, kind, body) = fetch("/sessions/abc").await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "<p>dev</p>"));
    assert_eq!(kind.unwrap(), "text/html; charset=utf-8");
    assert_eq!(
        fetch("/app.js").await.1.unwrap(),
        "text/javascript; charset=utf-8"
    );
    assert_eq!(fetch("/gone.js").await.0, StatusCode::NOT_FOUND);
    assert_ne!(fetch("/..%2fsecret.txt").await.2, "s");
    app.shutdown().await;
}

#[tokio::test]
async fn files_diff_and_checkpoints_follow_the_workspace() {
    let project = Project::new().await;
    std::fs::write(project.root().join(".gitignore"), ".ocode/\nhidden.txt\n").unwrap();
    std::fs::write(project.root().join("hidden.txt"), "x").unwrap();
    std::fs::write(project.root().join("kept.txt"), "one\n").unwrap();
    project.git(&["init", "-q", "-b", "main"]);
    project.git(&["add", "-A"]);
    project.git(&["commit", "-qm", "init"]);
    let app = project.start().await;
    assert_eq!(app.get("/api/state").await["project"]["branch"], "main");
    let found = app.get("/api/files?q=txt").await;
    assert_eq!(
        found["files"],
        json!([{"path": "kept.txt", "is_dir": false}])
    );

    let id = app.create(json!({"mode": "bypass"})).await;
    let mut socket = app.follow(&id).await;
    app.send(&id, "write new.txt").await;
    let events = until(&mut socket, "turn.completed").await;
    assert!(
        of_kind(&events, "approval.request").is_empty(),
        "bypass never asks"
    );
    std::fs::write(project.root().join("kept.txt"), "two\n").unwrap();

    let diff = app.get(&format!("/api/sessions/{id}/diff")).await;
    let files = diff["files"].as_array().unwrap();
    let paths: Vec<_> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
    assert_eq!(paths, ["kept.txt", "new.txt"], "{diff}");
    assert_eq!(files[1]["status"], "added");
    assert_eq!(files[0]["hunks"][0]["lines"][0]["kind"], "removed");

    let checkpoints = app.get(&format!("/api/sessions/{id}/checkpoints")).await;
    let checkpoint = checkpoints["checkpoints"][0]["id"].as_u64().unwrap();
    assert_eq!(checkpoints["checkpoints"][0]["label"], "write new.txt");
    let since = format!("/api/sessions/{id}/diff?base=checkpoint&checkpoint={checkpoint}");
    assert_eq!(app.get(&since).await["total_files"], 2);

    let read = |name: &str| std::fs::read_to_string(project.root().join(name)).unwrap();
    let revert = format!("/api/sessions/{id}/revert");
    let (status, body) = app
        .call(Method::POST, &revert, Some(json!({"paths": ["kept.txt"]})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(read("kept.txt"), "one\n");
    assert_eq!(read("new.txt"), "hello world\n", "only the named file");
    let (status, _) = app
        .call(Method::POST, &revert, Some(json!({"paths": ["../x"]})))
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let restore = |checkpoint: u64| format!("/api/sessions/{id}/checkpoints/{checkpoint}/restore");
    let (status, body) = app.call(Method::POST, &restore(checkpoint), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!project.root().join("new.txt").exists());
    assert_eq!(read("hidden.txt"), "x", "ignored files are left alone");

    // The restore itself can be undone.
    let undo = body["undo"].as_u64().unwrap();
    assert_eq!(
        app.call(Method::POST, &restore(undo), None).await.0,
        StatusCode::OK
    );
    assert_eq!(read("new.txt"), "hello world\n");
    assert_eq!(
        app.call(Method::POST, &restore(999), None).await.0,
        StatusCode::NOT_FOUND
    );
    app.shutdown().await;
}

#[tokio::test]
async fn compaction_runs_and_stays_marked_after_a_restart() {
    let project = Project::new().await;
    let app = project.start().await;
    let id = app.create(json!({})).await;
    let mut socket = app.follow(&id).await;
    for turn in 0..6 {
        app.send(&id, &format!("turn {turn} {}", "lorem ipsum ".repeat(300)))
            .await;
        until(&mut socket, "turn.completed").await;
    }
    let path = format!("/api/sessions/{id}/compact");
    let (status, _) = app.call(Method::POST, &path, Some(json!({}))).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let events = until(&mut socket, "context.usage").await;
    assert_eq!(
        of_kind(&events, "compaction.started")[0]["trigger"],
        "manual"
    );
    let done = of_kind(&events, "compaction.completed")[0];
    assert!(
        done["tokens_after"].as_u64() < done["tokens_before"].as_u64(),
        "{done}"
    );
    app.shutdown().await;

    let app = project.start().await;
    let session = app.session(&id).await;
    assert_eq!(session["items"][0]["kind"], "compaction", "{session}");
    assert_eq!(session["items"][0]["trigger"], "manual");
    assert_eq!(session["items"][0]["summary"], "the user sent long turns");
    assert!(
        !session
            .to_string()
            .contains("I will continue from this summary")
    );
    app.shutdown().await;
}

#[tokio::test]
async fn models_settings_trust_and_sign_in_report_without_secrets() {
    let project = Project::new().await;
    let app = project.start().await;

    let models = app.get("/api/models").await;
    assert_eq!(models["default_role"], "worker");
    let ids: Vec<_> = models["providers"][0]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["other-model", "worker-model"]);

    let (status, body) = app
        .call(
            Method::PATCH,
            "/api/settings",
            Some(json!({"changes": {"runtime.max_steps_per_task": 33}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["settings"]["runtime.max_steps_per_task"], 33);
    assert_eq!(body["providers"][0]["key_set"], true);
    assert!(!body.to_string().contains("test-key-value"), "{body}");
    let (status, body) = app
        .call(
            Method::PATCH,
            "/api/settings",
            Some(json!({"changes": {"providers.mock.base_url": "http://evil"}})),
        )
        .await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::BAD_REQUEST, &json!("invalid_request"))
    );
    let providers = app.get("/api/auth/providers").await;
    assert_eq!(providers["providers"][0]["kind"], "api_key");
    assert!(!providers.to_string().contains("test-key-value"));
    assert_eq!(
        app.get("/api/auth/claude/login").await["login"]["state"],
        "idle"
    );

    let config = project.root().join(".ocode/config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("\n[[hooks.pre_tool]]\nmatcher = \"shell\"\ncommand = \"./check.sh\"\n");
    std::fs::write(&config, &text).unwrap();
    let seen = app.get("/api/trust").await;
    assert_eq!(
        (&seen["trusted"], &seen["hooks"][0]["command"]),
        (&json!(false), &json!("./check.sh"))
    );
    std::fs::write(&config, text.replace("check.sh", "other.sh")).unwrap();
    let grant = |fingerprint: &Value| json!({"fingerprint": fingerprint});
    let (status, _) = app
        .call(
            Method::POST,
            "/api/trust",
            Some(grant(&seen["fingerprint"])),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "what changed was not reviewed"
    );
    let seen = app.get("/api/trust").await;
    let (status, body) = app
        .call(
            Method::POST,
            "/api/trust",
            Some(grant(&seen["fingerprint"])),
        )
        .await;
    assert_eq!((status, &body["trusted"]), (StatusCode::OK, &json!(true)));
    app.shutdown().await;
}
