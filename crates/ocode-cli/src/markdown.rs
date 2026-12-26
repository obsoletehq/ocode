//! Line-at-a-time Markdown rendering for streamed model output.

use crate::ui::{self, Style};

/// Renders complete lines as they arrive; tables are held back until their last row.
#[derive(Debug, Default)]
pub struct Markdown {
    fence: Option<(String, String)>,
    table: Vec<String>,
}

impl Markdown {
    /// Renders one sanitized source line into zero or more screen lines.
    pub fn line(&mut self, line: &str, columns: usize, style: Style) -> Vec<String> {
        let trimmed = line.trim_start();
        if let Some((marker, language)) = &self.fence {
            if trimmed.starts_with(marker.as_str())
                && trimmed.trim_end_matches(&marker[..1]).is_empty()
            {
                self.fence = None;
                return vec![style.paint(ui::DIM, "  ╰─")];
            }
            return vec![format!("  {}", highlight(line, language, style))];
        }
        if trimmed.starts_with('|') {
            self.table.push(trimmed.trim_end().to_owned());
            return Vec::new();
        }
        let mut out = self.flush(columns, style);
        if let Some(marker) = ["```", "~~~"]
            .into_iter()
            .find(|marker| trimmed.starts_with(marker))
        {
            let language = trimmed.trim_start_matches(&marker[..1]).trim().to_owned();
            out.push(style.paint(ui::DIM, &format!("  ╭─ {language}")));
            self.fence = Some((marker.to_owned(), language));
            return out;
        }
        let indent = &line[..line.len() - trimmed.len()];
        let hashes = trimmed.chars().take_while(|ch| *ch == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            let title = trimmed[hashes..].trim();
            out.extend(
                ui::wrap(title, columns)
                    .iter()
                    .map(|part| style.paint("1;36", part)),
            );
        } else if matches!(trimmed.trim_end(), "---" | "***" | "___") {
            out.push(style.paint(ui::DIM, &"─".repeat(columns.min(40))));
        } else if let Some(quote) = trimmed.strip_prefix('>') {
            out.extend(
                ui::wrap(quote.trim_start(), columns.saturating_sub(2))
                    .iter()
                    .map(|part| style.paint(ui::DIM, &format!("│ {part}"))),
            );
        } else if let Some(item) = ["- ", "* ", "+ "]
            .into_iter()
            .find_map(|bullet| trimmed.strip_prefix(bullet))
        {
            push_hanging(&mut out, &format!("{indent}• "), item, columns, style);
        } else {
            let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
            match trimmed[digits..].strip_prefix(". ") {
                Some(item) if digits > 0 => {
                    let marker = format!("{indent}{}. ", &trimmed[..digits]);
                    push_hanging(&mut out, &marker, item, columns, style);
                }
                _ => out.extend(ui::wrap(&inline(line, style), columns)),
            }
        }
        out
    }

    /// Emits whatever is still held back.
    pub fn flush(&mut self, columns: usize, style: Style) -> Vec<String> {
        if self.table.is_empty() {
            return Vec::new();
        }
        render_table(std::mem::take(&mut self.table), columns, style)
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

fn push_hanging(out: &mut Vec<String>, marker: &str, item: &str, columns: usize, style: Style) {
    let indent = ui::width(marker);
    let parts = ui::wrap(&inline(item, style), columns.saturating_sub(indent).max(10));
    for (index, part) in parts.iter().enumerate() {
        if index == 0 {
            out.push(format!("{marker}{part}"));
        } else {
            out.push(format!("{}{part}", " ".repeat(indent)));
        }
    }
}

fn render_table(rows: Vec<String>, columns: usize, style: Style) -> Vec<String> {
    let cells: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            row.trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_owned())
                .collect()
        })
        .collect();
    let is_rule = |row: &[String]| {
        row.iter()
            .all(|cell| !cell.is_empty() && cell.chars().all(|ch| matches!(ch, '-' | ':')))
    };
    let count = cells.iter().map(Vec::len).max().unwrap_or(0);
    let mut widths = vec![0; count];
    for row in cells.iter().filter(|row| !is_rule(row)) {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(ui::width(&inline(cell, Style::default())));
        }
    }
    cells
        .iter()
        .map(|row| {
            let line = if is_rule(row) {
                widths
                    .iter()
                    .map(|size| "─".repeat(*size))
                    .collect::<Vec<_>>()
                    .join("─┼─")
            } else {
                widths
                    .iter()
                    .enumerate()
                    .map(|(index, size)| {
                        let cell = inline(row.get(index).map_or("", String::as_str), style);
                        let pad = size.saturating_sub(ui::width(&cell));
                        format!("{cell}{}", " ".repeat(pad))
                    })
                    .collect::<Vec<_>>()
                    .join(" │ ")
            };
            ui::truncate(&line, columns)
        })
        .collect()
}

/// `code`, **bold**, *italic* and links. Unmatched markers stay as they are.
fn inline(text: &str, style: Style) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(['`', '*', '[']) {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let taken = if let Some((code, used)) = between(tail, "`", "`") {
            out.push_str(&style.paint(ui::CYAN, code));
            used
        } else if let Some((bold, used)) = between(tail, "**", "**") {
            out.push_str(&style.paint(ui::BOLD, bold));
            used
        } else if let Some((italic, used)) = between(tail, "*", "*")
            .filter(|(inner, _)| !inner.starts_with(' ') && !inner.ends_with(' '))
        {
            out.push_str(&style.paint(ui::ITALIC, italic));
            used
        } else if let Some((label, url, used)) = link(tail) {
            out.push_str(&style.paint(ui::UNDERLINE, label));
            if url != label {
                out.push_str(&style.paint(ui::DIM, &format!(" ({url})")));
            }
            used
        } else {
            out.push_str(&tail[..1]);
            1
        };
        rest = &tail[taken..];
    }
    out.push_str(rest);
    out
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<(&'a str, usize)> {
    let body = text.strip_prefix(open)?;
    let end = body.find(close)?;
    (end > 0).then(|| (&body[..end], open.len() + end + close.len()))
}

fn link(text: &str) -> Option<(&str, &str, usize)> {
    let (label, used) = between(text, "[", "]")?;
    let (url, more) = between(&text[used..], "(", ")")?;
    Some((label, url, used + more))
}

const KEYWORDS: &[&str] = &[
    "as",
    "async",
    "await",
    "bool",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "def",
    "default",
    "defer",
    "do",
    "done",
    "elif",
    "else",
    "enum",
    "esac",
    "except",
    "export",
    "extends",
    "false",
    "False",
    "fi",
    "final",
    "finally",
    "fn",
    "for",
    "from",
    "func",
    "function",
    "go",
    "if",
    "impl",
    "import",
    "in",
    "interface",
    "let",
    "loop",
    "match",
    "mod",
    "mut",
    "new",
    "nil",
    "None",
    "not",
    "null",
    "or",
    "and",
    "package",
    "pass",
    "private",
    "pub",
    "public",
    "return",
    "self",
    "static",
    "struct",
    "super",
    "switch",
    "then",
    "this",
    "throw",
    "trait",
    "true",
    "True",
    "try",
    "type",
    "use",
    "var",
    "void",
    "where",
    "while",
    "with",
    "yield",
    "SELECT",
    "FROM",
    "WHERE",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "TABLE",
];

/// A small lexer colouring comments, strings, numbers and keywords. It is deliberately not a
/// parser: a full grammar engine would outweigh the rest of the binary.
pub fn highlight(line: &str, language: &str, style: Style) -> String {
    if !style.color {
        return line.to_owned();
    }
    let language = language.to_ascii_lowercase();
    if language == "diff" || language == "patch" {
        return match line.chars().next() {
            Some('+') => style.paint(ui::GREEN, line),
            Some('-') => style.paint(ui::RED, line),
            Some('@') => style.paint(ui::CYAN, line),
            _ => line.to_owned(),
        };
    }
    let comment = match language.as_str() {
        "py" | "python" | "sh" | "bash" | "zsh" | "shell" | "toml" | "yaml" | "yml" | "ruby"
        | "rb" | "make" | "dockerfile" => "#",
        "sql" | "lua" | "haskell" => "--",
        _ => "//",
    };
    let mut out = String::new();
    let mut index = 0;
    while index < line.len() {
        let rest = &line[index..];
        let Some(ch) = rest.chars().next() else { break };
        if rest.starts_with(comment) {
            out.push_str(&style.paint(ui::DIM, rest));
            break;
        }
        let end = if ch == '"' || ch == '`' || (ch == '\'' && closes_quote(rest, language.as_str()))
        {
            let end = string_end(rest, ch);
            out.push_str(&style.paint(ui::GREEN, &rest[..end]));
            end
        } else if ch.is_ascii_digit() {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
                .unwrap_or(rest.len());
            out.push_str(&style.paint(ui::YELLOW, &rest[..end]));
            end
        } else if ch.is_alphabetic() || ch == '_' {
            let end = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            let word = &rest[..end];
            if KEYWORDS.contains(&word) {
                out.push_str(&style.paint(ui::MAGENTA, word));
            } else {
                out.push_str(word);
            }
            end
        } else {
            out.push(ch);
            ch.len_utf8()
        };
        index += end;
    }
    out
}

/// Rust lifetimes start with a quote that never closes.
fn closes_quote(rest: &str, language: &str) -> bool {
    if !matches!(language, "rust" | "rs") {
        return true;
    }
    let mut chars = rest.chars().skip(1);
    matches!(
        (chars.next(), chars.next()),
        (Some('\\'), _) | (Some(_), Some('\''))
    )
}

fn string_end(rest: &str, quote: char) -> usize {
    let mut escaped = false;
    for (index, ch) in rest.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == quote {
            return index + ch.len_utf8();
        }
    }
    rest.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[&str]) -> Vec<String> {
        let mut markdown = Markdown::default();
        let mut out: Vec<String> = lines
            .iter()
            .flat_map(|line| markdown.line(line, 40, Style::default()))
            .collect();
        out.extend(markdown.flush(40, Style::default()));
        out
    }

    #[test]
    fn blocks_and_inline_marks_are_rendered() {
        assert_eq!(
            plain(&["# Title", "- **bold** and `code`", "see [docs](http://x)"]),
            ["Title", "• bold and code", "see docs (http://x)"]
        );
        assert_eq!(
            plain(&["a * b * c", "open `tick"]),
            ["a * b * c", "open `tick"]
        );
    }

    #[test]
    fn code_blocks_are_not_reinterpreted() {
        assert_eq!(
            plain(&["```rust", "let a = **b; // # no", "```"]),
            ["  ╭─ rust", "  let a = **b; // # no", "  ╰─"]
        );
    }

    #[test]
    fn tables_are_aligned_once_complete() {
        assert_eq!(
            plain(&["|a|long|", "|---|---|", "|wide cell|b|", "after"]),
            [
                "a         │ long",
                "──────────┼─────",
                "wide cell │ b   ",
                "after"
            ]
        );
    }

    #[test]
    fn highlighting_colours_without_changing_the_text() {
        let style = Style { color: true };
        let source = "fn f<'a>(x: &'a str) -> u8 { \"s\\\"\"; 42 } // done";
        let painted = highlight(source, "rust", style);
        assert!(painted.contains("\x1b[35mfn\x1b[0m"));
        assert!(painted.contains("\x1b[32m\"s\\\"\"\x1b[0m"));
        assert!(painted.contains("\x1b[2m// done\x1b[0m"));
        let mut stripped = painted;
        for code in ["0", "2", "32", "33", "35"] {
            stripped = stripped.replace(&format!("\x1b[{code}m"), "");
        }
        assert_eq!(stripped, source);
    }
}
