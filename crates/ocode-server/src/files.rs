//! Fuzzy path search for `@` completion. Honours `.gitignore` and stays bounded.

use std::path::Path;
use std::time::{Duration, Instant};

use ignore::WalkBuilder;
use serde::Serialize;

const MAX_VISITED: usize = 50_000;
const TIME_BUDGET: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Entry {
    pub path: String,
    pub is_dir: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Found {
    pub files: Vec<Entry>,
    /// The tree was larger than the search looked at.
    pub truncated: bool,
}

pub(crate) fn search(root: &Path, query: &str, limit: usize) -> Found {
    let query: Vec<char> = query.to_lowercase().chars().collect();
    let started = Instant::now();
    let walk = WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();
    let mut matches = Vec::new();
    let mut truncated = false;
    for (visited, entry) in walk.filter_map(Result::ok).enumerate() {
        if visited >= MAX_VISITED || started.elapsed() > TIME_BUDGET {
            truncated = true;
            break;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        let path = relative.to_string_lossy().replace('\\', "/");
        if path.is_empty() {
            continue;
        }
        if let Some(score) = score(&query, &path) {
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            matches.push((score, entry.depth(), Entry { path, is_dir }));
        }
    }
    matches.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.cmp(&b.1))
            .then_with(|| a.2.path.cmp(&b.2.path))
    });
    matches.truncate(limit);
    Found {
        files: matches.into_iter().map(|(_, _, entry)| entry).collect(),
        truncated,
    }
}

/// Higher is better; `None` when `query` is not a subsequence of `path`.
fn score(query: &[char], path: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let chars: Vec<char> = path.to_lowercase().chars().collect();
    let name_start = chars
        .iter()
        .rposition(|ch| *ch == '/')
        .map_or(0, |index| index + 1);
    // Prefer a match that lies entirely in the file name.
    let start = if is_subsequence(query, &chars[name_start..]) {
        name_start
    } else {
        0
    };
    let mut score = 0;
    let mut wanted = query.iter().peekable();
    let mut previous = None;
    for (index, ch) in chars.iter().enumerate().skip(start) {
        if wanted.peek() != Some(&ch) {
            continue;
        }
        wanted.next();
        score += 1;
        if index > 0 && previous == Some(index - 1) {
            score += 5;
        }
        if index == 0 || matches!(chars[index - 1], '/' | '_' | '-' | '.' | ' ') {
            score += 8;
        }
        previous = Some(index);
    }
    if wanted.peek().is_some() {
        return None;
    }
    if start == name_start {
        score += 40;
    }
    Some(score * 16 - chars.len() as i64)
}

fn is_subsequence(query: &[char], text: &[char]) -> bool {
    let mut text = text.iter();
    query.iter().all(|wanted| text.any(|ch| ch == wanted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_files_are_hidden_and_names_beat_scattered_matches() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::create_dir_all(root.join("m/a/i/n")).unwrap();
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("src/main.rs"), "").unwrap();
        std::fs::write(root.join("target/main.o"), "").unwrap();
        std::fs::write(root.join("m/a/i/n/x"), "").unwrap();
        let found = search(root, "main", 10);
        assert_eq!(found.files[0].path, "src/main.rs");
        assert!(found.files.iter().all(|e| !e.path.starts_with("target")));
        assert_eq!(search(root, "", 1).files.len(), 1);
        assert!(search(root, "zzz", 10).files.is_empty());
    }
}
