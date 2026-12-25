//! Ergonomic tools: read with numbered lines, exact edit, glob, grep, and shell with background mode.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;
use ignore::WalkBuilder;
use ocode_core::{Result, ToolCall, ToolResult, ToolSpec};
use ocode_exec::ExecRequest;
use regex::RegexBuilder;
use serde_json::json;

use super::{
    arg_str, authorize_command, authorize_path, base_env, error_result, opt_bool, opt_str, opt_u64,
    resolve_path,
};
use crate::{Tool, ToolContext};

const READ_DEFAULT_LINES: usize = 2000;
const READ_MAX_LINE_CHARS: usize = 2000;
const READ_MAX_DIR_ENTRIES: usize = 200;
const GLOB_DEFAULT_LIMIT: usize = 100;
const GREP_DEFAULT_LIMIT: usize = 100;
const GREP_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

pub(crate) struct ReadTool;

#[async_trait]
impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read".into(),
            description:
                "Read numbered lines of a file, or a non-recursive listing of a directory.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "offset": {"type": "integer", "minimum": 1},
                    "limit": {"type": "integer", "minimum": 1}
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
        let offset = match opt_u64(call, "offset") {
            Ok(value) => value.unwrap_or(1).max(1) as usize,
            Err(error) => return Ok(error_result(call, error)),
        };
        let limit = match opt_u64(call, "limit") {
            Ok(value) => value.unwrap_or(READ_DEFAULT_LINES as u64).max(1) as usize,
            Err(error) => return Ok(error_result(call, error)),
        };
        let path = resolve_path(ctx, &raw_path);
        if let Some(denied) = authorize_path(ctx, call, &path, false).await {
            return Ok(denied);
        }
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                return Ok(error_result(
                    call,
                    format!("cannot read {raw_path}: {error}"),
                ));
            }
        };
        if metadata.is_dir() {
            return Ok(ToolResult::ok(
                call.id.clone(),
                format_directory(&path, ctx.workspace_root.as_path()),
            ));
        }
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) => {
                return Ok(error_result(
                    call,
                    format!("cannot read {raw_path}: {error}"),
                ));
            }
        };
        let lines: Vec<&str> = content.lines().collect();
        let total = lines.len();
        let start = (offset - 1).min(total);
        let end = (start + limit).min(total);
        let mut out = String::new();
        for (index, line) in lines[start..end].iter().enumerate() {
            let number = start + index + 1;
            let clipped = clip_line(line);
            out.push_str(&format!("{number:>5}| {clipped}\n"));
        }
        out.push_str(&format!("({} lines total)\n", total));
        Ok(ToolResult::ok(call.id.clone(), out))
    }
}

fn clip_line(line: &str) -> String {
    if line.chars().count() > READ_MAX_LINE_CHARS {
        let clipped: String = line.chars().take(READ_MAX_LINE_CHARS).collect();
        format!("{clipped}...")
    } else {
        line.to_owned()
    }
}

fn format_directory(path: &Path, root: &Path) -> String {
    let mut entries: Vec<String> = Vec::new();
    match fs::read_dir(path) {
        Ok(read_dir) => {
            for entry in read_dir.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
                entries.push(if is_dir { format!("{name}/") } else { name });
            }
        }
        Err(error) => return format!("cannot list {}: {error}", path.display()),
    }
    entries.sort();
    entries.truncate(READ_MAX_DIR_ENTRIES);
    let shown = path.strip_prefix(root).unwrap_or(path);
    let mut out = format!(
        "directory {} ({} entries)\n",
        shown.display(),
        entries.len()
    );
    for entry in entries {
        out.push_str(&entry);
        out.push('\n');
    }
    out
}

pub(crate) struct EditTool;

#[async_trait]
impl Tool for EditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "edit".into(),
            description: "Replace an exact unique string in a file. Fails if the old string is missing or ambiguous unless replace_all is true.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "oldString": {"type": "string"},
                    "newString": {"type": "string"},
                    "replaceAll": {"type": "boolean"}
                },
                "required": ["path", "oldString", "newString"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let raw_path = match arg_str(call, "path") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let old = match arg_str(call, "oldString") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let new = match arg_str(call, "newString") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let replace_all = match opt_bool(call, "replaceAll") {
            Ok(value) => value.unwrap_or(false),
            Err(error) => return Ok(error_result(call, error)),
        };
        if old.is_empty() {
            return Ok(error_result(call, "oldString must not be empty"));
        }
        let path = resolve_path(ctx, &raw_path);
        if let Some(denied) = authorize_path(ctx, call, &path, true).await {
            return Ok(denied);
        }
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) => {
                return Ok(error_result(
                    call,
                    format!("cannot read {raw_path}: {error}"),
                ));
            }
        };
        let count = content.matches(&old).count();
        if count == 0 {
            return Ok(error_result(call, "oldString was not found in the file"));
        }
        if count > 1 && !replace_all {
            return Ok(error_result(
                call,
                format!("oldString matches {count} times; set replaceAll or make it unique"),
            ));
        }
        let updated = if replace_all {
            content.replace(&old, &new)
        } else {
            content.replacen(&old, &new, 1)
        };
        match write_atomic(&path, &updated) {
            Ok(()) => Ok(ToolResult::ok(
                call.id.clone(),
                format!("edited {} ({count} replacement(s))", path.display()),
            )),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("ocode-tmp-{}", std::process::id()));
    fs::write(&temp, content)?;
    fs::rename(&temp, path)
}

pub(crate) struct GlobTool;

#[async_trait]
impl Tool for GlobTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "glob".into(),
            description: "Find files whose path matches a glob pattern (*, ?, **).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 1}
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
        let limit = match opt_u64(call, "limit") {
            Ok(value) => value.unwrap_or(GLOB_DEFAULT_LIMIT as u64).max(1) as usize,
            Err(error) => return Ok(error_result(call, error)),
        };
        let root = raw_path
            .as_deref()
            .map(|value| resolve_path(ctx, value))
            .unwrap_or_else(|| ctx.workspace_root.clone());
        if let Some(denied) = authorize_path(ctx, call, &root, false).await {
            return Ok(denied);
        }
        let matcher = match compile_glob(&pattern) {
            Ok(matcher) => matcher,
            Err(error) => return Ok(error_result(call, error)),
        };
        let mut hits = Vec::new();
        for entry in WalkBuilder::new(&root).hidden(true).build().flatten() {
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(&root)
                .unwrap_or(entry.path())
                .to_string_lossy()
                .replace('\\', "/");
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let candidate = if pattern.contains('/') {
                relative.as_str()
            } else {
                file_name.as_str()
            };
            if matcher.is_match(candidate) {
                hits.push(relative);
                if hits.len() >= limit {
                    break;
                }
            }
        }
        hits.sort();
        Ok(ToolResult::ok(call.id.clone(), hits.join("\n")))
    }
}

fn compile_glob(pattern: &str) -> std::result::Result<regex::Regex, String> {
    let mut regex = String::from("^");
    let chars: Vec<char> = pattern.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '*' => {
                if index + 1 < chars.len() && chars[index + 1] == '*' {
                    index += 2;
                    if index < chars.len() && chars[index] == '/' {
                        regex.push_str("(?:.*/)?");
                        index += 1;
                    } else {
                        regex.push_str(".*");
                    }
                    continue;
                }
                regex.push_str("[^/]*");
            }
            '?' => regex.push_str("[^/]"),
            '.' | '+' | '(' | ')' | '|' | '^' | '$' | '[' | ']' | '{' | '}' | '\\' => {
                regex.push('\\');
                regex.push(chars[index]);
            }
            other => regex.push(other),
        }
        index += 1;
    }
    regex.push('$');
    regex::Regex::new(&regex).map_err(|error| format!("invalid glob {pattern:?}: {error}"))
}

pub(crate) struct GrepTool;

#[async_trait]
impl Tool for GrepTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "grep".into(),
            description: "Search file contents with a regular expression or literal string, returning path:line matches.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string"},
                    "include": {"type": "string"},
                    "literal": {"type": "boolean"},
                    "caseSensitive": {"type": "boolean"},
                    "limit": {"type": "integer", "minimum": 1}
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
        let include = match opt_str(call, "include") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let literal = match opt_bool(call, "literal") {
            Ok(value) => value.unwrap_or(false),
            Err(error) => return Ok(error_result(call, error)),
        };
        let case_sensitive = match opt_bool(call, "caseSensitive") {
            Ok(value) => value.unwrap_or(false),
            Err(error) => return Ok(error_result(call, error)),
        };
        let limit = match opt_u64(call, "limit") {
            Ok(value) => value.unwrap_or(GREP_DEFAULT_LIMIT as u64).max(1) as usize,
            Err(error) => return Ok(error_result(call, error)),
        };
        let root = raw_path
            .as_deref()
            .map(|value| resolve_path(ctx, value))
            .unwrap_or_else(|| ctx.workspace_root.clone());
        if let Some(denied) = authorize_path(ctx, call, &root, false).await {
            return Ok(denied);
        }
        let expression = if literal {
            regex::escape(&pattern)
        } else {
            pattern.clone()
        };
        let matcher = match RegexBuilder::new(&expression)
            .case_insensitive(!case_sensitive)
            .build()
        {
            Ok(matcher) => matcher,
            Err(error) => return Ok(error_result(call, format!("invalid pattern: {error}"))),
        };
        let include_glob = match include.as_deref() {
            Some(value) => match compile_glob(value) {
                Ok(glob) => Some(glob),
                Err(error) => return Ok(error_result(call, error)),
            },
            None => None,
        };
        let mut hits: Vec<String> = Vec::new();
        'walk: for entry in WalkBuilder::new(&root).hidden(true).build().flatten() {
            if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                continue;
            }
            if let Some(glob) = &include_glob {
                let name = entry.file_name().to_string_lossy();
                if !glob.is_match(&name) {
                    continue;
                }
            }
            if let Ok(metadata) = entry.metadata() {
                if metadata.len() > GREP_MAX_FILE_BYTES {
                    continue;
                }
            }
            let Ok(content) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let relative = entry
                .path()
                .strip_prefix(&root)
                .unwrap_or(entry.path())
                .to_string_lossy()
                .replace('\\', "/");
            for (index, line) in content.lines().enumerate() {
                if matcher.is_match(line) {
                    let preview: String = line.chars().take(200).collect();
                    hits.push(format!("{relative}:{}: {preview}", index + 1));
                    if hits.len() >= limit {
                        break 'walk;
                    }
                }
            }
        }
        Ok(ToolResult::ok(call.id.clone(), hits.join("\n")))
    }
}

pub(crate) struct ShellTool;

#[async_trait]
impl Tool for ShellTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "shell".into(),
            description: "Run a command in the host shell. Set background to start a long-lived process and return its log path immediately.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "cmd": {"type": "string"},
                    "workdir": {"type": "string"},
                    "timeout": {"type": "integer", "minimum": 1},
                    "background": {"type": "boolean"}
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
        let raw_workdir = match opt_str(call, "workdir") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let timeout_ms = match opt_u64(call, "timeout") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let background = match opt_bool(call, "background") {
            Ok(value) => value.unwrap_or(false),
            Err(error) => return Ok(error_result(call, error)),
        };
        let cwd = raw_workdir
            .as_deref()
            .map(|value| resolve_path(ctx, value))
            .unwrap_or_else(|| ctx.workspace_root.clone());
        if let Some(denied) = authorize_path(ctx, call, &cwd, false).await {
            return Ok(denied);
        }
        if let Some(denied) = authorize_command(ctx, call, &cmd).await {
            return Ok(denied);
        }
        if background {
            return run_background(call, ctx, &cmd, &cwd);
        }
        let request = ExecRequest {
            command: cmd,
            cwd,
            timeout_ms: timeout_ms.unwrap_or(ctx.config.runtime.shell_timeout_ms),
            kill_grace_ms: ctx.config.runtime.shell_kill_grace_ms,
            max_output_bytes: ctx.config.runtime.max_output_bytes,
            env: base_env(ctx),
            raw: true,
            use_rtk: false,
        };
        match ctx.executor.run(request, None).await {
            Ok(output) => {
                let mut text = format!(
                    "exit_code: {}\ntimed_out: {}\nstdout:\n{}",
                    output
                        .exit_code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "none".into()),
                    output.timed_out,
                    output.stdout
                );
                if !output.stderr.is_empty() {
                    text.push_str("\nstderr:\n");
                    text.push_str(&output.stderr);
                }
                Ok(ToolResult::ok(call.id.clone(), text))
            }
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

fn run_background(call: &ToolCall, ctx: &ToolContext, cmd: &str, cwd: &Path) -> Result<ToolResult> {
    let log_dir = ctx.workspace_root.join(".ocode").join("shell");
    if let Err(error) = fs::create_dir_all(&log_dir) {
        return Ok(error_result(
            call,
            format!("cannot create log dir: {error}"),
        ));
    }
    let job_id = format!(
        "job-{}",
        &uuid::Uuid::now_v7().to_string().replace('-', "")[..10]
    );
    let log_path: PathBuf = log_dir.join(format!("{job_id}.log"));
    let log = match fs::File::create(&log_path) {
        Ok(file) => file,
        Err(error) => return Ok(error_result(call, format!("cannot create log: {error}"))),
    };
    let stderr = match log.try_clone() {
        Ok(file) => file,
        Err(error) => {
            return Ok(error_result(
                call,
                format!("cannot clone log file: {error}"),
            ));
        }
    };
    let mut command = shell_command(cmd);
    command
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr))
        .env_clear()
        .envs(base_env(ctx));
    match command.spawn() {
        Ok(child) => Ok(ToolResult::ok(
            call.id.clone(),
            format!(
                "started background {job_id} pid={} log={}",
                child.id(),
                log_path.display()
            ),
        )),
        Err(error) => Ok(error_result(
            call,
            format!("cannot start background job: {error}"),
        )),
    }
}

#[cfg(unix)]
fn shell_command(cmd: &str) -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    command.arg("-c").arg(cmd);
    command
}

#[cfg(windows)]
fn shell_command(cmd: &str) -> std::process::Command {
    let mut command = std::process::Command::new("cmd");
    command.arg("/C").arg(cmd);
    command
}
