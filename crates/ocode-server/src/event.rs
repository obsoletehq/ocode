//! What goes over a session's WebSocket: the protocol events plus the few the server adds.

use ocode_core::{ApprovalCategory, ApprovalDecision};
use ocode_protocol::Event;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Approval {
    pub request_id: String,
    pub category: ApprovalCategory,
    pub description: String,
    pub command: Option<String>,
    pub tool: Option<String>,
    pub rule_preview: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum Out {
    Core(Event),
    /// A user message the runtime did not announce itself.
    User {
        text: String,
        steered: bool,
    },
    Approval(Approval),
    ApprovalResolved {
        request_id: String,
        decision: ApprovalDecision,
    },
    Checkpoint {
        id: String,
    },
    Failure {
        code: &'static str,
        message: String,
    },
}

impl Out {
    /// The wire form, without `seq`.
    pub fn to_json(&self, session_id: &str) -> Value {
        match self {
            Self::Core(event) => serde_json::to_value(event).unwrap_or(Value::Null),
            Self::User { text, steered } => json!({
                "type": "user.message", "task_id": session_id, "text": text, "steered": steered,
            }),
            Self::Approval(approval) => {
                let mut value = json!({"type": "approval.request", "task_id": session_id});
                if let (Some(object), Ok(Value::Object(fields))) =
                    (value.as_object_mut(), serde_json::to_value(approval))
                {
                    object.extend(fields);
                }
                value
            }
            Self::ApprovalResolved {
                request_id,
                decision,
            } => json!({
                "type": "approval.resolved", "task_id": session_id,
                "request_id": request_id, "decision": decision,
            }),
            Self::Checkpoint { id } => json!({
                "type": "checkpoint.created", "task_id": session_id, "id": id,
            }),
            Self::Failure { code, message } => json!({
                "type": "error", "task_id": session_id, "code": code, "message": message,
            }),
        }
    }
}
