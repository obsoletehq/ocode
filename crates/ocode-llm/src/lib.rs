//! LLM adapters for OpenAI and Anthropic dialects: streaming, retries, budgets, and compaction.

mod anthropic;
pub mod compaction;
mod models;
mod openai;
mod presets;
mod responses;
mod sse;
mod thinking;

use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use ocode_config::{Config, Dialect, ProviderConfig, RoleConfig};
use ocode_core::{
    BudgetStatus, BudgetTracker, CompletionRequest, CompletionResponse, OcodeError, Result,
    StopReason, Usage,
};
use serde_json::Value;

pub use crate::models::ModelInfo;
pub use crate::presets::{ProviderPreset, presets};
use crate::sse::{SseEvent, SseParser};

const MAX_ATTEMPTS: u32 = 3;
const MAX_RETRY_AFTER_SECS: u64 = 30;
const DEFAULT_RETRY_BASE_DELAY: Duration = Duration::from_millis(250);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest silence inside a stream. Providers send keep-alives while they think.
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
/// Non-streaming answers arrive all at once, and local servers may load a model first.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_MODEL_PAGES: usize = 20;
const ERROR_BODY_SNIPPET_CHARS: usize = 512;

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: String,
    },
    Usage(Usage),
    Done(StopReason),
}

pub struct LlmClient {
    config: Arc<Config>,
    http: reqwest::Client,
    budget: Option<Arc<BudgetTracker>>,
    retry_base_delay: Duration,
    idle_timeout: Duration,
    request_timeout: Duration,
    /// Endpoint, model and effort whose thinking fields the server has refused.
    refused_reasoning: Mutex<HashSet<String>>,
}

/// What varies between attempts at one request.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RequestOptions {
    pub stream: bool,
    /// Send thinking and effort fields.
    pub reasoning: bool,
    /// Send back thinking blocks from earlier turns.
    pub history_thinking: bool,
    /// Ask for reasoning summaries where they are a separate option.
    pub summary: bool,
}

enum Failure {
    Status {
        status: reqwest::StatusCode,
        body: String,
        retry_after: Option<Duration>,
    },
    /// Nothing reached the caller, so sending the request again is safe.
    Transient(OcodeError),
    Fatal(OcodeError),
}

impl LlmClient {
    pub fn new(config: Arc<Config>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            // A redirect would carry the `x-api-key` header to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| OcodeError::Llm(format!("cannot build http client: {error}")))?;
        Ok(Self {
            config,
            http,
            budget: None,
            retry_base_delay: DEFAULT_RETRY_BASE_DELAY,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            refused_reasoning: Mutex::default(),
        })
    }

    pub fn with_budget(mut self, budget: Arc<BudgetTracker>) -> Self {
        self.budget = Some(budget);
        self
    }

    pub fn with_retry_base_delay(mut self, delay: Duration) -> Self {
        self.retry_base_delay = delay;
        self
    }

    /// `idle` bounds silence inside a stream, `request` a whole non-streaming call.
    pub fn with_timeouts(mut self, idle: Duration, request: Duration) -> Self {
        self.idle_timeout = idle;
        self.request_timeout = request;
        self
    }

    pub fn budget_status(&self) -> Option<BudgetStatus> {
        self.budget.as_ref().map(|budget| budget.status())
    }

    pub async fn complete(
        &self,
        role: &str,
        request: CompletionRequest,
    ) -> Result<CompletionResponse> {
        self.run(role, request, false, &mut |_| {}).await
    }

    pub async fn stream(
        &self,
        role: &str,
        request: CompletionRequest,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<CompletionResponse> {
        self.run(role, request, true, on_event).await
    }

    /// Lists the models a configured provider offers.
    pub async fn list_models(&self, provider_name: &str) -> Result<Vec<ModelInfo>> {
        let provider = self
            .config
            .providers
            .get(provider_name)
            .ok_or_else(|| OcodeError::Config(format!("unknown provider {provider_name:?}")))?;
        if provider.dialect == Dialect::ClaudeCli {
            return Err(claude_cli_unsupported());
        }
        let api_key = self.api_key(provider_name, provider)?;
        let secret = api_key.as_deref();
        let failed = |message: String| {
            OcodeError::Llm(redact(
                &format!("cannot list models of provider {provider_name:?}: {message}"),
                secret,
            ))
        };
        let url = format!("{}/models", provider.base_url.trim_end_matches('/'));
        let mut models = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_MODEL_PAGES {
            let mut page_url = reqwest::Url::parse(&url)
                .map_err(|error| failed(format!("invalid base_url: {error}")))?;
            if provider.dialect == Dialect::Anthropic {
                let mut query = page_url.query_pairs_mut();
                query.append_pair("limit", "1000");
                if let Some(cursor) = &after {
                    query.append_pair("after_id", cursor);
                }
            }
            let mut builder = self.http.get(page_url).timeout(MODEL_LIST_TIMEOUT);
            if provider.dialect == Dialect::Anthropic {
                let version = provider
                    .anthropic_version
                    .as_deref()
                    .unwrap_or(anthropic::DEFAULT_ANTHROPIC_VERSION);
                builder = builder.header("anthropic-version", version);
                if let Some(key) = secret {
                    builder = builder.header("x-api-key", key);
                }
            } else if let Some(key) = secret {
                builder = builder.bearer_auth(key);
            }
            let response = builder
                .send()
                .await
                .map_err(|error| failed(transport_message(error)))?;
            let status = response.status();
            let body = response
                .bytes()
                .await
                .map_err(|error| failed(transport_message(error)))?;
            if !status.is_success() {
                return Err(failed(status_message(
                    status,
                    &String::from_utf8_lossy(&body),
                )));
            }
            let page = models::parse_page(&body, provider.dialect).map_err(failed)?;
            models.extend(page.models);
            after = page.after;
            if after.is_none() {
                break;
            }
        }
        Ok(models)
    }

    /// An empty `api_key_env` means the server takes no key.
    fn api_key(&self, name: &str, provider: &ProviderConfig) -> Result<Option<String>> {
        if provider.api_key_env.is_empty() {
            return Ok(None);
        }
        self.config.api_key(name).map(Some)
    }

    async fn run(
        &self,
        role: &str,
        request: CompletionRequest,
        stream: bool,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<CompletionResponse> {
        let (provider, role_config) = self.config.role(role)?;
        if provider.dialect == Dialect::ClaudeCli {
            return Err(claude_cli_unsupported());
        }
        let api_key = self.api_key(&role_config.provider, provider)?;
        let secret = api_key.as_deref();
        let refusal_key = format!(
            "{}\n{}\n{:?}",
            provider.base_url,
            effective_model(role_config, &request),
            thinking::resolve_effort(role_config, &request),
        );
        let mut options = RequestOptions {
            stream,
            reasoning: !self.refused().contains(&refusal_key),
            history_thinking: true,
            summary: true,
        };
        let summary_key = format!("summary\n{refusal_key}");
        options.summary = !self.refused().contains(&summary_key);
        let mut dropped_summary = false;
        let mut dropped_reasoning = false;
        let mut attempt = 1;
        loop {
            let prepared = prepare_request(provider, role_config, &request, secret, options)?;
            let failure = match self.attempt(&prepared, provider, stream, on_event).await {
                Ok(parsed) => {
                    if dropped_summary {
                        self.refused().insert(summary_key);
                    }
                    if dropped_reasoning {
                        self.refused().insert(refusal_key);
                    }
                    self.record_usage(provider, &parsed.usage);
                    return Ok(parsed);
                }
                Err(failure) => failure,
            };
            let (error, retry_after) = match failure {
                Failure::Status {
                    status,
                    body,
                    retry_after,
                } => {
                    if matches!(status.as_u16(), 400 | 422) {
                        if options.history_thinking && refuses_history_thinking(&body) {
                            tracing::warn!("provider refused earlier thinking; resending without");
                            options.history_thinking = false;
                            continue;
                        }
                        // Summaries can need a verified organisation; keep the effort.
                        if provider.dialect == Dialect::OpenaiResponses
                            && prepared.reasoning
                            && options.summary
                            && body.to_ascii_lowercase().contains("summar")
                        {
                            options.summary = false;
                            dropped_summary = true;
                            continue;
                        }
                        if prepared.reasoning && refuses_reasoning(&body, &prepared) {
                            tracing::warn!("provider refused thinking fields; resending without");
                            options.reasoning = false;
                            dropped_reasoning = true;
                            continue;
                        }
                    }
                    let error = OcodeError::Llm(redact(&status_message(status, &body), secret));
                    if !is_retryable_status(status) {
                        return Err(error);
                    }
                    (error, retry_after)
                }
                Failure::Transient(error) => (redact_error(error, secret), None),
                Failure::Fatal(error) => return Err(redact_error(error, secret)),
            };
            if attempt >= MAX_ATTEMPTS {
                return Err(error);
            }
            self.sleep_before_retry(attempt, retry_after).await;
            attempt += 1;
        }
    }

    fn refused(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        // A set of strings stays valid even if a holder panicked.
        self.refused_reasoning
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn attempt(
        &self,
        prepared: &PreparedRequest,
        provider: &ProviderConfig,
        stream: bool,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> std::result::Result<CompletionResponse, Failure> {
        // Headers of a stream come early unless a local server is loading the model.
        let limit = if stream {
            self.idle_timeout
        } else {
            self.request_timeout
        };
        let mut builder = self.http.post(&prepared.url).body(prepared.body.clone());
        for (name, value) in &prepared.headers {
            builder = builder.header(name, value);
        }
        let response = match tokio::time::timeout(limit, builder.send()).await {
            Err(_) => return Err(Failure::Transient(timed_out("no response", limit))),
            Ok(Err(error)) => {
                let retryable = !error.is_builder();
                let error =
                    OcodeError::Llm(format!("request failed: {}", transport_message(error)));
                return Err(if retryable {
                    Failure::Transient(error)
                } else {
                    Failure::Fatal(error)
                });
            }
            Ok(Ok(response)) => response,
        };
        let status = response.status();
        if !status.is_success() {
            let retry_after = retry_after_header(response.headers());
            let body = match tokio::time::timeout(self.idle_timeout, response.text()).await {
                Ok(Ok(body)) => body,
                _ => String::new(),
            };
            return Err(Failure::Status {
                status,
                body,
                retry_after,
            });
        }
        if stream {
            return self.read_stream(response, provider, on_event).await;
        }
        let body = match tokio::time::timeout(self.request_timeout, response.bytes()).await {
            Err(_) => {
                return Err(Failure::Transient(timed_out(
                    "no response body",
                    self.request_timeout,
                )));
            }
            Ok(Err(error)) => {
                return Err(Failure::Transient(OcodeError::Llm(format!(
                    "cannot read response body: {}",
                    transport_message(error)
                ))));
            }
            Ok(Ok(body)) => body,
        };
        match provider.dialect {
            Dialect::Openai => openai::parse_response(&body, provider),
            Dialect::OpenaiResponses => responses::parse_response(&body),
            Dialect::Anthropic => anthropic::parse_response(&body),
            Dialect::ClaudeCli => Err(claude_cli_unsupported()),
        }
        .map_err(Failure::Fatal)
    }

    async fn read_stream(
        &self,
        response: reqwest::Response,
        provider: &ProviderConfig,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> std::result::Result<CompletionResponse, Failure> {
        let mut parser = SseParser::new();
        let mut state = StreamState::new(provider);
        let mut emitted = false;
        let mut forward = |event: StreamEvent| {
            // Usage alone shows the caller nothing that a resend would repeat.
            emitted |= !matches!(event, StreamEvent::Usage(_));
            on_event(event);
        };
        let mut chunks = response.bytes_stream();
        let interrupted = loop {
            let events = match tokio::time::timeout(self.idle_timeout, chunks.next()).await {
                Err(_) => break Some(timed_out("stream went silent", self.idle_timeout)),
                Ok(Some(Err(error))) => {
                    break Some(OcodeError::Llm(format!(
                        "stream transport error: {}",
                        transport_message(error)
                    )));
                }
                Ok(Some(Ok(bytes))) => parser.feed(&bytes),
                Ok(None) => break None,
            };
            let mut failed = None;
            for event in events {
                if let Err(error) = state.handle_event(&event, &mut forward) {
                    failed = Some((error, is_transient_stream_error(&event.data)));
                    break;
                }
            }
            if let Some((error, transient)) = failed {
                return Err(if transient && !emitted {
                    Failure::Transient(error)
                } else {
                    Failure::Fatal(error)
                });
            }
        };
        let interrupted = match interrupted {
            Some(error) => Some(error),
            None => {
                for event in parser.finish() {
                    state
                        .handle_event(&event, &mut forward)
                        .map_err(Failure::Fatal)?;
                }
                (!state.is_complete()).then(|| {
                    OcodeError::Llm("stream ended before the response was complete".into())
                })
            }
        };
        // A connection lost after the final event loses nothing.
        if let Some(error) = interrupted
            && !state.is_complete()
        {
            return Err(if emitted {
                Failure::Fatal(error)
            } else {
                Failure::Transient(error)
            });
        }
        state.finish(&mut forward).map_err(Failure::Fatal)
    }

    async fn sleep_before_retry(&self, attempt: u32, retry_after: Option<Duration>) {
        let delay = match retry_after {
            Some(delay) => delay.min(Duration::from_secs(MAX_RETRY_AFTER_SECS)),
            None => {
                let multiplier = 1u32 << (attempt - 1).min(5);
                let delay = self
                    .retry_base_delay
                    .saturating_mul(multiplier)
                    .min(Duration::from_secs(MAX_RETRY_AFTER_SECS));
                jitter(delay, RandomState::new().hash_one(attempt))
            }
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }

    fn record_usage(&self, provider: &ProviderConfig, usage: &Usage) {
        if let Some(budget) = &self.budget {
            budget.record(usage, &provider.pricing);
        }
    }
}

/// Somewhere in the upper half of `delay`, so parallel agents do not retry together.
fn jitter(delay: Duration, random: u64) -> Duration {
    let half = delay / 2;
    half + half.mul_f64((random % 1_001) as f64 / 1_000.0)
}

fn timed_out(what: &str, limit: Duration) -> OcodeError {
    OcodeError::Llm(format!("{what} for {} ms", limit.as_millis()))
}

/// reqwest's own message stops at "error sending request"; the causes say why. The URL is
/// dropped because it may carry credentials.
fn transport_message(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut message = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

fn redact(message: &str, secret: Option<&str>) -> String {
    match secret {
        Some(secret) if !secret.is_empty() => message.replace(secret, "[redacted]"),
        _ => message.to_owned(),
    }
}

fn redact_error(error: OcodeError, secret: Option<&str>) -> OcodeError {
    match error {
        OcodeError::Llm(message) => OcodeError::Llm(redact(&message, secret)),
        other => other,
    }
}

fn refuses_history_thinking(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    body.contains("bound to a different conversation")
        || (body.contains("signature") && body.contains("thinking"))
        // Reasoning items encrypted for another model or organisation.
        || body.contains("encrypted")
}

fn refuses_reasoning(body: &str, prepared: &PreparedRequest) -> bool {
    let body = body.to_ascii_lowercase();
    ["thinking", "effort", "reasoning", "budget_tokens", "output_config"]
        .iter()
        .any(|word| body.contains(word))
        // The limit was raised to make room for thinking, and the model has a lower one.
        || (prepared.raised_max_tokens
            && ["max_tokens", "max_completion_tokens"]
                .iter()
                .any(|word| body.contains(word)))
}

fn is_transient_stream_error(data: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return false;
    };
    // The Responses API puts these under `response.error` or on the event itself.
    let Some(error) = value
        .get("error")
        .or_else(|| value.pointer("/response/error"))
        .or_else(|| (value["type"] == "error").then_some(&value))
    else {
        return false;
    };
    if error
        .get("code")
        .and_then(Value::as_u64)
        .is_some_and(|code| code == 429 || code >= 500)
    {
        return true;
    }
    let text = error.to_string().to_ascii_lowercase();
    [
        "overloaded",
        "rate_limit",
        "rate limit",
        "api_error",
        "server_error",
        "timeout",
    ]
    .iter()
    .any(|word| text.contains(word))
}

struct PreparedRequest {
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    reasoning: bool,
    raised_max_tokens: bool,
}

pub(crate) struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
    /// The body carries thinking or effort fields.
    pub reasoning: bool,
    pub raised_max_tokens: bool,
}

enum StreamState {
    Openai(openai::StreamState),
    Anthropic(anthropic::StreamState),
    Responses(responses::StreamState),
}

impl StreamState {
    fn new(provider: &ProviderConfig) -> Self {
        match provider.dialect {
            Dialect::Openai => Self::Openai(openai::StreamState::new(provider)),
            Dialect::OpenaiResponses => Self::Responses(responses::StreamState::default()),
            // `prepare_request` rejects `claude_cli` before a stream exists.
            Dialect::Anthropic | Dialect::ClaudeCli => {
                Self::Anthropic(anthropic::StreamState::new())
            }
        }
    }

    fn handle_event(
        &mut self,
        event: &SseEvent,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<()> {
        match self {
            Self::Openai(state) => state.handle_event(event, on_event),
            Self::Anthropic(state) => state.handle_event(event, on_event),
            Self::Responses(state) => state.handle_event(event, on_event),
        }
    }

    fn is_complete(&self) -> bool {
        match self {
            Self::Openai(state) => state.is_complete(),
            Self::Anthropic(state) => state.is_complete(),
            Self::Responses(state) => state.is_complete(),
        }
    }

    fn finish(self, on_event: &mut (dyn FnMut(StreamEvent) + Send)) -> Result<CompletionResponse> {
        match self {
            Self::Openai(state) => state.finish(on_event),
            Self::Anthropic(state) => state.finish(on_event),
            Self::Responses(state) => state.finish(on_event),
        }
    }
}

fn prepare_request(
    provider: &ProviderConfig,
    role: &RoleConfig,
    request: &CompletionRequest,
    api_key: Option<&str>,
    options: RequestOptions,
) -> Result<PreparedRequest> {
    let http_request = match provider.dialect {
        Dialect::Openai => openai::build_request(provider, role, request, api_key, options)?,
        Dialect::Anthropic => anthropic::build_request(provider, role, request, api_key, options)?,
        Dialect::OpenaiResponses => {
            responses::build_request(provider, role, request, api_key, options)?
        }
        Dialect::ClaudeCli => return Err(claude_cli_unsupported()),
    };
    let body = serde_json::to_vec(&http_request.body)
        .map_err(|error| OcodeError::Llm(format!("cannot serialize request body: {error}")))?;
    Ok(PreparedRequest {
        url: http_request.url,
        headers: http_request.headers,
        body,
        reasoning: http_request.reasoning,
        raised_max_tokens: http_request.raised_max_tokens,
    })
}

pub(crate) fn effective_model(role: &RoleConfig, request: &CompletionRequest) -> String {
    if request.model.trim().is_empty() {
        role.model.clone()
    } else {
        request.model.clone()
    }
}

pub(crate) fn effective_max_tokens(role: &RoleConfig, request: &CompletionRequest) -> u32 {
    if request.max_tokens == 0 {
        role.max_tokens
    } else {
        request.max_tokens
    }
}

pub(crate) fn temperature_value(temperature: f32) -> Value {
    let rounded = (f64::from(temperature) * 1_000_000.0).round() / 1_000_000.0;
    Value::from(rounded)
}

pub(crate) fn parse_tool_arguments(raw: &str, name: &str) -> Result<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    serde_json::from_str(trimmed).map_err(|error| {
        OcodeError::Llm(format!("invalid tool call arguments for {name}: {error}"))
    })
}

pub(crate) fn error_message(value: &Value) -> String {
    if let Some(message) = value.get("message").and_then(Value::as_str) {
        return message.to_owned();
    }
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    value.to_string()
}

/// 529 (overloaded) is a server error.
fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 409 | 429) || status.is_server_error()
}

fn status_message(status: reqwest::StatusCode, body: &str) -> String {
    let parsed = serde_json::from_str::<Value>(body).ok();
    let message = match parsed.as_ref().and_then(|value| value.get("error")) {
        Some(error) => error_message(error),
        None => body.to_owned(),
    };
    let hint = match status.as_u16() {
        300..=399 => " (redirects are not followed; check base_url)",
        401 | 403 => " (check the API key)",
        404 => " (check base_url and the model name)",
        _ => "",
    };
    format!("http {}{hint}: {}", status.as_u16(), body_snippet(&message))
}

fn body_snippet(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.chars().count() <= ERROR_BODY_SNIPPET_CHARS {
        return trimmed.to_owned();
    }
    let snippet: String = trimmed.chars().take(ERROR_BODY_SNIPPET_CHARS).collect();
    format!("{snippet}...")
}

fn retry_after_header(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(value, SystemTime::now())
}

fn parse_retry_after(value: &str, now: SystemTime) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let delay = if let Ok(seconds) = value.parse::<u64>() {
        Duration::from_secs(seconds)
    } else {
        let target = parse_http_date(value)?;
        let now_seconds = now
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        Duration::from_secs(target.saturating_sub(now_seconds))
    };
    Some(delay.min(Duration::from_secs(MAX_RETRY_AFTER_SECS)))
}

fn parse_http_date(value: &str) -> Option<u64> {
    let (_, rest) = value.split_once(',')?;
    let mut parts = rest.split_whitespace();
    let day: u32 = parts.next()?.parse().ok()?;
    let month = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.next()?.parse().ok()?;
    let mut time_parts = parts.next()?.split(':');
    let hour: u32 = time_parts.next()?.parse().ok()?;
    let minute: u32 = time_parts.next()?.parse().ok()?;
    let second: u32 = time_parts.next()?.parse().ok()?;
    if parts.next() != Some("GMT") {
        return None;
    }
    if day == 0 || day > 31 || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    Some(days as u64 * 86_400 + hour as u64 * 3_600 + minute as u64 * 60 + second as u64)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = month as i64;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn claude_cli_unsupported() -> OcodeError {
    OcodeError::Llm("claude_cli providers run through the claude CLI, not over HTTP".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_seconds_is_parsed_and_capped() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        assert_eq!(parse_retry_after("0", now), Some(Duration::ZERO));
        assert_eq!(parse_retry_after("7", now), Some(Duration::from_secs(7)));
        assert_eq!(
            parse_retry_after("120", now),
            Some(Duration::from_secs(MAX_RETRY_AFTER_SECS))
        );
    }

    #[test]
    fn retry_after_http_date_is_parsed_relative_to_now() {
        let target = parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT").unwrap();
        assert_eq!(target, 1_445_412_480);
        let before = UNIX_EPOCH + Duration::from_secs(target - 5);
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT", before),
            Some(Duration::from_secs(5))
        );
        let after = UNIX_EPOCH + Duration::from_secs(target + 10);
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT", after),
            Some(Duration::ZERO)
        );
        let far = UNIX_EPOCH + Duration::from_secs(target - 500);
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT", far),
            Some(Duration::from_secs(MAX_RETRY_AFTER_SECS))
        );
    }

    #[test]
    fn invalid_retry_after_values_are_ignored() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        assert_eq!(parse_retry_after("", now), None);
        assert_eq!(parse_retry_after("soon", now), None);
        assert_eq!(
            parse_retry_after("Wed, 21 Foo 2015 07:28:00 GMT", now),
            None
        );
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 25:28:00 GMT", now),
            None
        );
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:00 UTC", now),
            None
        );
    }

    #[test]
    fn retryable_statuses_cover_timeouts_conflicts_rate_limits_and_5xx() {
        for code in [408, 409, 529] {
            let status = reqwest::StatusCode::from_u16(code).unwrap();
            assert!(is_retryable_status(status), "{code}");
        }
        assert!(is_retryable_status(reqwest::StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable_status(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR
        ));
        assert!(is_retryable_status(reqwest::StatusCode::BAD_GATEWAY));
        assert!(!is_retryable_status(reqwest::StatusCode::BAD_REQUEST));
        assert!(!is_retryable_status(reqwest::StatusCode::UNAUTHORIZED));
        assert!(!is_retryable_status(reqwest::StatusCode::OK));
    }

    #[test]
    fn jitter_stays_within_the_upper_half() {
        let delay = Duration::from_millis(1_000);
        assert_eq!(jitter(delay, 0), Duration::from_millis(500));
        assert_eq!(jitter(delay, 1_000), delay);
        assert_ne!(jitter(delay, 1), jitter(delay, 2));
        assert_eq!(jitter(Duration::ZERO, 7), Duration::ZERO);
    }

    #[test]
    fn error_body_snippet_truncates_on_char_boundaries() {
        let short = "  bad request  ";
        assert_eq!(body_snippet(short), "bad request");
        let long = "\u{0430}".repeat(ERROR_BODY_SNIPPET_CHARS + 10);
        let snippet = body_snippet(&long);
        assert!(snippet.ends_with("..."));
        assert_eq!(snippet.chars().count(), ERROR_BODY_SNIPPET_CHARS + 3);
    }

    #[test]
    fn effective_values_fall_back_to_role_config() {
        let role = RoleConfig {
            model: "role-model".into(),
            max_tokens: 77,
            ..RoleConfig::default()
        };
        let empty = CompletionRequest {
            model: String::new(),
            system: None,
            messages: Vec::new(),
            tools: Vec::new(),
            max_tokens: 0,
            temperature: None,
            effort: None,
        };
        assert_eq!(effective_model(&role, &empty), "role-model");
        assert_eq!(effective_max_tokens(&role, &empty), 77);
        let explicit = CompletionRequest {
            model: "req-model".into(),
            max_tokens: 12,
            ..empty
        };
        assert_eq!(effective_model(&role, &explicit), "req-model");
        assert_eq!(effective_max_tokens(&role, &explicit), 12);
    }

    #[test]
    fn tool_arguments_parse_empty_and_reject_invalid_json() {
        let empty = parse_tool_arguments("  ", "read_file").unwrap();
        assert_eq!(empty, Value::Object(serde_json::Map::new()));
        let parsed = parse_tool_arguments(r#"{"path":"a.rs"}"#, "read_file").unwrap();
        assert_eq!(parsed, serde_json::json!({"path": "a.rs"}));
        let error = parse_tool_arguments("{oops", "read_file").unwrap_err();
        assert!(matches!(error, OcodeError::Llm(_)), "{error}");
        assert!(error.to_string().contains("read_file"));
    }
}
