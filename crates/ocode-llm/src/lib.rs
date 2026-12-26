//! LLM adapters for OpenAI and Anthropic dialects: streaming, retries, budgets, and compaction.

mod anthropic;
pub mod compaction;
mod openai;
mod presets;
mod sse;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use ocode_config::{Config, Dialect, ProviderConfig, RoleConfig};
use ocode_core::{
    BudgetStatus, BudgetTracker, CompletionRequest, CompletionResponse, OcodeError, Result,
    StopReason, Usage,
};
use serde_json::Value;

pub use crate::presets::{ProviderPreset, presets};
use crate::sse::{SseEvent, SseParser};

const MAX_ATTEMPTS: u32 = 3;
const MAX_RETRY_AFTER_SECS: u64 = 30;
const DEFAULT_RETRY_BASE_DELAY: Duration = Duration::from_millis(250);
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
}

impl LlmClient {
    pub fn new(config: Arc<Config>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .build()
            .map_err(|error| OcodeError::Llm(format!("cannot build http client: {error}")))?;
        Ok(Self {
            config,
            http,
            budget: None,
            retry_base_delay: DEFAULT_RETRY_BASE_DELAY,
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

    pub fn budget_status(&self) -> Option<BudgetStatus> {
        self.budget.as_ref().map(|budget| budget.status())
    }

    pub async fn complete(
        &self,
        role: &str,
        request: CompletionRequest,
    ) -> Result<CompletionResponse> {
        let (provider, role_config) = self.config.role(role)?;
        let api_key = self.config.api_key(&role_config.provider)?;
        let prepared = prepare_request(provider, role_config, &request, &api_key, false)?;
        let response = self.send_with_retry(&prepared).await?;
        let body = response
            .bytes()
            .await
            .map_err(|error| OcodeError::Llm(format!("cannot read response body: {error}")))?;
        let parsed = match provider.dialect {
            Dialect::Openai => openai::parse_response(&body, provider)?,
            Dialect::Anthropic => anthropic::parse_response(&body)?,
            Dialect::ClaudeCli => return Err(claude_cli_unsupported()),
        };
        self.record_usage(provider, &parsed.usage);
        Ok(parsed)
    }

    pub async fn stream(
        &self,
        role: &str,
        request: CompletionRequest,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<CompletionResponse> {
        let (provider, role_config) = self.config.role(role)?;
        let api_key = self.config.api_key(&role_config.provider)?;
        let prepared = prepare_request(provider, role_config, &request, &api_key, true)?;
        let mut attempt = 1;
        loop {
            let response = match self.send_once(&prepared).await {
                Ok(response) => response,
                Err(error) if attempt < MAX_ATTEMPTS && is_retryable_transport(&error) => {
                    self.sleep_before_retry(attempt, None).await;
                    attempt += 1;
                    continue;
                }
                Err(error) => return Err(OcodeError::Llm(format!("request failed: {error}"))),
            };
            let status = response.status();
            if !status.is_success() {
                let retry_after = retry_after_header(response.headers());
                let body = response.text().await.unwrap_or_default();
                if is_retryable_status(status) && attempt < MAX_ATTEMPTS {
                    self.sleep_before_retry(attempt, retry_after).await;
                    attempt += 1;
                    continue;
                }
                return Err(status_error(status, &body));
            }
            let mut parser = SseParser::new();
            let mut state = StreamState::new(provider);
            let mut received_event = false;
            let mut stream_error = None;
            let mut chunks = response.bytes_stream();
            while let Some(chunk) = chunks.next().await {
                let bytes = match chunk {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        stream_error = Some((error, received_event));
                        break;
                    }
                };
                for event in parser.feed(&bytes) {
                    state.handle_event(&event, on_event)?;
                    received_event = true;
                }
            }
            if let Some((error, had_events)) = stream_error {
                if !had_events && attempt < MAX_ATTEMPTS {
                    self.sleep_before_retry(attempt, None).await;
                    attempt += 1;
                    continue;
                }
                return Err(OcodeError::Llm(format!("stream transport error: {error}")));
            }
            for event in parser.finish() {
                state.handle_event(&event, on_event)?;
            }
            let parsed = state.finish(on_event)?;
            self.record_usage(provider, &parsed.usage);
            return Ok(parsed);
        }
    }

    async fn send_once(
        &self,
        prepared: &PreparedRequest,
    ) -> std::result::Result<reqwest::Response, reqwest::Error> {
        let mut builder = self.http.post(&prepared.url).body(prepared.body.clone());
        for (name, value) in &prepared.headers {
            builder = builder.header(name, value);
        }
        builder.send().await
    }

    async fn send_with_retry(&self, prepared: &PreparedRequest) -> Result<reqwest::Response> {
        let mut attempt = 1;
        loop {
            match self.send_once(prepared).await {
                Ok(response) if response.status().is_success() => return Ok(response),
                Ok(response) => {
                    let status = response.status();
                    let retry_after = retry_after_header(response.headers());
                    let body = response.text().await.unwrap_or_default();
                    if is_retryable_status(status) && attempt < MAX_ATTEMPTS {
                        self.sleep_before_retry(attempt, retry_after).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(status_error(status, &body));
                }
                Err(error) if attempt < MAX_ATTEMPTS && is_retryable_transport(&error) => {
                    self.sleep_before_retry(attempt, None).await;
                    attempt += 1;
                }
                Err(error) => return Err(OcodeError::Llm(format!("request failed: {error}"))),
            }
        }
    }

    async fn sleep_before_retry(&self, attempt: u32, retry_after: Option<Duration>) {
        let delay = match retry_after {
            Some(delay) => delay.min(Duration::from_secs(MAX_RETRY_AFTER_SECS)),
            None => {
                let multiplier = 1u32 << (attempt - 1).min(5);
                self.retry_base_delay
                    .saturating_mul(multiplier)
                    .min(Duration::from_secs(MAX_RETRY_AFTER_SECS))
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

struct PreparedRequest {
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

pub(crate) struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

enum StreamState {
    Openai(openai::StreamState),
    Anthropic(anthropic::StreamState),
}

impl StreamState {
    fn new(provider: &ProviderConfig) -> Self {
        match provider.dialect {
            Dialect::Openai => Self::Openai(openai::StreamState::new(provider)),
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
        }
    }

    fn finish(self, on_event: &mut (dyn FnMut(StreamEvent) + Send)) -> Result<CompletionResponse> {
        match self {
            Self::Openai(state) => state.finish(on_event),
            Self::Anthropic(state) => state.finish(on_event),
        }
    }
}

fn prepare_request(
    provider: &ProviderConfig,
    role: &RoleConfig,
    request: &CompletionRequest,
    api_key: &str,
    stream: bool,
) -> Result<PreparedRequest> {
    let http_request = match provider.dialect {
        Dialect::Openai => openai::build_request(provider, role, request, api_key, stream)?,
        Dialect::Anthropic => anthropic::build_request(provider, role, request, api_key, stream)?,
        Dialect::ClaudeCli => return Err(claude_cli_unsupported()),
    };
    let body = serde_json::to_vec(&http_request.body)
        .map_err(|error| OcodeError::Llm(format!("cannot serialize request body: {error}")))?;
    Ok(PreparedRequest {
        url: http_request.url,
        headers: http_request.headers,
        body,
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

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

fn is_retryable_transport(error: &reqwest::Error) -> bool {
    !error.is_builder()
}

fn status_error(status: reqwest::StatusCode, body: &str) -> OcodeError {
    OcodeError::Llm(format!("http {}: {}", status.as_u16(), body_snippet(body)))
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
    fn retryable_statuses_cover_429_and_5xx_only() {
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
