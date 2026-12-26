//! Structured diffs of the working tree.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::process::Stdio;

use ocode_core::{OcodeError, Result};
use serde::{Deserialize, Serialize};

use crate::GitRepo;
use crate::capture::{Capture, capture};
use crate::checkpoint;
use crate::cmd::{Git, checked, nul_fields};

/// Files larger than this, on either side, are listed without hunks.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_FILE_LINES: usize = 5_000;
const MAX_TOTAL_LINES: usize = 50_000;
const MAX_LINE_BYTES: usize = 4_000;
const MAX_FILES: usize = 5_000;
const GITLINK: &str = "160000";

/// What the working tree is compared with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DiffBase {
    /// Uncommitted changes.
    Head,
    /// Changes since the merge base with a branch or other revision.
    Branch { name: String },
    /// Changes since a checkpoint.
    Checkpoint { session: String, id: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    TypeChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: LineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub content: String,
    /// The line is the last of its file and has no newline.
    #[serde(default)]
    pub no_newline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    /// The function or section named after the second `@@`.
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    /// Previous path of a renamed file.
    pub old_path: Option<String>,
    pub status: FileStatus,
    /// Not known to the user's index.
    pub untracked: bool,
    pub binary: bool,
    /// Git file mode, such as `100644`, `100755` or `120000`.
    pub old_mode: Option<String>,
    pub new_mode: Option<String>,
    pub additions: u64,
    pub deletions: u64,
    /// Hunks are missing or cut short.
    pub truncated: bool,
    pub hunks: Vec<Hunk>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceDiff {
    pub base: DiffBase,
    pub files: Vec<FileDiff>,
    pub total_files: usize,
    pub additions: u64,
    pub deletions: u64,
    /// Some file or hunk was left out.
    pub truncated: bool,
}

/// The tree a base stands for, and the paths it is known to miss.
pub(crate) fn base_tree(git: &Git, base: &DiffBase) -> Result<(String, Vec<String>)> {
    match base {
        DiffBase::Head => {
            let tree = match git.resolve("HEAD", "tree")? {
                Some(tree) => tree,
                None => empty_tree(git)?,
            };
            Ok((tree, Vec::new()))
        }
        DiffBase::Branch { name } => {
            let tip = git.require_commit(name)?;
            let fork = match git.resolve("HEAD", "commit")? {
                Some(head) => git.query(["merge-base", &tip, &head])?,
                None => None,
            };
            let commit = fork.unwrap_or(tip);
            let tree = git
                .resolve(&commit, "tree")?
                .ok_or_else(|| OcodeError::Git(format!("{name} does not point at a commit")))?;
            Ok((tree, Vec::new()))
        }
        DiffBase::Checkpoint { session, id } => {
            let found = checkpoint::find(git, session, *id)?;
            let tree = git
                .resolve(&found.commit, "tree")?
                .ok_or_else(|| OcodeError::Git(format!("checkpoint {id} is damaged")))?;
            Ok((tree, found.skipped))
        }
    }
}

fn empty_tree(git: &Git) -> Result<String> {
    let mut command = git.command();
    command.arg("mktree");
    let output = checked(Git::feed(command, b"")?)?;
    Ok(String::from_utf8_lossy(&output).trim().to_string())
}

impl GitRepo {
    /// The difference between `base` and the working tree, untracked files included.
    pub fn workspace_diff(&self, base: DiffBase) -> Result<WorkspaceDiff> {
        let git = Git::new(self.root())?;
        let (old_tree, old_skipped) = base_tree(&git, &base)?;
        let current = capture(&git)?;
        let (mut files, ids) = list_files(&git, &old_tree, &current)?;
        let large = large_objects(&git, &ids)?;
        for (file, ids) in files.iter_mut().zip(&ids) {
            if ids.iter().any(|id| large.contains_key(id)) {
                file.truncated = true;
                // Git reports files above the threshold as binary without reading them.
                file.binary = false;
            }
        }
        add_skipped(&mut files, &current.skipped, &old_skipped);

        let total_files = files.len();
        let additions = files.iter().map(|file| file.additions).sum();
        let deletions = files.iter().map(|file| file.deletions).sum();
        read_patch(&git, &old_tree, &current.tree, &mut files)?;
        let truncated = total_files > MAX_FILES || files.iter().any(|file| file.truncated);
        files.truncate(MAX_FILES);
        Ok(WorkspaceDiff {
            base,
            files,
            total_files,
            additions,
            deletions,
            truncated,
        })
    }
}

fn diff_tree(git: &Git) -> std::process::Command {
    let mut command = git.command();
    command
        .args(["-c", &format!("core.bigFileThreshold={MAX_FILE_BYTES}")])
        .args(["diff-tree", "-r", "-M", "--no-ext-diff", "--no-textconv"]);
    command
}

type Listing = (Vec<FileDiff>, Vec<Vec<String>>);

/// Changed files with their counts, and the blob ids of each one.
fn list_files(git: &Git, old_tree: &str, current: &Capture) -> Result<Listing> {
    let output = checked(
        diff_tree(git)
            .args(["-z", "--raw", "--numstat", "--no-abbrev"])
            .args([old_tree, &current.tree])
            .output()?,
    )?;
    let mut fields = nul_fields(&output).map(|field| String::from_utf8_lossy(field).into_owned());
    let mut files = Vec::new();
    let mut ids = Vec::new();
    let mut by_path = HashMap::new();
    while let Some(field) = fields.next() {
        let malformed = || OcodeError::Git("unreadable diff-tree output".into());
        if let Some(raw) = field.strip_prefix(':') {
            let mut parts = raw.split(' ');
            let (Some(old_mode), Some(new_mode), Some(old_id), Some(new_id), Some(code)) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) else {
                return Err(malformed());
            };
            let first = fields.next().ok_or_else(malformed)?;
            let (status, path, old_path) = match code.chars().next() {
                Some('A') => (FileStatus::Added, first, None),
                Some('D') => (FileStatus::Deleted, first, None),
                Some('R' | 'C') => {
                    let second = fields.next().ok_or_else(malformed)?;
                    (FileStatus::Renamed, second, Some(first))
                }
                Some('T') => (FileStatus::TypeChanged, first, None),
                _ => (FileStatus::Modified, first, None),
            };
            let mode = |mode: &str| (mode != "000000").then(|| mode.to_string());
            ids.push(
                [(old_mode, old_id), (new_mode, new_id)]
                    .into_iter()
                    .filter(|(mode, _)| *mode != "000000" && *mode != GITLINK)
                    .map(|(_, id)| id.to_string())
                    .collect(),
            );
            by_path.insert(path.clone(), files.len());
            files.push(FileDiff {
                untracked: current.untracked.contains(&path),
                path,
                old_path,
                status,
                binary: false,
                old_mode: mode(old_mode),
                new_mode: mode(new_mode),
                additions: 0,
                deletions: 0,
                truncated: false,
                hunks: Vec::new(),
            });
        } else {
            let mut parts = field.splitn(3, '\t');
            let (Some(added), Some(removed), Some(path)) =
                (parts.next(), parts.next(), parts.next())
            else {
                return Err(malformed());
            };
            // A rename leaves the path empty and lists both names in the next fields.
            let path = if path.is_empty() {
                fields.next().ok_or_else(malformed)?;
                fields.next().ok_or_else(malformed)?
            } else {
                path.to_string()
            };
            if let Some(file) = by_path.get(&path).and_then(|at| files.get_mut(*at)) {
                file.binary = added == "-";
                file.additions = added.parse().unwrap_or(0);
                file.deletions = removed.parse().unwrap_or(0);
            }
        }
    }
    Ok((files, ids))
}

fn large_objects(git: &Git, ids: &[Vec<String>]) -> Result<HashMap<String, u64>> {
    let input: String = ids.iter().flatten().map(|id| format!("{id}\n")).collect();
    if input.is_empty() {
        return Ok(HashMap::new());
    }
    let mut command = git.command();
    command.args(["cat-file", "--batch-check"]);
    let output = checked(Git::feed(command, input.as_bytes())?)?;
    Ok(String::from_utf8_lossy(&output)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split(' ');
            let id = parts.next()?;
            let size: u64 = parts.nth(1)?.parse().ok()?;
            (size > MAX_FILE_BYTES).then(|| (id.to_string(), size))
        })
        .collect())
}

/// Untracked files too large to capture still show up as changes.
fn add_skipped(files: &mut Vec<FileDiff>, skipped: &[String], old_skipped: &[String]) {
    for path in skipped {
        if path.ends_with('/') || old_skipped.contains(path) {
            continue;
        }
        match files.iter_mut().find(|file| &file.path == path) {
            Some(file) => {
                file.status = FileStatus::Modified;
                file.untracked = true;
                file.truncated = true;
                file.deletions = 0;
            }
            None => files.push(FileDiff {
                path: path.clone(),
                old_path: None,
                status: FileStatus::Added,
                untracked: true,
                binary: false,
                old_mode: None,
                new_mode: None,
                additions: 0,
                deletions: 0,
                truncated: true,
                hunks: Vec::new(),
            }),
        }
    }
}

/// Streams the patch text into the hunks of `files`, which are in the same order.
fn read_patch(git: &Git, old_tree: &str, new_tree: &str, files: &mut [FileDiff]) -> Result<()> {
    // A type change is printed as a deletion followed by an addition.
    let sections: Vec<usize> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| file.old_mode.is_some() || file.new_mode.is_some())
        .flat_map(|(at, file)| {
            let parts = if file.status == FileStatus::TypeChanged {
                2
            } else {
                1
            };
            std::iter::repeat_n(at, parts)
        })
        .collect();
    let mut child = diff_tree(git)
        .args(["-p", "--no-color", "--submodule=short", "--unified=3"])
        .args(["--src-prefix=a/", "--dst-prefix=b/", old_tree, new_tree])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = child.stderr.take();
    let stderr = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut stderr) = stderr {
            // Only used to explain a failure, which the exit status already reports.
            let _ = stderr.read_to_string(&mut text);
        }
        text
    });
    let parsed = match child.stdout.take() {
        Some(stdout) => parse_patch(BufReader::new(stdout), &sections, files),
        None => Err(OcodeError::Git("git diff-tree has no output".into())),
    };
    let status = child.wait()?;
    let stderr = stderr.join().unwrap_or_default();
    parsed?;
    if !status.success() {
        return Err(OcodeError::Git(format!(
            "git diff-tree failed: {}",
            stderr.trim()
        )));
    }
    Ok(())
}

fn parse_patch(mut reader: impl BufRead, sections: &[usize], files: &mut [FileDiff]) -> Result<()> {
    let mut section = 0;
    let mut current: Option<usize> = None;
    let mut in_hunk = false;
    let mut file_lines = 0;
    let mut total_lines = 0;
    let (mut old_line, mut new_line) = (0, 0);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.starts_with(b"diff --git ") {
            let next = sections.get(section).copied();
            section += 1;
            if next != current {
                file_lines = 0;
            }
            current = next;
            in_hunk = false;
            continue;
        }
        let Some(at) = current.filter(|at| *at < MAX_FILES) else {
            continue;
        };
        let Some(file) = files.get_mut(at) else {
            continue;
        };
        if file.binary || file.truncated && file.hunks.is_empty() {
            continue;
        }
        if line.starts_with(b"@@ ") {
            if file_lines >= MAX_FILE_LINES || total_lines >= MAX_TOTAL_LINES {
                file.truncated = true;
                current = None;
            } else if let Some(hunk) = parse_hunk_header(&String::from_utf8_lossy(&line)) {
                (old_line, new_line) = (hunk.old_start, hunk.new_start);
                file.hunks.push(hunk);
                in_hunk = true;
            }
            continue;
        }
        if !in_hunk {
            continue;
        }
        let Some(hunk) = file.hunks.last_mut() else {
            continue;
        };
        let (kind, content) = match line.split_first() {
            Some((b'+', rest)) => (LineKind::Added, rest),
            Some((b'-', rest)) => (LineKind::Removed, rest),
            Some((b' ', rest)) => (LineKind::Context, rest),
            Some((b'\\', _)) => {
                if let Some(last) = hunk.lines.last_mut() {
                    last.no_newline = true;
                }
                continue;
            }
            Some(_) => continue,
            None => (LineKind::Context, line.as_slice()),
        };
        if file_lines >= MAX_FILE_LINES || total_lines >= MAX_TOTAL_LINES {
            file.truncated = true;
            current = None;
            continue;
        }
        file_lines += 1;
        total_lines += 1;
        let old = (kind != LineKind::Added).then_some(old_line);
        let new = (kind != LineKind::Removed).then_some(new_line);
        old_line += u32::from(old.is_some());
        new_line += u32::from(new.is_some());
        if content.len() > MAX_LINE_BYTES {
            file.truncated = true;
        }
        let shown = &content[..content.len().min(MAX_LINE_BYTES)];
        hunk.lines.push(DiffLine {
            kind,
            old_line: old,
            new_line: new,
            content: String::from_utf8_lossy(shown).into_owned(),
            no_newline: false,
        });
    }
}

/// Parses `@@ -12,3 +14,4 @@ fn name()`.
fn parse_hunk_header(line: &str) -> Option<Hunk> {
    let (ranges, header) = line.strip_prefix("@@ ")?.split_once(" @@")?;
    let (old, new) = ranges.split_once(' ')?;
    let range = |text: &str| -> Option<(u32, u32)> {
        match text.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((text.parse().ok()?, 1)),
        }
    };
    let (old_start, old_lines) = range(old.strip_prefix('-')?)?;
    let (new_start, new_lines) = range(new.strip_prefix('+')?)?;
    Some(Hunk {
        old_start,
        old_lines,
        new_start,
        new_lines,
        header: header.trim().to_string(),
        lines: Vec::new(),
    })
}
