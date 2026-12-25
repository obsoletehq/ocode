use std::sync::LazyLock;

use regex::Regex;

static FILLER_PHRASES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:make|be)\s+sure(?:\s+to)?\b").expect("valid filler phrase regex")
});

const FILLER_WORDS: &[&str] = &[
    "a",
    "an",
    "the",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "being",
    "am",
    "do",
    "does",
    "did",
    "have",
    "has",
    "had",
    "will",
    "would",
    "should",
    "please",
    "kindly",
    "just",
    "really",
    "very",
    "basically",
    "actually",
    "simply",
    "that",
    "this",
    "these",
    "those",
    "it",
    "its",
    "there",
    "here",
    "of",
    "to",
    "for",
    "in",
    "on",
    "at",
    "by",
    "with",
    "as",
    "from",
    "into",
    "about",
    "you",
    "your",
    "we",
    "our",
    "i",
    "so",
    "also",
    "sure",
];

enum Segment {
    Code(String),
    Text(String),
}

fn split_segments(input: &str) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut text_start = 0;
    let mut index = 0;
    while index < input.len() {
        let ch = match input[index..].chars().next() {
            Some(ch) => ch,
            None => break,
        };
        if ch == '`' {
            let tick_count = input[index..].chars().take_while(|c| *c == '`').count();
            let after_ticks = index + tick_count;
            let closing = if tick_count >= 3 {
                let marker = "`".repeat(tick_count);
                input[after_ticks..]
                    .find(&marker)
                    .map(|offset| after_ticks + offset + marker.len())
            } else {
                input[after_ticks..]
                    .find('`')
                    .map(|offset| after_ticks + offset + 1)
            };
            if let Some(end) = closing {
                if index > text_start {
                    segments.push(Segment::Text(input[text_start..index].to_string()));
                }
                segments.push(Segment::Code(input[index..end].to_string()));
                index = end;
                text_start = index;
                continue;
            }
        }
        index += ch.len_utf8();
    }
    if text_start < input.len() {
        segments.push(Segment::Text(input[text_start..].to_string()));
    }
    segments
}

fn is_code_like(token: &str) -> bool {
    if token.chars().any(|ch| {
        matches!(
            ch,
            '_' | '/' | '\\' | '=' | '(' | ')' | '{' | '}' | '[' | ']'
        )
    }) {
        return true;
    }
    if token.chars().any(|ch| {
        matches!(
            ch,
            '<' | '>' | '#' | '@' | '$' | '%' | '&' | '|' | '~' | '^' | '*' | '+'
        )
    }) {
        return true;
    }
    if token.contains("::") || token.contains("->") || token.contains("=>") {
        return true;
    }
    if has_inner_ascii_punctuation(token, '.') || has_inner_ascii_punctuation(token, '-') {
        return true;
    }
    if token.starts_with("--") {
        return true;
    }
    if token.starts_with('-') && token.chars().nth(1).is_some_and(|ch| ch.is_alphabetic()) {
        return true;
    }
    if token.chars().any(|ch| ch.is_ascii_digit()) {
        return true;
    }
    let mut chars = token.chars();
    if let Some(first) = chars.next() {
        let rest: Vec<char> = chars.collect();
        if rest.iter().any(|ch| ch.is_uppercase()) {
            return true;
        }
        if first.is_uppercase() && !rest.is_empty() && rest.iter().all(|ch| ch.is_uppercase()) {
            return true;
        }
    }
    false
}

fn has_inner_ascii_punctuation(token: &str, punctuation: char) -> bool {
    let chars: Vec<char> = token.chars().collect();
    chars.iter().enumerate().any(|(index, ch)| {
        *ch == punctuation
            && index > 0
            && index + 1 < chars.len()
            && chars[index - 1].is_alphanumeric()
            && chars[index + 1].is_alphanumeric()
    })
}

fn is_filler(token: &str) -> bool {
    let core = token.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '\'' && ch != '-');
    FILLER_WORDS
        .iter()
        .any(|word| core.eq_ignore_ascii_case(word))
}

fn compress_text(text: &str) -> Vec<String> {
    let cleaned = FILLER_PHRASES.replace_all(text, " ");
    let raw: Vec<&str> = cleaned.split_whitespace().collect();
    let mut tokens = Vec::new();
    for (index, token) in raw.iter().enumerate() {
        if is_code_like(token) || !is_filler(token) {
            tokens.push((*token).to_string());
            continue;
        }
        let core = token.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '\'' && ch != '-');
        let single_letter = core.eq_ignore_ascii_case("a") || core.eq_ignore_ascii_case("i");
        if single_letter {
            let previous_code = index > 0 && is_code_like(raw[index - 1]);
            let next_code = index + 1 < raw.len() && is_code_like(raw[index + 1]);
            if previous_code || next_code {
                tokens.push((*token).to_string());
            }
        }
    }
    tokens
}

pub fn compress_payload(payload: &str) -> String {
    let mut tokens = Vec::new();
    for segment in split_segments(payload) {
        match segment {
            Segment::Code(code) => tokens.push(code),
            Segment::Text(text) => tokens.extend(compress_text(&text)),
        }
    }
    tokens.join(" ")
}
