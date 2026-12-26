//! Records the working tree as a git tree without touching the user's index.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use ocode_core::{OcodeError, Result};
use tempfile::TempDir;

use crate::cmd::{Git, checked, nul_fields, nul_list, os_path};

/// Untracked files above this size are left out of captures.
pub(crate) const MAX_UNTRACKED_FILE: u64 = 20 * 1024 * 1024;
/// Total size of untracked files one capture stores.
const MAX_UNTRACKED_TOTAL: u64 = 512 * 1024 * 1024;

/// A private index, removed on drop.
pub(crate) struct TempIndex {
    _dir: TempDir,
    path: PathBuf,
}

impl TempIndex {
    /// An empty index. It lives in the git directory, where other users cannot interfere.
    pub(crate) fn new(git: &Git) -> Result<Self> {
        let git_dir = git_path(git, &["rev-parse", "--absolute-git-dir"])?;
        let dir = tempfile::Builder::new()
            .prefix("ocode-index-")
            .tempdir_in(git_dir)?;
        let path = dir.path().join("index");
        Ok(Self { _dir: dir, path })
    }

    /// A copy of the user's index, which keeps the stat cache and sparse checkout bits.
    fn copy_of_user_index(git: &Git) -> Result<Self> {
        let index = Self::new(git)?;
        let source = git
            .cwd()
            .join(git_path(git, &["rev-parse", "--git-path", "index"])?);
        match fs::metadata(&source) {
            Ok(metadata) => {
                let modified = metadata.modified()?;
                fs::copy(&source, &index.path)?;
                // Git trusts stat data only for files older than the index itself.
                fs::File::options()
                    .write(true)
                    .open(&index.path)?
                    .set_modified(modified)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(index)
    }

    pub(crate) fn command(&self, git: &Git) -> std::process::Command {
        let mut command = git.command();
        command.env("GIT_INDEX_FILE", &self.path);
        command
    }
}

fn git_path(git: &Git, args: &[&str]) -> Result<PathBuf> {
    let mut output = git.bytes(args)?;
    if output.last() == Some(&b'\n') {
        output.pop();
    }
    if output.is_empty() {
        return Err(OcodeError::Git("git did not report a path".into()));
    }
    Ok(os_path(&output))
}

pub(crate) struct Capture {
    pub(crate) tree: String,
    /// Paths that exist but are not in the tree; nested repositories end with `/`.
    pub(crate) skipped: Vec<String>,
    /// Paths that are in the tree but not in the user's index.
    pub(crate) untracked: BTreeSet<String>,
}

/// Writes tracked changes and untracked, non-ignored files of the whole work tree.
pub(crate) fn capture(git: &Git) -> Result<Capture> {
    let index = TempIndex::copy_of_user_index(git)?;
    let run =
        |args: &[&str]| -> Result<Vec<u8>> { checked(index.command(git).args(args).output()?) };
    let feed = |args: &[&str], input: &[u8]| -> Result<()> {
        if input.is_empty() {
            return Ok(());
        }
        let mut command = index.command(git);
        command.args(args);
        checked(Git::feed(command, input)?).map(|_| ())
    };

    // Edits to entries git was told not to look at would otherwise be lost by a restore.
    // Lowercase tags are "assume unchanged", `S` is "skip worktree".
    let listing = run(&["ls-files", "-v", "-z"])?;
    let mut assumed = Vec::new();
    let mut skip_worktree = Vec::new();
    for entry in nul_fields(&listing) {
        let (Some(tag), Some(path)) = (entry.first(), entry.get(2..)) else {
            continue;
        };
        if tag.is_ascii_lowercase() {
            assumed.push(path);
        }
        // Absent files stay skipped: that is how a sparse checkout looks.
        if tag.eq_ignore_ascii_case(&b'S')
            && fs::symlink_metadata(git.cwd().join(os_path(path))).is_ok()
        {
            skip_worktree.push(path);
        }
    }
    feed(
        &["update-index", "--no-assume-unchanged", "-z", "--stdin"],
        &nul_list(assumed),
    )?;
    feed(
        &["update-index", "--no-skip-worktree", "-z", "--stdin"],
        &nul_list(skip_worktree),
    )?;

    run(&["add", "-u"])?;

    let listing = run(&["ls-files", "-o", "--exclude-standard", "-z"])?;
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    let mut untracked = BTreeSet::new();
    let mut total = 0;
    for path in nul_fields(&listing) {
        let name = String::from_utf8_lossy(path).into_owned();
        match storable(&git.cwd().join(os_path(path))) {
            Storable::Gone => {}
            Storable::Yes(size)
                if size <= MAX_UNTRACKED_FILE && total + size <= MAX_UNTRACKED_TOTAL =>
            {
                total += size;
                added.push(path);
                untracked.insert(name);
            }
            Storable::Yes(_) | Storable::No => skipped.push(name),
        }
    }
    feed(
        &["update-index", "--add", "--remove", "-z", "--stdin"],
        &nul_list(added),
    )?;

    let tree = String::from_utf8_lossy(&run(&["write-tree"])?)
        .trim()
        .to_string();
    Ok(Capture {
        tree,
        skipped,
        untracked,
    })
}

enum Storable {
    Yes(u64),
    No,
    Gone,
}

/// Nested repositories, special files and unreadable files cannot be stored.
fn storable(path: &Path) -> Storable {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_symlink() => Storable::Yes(metadata.len()),
        Ok(metadata) if metadata.is_file() => match fs::File::open(path) {
            Ok(_) => Storable::Yes(metadata.len()),
            Err(_) => Storable::No,
        },
        Ok(_) => Storable::No,
        Err(_) => Storable::Gone,
    }
}
