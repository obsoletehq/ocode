use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ocode_config::{Config, Dialect};
use ocode_core::{
    BudgetLimits, BudgetStatus, BudgetTracker, CompletionRequest, ContentBlock, Effort, Message,
    Role, StopReason,
};
use ocode_llm::{LlmClient, StreamEvent};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const OPENAI_TEXT: &str = include_str!("fixtures/openai_text.sse");
const ANTHROPIC_TEXT: &str = include_str!("fixtures/anthropic_text.sse");

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

#[derive(Debug, Clone)]
struct MockResponse {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    headers: Vec<(String, String)>,
    body: String,
}

impl MockResponse {
    fn sse(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            content_type: "text/event-stream",
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn json(body: impl Into<String>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            content_type: "application/json",
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn status(status: u16, reason: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            reason,
            content_type: "application/json",
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn close() -> Self {
        Self {
            status: 0,
            reason: "",
            content_type: "",
            headers: Vec::new(),
            body: String::new(),
        }
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

struct MockServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    task: tokio::task::JoinHandle<()>,
}

impl MockServer {
    async fn start(responses: Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let queue = queue.clone();
                let recorded = recorded.clone();
                tokio::spawn(async move {
                    if let Some(request) = read_request(&mut socket).await {
                        recorded.lock().unwrap().push(request);
                    }
                    let response = queue.lock().unwrap().pop_front().unwrap_or_else(|| {
                        MockResponse::status(500, "Internal Server Error", "no scripted response")
                    });
                    if response.status != 0 {
                        let _ = write_response(&mut socket, &response).await;
                    }
                });
            }
        });
        Self {
            addr,
            requests,
            task,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_request(socket: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            break position;
        }
    };
    let header_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let body_end = buffer.len().min(body_start + content_length);
    let body = String::from_utf8_lossy(&buffer[body_start..body_end]).to_string();
    Some(RecordedRequest {
        method,
        path,
        headers,
        body,
    })
}

async fn write_response(socket: &mut TcpStream, response: &MockResponse) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, response.reason);
    head.push_str(&format!("Content-Type: {}\r\n", response.content_type));
    head.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
    for (name, value) in &response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    socket.write_all(head.as_bytes()).await?;
    socket.write_all(response.body.as_bytes()).await?;
    socket.flush().await
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn set_api_key(name: &str, value: &str) {
    // safety: each test uses a unique environment variable name.
    unsafe {
        std::env::set_var(name, value);
    }
}

fn openai_config(base_url: &str, key_env: &str) -> Config {
    let toml = format!(
        r#"
[providers.main]
dialect = "openai"
base_url = "{base_url}"
api_key_env = "{key_env}"
max_tokens_field = "max_completion_tokens"
supports_temperature = false
stream_include_usage = true
reasoning_field = "reasoning_content"

[providers.main.pricing]
input_per_1m_usd = 1.0
output_per_1m_usd = 2.0

[roles.worker]
provider = "main"
model = "gpt-5-mini"
context_window = 100000
temperature = 0.2
max_tokens = 2048
"#
    );
    Config::from_toml_str(&toml, "").unwrap()
}

fn anthropic_config(base_url: &str, key_env: &str) -> Config {
    let toml = format!(
        r#"
[providers.main]
dialect = "anthropic"
base_url = "{base_url}"
api_key_env = "{key_env}"
anthropic_version = "2024-01-01"
supports_temperature = true
supports_prompt_cache = true

[providers.main.pricing]
input_per_1m_usd = 3.0
output_per_1m_usd = 15.0

[roles.worker]
provider = "main"
model = "claude-sonnet-4-5"
context_window = 200000
temperature = 0.2
max_tokens = 512
"#
    );
    Config::from_toml_str(&toml, "").unwrap()
}

fn request() -> CompletionRequest {
    CompletionRequest {
        model: "gpt-5-mini".into(),
        system: Some("be brief".into()),
        messages: vec![Message::user("hi")],
        tools: Vec::new(),
        max_tokens: 256,
        temperature: Some(0.9),
        effort: None,
    }
}

#[tokio::test]
async fn retries_429_with_retry_after_zero_then_streams_sse() {
    let key_env = "OCODE_TEST_KEY_RETRY_429";
    set_api_key(key_env, "sk-retry");
    let server = MockServer::start(vec![
        MockResponse::status(
            429,
            "Too Many Requests",
            r#"{"error":{"message":"slow down"}}"#,
        )
        .header("Retry-After", "0"),
        MockResponse::sse(OPENAI_TEXT),
    ])
    .await;
    let config = Arc::new(openai_config(&format!("{}/v1", server.base_url()), key_env));
    let client = LlmClient::new(config)
        .unwrap()
        .with_retry_base_delay(Duration::ZERO);
    let mut events = Vec::new();
    let mut on_event = |event: StreamEvent| events.push(event);
    let response = client
        .stream("worker", request(), &mut on_event)
        .await
        .unwrap();
    assert_eq!(response.message.text(), "Hello, world");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, StreamEvent::TextDelta(text) if text == "Hello"))
    );
    assert!(matches!(
        events.last(),
        Some(StreamEvent::Done(StopReason::EndTurn))
    ));
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/v1/chat/completions");
    assert_eq!(
        requests[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-retry")
    );
    let body: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"], json!({"include_usage": true}));
    assert_eq!(body["max_completion_tokens"], 256);
    assert!(body.get("max_tokens").is_none());
    assert!(body.get("temperature").is_none());
}

#[tokio::test]
async fn retries_500_on_complete_and_parses_json() {
    let key_env = "OCODE_TEST_KEY_RETRY_500";
    set_api_key(key_env, "sk-500");
    let response_body = json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "ok"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5}
    });
    let server = MockServer::start(vec![
        MockResponse::status(500, "Internal Server Error", "upstream boom"),
        MockResponse::json(response_body.to_string()),
    ])
    .await;
    let config = Arc::new(openai_config(&format!("{}/v1", server.base_url()), key_env));
    let client = LlmClient::new(config)
        .unwrap()
        .with_retry_base_delay(Duration::ZERO);
    let response = client.complete("worker", request()).await.unwrap();
    assert_eq!(response.message.text(), "ok");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let body: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(body["stream"], false);
    assert!(body.get("stream_options").is_none());
}

#[tokio::test]
async fn retries_transport_error_then_succeeds() {
    let key_env = "OCODE_TEST_KEY_TRANSPORT";
    set_api_key(key_env, "sk-transport");
    let response_body = json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "recovered"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1}
    });
    let server = MockServer::start(vec![
        MockResponse::close(),
        MockResponse::json(response_body.to_string()),
    ])
    .await;
    let config = Arc::new(openai_config(&format!("{}/v1", server.base_url()), key_env));
    let client = LlmClient::new(config)
        .unwrap()
        .with_retry_base_delay(Duration::ZERO);
    let response = client.complete("worker", request()).await.unwrap();
    assert_eq!(response.message.text(), "recovered");
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn non_retryable_400_returns_llm_error_with_status_and_body() {
    let key_env = "OCODE_TEST_KEY_400";
    set_api_key(key_env, "sk-400");
    let server = MockServer::start(vec![MockResponse::status(
        400,
        "Bad Request",
        r#"{"error":{"message":"bad model name"}}"#,
    )])
    .await;
    let config = Arc::new(openai_config(&format!("{}/v1", server.base_url()), key_env));
    let client = LlmClient::new(config)
        .unwrap()
        .with_retry_base_delay(Duration::ZERO);
    let error = client.complete("worker", request()).await.unwrap_err();
    assert!(matches!(error, ocode_core::OcodeError::Llm(_)), "{error}");
    let message = error.to_string();
    assert!(message.contains("400"), "{message}");
    assert!(message.contains("bad model name"), "{message}");
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn anthropic_stream_sends_cache_control_and_headers() {
    let key_env = "OCODE_TEST_KEY_ANTHROPIC";
    set_api_key(key_env, "sk-ant");
    let server = MockServer::start(vec![MockResponse::sse(ANTHROPIC_TEXT)]).await;
    let config = Arc::new(anthropic_config(&server.base_url(), key_env));
    let budget = Arc::new(BudgetTracker::new(BudgetLimits {
        max_tokens: 1000,
        max_cost_usd: 100.0,
        warn_at_ratio: 0.8,
    }));
    let client = LlmClient::new(config).unwrap().with_budget(budget.clone());
    let mut request = request();
    request.model = "claude-sonnet-4-5".into();
    request.temperature = None;
    let mut events = Vec::new();
    let mut on_event = |event: StreamEvent| events.push(event);
    let response = client
        .stream("worker", request, &mut on_event)
        .await
        .unwrap();
    assert_eq!(response.message.text(), "Hello, world");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, StreamEvent::Usage(_)))
    );
    assert!(matches!(
        events.last(),
        Some(StreamEvent::Done(StopReason::EndTurn))
    ));
    let snapshot = budget.snapshot();
    assert_eq!(snapshot.input_tokens, 25);
    assert_eq!(
        snapshot.cache_creation_tokens,
        response.usage.cache_creation_tokens
    );
    assert_eq!(snapshot.output_tokens, 12);
    assert_eq!(client.budget_status(), Some(BudgetStatus::Ok));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/messages");
    assert_eq!(
        requests[0].headers.get("x-api-key").map(String::as_str),
        Some("sk-ant")
    );
    assert_eq!(
        requests[0]
            .headers
            .get("anthropic-version")
            .map(String::as_str),
        Some("2024-01-01")
    );
    assert_eq!(
        requests[0].headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    let body: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(body["model"], "claude-sonnet-4-5");
    assert_eq!(body["max_tokens"], 256);
    assert_eq!(body["temperature"], 0.2);
    assert_eq!(body["stream"], true);
    assert_eq!(
        body["system"],
        json!([{
            "type": "text",
            "text": "be brief",
            "cache_control": {"type": "ephemeral"},
        }])
    );
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": [{
            "type": "text",
            "text": "hi",
            "cache_control": {"type": "ephemeral"},
        }]}])
    );
}

#[tokio::test]
async fn budget_tracker_records_usage_and_reports_exceeded_without_failing() {
    let key_env = "OCODE_TEST_KEY_BUDGET";
    set_api_key(key_env, "sk-budget");
    let first = json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "one"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 100, "completion_tokens": 50}
    });
    let second = json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "two"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 800, "completion_tokens": 100}
    });
    let server = MockServer::start(vec![
        MockResponse::json(first.to_string()),
        MockResponse::json(second.to_string()),
    ])
    .await;
    let config = Arc::new(openai_config(&format!("{}/v1", server.base_url()), key_env));
    let budget = Arc::new(BudgetTracker::new(BudgetLimits {
        max_tokens: 1000,
        max_cost_usd: 100.0,
        warn_at_ratio: 0.8,
    }));
    let client = LlmClient::new(config).unwrap().with_budget(budget.clone());
    assert_eq!(client.budget_status(), Some(BudgetStatus::Ok));
    let first_response = client.complete("worker", request()).await.unwrap();
    assert_eq!(first_response.message.text(), "one");
    let snapshot = budget.snapshot();
    assert_eq!(snapshot.input_tokens, 100);
    assert_eq!(snapshot.output_tokens, 50);
    assert!((snapshot.estimated_cost_usd - 0.0002).abs() < 1e-9);
    assert_eq!(client.budget_status(), Some(BudgetStatus::Ok));
    let second_response = client.complete("worker", request()).await.unwrap();
    assert_eq!(second_response.message.text(), "two");
    assert_eq!(client.budget_status(), Some(BudgetStatus::Exceeded));
}

#[tokio::test]
async fn invalid_streamed_tool_arguments_return_llm_error() {
    let key_env = "OCODE_TEST_KEY_BAD_TOOL";
    set_api_key(key_env, "sk-tool");
    let fixture = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,",
        "\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",",
        "\"arguments\":\"{\\\"path\\\":\"}}]},",
        "\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let server = MockServer::start(vec![MockResponse::sse(fixture)]).await;
    let config = Arc::new(openai_config(&format!("{}/v1", server.base_url()), key_env));
    let client = LlmClient::new(config)
        .unwrap()
        .with_retry_base_delay(Duration::ZERO);
    let mut on_event = |_event: StreamEvent| {};
    let error = client
        .stream("worker", request(), &mut on_event)
        .await
        .unwrap_err();
    assert!(matches!(error, ocode_core::OcodeError::Llm(_)), "{error}");
    assert!(
        error.to_string().contains("invalid tool call arguments"),
        "{error}"
    );
}

#[tokio::test]
async fn missing_role_and_missing_api_key_are_config_errors() {
    let key_env = "OCODE_TEST_KEY_MISSING";
    // safety: unique test-only environment variable name.
    unsafe {
        std::env::remove_var(key_env);
    }
    let server = MockServer::start(Vec::new()).await;
    let config = Arc::new(openai_config(&format!("{}/v1", server.base_url()), key_env));
    let client = LlmClient::new(config).unwrap();
    let error = client.complete("missing", request()).await.unwrap_err();
    assert!(
        matches!(error, ocode_core::OcodeError::Config(_)),
        "{error}"
    );
    let error = client.complete("worker", request()).await.unwrap_err();
    assert!(
        matches!(error, ocode_core::OcodeError::Config(_)),
        "{error}"
    );
    assert!(server.requests().is_empty());
}

/// Answers each connection with raw byte fragments, then holds it open or closes it.
async fn fragment_server(
    fragments: Vec<Vec<u8>>,
    hang: bool,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let fragments = fragments.clone();
            tokio::spawn(async move {
                let _ = read_request(&mut socket).await;
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                let _ = socket.write_all(head.as_bytes()).await;
                for fragment in fragments {
                    let _ = socket.write_all(&fragment).await;
                    let _ = socket.flush().await;
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                if hang {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            });
        }
    });
    (format!("http://{addr}"), task)
}

fn client_for(config: Config) -> LlmClient {
    LlmClient::new(Arc::new(config))
        .unwrap()
        .with_retry_base_delay(Duration::ZERO)
}

fn text_chunk(text: &str) -> String {
    format!(
        "data: {}\n\n",
        json!({"choices": [{"delta": {"content": text}}]})
    )
}

const FINISH: &str =
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

fn ok_json(text: &str) -> MockResponse {
    MockResponse::json(
        json!({"choices": [{"message": {"content": text}, "finish_reason": "stop"}]}).to_string(),
    )
}

async fn stream_worker(
    client: &LlmClient,
    request: CompletionRequest,
) -> (
    ocode_core::Result<ocode_core::CompletionResponse>,
    Vec<StreamEvent>,
) {
    let mut events = Vec::new();
    let result = client
        .stream("worker", request, &mut |event| events.push(event))
        .await;
    (result, events)
}

fn with_effort(effort: Effort) -> CompletionRequest {
    CompletionRequest {
        effort: Some(effort),
        model: String::new(),
        ..request()
    }
}

#[tokio::test]
async fn utf8_and_events_split_across_reads_stream_intact() {
    set_api_key("OCODE_TEST_KEY_SPLIT", "sk");
    let payload = format!(
        "{}{FINISH}",
        text_chunk("\u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}")
    );
    let fragments = payload.into_bytes().chunks(3).map(<[u8]>::to_vec).collect();
    let (url, task) = fragment_server(fragments, false).await;
    let client = client_for(openai_config(&url, "OCODE_TEST_KEY_SPLIT"));
    let (result, _) = stream_worker(&client, request()).await;
    assert_eq!(
        result.unwrap().message.text(),
        "\u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}"
    );
    task.abort();
}

#[tokio::test]
async fn silent_stream_hits_the_idle_timeout() {
    set_api_key("OCODE_TEST_KEY_IDLE", "sk");
    let (url, task) = fragment_server(vec![text_chunk("partial").into_bytes()], true).await;
    let client = client_for(openai_config(&url, "OCODE_TEST_KEY_IDLE"))
        .with_timeouts(Duration::from_millis(200), Duration::from_secs(5));
    let (result, events) = stream_worker(&client, request()).await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("stream went silent for 200 ms"), "{error}");
    assert_eq!(events.len(), 1);
    task.abort();
}

#[tokio::test]
async fn truncated_stream_is_retried_only_before_output() {
    set_api_key("OCODE_TEST_KEY_TRUNC", "sk");
    let server = MockServer::start(vec![
        MockResponse::sse(": keepalive\n\n"),
        MockResponse::sse(format!("{}{FINISH}", text_chunk("whole"))),
        MockResponse::sse(text_chunk("cut")),
    ])
    .await;
    let client = client_for(openai_config(&server.base_url(), "OCODE_TEST_KEY_TRUNC"));
    let (result, _) = stream_worker(&client, request()).await;
    assert_eq!(result.unwrap().message.text(), "whole");
    let (result, _) = stream_worker(&client, request()).await;
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("before the response was complete"),
        "{error}"
    );
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn overloaded_stream_error_is_retried() {
    set_api_key("OCODE_TEST_KEY_OVERLOAD", "sk");
    let overloaded = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    let server = MockServer::start(vec![
        MockResponse::sse(overloaded),
        MockResponse::status(529, "Overloaded", r#"{"error":{"message":"Overloaded"}}"#),
        MockResponse::sse(ANTHROPIC_TEXT),
    ])
    .await;
    let client = client_for(anthropic_config(
        &server.base_url(),
        "OCODE_TEST_KEY_OVERLOAD",
    ));
    let (result, _) = stream_worker(&client, request()).await;
    assert_eq!(result.unwrap().message.text(), "Hello, world");
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn errors_never_repeat_the_key() {
    set_api_key("OCODE_TEST_KEY_LEAK", "sk-very-secret");
    let echo = r#"{"error":{"message":"Incorrect API key provided: sk-very-secret"}}"#;
    let server = MockServer::start(vec![
        MockResponse::status(401, "Unauthorized", echo),
        MockResponse::sse(format!("data: {echo}\n\n")),
        MockResponse::status(403, "Forbidden", echo),
    ])
    .await;
    let client = client_for(openai_config(&server.base_url(), "OCODE_TEST_KEY_LEAK"));
    let complete = client.complete("worker", request()).await.unwrap_err();
    let (stream, _) = stream_worker(&client, request()).await;
    let models = client.list_models("main").await.unwrap_err();
    for error in [complete, stream.unwrap_err(), models] {
        let error = error.to_string();
        assert!(!error.contains("sk-very-secret"), "{error}");
        assert!(error.contains("[redacted]"), "{error}");
    }
}

#[tokio::test]
async fn redirects_are_not_followed() {
    set_api_key("OCODE_TEST_KEY_REDIRECT", "sk");
    let target = MockServer::start(vec![ok_json("leaked")]).await;
    let server = MockServer::start(vec![
        MockResponse::status(307, "Temporary Redirect", "")
            .header("Location", &format!("{}/messages", target.base_url())),
    ])
    .await;
    let client = client_for(anthropic_config(
        &server.base_url(),
        "OCODE_TEST_KEY_REDIRECT",
    ));
    let error = client.complete("worker", request()).await.unwrap_err();
    assert!(error.to_string().contains("307"), "{error}");
    assert!(target.requests().is_empty());
}

#[tokio::test]
async fn refused_effort_is_dropped_once_and_remembered() {
    set_api_key("OCODE_TEST_KEY_REFUSE", "sk");
    let refusal = r#"{"error":{"message":"Unrecognized request argument: reasoning_effort"}}"#;
    let server = MockServer::start(vec![
        MockResponse::status(400, "Bad Request", refusal),
        ok_json("one"),
        ok_json("two"),
        ok_json("three"),
    ])
    .await;
    let client = client_for(openai_config(&server.base_url(), "OCODE_TEST_KEY_REFUSE"));
    for effort in [Effort::High, Effort::High, Effort::Low] {
        client
            .complete("worker", with_effort(effort))
            .await
            .unwrap();
    }
    let sent: Vec<Value> = server
        .requests()
        .iter()
        .map(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            body["reasoning_effort"].clone()
        })
        .collect();
    assert_eq!(
        sent,
        [json!("high"), Value::Null, Value::Null, json!("low")]
    );
}

#[tokio::test]
async fn unrelated_400_keeps_reasoning_fields_and_fails() {
    set_api_key("OCODE_TEST_KEY_UNRELATED", "sk");
    let server = MockServer::start(vec![MockResponse::status(
        400,
        "Bad Request",
        r#"{"error":{"message":"unknown model"}}"#,
    )])
    .await;
    let client = client_for(openai_config(
        &server.base_url(),
        "OCODE_TEST_KEY_UNRELATED",
    ));
    let error = client
        .complete("worker", with_effort(Effort::High))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unknown model"), "{error}");
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn thinking_request_and_redacted_blocks_survive_a_tool_turn() {
    set_api_key("OCODE_TEST_KEY_THINK", "sk");
    let first = [
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig-1"}}),
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "redacted_thinking", "data": "blob"}}),
        json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "t1", "name": "read"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect::<String>();
    let server = MockServer::start(vec![
        MockResponse::sse(first),
        MockResponse::sse(ANTHROPIC_TEXT),
    ])
    .await;
    let client = client_for(anthropic_config(&server.base_url(), "OCODE_TEST_KEY_THINK"));
    let mut request = with_effort(Effort::High);
    request.model = "claude-opus-5-6".into();
    let (result, _) = stream_worker(&client, request.clone()).await;
    request.messages.push(result.unwrap().message);
    request.messages.push(Message::new(
        Role::Tool,
        vec![ContentBlock::tool_result("t1", "ok", false)],
    ));
    stream_worker(&client, request).await.0.unwrap();

    let body: Value = serde_json::from_str(&server.requests()[1].body).unwrap();
    assert_eq!(
        body["thinking"],
        json!({"type": "adaptive", "display": "summarized"})
    );
    assert_eq!(body["output_config"], json!({"effort": "high"}));
    assert!(body.get("temperature").is_none());
    assert_eq!(body["max_tokens"], 256 + 16_384);
    assert_eq!(
        body["messages"][1]["content"][0],
        json!({"type": "thinking", "thinking": "", "signature": "sig-1"})
    );
    assert_eq!(
        body["messages"][1]["content"][1],
        json!({"type": "redacted_thinking", "data": "blob"})
    );
}

#[tokio::test]
async fn thinking_bound_to_another_conversation_is_left_out_on_retry() {
    set_api_key("OCODE_TEST_KEY_BOUND", "sk");
    let server = MockServer::start(vec![
        MockResponse::status(
            400,
            "Bad Request",
            r#"{"error":{"message":"messages.1.content.0: thinking block is bound to a different conversation"}}"#,
        ),
        MockResponse::sse(ANTHROPIC_TEXT),
    ])
    .await;
    let client = client_for(anthropic_config(&server.base_url(), "OCODE_TEST_KEY_BOUND"));
    let mut request = with_effort(Effort::Low);
    request.model = "claude-opus-5-6".into();
    request.messages.push(Message::new(
        Role::Assistant,
        vec![
            ContentBlock::Thinking {
                text: "old".into(),
                signature: Some("sig".into()),
            },
            ContentBlock::text("answer"),
        ],
    ));
    request.messages.push(Message::user("again"));
    stream_worker(&client, request).await.0.unwrap();
    let requests = server.requests();
    assert!(requests[0].body.contains("\"signature\""));
    assert!(!requests[1].body.contains("\"signature\""));
    assert!(requests[1].body.contains("\"output_config\""));
}

#[tokio::test]
async fn empty_key_env_sends_no_authorization() {
    let server = MockServer::start(vec![ok_json("local")]).await;
    let mut config = openai_config(&server.base_url(), "OCODE_TEST_KEY_UNUSED");
    config.providers.get_mut("main").unwrap().api_key_env = String::new();
    client_for(config)
        .complete("worker", request())
        .await
        .unwrap();
    assert!(!server.requests()[0].headers.contains_key("authorization"));
}

#[tokio::test]
async fn claude_cli_provider_is_a_clear_error() {
    let mut config = openai_config("http://127.0.0.1:9", "OCODE_TEST_KEY_UNUSED");
    config.providers.get_mut("main").unwrap().dialect = Dialect::ClaudeCli;
    let client = client_for(config);
    let complete = client.complete("worker", request()).await.unwrap_err();
    let (stream, _) = stream_worker(&client, request()).await;
    let models = client.list_models("main").await.unwrap_err();
    for error in [complete, stream.unwrap_err(), models] {
        assert!(error.to_string().contains("claude CLI"), "{error}");
    }
}

#[tokio::test]
async fn lists_openai_style_models() {
    set_api_key("OCODE_TEST_KEY_MODELS", "sk-models");
    let server = MockServer::start(vec![MockResponse::json(
        json!({"object": "list", "data": [
            {"id": "a/model", "name": "A Model", "context_length": 131_072},
            {"id": "models/gemini-x"},
            {"id": "g", "context_window": 8192}
        ]})
        .to_string(),
    )])
    .await;
    let client = client_for(openai_config(
        &format!("{}/v1/", server.base_url()),
        "OCODE_TEST_KEY_MODELS",
    ));
    let models = client.list_models("main").await.unwrap();
    let got: Vec<_> = models
        .iter()
        .map(|model| {
            (
                model.id.as_str(),
                model.display_name.as_str(),
                model.context_window,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("a/model", "A Model", Some(131_072)),
            ("gemini-x", "gemini-x", None),
            ("g", "g", Some(8192)),
        ]
    );
    let request = &server.requests()[0];
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("GET", "/v1/models")
    );
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-models")
    );
}

#[tokio::test]
async fn lists_anthropic_models_across_pages() {
    set_api_key("OCODE_TEST_KEY_PAGES", "sk-pages");
    let page = |id: &str, more: bool| {
        MockResponse::json(
            json!({
                "data": [{"id": id, "display_name": "Claude", "max_input_tokens": 1_000_000}],
                "has_more": more,
                "last_id": id,
            })
            .to_string(),
        )
    };
    let server = MockServer::start(vec![page("first", true), page("second", false)]).await;
    let client = client_for(anthropic_config(&server.base_url(), "OCODE_TEST_KEY_PAGES"));
    let models = client.list_models("main").await.unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[1].context_window, Some(1_000_000));
    let requests = server.requests();
    assert_eq!(requests[0].path, "/models?limit=1000");
    assert_eq!(requests[1].path, "/models?limit=1000&after_id=first");
    assert_eq!(
        requests[0].headers.get("x-api-key").map(String::as_str),
        Some("sk-pages")
    );
}

#[tokio::test]
async fn unreadable_model_list_is_a_clear_error() {
    set_api_key("OCODE_TEST_KEY_HTML", "sk");
    let server = MockServer::start(vec![MockResponse::json("<html>")]).await;
    let client = client_for(openai_config(&server.base_url(), "OCODE_TEST_KEY_HTML"));
    let error = client.list_models("main").await.unwrap_err().to_string();
    assert!(
        error.contains("cannot list models of provider \"main\""),
        "{error}"
    );
}

fn responses_config(base_url: &str, key_env: &str) -> Config {
    let mut config = openai_config(base_url, key_env);
    config.providers.get_mut("main").unwrap().dialect = Dialect::OpenaiResponses;
    config
}

fn sse(events: &[Value]) -> MockResponse {
    MockResponse::sse(
        events
            .iter()
            .map(|event| {
                let kind = event["type"].as_str().unwrap();
                format!("event: {kind}\ndata: {event}\n\n")
            })
            .collect::<String>(),
    )
}

fn responses_turn() -> (Vec<Value>, Value) {
    let reasoning = json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "blob",
        "summary": [{"type": "summary_text", "text": "Plan"}, {"type": "summary_text", "text": "Act"}]});
    let message = json!({"type": "message", "id": "msg_1", "role": "assistant", "phase": "commentary",
        "content": [{"type": "output_text", "text": "Reading"}]});
    let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_1",
        "name": "read", "arguments": "{\"path\":\"a\"}", "status": "completed"});
    let done = |index: u64, item: &Value| json!({"type": "response.output_item.done", "output_index": index, "item": item});
    let events = vec![
        json!({"type": "response.created", "response": {}}),
        json!({"type": "response.reasoning_summary_text.delta", "output_index": 0, "summary_index": 0, "delta": "Plan"}),
        json!({"type": "response.reasoning_summary_part.added", "output_index": 0, "summary_index": 1}),
        json!({"type": "response.reasoning_summary_text.delta", "output_index": 0, "summary_index": 1, "delta": "Act"}),
        done(0, &reasoning),
        json!({"type": "response.output_text.delta", "output_index": 1, "delta": "Reading"}),
        done(1, &message),
        json!({"type": "response.output_item.added", "output_index": 2, "item": {"type": "function_call", "call_id": "call_1", "name": "read", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "output_index": 2, "delta": "{\"path\":\"a\"}"}),
        done(2, &call),
        json!({"type": "response.completed", "response": {"status": "completed", "output": [],
            "usage": {"input_tokens": 100, "output_tokens": 7,
                "input_tokens_details": {"cached_tokens": 60, "cache_write_tokens": 10}}}}),
    ];
    (events, reasoning)
}

#[tokio::test]
async fn responses_streams_a_tool_turn_and_replays_it_statelessly() {
    set_api_key("OCODE_TEST_KEY_RESPONSES", "sk-resp");
    let (events, reasoning) = responses_turn();
    let server = MockServer::start(vec![
        sse(&events),
        MockResponse::json(
            json!({"status": "completed", "output": [{"type": "message", "content":
                [{"type": "output_text", "text": "done"}]}]})
            .to_string(),
        ),
    ])
    .await;
    let client = client_for(responses_config(
        &format!("{}/v1", server.base_url()),
        "OCODE_TEST_KEY_RESPONSES",
    ));
    let mut request = with_effort(Effort::High);
    request.tools = vec![ocode_core::ToolSpec {
        name: "read".into(),
        description: "read a file".into(),
        input_schema: json!({"type": "object"}),
    }];
    let (result, seen) = stream_worker(&client, request.clone()).await;
    let response = result.unwrap();
    assert_eq!(response.stop_reason, StopReason::ToolUse);
    assert_eq!(response.message.text(), "Reading");
    assert_eq!(response.message.tool_uses()[0].2, &json!({"path": "a"}));
    assert_eq!(response.usage.input_tokens, 30);
    assert_eq!(response.usage.cache_read_tokens, 60);
    assert_eq!(response.usage.cache_creation_tokens, 10);
    let thinking: String = seen
        .iter()
        .filter_map(|event| match event {
            StreamEvent::ThinkingDelta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thinking, "Plan\n\nAct");
    assert!(matches!(&response.message.content[0],
        ContentBlock::Thinking { text, .. } if text == "Plan\n\nAct"));

    request.messages.push(response.message);
    request.messages.push(Message::new(
        Role::Tool,
        vec![ContentBlock::tool_result("call_1", "contents", false)],
    ));
    let answer = client.complete("worker", request).await.unwrap();
    assert_eq!(answer.message.text(), "done");
    assert_eq!(answer.stop_reason, StopReason::EndTurn);

    let requests = server.requests();
    assert_eq!(requests[0].path, "/v1/responses");
    let body: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(body["store"], false);
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(body["instructions"], "be brief");
    assert_eq!(
        body["reasoning"],
        json!({"effort": "high", "summary": "auto"})
    );
    assert_eq!(body["max_output_tokens"], 256);
    assert_eq!(body["tools"][0]["strict"], false);
    assert_eq!(body["tools"][0]["name"], "read");
    assert_eq!(
        body["input"],
        json!([
            {"role": "user", "content": "hi"},
            reasoning,
            {"role": "assistant", "content": "Reading", "phase": "commentary"},
            {"type": "function_call", "call_id": "call_1", "name": "read", "arguments": "{\"path\":\"a\"}"},
            {"type": "function_call_output", "call_id": "call_1", "output": "contents"},
        ])
    );
}

#[tokio::test]
async fn responses_incomplete_output_stops_at_max_tokens() {
    set_api_key("OCODE_TEST_KEY_INCOMPLETE", "sk");
    let server = MockServer::start(vec![sse(&[
        json!({"type": "response.output_item.done", "output_index": 0, "item":
            {"type": "function_call", "call_id": "c", "name": "read", "arguments": "{\"pa", "status": "incomplete"}}),
        json!({"type": "response.incomplete", "response": {"status": "incomplete",
            "incomplete_details": {"reason": "max_output_tokens"}}}),
    ])])
    .await;
    let client = client_for(responses_config(
        &server.base_url(),
        "OCODE_TEST_KEY_INCOMPLETE",
    ));
    let response = stream_worker(&client, request()).await.0.unwrap();
    assert_eq!(response.stop_reason, StopReason::MaxTokens);
    assert!(response.message.content.is_empty());
}

#[tokio::test]
async fn responses_failures_are_reported_and_server_errors_retried() {
    set_api_key("OCODE_TEST_KEY_FAILED", "sk");
    let failed = |code: &str| {
        sse(&[json!({"type": "response.failed", "response":
            {"status": "failed", "error": {"code": code, "message": "boom"}}})])
    };
    let server = MockServer::start(vec![
        failed("server_error"),
        sse(&[json!({"type": "error", "code": "rate_limit_exceeded", "message": "slow"})]),
        failed("invalid_prompt"),
    ])
    .await;
    let client = client_for(responses_config(
        &server.base_url(),
        "OCODE_TEST_KEY_FAILED",
    ));
    let error = stream_worker(&client, request()).await.0.unwrap_err();
    assert!(
        error.to_string().contains("invalid_prompt: boom"),
        "{error}"
    );
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn responses_refused_summary_keeps_the_effort() {
    set_api_key("OCODE_TEST_KEY_SUMMARY", "sk");
    let ok = || MockResponse::json(json!({"status": "completed", "output": []}).to_string());
    let server = MockServer::start(vec![
        MockResponse::status(
            400,
            "Bad Request",
            r#"{"error":{"message":"Your organization must be verified to generate reasoning summaries"}}"#,
        ),
        ok(),
        ok(),
    ])
    .await;
    let client = client_for(responses_config(
        &server.base_url(),
        "OCODE_TEST_KEY_SUMMARY",
    ));
    for _ in 0..2 {
        client
            .complete("worker", with_effort(Effort::Low))
            .await
            .unwrap();
    }
    for request in &server.requests()[1..] {
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["reasoning"], json!({"effort": "low"}));
    }
}
