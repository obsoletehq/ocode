use async_trait::async_trait;
use ocode_config::{Config, ConfigScope, global_config_path, project_config_path};
use ocode_core::{OcodeError, Result, ToolCall, ToolResult, ToolSpec};
use serde_json::json;

use super::{arg_str, error_result, opt_str};
use crate::{Tool, ToolContext};

pub(crate) struct ConfigGetTool;

#[async_trait]
impl Tool for ConfigGetTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "config_get".into(),
            description: "Read the effective config, a single dotted key, or one config scope."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": {"type": "string"},
                    "scope": {"type": "string", "enum": ["global", "project"]}
                }
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let key = match opt_str(call, "key") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let scope = match opt_str(call, "scope") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let value = match scope.as_deref() {
            None => ctx.config.get_value(key.as_deref()),
            Some(scope_name) => read_scope(ctx, scope_name, key.as_deref()),
        };
        let value = match value {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error.to_string())),
        };
        let json = match serde_json::to_value(&value) {
            Ok(json) => json,
            Err(error) => return Ok(error_result(call, error.to_string())),
        };
        let rendered = match serde_json::to_string_pretty(&json) {
            Ok(rendered) => rendered,
            Err(error) => return Ok(error_result(call, error.to_string())),
        };
        Ok(ToolResult::ok(call.id.clone(), rendered))
    }
}

fn read_scope(ctx: &ToolContext, scope: &str, key: Option<&str>) -> Result<toml::Value> {
    let path = match scope {
        "global" => global_config_path(),
        "project" => project_config_path(&ctx.project_root),
        other => {
            return Err(OcodeError::Invalid(format!(
                "unknown config scope {other:?}, expected global or project"
            )));
        }
    };
    let layer = if path.exists() {
        let text = std::fs::read_to_string(&path)?;
        toml::from_str::<toml::Value>(&text)
            .map_err(|error| OcodeError::Config(format!("{}: {error}", path.display())))?
    } else {
        toml::Value::Table(Default::default())
    };
    match key {
        None | Some("") => Ok(layer),
        Some(key) => lookup_path(&layer, key)
            .cloned()
            .ok_or_else(|| OcodeError::NotFound(format!("config key {key:?}"))),
    }
}

fn lookup_path<'a>(value: &'a toml::Value, key: &str) -> Option<&'a toml::Value> {
    let mut current = value;
    for segment in key.split('.') {
        current = current.as_table()?.get(segment)?;
    }
    Some(current)
}

pub(crate) struct ConfigSetTool;

#[async_trait]
impl Tool for ConfigSetTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "config_set".into(),
            description: "Set a dotted config key in the global or project config layer.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": {"type": "string"},
                    "value": {},
                    "scope": {"type": "string", "enum": ["global", "project"]}
                },
                "required": ["key", "value", "scope"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let key = match arg_str(call, "key") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let scope = match arg_str(call, "scope") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let Some(value) = call.input.get("value") else {
            return Ok(error_result(call, "missing required argument \"value\""));
        };
        let scope = match scope.as_str() {
            "global" => ConfigScope::Global,
            "project" => ConfigScope::Project,
            other => {
                return Ok(error_result(
                    call,
                    format!("unknown config scope {other:?}, expected global or project"),
                ));
            }
        };
        let value = match json_to_toml(value) {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error.to_string())),
        };
        match Config::set_value(scope, Some(&ctx.project_root), &key, value) {
            Ok(path) => Ok(ToolResult::ok(
                call.id.clone(),
                format!("set {key} in {}", path.display()),
            )),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

fn json_to_toml(value: &serde_json::Value) -> Result<toml::Value> {
    match value {
        serde_json::Value::Null => {
            Err(OcodeError::Invalid("null is not a valid TOML value".into()))
        }
        serde_json::Value::Bool(value) => Ok(toml::Value::Boolean(*value)),
        serde_json::Value::Number(value) => {
            if let Some(integer) = value.as_i64() {
                Ok(toml::Value::Integer(integer))
            } else if let Some(float) = value.as_f64() {
                Ok(toml::Value::Float(float))
            } else {
                Err(OcodeError::Invalid(format!(
                    "unsupported number value {value}"
                )))
            }
        }
        serde_json::Value::String(value) => Ok(toml::Value::String(value.clone())),
        serde_json::Value::Array(items) => Ok(toml::Value::Array(
            items.iter().map(json_to_toml).collect::<Result<Vec<_>>>()?,
        )),
        serde_json::Value::Object(map) => {
            let mut table = toml::map::Map::new();
            for (key, item) in map {
                table.insert(key.clone(), json_to_toml(item)?);
            }
            Ok(toml::Value::Table(table))
        }
    }
}
