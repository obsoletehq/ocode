mod config;
mod diagnostics;
mod ergo;
mod exec;
mod fs;
mod search;
mod skill;
mod taste;
mod todo_tools;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;

use ocode_core::{ApprovalDecision, Result, ToolCall, ToolResult, ToolSpec};
use ocode_policy::{PolicyDecision, PolicyEngine};

use crate::{ApprovalBroker, ApprovalRequest, Tool, ToolContext, ToolRegistry};

pub fn register_builtins(registry: &mut ToolRegistry) {
    registry.register(Box::new(fs::ReadFileTool));
    registry.register(Box::new(fs::WriteFileTool));
    registry.register(Box::new(fs::ApplyPatchTool));
    registry.register(Box::new(search::SearchTextTool));
    registry.register(Box::new(search::FindFilesTool));
    registry.register(Box::new(search::SearchAstTool));
    registry.register(Box::new(exec::ExecCmdTool));
    registry.register(Box::new(config::ConfigGetTool));
    registry.register(Box::new(config::ConfigSetTool));
    registry.register(Box::new(diagnostics::DoctorTool));
    registry.register(Box::new(taste::TasteQueryTool));
    registry.register(Box::new(taste::TasteRecordTool));
    registry.register(Box::new(todo_tools::TodoReadTool));
    registry.register(Box::new(todo_tools::TodoWriteTool));
    registry.register(Box::new(todo_tools::TodoUpdateTool));
    registry.register(Box::new(ergo::ReadTool));
    registry.register(Box::new(ergo::EditTool));
    registry.register(Box::new(ergo::GlobTool));
    registry.register(Box::new(ergo::GrepTool));
    registry.register(Box::new(ergo::ShellTool));
    registry.register(Box::new(skill::SkillTool));
    crate::web::register_web_tools(registry);
    #[cfg(feature = "computer-use")]
    crate::computer_use::register_computer_use(registry);
    registry.tools = std::mem::take(&mut registry.tools)
        .into_iter()
        .map(|(spec, tool)| (spec, Box::new(ModeGate(tool)) as Box<dyn Tool>))
        .collect();
}

/// Every approval a built-in tool raises goes through here, so that bypass mode never asks and a
/// mode change applies to the very next question.
struct ModeAwareBroker {
    policy: Arc<PolicyEngine>,
    ask: Arc<dyn ApprovalBroker>,
}

#[async_trait]
impl ApprovalBroker for ModeAwareBroker {
    async fn request(&self, request: ApprovalRequest) -> ApprovalDecision {
        if self.policy.is_bypass() {
            return ApprovalDecision::Approve;
        }
        self.ask.request(request).await
    }
}

/// Applies the permission mode around a tool, including tools that never consult the policy.
struct ModeGate(Box<dyn Tool>);

#[async_trait]
impl Tool for ModeGate {
    fn spec(&self) -> ToolSpec {
        self.0.spec()
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let gated = ToolContext {
            workspace_root: ctx.workspace_root.clone(),
            project_root: ctx.project_root.clone(),
            config: ctx.config.clone(),
            policy: ctx.policy.clone(),
            executor: ctx.executor.clone(),
            approval: Arc::new(ModeAwareBroker {
                policy: ctx.policy.clone(),
                ask: ctx.approval.clone(),
            }),
            taste: ctx.taste.clone(),
            todos: ctx.todos.clone(),
            output: ctx.output.clone(),
        };
        if let Some(refused) = authorize_tool(&gated, call).await {
            return Ok(refused);
        }
        self.0.execute(call, &gated).await
    }
}

/// Checks for tools whose effect is not described by a path or a command they pass on.
async fn authorize_tool(ctx: &ToolContext, call: &ToolCall) -> Option<ToolResult> {
    match call.name.as_str() {
        // The config holds the permission mode and rules, whichever layer is being written.
        "config_set" => {
            let config = ctx.project_root.join(".ocode").join("config.toml");
            authorize_path(ctx, call, &config, true).await
        }
        "ui_action" => match ctx.policy.check_mutating_tool(&call.name) {
            PolicyDecision::Deny(reason) => {
                Some(error_result(call, format!("policy denied: {reason}")))
            }
            PolicyDecision::Allow | PolicyDecision::Ask(..) => None,
        },
        _ => None,
    }
}

pub(crate) fn error_result(call: &ToolCall, message: impl Into<String>) -> ToolResult {
    ToolResult::error(call.id.clone(), message)
}

pub(crate) fn resolve_path(ctx: &ToolContext, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        ctx.workspace_root.join(path)
    }
}

pub(crate) fn arg_str(call: &ToolCall, key: &str) -> std::result::Result<String, String> {
    match call.input.get(key) {
        Some(serde_json::Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(format!("argument {key:?} must be a string")),
        None => Err(format!("missing required argument {key:?}")),
    }
}

pub(crate) fn opt_str(call: &ToolCall, key: &str) -> std::result::Result<Option<String>, String> {
    match call.input.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("argument {key:?} must be a string")),
    }
}

pub(crate) fn opt_u64(call: &ToolCall, key: &str) -> std::result::Result<Option<u64>, String> {
    match call.input.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("argument {key:?} must be a non-negative integer")),
    }
}

pub(crate) fn opt_bool(call: &ToolCall, key: &str) -> std::result::Result<Option<bool>, String> {
    match call.input.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(format!("argument {key:?} must be a boolean")),
    }
}

pub(crate) async fn authorize_path(
    ctx: &ToolContext,
    call: &ToolCall,
    path: &Path,
    write: bool,
) -> Option<ToolResult> {
    match ctx.policy.check_path_for(&call.name, path, write) {
        PolicyDecision::Allow => None,
        PolicyDecision::Deny(reason) => {
            Some(error_result(call, format!("policy denied: {reason}")))
        }
        PolicyDecision::Ask(category, reason) => {
            let subject = ctx.policy.path_subject(path);
            let decision = ctx
                .approval
                .request(ApprovalRequest {
                    category,
                    description: reason.clone(),
                    command: None,
                    tool: call.name.clone(),
                    subject: subject.clone(),
                })
                .await;
            approval_outcome(ctx, call, decision, &reason, Some(&subject))
        }
    }
}

pub(crate) async fn authorize_command(
    ctx: &ToolContext,
    call: &ToolCall,
    command: &str,
) -> Option<ToolResult> {
    let cwd = ["cwd", "workdir"]
        .iter()
        .find_map(|key| call.input.get(*key).and_then(serde_json::Value::as_str))
        .map_or_else(|| ctx.workspace_root.clone(), |raw| resolve_path(ctx, raw));
    match ctx.policy.check_command_in(&call.name, command, &cwd) {
        PolicyDecision::Allow => None,
        PolicyDecision::Deny(reason) => {
            Some(error_result(call, format!("policy denied: {reason}")))
        }
        PolicyDecision::Ask(category, reason) => {
            let decision = ctx
                .approval
                .request(ApprovalRequest {
                    category,
                    description: reason.clone(),
                    command: Some(command.to_owned()),
                    tool: call.name.clone(),
                    subject: command.to_owned(),
                })
                .await;
            approval_outcome(ctx, call, decision, &reason, Some(command))
        }
    }
}

pub(crate) fn approval_outcome(
    ctx: &ToolContext,
    call: &ToolCall,
    decision: ApprovalDecision,
    reason: &str,
    subject: Option<&str>,
) -> Option<ToolResult> {
    if decision != ApprovalDecision::ApproveAlways {
        return approval_failure(call, decision, reason);
    }
    // Risky and compound subjects get no standing rule; the approval holds for this call only.
    let rule = ocode_policy::suggest_rule(&call.name, subject?)?;
    match ctx.policy.allow_always(&rule) {
        Ok(()) => None,
        Err(error) => Some(error_result(
            call,
            format!("approval was not saved as a rule: {error}"),
        )),
    }
}

pub(crate) fn approval_failure(
    call: &ToolCall,
    decision: ApprovalDecision,
    reason: &str,
) -> Option<ToolResult> {
    match decision {
        ApprovalDecision::Approve | ApprovalDecision::ApproveAlways => None,
        ApprovalDecision::Deny => Some(error_result(call, format!("approval denied: {reason}"))),
        ApprovalDecision::Timeout => {
            Some(error_result(call, format!("approval timed out: {reason}")))
        }
    }
}

pub(crate) fn base_env(ctx: &ToolContext) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    ctx.policy.scrub_env(&mut env);
    env
}

pub(crate) fn shell_quote(arg: &str) -> String {
    #[cfg(windows)]
    {
        format!("\"{}\"", arg.replace('"', "\\\""))
    }
    #[cfg(not(windows))]
    {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}
