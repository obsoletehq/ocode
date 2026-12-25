use std::path::Path;

use ocode_core::{OcodeError, Result};

use crate::fsutil::atomic_write;

pub fn apply_unified_diff(path: &Path, diff: &str) -> Result<()> {
    let original = std::fs::read_to_string(path)?;
    let updated = apply_diff_to_text(&original, diff)?;
    atomic_write(path, &updated)
}

pub fn apply_diff_to_text(original: &str, diff: &str) -> Result<String> {
    let hunks = parse_hunks(diff)?;
    if hunks.is_empty() {
        return Err(OcodeError::Invalid("unified diff contains no hunks".into()));
    }
    let had_trailing_newline = original.ends_with('\n');
    let body = original.strip_suffix('\n').unwrap_or(original);
    let mut lines: Vec<String> = if original.is_empty() {
        Vec::new()
    } else {
        body.split('\n').map(str::to_owned).collect()
    };
    let mut offset: isize = 0;
    for hunk in &hunks {
        let base = if hunk.old_count == 0 {
            hunk.old_start as isize
        } else {
            hunk.old_start as isize - 1
        };
        let target = base + offset;
        if target < 0 || target as usize + hunk.old_lines.len() > lines.len() {
            return Err(OcodeError::Invalid(format!(
                "patch hunk at line {} is out of range for {} lines",
                hunk.old_start,
                lines.len()
            )));
        }
        let start = target as usize;
        let existing = &lines[start..start + hunk.old_lines.len()];
        if existing != hunk.old_lines.as_slice() {
            let mismatch = existing
                .iter()
                .zip(&hunk.old_lines)
                .position(|(left, right)| left != right)
                .unwrap_or(0);
            return Err(OcodeError::Invalid(format!(
                "patch hunk mismatch at line {}: expected {:?}, found {:?}",
                hunk.old_start + mismatch as u32,
                hunk.old_lines
                    .get(mismatch)
                    .map(String::as_str)
                    .unwrap_or(""),
                existing.get(mismatch).map(String::as_str).unwrap_or(""),
            )));
        }
        lines.splice(
            start..start + hunk.old_lines.len(),
            hunk.new_lines.iter().cloned(),
        );
        offset += hunk.new_lines.len() as isize - hunk.old_lines.len() as isize;
    }
    let mut result = lines.join("\n");
    if (had_trailing_newline || original.is_empty()) && !result.is_empty() {
        result.push('\n');
    }
    Ok(result)
}

struct Hunk {
    old_start: u32,
    old_count: u32,
    old_lines: Vec<String>,
    new_lines: Vec<String>,
}

struct HunkBuilder {
    old_start: u32,
    old_count: u32,
    new_count: u32,
    old_lines: Vec<String>,
    new_lines: Vec<String>,
}

impl HunkBuilder {
    fn finish(self) -> Result<Hunk> {
        if self.old_lines.len() != self.old_count as usize {
            return Err(OcodeError::Invalid(format!(
                "hunk at line {} expects {} old lines but has {}",
                self.old_start,
                self.old_count,
                self.old_lines.len()
            )));
        }
        if self.new_lines.len() != self.new_count as usize {
            return Err(OcodeError::Invalid(format!(
                "hunk at line {} expects {} new lines but has {}",
                self.old_start,
                self.new_count,
                self.new_lines.len()
            )));
        }
        Ok(Hunk {
            old_start: self.old_start,
            old_count: self.old_count,
            old_lines: self.old_lines,
            new_lines: self.new_lines,
        })
    }
}

fn parse_hunks(diff: &str) -> Result<Vec<Hunk>> {
    let mut hunks = Vec::new();
    let mut current: Option<HunkBuilder> = None;
    let mut seen_hunk = false;
    for raw_line in diff.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.starts_with("@@") {
            if let Some(builder) = current.take() {
                hunks.push(builder.finish()?);
            }
            let (old_start, old_count, new_count) = parse_hunk_header(line)?;
            current = Some(HunkBuilder {
                old_start,
                old_count,
                new_count,
                old_lines: Vec::new(),
                new_lines: Vec::new(),
            });
            seen_hunk = true;
            continue;
        }
        if !seen_hunk {
            continue;
        }
        if line.starts_with("diff --git") {
            if let Some(builder) = current.take() {
                hunks.push(builder.finish()?);
            }
            break;
        }
        let Some(builder) = current.as_mut() else {
            continue;
        };
        if line.starts_with('\\') {
            continue;
        }
        if let Some(rest) = line.strip_prefix(' ') {
            builder.old_lines.push(rest.to_owned());
            builder.new_lines.push(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix('-') {
            builder.old_lines.push(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix('+') {
            builder.new_lines.push(rest.to_owned());
        } else if line.is_empty() {
            builder.old_lines.push(String::new());
            builder.new_lines.push(String::new());
        } else {
            return Err(OcodeError::Invalid(format!(
                "unexpected diff line: {line:?}"
            )));
        }
    }
    if let Some(builder) = current.take() {
        hunks.push(builder.finish()?);
    }
    Ok(hunks)
}

fn parse_hunk_header(line: &str) -> Result<(u32, u32, u32)> {
    let inner = line.trim_start_matches('@').trim_start();
    let inner = inner.split("@@").next().unwrap_or("").trim();
    let mut parts = inner.split_whitespace();
    let old = parts
        .next()
        .ok_or_else(|| OcodeError::Invalid(format!("invalid hunk header {line:?}")))?;
    let new = parts
        .next()
        .ok_or_else(|| OcodeError::Invalid(format!("invalid hunk header {line:?}")))?;
    let old = old
        .strip_prefix('-')
        .ok_or_else(|| OcodeError::Invalid(format!("invalid hunk header {line:?}")))?;
    let new = new
        .strip_prefix('+')
        .ok_or_else(|| OcodeError::Invalid(format!("invalid hunk header {line:?}")))?;
    let (old_start, old_count) = parse_range(old, line)?;
    let (_new_start, new_count) = parse_range(new, line)?;
    Ok((old_start, old_count, new_count))
}

fn parse_range(value: &str, line: &str) -> Result<(u32, u32)> {
    let invalid = || OcodeError::Invalid(format!("invalid hunk header {line:?}"));
    match value.split_once(',') {
        Some((start, count)) => Ok((
            start.parse().map_err(|_| invalid())?,
            count.parse().map_err(|_| invalid())?,
        )),
        None => Ok((value.parse().map_err(|_| invalid())?, 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_context_removal_and_addition_lines() {
        let original = "a\nb\nc\n";
        let diff = "--- a/file.txt\n+++ b/file.txt\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n";
        assert_eq!(apply_diff_to_text(original, diff).unwrap(), "a\nB\nc\n");
    }

    #[test]
    fn applies_multiple_hunks_with_offset() {
        let original = "1\n2\n3\n4\n5\n6\n7\n8\n";
        let diff = "@@ -2,2 +2,3 @@\n 2\n+inserted\n 3\n@@ -6,2 +7,2 @@\n 6\n-7\n+seven\n";
        assert_eq!(
            apply_diff_to_text(original, diff).unwrap(),
            "1\n2\ninserted\n3\n4\n5\n6\nseven\n8\n"
        );
    }

    #[test]
    fn inserts_at_start_when_old_range_is_empty() {
        let diff = "@@ -0,0 +1,1 @@\n+first\n";
        assert_eq!(apply_diff_to_text("", diff).unwrap(), "first\n");
        assert_eq!(apply_diff_to_text("a\n", diff).unwrap(), "first\na\n");
    }

    #[test]
    fn mismatch_reports_line_and_leaves_text_unchanged() {
        let original = "a\nb\nc\n";
        let diff = "@@ -1,3 +1,3 @@\n a\n-x\n+X\n c\n";
        let error = apply_diff_to_text(original, diff).unwrap_err().to_string();
        assert!(error.contains("mismatch"), "{error}");
        assert!(error.contains("line 2"), "{error}");
    }

    #[test]
    fn out_of_range_and_empty_diffs_are_rejected() {
        let error = apply_diff_to_text("a\n", "@@ -5,1 +5,1 @@\n-a\n+b\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("out of range"), "{error}");
        let error = apply_diff_to_text("a\n", "--- a\n+++ b\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("no hunks"), "{error}");
    }

    #[test]
    fn malformed_hunk_counts_are_rejected() {
        let error = apply_diff_to_text("a\n", "@@ -1,2 +1,2 @@\n-a\n+b\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("expects 2 old lines"), "{error}");
    }

    #[test]
    fn apply_unified_diff_writes_file_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        std::fs::write(&path, "a\nb\n").unwrap();
        apply_unified_diff(&path, "@@ -1,2 +1,2 @@\n a\n-b\n+c\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\nc\n");
        let error = apply_unified_diff(&path, "@@ -1,2 +1,2 @@\n a\n-x\n+c\n").unwrap_err();
        assert!(error.to_string().contains("mismatch"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\nc\n");
    }
}
