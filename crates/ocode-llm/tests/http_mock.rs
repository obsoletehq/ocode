use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ocode_config::Config;
use ocode_core::{
    BudgetLimits, BudgetStatus, BudgetTracker, CompletionRequest, Message, StopReason,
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
    Config::from_toml_str("", &toml).unwrap()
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
    Config::from_toml_str("", &toml).unwrap()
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
        json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]}])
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
