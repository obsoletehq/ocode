use async_trait::async_trait;
use ocode_core::{Result, ToolCall, ToolResult, ToolSpec};
use serde_json::json;

use super::{arg_str, error_result, opt_str};
use crate::{TodoItem, TodoStatus, Tool, ToolContext};

pub(crate) struct TodoReadTool;

#[async_trait]
impl Tool for TodoReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "todo_read".into(),
            description: "Read the current todo list.".into(),
            input_schema: json!({"type": "object", "properties": {}}),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        match ctx.todos.read() {
            Ok(items) => Ok(ToolResult::ok(call.id.clone(), render_items(&items))),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

pub(crate) struct TodoWriteTool;

#[async_trait]
impl Tool for TodoWriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "todo_write".into(),
            description: "Replace the todo list with the given items.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "items": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": {"type": "string"},
                                "text": {"type": "string"},
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "done", "blocked"]
                                },
                                "note": {"type": "string"}
                            },
                            "required": ["id", "text", "status"]
                        }
                    }
                },
                "required": ["items"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let Some(value) = call.input.get("items") else {
            return Ok(error_result(call, "missing required argument \"items\""));
        };
        let items: Vec<TodoItem> = match serde_json::from_value(value.clone()) {
            Ok(items) => items,
            Err(error) => return Ok(error_result(call, format!("invalid todo items: {error}"))),
        };
        match ctx.todos.write(items) {
            Ok(items) => Ok(ToolResult::ok(call.id.clone(), render_items(&items))),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

pub(crate) struct TodoUpdateTool;

#[async_trait]
impl Tool for TodoUpdateTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "todo_update".into(),
            description: "Update the status and optional note of one todo item.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "status": {
                        "type": "string",
                        "enum": ["pending", "in_progress", "done", "blocked"]
                    },
                    "note": {"type": "string"}
                },
                "required": ["id", "status"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let id = match arg_str(call, "id") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let raw_status = match arg_str(call, "status") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let note = match opt_str(call, "note") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let status = match TodoStatus::parse(&raw_status) {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error.to_string())),
        };
        match ctx.todos.update(&id, status, note) {
            Ok(item) => match serde_json::to_string_pretty(&item) {
                Ok(rendered) => Ok(ToolResult::ok(call.id.clone(), rendered)),
                Err(error) => Ok(error_result(call, error.to_string())),
            },
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

fn render_items(items: &[TodoItem]) -> String {
    serde_json::to_string_pretty(items).unwrap_or_else(|_| "[]".to_owned())
}
