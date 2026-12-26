//! Streamable HTTP: one POST per message, answered with JSON or an event stream.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use ocode_config::McpServerConfig;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Response, StatusCode, Url};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::protocol::{self, RpcError};
use crate::secrets::Secrets;
use crate::transport::{Failure, Inbound, lock};

const SESSION_HEADER: &str = "mcp-session-id";
const VERSION_HEADER: &str = "mcp-protocol-version";
const RESUME_ATTEMPTS: usize = 3;
const SIDE_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// What the negotiation settled, sent along with every later message.
#[derive(Debug, Default, Clone)]
struct Negotiated {
    version: Option<String>,
    modern: bool,
    session: Option<String>,
}

pub(crate) struct HttpTransport {
    inner: Arc<Inner>,
    next_id: AtomicU64,
}

struct Inner {
    client: reqwest::Client,
    url: Url,
    secrets: Secrets,
    inbound: Arc<Inbound>,
    negotiated: Mutex<Negotiated>,
    lost: Mutex<Option<String>>,
    /// Cancelled once the server cannot be reached.
    closed: CancellationToken,
    /// Cancelled to end background streams.
    closing: CancellationToken,
    max_message: usize,
    /// The background notification stream, replaced when a session is reopened.
    listener: Mutex<Option<tokio::task::AbortHandle>>,
}

/// Legacy servers keep working after a disconnect, so they are told explicitly.
struct Abandon<'a> {
    inner: &'a Arc<Inner>,
    id: u64,
    armed: bool,
}

impl Drop for Abandon<'_> {
    fn drop(&mut self) {
        if !self.armed || lock(&self.inner.negotiated).modern {
            return;
        }
        let inner = Arc::clone(self.inner);
        let message = protocol::notification(
            "notifications/cancelled",
            json!({"requestId": self.id, "reason": "the client stopped waiting"}),
        );
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { inner.send_one_way(message).await });
        }
    }
}

impl HttpTransport {
    pub fn new(
        config: &McpServerConfig,
        url: &str,
        secrets: &mut Secrets,
        inbound: Arc<Inbound>,
        max_message: usize,
    ) -> std::result::Result<Self, String> {
        let url = Url::parse(url).map_err(|error| format!("invalid url: {error}"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("the url must start with http:// or https://".into());
        }
        let expanded = secrets.expand(&config.headers, |name| std::env::var(name).ok())?;
        let mut headers = HeaderMap::new();
        for (name, value) in expanded {
            let header: HeaderName = name
                .parse()
                .map_err(|_| format!("invalid header name {name:?}"))?;
            let mut value = HeaderValue::from_str(&value)
                .map_err(|_| format!("header {name} has a value HTTP cannot carry"))?;
            value.set_sensitive(true);
            headers.insert(header, value);
        }
        let mut builder = reqwest::Client::builder()
            .default_headers(headers)
            // A redirect could carry the configured headers to another host.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10));
        let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if loopback {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|error| format!("cannot set up HTTP: {}", error.without_url()))?;
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                url,
                secrets: secrets.clone(),
                inbound,
                negotiated: Mutex::default(),
                lost: Mutex::default(),
                closed: CancellationToken::new(),
                closing: CancellationToken::new(),
                max_message,
                listener: Mutex::default(),
            }),
            next_id: AtomicU64::new(1),
        })
    }

    pub fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn set_version(&self, version: &str, modern: bool) {
        let mut negotiated = lock(&self.inner.negotiated);
        negotiated.version = Some(version.to_string());
        negotiated.modern = modern;
    }

    pub fn session_id(&self) -> Option<String> {
        lock(&self.inner.negotiated).session.clone()
    }

    pub fn forget_session(&self) {
        *lock(&self.inner.negotiated) = Negotiated::default();
    }

    pub async fn request(
        &self,
        id: u64,
        method: &str,
        params: Value,
        extra: &[(String, String)],
    ) -> std::result::Result<Value, Failure> {
        let mut abandon = Abandon {
            inner: &self.inner,
            id,
            armed: method != "initialize" && method != "server/discover",
        };
        let result = self.inner.exchange(id, method, params, extra).await;
        abandon.armed = false;
        result
    }

    pub async fn notify(&self, method: &str, params: Value) {
        self.inner
            .send_one_way(protocol::notification(method, params))
            .await;
    }

    /// Reads server notifications for as long as the connection lives.
    pub fn listen(&self, request: Option<(u64, Value)>) {
        let inner = Arc::clone(&self.inner);
        let task = tokio::spawn(async move {
            let closing = inner.closing.clone();
            tokio::select! {
                () = closing.cancelled() => {}
                () = inner.listen(request) => {}
            }
        });
        if let Some(previous) = lock(&self.inner.listener).replace(task.abort_handle()) {
            previous.abort();
        }
    }

    pub async fn closed(&self) {
        self.inner.closed.cancelled().await;
    }

    pub fn lost_reason(&self) -> Option<String> {
        lock(&self.inner.lost).clone()
    }

    pub async fn close(&self) {
        self.inner.closing.cancel();
        let has_session = lock(&self.inner.negotiated).session.is_some();
        if has_session && !self.inner.closed.is_cancelled() {
            let request = self
                .inner
                .headers(self.inner.client.delete(self.inner.url.clone()));
            let _ = tokio::time::timeout(SIDE_REQUEST_TIMEOUT, request.send()).await;
        }
    }
}

impl Drop for HttpTransport {
    fn drop(&mut self) {
        self.inner.closing.cancel();
    }
}

impl Inner {
    fn headers(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let negotiated = lock(&self.negotiated).clone();
        if let Some(version) = negotiated.version {
            request = request.header(VERSION_HEADER, version);
        }
        if let Some(session) = negotiated.session {
            request = request.header(SESSION_HEADER, session);
        }
        request
    }

    fn post(&self, message: &Value) -> reqwest::RequestBuilder {
        self.headers(self.client.post(self.url.clone()))
            .header(ACCEPT, "application/json, text/event-stream")
            .header(CONTENT_TYPE, "application/json")
            .body(message.to_string())
    }

    async fn send_one_way(&self, message: Value) {
        // Nothing waits for an answer, so a failure has nobody to tell.
        let _ = tokio::time::timeout(SIDE_REQUEST_TIMEOUT, self.post(&message).send()).await;
    }

    /// Turns a transport error into a failure, marking the server unreachable if it is.
    fn network(&self, error: reqwest::Error) -> Failure {
        let connect = error.is_connect();
        let mut source = std::error::Error::source(&error);
        let mut text = error.to_string();
        while let Some(cause) = source {
            text = format!("{text}: {cause}");
            source = cause.source();
        }
        // reqwest puts the URL, query string and all, into its messages.
        let text = self
            .secrets
            .redact(&text.replace(self.url.as_str(), "<url>"));
        if connect {
            let reason = format!("cannot reach the server: {text}");
            *lock(&self.lost) = Some(reason.clone());
            self.closed.cancel();
            Failure::Lost(reason)
        } else {
            Failure::Other(format!("HTTP request failed: {text}"))
        }
    }

    async fn exchange(
        &self,
        id: u64,
        method: &str,
        params: Value,
        extra: &[(String, String)],
    ) -> std::result::Result<Value, Failure> {
        let (modern, had_session) = {
            let negotiated = lock(&self.negotiated);
            (negotiated.modern, negotiated.session.is_some())
        };
        let name = params["name"].as_str().map(str::to_string);
        let message = protocol::request(id, method, params);
        let mut request = self.post(&message);
        if modern {
            request = request.header("mcp-method", method);
            if method == "tools/call"
                && let Some(name) = name
            {
                request = request.header("mcp-name", header_value(&name));
            }
            for (header, value) in extra {
                request = request.header(header.as_str(), header_value(value));
            }
        }
        let response = request.send().await.map_err(|error| self.network(error))?;
        let status = response.status();
        if !status.is_success() {
            // Judged by what this request carried: another one may be reopening the session.
            if status == StatusCode::NOT_FOUND && had_session {
                return Err(Failure::SessionExpired);
            }
            return Err(self.refusal(status, response).await);
        }
        if method == "initialize"
            && let Some(session) = response.headers().get(SESSION_HEADER)
            && let Ok(session) = session.to_str()
        {
            lock(&self.negotiated).session = Some(session.to_string());
        }
        if is_event_stream(&response) {
            return self.stream_reply(id, response).await;
        }
        let body = self.read_body(response).await?;
        let message: Value = serde_json::from_slice(&body)
            .map_err(|_| Failure::Other("the server sent an invalid response".into()))?;
        self.answer(&message, id)
            .await
            .unwrap_or_else(|| Err(Failure::Other("the server did not answer".into())))
    }

    async fn refusal(&self, status: StatusCode, response: Response) -> Failure {
        let body = self.read_body(response).await.unwrap_or_default();
        match serde_json::from_slice::<Value>(&body) {
            Ok(message) if message["error"]["code"].is_i64() => {
                let mut error = RpcError::from_value(&message["error"]);
                error.message = self.secrets.redact(&error.message);
                Failure::Rpc(error)
            }
            _ => Failure::Status(status.as_u16()),
        }
    }

    async fn read_body(&self, response: Response) -> std::result::Result<Vec<u8>, Failure> {
        let mut body = Vec::new();
        let mut chunks = response.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|error| self.network(error))?;
            if body.len() + chunk.len() > self.max_message {
                return Err(self.too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    fn too_large(&self) -> Failure {
        Failure::Other(format!(
            "the server sent a message larger than {} bytes",
            self.max_message
        ))
    }

    /// Handles one message; returns the outcome when it answers request `id`.
    async fn answer(&self, message: &Value, id: u64) -> Option<Result<Value, Failure>> {
        if let Some(method) = message["method"].as_str() {
            match message.get("id") {
                // Only legacy servers send requests, and they expect the answer in a new POST.
                Some(request) => self.send_one_way(protocol::reply(request, method)).await,
                None => self.inbound.notification(method, &message["params"]),
            }
            return None;
        }
        if message["id"].as_u64() != Some(id) {
            return None;
        }
        Some(match message.get("error") {
            Some(error) => Err(Failure::Rpc(RpcError::from_value(error))),
            None => Ok(message["result"].clone()),
        })
    }

    /// Reads the stream of one request, resuming it if the server gave event ids.
    async fn stream_reply(&self, id: u64, response: Response) -> Result<Value, Failure> {
        let mut events = Events::new(response, self.max_message);
        let mut attempts = 0;
        loop {
            match events.next().await {
                Ok(Some(data)) => {
                    let Ok(message) = serde_json::from_str::<Value>(&data) else {
                        continue;
                    };
                    if let Some(outcome) = self.answer(&message, id).await {
                        return outcome;
                    }
                    continue;
                }
                Err(StreamError::TooLarge) => return Err(self.too_large()),
                Ok(None) | Err(StreamError::Broken) => {}
            }
            let modern = lock(&self.negotiated).modern;
            let resumable = !modern && attempts < RESUME_ATTEMPTS;
            let Some(last) = events.last_id.clone().filter(|_| resumable) else {
                return Err(Failure::Other(
                    "the server closed the stream before answering".into(),
                ));
            };
            attempts += 1;
            tokio::time::sleep(events.retry).await;
            let response = self
                .get_stream(Some(&last))
                .await
                .ok_or_else(|| Failure::Other("the stream could not be resumed".into()))?;
            events.resume(response);
        }
    }

    async fn get_stream(&self, last_event: Option<&str>) -> Option<Response> {
        let mut request = self
            .headers(self.client.get(self.url.clone()))
            .header(ACCEPT, "text/event-stream");
        if let Some(last_event) = last_event {
            request = request.header("last-event-id", last_event);
        }
        let response = request.send().await.ok()?;
        (response.status().is_success() && is_event_stream(&response)).then_some(response)
    }

    /// `request` is `subscriptions/listen`; without it, the legacy GET stream. A stream that
    /// ends is opened again until the server refuses.
    async fn listen(&self, request: Option<(u64, Value)>) {
        let message =
            request.map(|(id, params)| protocol::request(id, "subscriptions/listen", params));
        let mut last_id: Option<String> = None;
        loop {
            let response = match &message {
                Some(message) => {
                    let request = self
                        .post(message)
                        .header("mcp-method", "subscriptions/listen");
                    match request.send().await {
                        Ok(response) if response.status().is_success() => Some(response),
                        _ => None,
                    }
                }
                None => self.get_stream(last_id.as_deref()).await,
            };
            let Some(response) = response else { return };
            let mut events = Events::new(response, self.max_message);
            while let Ok(Some(data)) = events.next().await {
                if let Ok(message) = serde_json::from_str::<Value>(&data) {
                    let _ = self.answer(&message, 0).await;
                }
            }
            last_id = events.last_id.take().or(last_id);
            tokio::time::sleep(events.retry.max(Duration::from_secs(1))).await;
        }
    }
}

/// Values HTTP cannot carry as they are travel base64 encoded.
fn header_value(value: &str) -> String {
    let plain = value.bytes().all(|byte| (0x20..0x7f).contains(&byte))
        && value.trim() == value
        && !value.starts_with("=?base64?");
    if plain {
        value.to_string()
    } else {
        format!("=?base64?{}?=", base64(value.as_bytes()))
    }
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let group = chunk.iter().enumerate().fold(0u32, |group, (i, byte)| {
            group | u32::from(*byte) << (16 - 8 * i)
        });
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(group >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn is_event_stream(response: &Response) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

enum StreamError {
    TooLarge,
    Broken,
}

/// Server-sent events, bounded in size.
struct Events {
    stream: BoxStream<'static, reqwest::Result<Vec<u8>>>,
    buffer: VecDeque<u8>,
    /// Bytes of the buffer already known to hold no newline.
    scanned: usize,
    data: String,
    last_id: Option<String>,
    retry: Duration,
    limit: usize,
}

impl Events {
    fn new(response: Response, limit: usize) -> Self {
        Self {
            stream: chunks(response),
            buffer: VecDeque::new(),
            scanned: 0,
            data: String::new(),
            last_id: None,
            retry: Duration::from_millis(500),
            limit,
        }
    }

    fn resume(&mut self, response: Response) {
        self.stream = chunks(response);
        self.buffer.clear();
        self.scanned = 0;
        self.data.clear();
    }

    /// The data of the next event, or `None` at the end of the stream.
    async fn next(&mut self) -> Result<Option<String>, StreamError> {
        loop {
            while let Some(offset) = self
                .buffer
                .iter()
                .skip(self.scanned)
                .position(|byte| *byte == b'\n')
            {
                let end = self.scanned + offset;
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                self.scanned = 0;
                if let Some(data) = self.line(&String::from_utf8_lossy(&line[..end])) {
                    return Ok(Some(data));
                }
            }
            self.scanned = self.buffer.len();
            if self.buffer.len() + self.data.len() > self.limit {
                return Err(StreamError::TooLarge);
            }
            match self.stream.next().await {
                Some(Ok(chunk)) => self.buffer.extend(chunk),
                Some(Err(_)) => return Err(StreamError::Broken),
                None => return Ok(None),
            }
        }
    }

    fn line(&mut self, line: &str) -> Option<String> {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            let data = std::mem::take(&mut self.data);
            return (!data.is_empty()).then_some(data);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
            }
            "id" => self.last_id = Some(value.to_string()),
            "retry" => {
                if let Ok(millis) = value.parse::<u64>() {
                    self.retry = Duration::from_millis(millis.min(5000));
                }
            }
            _ => {}
        }
        None
    }
}

fn chunks(response: Response) -> BoxStream<'static, reqwest::Result<Vec<u8>>> {
    response
        .bytes_stream()
        .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
        .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_header_values_are_encoded() {
        assert_eq!(header_value("get_weather"), "get_weather");
        assert_eq!(header_value("é"), "=?base64?w6k=?=");
        assert_eq!(header_value(" a"), "=?base64?IGE=?=");
        assert_eq!(header_value("a\nb"), "=?base64?YQpi?=");
    }
}
