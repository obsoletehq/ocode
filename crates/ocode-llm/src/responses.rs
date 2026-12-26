//! OpenAI Responses API, used statelessly: nothing is stored server side, so reasoning and
//! message phases are kept in the transcript and sent back.

use std::collections::BTreeMap;

use ocode_config::{ProviderConfig, RoleConfig};
use ocode_core::{
    CompletionRequest, CompletionResponse, ContentBlock, Effort, Message, OcodeError, Result, Role,
    StopReason, Usage,
};
use serde_json::{Map, Value, json};

use crate::sse::SseEvent;
use crate::thinking::{self, RESPONSES_PREFIX};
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
    let url = format!("{}/responses", provider.base_url.trim_end_matches('/'));
    let model = effective_model(role, request);
    let configured_max_tokens = effective_max_tokens(role, request);
    let effort = thinking::resolve_effort(role, request);
    let plan = thinking::responses(
        provider,
        &model,
        options.reasoning.then_some(effort).flatten(),
        configured_max_tokens,
    );
    let mut reasoning = Map::new();
    if let Some(level) = plan.effort {
        reasoning.insert("effort".into(), json!(level));
    }
    if options.reasoning && options.summary && role.show_thinking && plan.wants_summary {
        reasoning.insert("summary".into(), json!("auto"));
    }
    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    if let Some(system) = &request.system {
        body.insert("instructions".into(), json!(system));
    }
    body.insert(
        "input".into(),
        Value::Array(build_input(&request.messages, options.history_thinking)?),
    );
    body.insert("max_output_tokens".into(), json!(plan.max_tokens));
    let sends_reasoning = !reasoning.is_empty();
    if sends_reasoning {
        body.insert("reasoning".into(), Value::Object(reasoning));
    }
    if !request.tools.is_empty() {
        let tools = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema,
                    // Strict is the default here and rejects optional parameters.
                    "strict": false,
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    if provider.supports_temperature
        && !plan.omit_temperature
        && let Some(temperature) = request.temperature.or(role.temperature)
    {
        body.insert("temperature".into(), temperature_value(temperature));
    }
    body.insert("store".into(), json!(false));
    body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    body.insert("stream".into(), json!(options.stream));
    let mut headers = vec![("content-type".into(), "application/json".into())];
    if let Some(api_key) = api_key {
        headers.push(("authorization".into(), format!("Bearer {api_key}")));
    }
    Ok(HttpRequest {
        url,
        headers,
        body: Value::Object(body),
        reasoning: sends_reasoning,
        raised_max_tokens: plan.max_tokens > configured_max_tokens,
    })
}

/// A kept output item, or the phase of the assistant text that follows it.
fn kept(value: &Value, text: String) -> ContentBlock {
    ContentBlock::Thinking {
        text,
        signature: Some(format!("{RESPONSES_PREFIX}{value}")),
    }
}

fn build_input(messages: &[Message], keep_reasoning: bool) -> Result<Vec<Value>> {
    let mut input = Vec::new();
    for message in messages {
        let role = match message.role {
            Role::Assistant => "assistant",
            Role::System => "developer",
            Role::User | Role::Tool => "user",
        };
        let mut phase = None;
        for block in &message.content {
            match block {
                ContentBlock::Text { text } if !text.is_empty() => {
                    let mut item = json!({"role": role, "content": text});
                    if let Some(phase) = phase.take() {
                        item["phase"] = phase;
                    }
                    input.push(item);
                }
                ContentBlock::Text { .. } => {}
                ContentBlock::Thinking { signature, .. } => {
                    // Thinking from other providers means nothing to this API.
                    let Some(mut item) = signature
                        .as_deref()
                        .and_then(|signature| signature.strip_prefix(RESPONSES_PREFIX))
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    else {
                        continue;
                    };
                    if item["type"] == "phase" {
                        phase = item.get_mut("phase").map(Value::take);
                    } else if keep_reasoning {
                        input.push(item);
                    }
                }
                ContentBlock::ToolUse {
                    id,
                    name,
                    input: arguments,
                } => {
                    let arguments = serde_json::to_string(arguments).map_err(|error| {
                        OcodeError::Llm(format!("cannot serialize tool call arguments: {error}"))
                    })?;
                    input.push(json!({
                        "type": "function_call",
                        "call_id": id,
                        "name": name,
                        "arguments": arguments,
                    }));
                }
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => input.push(json!({
                    "type": "function_call_output",
                    "call_id": tool_use_id,
                    "output": content,
                })),
            }
        }
        // A turn cut off while thinking: the server rejects reasoning with nothing after it.
        while input.last().is_some_and(|item| item["type"] == "reasoning") {
            input.pop();
        }
    }
    Ok(input)
}

/// The `text` fields of an array of parts, such as a summary or message content.
fn part_texts(parts: &Value) -> Vec<&str> {
    parts
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part.get("text").or_else(|| part.get("refusal")))
        .filter_map(Value::as_str)
        .filter(|text| !text.is_empty())
        .collect()
}

fn push_item(content: &mut Vec<ContentBlock>, item: &Value) -> Result<()> {
    match item["type"].as_str() {
        Some("reasoning") => {
            let mut text = part_texts(&item["summary"]).join("\n\n");
            if text.is_empty() {
                text = part_texts(&item["content"]).join("\n\n");
            }
            // Without the encrypted form there is nothing the server could restore.
            if item["encrypted_content"].is_string() {
                content.push(kept(item, text));
            } else if !text.is_empty() {
                content.push(ContentBlock::Thinking {
                    text,
                    signature: None,
                });
            }
        }
        Some("message") => {
            let text = part_texts(&item["content"]).concat();
            if !text.is_empty() {
                if let Some(phase) = item["phase"].as_str() {
                    content.push(kept(
                        &json!({"type": "phase", "phase": phase}),
                        String::new(),
                    ));
                }
                content.push(ContentBlock::text(text));
            }
        }
        // A call cut off by the output limit has partial arguments.
        Some("function_call") if item["status"] != "incomplete" => {
            let name = item["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .ok_or_else(|| OcodeError::Llm("openai function call has no name".into()))?;
            let id = item["call_id"]
                .as_str()
                .ok_or_else(|| OcodeError::Llm("openai function call has no call_id".into()))?;
            let arguments = item["arguments"].as_str().unwrap_or_default();
            content.push(ContentBlock::tool_use(
                id,
                name,
                parse_tool_arguments(arguments, name)?,
            ));
        }
        _ => {}
    }
    Ok(())
}

fn parse_usage(value: &Value) -> Usage {
    let count = |value: &Value| value.as_u64().unwrap_or(0);
    let cache_read_tokens = count(&value["input_tokens_details"]["cached_tokens"]);
    let cache_creation_tokens = count(&value["input_tokens_details"]["cache_write_tokens"]);
    Usage {
        // `input_tokens` includes both cache figures.
        input_tokens: count(&value["input_tokens"])
            .saturating_sub(cache_read_tokens)
            .saturating_sub(cache_creation_tokens),
        output_tokens: count(&value["output_tokens"]),
        cache_read_tokens,
        cache_creation_tokens,
    }
}

fn failure(error: &Value) -> OcodeError {
    let message = error_message(error);
    let message = match error["code"].as_str() {
        Some(code) => format!("{code}: {message}"),
        None => message,
    };
    OcodeError::Llm(format!("openai error: {message}"))
}

/// Builds the result from a finished response object and its output items.
fn complete(response: &Value, items: &[&Value]) -> Result<CompletionResponse> {
    if response["status"] == "failed" || !response["error"].is_null() {
        return Err(failure(&response["error"]));
    }
    let mut content = Vec::new();
    for item in items {
        push_item(&mut content, item)?;
    }
    let has_tool_use = content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolUse { .. }));
    let stop_reason = match response["incomplete_details"]["reason"].as_str() {
        Some("max_output_tokens") => StopReason::MaxTokens,
        Some(other) => StopReason::Other(other.to_owned()),
        None if has_tool_use => StopReason::ToolUse,
        None => StopReason::EndTurn,
    };
    Ok(CompletionResponse {
        message: Message::new(Role::Assistant, content),
        stop_reason,
        usage: parse_usage(&response["usage"]),
    })
}

pub(crate) fn parse_response(body: &[u8]) -> Result<CompletionResponse> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|error| OcodeError::Llm(format!("invalid openai response: {error}")))?;
    let items: Vec<&Value> = value["output"].as_array().into_iter().flatten().collect();
    if value["output"].is_null() && value["error"].is_null() {
        return Err(OcodeError::Llm("openai response has no output".into()));
    }
    complete(&value, &items)
}

#[derive(Default)]
pub(crate) struct StreamState {
    items: BTreeMap<u64, Value>,
    finished: Option<Value>,
}

impl StreamState {
    pub(crate) fn is_complete(&self) -> bool {
        self.finished.is_some()
    }

    pub(crate) fn handle_event(
        &mut self,
        event: &SseEvent,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<()> {
        let data = event.data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        let mut value: Value = serde_json::from_str(data)
            .map_err(|error| OcodeError::Llm(format!("invalid openai stream event: {error}")))?;
        let index = value["output_index"].as_u64().unwrap_or(0);
        let delta = value["delta"].as_str().filter(|delta| !delta.is_empty());
        match value["type"].as_str().unwrap_or_default() {
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(delta) = delta {
                    on_event(StreamEvent::TextDelta(delta.to_owned()));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(delta) = delta {
                    on_event(StreamEvent::ThinkingDelta(delta.to_owned()));
                }
            }
            "response.reasoning_summary_part.added" => {
                if value["summary_index"].as_u64().unwrap_or(0) > 0 {
                    on_event(StreamEvent::ThinkingDelta("\n\n".into()));
                }
            }
            "response.output_item.added" => {
                let item = &value["item"];
                if item["type"] == "function_call" {
                    on_event(StreamEvent::ToolCallDelta {
                        index: index as usize,
                        id: item["call_id"].as_str().map(str::to_owned),
                        name: item["name"].as_str().map(str::to_owned),
                        arguments_delta: String::new(),
                    });
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(delta) = delta {
                    on_event(StreamEvent::ToolCallDelta {
                        index: index as usize,
                        id: None,
                        name: None,
                        arguments_delta: delta.to_owned(),
                    });
                }
            }
            "response.output_item.done" => {
                self.items.insert(index, value["item"].take());
            }
            "response.completed" | "response.incomplete" => {
                let response = value["response"].take();
                if !response["usage"].is_null() {
                    on_event(StreamEvent::Usage(parse_usage(&response["usage"])));
                }
                self.finished = Some(response);
            }
            "response.failed" => return Err(failure(&value["response"]["error"])),
            "error" => return Err(failure(&value)),
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn finish(
        self,
        on_event: &mut (dyn FnMut(StreamEvent) + Send),
    ) -> Result<CompletionResponse> {
        let response = self.finished.unwrap_or_default();
        let mut items: Vec<&Value> = self.items.values().collect();
        // Some compatible servers only list the output on the final event.
        if items.is_empty() {
            items = response["output"]
                .as_array()
                .into_iter()
                .flatten()
                .collect();
        }
        let parsed = complete(&response, &items)?;
        on_event(StreamEvent::Done(parsed.stop_reason.clone()));
        Ok(parsed)
    }
}

/// Effort level names on this API.
pub(crate) fn level(effort: Effort, model: &str) -> &'static str {
    match effort {
        Effort::Off => "none",
        // GPT-5 models stop at xhigh.
        Effort::Max if model.starts_with("gpt-5") => "xhigh",
        effort => effort.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasoning_with_nothing_after_it_is_not_replayed() {
        let reasoning = json!({"type": "reasoning", "encrypted_content": "blob"});
        let messages = [
            Message::new(Role::Assistant, vec![kept(&reasoning, "Plan".into())]),
            Message::new(Role::User, vec![ContentBlock::text("continue")]),
        ];
        assert_eq!(
            build_input(&messages, true).unwrap(),
            vec![json!({"role": "user", "content": "continue"})]
        );
    }
}
