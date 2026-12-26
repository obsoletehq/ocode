//! Repository facts for the UI header.

use std::path::{Path, PathBuf};

use ocode_core::Result;
use serde::{Deserialize, Serialize};

use crate::GitRepo;
use crate::cmd::{Git, nul_fields};

/// An unfinished git operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoInfo {
    /// Whether diffs and checkpoints work here.
    pub available: bool,
    /// Why they do not.
    pub reason: Option<String>,
    pub root: Option<PathBuf>,
    /// `None` when `HEAD` is detached.
    pub branch: Option<String>,
    /// Commit id of `HEAD`; `None` before the first commit.
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicted: usize,
    pub operation: Option<Operation>,
    pub linked_worktree: bool,
}

/// Never fails: a directory without usable git is reported as not available.
pub fn repo_info(path: &Path) -> RepoInfo {
    GitRepo::open(path)
        .and_then(|repo| repo.info())
        .unwrap_or_else(|error| RepoInfo {
            reason: Some(error.to_string()),
            ..RepoInfo::default()
        })
}

impl GitRepo {
    pub fn info(&self) -> Result<RepoInfo> {
        let git = Git::new(self.root())?;
        let status = git.bytes([
            "status",
            "--porcelain=v2",
            "--branch",
            "--untracked-files=normal",
            "-z",
        ])?;
        let mut info = RepoInfo {
            available: true,
            root: Some(self.root().to_path_buf()),
            ..RepoInfo::default()
        };
        let mut entries = nul_fields(&status);
        while let Some(entry) = entries.next() {
            let entry = String::from_utf8_lossy(entry);
            let mut parts = entry.split(' ');
            match parts.next() {
                Some("#") => read_header(&mut info, parts),
                Some(kind @ ("1" | "2")) => {
                    let mut state = parts.next().unwrap_or("..").chars();
                    info.staged += usize::from(state.next() != Some('.'));
                    info.unstaged += usize::from(state.next() != Some('.'));
                    // A rename lists the old path as a separate field.
                    if kind == "2" {
                        entries.next();
                    }
                }
                Some("u") => info.conflicted += 1,
                Some("?") => info.untracked += 1,
                _ => {}
            }
        }
        let git_dir = git.text(["rev-parse", "--absolute-git-dir"])?;
        let git_dir = Path::new(git_dir.trim_end_matches('\n'));
        let common = git.text(["rev-parse", "--git-common-dir"])?;
        let common = self.root().join(common.trim_end_matches('\n'));
        info.linked_worktree = std::fs::canonicalize(git_dir)? != std::fs::canonicalize(common)?;
        info.operation = [
            ("rebase-merge", Operation::Rebase),
            ("rebase-apply", Operation::Rebase),
            ("MERGE_HEAD", Operation::Merge),
            ("CHERRY_PICK_HEAD", Operation::CherryPick),
            ("REVERT_HEAD", Operation::Revert),
        ]
        .into_iter()
        .find(|(marker, _)| git_dir.join(marker).exists())
        .map(|(_, operation)| operation);
        Ok(info)
    }
}

fn read_header<'a>(info: &mut RepoInfo, mut parts: impl Iterator<Item = &'a str>) {
    match (parts.next(), parts.next()) {
        (Some("branch.oid"), Some(oid)) if oid != "(initial)" => info.head = Some(oid.into()),
        (Some("branch.head"), Some(name)) if name != "(detached)" => {
            info.branch = Some(name.into());
        }
        (Some("branch.upstream"), Some(name)) => info.upstream = Some(name.into()),
        (Some("branch.ab"), Some(ahead)) => {
            info.ahead = ahead.trim_start_matches('+').parse().unwrap_or(0);
            info.behind = parts
                .next()
                .and_then(|behind| behind.trim_start_matches('-').parse().ok())
                .unwrap_or(0);
        }
        _ => {}
    }
}
