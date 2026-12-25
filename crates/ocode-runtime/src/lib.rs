//! ocode-runtime: the agent loop, task orchestration, subagent pool, budgets, crash recovery, and PR flow.

pub mod agent;
pub mod approval;
pub mod chat;
pub mod chat_store;
pub mod profiles;
pub mod prompts;
pub mod runner;
pub mod scheduler;
pub mod sessions;
pub mod taste_bridge;

pub use approval::{ApprovalRouter, AutoApprovalBroker, PrConfirmRouter, ProtocolApprovalBroker};
pub use chat::ChatSession;
pub use chat_store::{ChatStore, ChatSummary, ChatTranscript};
pub use runner::{StartTask, SubagentReport, TaskManager, TaskSummary};
pub use scheduler::SubagentScheduler;
pub use sessions::{SessionsDb, TaskRecord};

use ocode_protocol::Event;

pub trait EventSink: Send + Sync {
    fn emit(&self, event: Event);
}

#[derive(Default)]
pub struct RecordingSink {
    events: std::sync::Mutex<Vec<Event>>,
}

impl RecordingSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<Event> {
        self.events
            .lock()
            .map(|events| events.clone())
            .unwrap_or_default()
    }
}

impl EventSink for RecordingSink {
    fn emit(&self, event: Event) {
        if let Ok(mut events) = self.events.lock() {
            events.push(event);
        }
    }
}
