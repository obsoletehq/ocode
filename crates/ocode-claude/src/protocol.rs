//! The CLI's stream-json messages: what ocode writes and how it reads what comes back.

use std::collections::{HashMap, HashSet};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use ocode_core::{ApprovalDecision, CompactionTrigger, Effort, OcodeError, PolicyMode, Usage};
use serde_json::{Value, json};

use crate::ClaudeEvent;

/// Tools that need an interactive dialog or change the mode behind ocode's back.
const DISALLOWED_TOOLS: &str = "AskUserQuestion,EnterPlanMode,ExitPlanMode";

/// Tools plan mode may still ask about, for example to read outside the project.
const READ_ONLY_TOOLS: [&str; 6] = ["Read", "Glob", "Grep", "LS", "WebFetch", "WebSearch"];

pub(crate) fn mode_name(mode: PolicyMode) -> &'static str {
    match mode {
        PolicyMode::Plan => "plan",
        PolicyMode::Ask => "default",
        PolicyMode::Safe => "acceptEdits",
        PolicyMode::Bypass => "bypassPermissions",
    }
}

pub(crate) struct LaunchArgs<'a> {
    pub model: Option<&'a str>,
    pub effort: Option<Effort>,
    pub mode: PolicyMode,
    pub resume: Option<&'a str>,
    pub append_system_prompt: Option<&'a str>,
    pub disable_tools: bool,
    pub trust_project_settings: bool,
    /// Lets a running session switch to bypass later.
    pub allow_bypass: bool,
}

pub(crate) fn launch_args(launch: &LaunchArgs<'_>) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--replay-user-messages",
        "--permission-prompt-tool",
        "stdio",
        "--thinking-display",
        "summarized",
        "--disallowedTools",
        DISALLOWED_TOOLS,
        "--permission-mode",
        mode_name(launch.mode),
    ]
    .map(String::from)
    .to_vec();
    let mut option = |flag: &str, value: &str| args.extend([flag.to_string(), value.to_string()]);
    if let Some(model) = launch.model {
        option("--model", model);
    }
    match launch.effort {
        Some(Effort::Off) => option("--thinking", "disabled"),
        Some(effort) => option("--effort", effort.as_str()),
        None => {}
    }
    if let Some(resume) = launch.resume {
        option("--resume", resume);
    }
    if let Some(prompt) = launch.append_system_prompt {
        option("--append-system-prompt", prompt);
    }
    if launch.disable_tools {
        option("--tools", "");
        args.push("--strict-mcp-config".into());
    }
    if !launch.trust_project_settings {
        // Also keeps out the project's `.mcp.json`, agents, skills and commands, while the
        // user's own configuration still applies.
        args.extend(["--setting-sources".into(), "user".into()]);
    }
    if launch.allow_bypass {
        args.push("--allow-dangerously-skip-permissions".into());
    }
    args
}

pub(crate) fn user_message(uuid: &str, texts: &[String]) -> Value {
    let content: Vec<Value> = texts
        .iter()
        .map(|text| json!({"type": "text", "text": text}))
        .collect();
    json!({
        "type": "user",
        "uuid": uuid,
        "parent_tool_use_id": null,
        "message": {"role": "user", "content": content},
    })
}

pub(crate) fn control_request(id: &str, request: Value) -> Value {
    json!({"type": "control_request", "request_id": id, "request": request})
}

pub(crate) fn control_success(id: &str, response: Value) -> Value {
    json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": id, "response": response},
    })
}

pub(crate) fn control_error(id: &str, error: &str) -> Value {
    json!({
        "type": "control_response",
        "response": {"subtype": "error", "request_id": id, "error": error},
    })
}

/// A `can_use_tool` request of the CLI.
#[derive(Debug, Clone)]
pub(crate) struct ToolPermission {
    pub id: String,
    pub tool: String,
    pub input: Value,
    pub description: Option<String>,
    suggestions: Vec<Value>,
    tool_use_id: Option<String>,
}

impl ToolPermission {
    pub(crate) fn parse(id: &str, request: &Value) -> Self {
        let text = |key: &str| request.get(key).and_then(Value::as_str).map(String::from);
        Self {
            id: id.to_string(),
            tool: text("tool_name").unwrap_or_else(|| "unknown".into()),
            input: request.get("input").cloned().unwrap_or_else(|| json!({})),
            description: text("description").or_else(|| text("decision_reason")),
            suggestions: request
                .get("permission_suggestions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            tool_use_id: text("tool_use_id"),
        }
    }

    /// The answer the mode gives on its own, without asking anyone.
    pub(crate) fn automatic(&self, mode: PolicyMode) -> Option<Value> {
        match mode {
            PolicyMode::Bypass => Some(self.answer(ApprovalDecision::Approve)),
            PolicyMode::Plan if !READ_ONLY_TOOLS.contains(&self.tool.as_str()) => {
                Some(self.deny(
                    "Plan mode is read-only. Do not change anything; present the plan as text.",
                ))
            }
            _ => None,
        }
    }

    pub(crate) fn answer(&self, decision: ApprovalDecision) -> Value {
        match decision {
            ApprovalDecision::Approve => self.allow(Vec::new()),
            ApprovalDecision::ApproveAlways => self.allow(self.session_rules()),
            ApprovalDecision::Deny => self.deny("The user denied this action."),
            ApprovalDecision::Timeout => {
                self.deny("The approval request timed out, so the action was denied.")
            }
        }
    }

    /// The suggested allow rules, kept for this session only: saving them would write into the
    /// repository's `.claude` settings, which an untrusted project ignores and a trusted one
    /// would have to be trusted for again.
    fn session_rules(&self) -> Vec<Value> {
        self.suggestions
            .iter()
            .filter(|rule| rule["type"] == "addRules" && rule["behavior"] == "allow")
            .map(|rule| {
                let mut rule = rule.clone();
                rule["destination"] = json!("session");
                rule
            })
            .collect()
    }

    fn allow(&self, rules: Vec<Value>) -> Value {
        let mut response = json!({"behavior": "allow", "updatedInput": self.input});
        if !rules.is_empty() {
            response["updatedPermissions"] = Value::Array(rules);
        }
        self.respond(response)
    }

    fn deny(&self, message: &str) -> Value {
        self.respond(json!({"behavior": "deny", "message": message}))
    }

    fn respond(&self, mut response: Value) -> Value {
        if let Some(tool_use_id) = &self.tool_use_id {
            response["toolUseID"] = json!(tool_use_id);
        }
        control_success(&self.id, response)
    }
}

/// What the stream of one turn has said so far.
#[derive(Default)]
pub(crate) struct Transcript {
    pub text: String,
    /// Sum of the per-request usage already sent as events.
    pub usage: Usage,
    thinking: HashMap<u64, Instant>,
    open_text: HashSet<u64>,
    tool_calls: HashSet<String>,
    /// `assistant.error` of the CLI's last API failure.
    api_error: Option<String>,
    rate_limit: Option<Value>,
}

impl Transcript {
    /// Turns one message into events. Unknown messages and subagent internals are ignored.
    pub(crate) fn ingest(&mut self, message: &Value, emit: &mut dyn FnMut(ClaudeEvent)) {
        if !message["parent_tool_use_id"].is_null() {
            return;
        }
        match message["type"].as_str() {
            Some("stream_event") => self.stream_event(&message["event"], emit),
            Some("assistant") => self.assistant(message, emit),
            Some("user") => tool_results(message, emit),
            Some("system") if message["subtype"] == "compact_boundary" => {
                let metadata = &message["compact_metadata"];
                emit(ClaudeEvent::Compaction {
                    trigger: if metadata["trigger"] == "manual" {
                        CompactionTrigger::Manual
                    } else {
                        CompactionTrigger::Auto
                    },
                    tokens_before: metadata["pre_tokens"].as_u64(),
                    tokens_after: metadata["post_tokens"].as_u64(),
                });
            }
            Some("rate_limit_event") => {
                self.rate_limit = Some(message["rate_limit_info"].clone());
            }
            _ => {}
        }
    }

    fn stream_event(&mut self, event: &Value, emit: &mut dyn FnMut(ClaudeEvent)) {
        let index = event["index"].as_u64().unwrap_or(0);
        match event["type"].as_str() {
            Some("content_block_start") => match event["content_block"]["type"].as_str() {
                Some("thinking") => {
                    self.thinking.insert(index, Instant::now());
                }
                Some("text") => {
                    self.open_text.insert(index);
                    if !self.text.is_empty() {
                        self.text.push_str("\n\n");
                    }
                }
                _ => {}
            },
            Some("content_block_delta") => {
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        if let Some(text) = delta["text"].as_str().filter(|t| !t.is_empty()) {
                            self.text.push_str(text);
                            emit(ClaudeEvent::TextDelta(text.to_string()));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(text) = delta["thinking"].as_str().filter(|t| !t.is_empty()) {
                            emit(ClaudeEvent::ThinkingDelta(text.to_string()));
                        }
                    }
                    _ => {}
                }
            }
            Some("content_block_stop") => {
                self.open_text.remove(&index);
                self.finish_thinking(index, emit);
            }
            // The only place with the final token counts of a request; the `assistant`
            // messages repeat the counts from its start.
            Some("message_delta") => {
                if let Some(usage) = parse_usage(&event["usage"]) {
                    add_usage(&mut self.usage, usage);
                    emit(ClaudeEvent::Usage(usage));
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finish_all_thinking(&mut self, emit: &mut dyn FnMut(ClaudeEvent)) {
        let open: Vec<u64> = self.thinking.keys().copied().collect();
        for index in open {
            self.finish_thinking(index, emit);
        }
    }

    fn finish_thinking(&mut self, index: u64, emit: &mut dyn FnMut(ClaudeEvent)) {
        if let Some(started) = self.thinking.remove(&index) {
            emit(ClaudeEvent::ThinkingDone {
                duration_ms: started.elapsed().as_millis() as u64,
            });
        }
    }

    fn assistant(&mut self, message: &Value, emit: &mut dyn FnMut(ClaudeEvent)) {
        if let Some(error) = message["error"].as_str() {
            self.api_error = Some(error.to_string());
            return;
        }
        for block in blocks(message) {
            if block["type"] != "tool_use" {
                continue;
            }
            let Some(id) = block["id"].as_str() else {
                continue;
            };
            if self.tool_calls.insert(id.to_string()) {
                emit(ClaudeEvent::ToolCall {
                    id: id.to_string(),
                    name: block["name"].as_str().unwrap_or("unknown").to_string(),
                    input: block["input"].clone(),
                });
            }
        }
    }

    /// The error of a failed `result`, in words that say what to do.
    pub(crate) fn failure(&self, result: &Value) -> OcodeError {
        let detail = result["errors"]
            .as_array()
            .map(|errors| {
                errors
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .filter(|errors| !errors.is_empty())
            .or_else(|| result["result"].as_str().map(String::from))
            .unwrap_or_else(|| {
                result["subtype"]
                    .as_str()
                    .unwrap_or("unknown failure")
                    .to_string()
            });
        let detail = crate::process::redact(&detail);
        let status = result["api_error_status"].as_u64();
        let kind = self.api_error.as_deref();
        let limit = self
            .rate_limit
            .as_ref()
            .filter(|info| info["status"] == "rejected");

        let message = if result["api_error"] == "no_credential" {
            "claude is not logged in; run `claude auth login`".to_string()
        } else if kind == Some("authentication_failed") || status == Some(401) {
            format!("claude login expired or was rejected; run `claude auth login` ({detail})")
        } else if limit.is_some() || kind == Some("rate_limit") || status == Some(429) {
            let reset = limit
                .and_then(|info| info["resetsAt"].as_u64())
                .map(|at| format!(", resets in {}", until(at)))
                .unwrap_or_default();
            format!("claude plan limit reached{reset} ({detail})")
        } else {
            format!("claude failed: {detail}")
        };
        OcodeError::Llm(message)
    }
}

fn until(unix_seconds: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let minutes = unix_seconds.saturating_sub(now).div_ceil(60);
    match (minutes / 1440, minutes / 60 % 24, minutes % 60) {
        (0, 0, minutes) => format!("{minutes}m"),
        (0, hours, minutes) => format!("{hours}h {minutes}m"),
        (days, hours, _) => format!("{days}d {hours}h"),
    }
}

fn blocks(message: &Value) -> &[Value] {
    message["message"]["content"]
        .as_array()
        .map_or(&[], Vec::as_slice)
}

fn tool_results(message: &Value, emit: &mut dyn FnMut(ClaudeEvent)) {
    for block in blocks(message) {
        if block["type"] != "tool_result" {
            continue;
        }
        let Some(id) = block["tool_use_id"].as_str() else {
            continue;
        };
        let content = match &block["content"] {
            Value::String(text) => text.clone(),
            Value::Array(parts) => parts
                .iter()
                .map(|part| match part["text"].as_str() {
                    Some(text) => text.to_string(),
                    None => format!("[{}]", part["type"].as_str().unwrap_or("content")),
                })
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };
        emit(ClaudeEvent::ToolResult {
            id: id.to_string(),
            content,
            is_error: block["is_error"].as_bool().unwrap_or(false),
        });
    }
}

pub(crate) fn parse_usage(usage: &Value) -> Option<Usage> {
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    usage.is_object().then(|| Usage {
        input_tokens: count("input_tokens"),
        output_tokens: count("output_tokens"),
        cache_read_tokens: count("cache_read_input_tokens"),
        cache_creation_tokens: count("cache_creation_input_tokens"),
    })
}

pub(crate) fn add_usage(total: &mut Usage, more: Usage) {
    total.input_tokens += more.input_tokens;
    total.output_tokens += more.output_tokens;
    total.cache_read_tokens += more.cache_read_tokens;
    total.cache_creation_tokens += more.cache_creation_tokens;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(mode: PolicyMode) -> LaunchArgs<'static> {
        LaunchArgs {
            model: None,
            effort: None,
            mode,
            resume: None,
            append_system_prompt: None,
            disable_tools: false,
            trust_project_settings: true,
            allow_bypass: true,
        }
    }

    fn value_of<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        let at = args.iter().position(|arg| arg == flag)?;
        args.get(at + 1).map(String::as_str)
    }

    #[test]
    fn policy_modes_map_to_cli_modes() {
        for (mode, name) in [
            (PolicyMode::Plan, "plan"),
            (PolicyMode::Ask, "default"),
            (PolicyMode::Safe, "acceptEdits"),
            (PolicyMode::Bypass, "bypassPermissions"),
        ] {
            let args = launch_args(&launch(mode));
            assert_eq!(value_of(&args, "--permission-mode"), Some(name));
        }
    }

    #[test]
    fn options_become_flags() {
        let args = launch_args(&LaunchArgs {
            model: Some("haiku"),
            effort: Some(Effort::Max),
            resume: Some("abc"),
            append_system_prompt: Some("be brief"),
            disable_tools: true,
            ..launch(PolicyMode::Safe)
        });
        assert_eq!(value_of(&args, "--model"), Some("haiku"));
        assert_eq!(value_of(&args, "--effort"), Some("max"));
        assert_eq!(value_of(&args, "--resume"), Some("abc"));
        assert_eq!(value_of(&args, "--append-system-prompt"), Some("be brief"));
        assert_eq!(value_of(&args, "--tools"), Some(""));

        let off = launch_args(&LaunchArgs {
            effort: Some(Effort::Off),
            ..launch(PolicyMode::Safe)
        });
        assert_eq!(value_of(&off, "--thinking"), Some("disabled"));
        assert!(!off.contains(&"--effort".to_string()));
        assert!(!off.contains(&"--tools".to_string()));
    }

    #[test]
    fn an_untrusted_project_contributes_no_settings() {
        let trusted = launch_args(&launch(PolicyMode::Safe));
        assert_eq!(value_of(&trusted, "--setting-sources"), None);
        let untrusted = launch_args(&LaunchArgs {
            trust_project_settings: false,
            ..launch(PolicyMode::Safe)
        });
        assert_eq!(value_of(&untrusted, "--setting-sources"), Some("user"));
    }

    #[test]
    fn a_future_reset_is_shown_as_time_left() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(until(now + 2 * 3600 + 300), "2h 5m");
        assert_eq!(until(now + 3 * 86400 + 3600), "3d 1h");
        assert_eq!(until(0), "0m");
    }
}
