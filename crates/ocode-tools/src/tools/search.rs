use std::path::Path;

use async_trait::async_trait;
use ignore::WalkBuilder;
use ignore::overrides::{Override, OverrideBuilder};
use ocode_core::{OcodeError, Result, ToolCall, ToolResult, ToolSpec};
use ocode_exec::ExecRequest;
use serde_json::json;

use super::{arg_str, authorize_path, base_env, error_result, opt_str, resolve_path, shell_quote};
use crate::doctor::find_in_path;
use crate::{Tool, ToolContext};

pub(crate) struct SearchTextTool;

#[async_trait]
impl Tool for SearchTextTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "search_text".into(),
            description: "Search text files for a regular expression. Uses the first available \
                configured CLI, or a built-in walker as fallback."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string"},
                    "glob": {"type": "string"}
                },
                "required": ["pattern"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let pattern = match arg_str(call, "pattern") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let raw_path = match opt_str(call, "path") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let glob = match opt_str(call, "glob") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let root = raw_path
            .as_deref()
            .map(|value| resolve_path(ctx, value))
            .unwrap_or_else(|| ctx.workspace_root.clone());
        if let Some(denied) = authorize_path(ctx, call, &root, false).await {
            return Ok(denied);
        }
        let configured =
            ctx.config.tools.search_text.iter().find_map(|candidate| {
                find_in_path(candidate).map(|path| (candidate.clone(), path))
            });
        if let Some((name, binary)) = configured {
            let command = search_command(&name, &binary, &pattern, &root, glob.as_deref());
            let request = ExecRequest {
                command,
                cwd: root,
                timeout_ms: ctx.config.runtime.shell_timeout_ms,
                kill_grace_ms: ctx.config.runtime.shell_kill_grace_ms,
                max_output_bytes: ctx.config.runtime.max_output_bytes,
                env: base_env(ctx),
                raw: true,
                use_rtk: false,
            };
            return match ctx.executor.run(request, None).await {
                Ok(output) => {
                    if output.timed_out {
                        Ok(error_result(call, "search timed out"))
                    } else if matches!(output.exit_code, Some(0) | Some(1)) {
                        let text = output.stdout.trim_end();
                        let content = if text.is_empty() {
                            "no matches".to_owned()
                        } else {
                            text.to_owned()
                        };
                        Ok(ToolResult::ok(call.id.clone(), content))
                    } else {
                        Ok(error_result(
                            call,
                            format!(
                                "search failed (exit {:?}): {}",
                                output.exit_code,
                                output.stderr.trim()
                            ),
                        ))
                    }
                }
                Err(error) => Ok(error_result(call, error.to_string())),
            };
        }
        match builtin_search(
            &root,
            &pattern,
            glob.as_deref(),
            ctx.config.runtime.max_output_bytes,
        ) {
            Ok(content) => Ok(ToolResult::ok(call.id.clone(), content)),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

fn search_command(
    name: &str,
    binary: &Path,
    pattern: &str,
    root: &Path,
    glob: Option<&str>,
) -> String {
    let mut parts = vec![shell_quote(&binary.display().to_string())];
    let executable = Path::new(name)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(name);
    match executable {
        "rg" | "bgrep" => {
            parts.extend(["--line-number", "--no-heading", "--color", "never"].map(str::to_owned));
            parts.push(shell_quote(pattern));
            parts.push(shell_quote(&root.display().to_string()));
            if let Some(glob) = glob {
                parts.push("--glob".into());
                parts.push(shell_quote(glob));
            }
        }
        "grep" => {
            parts.extend(["-rn", "--color=never"].map(str::to_owned));
            parts.push(shell_quote(pattern));
            parts.push(shell_quote(&root.display().to_string()));
            if let Some(glob) = glob {
                parts.push("--include".into());
                parts.push(shell_quote(glob));
            }
        }
        _ => {
            parts.push(shell_quote(pattern));
            parts.push(shell_quote(&root.display().to_string()));
        }
    }
    parts.join(" ")
}

fn builtin_search(
    root: &Path,
    pattern: &str,
    glob: Option<&str>,
    max_bytes: usize,
) -> Result<String> {
    let regex = regex::Regex::new(pattern)
        .map_err(|error| OcodeError::Invalid(format!("invalid regex {pattern:?}: {error}")))?;
    let overrides = build_overrides(root, glob)?;
    let mut results = Vec::new();
    for entry in WalkBuilder::new(root).build() {
        let Ok(entry) = entry else {
            continue;
        };
        if !entry
            .file_type()
            .is_some_and(|file_type| file_type.is_file())
        {
            continue;
        }
        let path = entry.path();
        let relative = path.strip_prefix(root).unwrap_or(path);
        if let Some(overrides) = &overrides
            && !matches!(
                overrides.matched(relative, false),
                ignore::Match::Whitelist(_)
            )
        {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        for (index, line) in content.lines().enumerate() {
            if regex.is_match(line) {
                results.push(format!("{}:{}:{}", relative.display(), index + 1, line));
            }
        }
    }
    let text = results.join("\n");
    let (text, _) = ocode_exec::truncate_head_tail(&text, max_bytes);
    Ok(if text.is_empty() {
        "no matches".to_owned()
    } else {
        text
    })
}

pub(crate) struct FindFilesTool;

#[async_trait]
impl Tool for FindFilesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "find_files".into(),
            description: "Find files under the workspace respecting .gitignore. The pattern is \
                a glob or a plain substring matched against relative paths."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string"}
                }
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let pattern = match opt_str(call, "pattern") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let raw_path = match opt_str(call, "path") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let root = raw_path
            .as_deref()
            .map(|value| resolve_path(ctx, value))
            .unwrap_or_else(|| ctx.workspace_root.clone());
        if let Some(denied) = authorize_path(ctx, call, &root, false).await {
            return Ok(denied);
        }
        let glob_pattern = pattern.as_deref().filter(|value| is_glob(value));
        let overrides = match build_overrides(&root, glob_pattern) {
            Ok(overrides) => overrides,
            Err(error) => return Ok(error_result(call, error.to_string())),
        };
        let mut found = Vec::new();
        for entry in WalkBuilder::new(&root).build() {
            let Ok(entry) = entry else {
                continue;
            };
            if !entry
                .file_type()
                .is_some_and(|file_type| file_type.is_file())
            {
                continue;
            }
            let path = entry.path();
            let relative = path.strip_prefix(&root).unwrap_or(path);
            let relative_text = relative.to_string_lossy().replace('\\', "/");
            let matches_pattern = match pattern.as_deref() {
                None => true,
                Some(value) if is_glob(value) => overrides.as_ref().is_some_and(|overrides| {
                    matches!(
                        overrides.matched(relative, false),
                        ignore::Match::Whitelist(_)
                    )
                }),
                Some(value) => relative_text.contains(value),
            };
            if matches_pattern {
                found.push(relative_text);
            }
        }
        found.sort();
        let text = found.join("\n");
        let (text, _) = ocode_exec::truncate_head_tail(&text, ctx.config.runtime.max_output_bytes);
        Ok(ToolResult::ok(
            call.id.clone(),
            if text.is_empty() {
                "no files found".to_owned()
            } else {
                text
            },
        ))
    }
}

fn is_glob(pattern: &str) -> bool {
    pattern.contains(['*', '?', '['])
}

fn build_overrides(root: &Path, glob: Option<&str>) -> Result<Option<Override>> {
    let Some(glob) = glob else {
        return Ok(None);
    };
    let mut builder = OverrideBuilder::new(root);
    builder
        .add(glob)
        .map_err(|error| OcodeError::Invalid(format!("invalid glob {glob:?}: {error}")))?;
    let overrides = builder
        .build()
        .map_err(|error| OcodeError::Invalid(format!("invalid glob {glob:?}: {error}")))?;
    Ok(Some(overrides))
}

pub(crate) struct SearchAstTool;

#[async_trait]
impl Tool for SearchAstTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "search_ast".into(),
            description: "Match a structural AST pattern using ast-grep (sg).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "lang": {"type": "string"},
                    "path": {"type": "string"}
                },
                "required": ["pattern", "lang"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let pattern = match arg_str(call, "pattern") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let lang = match arg_str(call, "lang") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let raw_path = match opt_str(call, "path") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let root = raw_path
            .as_deref()
            .map(|value| resolve_path(ctx, value))
            .unwrap_or_else(|| ctx.workspace_root.clone());
        if let Some(denied) = authorize_path(ctx, call, &root, false).await {
            return Ok(denied);
        }
        let binary = ctx
            .config
            .tools
            .ast_search
            .iter()
            .find_map(|candidate| find_in_path(candidate));
        let Some(binary) = binary else {
            return Ok(error_result(
                call,
                "ast-grep (sg) is not installed; add sg or ast-grep to PATH",
            ));
        };
        let command = format!(
            "{} --pattern {} --lang {} {}",
            shell_quote(&binary.display().to_string()),
            shell_quote(&pattern),
            shell_quote(&lang),
            shell_quote(&root.display().to_string())
        );
        let request = ExecRequest {
            command,
            cwd: root,
            timeout_ms: ctx.config.runtime.shell_timeout_ms,
            kill_grace_ms: ctx.config.runtime.shell_kill_grace_ms,
            max_output_bytes: ctx.config.runtime.max_output_bytes,
            env: base_env(ctx),
            raw: true,
            use_rtk: false,
        };
        match ctx.executor.run(request, None).await {
            Ok(output) => {
                if output.timed_out {
                    Ok(error_result(call, "ast search timed out"))
                } else if matches!(output.exit_code, Some(0) | Some(1)) {
                    let text = output.stdout.trim_end();
                    let content = if text.is_empty() {
                        "no matches".to_owned()
                    } else {
                        text.to_owned()
                    };
                    Ok(ToolResult::ok(call.id.clone(), content))
                } else {
                    Ok(error_result(
                        call,
                        format!(
                            "ast search failed (exit {:?}): {}",
                            output.exit_code,
                            output.stderr.trim()
                        ),
                    ))
                }
            }
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}
