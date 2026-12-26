use std::collections::BTreeMap;

use ocode_config::{ProviderConfig, RoleConfig};
use ocode_core::{
    CompletionRequest, CompletionResponse, ContentBlock, Message, OcodeError, Result, Role,
    StopReason, Usage,
};
use serde_json::{Map, Value, json};

use crate::sse::SseEvent;
use crate::thinking::{self, REDACTED_PREFIX};
use crate::{
    HttpRequest, RequestOptions, StreamEvent, effective_max_tokens, effective_model, error_message,
    parse_tool_arguments, temperature_value,
};

pub(crate) const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";

pub(crate) fn build_request(
    provider: &ProviderConfig,
    role: &RoleConfig,
    request: &CompletionRequest,
    api_key: Option<&str>,
    options: RequestOptions,
) -> Result<HttpRequest> {
    let url = format!("{}/messages", provider.base_url.trim_end_matches('/'));
    let model = effective_model(role, request);
    let configured_max_tokens = effective_max_tokens(role, request);
    let plan = thinking::anthropic(
        &model,
        role,
        request,
        configured_max_tokens,
        options.reasoning,
    );
    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    body.insert("max_tokens".into(), json!(plan.max_tokens));
    let reasoning = plan.thinking.is_some() || plan.output_config.is_some();
    if let Some(thinking) = plan.thinking {
        body.insert("thinking".into(), thinking);
    }
    if let Some(output_config) = plan.output_config {
        body.insert("output_config".into(), output_config);
    }
    if let Some(system) = &request.system {
        let system_value = if provider.supports_prompt_cache {
            json!([{
                "type": "text",
                "text": system,
                "cache_control": {"type": "ephemeral"},
            }])
        } else {
            json!(system)
        };
        body.insert("system".into(), system_value);
    }
    let mut messages = build_messages(
        &request.messages,
        thinking::is_claude(&model),
        options.history_thinking,
    );
    if provider.supports_prompt_cache {
        cache_last_block(&mut messages);
    }
    body.insert("messages".into(), Value::Array(messages));
    if !request.tools.is_empty() {
        let mut tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        if provider.supports_prompt_cache
            && let Some(last) = tools.last_mut()
        {
            last["cache_control"] = json!({"type": "ephemeral"});
        }
        body.insert("tools".into(), Value::Array(tools));
    }
    if provider.supports_temperature
        && !plan.omit_temperature
        && let Some(temperature) = request.temperature.or(role.temperature)
    {
        body.insert("temperature".into(), temperature_value(temperature));
    }
    body.insert("stream".into(), json!(options.stream));
    let version = provider
        .anthropic_version
        .as_deref()
        .unwrap_or(DEFAULT_ANTHROPIC_VERSION);
    let mut headers = vec![
        ("anthropic-version".into(), version.to_owned()),
        ("content-type".into(), "application/json".into()),
    ];
    if let Some(api_key) = api_key {
        headers.push(("x-api-key".into(), api_key.to_owned()));
    }
    if let Some(beta) = plan.beta {
        headers.push(("anthropic-beta".into(), beta.to_owned()));
    }
    Ok(HttpRequest {
        url,
        headers,
        body: Value::Object(body),
        reasoning,
        raised_max_tokens: plan.max_tokens > configured_max_tokens,
    })
}

/// Caches the conversation up to here, so the next step of a loop reads it back.
fn cache_last_block(messages: &mut [Value]) {
    let block = messages
        .iter_mut()
        .rev()
        .filter_map(|message| message.get_mut("content").and_then(Value::as_array_mut))
        .flat_map(|blocks| blocks.iter_mut().rev())
        .find(|block| match block["type"].as_str() {
            Some("thinking" | "redacted_thinking") => false,
            Some("text") => block["text"].as_str().is_some_and(|text| !text.is_empty()),
            _ => true,
        });
    if let Some(block) = block {
        block["cache_control"] = json!({"type": "ephemeral"});
    }
}

fn build_messages(messages: &[Message], claude: bool, keep_thinking: bool) -> Vec<Value> {
    let mut merged: Vec<(&str, Vec<Value>)> = Vec::new();
    for message in messages {
        let role = match message.role {
            Role::Assistant => "assistant",
            Role::System | Role::User | Role::Tool => "user",
        };
        let blocks = convert_blocks(&message.content, claude, keep_thinking);
        if blocks.is_empty() {
            continue;
        }
        match merged.last_mut() {
            Some((last_role, last_blocks)) if *last_role == role => last_blocks.extend(blocks),
            _ => merged.push((role, blocks)),
        }
    }
    merged
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect()
}

fn convert_thinking(text: &str, signature: Option<&str>, claude: bool) -> Option<Value> {
    match signature {
        Some(signature) if thinking::is_vendor_data(signature) => None,
        Some(signature) => Some(match signature.strip_prefix(REDACTED_PREFIX) {
            Some(data) => json!({"type": "redacted_thinking", "data": data}),
            None => json!({"type": "thinking", "thinking": text, "signature": signature}),
        }),
        // Claude rejects unsigned thinking, which is what other providers' models produce.
        None if claude => None,
        None => Some(json!({"type": "thinking", "thinking": text})),
    }
}

fn convert_blocks(blocks: &[ContentBlock], claude: bool, keep_thinking: bool) -> Vec<Value> {
    let mut out = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text } => out.push(json!({"type": "text", "text": text})),
            ContentBlock::Thinking { text, signature } => {
                if keep_thinking {
                    out.extend(convert_thinking(text, signature.as_deref(), claude));
                }
            }
            ContentBlock::ToolUse { id, name, input } => out.push(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input,
            })),
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                let mut entry = Map::new();
                entry.insert("type".into(), json!("tool_result"));
                entry.insert("tool_use_id".into(), json!(tool_use_id));
                entry.insert("content".into(), json!(content));
                if *is_error {
                    entry.insert("is_error".into(), json!(true));
                }
                out.push(Value::Object(entry));
            }
        }
    }
    out
}

fn redacted_block(block: &Value) -> ContentBlock {
    let data = block.get("data").and_then(Value::as_str).unwrap_or("");
    ContentBlock::Thinking {
        text: String::new(),
        signature: Some(format!("{REDACTED_PREFIX}{data}")),
    }
}

pub(crate) fn parse_response(body: &[u8]) -> Result<CompletionResponse> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|error| OcodeError::Llm(format!("invalid anthropic response: {error}")))?;
    if let Some(error) = value.get("error") {
        return Err(OcodeError::Llm(format!(
            "anthropic error: {}",
            error_message(error)
        )));
    }
    let content = parse_content_blocks(value.get("content"))?;
    let has_tool_use = content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolUse { .. }));
    let stop_reason = stop_reason_from(
        value.get("stop_reason").and_then(Value::as_str),
        has_tool_use,
    );
    Ok(CompletionResponse {
        message: Message::new(Role::Assistant, content),
        stop_reason,
        usage: parse_usage(value.get("usage")),
    })
}

fn parse_content_blocks(value: Option<&Value>) -> Result<Vec<ContentBlock>> {
    let mut content = Vec::new();
    let Some(blocks) = value.and_then(Value::as_array) else {
        return Ok(content);
    };
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                content.push(ContentBlock::text(text));
            }
            Some("thinking") => {
                let text = block.get("thinking").and_then(Value::as_str).unwrap_or("");
                let signature = block
                    .get("signature")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                content.push(ContentBlock::Thinking {
                    text: text.to_owned(),
                    signature,
                });
            }
            Some("redacted_thinking") => content.push(redacted_block(block)),
            Some("tool_use") => {
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| OcodeError::Llm("anthropic tool_use block has no id".into()))?;
                let name = block.get("name").and_then(Value::as_str).ok_or_else(|| {
                    OcodeError::Llm("anthropic tool_use block has no name".into())
                })?;
                let input = block
                    .get("input")
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                content.push(ContentBlock::ToolUse {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    input,
                });
            }
            _ => {}
        }
    }
    Ok(content)
}

fn parse_usage(value: Option<&Value>) -> Usage {
    let Some(usage) = value else {
        return Usage::default();
    };
    Usage {
        input_tokens: usage
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        output_tokens: usage
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_read_tokens: usage
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_creation_tokens: usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    }
}

fn stop_reason_from(reason: Option<&str>, has_tool_use: bool) -> StopReason {
    match reason {
        Some("end_turn") => StopReason::EndTurn,
        Some("tool_use") => StopReason::ToolUse,
        Some("max_tokens") => StopReason::MaxTokens,
        Some("stop_sequence") => StopReason::StopSequence,
        Some(other) => StopReason::Other(other.to_owned()),
        None if has_tool_use => StopReason::ToolUse,
        None => StopReason::EndTurn,
    }
}

enum BlockAccum {
    Text(String),
    Thinking {
        text: String,
        signature: String,
    },
    ToolUse {
        id: String,
        name: String,
        arguments: String,
    },
    Redacted(ContentBlock),
}

pub(crate) struct StreamState {
    blocks: BTreeMap<usize, BlockAccum>,
    stop_reason: Option<String>,
    usage: Usage,
    usage_emitted: bool,
    stopped: bool,
}

impl StreamState {
    pub(crate) fn new() -> Self {
        Self {
            blocks: BTreeMap::new(),
            stop_reason: None,
            usage: Usage::default(),
            usage_emitted: false,
            stopped: false,
        }
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.stopped || self.stop_reason.is_some()
    }

    pub(crate) fn handle_event(
        &mut self,
        event: &SseEvent,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<()> {
        let data = event.data.trim();
        if data.is_empty() {
            return Ok(());
        }
        let value: Value = serde_json::from_str(data)
            .map_err(|error| OcodeError::Llm(format!("invalid anthropic stream event: {error}")))?;
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .or(event.event.as_deref())
            .unwrap_or("");
        match kind {
            "message_start" => {
                if let Some(usage) = value
                    .get("message")
                    .and_then(|message| message.get("usage"))
                {
                    self.usage = parse_usage(Some(usage));
                }
            }
            "content_block_start" => self.handle_block_start(&value, on_event),
            "content_block_delta" => self.handle_block_delta(&value, on_event),
            "content_block_stop" => {}
            "message_delta" => {
                if let Some(reason) = value
                    .get("delta")
                    .and_then(|delta| delta.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    self.stop_reason = Some(reason.to_owned());
                }
                if let Some(usage) = value.get("usage") {
                    let delta_usage = parse_usage(Some(usage));
                    if delta_usage.input_tokens > 0 {
                        self.usage.input_tokens = delta_usage.input_tokens;
                    }
                    if delta_usage.output_tokens > 0 {
                        self.usage.output_tokens = delta_usage.output_tokens;
                    }
                    if delta_usage.cache_read_tokens > 0 {
                        self.usage.cache_read_tokens = delta_usage.cache_read_tokens;
                    }
                    if delta_usage.cache_creation_tokens > 0 {
                        self.usage.cache_creation_tokens = delta_usage.cache_creation_tokens;
                    }
                    self.usage_emitted = true;
                    on_event(StreamEvent::Usage(self.usage));
                }
            }
            "message_stop" => self.stopped = true,
            "ping" => {}
            "error" => {
                let error = value.get("error").cloned().unwrap_or(value);
                return Err(OcodeError::Llm(format!(
                    "anthropic stream error: {}",
                    error_message(&error)
                )));
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_block_start(
        &mut self,
        value: &Value,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) {
        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let block = value.get("content_block").cloned().unwrap_or(Value::Null);
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                let text = block
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if !text.is_empty() {
                    on_event(StreamEvent::TextDelta(text.clone()));
                }
                self.blocks.insert(index, BlockAccum::Text(text));
            }
            Some("thinking") => {
                let text = block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let signature = block
                    .get("signature")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if !text.is_empty() {
                    on_event(StreamEvent::ThinkingDelta(text.clone()));
                }
                self.blocks
                    .insert(index, BlockAccum::Thinking { text, signature });
            }
            Some("redacted_thinking") => {
                self.blocks
                    .insert(index, BlockAccum::Redacted(redacted_block(&block)));
            }
            Some("tool_use") => {
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                on_event(StreamEvent::ToolCallDelta {
                    index,
                    id: Some(id.clone()),
                    name: Some(name.clone()),
                    arguments_delta: String::new(),
                });
                self.blocks.insert(
                    index,
                    BlockAccum::ToolUse {
                        id,
                        name,
                        arguments: String::new(),
                    },
                );
            }
            _ => {}
        }
    }

    fn handle_block_delta(
        &mut self,
        value: &Value,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) {
        let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let delta = value.get("delta").cloned().unwrap_or(Value::Null);
        match delta.get("type").and_then(Value::as_str) {
            Some("text_delta") => {
                let text = delta.get("text").and_then(Value::as_str).unwrap_or("");
                if !text.is_empty() {
                    if let Some(BlockAccum::Text(buffer)) = self.blocks.get_mut(&index) {
                        buffer.push_str(text);
                    }
                    on_event(StreamEvent::TextDelta(text.to_owned()));
                }
            }
            Some("thinking_delta") => {
                let text = delta.get("thinking").and_then(Value::as_str).unwrap_or("");
                if !text.is_empty() {
                    if let Some(BlockAccum::Thinking { text: buffer, .. }) =
                        self.blocks.get_mut(&index)
                    {
                        buffer.push_str(text);
                    }
                    on_event(StreamEvent::ThinkingDelta(text.to_owned()));
                }
            }
            Some("signature_delta") => {
                let signature = delta.get("signature").and_then(Value::as_str).unwrap_or("");
                if let Some(BlockAccum::Thinking {
                    signature: buffer, ..
                }) = self.blocks.get_mut(&index)
                {
                    buffer.push_str(signature);
                }
            }
            Some("input_json_delta") => {
                let partial = delta
                    .get("partial_json")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(BlockAccum::ToolUse { arguments, .. }) = self.blocks.get_mut(&index) {
                    arguments.push_str(partial);
                }
                on_event(StreamEvent::ToolCallDelta {
                    index,
                    id: None,
                    name: None,
                    arguments_delta: partial.to_owned(),
                });
            }
            _ => {}
        }
    }

    pub(crate) fn finish(
        self,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<CompletionResponse> {
        let mut content = Vec::new();
        let mut has_tool_use = false;
        for (index, block) in self.blocks {
            match block {
                BlockAccum::Text(text) => {
                    if !text.is_empty() {
                        content.push(ContentBlock::text(text));
                    }
                }
                BlockAccum::Thinking { text, signature } => {
                    let signature = if signature.is_empty() {
                        None
                    } else {
                        Some(signature)
                    };
                    if !text.is_empty() || signature.is_some() {
                        content.push(ContentBlock::Thinking { text, signature });
                    }
                }
                BlockAccum::Redacted(block) => content.push(block),
                BlockAccum::ToolUse {
                    id,
                    name,
                    arguments,
                } => {
                    if name.is_empty() {
                        return Err(OcodeError::Llm(format!(
                            "anthropic stream tool call at index {index} has no name"
                        )));
                    }
                    let input = parse_tool_arguments(&arguments, &name)?;
                    content.push(ContentBlock::ToolUse { id, name, input });
                    has_tool_use = true;
                }
            }
        }
        let stop_reason = stop_reason_from(self.stop_reason.as_deref(), has_tool_use);
        if !self.usage_emitted && self.usage != Usage::default() {
            on_event(StreamEvent::Usage(self.usage));
        }
        on_event(StreamEvent::Done(stop_reason.clone()));
        Ok(CompletionResponse {
            message: Message::new(Role::Assistant, content),
            stop_reason,
            usage: self.usage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sse::SseParser;
    use ocode_config::Dialect;
    use ocode_core::ToolSpec;

    const TEXT_FIXTURE: &str = include_str!("../tests/fixtures/anthropic_text.sse");
    const TOOL_CALLS_FIXTURE: &str = include_str!("../tests/fixtures/anthropic_tool_calls.sse");
    const THINKING_FIXTURE: &str = include_str!("../tests/fixtures/anthropic_thinking.sse");
    const ERROR_FIXTURE: &str = include_str!("../tests/fixtures/anthropic_error.sse");

    fn provider() -> ProviderConfig {
        ProviderConfig {
            dialect: Dialect::Anthropic,
            base_url: "http://127.0.0.1:9".into(),
            api_key_env: "TEST_KEY".into(),
            anthropic_version: Some("2023-06-01".into()),
            ..ProviderConfig::default()
        }
    }

    fn role() -> RoleConfig {
        RoleConfig {
            provider: "main".into(),
            model: "claude-sonnet-4-5".into(),
            temperature: Some(0.2),
            ..RoleConfig::default()
        }
    }

    fn build(
        provider: &ProviderConfig,
        request: &CompletionRequest,
        api_key: &str,
        stream: bool,
    ) -> Result<HttpRequest> {
        let options = RequestOptions {
            stream,
            reasoning: true,
            history_thinking: true,
            summary: true,
        };
        build_request(provider, &role(), request, Some(api_key), options)
    }

    fn request() -> CompletionRequest {
        CompletionRequest {
            model: "claude-sonnet-4-5".into(),
            system: Some("be brief".into()),
            messages: vec![Message::user("hi")],
            tools: Vec::new(),
            max_tokens: 128,
            temperature: None,
            effort: None,
        }
    }

    fn run_fixture(fixture: &str) -> (CompletionResponse, Vec<StreamEvent>) {
        let mut parser = SseParser::new();
        let mut state = StreamState::new();
        let mut events = Vec::new();
        let mut on_event = |event: StreamEvent| events.push(event);
        for event in parser.feed(fixture.as_bytes()) {
            state.handle_event(&event, &mut on_event).unwrap();
        }
        for event in parser.finish() {
            state.handle_event(&event, &mut on_event).unwrap();
        }
        let response = state.finish(&mut on_event).unwrap();
        (response, events)
    }

    #[test]
    fn text_fixture_streams_deltas_and_usage() {
        let (response, events) = run_fixture(TEXT_FIXTURE);
        assert_eq!(response.message.text(), "Hello, world");
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        assert_eq!(response.usage.input_tokens, 25);
        assert_eq!(response.usage.output_tokens, 12);
        let text = events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(text, vec!["Hello", ", world"]);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, StreamEvent::Usage(_)))
        );
        assert!(matches!(
            events.last(),
            Some(StreamEvent::Done(StopReason::EndTurn))
        ));
    }

    #[test]
    fn fragmented_tool_use_input_is_assembled_and_validated() {
        let (response, events) = run_fixture(TOOL_CALLS_FIXTURE);
        assert_eq!(response.stop_reason, StopReason::ToolUse);
        let uses = response.message.tool_uses();
        assert_eq!(uses.len(), 2);
        assert_eq!(uses[0].0, "toolu_1");
        assert_eq!(uses[0].1, "read_file");
        assert_eq!(uses[0].2, &json!({"path": "src/lib.rs"}));
        assert_eq!(uses[1].0, "toolu_2");
        assert_eq!(uses[1].1, "search_text");
        assert_eq!(uses[1].2, &json!({"pattern": "fn main"}));
        let deltas = events
            .iter()
            .filter(|event| matches!(event, StreamEvent::ToolCallDelta { .. }))
            .count();
        assert_eq!(deltas, 5);
        assert_eq!(response.usage.input_tokens, 40);
        assert_eq!(response.usage.output_tokens, 30);
    }

    #[test]
    fn thinking_fixture_preserves_signature_and_cache_usage() {
        let (response, events) = run_fixture(THINKING_FIXTURE);
        assert_eq!(response.message.content.len(), 2);
        match &response.message.content[0] {
            ContentBlock::Thinking { text, signature } => {
                assert_eq!(text, "Step one.");
                assert_eq!(signature.as_deref(), Some("sig-abc"));
            }
            other => panic!("unexpected block {other:?}"),
        }
        assert_eq!(response.message.text(), "Done.");
        assert_eq!(response.usage.input_tokens, 30);
        assert_eq!(response.usage.output_tokens, 8);
        assert_eq!(response.usage.cache_read_tokens, 10);
        assert_eq!(response.usage.cache_creation_tokens, 5);
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::ThinkingDelta(text) if text == "Step one."
        )));
    }

    #[test]
    fn invalid_tool_use_json_fails_validation() {
        let mut state = StreamState::new();
        let mut on_event = |_event: StreamEvent| {};
        let start = SseEvent {
            event: Some("content_block_start".into()),
            data: json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "tool_use", "id": "toolu_1", "name": "read_file"}
            })
            .to_string(),
        };
        state.handle_event(&start, &mut on_event).unwrap();
        let delta = SseEvent {
            event: Some("content_block_delta".into()),
            data: json!({
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "input_json_delta", "partial_json": "{\"path\":"}
            })
            .to_string(),
        };
        state.handle_event(&delta, &mut on_event).unwrap();
        let error = state.finish(&mut on_event).unwrap_err();
        assert!(matches!(error, OcodeError::Llm(_)), "{error}");
    }

    #[test]
    fn stream_error_event_is_reported() {
        let mut parser = SseParser::new();
        let mut state = StreamState::new();
        let mut on_event = |_event: StreamEvent| {};
        let events = parser.feed(ERROR_FIXTURE.as_bytes());
        assert!(!events.is_empty());
        let error = state.handle_event(&events[0], &mut on_event).unwrap_err();
        assert!(matches!(error, OcodeError::Llm(_)), "{error}");
        assert!(error.to_string().contains("overloaded"));
    }

    #[test]
    fn request_uses_cache_control_version_header_and_temperature() {
        let provider = ProviderConfig {
            supports_prompt_cache: true,
            anthropic_version: Some("2024-01-01".into()),
            ..provider()
        };
        let built = build(&provider, &request(), "sk-ant", true).unwrap();
        assert_eq!(built.url, "http://127.0.0.1:9/messages");
        assert_eq!(built.body["model"], "claude-sonnet-4-5");
        assert_eq!(built.body["max_tokens"], 128);
        assert_eq!(built.body["temperature"], 0.2);
        assert_eq!(built.body["stream"], true);
        assert_eq!(
            built.body["system"],
            json!([{
                "type": "text",
                "text": "be brief",
                "cache_control": {"type": "ephemeral"},
            }])
        );
        assert!(
            built
                .headers
                .contains(&("x-api-key".into(), "sk-ant".into()))
        );
        assert!(
            built
                .headers
                .contains(&("anthropic-version".into(), "2024-01-01".into()))
        );
        assert!(
            built
                .headers
                .contains(&("content-type".into(), "application/json".into()))
        );
    }

    #[test]
    fn request_sends_plain_system_and_omits_temperature_when_unsupported() {
        let provider = ProviderConfig {
            supports_temperature: false,
            ..provider()
        };
        let mut request = request();
        request.temperature = Some(0.7);
        let built = build(&provider, &request, "sk-ant", false).unwrap();
        assert_eq!(built.body["system"], "be brief");
        assert!(built.body.get("temperature").is_none());
        assert_eq!(built.body["stream"], false);
        assert!(
            built
                .headers
                .contains(&("anthropic-version".into(), "2023-06-01".into()))
        );
    }

    #[test]
    fn request_converts_tools_thinking_and_tool_results() {
        let mut request = request();
        request.tools = vec![ToolSpec {
            name: "read_file".into(),
            description: "read a file".into(),
            input_schema: json!({"type": "object"}),
        }];
        request.messages = vec![
            Message::user("read it"),
            Message::new(
                Role::Assistant,
                vec![
                    ContentBlock::Thinking {
                        text: "hmm".into(),
                        signature: Some("sig".into()),
                    },
                    ContentBlock::ToolUse {
                        id: "toolu_1".into(),
                        name: "read_file".into(),
                        input: json!({"path": "a.rs"}),
                    },
                ],
            ),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("toolu_1", "boom", true)],
            ),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("toolu_1b", "ok", false)],
            ),
        ];
        let built = build(&provider(), &request, "k", false).unwrap();
        assert_eq!(
            built.body["tools"][0],
            json!({
                "name": "read_file",
                "description": "read a file",
                "input_schema": {"type": "object"},
            })
        );
        let messages = built.body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"][0]["type"], "thinking");
        assert_eq!(messages[1]["content"][0]["signature"], "sig");
        assert_eq!(messages[1]["content"][1]["type"], "tool_use");
        assert_eq!(messages[2]["role"], "user");
        let results = messages[2]["content"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["type"], "tool_result");
        assert_eq!(results[0]["is_error"], true);
        assert!(results[1].get("is_error").is_none());
    }

    #[test]
    fn non_streaming_response_parses_blocks_usage_and_tool_use() {
        let body = json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "plan", "signature": "sig"},
                {"type": "text", "text": "calling"},
                {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "a"}}
            ],
            "stop_reason": "tool_use",
            "usage": {
                "input_tokens": 20,
                "output_tokens": 15,
                "cache_read_input_tokens": 4,
                "cache_creation_input_tokens": 6
            }
        });
        let parsed = parse_response(body.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.stop_reason, StopReason::ToolUse);
        assert_eq!(parsed.message.content.len(), 3);
        assert_eq!(parsed.message.text(), "calling");
        assert_eq!(parsed.message.tool_uses()[0].2, &json!({"path": "a"}));
        assert_eq!(parsed.usage.input_tokens, 20);
        assert_eq!(parsed.usage.output_tokens, 15);
        assert_eq!(parsed.usage.cache_read_tokens, 4);
        assert_eq!(parsed.usage.cache_creation_tokens, 6);
    }

    #[test]
    fn non_streaming_error_response_is_reported() {
        let body = json!({
            "type": "error",
            "error": {"type": "overloaded_error", "message": "overloaded"}
        });
        let error = parse_response(body.to_string().as_bytes()).unwrap_err();
        assert!(matches!(error, OcodeError::Llm(_)), "{error}");
        assert!(error.to_string().contains("overloaded"));
    }
}
