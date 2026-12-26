//! Terminal primitives: untrusted text cleanup, styling, widths and the redrawable live region.

use std::io::Write;

use unicode_width::UnicodeWidthChar;

/// Makes model and tool text safe to print: no escape sequences, no other control characters
/// and no bidirectional overrides that could make a command read differently than it runs.
pub fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\n' => out.push('\n'),
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\t' => out.push_str("    "),
            '\u{200e}'
            | '\u{200f}'
            | '\u{061c}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => {}
            ch if ch.is_control() => {}
            ch => out.push(ch),
        }
    }
    out
}

/// [`sanitize`] folded onto one line.
pub fn one_line(text: &str) -> String {
    sanitize(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Style {
    pub color: bool,
}

pub const BOLD: &str = "1";
pub const DIM: &str = "2";
pub const ITALIC: &str = "3";
pub const UNDERLINE: &str = "4";
pub const RED: &str = "31";
pub const GREEN: &str = "32";
pub const YELLOW: &str = "33";
pub const BLUE: &str = "34";
pub const MAGENTA: &str = "35";
pub const CYAN: &str = "36";

impl Style {
    /// Colour only on a terminal, and never when `NO_COLOR` is set.
    pub fn detect(is_terminal: bool) -> Self {
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        let dumb = std::env::var_os("TERM").is_some_and(|value| value == "dumb");
        Self {
            color: is_terminal && !no_color && !dumb,
        }
    }

    pub fn paint(self, code: &str, text: &str) -> String {
        if self.color && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }
}

/// Columns a string occupies; SGR sequences added by [`Style`] count as zero.
pub fn width(text: &str) -> usize {
    let mut total = 0;
    let mut in_escape = false;
    for ch in text.chars() {
        if in_escape {
            in_escape = ch != 'm';
        } else if ch == '\x1b' {
            in_escape = true;
        } else {
            total += ch.width().unwrap_or(0);
        }
    }
    total
}

/// Cuts to at most `max` columns, marking the cut with `…`.
pub fn truncate(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    let mut in_escape = false;
    let mut styled = false;
    for ch in text.chars() {
        if in_escape {
            in_escape = ch != 'm';
            out.push(ch);
            continue;
        }
        if ch == '\x1b' {
            in_escape = true;
            styled = true;
            out.push(ch);
            continue;
        }
        let next = ch.width().unwrap_or(0);
        if used + next + 1 > max {
            break;
        }
        used += next;
        out.push(ch);
    }
    if max > 0 {
        out.push('…');
    }
    if styled {
        out.push_str("\x1b[0m");
    }
    out
}

/// Word wraps to `max` columns, splitting words that are longer than a line.
pub fn wrap(text: &str, max: usize) -> Vec<String> {
    let max = max.max(2);
    if width(text) <= max {
        return vec![text.to_owned()];
    }
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in text.split_inclusive(' ') {
        let size = width(word.trim_end());
        if used > 0 && used + size > max {
            lines.push(line.trim_end().to_owned());
            line = String::new();
            used = 0;
        }
        if size <= max {
            line.push_str(word);
            used += width(word);
            continue;
        }
        let mut in_escape = false;
        for ch in word.chars() {
            let size = if in_escape || ch == '\x1b' {
                in_escape = ch != 'm';
                0
            } else {
                ch.width().unwrap_or(0)
            };
            if used + size > max {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            line.push(ch);
            used += size;
        }
    }
    if !line.trim_end().is_empty() {
        lines.push(line.trim_end().to_owned());
    }
    lines
}

/// `(columns, rows)` of the terminal, or 80x24 when there is none.
pub fn terminal_size() -> (usize, usize) {
    match crossterm::terminal::size() {
        Ok((columns, rows)) if columns > 0 && rows > 0 => {
            (usize::from(columns).max(20), usize::from(rows).max(5))
        }
        _ => (80, 24),
    }
}

/// Standard output with a few rows at the bottom that are redrawn in place.
pub struct Screen {
    out: Box<dyn Write + Send>,
    live_rows: usize,
    /// Raw mode turns output processing off, so newlines need their carriage return.
    pub raw: bool,
}

impl Screen {
    pub fn stdout() -> Self {
        Self::new(Box::new(std::io::stdout()))
    }

    pub fn new(out: Box<dyn Write + Send>) -> Self {
        Self {
            out,
            live_rows: 0,
            raw: false,
        }
    }

    pub fn clear_live(&mut self) {
        if self.live_rows > 0 {
            let _ = self.out.write_all(b"\r");
            if self.live_rows > 1 {
                let _ = write!(self.out, "\x1b[{}A", self.live_rows - 1);
            }
            let _ = self.out.write_all(b"\x1b[J");
            self.live_rows = 0;
        }
    }

    /// Writes permanent output above the live region.
    pub fn print(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.clear_live();
        if self.raw {
            let _ = self.out.write_all(text.replace('\n', "\r\n").as_bytes());
        } else {
            let _ = self.out.write_all(text.as_bytes());
        }
        let _ = self.out.flush();
    }

    pub fn line(&mut self, text: &str) {
        self.print(&format!("{text}\n"));
    }

    /// Replaces the live region. Each entry takes exactly one row.
    pub fn set_live(&mut self, lines: &[String], columns: usize) {
        self.clear_live();
        for (index, line) in lines.iter().enumerate() {
            if index > 0 {
                let _ = self.out.write_all(b"\r\n");
            }
            let _ = self
                .out
                .write_all(truncate(line, columns.saturating_sub(1)).as_bytes());
        }
        self.live_rows = lines.len();
        let _ = self.out.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_drops_escapes_controls_and_bidi_overrides() {
        let hostile = "a\x1b]52;c;ZXZpbA==\x07b\x1b[2Jc\u{9b}31md\u{202e}e\r\nf\rg\th";
        assert_eq!(sanitize(hostile), "a]52;c;ZXZpbA==b[2Jc31mde\nf\ng    h");
    }

    #[test]
    fn widths_count_wide_characters_and_ignore_styles() {
        let style = Style { color: true };
        assert_eq!(width(&style.paint(RED, "ab日本")), 6);
        assert_eq!(width(&truncate("日本語テキスト", 6)), 5);
        assert!(truncate(&style.paint(RED, "abcdef"), 4).ends_with("…\x1b[0m"));
        assert_eq!(wrap("alpha beta gamma", 11), ["alpha beta", "gamma"]);
        assert!(wrap(&"x".repeat(25), 10).iter().all(|l| width(l) <= 10));
    }

    #[test]
    fn no_style_without_colour() {
        assert_eq!(Style { color: false }.paint(RED, "x"), "x");
    }
}
