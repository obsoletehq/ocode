//! Approval routing: translates tool approval asks into protocol events and awaits decisions.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ocode_core::{ApprovalCategory, ApprovalDecision, PrDecision, Result, TaskId};
use ocode_protocol::Event;
use ocode_tools::{ApprovalBroker, ApprovalRequest};
use tokio::sync::oneshot;

use crate::EventSink;

#[derive(Default)]
pub struct ApprovalRouter {
    pending: Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>,
}

impl ApprovalRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, request_id: String) -> oneshot::Receiver<ApprovalDecision> {
        let (sender, receiver) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(request_id, sender);
        }
        receiver
    }

    pub fn resolve(&self, request_id: &str, decision: ApprovalDecision) -> bool {
        let sender = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(request_id));
        match sender {
            Some(sender) => sender.send(decision).is_ok(),
            None => false,
        }
    }

    pub fn cancel_pending(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
    }
}

pub struct ProtocolApprovalBroker {
    router: Arc<ApprovalRouter>,
    sink: Arc<dyn EventSink>,
    task_id: TaskId,
    timeout: Duration,
    next_id: Mutex<u64>,
}

impl ProtocolApprovalBroker {
    pub fn new(
        router: Arc<ApprovalRouter>,
        sink: Arc<dyn EventSink>,
        task_id: TaskId,
        timeout: Duration,
    ) -> Self {
        Self {
            router,
            sink,
            task_id,
            timeout,
            next_id: Mutex::new(0),
        }
    }

    fn next_request_id(&self) -> String {
        let mut guard = self.next_id.lock().unwrap_or_else(|e| e.into_inner());
        *guard += 1;
        format!("{}-{}", self.task_id, *guard)
    }
}

#[async_trait]
impl ApprovalBroker for ProtocolApprovalBroker {
    async fn request(&self, request: ApprovalRequest) -> ApprovalDecision {
        let request_id = self.next_request_id();
        let receiver = self.router.register(request_id.clone());
        self.sink.emit(Event::ApprovalRequest {
            request_id: request_id.clone(),
            task_id: self.task_id.clone(),
            category: request.category,
            description: request.description,
            command: request.command,
            rule_preview: Some(ocode_policy::always_rule(&request.tool, &request.subject).render()),
            tool: Some(request.tool),
        });
        match tokio::time::timeout(self.timeout, receiver).await {
            Ok(Ok(decision)) => decision,
            Ok(Err(_)) => ApprovalDecision::Timeout,
            Err(_) => {
                self.router.resolve(&request_id, ApprovalDecision::Timeout);
                ApprovalDecision::Timeout
            }
        }
    }
}

pub struct AutoApprovalBroker {
    pub decision: ApprovalDecision,
}

impl AutoApprovalBroker {
    pub fn deny() -> Arc<Self> {
        Arc::new(Self {
            decision: ApprovalDecision::Deny,
        })
    }

    pub fn approve() -> Arc<Self> {
        Arc::new(Self {
            decision: ApprovalDecision::Approve,
        })
    }
}

#[async_trait]
impl ApprovalBroker for AutoApprovalBroker {
    async fn request(&self, _request: ApprovalRequest) -> ApprovalDecision {
        self.decision
    }
}

#[derive(Default)]
pub struct PrConfirmRouter {
    pending: Mutex<HashMap<String, oneshot::Sender<PrDecision>>>,
}

impl PrConfirmRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, task_id: &TaskId) -> oneshot::Receiver<PrDecision> {
        let (sender, receiver) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(task_id.to_string(), sender);
        }
        receiver
    }

    pub fn resolve(&self, task_id: &TaskId, decision: PrDecision) -> bool {
        let sender = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(task_id.as_str()));
        match sender {
            Some(sender) => sender.send(decision).is_ok(),
            None => false,
        }
    }
}

pub fn describe_decision(decision: ApprovalDecision) -> &'static str {
    match decision {
        ApprovalDecision::Approve => "approved",
        ApprovalDecision::ApproveAlways => "approved always",
        ApprovalDecision::Deny => "denied",
        ApprovalDecision::Timeout => "timed out",
    }
}

pub fn category_code(category: ApprovalCategory) -> &'static str {
    match category {
        ApprovalCategory::ShellDestructive => "shell_destructive",
        ApprovalCategory::ShellNetwork => "shell_network",
        ApprovalCategory::OutsideWorktree => "outside_worktree",
        ApprovalCategory::GitPush => "git_push",
        ApprovalCategory::PrCreate => "pr_create",
        ApprovalCategory::WebAccess => "web_access",
        ApprovalCategory::ComputerUse => "computer_use",
        ApprovalCategory::WriteOutside => "write_outside",
        ApprovalCategory::PermissionRule => "permission_rule",
    }
}

#[allow(dead_code)]
pub fn ensure_result(value: std::result::Result<(), ocode_core::OcodeError>) -> Result<()> {
    value
}
