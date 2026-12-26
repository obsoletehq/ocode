//! Workspace diff and checkpoints. Everything the API needs from git goes through here, so richer
//! `ocode-git` APIs can replace it in one place.

use std::path::{Path, PathBuf};
use std::process::Command;

use ocode_core::{OcodeError, Result};
use ocode_git::GitRepo;
use serde::Serialize;

const MAX_DIFF_BYTES: usize = 4 * 1024 * 1024;
const MAX_LINES_PER_FILE: usize = 3000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FileStatus {
    Added,
    Deleted,
    Modified,
    Renamed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LineKind {
    Context,
    Add,
    Del,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DiffLine {
    pub kind: LineKind,
    pub text: String,
    pub old_no: Option<u64>,
    pub new_no: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Hunk {
    pub header: String,
    pub old_start: u64,
    pub old_lines: u64,
    pub new_start: u64,
    pub new_lines: u64,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub binary: bool,
    pub additions: u64,
    pub deletions: u64,
    pub truncated: bool,
    pub hunks: Vec<Hunk>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct Diff {
    pub is_repo: bool,
    pub truncated: bool,
    pub files: Vec<FileDiff>,
}

fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "core.quotepath=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()?;
    if !output.status.success() {
        return Err(OcodeError::Git(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    Ok(output.stdout)
}

fn repo(cwd: &Path) -> Option<GitRepo> {
    GitRepo::open(cwd).ok()
}

/// The branch checked out in `cwd`, if it is in a repository.
pub(crate) fn branch(cwd: &Path) -> Option<String> {
    let name = git(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()?;
    let name = String::from_utf8_lossy(&name).trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// A tree object of the working tree, untracked files included. `None` without a repository or a
/// first commit.
pub(crate) fn snapshot(cwd: &Path) -> Result<Option<(PathBuf, String)>> {
    let Some(repo) = repo(cwd) else {
        return Ok(None);
    };
    Ok(repo
        .snapshot()?
        .map(|tree| (repo.root().to_path_buf(), tree)))
}

/// Uncommitted changes of the working tree against `HEAD`.
pub(crate) fn diff(cwd: &Path) -> Result<Diff> {
    if repo(cwd).is_none() {
        return Ok(Diff::default());
    }
    let Some((root, tree)) = snapshot(cwd)? else {
        return Ok(Diff {
            is_repo: true,
            ..Diff::default()
        });
    };
    let mut raw = git(
        &root,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--find-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "HEAD",
            &tree,
        ],
    )?;
    let truncated = raw.len() > MAX_DIFF_BYTES;
    raw.truncate(MAX_DIFF_BYTES);
    Ok(Diff {
        is_repo: true,
        truncated,
        files: parse(&String::from_utf8_lossy(&raw)),
    })
}

/// Puts the files that changed since `tree` back as they were. Only the working tree is touched:
/// files created since are removed, the index and the history stay.
pub(crate) fn restore(cwd: &Path, tree: &str) -> Result<Vec<String>> {
    let Some((root, current)) = snapshot(cwd)? else {
        return Err(OcodeError::Git("not a git repository with a commit".into()));
    };
    let listing = git(
        &root,
        &[
            "diff",
            "--name-status",
            "--no-renames",
            "-z",
            tree,
            &current,
        ],
    )?;
    let mut fields = listing.split(|byte| *byte == 0);
    let mut changed = Vec::new();
    let mut revert = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        let path = String::from_utf8(path.to_vec())
            .map_err(|_| OcodeError::Git("a changed file name is not UTF-8".into()))?;
        if status == b"A" {
            match std::fs::remove_file(root.join(&path)) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        } else {
            revert.push(path.clone());
        }
        changed.push(path);
    }
    let source = format!("--source={tree}");
    for chunk in revert.chunks(100) {
        let mut args = vec![
            "--literal-pathspecs",
            "restore",
            &source,
            "--worktree",
            "--",
        ];
        args.extend(chunk.iter().map(String::as_str));
        git(&root, &args)?;
    }
    Ok(changed)
}

fn parse(text: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let (mut old_no, mut new_no, mut old_left, mut new_left) = (0, 0, 0u64, 0u64);
    let mut kept = 0;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // `a/path b/path`; later headers correct renames and odd names.
            let path = rest
                .rsplit_once(" b/")
                .map_or(rest, |(_, path)| path)
                .to_owned();
            files.push(FileDiff {
                path,
                old_path: None,
                status: FileStatus::Modified,
                binary: false,
                additions: 0,
                deletions: 0,
                truncated: false,
                hunks: Vec::new(),
            });
            (old_left, new_left, kept) = (0, 0, 0);
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if old_left > 0 || new_left > 0 {
            let (kind, text) = match line.as_bytes().first() {
                Some(b'+') => (LineKind::Add, &line[1..]),
                Some(b'-') => (LineKind::Del, &line[1..]),
                Some(b' ') => (LineKind::Context, &line[1..]),
                _ => continue,
            };
            let mut entry = DiffLine {
                kind,
                text: text.to_owned(),
                old_no: None,
                new_no: None,
            };
            if kind != LineKind::Add {
                entry.old_no = Some(old_no);
                old_no += 1;
                old_left = old_left.saturating_sub(1);
            }
            if kind != LineKind::Del {
                entry.new_no = Some(new_no);
                new_no += 1;
                new_left = new_left.saturating_sub(1);
            }
            file.additions += u64::from(kind == LineKind::Add);
            file.deletions += u64::from(kind == LineKind::Del);
            if kept < MAX_LINES_PER_FILE {
                if let Some(hunk) = file.hunks.last_mut() {
                    hunk.lines.push(entry);
                    kept += 1;
                }
            } else {
                file.truncated = true;
            }
        } else if let Some(header) = hunk_header(line) {
            (old_no, old_left, new_no, new_left) = header;
            file.hunks.push(Hunk {
                header: line.to_owned(),
                old_start: old_no,
                old_lines: old_left,
                new_start: new_no,
                new_lines: new_left,
                lines: Vec::new(),
            });
        } else if line.starts_with("new file mode") {
            file.status = FileStatus::Added;
        } else if line.starts_with("deleted file mode") {
            file.status = FileStatus::Deleted;
        } else if let Some(path) = line.strip_prefix("rename from ") {
            file.status = FileStatus::Renamed;
            file.old_path = Some(path.to_owned());
        } else if let Some(path) = line.strip_prefix("rename to ") {
            path.clone_into(&mut file.path);
        } else if line.starts_with("Binary files ") {
            file.binary = true;
        }
    }
    files
}

/// `@@ -old[,count] +new[,count] @@`
fn hunk_header(line: &str) -> Option<(u64, u64, u64, u64)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |text: &str| -> Option<(u64, u64)> {
        match text.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((text.parse().ok()?, 1)),
        }
    };
    let (old_start, old_count) = range(old)?;
    let (new_start, new_count) = range(new)?;
    Some((old_start, old_count, new_start, new_count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_carry_line_numbers_even_for_lines_that_look_like_headers() {
        let text = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@ fn x\n keep\n--- not a header\n+++ nor this\n tail\ndiff --git a/old b/new\nsimilarity index 100%\nrename from old\nrename to new\n";
        let files = parse(text);
        assert_eq!(files.len(), 2);
        assert_eq!((files[0].additions, files[0].deletions), (1, 1));
        let lines = &files[0].hunks[0].lines;
        assert_eq!(lines[1].text, "-- not a header");
        assert_eq!((lines[1].old_no, lines[1].new_no), (Some(2), None));
        assert_eq!((lines[3].old_no, lines[3].new_no), (Some(3), Some(3)));
        assert_eq!(files[1].status, FileStatus::Renamed);
        assert_eq!(files[1].old_path.as_deref(), Some("old"));
    }
}
