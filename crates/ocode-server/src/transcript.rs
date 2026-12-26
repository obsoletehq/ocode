//! The UI view of a session: built from stored messages, then kept current by live events.

use ocode_core::{CompactionTrigger, ContentBlock, Message, Role, TodoItem};
use ocode_protocol::Event;
use serde::Serialize;
use serde_json::Value;

use crate::event::{Approval, Out};
use crate::store::MetaStore;

/// Live output kept per tool call.
const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;
/// Sent when a message arrived too late for the turn it was meant to steer.
pub(crate) const FOLLOW_UP: &str =
    "I sent another message while you were working; please address it:";
/// Messages the runtime adds on its own, which the user never typed.
const SYNTHETIC_PREFIXES: [&str; 4] = [
    FOLLOW_UP,
    "Continue from where you stopped.",
    "Do not end your turn with a menu of options.",
    "You have tools for this. Call web_search",
];
/// How a compacted history begins, and the reply the runtime puts after it.
const SUMMARY_OPEN: &str = "<compaction-summary>";
const SUMMARY_ACK: &str = "Understood. I will continue from this summary.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Running,
    Done,
    Error,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Item {
    User {
        id: String,
        text: String,
        steered: bool,
    },
    Assistant {
        id: String,
        text: String,
    },
    Thinking {
        id: String,
        text: String,
        duration_ms: Option<u64>,
    },
    Tool {
        id: String,
        call_id: String,
        name: String,
        input: Value,
        status: Status,
        output: String,
        result: Option<String>,
    },
    Compaction {
        id: String,
        status: Status,
        trigger: Option<String>,
        tokens_before: Option<u64>,
        tokens_after: Option<u64>,
        summary: Option<String>,
    },
    Error {
        id: String,
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Transcript {
    pub items: Vec<Item>,
    pub approvals: Vec<Approval>,
    pub todos: Vec<TodoItem>,
    next_id: u64,
    /// The assistant or thinking item that still receives deltas.
    open: Option<usize>,
}

impl Transcript {
    pub fn from_messages(session_id: &str, messages: &[Message], meta: &MetaStore) -> Self {
        let mut view = Self::default();
        for message in messages {
            match message.role {
                Role::User => view.stored_user(session_id, message, meta),
                Role::Assistant => view.stored_assistant(session_id, message, meta),
                Role::System | Role::Tool => view.stored_results(message),
            }
        }
        view.settle();
        view
    }

    fn stored_user(&mut self, session_id: &str, message: &Message, meta: &MetaStore) {
        self.stored_results(message);
        let mut said = String::new();
        for block in &message.content {
            let ContentBlock::Text { text } = block else {
                continue;
            };
            if text.starts_with(SUMMARY_OPEN) {
                self.stored_compaction(session_id, text, meta);
            } else {
                said.push_str(text);
            }
        }
        if said.is_empty()
            || SYNTHETIC_PREFIXES
                .iter()
                .any(|prefix| said.starts_with(prefix))
        {
            return;
        }
        let id = self.id();
        self.items.push(Item::User {
            id,
            text: said,
            steered: false,
        });
    }

    fn stored_compaction(&mut self, session_id: &str, block: &str, meta: &MetaStore) {
        let marker = meta.compaction(session_id).ok().flatten();
        let id = self.id();
        self.items.push(Item::Compaction {
            id,
            status: Status::Done,
            trigger: marker.as_ref().map(|marker| marker.trigger.clone()),
            tokens_before: marker.as_ref().map(|marker| marker.tokens_before),
            tokens_after: marker.as_ref().map(|marker| marker.tokens_after),
            summary: Some(marker.map_or_else(|| block.to_owned(), |marker| marker.summary)),
        });
    }

    fn stored_assistant(&mut self, session_id: &str, message: &Message, meta: &MetaStore) {
        for block in &message.content {
            let id = self.id();
            match block {
                ContentBlock::Text { text } if !text.is_empty() && text != SUMMARY_ACK => {
                    self.items.push(Item::Assistant {
                        id,
                        text: text.clone(),
                    });
                }
                ContentBlock::Thinking { text, .. } if !text.is_empty() => {
                    self.items.push(Item::Thinking {
                        id,
                        duration_ms: meta.thinking_duration(session_id, text).ok().flatten(),
                        text: text.clone(),
                    });
                }
                ContentBlock::ToolUse {
                    id: call_id,
                    name,
                    input,
                } => self.items.push(Item::Tool {
                    id,
                    call_id: call_id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                    status: Status::Running,
                    output: String::new(),
                    result: None,
                }),
                _ => {}
            }
        }
    }

    fn stored_results(&mut self, message: &Message) {
        for (call_id, content, is_error) in message.tool_results() {
            self.tool_result(call_id, content, is_error);
        }
    }

    pub fn apply(&mut self, event: &Out) {
        match event {
            Out::User { text, steered } => {
                self.open = None;
                let id = self.id();
                self.items.push(Item::User {
                    id,
                    text: text.clone(),
                    steered: *steered,
                });
            }
            Out::Failure { code, message } => {
                self.open = None;
                let id = self.id();
                self.items.push(Item::Error {
                    id,
                    code: (*code).to_owned(),
                    message: message.clone(),
                });
                // A failed compaction never completes.
                for item in &mut self.items {
                    if let Item::Compaction { status, .. } = item
                        && *status == Status::Running
                    {
                        *status = Status::Error;
                    }
                }
            }
            Out::Approval(approval) => self.approvals.push(approval.clone()),
            Out::ApprovalResolved { request_id, .. } => {
                self.approvals
                    .retain(|approval| &approval.request_id != request_id);
            }
            Out::Checkpoint { .. } => {}
            Out::Core(event) => self.apply_core(event),
        }
    }

    fn apply_core(&mut self, event: &Event) {
        match event {
            Event::UserMessage { text, .. } => self.apply(&Out::User {
                text: text.clone(),
                steered: false,
            }),
            Event::AgentDelta { text, .. } => {
                if let Some(Item::Assistant { text: open, .. }) = self.open_item() {
                    open.push_str(text);
                } else {
                    let id = self.id();
                    self.open = Some(self.items.len());
                    self.items.push(Item::Assistant {
                        id,
                        text: text.clone(),
                    });
                }
            }
            Event::AgentMessage { text, .. } => {
                if let Some(Item::Assistant { text: open, .. }) = self.open_item() {
                    if !text.is_empty() {
                        open.clone_from(text);
                    }
                } else if !text.is_empty() {
                    let id = self.id();
                    self.items.push(Item::Assistant {
                        id,
                        text: text.clone(),
                    });
                }
                self.open = None;
            }
            Event::ThinkingDelta { text, .. } => {
                if let Some(Item::Thinking {
                    text: open,
                    duration_ms: None,
                    ..
                }) = self.open_item()
                {
                    open.push_str(text);
                } else {
                    let id = self.id();
                    self.open = Some(self.items.len());
                    self.items.push(Item::Thinking {
                        id,
                        text: text.clone(),
                        duration_ms: None,
                    });
                }
            }
            Event::ThinkingDone {
                duration_ms: done, ..
            } => {
                if let Some(Item::Thinking { duration_ms, .. }) = self.open_item() {
                    *duration_ms = Some(*done);
                }
                self.open = None;
            }
            Event::ToolCall {
                call_id,
                name,
                input,
                ..
            } => {
                self.open = None;
                let id = self.id();
                self.items.push(Item::Tool {
                    id,
                    call_id: call_id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                    status: Status::Running,
                    output: String::new(),
                    result: None,
                });
            }
            Event::ToolOutput { call_id, chunk, .. } => {
                if let Some(Item::Tool { output, .. }) = self.running_tool(call_id) {
                    output.push_str(chunk);
                    if output.len() > MAX_TOOL_OUTPUT_BYTES {
                        let mut cut = output.len() - MAX_TOOL_OUTPUT_BYTES;
                        while !output.is_char_boundary(cut) {
                            cut += 1;
                        }
                        output.drain(..cut);
                    }
                }
            }
            Event::ToolResult {
                call_id,
                content,
                is_error,
                ..
            } => self.tool_result(call_id, content, *is_error),
            Event::CompactionStarted {
                trigger,
                tokens_before,
                ..
            } => {
                self.open = None;
                let id = self.id();
                self.items.push(Item::Compaction {
                    id,
                    status: Status::Running,
                    trigger: Some(trigger_name(*trigger).to_owned()),
                    tokens_before: Some(*tokens_before),
                    tokens_after: None,
                    summary: None,
                });
            }
            Event::CompactionCompleted {
                tokens_before: before,
                tokens_after: after,
                summary: text,
                ..
            } => {
                let running = self.items.iter_mut().rev().find(|item| {
                    matches!(
                        item,
                        Item::Compaction {
                            status: Status::Running,
                            ..
                        }
                    )
                });
                if let Some(Item::Compaction {
                    status,
                    tokens_before,
                    tokens_after,
                    summary,
                    ..
                }) = running
                {
                    *status = Status::Done;
                    *tokens_before = Some(*before);
                    *tokens_after = Some(*after);
                    *summary = Some(text.clone());
                }
            }
            Event::TodosUpdated { items, .. } => self.todos.clone_from(items),
            Event::TurnCompleted { .. } => self.settle(),
            _ => {}
        }
    }

    /// Closes what can no longer change: a turn is over, so nothing is still running.
    fn settle(&mut self) {
        self.open = None;
        for item in &mut self.items {
            match item {
                Item::Tool { status, result, .. } if *status == Status::Running => {
                    *status = Status::Error;
                    result.get_or_insert_with(|| "interrupted".to_owned());
                }
                Item::Compaction { status, .. } if *status == Status::Running => {
                    *status = Status::Error;
                }
                _ => {}
            }
        }
    }

    /// The text of the thinking item that is receiving deltas.
    pub fn open_thinking(&self) -> Option<&str> {
        match self.open.and_then(|index| self.items.get(index)) {
            Some(Item::Thinking { text, .. }) => Some(text),
            _ => None,
        }
    }

    fn open_item(&mut self) -> Option<&mut Item> {
        self.open.and_then(|index| self.items.get_mut(index))
    }

    fn running_tool(&mut self, wanted: &str) -> Option<&mut Item> {
        self.items.iter_mut().rev().find(|item| {
            matches!(item, Item::Tool { call_id, status: Status::Running, .. } if call_id == wanted)
        })
    }

    fn tool_result(&mut self, call_id: &str, content: &str, is_error: bool) {
        if let Some(Item::Tool { status, result, .. }) = self.running_tool(call_id) {
            *status = if is_error {
                Status::Error
            } else {
                Status::Done
            };
            *result = Some(content.to_owned());
        }
    }

    fn id(&mut self) -> String {
        self.next_id += 1;
        format!("i{}", self.next_id)
    }
}

pub(crate) fn trigger_name(trigger: CompactionTrigger) -> &'static str {
    match trigger {
        CompactionTrigger::Auto => "auto",
        CompactionTrigger::Manual => "manual",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocode_core::TaskId;
    use serde_json::json;

    fn meta() -> (tempfile::TempDir, MetaStore) {
        let dir = tempfile::tempdir().unwrap();
        let meta = MetaStore::open(&dir.path().join("sessions.db")).unwrap();
        (dir, meta)
    }

    #[test]
    fn stored_messages_become_joined_items() {
        let (_dir, meta) = meta();
        meta.record_thinking("s", "hmm", 700).unwrap();
        let messages = [
            Message::user("<compaction-summary>\nwork so far\n</compaction-summary>"),
            Message::assistant(SUMMARY_ACK),
            Message::user("fix it"),
            Message::new(
                Role::Assistant,
                vec![
                    ContentBlock::Thinking {
                        text: "hmm".into(),
                        signature: None,
                    },
                    ContentBlock::tool_use("c1", "read_file", json!({"path": "a"})),
                    ContentBlock::tool_use("c2", "shell", json!({})),
                ],
            ),
            Message::new(
                Role::User,
                vec![ContentBlock::tool_result("c1", "body", false)],
            ),
            Message::user("Continue from where you stopped."),
        ];
        let view = Transcript::from_messages("s", &messages, &meta);
        let items = serde_json::to_value(&view.items).unwrap();
        assert_eq!(items[0]["kind"], "compaction");
        assert_eq!(items[1]["text"], "fix it");
        assert_eq!(items[2]["duration_ms"], 700);
        assert_eq!(items[3]["status"], "done");
        assert_eq!(items[3]["result"], "body");
        assert_eq!(items[4]["status"], "error");
        assert_eq!(items.as_array().unwrap().len(), 5);
    }

    #[test]
    fn live_events_grow_one_item_until_something_else_happens() {
        let mut view = Transcript::default();
        let task_id = TaskId::new("s");
        let delta = |text: &str| {
            Out::Core(Event::AgentDelta {
                task_id: task_id.clone(),
                text: text.into(),
            })
        };
        view.apply(&delta("Hel"));
        view.apply(&delta("lo"));
        view.apply(&Out::Core(Event::ToolCall {
            task_id: task_id.clone(),
            call_id: "c".into(),
            name: "shell".into(),
            input: json!({}),
        }));
        view.apply(&Out::Core(Event::ToolOutput {
            task_id: task_id.clone(),
            call_id: "c".into(),
            chunk: "é".repeat(MAX_TOOL_OUTPUT_BYTES),
        }));
        view.apply(&delta("after"));
        assert_eq!(view.items.len(), 3);
        assert!(matches!(&view.items[0], Item::Assistant { text, .. } if text == "Hello"));
        assert!(matches!(
            &view.items[1],
            Item::Tool { output, .. } if output.len() <= MAX_TOOL_OUTPUT_BYTES
        ));
    }
}
