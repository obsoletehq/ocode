//! The manager against an in-process streamable HTTP server.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use futures_util::StreamExt;
use ocode_config::McpServerConfig;
use ocode_mcp::{CallOptions, McpManager, McpOptions, McpState};
use serde_json::{Value, json};
use tokio::sync::broadcast;

#[derive(Clone, Copy, PartialEq)]
enum Era {
    Modern,
    Legacy,
}

struct Seen {
    method: Method,
    headers: HeaderMap,
    body: Value,
}

#[derive(Clone)]
struct Fake {
    era: Era,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// Session ids handed out; only the newest is valid.
    sessions: Arc<Mutex<u32>>,
    tools: Arc<Mutex<Vec<Value>>>,
    push: broadcast::Sender<String>,
}

impl Fake {
    fn new(era: Era) -> Self {
        let tools = [
            "echo", "stream", "resume", "ask", "expire", "slow", "hang", "region", "big", "moved",
        ]
        .map(|name| {
            let mut tool = json!({"name": name, "inputSchema": {"type": "object"}});
            if name == "region" {
                tool["inputSchema"]["properties"] =
                    json!({"region": {"type": "string", "x-mcp-header": "Region"}});
            }
            tool
        })
        .to_vec();
        Self {
            era,
            seen: Arc::default(),
            sessions: Arc::default(),
            tools: Arc::new(Mutex::new(tools)),
            push: broadcast::channel(16).0,
        }
    }

    async fn serve(&self) -> String {
        let app = Router::new()
            .route("/mcp", any(handle))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{address}/mcp")
    }

    /// Serves from a runtime of its own, so that stopping closes every connection.
    fn serve_until(&self, stop: tokio::sync::oneshot::Receiver<()>) -> String {
        let app = Router::new()
            .route("/mcp", any(handle))
            .with_state(self.clone());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                tokio::select! {
                    _ = axum::serve(listener, app) => {}
                    _ = stop => {}
                }
            });
        });
        format!("http://{address}/mcp")
    }

    fn requests(&self, rpc_method: &str) -> Vec<(HeaderMap, Value)> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|seen| seen.body["method"] == rpc_method)
            .map(|seen| (seen.headers.clone(), seen.body.clone()))
            .collect()
    }
}

fn reply(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn text(id: &Value, text: &str) -> Value {
    reply(id, json!({"content": [{"type": "text", "text": text}]}))
}

fn json_response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        value.to_string(),
    )
        .into_response()
}

fn sse(body: Body) -> Response {
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

fn event(message: &Value) -> String {
    format!(": keep-alive\r\nevent: message\r\ndata: {message}\r\n\r\n")
}

fn open_stream(first: String, push: broadcast::Receiver<String>) -> Response {
    let rest = futures_util::stream::unfold(push, |mut push| async move {
        let message = push.recv().await.ok()?;
        Some((Ok::<_, Infallible>(Bytes::from(message)), push))
    });
    let first = futures_util::stream::once(async move { Ok(Bytes::from(first)) });
    sse(Body::from_stream(first.chain(rest)))
}

async fn handle(
    State(fake): State<Fake>,
    method: Method,
    headers: HeaderMap,
    body: String,
) -> Response {
    let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    fake.seen.lock().unwrap().push(Seen {
        method: method.clone(),
        headers: headers.clone(),
        body: body.clone(),
    });
    if headers
        .get("authorization")
        .is_none_or(|v| v != "Bearer ocode-mcp")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let legacy = fake.era == Era::Legacy;
    if method == Method::GET {
        if let Some(last) = headers.get("last-event-id") {
            assert_eq!(last, "ev-1");
            // The answer to the call whose stream broke.
            let id = fake.requests("tools/call").last().unwrap().1["id"].clone();
            return sse(Body::from(event(&text(&id, "resumed"))));
        }
        return if legacy {
            open_stream(": open\n\n".into(), fake.push.subscribe())
        } else {
            StatusCode::METHOD_NOT_ALLOWED.into_response()
        };
    }
    if method == Method::DELETE {
        return StatusCode::OK.into_response();
    }
    let id = body["id"].clone();
    let rpc = body["method"].as_str().unwrap_or_default();
    let params = &body["params"];
    if legacy {
        if rpc == "server/discover" {
            return (StatusCode::BAD_REQUEST, "no session").into_response();
        }
        if rpc != "initialize" {
            let current = format!("s{}", fake.sessions.lock().unwrap());
            if headers
                .get("mcp-session-id")
                .is_none_or(|v| v != current.as_str())
            {
                return StatusCode::NOT_FOUND.into_response();
            }
        }
    }
    if id.is_null() || rpc.is_empty() {
        return StatusCode::ACCEPTED.into_response();
    }
    match rpc {
        "server/discover" => json_response(
            StatusCode::OK,
            reply(
                &id,
                json!({"resultType": "complete", "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {"listChanged": true}}}),
            ),
        ),
        "initialize" => {
            let mut sessions = fake.sessions.lock().unwrap();
            *sessions += 1;
            let mut response = json_response(
                StatusCode::OK,
                reply(
                    &id,
                    json!({"protocolVersion": "2025-11-25",
                    "capabilities": {"tools": {"listChanged": true}},
                    "serverInfo": {"name": "fake", "version": "1"},
                    "instructions": "http instructions"}),
                ),
            );
            response
                .headers_mut()
                .insert("mcp-session-id", format!("s{sessions}").parse().unwrap());
            response
        }
        "subscriptions/listen" => {
            let ack = json!({"jsonrpc": "2.0",
                "method": "notifications/subscriptions/acknowledged", "params": {}});
            open_stream(event(&ack), fake.push.subscribe())
        }
        "ping" => json_response(StatusCode::OK, reply(&id, json!({}))),
        "tools/list" => {
            let tools = fake.tools.lock().unwrap().clone();
            json_response(StatusCode::OK, reply(&id, json!({"tools": tools})))
        }
        "tools/call" => call(&fake, &id, params),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

fn call(fake: &Fake, id: &Value, params: &Value) -> Response {
    let ok = |value: Value| json_response(StatusCode::OK, value);
    match params["name"].as_str().unwrap() {
        "echo" => ok(text(id, params["arguments"]["text"].as_str().unwrap_or(""))),
        "region" => ok(text(id, "routed")),
        "stream" => {
            let progress = json!({"jsonrpc": "2.0", "method": "notifications/progress",
                "params": {"progressToken": params["_meta"]["progressToken"], "progress": 1}});
            sse(Body::from(event(&progress) + &event(&text(id, "streamed"))))
        }
        "resume" => sse(Body::from("retry: 10\nid: ev-1\ndata: \n\n")),
        "ask" => {
            let ask = json!({"jsonrpc": "2.0", "id": "q", "method": "elicitation/create",
                "params": {}});
            sse(Body::from(event(&ask) + &event(&text(id, "asked"))))
        }
        "expire" => {
            // Forget every session before answering the next request.
            *fake.sessions.lock().unwrap() += 1;
            ok(text(id, "expired"))
        }
        "slow" | "hang" => sse(Body::from_stream(futures_util::stream::pending::<
            Result<Bytes, Infallible>,
        >())),
        "big" => ok(text(id, &"x".repeat(100_000))),
        "moved" => (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, "http://127.0.0.1:1/elsewhere")],
        )
            .into_response(),
        _ => ok(json!({"jsonrpc": "2.0", "id": id,
            "error": {"code": -32602, "message": "Unknown tool"}})),
    }
}

fn config(url: &str) -> McpServerConfig {
    McpServerConfig {
        url: Some(url.to_string()),
        headers: BTreeMap::from([(
            "Authorization".to_string(),
            "Bearer ${CARGO_PKG_NAME}".to_string(),
        )]),
        ..McpServerConfig::default()
    }
}

async fn connect(fake: &Fake) -> McpManager {
    let url = fake.serve().await;
    let servers = BTreeMap::from([("web".to_string(), config(&url))]);
    let options = McpOptions {
        call_timeout: Duration::from_secs(5),
        max_message_bytes: 50_000,
        ..McpOptions::default()
    };
    McpManager::connect_with(&servers, options).await.unwrap()
}

async fn call_text(manager: &McpManager, tool: &str, args: Value) -> String {
    manager.call("web", tool, args).await.unwrap().content
}

async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

async fn refresh_on_list_changed(fake: &Fake, manager: &McpManager) {
    fake.tools
        .lock()
        .unwrap()
        .push(json!({"name": "added", "inputSchema": {"type": "object"}}));
    let note = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
    eventually("the new tool", || {
        // Sent again until the notification stream is open.
        let _ = fake.push.send(event(&note));
        manager.tools().iter().any(|tool| tool.name == "added")
    })
    .await;
}

#[tokio::test]
async fn modern_requests_carry_their_headers_and_meta() {
    let fake = Fake::new(Era::Modern);
    let manager = connect(&fake).await;
    assert_eq!(manager.status()[0].state, McpState::Connected);
    assert_eq!(
        call_text(&manager, "echo", json!({"text": "hi"})).await,
        "hi"
    );
    assert_eq!(
        call_text(&manager, "region", json!({"region": "eu-ß"})).await,
        "routed"
    );
    assert!(fake.requests("initialize").is_empty());
    let (headers, body) = fake.requests("tools/call").pop().unwrap();
    assert_eq!(headers["mcp-protocol-version"], "2026-07-28");
    assert_eq!(headers["mcp-method"], "tools/call");
    assert_eq!(headers["mcp-name"], "region");
    assert_eq!(headers["mcp-param-region"], "=?base64?ZXUtw58=?=");
    assert_eq!(headers["accept"], "application/json, text/event-stream");
    assert_eq!(
        body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        "2026-07-28"
    );
    assert!(body["params"]["_meta"]["progressToken"].is_u64());
    manager.ping("web").await.unwrap();
    refresh_on_list_changed(&fake, &manager).await;
}

#[tokio::test]
async fn legacy_sessions_stream_resume_and_reinitialize() {
    let fake = Fake::new(Era::Legacy);
    let manager = connect(&fake).await;
    assert_eq!(
        manager.status()[0].state,
        McpState::Connected,
        "{:?}",
        manager.status()
    );
    assert_eq!(manager.instructions()[0].1, "http instructions");

    let (sender, mut updates) = tokio::sync::mpsc::unbounded_channel();
    let options = CallOptions {
        progress: Some(sender),
        ..CallOptions::default()
    };
    let streamed = manager
        .call_with("web", "stream", json!({}), options)
        .await
        .unwrap();
    assert_eq!(streamed.content, "streamed");
    assert_eq!(updates.recv().await.unwrap().progress, 1.0);
    let (headers, _) = fake.requests("tools/call").pop().unwrap();
    assert_eq!(headers["mcp-session-id"], "s1");
    assert_eq!(headers["mcp-protocol-version"], "2025-11-25");

    assert_eq!(call_text(&manager, "resume", json!({})).await, "resumed");

    assert_eq!(call_text(&manager, "ask", json!({})).await, "asked");
    let refused = fake
        .seen
        .lock()
        .unwrap()
        .iter()
        .any(|seen| seen.body["id"] == "q" && seen.body["error"]["code"] == -32601);
    assert!(refused);

    refresh_on_list_changed(&fake, &manager).await;

    call_text(&manager, "expire", json!({})).await;
    // Both find the session gone; it is opened again once.
    let (first, second) = tokio::join!(
        call_text(&manager, "echo", json!({"text": "again"})),
        call_text(&manager, "echo", json!({"text": "twice"})),
    );
    assert_eq!((first.as_str(), second.as_str()), ("again", "twice"));
    assert_eq!(fake.requests("initialize").len(), 2);

    let timed_out = manager
        .call_with(
            "web",
            "hang",
            json!({}),
            CallOptions {
                timeout: Some(Duration::from_millis(200)),
                ..CallOptions::default()
            },
        )
        .await;
    assert!(timed_out.is_err());
    eventually("the cancellation", || {
        !fake.requests("notifications/cancelled").is_empty()
    })
    .await;

    manager.shutdown().await;
    assert!(
        fake.seen
            .lock()
            .unwrap()
            .iter()
            .any(|seen| seen.method == Method::DELETE)
    );
}

#[tokio::test]
async fn failures_are_bounded_readable_and_leak_nothing() {
    let fake = Fake::new(Era::Modern);
    let manager = connect(&fake).await;
    let error = |tool: &'static str| {
        let manager = &manager;
        async move {
            manager
                .call("web", tool, json!({}))
                .await
                .unwrap_err()
                .to_string()
        }
    };
    assert!(error("big").await.contains("larger than"));
    assert!(error("moved").await.contains("307"));

    let url = fake.serve().await;
    let mut wrong = config(&url);
    wrong
        .headers
        .insert("Authorization".into(), "Bearer not-the-token".into());
    // Nothing listens on the discard port.
    let mut unreachable = config("http://127.0.0.1:9/mcp?key=topsecret");
    unreachable.headers.clear();
    let mut unset = config(&url);
    unset
        .headers
        .insert("X-Key".into(), "${OCODE_MCP_TEST_UNSET}".into());
    let servers = BTreeMap::from([
        ("wrong".to_string(), wrong),
        ("unreachable".to_string(), unreachable),
        ("unset".to_string(), unset),
    ]);
    let manager = McpManager::connect(&servers).await.unwrap();
    let errors: BTreeMap<_, _> = manager
        .status()
        .into_iter()
        .map(|status| (status.name, status.error.unwrap()))
        .collect();
    assert!(
        errors["wrong"].contains("authentication failed"),
        "{errors:?}"
    );
    assert!(errors["unreachable"].contains("cannot reach"), "{errors:?}");
    assert!(
        errors["unset"].contains("OCODE_MCP_TEST_UNSET"),
        "{errors:?}"
    );
    assert!(!format!("{errors:?}").contains("topsecret"));
    assert!(!format!("{errors:?}").contains("not-the-token"));
}

#[tokio::test]
async fn a_server_that_goes_away_is_retried_once_and_reported() {
    let fake = Fake::new(Era::Modern);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let url = fake.serve_until(stopped);
    let servers = BTreeMap::from([("web".to_string(), config(&url))]);
    let options = McpOptions {
        reconnect_backoff: Duration::from_millis(20),
        ..McpOptions::default()
    };
    let manager = McpManager::connect_with(&servers, options).await.unwrap();
    stop.send(()).unwrap();
    // Only a refused connection counts as gone, so calls go on until one is.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let _ = manager.call("web", "echo", json!({})).await;
            let status = manager.status().remove(0);
            if status.state == McpState::Failed
                && status.error.unwrap().contains("reconnect failed")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the failed reconnect");
    assert!(manager.tools().is_empty());
}
