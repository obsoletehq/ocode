use std::collections::BTreeMap;

use ocode_config::{ProviderConfig, RoleConfig};
use ocode_core::{
    CompletionRequest, CompletionResponse, ContentBlock, Message, OcodeError, Result, Role,
    StopReason, Usage,
};
use serde_json::{Map, Value, json};

use crate::sse::SseEvent;
use crate::thinking::{self, TOOL_EXTRA_PREFIX};
use crate::{
    HttpRequest, RequestOptions, StreamEvent, effective_max_tokens, effective_model, error_message,
    parse_tool_arguments, temperature_value,
};

pub(crate) fn build_request(
    provider: &ProviderConfig,
    role: &RoleConfig,
    request: &CompletionRequest,
    api_key: Option<&str>,
    options: RequestOptions,
) -> Result<HttpRequest> {
    let url = format!(
        "{}/chat/completions",
        provider.base_url.trim_end_matches('/')
    );
    let mut body = Map::new();
    body.insert("model".into(), json!(effective_model(role, request)));
    let configured_max_tokens = effective_max_tokens(role, request);
    let effort = options
        .reasoning
        .then(|| thinking::resolve_effort(role, request))
        .flatten();
    let plan = thinking::openai(provider, effort, configured_max_tokens);
    let reasoning = !plan.fields.is_empty();
    body.insert(
        provider.max_tokens_field.as_str().into(),
        json!(plan.max_tokens),
    );
    for (name, value) in plan.fields {
        body.insert(name.into(), value);
    }
    if provider.supports_temperature
        && !plan.omit_temperature
        && let Some(temperature) = request.temperature.or(role.temperature)
    {
        body.insert("temperature".into(), temperature_value(temperature));
    }
    let mut messages = Vec::new();
    if let Some(system) = &request.system {
        messages.push(json!({"role": "system", "content": system}));
    }
    for message in &request.messages {
        append_message(&mut messages, message, provider)?;
    }
    body.insert("messages".into(), Value::Array(messages));
    if !request.tools.is_empty() {
        let tools = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.input_schema,
                    }
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    body.insert("stream".into(), json!(options.stream));
    if options.stream && provider.stream_include_usage {
        body.insert("stream_options".into(), json!({"include_usage": true}));
    }
    let mut headers = vec![("content-type".into(), "application/json".into())];
    if let Some(api_key) = api_key {
        headers.push(("authorization".into(), format!("Bearer {api_key}")));
    }
    Ok(HttpRequest {
        url,
        headers,
        body: Value::Object(body),
        reasoning,
        raised_max_tokens: plan.max_tokens > configured_max_tokens,
    })
}

fn append_message(
    out: &mut Vec<Value>,
    message: &Message,
    provider: &ProviderConfig,
) -> Result<()> {
    match message.role {
        Role::System => {
            out.push(json!({"role": "system", "content": message.text()}));
        }
        Role::Tool => {
            for (tool_use_id, content, _) in message.tool_results() {
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_use_id,
                    "content": content,
                }));
            }
            let text = message.text();
            if !text.is_empty() {
                out.push(json!({"role": "user", "content": text}));
            }
        }
        Role::User => {
            let mut text = String::new();
            let mut tool_results = Vec::new();
            for block in &message.content {
                match block {
                    ContentBlock::Text { text: value } => text.push_str(value),
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } => tool_results.push((tool_use_id.as_str(), content.as_str())),
                    _ => {}
                }
            }
            for (tool_use_id, content) in tool_results {
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_use_id,
                    "content": content,
                }));
            }
            if !text.is_empty() || message.content.is_empty() {
                out.push(json!({"role": "user", "content": text}));
            }
        }
        Role::Assistant => {
            let mut text = String::new();
            let mut thinking = String::new();
            let mut tool_calls = Vec::new();
            let mut extras = Vec::new();
            for block in &message.content {
                match block {
                    ContentBlock::Text { text: value } => text.push_str(value),
                    ContentBlock::Thinking {
                        text: value,
                        signature,
                    } => {
                        thinking.push_str(value);
                        extras.extend(signature.as_deref().and_then(parse_tool_extra));
                    }
                    ContentBlock::ToolUse { id, name, input } => {
                        let arguments = serde_json::to_string(input).map_err(|error| {
                            OcodeError::Llm(format!(
                                "cannot serialize tool call arguments: {error}"
                            ))
                        })?;
                        let mut call = json!({
                            "id": id,
                            "type": "function",
                            "function": {"name": name, "arguments": arguments},
                        });
                        if let Some((_, extra)) = extras.iter().find(|(call_id, _)| call_id == id) {
                            call["extra_content"] = extra.clone();
                        }
                        tool_calls.push(call);
                    }
                    ContentBlock::ToolResult { .. } => {}
                }
            }
            let mut entry = Map::new();
            entry.insert("role".into(), json!("assistant"));
            if tool_calls.is_empty() {
                entry.insert("content".into(), json!(text));
            } else {
                entry.insert("tool_calls".into(), Value::Array(tool_calls));
                if text.is_empty() {
                    entry.insert("content".into(), Value::Null);
                } else {
                    entry.insert("content".into(), json!(text));
                }
            }
            if let Some(field) = &provider.reasoning_field
                && !thinking.is_empty()
            {
                entry.insert(field.clone(), json!(thinking));
            }
            out.push(Value::Object(entry));
        }
    }
    Ok(())
}

/// Some providers (Gemini's thought signatures) require data they put on a tool call to be
/// sent back with it. It travels as an empty thinking block.
fn tool_extra_block(call_id: &str, extra: &Value) -> ContentBlock {
    ContentBlock::Thinking {
        text: String::new(),
        signature: Some(format!("{TOOL_EXTRA_PREFIX}{}", json!([call_id, extra]))),
    }
}

fn parse_tool_extra(signature: &str) -> Option<(String, Value)> {
    serde_json::from_str(signature.strip_prefix(TOOL_EXTRA_PREFIX)?).ok()
}

/// The reasoning text of a message or delta, whatever the server calls it.
fn reasoning_text<'a>(value: &'a Value, configured: Option<&str>) -> Option<&'a str> {
    configured
        .into_iter()
        .chain(["reasoning_content", "reasoning"])
        .find_map(|field| {
            value
                .get(field)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        })
}

pub(crate) fn parse_response(body: &[u8], provider: &ProviderConfig) -> Result<CompletionResponse> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|error| OcodeError::Llm(format!("invalid openai response: {error}")))?;
    if let Some(error) = value.get("error") {
        return Err(OcodeError::Llm(format!(
            "openai error: {}",
            error_message(error)
        )));
    }
    let choice = value
        .get("choices")
        .and_then(|choices| choices.get(0))
        .ok_or_else(|| OcodeError::Llm("openai response has no choices".into()))?;
    let message = choice
        .get("message")
        .ok_or_else(|| OcodeError::Llm("openai response has no message".into()))?;
    let mut content = Vec::new();
    if let Some(thinking) = reasoning_text(message, provider.reasoning_field.as_deref()) {
        content.push(ContentBlock::Thinking {
            text: thinking.to_owned(),
            signature: None,
        });
    }
    if let Some(text) = message.get("content").and_then(Value::as_str)
        && !text.is_empty()
    {
        content.push(ContentBlock::text(text));
    }
    if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in tool_calls {
            let block = parse_tool_call(call)?;
            if let (ContentBlock::ToolUse { id, .. }, Some(extra)) =
                (&block, call.get("extra_content"))
            {
                content.push(tool_extra_block(id, extra));
            }
            content.push(block);
        }
    }
    let has_tool_use = content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolUse { .. }));
    let stop_reason = stop_reason_from(
        choice.get("finish_reason").and_then(Value::as_str),
        has_tool_use,
    );
    Ok(CompletionResponse {
        message: Message::new(Role::Assistant, content),
        stop_reason,
        usage: parse_usage(value.get("usage")),
    })
}

fn parse_tool_call(call: &Value) -> Result<ContentBlock> {
    let id = call
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let function = call
        .get("function")
        .ok_or_else(|| OcodeError::Llm("openai tool call has no function".into()))?;
    let name = function
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| OcodeError::Llm("openai tool call has no function name".into()))?;
    let input = match function.get("arguments") {
        Some(Value::String(raw)) => parse_tool_arguments(raw, name)?,
        Some(value) if value.is_object() => value.clone(),
        _ => Value::Object(Map::new()),
    };
    Ok(ContentBlock::ToolUse {
        id,
        name: name.to_owned(),
        input,
    })
}

fn parse_usage(value: Option<&Value>) -> Usage {
    let Some(usage) = value else {
        return Usage::default();
    };
    let prompt_tokens = usage
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_read_tokens = usage
        .get("prompt_tokens_details")
        .and_then(|details| details.get("cached_tokens"))
        .and_then(Value::as_u64)
        .or_else(|| usage.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let cache_creation_tokens = usage
        .get("prompt_tokens_details")
        .and_then(|details| details.get("cache_write_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Usage {
        input_tokens: prompt_tokens
            .saturating_sub(cache_read_tokens)
            .saturating_sub(cache_creation_tokens),
        output_tokens: usage
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        cache_read_tokens,
        cache_creation_tokens,
    }
}

fn stop_reason_from(reason: Option<&str>, has_tool_use: bool) -> StopReason {
    match reason {
        Some("stop") => StopReason::EndTurn,
        Some("tool_calls") | Some("function_call") => StopReason::ToolUse,
        Some("length") => StopReason::MaxTokens,
        Some("content_filter") => StopReason::Other("content_filter".into()),
        Some(other) => StopReason::Other(other.to_owned()),
        None if has_tool_use => StopReason::ToolUse,
        None => StopReason::EndTurn,
    }
}

#[derive(Debug, Default)]
struct ToolCallAccum {
    id: String,
    name: String,
    arguments: String,
    extra: Option<Value>,
}

pub(crate) struct StreamState {
    reasoning_field: Option<String>,
    text: String,
    thinking: String,
    tool_calls: BTreeMap<usize, ToolCallAccum>,
    finish_reason: Option<String>,
    usage: Usage,
    done: bool,
}

impl StreamState {
    pub(crate) fn new(provider: &ProviderConfig) -> Self {
        Self {
            reasoning_field: provider.reasoning_field.clone(),
            text: String::new(),
            thinking: String::new(),
            tool_calls: BTreeMap::new(),
            finish_reason: None,
            usage: Usage::default(),
            done: false,
        }
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.done || self.finish_reason.is_some()
    }

    pub(crate) fn handle_event(
        &mut self,
        event: &SseEvent,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<()> {
        let data = event.data.trim();
        self.done |= data == "[DONE]";
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        let value: Value = serde_json::from_str(data)
            .map_err(|error| OcodeError::Llm(format!("invalid openai stream chunk: {error}")))?;
        if let Some(error) = value.get("error") {
            return Err(OcodeError::Llm(format!(
                "openai stream error: {}",
                error_message(error)
            )));
        }
        if let Some(usage) = value.get("usage").filter(|usage| !usage.is_null()) {
            self.usage = parse_usage(Some(usage));
            on_event(StreamEvent::Usage(self.usage));
        }
        let Some(choices) = value.get("choices").and_then(Value::as_array) else {
            return Ok(());
        };
        for choice in choices {
            if let Some(delta) = choice.get("delta") {
                if let Some(thinking) = reasoning_text(delta, self.reasoning_field.as_deref()) {
                    self.thinking.push_str(thinking);
                    on_event(StreamEvent::ThinkingDelta(thinking.to_owned()));
                }
                if let Some(text) = delta.get("content").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    self.text.push_str(text);
                    on_event(StreamEvent::TextDelta(text.to_owned()));
                }
                if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    for call in tool_calls {
                        self.handle_tool_call_delta(call, on_event);
                    }
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                self.finish_reason = Some(reason.to_owned());
            }
        }
        Ok(())
    }

    fn handle_tool_call_delta(
        &mut self,
        call: &Value,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) {
        let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let id = call
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let function = call.get("function");
        let name = function
            .and_then(|function| function.get("name"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let arguments_delta = function
            .and_then(|function| function.get("arguments"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let entry = self.tool_calls.entry(index).or_default();
        if let Some(id) = &id {
            entry.id = id.clone();
        }
        if let Some(name) = &name {
            entry.name.push_str(name);
        }
        entry.arguments.push_str(&arguments_delta);
        if let Some(extra) = call.get("extra_content") {
            entry.extra = Some(extra.clone());
        }
        if id.is_some() || name.is_some() || !arguments_delta.is_empty() {
            on_event(StreamEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            });
        }
    }

    pub(crate) fn finish(
        self,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<CompletionResponse> {
        let mut content = Vec::new();
        if !self.thinking.is_empty() {
            content.push(ContentBlock::Thinking {
                text: self.thinking,
                signature: None,
            });
        }
        if !self.text.is_empty() {
            content.push(ContentBlock::text(self.text));
        }
        let mut has_tool_use = false;
        for (index, call) in self.tool_calls {
            if call.name.is_empty() {
                return Err(OcodeError::Llm(format!(
                    "openai stream tool call at index {index} has no name"
                )));
            }
            let input = parse_tool_arguments(&call.arguments, &call.name)?;
            if let Some(extra) = &call.extra {
                content.push(tool_extra_block(&call.id, extra));
            }
            content.push(ContentBlock::ToolUse {
                id: call.id,
                name: call.name,
                input,
            });
            has_tool_use = true;
        }
        let stop_reason = stop_reason_from(self.finish_reason.as_deref(), has_tool_use);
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
    use ocode_config::{Dialect, MaxTokensField};
    use ocode_core::ToolSpec;

    const TEXT_FIXTURE: &str = include_str!("../tests/fixtures/openai_text.sse");
    const TOOL_CALLS_FIXTURE: &str = include_str!("../tests/fixtures/openai_tool_calls.sse");
    const USAGE_FIXTURE: &str = include_str!("../tests/fixtures/openai_usage.sse");
    const THINKING_FIXTURE: &str = include_str!("../tests/fixtures/openai_thinking.sse");

    fn provider(reasoning_field: Option<&str>) -> ProviderConfig {
        ProviderConfig {
            dialect: Dialect::Openai,
            base_url: "http://127.0.0.1:9/v1".into(),
            api_key_env: "TEST_KEY".into(),
            reasoning_field: reasoning_field.map(str::to_owned),
            ..ProviderConfig::default()
        }
    }

    fn role() -> RoleConfig {
        RoleConfig {
            provider: "main".into(),
            model: "gpt-5-mini".into(),
            temperature: Some(0.3),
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

    fn run_fixture(fixture: &str, reasoning_field: Option<&str>) -> CompletionResponse {
        let provider = provider(reasoning_field);
        let mut parser = SseParser::new();
        let mut state = StreamState::new(&provider);
        let mut events = Vec::new();
        let mut on_event = |event: StreamEvent| events.push(event);
        for event in parser.feed(fixture.as_bytes()) {
            state.handle_event(&event, &mut on_event).unwrap();
        }
        for event in parser.finish() {
            state.handle_event(&event, &mut on_event).unwrap();
        }
        let response = state.finish(&mut on_event).unwrap();
        assert!(matches!(events.last(), Some(StreamEvent::Done(_))));
        response
    }

    #[test]
    fn text_fixture_streams_deltas_and_returns_message() {
        let response = run_fixture(TEXT_FIXTURE, None);
        assert_eq!(response.message.text(), "Hello, world");
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        assert_eq!(response.usage, Usage::default());
    }

    #[test]
    fn usage_fixture_emits_usage_and_splits_cached_tokens() {
        let provider = provider(None);
        let mut parser = SseParser::new();
        let mut state = StreamState::new(&provider);
        let mut events = Vec::new();
        let mut on_event = |event: StreamEvent| events.push(event);
        for event in parser.feed(USAGE_FIXTURE.as_bytes()) {
            state.handle_event(&event, &mut on_event).unwrap();
        }
        let response = state.finish(&mut on_event).unwrap();
        assert_eq!(response.message.text(), "Hi");
        assert_eq!(response.usage.input_tokens, 100);
        assert_eq!(response.usage.output_tokens, 45);
        assert_eq!(response.usage.cache_read_tokens, 20);
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::Usage(usage) if usage == &response.usage
        )));
    }

    #[test]
    fn fragmented_tool_calls_are_buffered_and_validated() {
        let provider = provider(None);
        let mut parser = SseParser::new();
        let mut state = StreamState::new(&provider);
        let mut events = Vec::new();
        let mut on_event = |event: StreamEvent| events.push(event);
        for event in parser.feed(TOOL_CALLS_FIXTURE.as_bytes()) {
            state.handle_event(&event, &mut on_event).unwrap();
        }
        let response = state.finish(&mut on_event).unwrap();
        assert_eq!(response.stop_reason, StopReason::ToolUse);
        let uses = response.message.tool_uses();
        assert_eq!(uses.len(), 2);
        assert_eq!(uses[0].0, "call_abc");
        assert_eq!(uses[0].1, "read_file");
        assert_eq!(uses[0].2, &json!({"path": "src/lib.rs"}));
        assert_eq!(uses[1].0, "call_def");
        assert_eq!(uses[1].1, "search_text");
        assert_eq!(uses[1].2, &json!({"pattern": "fn main"}));
        let deltas = events
            .iter()
            .filter(|event| matches!(event, StreamEvent::ToolCallDelta { .. }))
            .count();
        assert_eq!(deltas, 4);
    }

    #[test]
    fn invalid_tool_call_json_fails_validation() {
        let provider = provider(None);
        let mut state = StreamState::new(&provider);
        let mut on_event = |_event: StreamEvent| {};
        let chunk = SseEvent {
            event: None,
            data: concat!(
                r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","#,
                r#""function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}"#
            )
            .into(),
        };
        state.handle_event(&chunk, &mut on_event).unwrap();
        let error = state.finish(&mut on_event).unwrap_err();
        assert!(matches!(error, OcodeError::Llm(_)), "{error}");
    }

    #[test]
    fn thinking_fixture_splits_reasoning_from_text() {
        let response = run_fixture(THINKING_FIXTURE, Some("reasoning_content"));
        let thinking = response
            .message
            .content
            .iter()
            .find_map(|block| match block {
                ContentBlock::Thinking { text, .. } => Some(text.as_str()),
                _ => None,
            });
        assert_eq!(thinking, Some("Let me think about it."));
        assert_eq!(response.message.text(), "Answer");
    }

    #[test]
    fn common_reasoning_fields_are_read_without_configuration() {
        for fixture in [
            THINKING_FIXTURE.to_owned(),
            THINKING_FIXTURE.replace("reasoning_content", "reasoning"),
        ] {
            let response = run_fixture(&fixture, None);
            assert_eq!(response.message.text(), "Answer");
            assert_eq!(
                response.message.content[0],
                ContentBlock::Thinking {
                    text: "Let me think about it.".into(),
                    signature: None,
                }
            );
        }
    }

    #[test]
    fn tool_call_extras_are_echoed_on_the_next_request() {
        let extra = json!({"google": {"thought_signature": "abc"}});
        let body = json!({"choices": [{"message": {"tool_calls": [{
            "id": "c1",
            "type": "function",
            "function": {"name": "read_file", "arguments": "{}"},
            "extra_content": extra,
        }]}}]});
        let parsed = parse_response(body.to_string().as_bytes(), &provider(None)).unwrap();
        let mut out = Vec::new();
        append_message(&mut out, &parsed.message, &provider(None)).unwrap();
        assert_eq!(out[0]["tool_calls"][0]["extra_content"], extra);
    }

    #[test]
    fn request_uses_quirk_flags() {
        let provider = ProviderConfig {
            dialect: Dialect::Openai,
            base_url: "http://127.0.0.1:9/v1".into(),
            api_key_env: "TEST_KEY".into(),
            max_tokens_field: MaxTokensField::MaxCompletionTokens,
            supports_temperature: false,
            stream_include_usage: true,
            reasoning_field: Some("reasoning_content".into()),
            ..ProviderConfig::default()
        };
        let request = CompletionRequest {
            model: String::new(),
            system: Some("sys".into()),
            messages: vec![Message::user("hi")],
            tools: vec![ToolSpec {
                name: "read_file".into(),
                description: "read a file".into(),
                input_schema: json!({"type": "object"}),
            }],
            max_tokens: 0,
            temperature: Some(0.9),
            effort: None,
        };
        let built = build(&provider, &request, "sk-test", true).unwrap();
        assert_eq!(built.url, "http://127.0.0.1:9/v1/chat/completions");
        assert_eq!(built.body["model"], "gpt-5-mini");
        assert_eq!(built.body["max_completion_tokens"], 4096);
        assert!(built.body.get("max_tokens").is_none());
        assert!(built.body.get("temperature").is_none());
        assert_eq!(built.body["stream"], true);
        assert_eq!(built.body["stream_options"], json!({"include_usage": true}));
        assert_eq!(
            built.body["messages"][0],
            json!({"role": "system", "content": "sys"})
        );
        assert_eq!(
            built.body["tools"][0],
            json!({
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "read a file",
                    "parameters": {"type": "object"},
                }
            })
        );
        assert!(
            built
                .headers
                .contains(&("authorization".into(), "Bearer sk-test".into()))
        );
    }

    #[test]
    fn request_omits_temperature_and_stream_options_when_unsupported() {
        let provider = ProviderConfig {
            base_url: "http://127.0.0.1:9/v1/".into(),
            ..ProviderConfig::default()
        };
        let request = CompletionRequest {
            model: "m".into(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: Vec::new(),
            max_tokens: 12,
            temperature: Some(0.5),
            effort: None,
        };
        let built = build(&provider, &request, "k", false).unwrap();
        assert_eq!(built.url, "http://127.0.0.1:9/v1/chat/completions");
        assert_eq!(built.body["max_tokens"], 12);
        assert_eq!(built.body["temperature"], 0.5);
        assert_eq!(built.body["stream"], false);
        assert!(built.body.get("stream_options").is_none());
        assert!(built.body.get("tools").is_none());
    }

    #[test]
    fn request_encodes_assistant_tool_calls_tool_results_and_reasoning() {
        let provider = ProviderConfig {
            reasoning_field: Some("reasoning_content".into()),
            ..ProviderConfig::default()
        };
        let requests = vec![
            Message::user("read it"),
            Message::new(
                Role::Assistant,
                vec![
                    ContentBlock::Thinking {
                        text: "need the file".into(),
                        signature: None,
                    },
                    ContentBlock::ToolUse {
                        id: "call_1".into(),
                        name: "read_file".into(),
                        input: json!({"path": "a.rs"}),
                    },
                ],
            ),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("call_1", "contents", false)],
            ),
        ];
        let request = CompletionRequest {
            model: "m".into(),
            system: None,
            messages: requests,
            tools: Vec::new(),
            max_tokens: 50,
            temperature: None,
            effort: None,
        };
        let built = build(&provider, &request, "k", false).unwrap();
        let messages = built.body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        let assistant = &messages[1];
        assert_eq!(assistant["role"], "assistant");
        assert_eq!(assistant["reasoning_content"], "need the file");
        assert_eq!(assistant["tool_calls"][0]["id"], "call_1");
        assert_eq!(assistant["tool_calls"][0]["type"], "function");
        assert_eq!(assistant["tool_calls"][0]["function"]["name"], "read_file");
        assert_eq!(
            assistant["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"a.rs\"}"
        );
        assert_eq!(
            messages[2],
            json!({"role": "tool", "tool_call_id": "call_1", "content": "contents"})
        );
    }

    #[test]
    fn non_streaming_response_parses_message_usage_and_tool_calls() {
        let provider = provider(Some("reasoning_content"));
        let body = json!({
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "calling",
                    "reasoning_content": "why",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {
                "prompt_tokens": 30,
                "completion_tokens": 10,
                "prompt_tokens_details": {"cached_tokens": 5}
            }
        });
        let parsed = parse_response(body.to_string().as_bytes(), &provider).unwrap();
        assert_eq!(parsed.stop_reason, StopReason::ToolUse);
        assert_eq!(parsed.message.text(), "calling");
        assert_eq!(parsed.message.tool_uses()[0].2, &json!({"path": "a.rs"}));
        assert_eq!(parsed.usage.input_tokens, 25);
        assert_eq!(parsed.usage.output_tokens, 10);
        assert_eq!(parsed.usage.cache_read_tokens, 5);
    }

    #[test]
    fn stream_error_event_is_reported() {
        let provider = provider(None);
        let mut state = StreamState::new(&provider);
        let mut on_event = |_event: StreamEvent| {};
        let error = state
            .handle_event(
                &SseEvent {
                    event: None,
                    data: r#"{"error":{"message":"rate limited"}}"#.into(),
                },
                &mut on_event,
            )
            .unwrap_err();
        assert!(matches!(error, OcodeError::Llm(_)), "{error}");
        assert!(error.to_string().contains("rate limited"));
    }
}
