use async_trait::async_trait;
use ocode_core::{Result, ToolCall, ToolResult, ToolSpec};
use serde_json::json;

use super::{arg_str, authorize_path, error_result, opt_u64, resolve_path};
use crate::fsutil::atomic_write;
use crate::patch::apply_unified_diff;
use crate::{Tool, ToolContext};

pub(crate) struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_file".into(),
            description: "Read a file, optionally limited to a 1-based inclusive line range. \
                Output lines are prefixed with their line number."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path relative to the workspace root or absolute."
                    },
                    "start_line": {"type": "integer", "minimum": 1},
                    "end_line": {"type": "integer", "minimum": 1}
                },
                "required": ["path"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let raw_path = match arg_str(call, "path") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let start_line = match opt_u64(call, "start_line") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let end_line = match opt_u64(call, "end_line") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let path = resolve_path(ctx, &raw_path);
        if let Some(denied) = authorize_path(ctx, call, &path, false).await {
            return Ok(denied);
        }
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) => {
                return Ok(error_result(
                    call,
                    format!("cannot read {}: {error}", path.display()),
                ));
            }
        };
        if content.is_empty() {
            return Ok(ToolResult::ok(call.id.clone(), String::new()));
        }
        let lines: Vec<&str> = content.lines().collect();
        let start = match start_line.unwrap_or(1) {
            0 => return Ok(error_result(call, "start_line must be at least 1")),
            value => value as usize,
        };
        if start > lines.len() {
            return Ok(error_result(
                call,
                format!(
                    "start_line {start} is beyond end of file ({} lines)",
                    lines.len()
                ),
            ));
        }
        let end = end_line
            .map(|value| value as usize)
            .unwrap_or(lines.len())
            .min(lines.len());
        if end < start {
            return Ok(error_result(
                call,
                format!("end_line {end} is before start_line {start}"),
            ));
        }
        let mut out = String::new();
        for (index, line) in lines
            .iter()
            .enumerate()
            .skip(start - 1)
            .take(end - start + 1)
        {
            out.push_str(&format!("{}: {}\n", index + 1, line));
        }
        Ok(ToolResult::ok(call.id.clone(), out))
    }
}

pub(crate) struct WriteFileTool;

#[async_trait]
impl Tool for WriteFileTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "write_file".into(),
            description: "Create or atomically replace a file with the given content.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path relative to the workspace root or absolute."
                    },
                    "content": {"type": "string"}
                },
                "required": ["path", "content"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let raw_path = match arg_str(call, "path") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let content = match arg_str(call, "content") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let path = resolve_path(ctx, &raw_path);
        if let Some(denied) = authorize_path(ctx, call, &path, true).await {
            return Ok(denied);
        }
        match atomic_write(&path, &content) {
            Ok(()) => Ok(ToolResult::ok(
                call.id.clone(),
                format!("wrote {} bytes to {}", content.len(), path.display()),
            )),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

pub(crate) struct ApplyPatchTool;

#[async_trait]
impl Tool for ApplyPatchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "apply_patch".into(),
            description: "Apply a unified diff to an existing file.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path relative to the workspace root or absolute."
                    },
                    "unified_diff": {"type": "string"}
                },
                "required": ["path", "unified_diff"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let raw_path = match arg_str(call, "path") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let diff = match arg_str(call, "unified_diff") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let path = resolve_path(ctx, &raw_path);
        if let Some(denied) = authorize_path(ctx, call, &path, true).await {
            return Ok(denied);
        }
        match apply_unified_diff(&path, &diff) {
            Ok(()) => Ok(ToolResult::ok(
                call.id.clone(),
                format!("patched {}", path.display()),
            )),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}
