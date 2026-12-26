//! The prompt: reedline with history, multi-line input and completion of commands and `@files`.
//!
//! reedline was picked over rustyline for native multi-line editing, completion menus, and host
//! commands that keep the buffer, which Shift-Tab mode cycling needs.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use reedline::{
    ColumnarMenu, Completer, CompletionResult, EditCommand, Emacs, FileBackedHistory, KeyCode,
    KeyModifiers, MenuBuilder, Prompt, PromptEditMode, PromptHistorySearch, Reedline,
    ReedlineEvent, ReedlineMenu, Span, Suggestion, ValidationResult, Validator,
    default_emacs_keybindings,
};

use crate::commands::COMMANDS;

pub const CYCLE_MODE: &str = "cycle-mode";
const MAX_FILES: usize = 20_000;
const MAX_SUGGESTIONS: usize = 100;

pub struct ChatCompleter {
    root: PathBuf,
}

impl ChatCompleter {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Ignored files stay out, as they do for search.
    fn files(&self, needle: &str) -> Vec<String> {
        let needle = needle.to_lowercase();
        let mut found: Vec<String> = ignore::WalkBuilder::new(&self.root)
            .hidden(false)
            .filter_entry(|entry| entry.file_name() != ".git")
            .build()
            .flatten()
            .take(MAX_FILES)
            .filter_map(|entry| {
                let relative = entry.path().strip_prefix(&self.root).ok()?;
                let mut name = relative.to_str()?.to_owned();
                if name.is_empty() || name.chars().any(char::is_control) {
                    return None;
                }
                if entry.file_type().is_some_and(|kind| kind.is_dir()) {
                    name.push('/');
                }
                name.to_lowercase().contains(&needle).then_some(name)
            })
            .collect();
        found.sort_by_key(|name| {
            (
                !name.to_lowercase().starts_with(&needle),
                name.len(),
                name.clone(),
            )
        });
        found.truncate(MAX_SUGGESTIONS);
        found
    }

    pub fn suggestions(&self, line: &str, pos: usize) -> Vec<Suggestion> {
        let head = line.get(..pos).unwrap_or(line);
        let suggestion = |value: String, description, start, append| Suggestion {
            value,
            description,
            span: Span::new(start, pos),
            append_whitespace: append,
            ..Suggestion::default()
        };
        if let Some(typed) = head.strip_prefix('/')
            && !typed.contains(char::is_whitespace)
        {
            return COMMANDS
                .iter()
                .filter(|spec| spec.name.starts_with(typed))
                .map(|spec| {
                    let help = Some(spec.help.to_owned());
                    suggestion(format!("/{}", spec.name), help, 0, true)
                })
                .collect();
        }
        let start = head.rfind(char::is_whitespace).map_or(0, |index| {
            index + head[index..].chars().next().map_or(1, char::len_utf8)
        });
        let Some(needle) = head[start..].strip_prefix('@') else {
            return Vec::new();
        };
        self.files(needle)
            .into_iter()
            .map(|name| {
                let directory = name.ends_with('/');
                suggestion(format!("@{name}"), None, start, !directory)
            })
            .collect()
    }
}

impl Completer for ChatCompleter {
    fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
        CompletionResult::fresh(self.suggestions(line, pos))
    }
}

/// A trailing backslash or an open code fence means the input goes on.
pub fn incomplete(input: &str) -> bool {
    let fences = input
        .lines()
        .filter(|line| line.trim_start().starts_with("```"))
        .count();
    let slashes = input.chars().rev().take_while(|ch| *ch == '\\').count();
    fences % 2 == 1 || slashes % 2 == 1
}

/// Removes the continuation backslashes from submitted input.
pub fn join_continuations(input: &str) -> String {
    input.replace("\\\n", "\n")
}

struct Continuation;

impl Validator for Continuation {
    fn validate(&self, line: &str) -> ValidationResult {
        if incomplete(line) {
            ValidationResult::Incomplete
        } else {
            ValidationResult::Complete
        }
    }
}

pub struct ChatPrompt {
    pub status: String,
}

impl Prompt for ChatPrompt {
    fn render_prompt_left(&self) -> Cow<'_, str> {
        Cow::Owned(format!("{}\n", self.status))
    }

    fn render_prompt_right(&self) -> Cow<'_, str> {
        Cow::Borrowed("")
    }

    fn render_prompt_indicator(&self, _mode: PromptEditMode) -> Cow<'_, str> {
        Cow::Borrowed("› ")
    }

    fn render_prompt_multiline_indicator(&self) -> Cow<'_, str> {
        Cow::Borrowed("  ")
    }

    fn render_prompt_history_search_indicator(
        &self,
        history_search: PromptHistorySearch,
    ) -> Cow<'_, str> {
        Cow::Owned(format!("(search: {}) ", history_search.term))
    }
}

fn history(path: &Path) -> Option<FileBackedHistory> {
    std::fs::create_dir_all(path.parent()?).ok()?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).ok()?;
    FileBackedHistory::with_file(2000, path.to_path_buf()).ok()
}

pub fn build(root: &Path, history_path: &Path, color: bool) -> Reedline {
    let mut keys = default_emacs_keybindings();
    keys.add_binding(
        KeyModifiers::NONE,
        KeyCode::Tab,
        ReedlineEvent::UntilFound(vec![
            ReedlineEvent::Menu("completion".to_owned()),
            ReedlineEvent::MenuNext,
        ]),
    );
    for modifiers in [KeyModifiers::SHIFT, KeyModifiers::NONE] {
        keys.add_binding(
            modifiers,
            KeyCode::BackTab,
            ReedlineEvent::ExecuteHostCommand(CYCLE_MODE.to_owned()),
        );
    }
    let newline = || ReedlineEvent::Edit(vec![EditCommand::InsertNewline]);
    keys.add_binding(KeyModifiers::ALT, KeyCode::Enter, newline());
    keys.add_binding(KeyModifiers::SHIFT, KeyCode::Enter, newline());
    keys.add_binding(KeyModifiers::CONTROL, KeyCode::Char('j'), newline());
    let menu = ColumnarMenu::default()
        .with_name("completion")
        .with_columns(1);
    let editor = Reedline::create()
        .with_completer(Box::new(ChatCompleter::new(root.to_path_buf())))
        .with_menu(ReedlineMenu::EngineCompleter(Box::new(menu)))
        .with_validator(Box::new(Continuation))
        .with_edit_mode(Box::new(Emacs::new(keys)))
        .with_ansi_colors(color)
        .use_bracketed_paste(true);
    match history(history_path) {
        Some(history) => editor.with_history(Box::new(history)),
        None => editor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(completer: &ChatCompleter, line: &str) -> Vec<String> {
        completer
            .suggestions(line, line.len())
            .into_iter()
            .map(|suggestion| suggestion.value)
            .collect()
    }

    #[test]
    fn completes_commands_and_files_but_not_ignored_ones() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "").unwrap();
        std::fs::write(dir.path().join("secret.log"), "").unwrap();
        std::fs::write(dir.path().join(".ignore"), "*.log\n").unwrap();
        let completer = ChatCompleter::new(dir.path().to_path_buf());
        assert_eq!(values(&completer, "/co"), ["/compact", "/context"]);
        assert_eq!(values(&completer, "look at @main"), ["@src/main.rs"]);
        assert!(values(&completer, "@secret").is_empty());
        assert!(values(&completer, "@git/").is_empty());
        assert!(values(&completer, "plain words").is_empty());
        let span = completer.suggestions("é @sr", "é @sr".len())[0].span;
        assert_eq!((span.start, span.end), (3, 6));
    }

    #[test]
    fn continuation_lines() {
        assert!(incomplete("first \\"));
        assert!(!incomplete("a literal \\\\"));
        assert!(incomplete("```rust\nfn a() {}"));
        assert!(!incomplete("```\nx\n```"));
        assert_eq!(join_continuations("a \\\nb"), "a \nb");
    }
}
