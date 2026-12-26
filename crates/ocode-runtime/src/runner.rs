//! Task orchestration: direct and pr flows, subagent pool, budgets, and PR confirmation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ocode_config::Config;
use ocode_core::{
    AgentId, BudgetTracker, OcodeError, PrDecision, Result, TaskId, TaskStatus, ToolCall,
    ToolResult, ToolSpec, WorkflowMode,
};
use ocode_exec::Executor;
use ocode_git::{GitRepo, MergeOutcome, create_pr};
use ocode_llm::LlmClient;
use ocode_policy::PolicyEngine;
use ocode_protocol::Event;
use ocode_tools::{ApprovalBroker, TasteBridge, TodoStore, Tool, ToolContext, ToolRegistry};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::EventSink;
use crate::agent::{AgentLoopParams, AgentStop, run_agent_loop};
use crate::approval::{ApprovalRouter, PrConfirmRouter, ProtocolApprovalBroker};
use crate::prompts;
use crate::scheduler::SubagentScheduler;
use crate::sessions::{SessionsDb, TaskRecord, now_millis};

#[derive(Debug, Clone)]
pub struct StartTask {
    pub task_id: Option<TaskId>,
    pub prompt: String,
    pub mode: Option<WorkflowMode>,
    pub cwd: Option<PathBuf>,
    pub agent: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSummary {
    pub id: TaskId,
    pub mode: WorkflowMode,
    pub status: TaskStatus,
    pub worktree: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentReport {
    pub id: String,
    pub outcome: String,
    pub summary: String,
    pub files_changed: Vec<String>,
    pub branch: Option<String>,
}

struct ManagedTask {
    mode: WorkflowMode,
    cancel: CancellationToken,
    status: Arc<Mutex<TaskStatus>>,
    worktree: Arc<Mutex<Option<String>>>,
    join: Option<JoinHandle<()>>,
    budget_resume: Arc<Notify>,
    budget_extension: Arc<Mutex<(u64, f64)>>,
}

pub struct TaskManager {
    config: Arc<Config>,
    project_root: PathBuf,
    sink: Arc<dyn EventSink>,
    sessions: Arc<SessionsDb>,
    approvals: Arc<ApprovalRouter>,
    pr_confirms: Arc<PrConfirmRouter>,
    tasks: Mutex<HashMap<TaskId, ManagedTask>>,
}

impl TaskManager {
    pub fn new(
        config: Arc<Config>,
        project_root: PathBuf,
        sink: Arc<dyn EventSink>,
    ) -> Result<Arc<Self>> {
        let db_path = ocode_config::sessions_db_path(&config.runtime.sessions_db, &project_root);
        let sessions = Arc::new(SessionsDb::open(&db_path)?);
        Ok(Arc::new(Self {
            config,
            project_root,
            sink,
            sessions,
            approvals: Arc::new(ApprovalRouter::new()),
            pr_confirms: Arc::new(PrConfirmRouter::new()),
            tasks: Mutex::new(HashMap::new()),
        }))
    }

    pub fn config(&self) -> &Arc<Config> {
        &self.config
    }

    pub fn sessions(&self) -> &Arc<SessionsDb> {
        &self.sessions
    }

    pub fn reconcile(&self) -> Result<Vec<TaskRecord>> {
        self.sessions.reconcile()
    }

    pub fn start(self: &Arc<Self>, request: StartTask) -> Result<TaskId> {
        self.sessions.reconcile()?;
        let task_id = request
            .task_id
            .unwrap_or_else(|| TaskId::new(format!("t-{}", short_uuid())));
        let mode = request
            .mode
            .unwrap_or_else(|| self.config.default_workflow_mode());
        let prompt = request.prompt;
        let project_root = request.cwd.unwrap_or_else(|| self.project_root.clone());
        let cancel = CancellationToken::new();
        let status = Arc::new(Mutex::new(TaskStatus::Queued));
        let worktree = Arc::new(Mutex::new(None));
        let budget_resume = Arc::new(Notify::new());
        let budget_extension = Arc::new(Mutex::new((0u64, 0.0f64)));

        let approval: Arc<dyn ApprovalBroker> = Arc::new(ProtocolApprovalBroker::new(
            self.approvals.clone(),
            self.sink.clone(),
            task_id.clone(),
            Duration::from_millis(self.config.policy.approval_timeout_ms),
        ));

        let profile =
            crate::profiles::find(&project_root, request.agent.as_deref().unwrap_or("build"))
                .unwrap_or_else(|| {
                    crate::profiles::builtin()
                        .into_iter()
                        .next()
                        .expect("build profile exists")
                });
        let runner = Arc::new(TaskRunner {
            task_id: task_id.clone(),
            prompt,
            mode,
            project_root: project_root.clone(),
            profile,
            config: self.config.clone(),
            sink: self.sink.clone(),
            llm: LlmClient::new(self.config.clone())?,
            budget: Arc::new(BudgetTracker::new(self.config.budget_limits())),
            cancel: cancel.clone(),
            scheduler: Arc::new(SubagentScheduler::new(self.slot_budget())),
            approval,
            taste: open_taste(&self.config, &project_root),
            todos: Arc::new(TodoStore::new()),
            sessions: self.sessions.clone(),
            status: status.clone(),
            worktree: worktree.clone(),
            budget_resume: budget_resume.clone(),
            budget_extension: budget_extension.clone(),
            pr_confirms: self.pr_confirms.clone(),
            depth: 0,
            subagents: Mutex::new(HashMap::new()),
            next_agent: AtomicU64::new(0),
            notifications: Arc::new(Mutex::new(Vec::new())),
        });

        let join = tokio::spawn(async move {
            runner.run().await;
        });

        let managed = ManagedTask {
            mode,
            cancel,
            status,
            worktree,
            join: Some(join),
            budget_resume,
            budget_extension,
        };
        if let Ok(mut tasks) = self.tasks.lock() {
            tasks.insert(task_id.clone(), managed);
        }
        Ok(task_id)
    }

    fn slot_budget(&self) -> u32 {
        match self.config.subagents.max_parallel {
            ocode_config::MaxParallel::Fixed(count) => count,
            ocode_config::MaxParallel::Auto => crate::scheduler::compute_slots(&self.config),
        }
    }

    pub async fn wait(self: &Arc<Self>, task_id: &TaskId) -> Option<TaskStatus> {
        let handle = self
            .tasks
            .lock()
            .ok()
            .and_then(|mut tasks| tasks.get_mut(task_id).and_then(|task| task.join.take()));
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        self.status_of(task_id)
    }

    pub fn status_of(&self, task_id: &TaskId) -> Option<TaskStatus> {
        self.tasks.lock().ok().and_then(|tasks| {
            tasks
                .get(task_id)
                .and_then(|task| task.status.lock().ok().map(|status| *status))
        })
    }

    pub fn summaries(&self) -> Vec<TaskSummary> {
        let mut out = Vec::new();
        if let Ok(tasks) = self.tasks.lock() {
            for (id, task) in tasks.iter() {
                out.push(TaskSummary {
                    id: id.clone(),
                    mode: task.mode,
                    status: *task
                        .status
                        .lock()
                        .unwrap_or_else(|error| error.into_inner()),
                    worktree: task.worktree.lock().ok().and_then(|slot| slot.clone()),
                });
            }
        }
        out
    }

    pub fn cancel(&self, task_id: &TaskId) -> bool {
        if let Ok(tasks) = self.tasks.lock()
            && let Some(task) = tasks.get(task_id)
        {
            task.cancel.cancel();
            self.approvals.cancel_pending();
            return true;
        }
        false
    }

    pub fn resolve_approval(
        &self,
        request_id: &str,
        decision: ocode_core::ApprovalDecision,
    ) -> bool {
        self.approvals.resolve(request_id, decision)
    }

    pub fn confirm_pr(&self, task_id: &TaskId, decision: PrDecision) -> bool {
        self.pr_confirms.resolve(task_id, decision)
    }

    pub fn continue_budget(
        &self,
        task_id: &TaskId,
        extra_tokens: Option<u64>,
        extra_cost_usd: Option<f64>,
    ) -> bool {
        if let Ok(tasks) = self.tasks.lock()
            && let Some(task) = tasks.get(task_id)
        {
            if let Ok(mut extension) = task.budget_extension.lock() {
                extension.0 = extra_tokens.unwrap_or(0);
                extension.1 = extra_cost_usd.unwrap_or(0.0);
            }
            task.budget_resume.notify_waiters();
            return true;
        }
        false
    }
}

pub struct TaskRunner {
    pub task_id: TaskId,
    pub prompt: String,
    pub mode: WorkflowMode,
    pub project_root: PathBuf,
    pub config: Arc<Config>,
    pub sink: Arc<dyn EventSink>,
    pub llm: LlmClient,
    pub budget: Arc<BudgetTracker>,
    pub cancel: CancellationToken,
    pub scheduler: Arc<SubagentScheduler>,
    pub approval: Arc<dyn ApprovalBroker>,
    pub taste: Option<Arc<dyn TasteBridge>>,
    pub todos: Arc<TodoStore>,
    pub sessions: Arc<SessionsDb>,
    pub status: Arc<Mutex<TaskStatus>>,
    pub worktree: Arc<Mutex<Option<String>>>,
    pub budget_resume: Arc<Notify>,
    pub budget_extension: Arc<Mutex<(u64, f64)>>,
    pub pr_confirms: Arc<PrConfirmRouter>,
    pub depth: u32,
    pub profile: crate::profiles::AgentProfile,
    subagents: Mutex<HashMap<String, SubagentEntry>>,
    next_agent: AtomicU64,
    notifications: Arc<Mutex<Vec<String>>>,
}

struct SubagentEntry {
    id: AgentId,
    cancel: CancellationToken,
    inbox: Arc<Mutex<Vec<String>>>,
    state: Arc<Mutex<String>>,
    result: Arc<Mutex<Option<SubagentReport>>>,
    branch: Arc<Mutex<Option<String>>>,
    join: Option<JoinHandle<()>>,
}

impl TaskRunner {
    fn set_status(&self, status: TaskStatus) {
        if let Ok(mut slot) = self.status.lock() {
            *slot = status;
        }
        self.sink.emit(Event::TaskStatus {
            task_id: self.task_id.clone(),
            status,
        });
        self.persist(status);
    }

    fn persist(&self, status: TaskStatus) {
        let worktree = self.worktree.lock().ok().and_then(|slot| slot.clone());
        let record = TaskRecord {
            id: self.task_id.clone(),
            mode: self.mode,
            prompt: self.prompt.clone(),
            status,
            worktree,
            checkpoint: None,
            owner_pid: Some(std::process::id()),
            updated_at: now_millis(),
        };
        let _ = self.sessions.upsert(&record);
    }

    async fn run(self: Arc<Self>) {
        self.persist(TaskStatus::Working);
        let outcome = match self.mode {
            WorkflowMode::Direct => self.run_direct().await,
            WorkflowMode::Pr => self.run_pr().await,
        };
        match outcome {
            Ok((status, summary)) => {
                self.set_status(status);
                match status {
                    TaskStatus::Completed => self.sink.emit(Event::TaskCompleted {
                        task_id: self.task_id.clone(),
                        summary,
                    }),
                    TaskStatus::Failed => self.sink.emit(Event::TaskFailed {
                        task_id: self.task_id.clone(),
                        error: summary,
                    }),
                    _ => {}
                }
            }
            Err(error) => {
                self.set_status(TaskStatus::Failed);
                self.sink.emit(Event::TaskFailed {
                    task_id: self.task_id.clone(),
                    error: error.to_string(),
                });
            }
        }
    }

    fn worker_role(&self) -> String {
        if self.config.roles.contains_key("worker") {
            "worker".to_owned()
        } else {
            "coordinator".to_owned()
        }
    }

    fn context_window(&self, role: &str) -> u32 {
        self.config
            .roles
            .get(role)
            .map(|config| config.context_window)
            .unwrap_or(200_000)
    }

    fn tool_context(&self, workspace_root: &Path) -> ToolContext {
        let secret_keys = self.config.secret_env_keys();
        let policy = Arc::new(PolicyEngine::new(
            self.config.policy.clone(),
            workspace_root.to_path_buf(),
            secret_keys.clone(),
        ));
        let executor = Arc::new(Executor::new(
            self.config.optimization.rtk_enabled,
            self.config.optimization.rtk_bin.clone(),
            self.config.optimization.rtk_skip_cmds.clone(),
            secret_keys,
        ));
        ToolContext {
            workspace_root: workspace_root.to_path_buf(),
            project_root: self.project_root.clone(),
            config: self.config.clone(),
            policy,
            executor,
            approval: self.approval.clone(),
            taste: self.taste.clone(),
            todos: self.todos.clone(),
            output: None,
        }
    }

    fn build_registry(self: &Arc<Self>, depth: u32) -> ToolRegistry {
        let mut registry = ToolRegistry::with_builtins();
        if depth < self.config.subagents.max_depth {
            registry.register(Box::new(SpawnSubagentTool {
                runner: Arc::downgrade(self),
                depth,
            }));
            registry.register(Box::new(MessageSubagentTool {
                runner: Arc::downgrade(self),
            }));
            registry.register(Box::new(ListSubagentsTool {
                runner: Arc::downgrade(self),
            }));
            registry.register(Box::new(WaitSubagentsTool {
                runner: Arc::downgrade(self),
            }));
            registry.register(Box::new(CancelSubagentTool {
                runner: Arc::downgrade(self),
            }));
        }
        crate::profiles::filter_registry(&mut registry, &self.profile);
        registry
    }

    async fn compose_system(&self, query: &str) -> String {
        let mut system = prompts::MAIN.to_owned();
        if let Some(instructions) = crate::profiles::project_instructions(&self.project_root) {
            system.push_str("\n\nProject instructions (AGENTS.md):\n");
            system.push_str(&instructions);
        }
        if !self.profile.prompt.is_empty() {
            system.push_str("\n\nAgent profile (");
            system.push_str(&self.profile.name);
            system.push_str("):\n");
            system.push_str(&self.profile.prompt);
        }
        let taste = self.taste_slice(query).await;
        if !taste.is_empty() {
            system.push_str("\n\nRelevant project taste:\n");
            system.push_str(&taste);
        }
        system
    }

    async fn taste_slice(&self, query: &str) -> String {
        let Some(taste) = &self.taste else {
            return String::new();
        };
        taste
            .query(query, None, self.config.taste.context_token_budget)
            .await
            .unwrap_or_default()
    }

    async fn run_direct(self: &Arc<Self>) -> Result<(TaskStatus, String)> {
        let workspace_root = self.project_root.clone();
        let system = self.compose_system(&self.prompt).await;
        let registry = self.build_registry(0);
        let ctx = self.tool_context(&workspace_root);
        let role = self.worker_role();
        let messages = vec![ocode_core::Message::user(self.prompt.clone())];
        self.drive_agent(
            role,
            system,
            messages,
            &registry,
            &ctx,
            self.config.runtime.max_steps_per_task,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn drive_agent(
        self: &Arc<Self>,
        role: String,
        system: String,
        messages: Vec<ocode_core::Message>,
        registry: &ToolRegistry,
        ctx: &ToolContext,
        max_steps: u32,
        emit_deltas: bool,
    ) -> Result<(TaskStatus, String)> {
        let context_window = self.context_window(&role);
        let inbox = self.notifications.clone();
        let mut outcome = run_agent_loop(AgentLoopParams {
            task_id: self.task_id.clone(),
            role: role.clone(),
            system: system.clone(),
            messages,
            llm: &self.llm,
            registry,
            ctx,
            config: &self.config,
            sink: &self.sink,
            budget: &self.budget,
            cancel: &self.cancel,
            max_steps,
            context_window,
            inbox: inbox.as_ref(),
            emit_deltas,
            interactive: false,
        })
        .await?;

        loop {
            match outcome.stop {
                AgentStop::Completed | AgentStop::AwaitingInput => {
                    return Ok((TaskStatus::Completed, outcome.summary));
                }
                AgentStop::MaxSteps => {
                    return Ok((
                        TaskStatus::Failed,
                        format!("reached max_steps_per_task ({max_steps})"),
                    ));
                }
                AgentStop::Failed => {
                    return Err(OcodeError::Internal("agent turn failed".into()));
                }
                AgentStop::Cancelled => {
                    self.cancel_subagents();
                    return Ok((TaskStatus::Cancelled, outcome.summary));
                }
                AgentStop::PausedBudget => {
                    self.set_status(TaskStatus::PausedBudget);
                    tokio::select! {
                        biased;
                        _ = self.cancel.cancelled() => {
                            self.cancel_subagents();
                            return Ok((TaskStatus::Cancelled, outcome.summary));
                        }
                        _ = self.budget_resume.notified() => {}
                    }
                    let (extra_tokens, extra_cost) = self
                        .budget_extension
                        .lock()
                        .map(|extension| *extension)
                        .unwrap_or((0, 0.0));
                    self.budget.extend_limits(extra_tokens, extra_cost);
                    self.set_status(TaskStatus::Working);
                    outcome = run_agent_loop(AgentLoopParams {
                        task_id: self.task_id.clone(),
                        role: role.clone(),
                        system: system.clone(),
                        messages: outcome.messages,
                        llm: &self.llm,
                        registry,
                        ctx,
                        config: &self.config,
                        sink: &self.sink,
                        budget: &self.budget,
                        cancel: &self.cancel,
                        max_steps,
                        context_window,
                        inbox: inbox.as_ref(),
                        emit_deltas,
                        interactive: false,
                    })
                    .await?;
                }
            }
        }
    }

    fn cancel_subagents(&self) {
        if let Ok(subagents) = self.subagents.lock() {
            for entry in subagents.values() {
                entry.cancel.cancel();
            }
        }
    }

    async fn run_pr(self: &Arc<Self>) -> Result<(TaskStatus, String)> {
        let repo = GitRepo::open(&self.project_root).map_err(|error| {
            OcodeError::Git(format!("pr mode requires a git repository: {error}"))
        })?;
        let branch = format!("{}{}", self.config.runtime.branch_prefix, self.task_id);
        let worktree_dir = self
            .project_root
            .join(&self.config.runtime.worktree_dir)
            .join(self.task_id.as_str());
        let base_branch = self.config.github.default_base.clone();
        repo.worktree_add(&worktree_dir, &branch, Some(&base_branch))
            .or_else(|_| repo.worktree_add(&worktree_dir, &branch, None))?;
        if let Ok(mut slot) = self.worktree.lock() {
            *slot = Some(worktree_dir.display().to_string());
        }
        self.persist(TaskStatus::Working);

        let workspace_root = worktree_dir.clone();
        let base_ref = self.resolve_base_ref(&base_branch);
        let system = self.compose_system(&self.prompt).await;
        let registry = self.build_registry(0);
        let ctx = self.tool_context(&workspace_root);
        let role = self.worker_role();
        let messages = vec![ocode_core::Message::user(self.prompt.clone())];

        let (status, summary) = self
            .drive_agent(
                role.clone(),
                system.clone(),
                messages,
                &registry,
                &ctx,
                self.config.runtime.max_steps_per_task,
                true,
            )
            .await?;
        if status != TaskStatus::Completed {
            return Ok((status, summary));
        }
        repo.commit_all(&workspace_root, &format!("ocode: {}", self.task_id))?;

        let integration_branch = format!("{branch}/integration");
        let mut review_branch = branch.clone();
        let mut review_worktree = workspace_root.clone();
        let subagent_branches = self.collect_subagent_branches();
        if !subagent_branches.is_empty() {
            let mut branches = vec![branch.clone()];
            branches.extend(subagent_branches);
            match repo.merge_branches(&integration_branch, &branches, &base_ref) {
                Ok(MergeOutcome::Merged { .. }) => {}
                Ok(MergeOutcome::Conflict { files, hunks, .. }) => {
                    let sample = hunks.lines().take(40).collect::<Vec<_>>().join(" | ");
                    return Ok((
                        TaskStatus::Failed,
                        format!(
                            "subagent branches conflict in {}: {sample}",
                            files.join(", ")
                        ),
                    ));
                }
                Err(error) => return Err(error),
            }
            let integration_worktree = self
                .project_root
                .join(&self.config.runtime.worktree_dir)
                .join(format!("{}-integration", self.task_id));
            let _ = repo.worktree_add(
                &integration_worktree,
                &format!("{integration_branch}-review"),
                Some(&integration_branch),
            );
            review_branch = integration_branch.clone();
            review_worktree = integration_worktree;
        }

        let mut rounds = 0u32;
        let max_rounds = self.config.runtime.max_review_rounds.max(1);
        loop {
            rounds += 1;
            self.set_status(TaskStatus::Reviewing);
            let diff = repo.diff(&review_worktree, &base_ref, ocode_git::difft_available())?;
            if diff.trim().is_empty() {
                return Ok((
                    TaskStatus::Completed,
                    "no changes were produced, nothing to review".to_owned(),
                ));
            }
            let verdict = self.run_reviewer(&diff).await?;
            if verdict.verdict == "PASS" {
                break;
            }
            let issues = verdict
                .issues
                .iter()
                .map(|issue| format!("- [{}] {}: {}", issue.severity, issue.file, issue.message))
                .collect::<Vec<_>>()
                .join("\n");
            if rounds >= max_rounds {
                return Ok((
                    TaskStatus::Failed,
                    format!("reviewer still requests changes after {rounds} round(s):\n{issues}"),
                ));
            }
            self.set_status(TaskStatus::Fixing);
            let fix_prompt = format!(
                "The independent reviewer requested changes to your work. Address every issue, then stop.\n{issues}"
            );
            let fix_messages = vec![ocode_core::Message::user(fix_prompt)];
            let (fix_status, _) = self
                .drive_agent(
                    role.clone(),
                    system.clone(),
                    fix_messages,
                    &registry,
                    &ctx,
                    self.config.runtime.max_steps_per_task,
                    true,
                )
                .await?;
            if fix_status != TaskStatus::Completed {
                return Ok((fix_status, "worker did not finish the fix round".to_owned()));
            }
            repo.commit_all(
                &workspace_root,
                &format!("ocode: {} review fixes", self.task_id),
            )?;
            if review_branch == integration_branch {
                let branches = vec![branch.clone()];
                let _ = repo.merge_branches(&integration_branch, &branches, &base_ref);
            }
        }

        let summary =
            format!("Branch {review_branch} is ready. {rounds} review round(s).\n{summary}");
        self.sink.emit(Event::PrReady {
            task_id: self.task_id.clone(),
            summary: summary.clone(),
        });

        let decision = self.await_pr_confirmation().await?;
        let (open, draft) = match decision {
            PrDecision::Open => (true, self.config.github.default_draft),
            PrDecision::OpenDraft => (true, true),
            PrDecision::Revise => {
                return Ok((
                    TaskStatus::Cancelled,
                    "PR confirmation requested more revisions; worktree kept for review".to_owned(),
                ));
            }
            PrDecision::Discard => {
                return Ok((TaskStatus::Cancelled, "PR discarded by user".to_owned()));
            }
        };
        if !open {
            return Ok((TaskStatus::Cancelled, "PR not opened".to_owned()));
        }
        let body = format!("Task: {}\n\n{}", self.prompt, summary);
        let url = create_pr(
            &self.project_root,
            &self.config.github.cli,
            &format!("ocode: {}", first_line(&self.prompt)),
            &body,
            &base_branch,
            draft,
        )?;
        Ok((TaskStatus::Completed, format!("opened {url}")))
    }

    async fn await_pr_confirmation(&self) -> Result<PrDecision> {
        if self.config.policy.mode == ocode_core::PolicyMode::Bypass
            && self.config.policy.auto_pr_on_bypass
        {
            return Ok(PrDecision::Open);
        }
        let receiver = self.pr_confirms.register(&self.task_id);
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => Ok(PrDecision::Discard),
            decision = receiver => Ok(decision.unwrap_or(PrDecision::Discard)),
        }
    }

    fn resolve_base_ref(&self, base_branch: &str) -> String {
        git_stdout(&self.project_root, &["rev-parse", "--verify", base_branch])
            .map(|sha| sha.trim().to_owned())
            .filter(|sha| !sha.is_empty())
            .unwrap_or_else(|| "HEAD".to_owned())
    }

    fn collect_subagent_branches(&self) -> Vec<String> {
        let mut branches = Vec::new();
        if let Ok(subagents) = self.subagents.lock() {
            for entry in subagents.values() {
                if let Ok(branch) = entry.branch.lock()
                    && let Some(branch) = branch.as_ref()
                {
                    branches.push(branch.clone());
                }
            }
        }
        branches
    }

    async fn run_reviewer(&self, diff: &str) -> Result<ReviewVerdict> {
        let system = prompts::REVIEWER.to_owned();
        let taste = self.taste_slice(&self.prompt).await;
        let user = format!(
            "Task:\n{}\n\nDiff:\n{diff}\n\nRelevant taste:\n{taste}\n\nReturn strict JSON only.",
            self.prompt
        );
        let request = ocode_core::CompletionRequest {
            model: String::new(),
            system: Some(system),
            messages: vec![ocode_core::Message::user(user)],
            tools: Vec::new(),
            max_tokens: 0,
            temperature: None,
            effort: None,
        };
        let response = self.llm.complete("reviewer", request).await?;
        parse_verdict(&response.message.text())
    }
}

impl TaskRunner {
    #[allow(clippy::too_many_arguments)]
    async fn run_subagent(
        self: &Arc<Self>,
        id: AgentId,
        goal: String,
        scope_paths: Option<Vec<String>>,
        role: Option<String>,
        isolated_worktree: bool,
        cancel: CancellationToken,
        inbox: Arc<Mutex<Vec<String>>>,
        state: Arc<Mutex<String>>,
        branch_slot: Arc<Mutex<Option<String>>>,
    ) -> SubagentReport {
        let _permit = self.scheduler.acquire().await;
        if cancel.is_cancelled() {
            return cancelled_report(&id);
        }
        if let Ok(mut current) = state.lock() {
            *current = "running".to_owned();
        }

        let mut workspace_root = self.project_root.clone();
        let mut branch: Option<String> = None;
        let mut repo: Option<GitRepo> = None;
        if isolated_worktree && let Ok(git) = GitRepo::open(&self.project_root) {
            let sub_branch = format!(
                "{}{}/{}",
                self.config.runtime.branch_prefix, self.task_id, id
            );
            let path = self
                .project_root
                .join(&self.config.runtime.worktree_dir)
                .join("agents")
                .join(id.as_str());
            if git.worktree_add(&path, &sub_branch, None).is_ok() {
                workspace_root = path;
                branch = Some(sub_branch);
                repo = Some(git);
                if let Ok(mut slot) = branch_slot.lock() {
                    *slot = branch.clone();
                }
            }
        }

        let registry = self.build_registry(self.depth + 1);
        let ctx = self.tool_context(&workspace_root);
        let mut system = prompts::SUBAGENT.to_owned();
        system.push_str(&format!("\n\nGoal: {goal}"));
        if let Some(paths) = &scope_paths {
            system.push_str(&format!("\nScope: {}", paths.join(", ")));
        }
        let role = role.unwrap_or_else(|| {
            if self.config.roles.contains_key("subagent") {
                "subagent".to_owned()
            } else {
                self.worker_role()
            }
        });
        let messages = vec![ocode_core::Message::user(goal)];
        let context_window = self.context_window(&role);

        let outcome = run_agent_loop(AgentLoopParams {
            task_id: self.task_id.clone(),
            role,
            system,
            messages,
            llm: &self.llm,
            registry: &registry,
            ctx: &ctx,
            config: &self.config,
            sink: &self.sink,
            budget: &self.budget,
            cancel: &cancel,
            max_steps: self.config.runtime.max_steps_per_task,
            context_window,
            inbox: &inbox,
            emit_deltas: false,
            interactive: false,
        })
        .await;

        let mut files_changed = Vec::new();
        if let (Some(git), Some(_)) = (&repo, &branch) {
            let _ = git.commit_all(&workspace_root, &format!("ocode: subagent {id}"));
            if let Ok(files) = git.changed_files(&workspace_root, "HEAD~1") {
                files_changed = files;
            }
        }

        if let Ok(mut current) = state.lock() {
            *current = "done".to_owned();
        }
        match outcome {
            Ok(outcome) => {
                let outcome_label = match outcome.stop {
                    AgentStop::Completed | AgentStop::AwaitingInput => "done",
                    AgentStop::MaxSteps => "blocked",
                    AgentStop::PausedBudget => "blocked",
                    AgentStop::Cancelled => "cancelled",
                    AgentStop::Failed => "blocked",
                };
                SubagentReport {
                    id: id.to_string(),
                    outcome: outcome_label.to_owned(),
                    summary: outcome.summary,
                    files_changed,
                    branch,
                }
            }
            Err(error) => SubagentReport {
                id: id.to_string(),
                outcome: "failed".to_owned(),
                summary: error.to_string(),
                files_changed,
                branch,
            },
        }
    }

    fn spawn_subagent(
        self: &Arc<Self>,
        goal: String,
        scope_paths: Option<Vec<String>>,
        role: Option<String>,
        isolated_worktree: bool,
        background: bool,
    ) -> Result<AgentId> {
        let seq = self.next_agent.fetch_add(1, Ordering::SeqCst) + 1;
        let id = AgentId::new(format!("{}-a{}", self.task_id, seq));
        let cancel = CancellationToken::new();
        let inbox = Arc::new(Mutex::new(Vec::new()));
        let state = Arc::new(Mutex::new("queued".to_owned()));
        let result = Arc::new(Mutex::new(None));
        let branch = Arc::new(Mutex::new(None));
        let runner = self.clone();
        let agent_id = id.clone();
        let note_id = id.to_string();
        let join = tokio::spawn({
            let cancel = cancel.clone();
            let inbox = inbox.clone();
            let state = state.clone();
            let result = result.clone();
            let branch = branch.clone();
            async move {
                let report = runner
                    .run_subagent(
                        agent_id,
                        goal,
                        scope_paths,
                        role,
                        isolated_worktree,
                        cancel,
                        inbox,
                        state,
                        branch,
                    )
                    .await;
                if let Ok(mut slot) = result.lock() {
                    *slot = Some(report.clone());
                }
                if background && let Ok(mut pending) = runner.notifications.lock() {
                    pending.push(format!(
                        "subagent {note_id} finished with outcome {}: {}{}",
                        report.outcome,
                        report.summary,
                        if report.files_changed.is_empty() {
                            String::new()
                        } else {
                            format!(" (files changed: {})", report.files_changed.join(", "))
                        }
                    ));
                }
            }
        });
        if let Ok(mut subagents) = self.subagents.lock() {
            subagents.insert(
                id.to_string(),
                SubagentEntry {
                    id: id.clone(),
                    cancel,
                    inbox,
                    state,
                    result,
                    branch,
                    join: Some(join),
                },
            );
        }
        Ok(id)
    }
}

fn cancelled_report(id: &AgentId) -> SubagentReport {
    SubagentReport {
        id: id.to_string(),
        outcome: "cancelled".to_owned(),
        summary: "cancelled before start".to_owned(),
        files_changed: Vec::new(),
        branch: None,
    }
}

fn short_uuid() -> String {
    uuid::Uuid::now_v7().to_string()[..8].to_owned()
}

fn open_taste(config: &Config, project_root: &Path) -> Option<Arc<dyn TasteBridge>> {
    let store = ocode_taste::TasteStore::open(&config.taste, project_root).ok()?;
    Some(Arc::new(crate::taste_bridge::StoreTasteBridge::new(
        Arc::new(store),
    )))
}

fn git_stdout(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .ok()?;
    if output.status.success() {
        String::from_utf8(output.stdout).ok()
    } else {
        None
    }
}

fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("task");
    let trimmed = line.trim();
    if trimmed.chars().count() > 60 {
        trimmed.chars().take(60).collect()
    } else {
        trimmed.to_owned()
    }
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct ReviewVerdict {
    verdict: String,
    #[serde(default)]
    verified: Vec<String>,
    #[serde(default)]
    issues: Vec<ReviewIssue>,
    #[serde(default)]
    nuances: Vec<String>,
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct ReviewIssue {
    #[serde(default)]
    file: String,
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    severity: String,
    #[serde(default)]
    message: String,
}

fn parse_verdict(text: &str) -> Result<ReviewVerdict> {
    let trimmed = text.trim();
    let start = trimmed.find('{');
    let end = trimmed.rfind('}');
    let (Some(start), Some(end)) = (start, end) else {
        return Err(OcodeError::Llm(format!(
            "reviewer did not return JSON: {}",
            first_line(trimmed)
        )));
    };
    let json = &trimmed[start..=end];
    let verdict: ReviewVerdict = serde_json::from_str(json)
        .map_err(|error| OcodeError::Llm(format!("reviewer JSON invalid: {error}")))?;
    let normalized = verdict.verdict.to_uppercase();
    if normalized != "PASS" && normalized != "CHANGES_REQUESTED" {
        return Err(OcodeError::Llm(format!(
            "unexpected reviewer verdict {:?}",
            verdict.verdict
        )));
    }
    Ok(ReviewVerdict {
        verdict: normalized,
        verified: verdict.verified,
        issues: verdict.issues,
        nuances: verdict.nuances,
    })
}

struct SpawnSubagentTool {
    runner: std::sync::Weak<TaskRunner>,
    depth: u32,
}

#[async_trait]
impl Tool for SpawnSubagentTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "spawn_subagent".into(),
            description: "Delegate a concrete, self-contained task to a subagent. Set background to true to keep working immediately; a message arrives in the conversation when the subagent finishes.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "goal": {"type": "string"},
                    "scope_paths": {"type": "array", "items": {"type": "string"}},
                    "role": {"type": "string"},
                    "isolated_worktree": {"type": "boolean"},
                    "background": {"type": "boolean"}
                },
                "required": ["goal"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(runner) = self.runner.upgrade() else {
            return Ok(ToolResult::error(
                call.id.clone(),
                "task is no longer active",
            ));
        };
        if self.depth >= runner.config.subagents.max_depth {
            return Ok(ToolResult::error(
                call.id.clone(),
                format!("max_depth ({}) reached", runner.config.subagents.max_depth),
            ));
        }
        let Some(goal) = call.input.get("goal").and_then(|value| value.as_str()) else {
            return Ok(ToolResult::error(
                call.id.clone(),
                "missing required argument goal",
            ));
        };
        let scope_paths = call
            .input
            .get("scope_paths")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            });
        let role = call
            .input
            .get("role")
            .and_then(|value| value.as_str())
            .map(str::to_owned);
        let isolated = call
            .input
            .get("isolated_worktree")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let background = call
            .input
            .get("background")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        match runner.spawn_subagent(goal.to_owned(), scope_paths, role, isolated, background) {
            Ok(id) => Ok(ToolResult::ok(
                call.id.clone(),
                serde_json::json!({"agent_id": id}).to_string(),
            )),
            Err(error) => Ok(ToolResult::error(call.id.clone(), error.to_string())),
        }
    }
}

struct MessageSubagentTool {
    runner: std::sync::Weak<TaskRunner>,
}

#[async_trait]
impl Tool for MessageSubagentTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "message_subagent".into(),
            description: "Send a message to a running or idle subagent.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "agent_id": {"type": "string"},
                    "message": {"type": "string"}
                },
                "required": ["agent_id", "message"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(runner) = self.runner.upgrade() else {
            return Ok(ToolResult::error(
                call.id.clone(),
                "task is no longer active",
            ));
        };
        let (Some(agent_id), Some(message)) = (
            call.input.get("agent_id").and_then(|value| value.as_str()),
            call.input.get("message").and_then(|value| value.as_str()),
        ) else {
            return Ok(ToolResult::error(
                call.id.clone(),
                "agent_id and message are required",
            ));
        };
        let sent = runner
            .subagents
            .lock()
            .ok()
            .and_then(|subagents| subagents.get(agent_id).map(|entry| entry.inbox.clone()))
            .map(|inbox| {
                if let Ok(mut queue) = inbox.lock() {
                    queue.push(message.to_owned());
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if sent {
            Ok(ToolResult::ok(call.id.clone(), "message queued"))
        } else {
            Ok(ToolResult::error(
                call.id.clone(),
                format!("unknown subagent {agent_id:?}"),
            ))
        }
    }
}

struct ListSubagentsTool {
    runner: std::sync::Weak<TaskRunner>,
}

#[async_trait]
impl Tool for ListSubagentsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list_subagents".into(),
            description: "List subagents with their current state.".into(),
            input_schema: serde_json::json!({"type": "object", "properties": {}}),
        }
    }

    async fn execute(&self, call: &ToolCall, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(runner) = self.runner.upgrade() else {
            return Ok(ToolResult::error(
                call.id.clone(),
                "task is no longer active",
            ));
        };
        let mut entries = Vec::new();
        if let Ok(subagents) = runner.subagents.lock() {
            for entry in subagents.values() {
                let state = entry
                    .state
                    .lock()
                    .map(|state| state.clone())
                    .unwrap_or_else(|_| "unknown".to_owned());
                entries.push(serde_json::json!({"agent_id": entry.id, "state": state}));
            }
        }
        Ok(ToolResult::ok(
            call.id.clone(),
            serde_json::Value::Array(entries).to_string(),
        ))
    }
}

struct WaitSubagentsTool {
    runner: std::sync::Weak<TaskRunner>,
}

#[async_trait]
impl Tool for WaitSubagentsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "wait_subagents".into(),
            description: "Wait for subagents to finish and collect their reports.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "agent_ids": {"type": "array", "items": {"type": "string"}}
                }
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(runner) = self.runner.upgrade() else {
            return Ok(ToolResult::error(
                call.id.clone(),
                "task is no longer active",
            ));
        };
        let requested: Option<Vec<String>> = call
            .input
            .get("agent_ids")
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            });
        let targets: Vec<(Arc<Mutex<Option<SubagentReport>>>, Option<JoinHandle<()>>)> = {
            let mut locked = runner
                .subagents
                .lock()
                .map_err(|_| OcodeError::Internal("subagent registry poisoned".into()))?;
            locked
                .iter_mut()
                .filter(|(key, _)| {
                    requested
                        .as_ref()
                        .is_none_or(|ids| ids.iter().any(|id| id == *key))
                })
                .map(|(_, entry)| (entry.result.clone(), entry.join.take()))
                .collect()
        };
        let mut reports = Vec::new();
        for (result, join) in targets {
            if let Some(join) = join {
                let _ = join.await;
            }
            if let Ok(slot) = result.lock()
                && let Some(report) = slot.clone()
            {
                reports.push(report);
            }
        }
        Ok(ToolResult::ok(
            call.id.clone(),
            serde_json::to_string(&reports).unwrap_or_default(),
        ))
    }
}

struct CancelSubagentTool {
    runner: std::sync::Weak<TaskRunner>,
}

#[async_trait]
impl Tool for CancelSubagentTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "cancel_subagent".into(),
            description: "Cancel a running subagent.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {"agent_id": {"type": "string"}},
                "required": ["agent_id"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, _ctx: &ToolContext) -> Result<ToolResult> {
        let Some(runner) = self.runner.upgrade() else {
            return Ok(ToolResult::error(
                call.id.clone(),
                "task is no longer active",
            ));
        };
        let Some(agent_id) = call.input.get("agent_id").and_then(|value| value.as_str()) else {
            return Ok(ToolResult::error(
                call.id.clone(),
                "missing required argument agent_id",
            ));
        };
        let cancelled = runner
            .subagents
            .lock()
            .ok()
            .and_then(|subagents| subagents.get(agent_id).map(|entry| entry.cancel.cancel()))
            .is_some();
        if cancelled {
            Ok(ToolResult::ok(call.id.clone(), "cancelled"))
        } else {
            Ok(ToolResult::error(
                call.id.clone(),
                format!("unknown subagent {agent_id:?}"),
            ))
        }
    }
}
