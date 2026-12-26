//! A conservative reader for shell command lines: it finds every simple command that could run.
//!
//! It is not a shell. Anything it cannot follow sets [`Script::uncertain`].

const MAX_PARSE_DEPTH: usize = 8;
const MAX_BRACE_WORDS: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Word {
    pub text: String,
    /// Holds a variable or substitution, so the value is only known at run time.
    pub dynamic: bool,
    /// Holds an unquoted glob character.
    pub glob: bool,
    pub braces: bool,
}

impl Word {
    pub fn literal(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Redirect {
    pub op: &'static str,
    pub target: Word,
}

impl Redirect {
    pub fn writes(&self) -> bool {
        self.op.contains('>')
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Simple {
    pub assigns: Vec<(String, Word)>,
    pub words: Vec<Word>,
    pub redirects: Vec<Redirect>,
    /// Text of a here-document or here-string fed to the command.
    pub stdin: Option<String>,
}

impl Simple {
    fn is_empty(&self) -> bool {
        self.assigns.is_empty()
            && self.words.is_empty()
            && self.redirects.is_empty()
            && self.stdin.is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Script {
    pub commands: Vec<Simple>,
    pub uncertain: bool,
    pub too_deep: bool,
}

pub(crate) fn parse(command: &str) -> Script {
    let mut script = Script::default();
    parse_into(command, 0, &mut script);
    script
}

fn parse_into(command: &str, depth: usize, script: &mut Script) {
    if depth > MAX_PARSE_DEPTH {
        script.too_deep = true;
        script.uncertain = true;
        return;
    }
    let mut parser = Parser {
        chars: command.chars().collect(),
        pos: 0,
        posix: !cfg!(windows),
        script,
    };
    parser.list(false, depth);
}

struct Heredoc {
    delimiter: String,
    literal: bool,
    strip_tabs: bool,
    command: Option<usize>,
}

enum Pending {
    Redirect(&'static str),
    HereString,
    Heredoc { strip_tabs: bool },
}

#[derive(Default)]
struct State {
    command: Simple,
    word: Option<Word>,
    quoted: bool,
    pending: Option<Pending>,
    heredocs: Vec<Heredoc>,
}

struct Parser<'a> {
    chars: Vec<char>,
    pos: usize,
    posix: bool,
    script: &'a mut Script,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek();
        if ch.is_some() {
            self.pos += 1;
        }
        ch
    }

    fn eat(&mut self, expected: char) -> bool {
        let found = self.peek() == Some(expected);
        if found {
            self.pos += 1;
        }
        found
    }

    /// Reads commands until the end of input, or the closing parenthesis when `nested`.
    fn list(&mut self, nested: bool, depth: usize) {
        if depth > MAX_PARSE_DEPTH {
            self.script.too_deep = true;
            self.script.uncertain = true;
            self.pos = self.chars.len();
            return;
        }
        let mut state = State::default();
        while let Some(ch) = self.bump() {
            match ch {
                ' ' | '\t' | '\r' => self.end_word(&mut state),
                '\n' => {
                    self.end_command(&mut state);
                    self.read_heredocs(&mut state, depth);
                }
                '#' if state.word.is_none() => {
                    while self.peek().is_some_and(|next| next != '\n') {
                        self.pos += 1;
                    }
                }
                '&' if self.peek() == Some('>') => {
                    self.pos += 1;
                    self.end_word(&mut state);
                    let op = if self.eat('>') { "&>>" } else { "&>" };
                    state.pending = Some(Pending::Redirect(op));
                }
                ';' | '&' | '|' => {
                    while matches!(self.peek(), Some(';' | '&' | '|')) {
                        self.pos += 1;
                    }
                    self.end_command(&mut state);
                }
                '(' => {
                    if state.word.is_some() || !state.command.words.is_empty() {
                        self.script.uncertain = true;
                    }
                    self.end_command(&mut state);
                    if self.peek() == Some('(') {
                        self.balanced('(', ')', depth);
                    } else {
                        self.list(true, depth + 1);
                    }
                }
                ')' => {
                    self.end_command(&mut state);
                    if nested {
                        return;
                    }
                    self.script.uncertain = true;
                }
                '<' | '>' => self.redirect(ch, &mut state, depth),
                '\'' if self.posix => {
                    let word = state.word.get_or_insert_default();
                    state.quoted = true;
                    loop {
                        match self.bump() {
                            Some('\'') => break,
                            Some(next) => word.text.push(next),
                            None => {
                                self.script.uncertain = true;
                                break;
                            }
                        }
                    }
                }
                '"' => {
                    let mut word = state.word.take().unwrap_or_default();
                    state.quoted = true;
                    self.double_quoted(&mut word, depth);
                    state.word = Some(word);
                }
                '$' => self.dollar(&mut state, depth),
                '`' => {
                    let mut word = state.word.take().unwrap_or_default();
                    self.backtick(&mut word, depth);
                    state.word = Some(word);
                }
                '\\' if self.posix => match self.bump() {
                    Some('\n') | None => {}
                    Some(next) => {
                        state.quoted = true;
                        state.word.get_or_insert_default().text.push(next);
                    }
                },
                _ => {
                    let word = state.word.get_or_insert_default();
                    word.glob |= matches!(ch, '*' | '?' | '[');
                    word.braces |= ch == '{';
                    word.dynamic |= !self.posix && ch == '%';
                    word.text.push(ch);
                }
            }
        }
        self.end_command(&mut state);
        if nested || !state.heredocs.is_empty() {
            self.script.uncertain = true;
        }
    }

    fn redirect(&mut self, ch: char, state: &mut State, depth: usize) {
        let descriptor = state.word.as_ref().is_some_and(|word| {
            !state.quoted && word.text.chars().all(|digit| digit.is_ascii_digit())
        });
        if descriptor {
            state.word = None;
        }
        self.end_word(state);
        if self.eat('(') {
            self.list(true, depth + 1);
            state.word = Some(Word {
                text: format!("{ch}(...)"),
                dynamic: true,
                ..Word::default()
            });
            return;
        }
        let pending = if ch == '<' {
            if self.eat('<') {
                if self.eat('<') {
                    Pending::HereString
                } else {
                    Pending::Heredoc {
                        strip_tabs: self.eat('-'),
                    }
                }
            } else if self.eat('>') {
                Pending::Redirect("<>")
            } else if self.eat('&') {
                self.skip_descriptor();
                return;
            } else {
                Pending::Redirect("<")
            }
        } else if self.eat('>') {
            Pending::Redirect(">>")
        } else if self.eat('|') {
            Pending::Redirect(">|")
        } else if self.eat('&') {
            if self.skip_descriptor() {
                return;
            }
            Pending::Redirect(">&")
        } else {
            Pending::Redirect(">")
        };
        state.pending = Some(pending);
    }

    fn skip_descriptor(&mut self) -> bool {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|next| next.is_ascii_digit() || next == '-')
        {
            self.pos += 1;
        }
        self.pos > start
    }

    fn end_word(&mut self, state: &mut State) {
        let Some(word) = state.word.take() else {
            return;
        };
        let quoted = std::mem::take(&mut state.quoted);
        match state.pending.take() {
            Some(Pending::Redirect(op)) => {
                state.command.redirects.push(Redirect { op, target: word })
            }
            Some(Pending::HereString) => state.command.stdin = Some(word.text),
            Some(Pending::Heredoc { strip_tabs }) => state.heredocs.push(Heredoc {
                delimiter: word.text,
                literal: quoted,
                strip_tabs,
                command: None,
            }),
            None => {
                if word.braces {
                    for text in expand_braces(&word.text) {
                        state.command.words.push(Word {
                            text,
                            ..word.clone()
                        });
                    }
                } else {
                    state.command.words.push(word);
                }
            }
        }
    }

    fn end_command(&mut self, state: &mut State) {
        self.end_word(state);
        if state.pending.take().is_some() {
            self.script.uncertain = true;
        }
        let command = std::mem::take(&mut state.command);
        let waiting = state.heredocs.iter().any(|doc| doc.command.is_none());
        if command.is_empty() && !waiting {
            return;
        }
        let index = self.script.commands.len();
        if let Some(command) = self.normalize(command) {
            self.script.commands.push(command);
            for doc in &mut state.heredocs {
                doc.command.get_or_insert(index);
            }
        }
    }

    /// Drops shell keywords and splits leading assignments off the program.
    fn normalize(&mut self, mut command: Simple) -> Option<Simple> {
        while let Some(first) = command.words.first() {
            match first.text.as_str() {
                "if" | "then" | "elif" | "else" | "while" | "until" | "do" | "!" | "{" | "}"
                | "fi" | "done" | "esac" => {
                    command.words.remove(0);
                }
                "for" | "select" => {
                    command.words.clear();
                }
                "case" | "function" | "coproc" => {
                    self.script.uncertain = true;
                    command.words.remove(0);
                }
                _ => break,
            }
        }
        while command.words.last().is_some_and(|word| word.text == "}") {
            command.words.pop();
        }
        while let Some(name) = command
            .words
            .first()
            .and_then(|word| assignment_name(&word.text))
        {
            let name = name.to_owned();
            let mut word = command.words.remove(0);
            word.text = word
                .text
                .split_once('=')
                .map(|(_, value)| value.to_owned())
                .unwrap_or_default();
            command.assigns.push((name, word));
        }
        (!command.is_empty()).then_some(command)
    }

    fn read_heredocs(&mut self, state: &mut State, depth: usize) {
        for doc in std::mem::take(&mut state.heredocs) {
            let mut body = String::new();
            let mut closed = false;
            while self.pos < self.chars.len() {
                let mut line = String::new();
                while let Some(next) = self.bump() {
                    if next == '\n' {
                        break;
                    }
                    line.push(next);
                }
                let line = if doc.strip_tabs {
                    line.trim_start_matches('\t')
                } else {
                    &line
                };
                if line == doc.delimiter {
                    closed = true;
                    break;
                }
                body.push_str(line);
                body.push('\n');
            }
            if !closed {
                self.script.uncertain = true;
            }
            if !doc.literal {
                self.substitutions_in(&body, depth);
            }
            if let Some(command) = doc
                .command
                .and_then(|index| self.script.commands.get_mut(index))
            {
                command.stdin = Some(body);
            }
        }
    }

    /// Runs only the substitutions of text the shell expands but does not execute.
    fn substitutions_in(&mut self, text: &str, depth: usize) {
        let mut parser = Parser {
            chars: text.chars().collect(),
            pos: 0,
            posix: self.posix,
            script: self.script,
        };
        while let Some(ch) = parser.bump() {
            let mut sink = Word::default();
            match ch {
                '\\' => {
                    parser.bump();
                }
                '`' => parser.backtick(&mut sink, depth),
                '$' if parser.peek() == Some('(') => {
                    parser.pos += 1;
                    parser.substitution(depth);
                }
                _ => {}
            }
        }
    }

    /// Called after `$(`.
    fn substitution(&mut self, depth: usize) {
        if self.peek() == Some('(') {
            self.balanced('(', ')', depth);
        } else {
            self.list(true, depth + 1);
        }
    }

    /// Consumes a bracketed expression that is not a command list, still running substitutions.
    fn balanced(&mut self, open: char, close: char, depth: usize) {
        let mut level = 1usize;
        let start = self.pos;
        while let Some(ch) = self.bump() {
            if ch == open {
                level += 1;
            } else if ch == close {
                level -= 1;
                if level == 0 {
                    let inner: String = self.chars[start..self.pos - 1].iter().collect();
                    self.substitutions_in(&inner, depth + 1);
                    return;
                }
            }
        }
        self.script.uncertain = true;
    }

    fn dollar(&mut self, state: &mut State, depth: usize) {
        match self.peek() {
            Some('\'') if self.posix => {
                self.pos += 1;
                state.quoted = true;
                let word = state.word.get_or_insert_default();
                self.ansi_quoted(word);
            }
            Some('"') => {}
            _ if self.ifs_follows() => self.end_word(state),
            _ => {
                let mut word = state.word.take().unwrap_or_default();
                self.expansion(&mut word, depth);
                state.word = Some(word);
            }
        }
    }

    fn ifs_follows(&mut self) -> bool {
        for name in ["{IFS}", "IFS"] {
            let found = name
                .chars()
                .enumerate()
                .all(|(offset, expected)| self.peek_at(offset) == Some(expected));
            let longer = self
                .peek_at(name.len())
                .is_some_and(|next| next.is_alphanumeric() || next == '_');
            if found && (name.ends_with('}') || !longer) {
                self.pos += name.len();
                return true;
            }
        }
        false
    }

    /// Called after `$`.
    fn expansion(&mut self, word: &mut Word, depth: usize) {
        match self.peek() {
            Some('(') => {
                self.pos += 1;
                word.dynamic = true;
                word.text.push_str("$(...)");
                self.substitution(depth);
            }
            Some('{') => {
                self.pos += 1;
                word.dynamic = true;
                let start = self.pos;
                self.balanced('{', '}', depth);
                word.text.push_str("${");
                word.text.extend(&self.chars[start..self.pos]);
            }
            Some(next) if next.is_alphanumeric() || "_@*#?$!-".contains(next) => {
                word.dynamic = true;
                word.text.push('$');
            }
            _ => word.text.push('$'),
        }
    }

    fn double_quoted(&mut self, word: &mut Word, depth: usize) {
        loop {
            match self.bump() {
                Some('"') => return,
                Some('\\') if self.posix => match self.bump() {
                    Some(next @ ('$' | '`' | '"' | '\\')) => word.text.push(next),
                    Some('\n') => {}
                    Some(next) => {
                        word.text.push('\\');
                        word.text.push(next);
                    }
                    None => break,
                },
                Some('$') => self.expansion(word, depth),
                Some('`') => self.backtick(word, depth),
                Some(next) => word.text.push(next),
                None => break,
            }
        }
        self.script.uncertain = true;
    }

    fn backtick(&mut self, word: &mut Word, depth: usize) {
        word.dynamic = true;
        word.text.push_str("$(...)");
        let mut inner = String::new();
        loop {
            match self.bump() {
                Some('`') => break,
                Some('\\') => match self.bump() {
                    Some(next @ ('`' | '\\' | '$')) => inner.push(next),
                    Some(next) => {
                        inner.push('\\');
                        inner.push(next);
                    }
                    None => {}
                },
                Some(next) => inner.push(next),
                None => {
                    self.script.uncertain = true;
                    break;
                }
            }
        }
        parse_into(&inner, depth + 1, self.script);
    }

    fn ansi_quoted(&mut self, word: &mut Word) {
        loop {
            match self.bump() {
                Some('\'') => return,
                Some('\\') => match self.bump() {
                    Some('n') => word.text.push('\n'),
                    Some('t') => word.text.push('\t'),
                    Some('x') => self.code_point(word, 16, 2),
                    Some('u') => self.code_point(word, 16, 4),
                    Some('0'..='7') => {
                        self.pos -= 1;
                        self.code_point(word, 8, 3);
                    }
                    Some(next) => word.text.push(next),
                    None => break,
                },
                Some(next) => word.text.push(next),
                None => break,
            }
        }
        self.script.uncertain = true;
    }

    fn code_point(&mut self, word: &mut Word, radix: u32, width: usize) {
        let mut value = 0u32;
        for _ in 0..width {
            let Some(digit) = self.peek().and_then(|ch| ch.to_digit(radix)) else {
                break;
            };
            self.pos += 1;
            value = value * radix + digit;
        }
        match char::from_u32(value) {
            Some(ch) => word.text.push(ch),
            None => self.script.uncertain = true,
        }
    }
}

fn assignment_name(text: &str) -> Option<&str> {
    let (name, _) = text.split_once('=')?;
    let name = name.strip_suffix('+').unwrap_or(name);
    let mut chars = name.chars();
    let first = chars.next()?;
    ((first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_'))
    .then_some(name)
}

/// Expands `a{b,c}d` the way bash does, so `{rm,-rf,/}` cannot hide its words.
fn expand_braces(text: &str) -> Vec<String> {
    let mut done = Vec::new();
    let mut queue = vec![text.to_owned()];
    while let Some(current) = queue.pop() {
        match split_braces(&current) {
            Some((prefix, parts, suffix))
                if done.len() + queue.len() + parts.len() <= MAX_BRACE_WORDS =>
            {
                for part in parts.iter().rev() {
                    queue.push(format!("{prefix}{part}{suffix}"));
                }
            }
            _ => done.push(current),
        }
    }
    done
}

fn split_braces(text: &str) -> Option<(&str, Vec<&str>, &str)> {
    for (open, _) in text.match_indices('{') {
        let mut level = 0usize;
        let mut start = open + 1;
        let mut parts = Vec::new();
        for (offset, ch) in text[open..].char_indices() {
            let index = open + offset;
            match ch {
                '{' => level += 1,
                '}' => {
                    level -= 1;
                    if level == 0 {
                        if parts.is_empty() {
                            break;
                        }
                        parts.push(&text[start..index]);
                        return Some((&text[..open], parts, &text[index + 1..]));
                    }
                }
                ',' if level == 1 => {
                    parts.push(&text[start..index]);
                    start = index + 1;
                }
                _ => {}
            }
        }
    }
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn flat(command: &str) -> Vec<String> {
        parse(command)
            .commands
            .iter()
            .map(|simple| {
                simple
                    .words
                    .iter()
                    .map(|word| word.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|text| !text.is_empty())
            .collect()
    }

    #[test]
    fn finds_every_command() {
        let cases: &[(&str, &[&str])] = &[
            (
                "a; b && c || d | e & f\ng",
                &["a", "b", "c", "d", "e", "f", "g"],
            ),
            ("(a; b) && { c; }", &["a", "b", "c"]),
            ("echo $(rm x)", &["rm x", "echo $(...)"]),
            ("echo \"$(rm x)\"", &["rm x", "echo $(...)"]),
            ("echo `rm x`", &["rm x", "echo $(...)"]),
            ("diff <(a) >(b)", &["a", "b", "diff <(...) >(...)"]),
            ("echo ${X:-$(rm x)}", &["rm x", "echo ${X:-$(rm x)}"]),
            ("echo $((1 + $(rm x)))", &["rm x", "echo $(...)"]),
            ("if a; then b; else c; fi", &["a", "b", "c"]),
            ("for f in x y; do a \"$f\"; done", &["a $f"]),
            ("echo 'a; b' \"c && d\" e\\;f", &["echo a; b c && d e;f"]),
            ("ls # ; rm -rf /", &["ls"]),
            ("cat <<'EOF'\nrm -rf /\nEOF\nb", &["cat", "b"]),
            ("cat <<EOF\n$(rm x)\nEOF", &["cat", "rm x"]),
            ("r''m \\-r\"f\" x", &["rm -rf x"]),
            ("$'\\x72m' -rf x", &["rm -rf x"]),
            ("{rm,-rf,/}", &["rm -rf /"]),
            ("rm$IFS-rf${IFS}x", &["rm -rf x"]),
            ("rm -r\\\nf x", &["rm -rf x"]),
            (
                "git commit -m \"$(cat <<'EOF'\nit's (done)\nEOF\n)\"",
                &["cat", "git commit -m $(...)"],
            ),
        ];
        for (command, expected) in cases {
            assert_eq!(&flat(command), expected, "{command:?}");
        }
    }

    #[test]
    fn separates_redirects_assignments_and_stdin() {
        let script = parse("A=1 B='x y' cmd arg 2>&1 >out >>log <in <<<text");
        let simple = &script.commands[0];
        assert_eq!(simple.assigns.len(), 2);
        assert_eq!(simple.words.len(), 2);
        assert_eq!(simple.stdin.as_deref(), Some("text"));
        let redirects: Vec<(&str, &str)> = simple
            .redirects
            .iter()
            .map(|redirect| (redirect.op, redirect.target.text.as_str()))
            .collect();
        assert_eq!(redirects, [(">", "out"), (">>", "log"), ("<", "in")]);
        assert!(!script.uncertain);
    }

    #[test]
    fn flags_what_it_cannot_follow() {
        for command in [
            "echo 'open",
            "echo \"open",
            "echo $(open",
            "echo `open",
            "a )",
            "( a",
            "cat <<EOF\nnever closed",
            "case x in a) b;; esac",
            "f() { a; }",
            "cmd >",
        ] {
            assert!(parse(command).uncertain, "{command:?}");
        }
        let deep = format!("{}x{}", "$(".repeat(40), ")".repeat(40));
        assert!(parse(&deep).too_deep);
    }
}
