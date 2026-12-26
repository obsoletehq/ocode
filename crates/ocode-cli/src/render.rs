//! Turns protocol events into terminal output, and draws the /context panel and diffs.

use std::time::{Duration, Instant};

use ocode_core::{ContextUsage, TodoItem, TodoStatus};
use ocode_protocol::Event;
use serde_json::Value;

use crate::markdown::{Markdown, highlight};
use crate::ui::{self, Style, one_line, sanitize};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const TAIL_LINES: usize = 5;
const THINKING_LINES: usize = 4;
const DIFF_LINES: usize = 40;
const PLAIN_TITLE_COLUMNS: usize = 90;
const DIFF_CONTEXT: usize = 2;
const DIFF_LCS_LIMIT: usize = 400;

#[derive(Debug)]
struct Running {
    call_id: String,
    name: String,
    input: Value,
    started: Instant,
    tail: String,
}

/// State of a turn as it is shown. `fancy` renders for a terminal; plain passes text through.
pub struct TurnView {
    pub style: Style,
    pub fancy: bool,
    pub columns: usize,
    markdown: Markdown,
    partial: String,
    thinking: String,
    thinking_since: Option<Instant>,
    running: Vec<Running>,
    at_line_start: bool,
    pub cost_usd: f64,
    pub context_percent: Option<u64>,
}

impl TurnView {
    pub fn new(style: Style, fancy: bool, columns: usize) -> Self {
        Self {
            style,
            fancy,
            columns,
            markdown: Markdown::default(),
            partial: String::new(),
            thinking: String::new(),
            thinking_since: None,
            running: Vec::new(),
            at_line_start: true,
            cost_usd: 0.0,
            context_percent: None,
        }
    }

    pub fn handle(&mut self, event: &Event) -> String {
        let mut out = String::new();
        match event {
            Event::AgentDelta { text, .. } => self.delta(&sanitize(text), &mut out),
            Event::ThinkingDelta { text, .. } => {
                if self.fancy {
                    self.thinking_since.get_or_insert_with(Instant::now);
                    self.thinking.push_str(&sanitize(text));
                    keep_tail(&mut self.thinking, 4000);
                }
            }
            Event::ThinkingDone { duration_ms, .. } => {
                if self.thinking_since.take().is_some() {
                    self.thinking.clear();
                    let took = human_duration(Duration::from_millis(*duration_ms));
                    self.note(&mut out, ui::DIM, &format!("✻ Thought for {took}"));
                }
            }
            Event::ToolCall {
                call_id,
                name,
                input,
                ..
            } => {
                self.finish_text(&mut out);
                if self.fancy {
                    self.running.push(Running {
                        call_id: call_id.clone(),
                        name: name.clone(),
                        input: input.clone(),
                        started: Instant::now(),
                        tail: String::new(),
                    });
                } else {
                    let line = format!("⊹ {}", tool_title(name, input));
                    let line = ui::truncate(&line, PLAIN_TITLE_COLUMNS);
                    self.note(&mut out, "", &line);
                }
            }
            Event::ToolOutput { call_id, chunk, .. } => {
                if let Some(tool) = self.running.iter_mut().find(|t| &t.call_id == call_id) {
                    tool.tail.push_str(&sanitize(chunk));
                    keep_tail(&mut tool.tail, 4000);
                }
            }
            Event::ToolResult {
                call_id,
                content,
                is_error,
                ..
            } => self.tool_result(call_id, content, *is_error, &mut out),
            Event::TodosUpdated { items, .. } => {
                self.finish_text(&mut out);
                for line in todo_lines(items, self.style) {
                    self.note(&mut out, "", &line);
                }
            }
            Event::SubagentStatus { goal, status, .. } => {
                let status = format!("{status:?}").to_lowercase();
                let line = format!("◇ subagent {status}: {}", one_line(goal));
                self.note(&mut out, ui::DIM, &ui::truncate(&line, self.columns));
            }
            Event::CompactionStarted { tokens_before, .. } => {
                self.finish_text(&mut out);
                let line = format!("Compacting the conversation ({})…", tokens(*tokens_before));
                self.note(&mut out, ui::DIM, &line);
            }
            Event::CompactionCompleted {
                tokens_before,
                tokens_after,
                ..
            } => {
                let line = format!(
                    "Compacted {} → {}",
                    tokens(*tokens_before),
                    tokens(*tokens_after)
                );
                self.note(&mut out, ui::DIM, &line);
            }
            Event::ContextUsage { usage, .. } => {
                self.context_percent = Some(percent(usage));
            }
            Event::ModeChanged { mode, .. } => {
                self.note(&mut out, ui::DIM, &format!("mode: {mode}"));
            }
            Event::BudgetWarning { snapshot, .. } => {
                let line = format!(
                    "budget: {} of {} tokens used",
                    tokens(snapshot.total_tokens()),
                    tokens(snapshot.max_tokens)
                );
                self.note(&mut out, ui::YELLOW, &line);
            }
            Event::BudgetExceeded { .. } => {
                self.note(&mut out, ui::YELLOW, "budget exceeded");
            }
            Event::TurnCompleted { snapshot, .. } => {
                self.cost_usd = snapshot.estimated_cost_usd;
                self.finish(&mut out);
            }
            Event::TaskFailed { error, .. } => {
                self.finish(&mut out);
                self.note(&mut out, ui::RED, &format!("error: {}", sanitize(error)));
            }
            Event::Error { message, .. } => {
                self.note(&mut out, ui::RED, &format!("error: {}", sanitize(message)));
            }
            _ => {}
        }
        out
    }

    /// Ends the turn: flushes held text and forgets tools that never reported.
    pub fn finish(&mut self, out: &mut String) {
        self.finish_text(out);
        self.thinking.clear();
        self.thinking_since = None;
        for tool in std::mem::take(&mut self.running) {
            let title = tool_title(&tool.name, &tool.input);
            self.note(out, ui::DIM, &format!("∅ {title} (interrupted)"));
        }
        self.markdown.reset();
    }

    fn delta(&mut self, text: &str, out: &mut String) {
        if !self.fancy {
            if !text.is_empty() {
                self.at_line_start = text.ends_with('\n');
                out.push_str(text);
            }
            return;
        }
        self.partial.push_str(text);
        while let Some(end) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=end).collect();
            self.emit_markdown(line.trim_end_matches('\n'), out);
        }
    }

    fn emit_markdown(&mut self, line: &str, out: &mut String) {
        // The blank lines models open a step with would only push the tool lines apart.
        if line.is_empty() && self.at_line_start {
            return;
        }
        self.at_line_start = line.is_empty();
        for rendered in self.markdown.line(line, self.columns, self.style) {
            out.push_str(&rendered);
            out.push('\n');
        }
    }

    fn finish_text(&mut self, out: &mut String) {
        if !self.fancy {
            if !self.at_line_start {
                out.push('\n');
                self.at_line_start = true;
            }
            return;
        }
        if !self.partial.is_empty() {
            let line = std::mem::take(&mut self.partial);
            self.emit_markdown(&line, out);
        }
        for rendered in self.markdown.flush(self.columns, self.style) {
            out.push_str(&rendered);
            out.push('\n');
        }
    }

    fn note(&mut self, out: &mut String, code: &str, line: &str) {
        if code.is_empty() {
            out.push_str(line);
        } else {
            out.push_str(&self.style.paint(code, line));
        }
        out.push('\n');
    }

    fn tool_result(&mut self, call_id: &str, content: &str, is_error: bool, out: &mut String) {
        let found = self.running.iter().position(|t| t.call_id == call_id);
        let tool = found.map(|index| self.running.remove(index));
        let first = content.lines().find(|line| !line.trim().is_empty());
        let error = is_error.then(|| one_line(first.unwrap_or("failed")));
        if !self.fancy {
            if let Some(error) = error {
                self.note(out, "", &format!("  failed: {error}"));
            }
            return;
        }
        let Some(tool) = tool else { return };
        let mark = if is_error {
            self.style.paint(ui::RED, "✗")
        } else {
            self.style.paint(ui::GREEN, "✓")
        };
        let took = human_duration(tool.started.elapsed());
        let title = ui::truncate(
            &tool_title(&tool.name, &tool.input),
            self.columns.saturating_sub(took.len() + 5),
        );
        self.note(
            out,
            "",
            &format!("{mark} {title}  {}", self.style.paint(ui::DIM, &took)),
        );
        match error {
            Some(error) => {
                let line = ui::truncate(&format!("  {error}"), self.columns);
                self.note(out, ui::RED, &line);
            }
            None => {
                for line in edit_preview(&tool.name, &tool.input, self.columns, self.style) {
                    self.note(out, "", &line);
                }
            }
        }
    }

    /// The rows redrawn while a turn runs, at most `rows` of them.
    pub fn live(&self, frame: usize, elapsed: Duration, rows: usize) -> Vec<String> {
        let mut lines = Vec::new();
        if self.thinking_since.is_some() {
            let wrapped: Vec<String> = self
                .thinking
                .lines()
                .flat_map(|line| ui::wrap(line, self.columns.saturating_sub(3)))
                .collect();
            let from = wrapped.len().saturating_sub(THINKING_LINES);
            lines.extend(
                wrapped[from..]
                    .iter()
                    .map(|line| self.style.paint("2;3", &format!("  {line}"))),
            );
        }
        if !self.partial.is_empty() {
            lines.extend(ui::wrap(&self.partial, self.columns.saturating_sub(1)));
        }
        let spin = SPINNER[frame % SPINNER.len()];
        for tool in &self.running {
            lines.push(format!(
                "{} {}  {}",
                self.style.paint(ui::CYAN, spin),
                tool_title(&tool.name, &tool.input),
                self.style
                    .paint(ui::DIM, &human_duration(tool.started.elapsed()))
            ));
            let tail: Vec<&str> = tool.tail.lines().collect();
            let from = tail.len().saturating_sub(TAIL_LINES);
            lines.extend(
                tail[from..]
                    .iter()
                    .map(|line| self.style.paint(ui::DIM, &format!("  │ {line}"))),
            );
        }
        let verb = if self.thinking_since.is_some() {
            "Thinking"
        } else {
            "Working"
        };
        lines.push(format!(
            "{} {verb}… {}",
            self.style.paint(ui::CYAN, spin),
            self.style.paint(
                ui::DIM,
                &format!("{}s · ctrl-c to interrupt", elapsed.as_secs())
            )
        ));
        let from = lines.len().saturating_sub(rows.max(1));
        lines.split_off(from)
    }
}

fn keep_tail(text: &mut String, max: usize) {
    if text.len() > max {
        let mut cut = text.len() - max / 2;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text.drain(..cut);
    }
}

pub fn human_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if duration.as_millis() < 10_000 {
        format!("{:.1}s", duration.as_secs_f64())
    } else if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

pub fn tokens(count: u64) -> String {
    let short = |value: f64, unit: &str| {
        let text = format!("{value:.1}");
        format!("{}{unit}", text.strip_suffix(".0").unwrap_or(&text))
    };
    if count >= 1_000_000 {
        short(count as f64 / 1_000_000.0, "M")
    } else if count >= 1_000 {
        short(count as f64 / 1_000.0, "K")
    } else {
        count.to_string()
    }
}

fn field<'a>(input: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|key| input.get(*key).and_then(Value::as_str))
        .unwrap_or("")
}

/// One line naming a tool call.
pub fn tool_title(name: &str, input: &Value) -> String {
    let (verb, keys, quoted): (&str, &[&str], bool) = match name {
        "shell" | "exec_cmd" | "Bash" => ("Run", &["cmd", "command"], false),
        "read" | "read_file" | "Read" => ("Read", &["path", "file_path"], false),
        "write_file" | "Write" => ("Write", &["path", "file_path"], false),
        "edit" | "Edit" => ("Edit", &["path", "file_path"], false),
        "apply_patch" => ("Patch", &["path"], false),
        "grep" | "search_text" | "Grep" => ("Search", &["pattern"], true),
        "glob" | "find_files" | "Glob" => ("Find files", &["pattern"], true),
        "search_ast" => ("AST search", &["pattern"], true),
        "spawn_subagent" | "Task" => ("Spawn subagent", &["goal", "description"], true),
        "message_subagent" => ("Message subagent", &["agent_id"], false),
        "cancel_subagent" => ("Cancel subagent", &["agent_id"], false),
        "wait_subagents" => ("Wait for subagents", &[], false),
        "list_subagents" => ("List subagents", &[], false),
        "todo_read" => ("Read todos", &[], false),
        "todo_write" | "TodoWrite" => ("Update todos", &[], false),
        "todo_update" => ("Update todo", &["id"], false),
        "config_get" => ("Config get", &["key"], false),
        "config_set" => ("Config set", &["key"], false),
        "web_search" | "WebSearch" => ("Web search", &["query"], true),
        "web_fetch" | "WebFetch" => ("Web fetch", &["url"], false),
        "taste_query" => ("Taste query", &["query"], true),
        "taste_record" => ("Taste record", &["label"], false),
        "ui_tree" => ("Read UI tree", &[], false),
        "ui_action" => ("UI", &["action"], false),
        "ui_screenshot" => ("Screenshot", &[], false),
        "skill" => ("Skill", &["name"], false),
        "doctor" => ("Doctor", &[], false),
        other => return one_line(other),
    };
    let value = one_line(field(input, keys));
    match (value.is_empty(), quoted) {
        (true, _) => verb.to_owned(),
        (false, true) => format!("{verb} \"{value}\""),
        (false, false) => format!("{verb} {value}"),
    }
}

/// The coloured diff shown under a successful edit.
fn edit_preview(name: &str, input: &Value, columns: usize, style: Style) -> Vec<String> {
    let lines = match name {
        "edit" | "Edit" => line_diff(
            field(input, &["oldString", "old_string"]),
            field(input, &["newString", "new_string"]),
        ),
        "write_file" | "Write" => line_diff("", field(input, &["content"])),
        "apply_patch" => field(input, &["unified_diff"])
            .lines()
            .filter(|line| !line.starts_with("---") && !line.starts_with("+++"))
            .map(str::to_owned)
            .collect(),
        _ => return Vec::new(),
    };
    let hidden = lines.len().saturating_sub(DIFF_LINES);
    let mut out: Vec<String> = lines
        .iter()
        .take(DIFF_LINES)
        .map(|line| {
            let line = ui::truncate(&sanitize(line), columns.saturating_sub(4));
            format!("    {}", highlight(&line, "diff", style))
        })
        .collect();
    if hidden > 0 {
        out.push(style.paint(ui::DIM, &format!("    … {hidden} more lines")));
    }
    out
}

/// A line diff with a little context, each line prefixed `+`, `-` or a space.
pub fn line_diff(old: &str, new: &str) -> Vec<String> {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let mut all: Vec<(char, &str)> = Vec::new();
    if old.len() > DIFF_LCS_LIMIT || new.len() > DIFF_LCS_LIMIT {
        all.extend(old.iter().map(|line| ('-', *line)));
        all.extend(new.iter().map(|line| ('+', *line)));
    } else {
        let mut common = vec![vec![0u16; new.len() + 1]; old.len() + 1];
        for i in (0..old.len()).rev() {
            for j in (0..new.len()).rev() {
                common[i][j] = if old[i] == new[j] {
                    common[i + 1][j + 1] + 1
                } else {
                    common[i + 1][j].max(common[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < old.len() || j < new.len() {
            if i < old.len() && j < new.len() && old[i] == new[j] {
                all.push((' ', old[i]));
                i += 1;
                j += 1;
            } else if i < old.len() && (j == new.len() || common[i + 1][j] >= common[i][j + 1]) {
                all.push(('-', old[i]));
                i += 1;
            } else {
                all.push(('+', new[j]));
                j += 1;
            }
        }
    }
    let near = |index: usize| {
        let from = index.saturating_sub(DIFF_CONTEXT);
        let to = (index + DIFF_CONTEXT + 1).min(all.len());
        all[from..to].iter().any(|(mark, _)| *mark != ' ')
    };
    all.iter()
        .enumerate()
        .filter(|(index, _)| near(*index))
        .map(|(_, (mark, line))| format!("{mark}{line}"))
        .collect()
}

pub fn todo_lines(items: &[TodoItem], style: Style) -> Vec<String> {
    items
        .iter()
        .map(|item| {
            let text = one_line(&item.text);
            match item.status {
                TodoStatus::Done => style.paint(ui::DIM, &format!("  ☑ {text}")),
                TodoStatus::InProgress => style.paint(ui::BOLD, &format!("  ◐ {text}")),
                TodoStatus::Pending => format!("  ☐ {text}"),
                TodoStatus::Blocked => style.paint(ui::YELLOW, &format!("  ✗ {text} (blocked)")),
            }
        })
        .collect()
}

pub fn percent(usage: &ContextUsage) -> u64 {
    (usage.used_tokens * 100 + usage.context_window / 2)
        .checked_div(usage.context_window)
        .unwrap_or(0)
}

const CATEGORIES: [(&str, &str, &str); 6] = [
    ("messages", "Messages", ui::MAGENTA),
    ("mcp_tools", "MCP tools", ui::CYAN),
    ("system_tools", "System tools", ui::BLUE),
    ("system_prompt", "System prompt", ui::YELLOW),
    ("skills", "Skills", ui::GREEN),
    ("mcp_instructions", "MCP server instructions", ui::RED),
];

/// The `/context` panel: headline, threshold, bar and one row per category.
pub fn context_panel(usage: &ContextUsage, columns: usize, style: Style) -> Vec<String> {
    let window = usage.context_window.max(1);
    // `free_tokens` still includes the room auto-compaction keeps to itself.
    let buffer = if usage.auto_compact {
        usage.buffer_tokens.min(usage.free_tokens)
    } else {
        0
    };
    let free = usage.free_tokens - buffer;
    let approx = if usage.estimated { " (estimated)" } else { "" };
    let mut lines = vec![format!(
        "{}  {}{approx}",
        style.paint(ui::BOLD, "Context"),
        format_args!(
            "{}% used, {} / {}",
            percent(usage),
            tokens(usage.used_tokens),
            tokens(usage.context_window)
        )
    )];
    lines.push(if usage.auto_compact {
        format!("Auto-compact at {}", tokens(usage.auto_compact_at))
    } else {
        "Auto-compact is off".to_owned()
    });
    let count = |key: &str| {
        usage
            .categories
            .iter()
            .find(|category| category.key == key)
            .map_or(0, |category| category.tokens)
    };
    let bar_width = columns.saturating_sub(2).min(60);
    let cells = |value: u64| {
        let scaled =
            (u128::from(value) * bar_width as u128 + u128::from(window) / 2) / u128::from(window);
        usize::try_from(scaled).unwrap_or(bar_width)
    };
    let mut bar = String::new();
    let mut used_cells = 0;
    for (key, _, color) in CATEGORIES {
        let size = cells(count(key)).min(bar_width - used_cells);
        used_cells += size;
        bar.push_str(&style.paint(color, &"█".repeat(size)));
    }
    let buffer_cells = cells(buffer).min(bar_width - used_cells);
    bar.push_str(&"░".repeat(bar_width - used_cells - buffer_cells));
    bar.push_str(&style.paint(ui::DIM, &"▒".repeat(buffer_cells)));
    lines.push(bar);
    let row = |mark: String, label: &str, value: u64| {
        format!(
            "{mark} {label:<24} {:>8} {:>5.1}%",
            tokens(value),
            value as f64 * 100.0 / window as f64
        )
    };
    for (key, label, color) in CATEGORIES {
        lines.push(row(style.paint(color, "█"), label, count(key)));
    }
    lines.push(row(style.paint(ui::DIM, "▒"), "Autocompact buffer", buffer));
    lines.push(row("░".to_owned(), "Free space", free));
    lines
}

#[cfg(test)]
mod tests {
    use ocode_core::{ContextCategory, TaskId};
    use serde_json::json;

    use super::*;

    fn id() -> TaskId {
        TaskId::new("t")
    }

    fn view(fancy: bool) -> TurnView {
        TurnView::new(Style::default(), fancy, 60)
    }

    fn delta(text: &str) -> Event {
        Event::AgentDelta {
            task_id: id(),
            text: text.into(),
        }
    }

    #[test]
    fn thinking_streams_live_then_collapses() {
        let mut view = view(true);
        view.handle(&Event::ThinkingDelta {
            task_id: id(),
            text: "weighing options".into(),
        });
        let live = view.live(0, Duration::from_secs(1), 20).join("\n");
        assert!(live.contains("weighing options"), "{live}");
        let done = view.handle(&Event::ThinkingDone {
            task_id: id(),
            duration_ms: 4000,
        });
        assert_eq!(done, "✻ Thought for 4.0s\n");
        let live = view.live(0, Duration::from_secs(5), 20).join("\n");
        assert!(!live.contains("weighing"), "{live}");
    }

    #[test]
    fn partial_lines_stay_live_until_their_newline() {
        let mut view = view(true);
        assert_eq!(view.handle(&delta("**hel")), "");
        assert!(view.live(0, Duration::ZERO, 5)[0].contains("**hel"));
        assert_eq!(view.handle(&delta("lo**\nrest")), "hello\n");
    }

    #[test]
    fn tool_lines_show_status_output_tail_and_diff() {
        let mut view = view(true);
        view.handle(&Event::ToolCall {
            task_id: id(),
            call_id: "c".into(),
            name: "edit".into(),
            input: json!({"path": "a.rs\x1b[2J", "oldString": "a\nb", "newString": "a\nc"}),
        });
        for number in 0..9 {
            view.handle(&Event::ToolOutput {
                task_id: id(),
                call_id: "c".into(),
                chunk: format!("line {number}\n"),
            });
        }
        let live = view.live(0, Duration::ZERO, 20).join("\n");
        assert!(
            live.contains("line 8") && !live.contains("line 3"),
            "{live}"
        );
        let done = view.handle(&Event::ToolResult {
            task_id: id(),
            call_id: "c".into(),
            content: "edited".into(),
            is_error: false,
        });
        assert!(done.starts_with("✓ Edit a.rs[2J  0.0s\n"), "{done:?}");
        assert!(done.contains("    -b\n    +c\n"), "{done:?}");
    }

    #[test]
    fn plain_mode_passes_text_through_with_short_tool_lines() {
        let mut view = view(false);
        assert_eq!(view.handle(&delta("see\x1b[31m")), "see[31m");
        let call = view.handle(&Event::ToolCall {
            task_id: id(),
            call_id: "c".into(),
            name: "shell".into(),
            input: json!({"cmd": "a".repeat(500)}),
        });
        assert!(call.starts_with("\n⊹ Run aaa"), "{call:?}");
        assert!(
            call.ends_with("…\n") && ui::width(call.trim()) == 90,
            "{call:?}"
        );
    }

    #[test]
    fn diff_keeps_only_context_around_changes() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8";
        let new = "1\n2\n3\n4\n5\n6\n7\nnine";
        assert_eq!(line_diff(old, new), [" 6", " 7", "-8", "+nine"]);
    }

    #[test]
    fn context_panel_lists_every_row_and_fits_narrow_screens() {
        let usage = ContextUsage {
            context_window: 1_000_000,
            used_tokens: 104_500,
            free_tokens: 895_500,
            auto_compact: true,
            auto_compact_at: 780_000,
            buffer_tokens: 220_000,
            estimated: false,
            categories: vec![ContextCategory {
                key: "messages".into(),
                label: "Messages".into(),
                tokens: 104_500,
            }],
        };
        let panel = context_panel(&usage, 30, Style::default());
        assert_eq!(panel[0], "Context  10% used, 104.5K / 1M");
        assert_eq!(panel[1], "Auto-compact at 780K");
        assert_eq!(ui::width(&panel[2]), 28);
        let text = panel.join("\n");
        for label in [
            "Messages",
            "MCP tools",
            "System tools",
            "System prompt",
            "Skills",
            "MCP server instructions",
            "Autocompact buffer",
            "Free space",
        ] {
            assert!(text.contains(label), "{label}");
        }
        assert!(text.contains("675.5K"), "{text}");
    }
}
