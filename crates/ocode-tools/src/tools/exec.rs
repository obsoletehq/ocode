use std::sync::Arc;

use async_trait::async_trait;
use ocode_core::{Result, ToolCall, ToolResult, ToolSpec};
use ocode_exec::{ExecOutput, ExecRequest, OutputSink};
use serde_json::json;

use super::{
    arg_str, authorize_command, authorize_path, base_env, error_result, opt_bool, opt_str, opt_u64,
    resolve_path,
};
use crate::{Tool, ToolContext};

pub(crate) struct ExecCmdTool;

#[async_trait]
impl Tool for ExecCmdTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "exec_cmd".into(),
            description: "Run a CLI command inside the workspace or worktree.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "cmd": {"type": "string"},
                    "cwd": {"type": "string"},
                    "timeout_ms": {"type": "integer", "minimum": 1},
                    "raw": {"type": "boolean"}
                },
                "required": ["cmd"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let cmd = match arg_str(call, "cmd") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let raw_cwd = match opt_str(call, "cwd") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let timeout_ms = match opt_u64(call, "timeout_ms") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let raw = match opt_bool(call, "raw") {
            Ok(value) => value.unwrap_or(false),
            Err(error) => return Ok(error_result(call, error)),
        };
        let cwd = raw_cwd
            .as_deref()
            .map(|value| resolve_path(ctx, value))
            .unwrap_or_else(|| ctx.workspace_root.clone());
        if let Some(denied) = authorize_path(ctx, call, &cwd, false).await {
            return Ok(denied);
        }
        if let Some(denied) = authorize_command(ctx, call, &cmd).await {
            return Ok(denied);
        }
        let request = ExecRequest {
            command: cmd,
            cwd,
            timeout_ms: timeout_ms.unwrap_or(ctx.config.runtime.shell_timeout_ms),
            kill_grace_ms: ctx.config.runtime.shell_kill_grace_ms,
            max_output_bytes: ctx.config.runtime.max_output_bytes,
            env: base_env(ctx),
            raw,
            use_rtk: !raw,
        };
        let live = ctx.output.clone().map(|output| {
            let call_id = call.id.clone();
            Arc::new(move |chunk: &str| output(&call_id, chunk)) as OutputSink
        });
        match ctx.executor.run_streaming(request, None, live).await {
            Ok(output) => Ok(ToolResult::ok(call.id.clone(), format_output(&output))),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

fn format_output(output: &ExecOutput) -> String {
    let exit_code = output
        .exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "none".into());
    let mut text = String::new();
    text.push_str(&format!("exit_code: {exit_code}\n"));
    text.push_str(&format!("timed_out: {}\n", output.timed_out));
    text.push_str(&format!("truncated: {}\n", output.truncated));
    text.push_str(&format!("duration_ms: {}\n", output.duration_ms));
    text.push_str("stdout:\n");
    text.push_str(&output.stdout);
    if !output.stdout.is_empty() && !output.stdout.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("stderr:\n");
    text.push_str(&output.stderr);
    text
}
