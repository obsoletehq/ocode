//! NDJSON v2 protocol for `ocode serve`: commands, sequenced events, replay, and delta coalescing.

use std::borrow::Borrow;
use std::collections::VecDeque;

use ocode_core::{
    AgentId, AgentStop, ApprovalCategory, ApprovalDecision, BudgetSnapshot, CompactionTrigger,
    ContextUsage, OcodeError, PolicyMode, PrDecision, Result, SessionId, TaskId, TaskStatus,
    TodoItem, WorkflowMode,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 2;
pub const DEFAULT_REPLAY_CAPACITY: usize = 1024;
pub const DEFAULT_DELTA_FLUSH_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    #[serde(rename = "task.start")]
    TaskStart {
        #[serde(skip_serializing_if = "Option::is_none")]
        task_id: Option<TaskId>,
        prompt: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        mode: Option<WorkflowMode>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    #[serde(rename = "task.cancel")]
    TaskCancel { task_id: TaskId },
    #[serde(rename = "approval.respond")]
    ApprovalRespond {
        request_id: String,
        decision: ApprovalDecision,
    },
    #[serde(rename = "pr.confirm")]
    PrConfirm {
        task_id: TaskId,
        decision: PrDecision,
    },
    #[serde(rename = "session.resume")]
    SessionResume {
        session_id: SessionId,
        last_seq: u64,
    },
    #[serde(rename = "budget.continue")]
    BudgetContinue {
        task_id: TaskId,
        #[serde(skip_serializing_if = "Option::is_none")]
        extra_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        extra_cost_usd: Option<f64>,
    },
    #[serde(rename = "status.get")]
    StatusGet {
        #[serde(skip_serializing_if = "Option::is_none")]
        task_id: Option<TaskId>,
    },
    #[serde(rename = "shutdown")]
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    #[serde(rename = "session.started")]
    SessionStarted {
        session_id: SessionId,
        protocol_version: u32,
    },
    #[serde(rename = "session.resumed")]
    SessionResumed {
        session_id: SessionId,
        from_seq: u64,
        replayed: u64,
    },
    #[serde(rename = "task.status")]
    TaskStatus { task_id: TaskId, status: TaskStatus },
    #[serde(rename = "agent.delta")]
    AgentDelta { task_id: TaskId, text: String },
    #[serde(rename = "agent.message")]
    AgentMessage { task_id: TaskId, text: String },
    #[serde(rename = "tool.call")]
    ToolCall {
        task_id: TaskId,
        call_id: String,
        name: String,
        input: serde_json::Value,
    },
    #[serde(rename = "tool.result")]
    ToolResult {
        task_id: TaskId,
        call_id: String,
        content: String,
        is_error: bool,
    },
    #[serde(rename = "approval.request")]
    ApprovalRequest {
        request_id: String,
        task_id: TaskId,
        category: ApprovalCategory,
        description: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        /// The rule an "always allow" answer would save.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule_preview: Option<String>,
    },
    #[serde(rename = "budget.warning")]
    BudgetWarning {
        task_id: TaskId,
        snapshot: BudgetSnapshot,
    },
    #[serde(rename = "budget.exceeded")]
    BudgetExceeded {
        task_id: TaskId,
        snapshot: BudgetSnapshot,
    },
    #[serde(rename = "pr.ready")]
    PrReady { task_id: TaskId, summary: String },
    #[serde(rename = "task.completed")]
    TaskCompleted { task_id: TaskId, summary: String },
    #[serde(rename = "task.failed")]
    TaskFailed { task_id: TaskId, error: String },
    #[serde(rename = "task.interrupted")]
    TaskInterrupted {
        task_id: TaskId,
        #[serde(skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    #[serde(rename = "error")]
    Error { code: String, message: String },
    #[serde(rename = "turn.started")]
    TurnStarted { task_id: TaskId },
    #[serde(rename = "turn.completed")]
    TurnCompleted {
        task_id: TaskId,
        stop: AgentStop,
        duration_ms: u64,
        snapshot: BudgetSnapshot,
    },
    #[serde(rename = "user.message")]
    UserMessage { task_id: TaskId, text: String },
    #[serde(rename = "thinking.delta")]
    ThinkingDelta { task_id: TaskId, text: String },
    #[serde(rename = "thinking.done")]
    ThinkingDone { task_id: TaskId, duration_ms: u64 },
    #[serde(rename = "tool.output")]
    ToolOutput {
        task_id: TaskId,
        call_id: String,
        chunk: String,
    },
    #[serde(rename = "context.usage")]
    ContextUsage {
        task_id: TaskId,
        usage: ContextUsage,
    },
    #[serde(rename = "compaction.started")]
    CompactionStarted {
        task_id: TaskId,
        trigger: CompactionTrigger,
        tokens_before: u64,
    },
    #[serde(rename = "compaction.completed")]
    CompactionCompleted {
        task_id: TaskId,
        trigger: CompactionTrigger,
        tokens_before: u64,
        tokens_after: u64,
        summary: String,
    },
    #[serde(rename = "mode.changed")]
    ModeChanged { task_id: TaskId, mode: PolicyMode },
    #[serde(rename = "model.changed")]
    ModelChanged { task_id: TaskId, model: String },
    #[serde(rename = "todos.updated")]
    TodosUpdated {
        task_id: TaskId,
        items: Vec<TodoItem>,
    },
    #[serde(rename = "subagent.status")]
    SubagentStatus {
        task_id: TaskId,
        agent_id: AgentId,
        goal: String,
        status: TaskStatus,
    },
    #[serde(rename = "session.renamed")]
    SessionRenamed { task_id: TaskId, title: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerMessage {
    pub seq: u64,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Debug, Clone)]
pub struct SessionLog {
    capacity: usize,
    next_seq: u64,
    entries: VecDeque<ServerMessage>,
}

impl Default for SessionLog {
    fn default() -> Self {
        Self::new(DEFAULT_REPLAY_CAPACITY)
    }
}

impl SessionLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            next_seq: 1,
            entries: VecDeque::new(),
        }
    }

    pub fn push(&mut self, event: Event) -> ServerMessage {
        let message = ServerMessage {
            seq: self.next_seq,
            event,
        };
        self.next_seq += 1;
        if self.capacity > 0 {
            if self.entries.len() == self.capacity {
                self.entries.pop_front();
            }
            self.entries.push_back(message.clone());
        }
        message
    }

    pub fn replay_after(&self, last_seq: u64) -> Vec<ServerMessage> {
        self.entries
            .iter()
            .filter(|message| message.seq > last_seq)
            .cloned()
            .collect()
    }

    pub fn last_seq(&self) -> u64 {
        self.next_seq - 1
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }
}

#[derive(Debug, Clone)]
pub struct DeltaCoalescer {
    threshold_bytes: usize,
    pending: Vec<(TaskId, String)>,
}

impl Default for DeltaCoalescer {
    fn default() -> Self {
        Self::new(DEFAULT_DELTA_FLUSH_BYTES)
    }
}

impl DeltaCoalescer {
    pub fn new(threshold_bytes: usize) -> Self {
        Self {
            threshold_bytes: threshold_bytes.max(1),
            pending: Vec::new(),
        }
    }

    pub fn push(&mut self, task_id: impl Borrow<TaskId>, text: impl Into<String>) -> Option<Event> {
        let task_id = task_id.borrow();
        let text = text.into();
        if text.is_empty() {
            return None;
        }
        let index = match self.pending.iter().position(|(id, _)| id == task_id) {
            Some(index) => index,
            None => {
                self.pending.push((task_id.clone(), String::new()));
                self.pending.len() - 1
            }
        };
        self.pending[index].1.push_str(&text);
        if self.pending[index].1.len() < self.threshold_bytes {
            return None;
        }
        let (task_id, text) = self.pending.remove(index);
        Some(Event::AgentDelta { task_id, text })
    }

    pub fn flush(&mut self, task_id: impl Borrow<TaskId>) -> Option<Event> {
        let task_id = task_id.borrow();
        let index = self.pending.iter().position(|(id, _)| id == task_id)?;
        let (task_id, text) = self.pending.remove(index);
        if text.is_empty() {
            return None;
        }
        Some(Event::AgentDelta { task_id, text })
    }

    pub fn flush_all(&mut self) -> Vec<Event> {
        self.pending
            .drain(..)
            .filter(|(_, text)| !text.is_empty())
            .map(|(task_id, text)| Event::AgentDelta { task_id, text })
            .collect()
    }
}

pub fn encode_line<T: Serialize>(value: &T) -> Result<String> {
    let mut line = serde_json::to_string(value)
        .map_err(|error| OcodeError::Protocol(format!("cannot encode protocol line: {error}")))?;
    line.push('\n');
    Ok(line)
}

pub fn decode_line<T: DeserializeOwned>(line: &str) -> Result<T> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.trim().is_empty() {
        return Err(OcodeError::Protocol("empty protocol line".into()));
    }
    serde_json::from_str(trimmed)
        .map_err(|error| OcodeError::Protocol(format!("invalid protocol line: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task_id() -> TaskId {
        TaskId::new("task-1")
    }

    fn session_id() -> SessionId {
        SessionId::new("session-1")
    }

    fn snapshot() -> BudgetSnapshot {
        BudgetSnapshot {
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: 10,
            cache_creation_tokens: 0,
            estimated_cost_usd: 0.25,
            max_tokens: 1000,
            max_cost_usd: 5.0,
        }
    }

    fn all_commands() -> Vec<Command> {
        vec![
            Command::TaskStart {
                task_id: Some(task_id()),
                prompt: "fix the bug".into(),
                mode: Some(WorkflowMode::Pr),
                cwd: Some("/tmp/repo".into()),
            },
            Command::TaskStart {
                task_id: None,
                prompt: "hello".into(),
                mode: None,
                cwd: None,
            },
            Command::TaskCancel { task_id: task_id() },
            Command::ApprovalRespond {
                request_id: "req-1".into(),
                decision: ApprovalDecision::Approve,
            },
            Command::PrConfirm {
                task_id: task_id(),
                decision: PrDecision::OpenDraft,
            },
            Command::SessionResume {
                session_id: session_id(),
                last_seq: 42,
            },
            Command::BudgetContinue {
                task_id: task_id(),
                extra_tokens: Some(5000),
                extra_cost_usd: Some(1.5),
            },
            Command::StatusGet {
                task_id: Some(task_id()),
            },
            Command::StatusGet { task_id: None },
            Command::Shutdown,
        ]
    }

    fn all_events() -> Vec<Event> {
        vec![
            Event::SessionStarted {
                session_id: session_id(),
                protocol_version: PROTOCOL_VERSION,
            },
            Event::SessionResumed {
                session_id: session_id(),
                from_seq: 3,
                replayed: 2,
            },
            Event::TaskStatus {
                task_id: task_id(),
                status: TaskStatus::PausedBudget,
            },
            Event::AgentDelta {
                task_id: task_id(),
                text: "partial".into(),
            },
            Event::AgentMessage {
                task_id: task_id(),
                text: "done".into(),
            },
            Event::ToolCall {
                task_id: task_id(),
                call_id: "call-1".into(),
                name: "read_file".into(),
                input: json!({"path": "src/lib.rs"}),
            },
            Event::ToolResult {
                task_id: task_id(),
                call_id: "call-1".into(),
                content: "fn main() {}".into(),
                is_error: false,
            },
            Event::ApprovalRequest {
                request_id: "req-1".into(),
                task_id: task_id(),
                category: ApprovalCategory::ShellDestructive,
                description: "run rm -rf".into(),
                command: Some("rm -rf /".into()),
                tool: Some("shell".into()),
                rule_preview: Some("allow shell: rm *".into()),
            },
            Event::BudgetWarning {
                task_id: task_id(),
                snapshot: snapshot(),
            },
            Event::BudgetExceeded {
                task_id: task_id(),
                snapshot: snapshot(),
            },
            Event::PrReady {
                task_id: task_id(),
                summary: "ready".into(),
            },
            Event::TaskCompleted {
                task_id: task_id(),
                summary: "done".into(),
            },
            Event::TaskFailed {
                task_id: task_id(),
                error: "boom".into(),
            },
            Event::TaskInterrupted {
                task_id: task_id(),
                worktree: Some(".ocode/worktrees/task-1".into()),
            },
            Event::Error {
                code: "invalid".into(),
                message: "bad request".into(),
            },
            Event::TurnStarted { task_id: task_id() },
            Event::TurnCompleted {
                task_id: task_id(),
                stop: AgentStop::AwaitingInput,
                duration_ms: 12,
                snapshot: snapshot(),
            },
            Event::UserMessage {
                task_id: task_id(),
                text: "hi".into(),
            },
            Event::ThinkingDelta {
                task_id: task_id(),
                text: "hmm".into(),
            },
            Event::ThinkingDone {
                task_id: task_id(),
                duration_ms: 900,
            },
            Event::ToolOutput {
                task_id: task_id(),
                call_id: "call-1".into(),
                chunk: "line\n".into(),
            },
            Event::ContextUsage {
                task_id: task_id(),
                usage: ContextUsage {
                    context_window: 1000,
                    used_tokens: 10,
                    free_tokens: 990,
                    auto_compact: true,
                    auto_compact_at: 780,
                    buffer_tokens: 220,
                    estimated: true,
                    categories: vec![ocode_core::ContextCategory {
                        key: "messages".into(),
                        label: "Messages".into(),
                        tokens: 10,
                    }],
                },
            },
            Event::CompactionStarted {
                task_id: task_id(),
                trigger: CompactionTrigger::Auto,
                tokens_before: 800,
            },
            Event::CompactionCompleted {
                task_id: task_id(),
                trigger: CompactionTrigger::Manual,
                tokens_before: 800,
                tokens_after: 100,
                summary: "s".into(),
            },
            Event::ModeChanged {
                task_id: task_id(),
                mode: PolicyMode::Plan,
            },
            Event::ModelChanged {
                task_id: task_id(),
                model: "m".into(),
            },
            Event::TodosUpdated {
                task_id: task_id(),
                items: vec![TodoItem {
                    id: "1".into(),
                    text: "do".into(),
                    status: ocode_core::TodoStatus::InProgress,
                    note: None,
                }],
            },
            Event::SubagentStatus {
                task_id: task_id(),
                agent_id: AgentId::new("a-1"),
                goal: "look".into(),
                status: TaskStatus::Working,
            },
            Event::SessionRenamed {
                task_id: task_id(),
                title: "t".into(),
            },
        ]
    }

    #[test]
    fn every_command_round_trips_through_ndjson() {
        for command in all_commands() {
            let line = encode_line(&command).unwrap();
            assert!(line.ends_with('\n'));
            let decoded: Command = decode_line(&line).unwrap();
            assert_eq!(decoded, command);
        }
    }

    #[test]
    fn every_event_round_trips_through_ndjson() {
        for event in all_events() {
            let line = encode_line(&event).unwrap();
            let decoded: Event = decode_line(&line).unwrap();
            assert_eq!(decoded, event);
        }
    }

    #[test]
    fn server_message_flattens_event_fields_next_to_seq() {
        let message = ServerMessage {
            seq: 7,
            event: Event::AgentDelta {
                task_id: task_id(),
                text: "hi".into(),
            },
        };
        let line = encode_line(&message).unwrap();
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["seq"], 7);
        assert_eq!(value["type"], "agent.delta");
        assert_eq!(value["task_id"], "task-1");
        assert_eq!(value["text"], "hi");
        let decoded: ServerMessage = decode_line(&line).unwrap();
        assert_eq!(decoded, message);
    }

    #[test]
    fn commands_use_dotted_type_tags() {
        let value = serde_json::to_value(Command::TaskCancel { task_id: task_id() }).unwrap();
        assert_eq!(value["type"], "task.cancel");
        let value = serde_json::to_value(Command::ApprovalRespond {
            request_id: "r".into(),
            decision: ApprovalDecision::Deny,
        })
        .unwrap();
        assert_eq!(value["type"], "approval.respond");
        assert_eq!(value["decision"], "deny");
    }

    #[test]
    fn optional_fields_are_omitted_when_absent() {
        let value = serde_json::to_value(Command::TaskStart {
            task_id: None,
            prompt: "hi".into(),
            mode: None,
            cwd: None,
        })
        .unwrap();
        assert!(value.get("task_id").is_none());
        assert!(value.get("mode").is_none());
        assert!(value.get("cwd").is_none());
    }

    #[test]
    fn session_log_assigns_monotonic_sequences_starting_at_one() {
        let mut log = SessionLog::default();
        assert_eq!(log.last_seq(), 0);
        let first = log.push(Event::AgentMessage {
            task_id: task_id(),
            text: "a".into(),
        });
        let second = log.push(Event::AgentMessage {
            task_id: task_id(),
            text: "b".into(),
        });
        let third = log.push(Event::AgentMessage {
            task_id: task_id(),
            text: "c".into(),
        });
        assert_eq!(first.seq, 1);
        assert_eq!(second.seq, 2);
        assert_eq!(third.seq, 3);
        assert_eq!(log.last_seq(), 3);
    }

    #[test]
    fn replay_after_returns_only_newer_events() {
        let mut log = SessionLog::default();
        for index in 0..5 {
            log.push(Event::AgentMessage {
                task_id: task_id(),
                text: index.to_string(),
            });
        }
        let replayed = log.replay_after(2);
        assert_eq!(
            replayed
                .iter()
                .map(|message| message.seq)
                .collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        assert_eq!(log.replay_after(5), Vec::new());
        assert_eq!(log.replay_after(0).len(), 5);
    }

    #[test]
    fn resume_beyond_head_replays_nothing() {
        let mut log = SessionLog::new(8);
        log.push(Event::AgentMessage {
            task_id: task_id(),
            text: "only".into(),
        });
        assert!(log.replay_after(99).is_empty());
    }

    #[test]
    fn capacity_eviction_keeps_replay_of_available_events() {
        let mut log = SessionLog::new(3);
        for index in 0..5 {
            log.push(Event::AgentMessage {
                task_id: task_id(),
                text: index.to_string(),
            });
        }
        assert_eq!(log.len(), 3);
        assert_eq!(log.capacity(), 3);
        assert_eq!(log.last_seq(), 5);
        let replayed = log.replay_after(0);
        assert_eq!(
            replayed
                .iter()
                .map(|message| message.seq)
                .collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        let after_evicted = log.replay_after(1);
        assert_eq!(
            after_evicted
                .iter()
                .map(|message| message.seq)
                .collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
    }

    #[test]
    fn zero_capacity_log_still_advances_sequence() {
        let mut log = SessionLog::new(0);
        let first = log.push(Event::Error {
            code: "e".into(),
            message: "m".into(),
        });
        let second = log.push(Event::Error {
            code: "e".into(),
            message: "m".into(),
        });
        assert_eq!(first.seq, 1);
        assert_eq!(second.seq, 2);
        assert_eq!(log.last_seq(), 2);
        assert!(log.replay_after(0).is_empty());
    }

    #[test]
    fn coalescer_merges_rapid_deltas_until_threshold() {
        let mut coalescer = DeltaCoalescer::new(10);
        let task = task_id();
        assert_eq!(coalescer.push(&task, "abc"), None);
        assert_eq!(coalescer.push(&task, "def"), None);
        let event = coalescer.push(&task, "ghij").unwrap();
        assert_eq!(
            event,
            Event::AgentDelta {
                task_id: task.clone(),
                text: "abcdefghij".into(),
            }
        );
        assert_eq!(coalescer.flush(&task), None);
    }

    #[test]
    fn coalescer_flushes_pending_deltas_per_task_and_all() {
        let mut coalescer = DeltaCoalescer::new(100);
        let first = TaskId::new("task-1");
        let second = TaskId::new("task-2");
        assert_eq!(coalescer.push(&first, "one"), None);
        assert_eq!(coalescer.push(&second, "two"), None);
        assert_eq!(coalescer.push(&first, " more"), None);
        assert_eq!(
            coalescer.flush(&first),
            Some(Event::AgentDelta {
                task_id: first.clone(),
                text: "one more".into(),
            })
        );
        assert_eq!(coalescer.flush(&first), None);
        let remaining = coalescer.flush_all();
        assert_eq!(
            remaining,
            vec![Event::AgentDelta {
                task_id: second,
                text: "two".into(),
            }]
        );
        assert!(coalescer.flush_all().is_empty());
    }

    #[test]
    fn coalescer_ignores_empty_deltas() {
        let mut coalescer = DeltaCoalescer::new(1);
        let task = task_id();
        assert_eq!(coalescer.push(&task, ""), None);
        assert_eq!(coalescer.flush(&task), None);
    }

    #[test]
    fn coalescer_accepts_owned_task_ids() {
        let mut coalescer = DeltaCoalescer::new(1);
        let event = coalescer.push(task_id(), "owned").unwrap();
        assert_eq!(
            event,
            Event::AgentDelta {
                task_id: task_id(),
                text: "owned".into(),
            }
        );
        assert_eq!(coalescer.flush(task_id()), None);
    }

    #[test]
    fn malformed_line_is_rejected_as_protocol_error() {
        let error = decode_line::<Command>("{not json}\n").unwrap_err();
        assert!(matches!(error, OcodeError::Protocol(_)), "{error}");
        let error = decode_line::<Command>("\n").unwrap_err();
        assert!(matches!(error, OcodeError::Protocol(_)), "{error}");
    }

    #[test]
    fn unknown_type_is_rejected_as_protocol_error() {
        let error = decode_line::<Command>(r#"{"type":"task.explode"}"#).unwrap_err();
        assert!(matches!(error, OcodeError::Protocol(_)), "{error}");
        let error = decode_line::<Event>(r#"{"type":"agent.unknown","task_id":"t"}"#).unwrap_err();
        assert!(matches!(error, OcodeError::Protocol(_)), "{error}");
    }

    #[test]
    fn decode_line_accepts_crlf_terminated_lines() {
        let line = encode_line(&Command::Shutdown).unwrap();
        let crlf = line.trim_end_matches('\n').to_owned() + "\r\n";
        let decoded: Command = decode_line(&crlf).unwrap();
        assert_eq!(decoded, Command::Shutdown);
    }
}
