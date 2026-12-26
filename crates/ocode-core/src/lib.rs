//! Canonical types shared by every ocode crate: identifiers, errors, messages, budgets, modes, and taste records.

pub mod budget;
pub mod context;
pub mod error;
pub mod ids;
pub mod message;
pub mod mode;
pub mod task;
pub mod taste;
pub mod todo;
pub mod tool;
pub mod turn;

pub use budget::{BudgetLimits, BudgetSnapshot, BudgetStatus, BudgetTracker, Pricing};
pub use context::{CompactionTrigger, ContextCategory, ContextUsage};
pub use error::{OcodeError, Result};
pub use ids::{AgentId, EventSeq, SessionId, TaskId};
pub use message::{
    CompletionRequest, CompletionResponse, ContentBlock, Message, Role, StopReason, Usage,
};
pub use mode::{Effort, PolicyMode, PonytailMode, WorkflowMode, WriteMode};
pub use task::{ApprovalCategory, ApprovalDecision, PrDecision, TaskStatus};
pub use taste::{EdgeRelation, NodeStatus, NodeType, TasteEdge, TasteEvent, TasteNode, TasteScope};
pub use todo::{TodoItem, TodoStatus};
pub use tool::{ToolCall, ToolResult, ToolSpec};
pub use turn::AgentStop;
