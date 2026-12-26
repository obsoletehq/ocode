//! The agent loop: stream completion, run tools, compact the transcript, honor budget and cancellation.

use std::sync::Arc;

use ocode_config::Config;
use ocode_core::{
    BudgetStatus, BudgetTracker, CompletionRequest, ContentBlock, Message, Result, Role,
    StopReason, TaskId, ToolCall,
};
use ocode_llm::compaction::{
    apply_compaction, estimate_tokens, should_compact, truncate_old_tool_results,
};
use ocode_llm::{LlmClient, StreamEvent};
use ocode_protocol::Event;
use ocode_tools::{ToolContext, ToolRegistry};
use tokio_util::sync::CancellationToken;

use crate::EventSink;

pub const KEEP_MIN_CHARS_FOR_TRUNCATION: usize = 2048;

const MAX_MENU_NUDGES: u32 = 2;
const MENU_NUDGE: &str = "Do not end your turn with a menu of options. The user already told you what they want. Decide yourself, act with tools, and finish the task.";
const TOOLS_NUDGE: &str = "You have tools for this. Call web_search or web_fetch now instead of answering from memory. Missing context like the user's location can be fetched too, for example https://ipinfo.io/json, and weather or other live facts come from a search or an API. Do not ask the user for facts you can find. Answer briefly with what you found.";
const REFUSAL_PHRASES: [&str; 11] = [
    "i don't have",
    "i do not have",
    "i can't access",
    "i cannot access",
    "i can't browse",
    "cannot browse",
    "i can't check",
    "i cannot check",
    "can't look up",
    "unable to access",
    "no internet access",
];
const WEB_TOPICS: [&str; 6] = ["weather", "search", "web", "internet", "browse", "online"];

fn emit_step_break(sink: &Arc<dyn EventSink>, task_id: TaskId, emit_deltas: bool) {
    if emit_deltas {
        sink.emit(Event::AgentDelta {
            task_id,
            text: "\n\n".to_owned(),
        });
    }
}

/// Detects a reply that claims it cannot check something online although web tools are available.
pub fn claims_it_cannot_look_things_up(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.to_ascii_lowercase();
        REFUSAL_PHRASES.iter().any(|phrase| line.contains(phrase))
            && WEB_TOPICS.iter().any(|topic| line.contains(topic))
    })
}

/// Detects an assistant turn that stopped to ask the user to choose instead of acting.
pub fn looks_like_decision_menu(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    if lowered.contains("which do you want")
        || lowered.contains("which one do you want")
        || lowered.contains("which do you prefer")
        || lowered.contains("which option")
        || lowered.contains("what should i do next")
    {
        return true;
    }
    let mut options = 0;
    for line in text.lines() {
        let trimmed = line.trim().trim_start_matches('*');
        let bytes = trimmed.as_bytes();
        let letter_option = bytes.len() >= 3
            && matches!(bytes[0], b'A' | b'B' | b'C')
            && matches!(bytes[1], b')' | b'.');
        if letter_option {
            options += 1;
        }
    }
    options >= 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_to_use_web_tools_is_detected() {
        assert!(claims_it_cannot_look_things_up(
            "I can't check the weather directly, I don't have a weather tool."
        ));
        assert!(claims_it_cannot_look_things_up(
            "I cannot access the internet from here."
        ));
        assert!(!claims_it_cannot_look_things_up(
            "Tomorrow is rain at +3C, fetched from wttr.in."
        ));
        assert!(!claims_it_cannot_look_things_up(
            "I don't have write access to that directory."
        ));
    }

    #[test]
    fn asks_user_for_input_catches_menus_and_questions() {
        assert!(asks_user_for_input("Which file should I edit?"));
        assert!(asks_user_for_input("Pick one:\nA) red\nB) blue"));
        assert!(!asks_user_for_input("Done. The file was written."));
        assert!(!asks_user_for_input(""));
    }

    #[test]
    fn menu_detection_catches_letter_options_and_questions() {
        assert!(looks_like_decision_menu(
            "One decision:\n\n**A.** squash\n**B.** keep\n\nWhich do you want?"
        ));
        assert!(looks_like_decision_menu("A) push\nB) don't\n"));
        assert!(!looks_like_decision_menu("Done. The file was written."));
        assert!(!looks_like_decision_menu("Only one option here."));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStop {
    Completed,
    MaxSteps,
    PausedBudget,
    Cancelled,
    AwaitingInput,
}

/// True when the assistant's text asks the user to answer rather than finishing the work.
pub fn asks_user_for_input(text: &str) -> bool {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return false;
    }
    looks_like_decision_menu(trimmed) || trimmed.ends_with('?')
}

pub struct AgentOutcome {
    pub stop: AgentStop,
    pub summary: String,
    pub messages: Vec<Message>,
    pub steps: u32,
}

pub struct AgentLoopParams<'a> {
    pub task_id: TaskId,
    pub role: String,
    pub system: String,
    pub messages: Vec<Message>,
    pub llm: &'a LlmClient,
    pub registry: &'a ToolRegistry,
    pub ctx: &'a ToolContext,
    pub config: &'a Config,
    pub sink: &'a Arc<dyn EventSink>,
    pub budget: &'a Arc<BudgetTracker>,
    pub cancel: &'a CancellationToken,
    pub max_steps: u32,
    pub context_window: u32,
    pub inbox: &'a std::sync::Mutex<Vec<String>>,
    pub emit_deltas: bool,
    pub interactive: bool,
}

pub async fn run_agent_loop(params: AgentLoopParams<'_>) -> Result<AgentOutcome> {
    let AgentLoopParams {
        task_id,
        role,
        system,
        mut messages,
        llm,
        registry,
        ctx,
        config,
        sink,
        budget,
        cancel,
        max_steps,
        context_window,
        inbox,
        emit_deltas,
        interactive,
    } = params;

    let tool_specs = registry.specs();
    let mut steps = 0u32;
    let mut nudges = 0u32;
    let mut last_text = String::new();

    loop {
        if cancel.is_cancelled() {
            return Ok(AgentOutcome {
                stop: AgentStop::Cancelled,
                summary: last_text,
                messages,
                steps,
            });
        }
        if let Ok(mut pending) = inbox.lock() {
            for note in pending.drain(..) {
                messages.push(Message::user(note));
            }
        }
        if steps >= max_steps {
            return Ok(AgentOutcome {
                stop: AgentStop::MaxSteps,
                summary: last_text,
                messages,
                steps,
            });
        }
        if budget.status() == BudgetStatus::Exceeded {
            sink.emit(Event::BudgetExceeded {
                task_id: task_id.clone(),
                snapshot: budget.snapshot(),
            });
            return Ok(AgentOutcome {
                stop: AgentStop::PausedBudget,
                summary: last_text,
                messages,
                steps,
            });
        }

        compact_if_needed(&mut messages, &system, context_window, config);

        let request = CompletionRequest {
            model: String::new(),
            system: Some(system.clone()),
            messages: messages.clone(),
            tools: tool_specs.clone(),
            max_tokens: 0,
            temperature: None,
        };

        let task_for_sink = task_id.clone();
        let sink_for_stream = sink.clone();
        let mut on_event = move |event: StreamEvent| {
            if !emit_deltas {
                return;
            }
            if let StreamEvent::TextDelta(text) = event {
                sink_for_stream.emit(Event::AgentDelta {
                    task_id: task_for_sink.clone(),
                    text,
                });
            }
        };

        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Ok(AgentOutcome {
                    stop: AgentStop::Cancelled,
                    summary: last_text,
                    messages,
                    steps,
                });
            }
            result = llm.stream(&role, request, &mut on_event) => result?,
        };
        steps += 1;

        let assistant_message = response.message.clone();
        let assistant_text = assistant_message.text();
        let tool_calls: Vec<ToolCall> = assistant_message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, input } => Some(ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                }),
                _ => None,
            })
            .collect();

        if !assistant_text.trim().is_empty() {
            last_text = assistant_text.clone();
            if !emit_deltas {
                sink.emit(Event::AgentMessage {
                    task_id: task_id.clone(),
                    text: assistant_text.clone(),
                });
            }
        } else if emit_deltas {
            sink.emit(Event::AgentMessage {
                task_id: task_id.clone(),
                text: String::new(),
            });
        }
        if interactive && asks_user_for_input(&assistant_text) {
            let text_only: Vec<ContentBlock> = assistant_message
                .content
                .iter()
                .filter(|block| !matches!(block, ContentBlock::ToolUse { .. }))
                .cloned()
                .collect();
            messages.push(Message::new(Role::Assistant, text_only));
            return Ok(AgentOutcome {
                stop: AgentStop::AwaitingInput,
                summary: last_text.clone(),
                messages,
                steps,
            });
        }
        messages.push(assistant_message);

        if tool_calls.is_empty() {
            if !interactive && nudges < MAX_MENU_NUDGES && looks_like_decision_menu(&last_text) {
                nudges += 1;
                emit_step_break(sink, task_id.clone(), emit_deltas);
                messages.push(Message::user(MENU_NUDGE));
                continue;
            }
            let has_web_tools = tool_specs
                .iter()
                .any(|spec| spec.name == "web_search" || spec.name == "web_fetch");
            if !interactive
                && nudges < MAX_MENU_NUDGES
                && has_web_tools
                && claims_it_cannot_look_things_up(&last_text)
            {
                nudges += 1;
                emit_step_break(sink, task_id.clone(), emit_deltas);
                messages.push(Message::user(TOOLS_NUDGE));
                continue;
            }
            let summary = if last_text.trim().is_empty() {
                "completed without a textual summary".to_owned()
            } else {
                last_text.clone()
            };
            return Ok(AgentOutcome {
                stop: AgentStop::Completed,
                summary,
                messages,
                steps,
            });
        }

        let mut result_blocks = Vec::with_capacity(tool_calls.len());
        for call in &tool_calls {
            if cancel.is_cancelled() {
                return Ok(AgentOutcome {
                    stop: AgentStop::Cancelled,
                    summary: last_text,
                    messages,
                    steps,
                });
            }
            sink.emit(Event::ToolCall {
                task_id: task_id.clone(),
                call_id: call.id.clone(),
                name: call.name.clone(),
                input: call.input.clone(),
            });
            let result = match registry.execute(call, ctx).await {
                Ok(result) => result,
                Err(error) => ocode_core::ToolResult::error(call.id.clone(), error.to_string()),
            };
            sink.emit(Event::ToolResult {
                task_id: task_id.clone(),
                call_id: result.call_id.clone(),
                content: result.content.clone(),
                is_error: result.is_error,
            });
            result_blocks.push(ContentBlock::tool_result(
                result.call_id,
                result.content,
                result.is_error,
            ));
        }
        messages.push(Message::new(Role::User, result_blocks));

        if let StopReason::MaxTokens = response.stop_reason {
            messages.push(Message::user("Continue from where you stopped."));
        }
    }
}

pub fn compact_if_needed(
    messages: &mut Vec<Message>,
    system: &str,
    context_window: u32,
    config: &Config,
) {
    let estimated = estimate_tokens(messages, Some(system));
    if !should_compact(
        estimated,
        context_window,
        config.runtime.compaction_trigger_ratio,
    ) {
        return;
    }
    let keep = config.runtime.compaction_keep_recent_turns;
    let checkpoint = deterministic_checkpoint(messages, keep);
    let compacted = apply_compaction(messages, keep, &checkpoint);
    let trimmed = truncate_old_tool_results(&compacted, keep, KEEP_MIN_CHARS_FOR_TRUNCATION);
    *messages = trimmed;
}

/// A deterministic summary used when no extractor model is reachable: enough to keep the model oriented.
pub fn deterministic_checkpoint(messages: &[Message], keep_recent_turns: usize) -> String {
    let older_count = messages.len().saturating_sub(keep_recent_turns * 2);
    let mut notes = Vec::new();
    for message in messages.iter().take(older_count) {
        match message.role {
            Role::User => {
                let text = message.text();
                if !text.trim().is_empty() {
                    notes.push(format!("user: {}", first_line(&text)));
                }
            }
            Role::Assistant => {
                let text = message.text();
                if !text.trim().is_empty() {
                    notes.push(format!("assistant: {}", first_line(&text)));
                }
            }
            _ => {}
        }
    }
    notes.truncate(8);
    if notes.is_empty() {
        "Earlier turns were compacted; continue from recent context.".to_owned()
    } else {
        format!(
            "Compacted history checkpoint (earlier turns folded):\n{}",
            notes.join("\n")
        )
    }
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let max = 160;
    if line.chars().count() > max {
        let clipped: String = line.chars().take(max).collect();
        format!("{clipped}...")
    } else {
        line.to_owned()
    }
}
