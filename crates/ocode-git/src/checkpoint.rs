//! Checkpoints kept under `refs/ocode/checkpoints/<session>/<n>`, and restoring them.
//!
//! A restore only overwrites or deletes content that it has first recorded in a new
//! checkpoint, so it can always be undone.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path};
use std::time::{SystemTime, UNIX_EPOCH};

use ocode_core::{OcodeError, Result};
use serde::{Deserialize, Serialize};

use crate::GitRepo;
use crate::capture::{Capture, TempIndex, capture};
use crate::cmd::{Git, checked, nul_fields, nul_list, os_path};
use crate::diff::{DiffBase, base_tree};

const PREFIX: &str = "refs/ocode/checkpoints/";
const SUBJECT: &str = "ocode checkpoint";
/// Checkpoints kept per session; older ones are deleted.
const KEEP: usize = 50;
/// Session used by `snapshot` and `restore_snapshot`.
const SNAPSHOT_SESSION: &str = "snapshot";
const GITLINK: &str = "160000";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: u32,
    pub session: String,
    pub commit: String,
    pub label: String,
    pub created_at_ms: u64,
    /// `HEAD` when the checkpoint was taken.
    pub head: Option<String>,
    /// Files that existed but were not stored: too large, unreadable or nested repositories.
    pub skipped: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Metadata {
    label: String,
    created_at_ms: u64,
    head: Option<String>,
    worktree: String,
    skipped: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedPath {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    /// Files written with their earlier content.
    pub restored: Vec<String>,
    /// Files deleted because they did not exist then.
    pub removed: Vec<String>,
    /// Files left alone to avoid losing data.
    pub skipped: Vec<SkippedPath>,
    /// The state before this restore; restoring it undoes the restore.
    pub undo: Checkpoint,
}

impl GitRepo {
    /// Records the working tree. The user's index, `HEAD`, stash and branches stay as they are.
    pub fn create_checkpoint(&self, session: &str, label: &str) -> Result<Checkpoint> {
        let git = Git::new(self.root())?;
        let current = capture(&git)?;
        store(&git, session, label, &current)
    }

    /// Checkpoints of a session, oldest first.
    pub fn list_checkpoints(&self, session: &str) -> Result<Vec<Checkpoint>> {
        list(&Git::new(self.root())?, session)
    }

    pub fn delete_checkpoints(&self, session: &str) -> Result<()> {
        let git = Git::new(self.root())?;
        for checkpoint in list(&git, session)? {
            git.bytes(["update-ref", "-d", &ref_name(session, checkpoint.id)])?;
        }
        Ok(())
    }

    /// Makes the files match a checkpoint. Ignored files are never touched.
    pub fn restore_checkpoint(&self, session: &str, id: u32) -> Result<RestoreReport> {
        let git = Git::new(self.root())?;
        let target = find(&git, session, id)?;
        let tree = require_tree(&git, &target.commit)?;
        let current = capture(&git)?;
        let undo = store(&git, session, &format!("before restoring {id}"), &current)?;
        apply(&git, &current, &tree, &target.skipped, None, undo)
    }

    /// Puts the named files back to their content in `base`, deleting ones it lacks.
    /// Give both names of a renamed file. The undo checkpoint is added to `session`.
    pub fn revert_paths(
        &self,
        session: &str,
        base: &DiffBase,
        paths: &[&str],
    ) -> Result<RestoreReport> {
        for path in paths {
            check_path(path)?;
        }
        let git = Git::new(self.root())?;
        let (tree, skipped) = base_tree(&git, base)?;
        let current = capture(&git)?;
        let undo = store(&git, session, "before reverting files", &current)?;
        let wanted: BTreeSet<&[u8]> = paths.iter().map(|path| path.as_bytes()).collect();
        // Against HEAD a discarded change must not stay staged.
        let unstage = if *base == DiffBase::Head {
            reversible_staged(&git, &current.tree, &wanted)?
        } else {
            Vec::new()
        };
        let report = apply(&git, &current, &tree, &skipped, Some(&wanted), undo)?;
        self.unstage_paths(&unstage.iter().map(String::as_str).collect::<Vec<_>>())?;
        Ok(report)
    }

    /// Adds the current content of the named files to the user's index.
    pub fn stage_paths(&self, paths: &[&str]) -> Result<()> {
        for path in paths {
            check_path(path)?;
        }
        if paths.is_empty() {
            return Ok(());
        }
        let git = Git::new(self.root())?;
        let mut args = vec!["add", "-A", "--"];
        args.extend_from_slice(paths);
        git.bytes(args).map(|_| ())
    }

    /// Takes the named files out of the index, keeping the working tree.
    pub fn unstage_paths(&self, paths: &[&str]) -> Result<()> {
        for path in paths {
            check_path(path)?;
        }
        if paths.is_empty() {
            return Ok(());
        }
        let git = Git::new(self.root())?;
        let mut args = if git.resolve("HEAD", "commit")?.is_some() {
            vec!["reset", "-q", "HEAD", "--"]
        } else {
            vec!["rm", "--cached", "-q", "-r", "--ignore-unmatch", "--"]
        };
        args.extend_from_slice(paths);
        git.bytes(args).map(|_| ())
    }

    /// Records the working tree and returns an id for [`GitRepo::restore_snapshot`].
    pub fn snapshot(&self) -> Result<Option<String>> {
        Ok(Some(
            self.create_checkpoint(SNAPSHOT_SESSION, "snapshot")?.commit,
        ))
    }

    /// Makes the files match a snapshot, including removing files created since.
    pub fn restore_snapshot(&self, snapshot: &str) -> Result<()> {
        let git = Git::new(self.root())?;
        let tree = require_tree(&git, snapshot)?;
        let skipped = list(&git, SNAPSHOT_SESSION)?
            .into_iter()
            .find(|checkpoint| checkpoint.commit == snapshot)
            .map(|checkpoint| checkpoint.skipped)
            .unwrap_or_default();
        let current = capture(&git)?;
        let undo = store(&git, SNAPSHOT_SESSION, "before restore", &current)?;
        apply(&git, &current, &tree, &skipped, None, undo).map(|_| ())
    }
}

fn require_tree(git: &Git, revision: &str) -> Result<String> {
    git.resolve(revision, "tree")?
        .ok_or_else(|| OcodeError::Git(format!("unknown snapshot {revision:?}")))
}

/// Session ids become part of a ref name.
fn check_session(session: &str) -> Result<()> {
    let valid = !session.is_empty()
        && session.len() <= 128
        && session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        && !session.starts_with('.')
        && !session.ends_with('.')
        && !session.ends_with(".lock")
        && !session.contains("..");
    if valid {
        Ok(())
    } else {
        Err(OcodeError::Git(format!("invalid session id {session:?}")))
    }
}

/// A path relative to the repository root that stays inside it and outside `.git`.
fn check_path(path: &str) -> Result<()> {
    let inside = !path.is_empty()
        && !path.contains('\0')
        && Path::new(path)
            .components()
            .all(|component| match component {
                Component::Normal(name) => !name.eq_ignore_ascii_case(".git"),
                _ => false,
            });
    if inside {
        Ok(())
    } else {
        Err(OcodeError::Git(format!(
            "not a path inside the repository: {path:?}"
        )))
    }
}

fn ref_name(session: &str, id: u32) -> String {
    format!("{PREFIX}{session}/{id}")
}

fn worktree_name(git: &Git) -> String {
    git.cwd().to_string_lossy().into_owned()
}

fn list(git: &Git, session: &str) -> Result<Vec<Checkpoint>> {
    check_session(session)?;
    let output = git.text([
        "for-each-ref",
        "--format=%(refname)%09%(objectname)%09%(contents:body)",
        &format!("{PREFIX}{session}"),
    ])?;
    let mut checkpoints: Vec<Checkpoint> = output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let id = parts.next()?.rsplit('/').next()?.parse().ok()?;
            let commit = parts.next()?.to_string();
            let metadata: Metadata = serde_json::from_str(parts.next()?).ok()?;
            Some(Checkpoint {
                id,
                session: session.to_string(),
                commit,
                label: metadata.label,
                created_at_ms: metadata.created_at_ms,
                head: metadata.head,
                skipped: metadata.skipped,
            })
        })
        .collect();
    checkpoints.sort_by_key(|checkpoint| checkpoint.id);
    Ok(checkpoints)
}

/// A checkpoint of this session, taken in this work tree.
pub(crate) fn find(git: &Git, session: &str, id: u32) -> Result<Checkpoint> {
    let checkpoint = list(git, session)?
        .into_iter()
        .find(|checkpoint| checkpoint.id == id)
        .ok_or_else(|| OcodeError::Git(format!("no checkpoint {id} in session {session}")))?;
    let body = git.text(["cat-file", "commit", &checkpoint.commit])?;
    let taken_here = body
        .lines()
        .last()
        .and_then(|line| serde_json::from_str::<Metadata>(line).ok())
        .is_some_and(|metadata| metadata.worktree == worktree_name(git));
    if taken_here {
        Ok(checkpoint)
    } else {
        Err(OcodeError::Git(format!(
            "checkpoint {id} belongs to another work tree"
        )))
    }
}

fn store(git: &Git, session: &str, label: &str, current: &Capture) -> Result<Checkpoint> {
    check_session(session)?;
    let metadata = Metadata {
        label: label.to_string(),
        created_at_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or_default(),
        head: git.resolve("HEAD", "commit")?,
        worktree: worktree_name(git),
        skipped: current.skipped.clone(),
    };
    let message = format!("{SUBJECT}\n\n{}\n", serde_json::to_string(&metadata)?);
    let mut command = git.command();
    command
        .args([
            "-c",
            "i18n.commitEncoding=utf-8",
            "commit-tree",
            &current.tree,
        ])
        .env("GIT_AUTHOR_NAME", "ocode")
        .env("GIT_AUTHOR_EMAIL", "ocode@localhost")
        .env("GIT_COMMITTER_NAME", "ocode")
        .env("GIT_COMMITTER_EMAIL", "ocode@localhost");
    let output = checked(Git::feed(command, message.as_bytes())?)?;
    let commit = String::from_utf8_lossy(&output).trim().to_string();

    let mut existing = list(git, session)?;
    let mut id = existing.last().map_or(1, |last| last.id + 1);
    loop {
        let name = ref_name(session, id);
        // The empty old value makes git refuse a name another process just took.
        let output = git.output(["update-ref", &name, &commit, ""])?;
        if output.status.success() {
            break;
        }
        if git.resolve(&name, "commit")?.is_none() {
            return Err(crate::cmd::git_error(&output));
        }
        id += 1;
    }
    let excess = (existing.len() + 1).saturating_sub(KEEP);
    for old in existing.drain(..excess) {
        // Another process may have pruned it already.
        git.output(["update-ref", "-d", &ref_name(session, old.id)])?;
    }
    Ok(Checkpoint {
        id,
        session: session.to_string(),
        commit,
        label: metadata.label,
        created_at_ms: metadata.created_at_ms,
        head: metadata.head,
        skipped: metadata.skipped,
    })
}

/// Staged paths whose index content also exists in HEAD or the working tree.
fn reversible_staged(git: &Git, current: &str, wanted: &BTreeSet<&[u8]>) -> Result<Vec<String>> {
    if git.resolve("HEAD", "commit")?.is_none() {
        return differing_from_index(git, current).map(|unsaved| {
            wanted
                .iter()
                .filter(|path| !unsaved.contains(**path))
                .map(|path| String::from_utf8_lossy(path).into_owned())
                .collect()
        });
    }
    let staged = differing_from_index(git, "HEAD")?;
    let unsaved = differing_from_index(git, current)?;
    Ok(wanted
        .iter()
        .filter(|path| staged.contains(**path) && !unsaved.contains(**path))
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}

fn differing_from_index(git: &Git, tree: &str) -> Result<BTreeSet<Vec<u8>>> {
    let output = git.bytes([
        "diff-index",
        "--cached",
        "--no-renames",
        "--name-only",
        "-z",
        tree,
        "--",
    ])?;
    Ok(nul_fields(&output).map(<[u8]>::to_vec).collect())
}

struct Change {
    path: Vec<u8>,
    /// `A`, `M`, `T` or `D`, from the current tree to the target.
    status: u8,
}

impl Change {
    fn name(&self) -> String {
        String::from_utf8_lossy(&self.path).into_owned()
    }

    /// Ignore and attribute rules decide how the other files are treated.
    fn is_rule_file(&self) -> bool {
        let name = self.path.rsplit(|byte| *byte == b'/').next();
        matches!(name, Some(b".gitignore" | b".gitattributes"))
    }
}

struct Outcome {
    restored: Vec<String>,
    removed: Vec<String>,
    skipped: Vec<SkippedPath>,
}

impl Outcome {
    fn skip(&mut self, change: &Change, reason: &str) {
        self.skipped.push(SkippedPath {
            path: change.name(),
            reason: reason.to_string(),
        });
    }
}

/// Turns the captured working tree into `target`.
fn apply(
    git: &Git,
    current: &Capture,
    target: &str,
    target_skipped: &[String],
    only: Option<&BTreeSet<&[u8]>>,
    undo: Checkpoint,
) -> Result<RestoreReport> {
    let output = git.bytes([
        "diff-tree",
        "-r",
        "-z",
        "--no-renames",
        "--raw",
        &current.tree,
        target,
    ])?;
    let mut outcome = Outcome {
        restored: Vec::new(),
        removed: Vec::new(),
        skipped: Vec::new(),
    };
    let mut changes = Vec::new();
    let mut fields = nul_fields(&output);
    while let (Some(header), Some(path)) = (fields.next(), fields.next()) {
        let header = String::from_utf8_lossy(header);
        let mut parts = header.trim_start_matches(':').split(' ');
        let old_mode = parts.next();
        let new_mode = parts.next();
        let status = parts.nth(2).and_then(|code| code.bytes().next());
        let Some(status) = status else {
            return Err(OcodeError::Git("unreadable diff-tree output".into()));
        };
        let change = Change {
            path: path.to_vec(),
            status,
        };
        if only.is_some_and(|only| !only.contains(path)) {
            continue;
        }
        if old_mode == Some(GITLINK) || new_mode == Some(GITLINK) {
            outcome.skip(&change, "submodule");
            continue;
        }
        changes.push(change);
    }

    let index = TempIndex::new(git)?;
    checked(index.command(git).args(["read-tree", target]).output()?)?;
    let (rules, others): (Vec<Change>, Vec<Change>) =
        changes.into_iter().partition(Change::is_rule_file);
    for (group, protect_ignored) in [(rules, false), (others, true)] {
        let (deletions, writes): (Vec<Change>, Vec<Change>) =
            group.into_iter().partition(|change| change.status == b'D');
        let ignored = if protect_ignored {
            ignored_paths(git, &deletions)?
        } else {
            BTreeSet::new()
        };
        for change in &deletions {
            if was_skipped(target_skipped, &change.name()) {
                outcome.skip(change, "existed then but was not stored");
            } else if ignored.contains(&change.path) {
                outcome.skip(change, "ignored");
            } else {
                remove(git.cwd(), change, &mut outcome)?;
            }
        }
        let mut approved = Vec::new();
        for change in &writes {
            if let Some(reason) = blocked(git.cwd(), change)? {
                outcome.skip(change, reason);
            } else {
                approved.push(change);
            }
        }
        if !approved.is_empty() {
            let input = nul_list(approved.iter().map(|change| change.path.as_slice()));
            let mut command = index.command(git);
            command.args(["checkout-index", "-f", "-z", "--stdin"]);
            checked(Git::feed(command, &input)?)?;
            outcome
                .restored
                .extend(approved.iter().map(|change| change.name()));
        }
    }
    Ok(RestoreReport {
        restored: outcome.restored,
        removed: outcome.removed,
        skipped: outcome.skipped,
        undo,
    })
}

fn was_skipped(skipped: &[String], path: &str) -> bool {
    skipped
        .iter()
        .any(|entry| entry == path || entry.ends_with('/') && path.starts_with(entry.as_str()))
}

fn ignored_paths(git: &Git, changes: &[Change]) -> Result<BTreeSet<Vec<u8>>> {
    if changes.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut command = git.command();
    command.env_remove("GIT_LITERAL_PATHSPECS").args([
        "check-ignore",
        "--no-index",
        "-z",
        "--stdin",
    ]);
    let input = nul_list(changes.iter().map(|change| change.path.as_slice()));
    let output = Git::feed(command, &input)?;
    // Exit code 1 means nothing is ignored.
    if !output.status.success() && output.status.code() != Some(1) {
        return Err(crate::cmd::git_error(&output));
    }
    Ok(nul_fields(&output.stdout).map(<[u8]>::to_vec).collect())
}

/// Whether every directory above `path` is a real directory or does not exist yet.
/// A symlink there would send the operation outside the repository.
fn parents_are_directories(root: &Path, path: &Path) -> Result<bool> {
    let Some(parent) = path.parent() else {
        return Ok(true);
    };
    let mut current = root.to_path_buf();
    for component in parent.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

/// Why writing `change` could destroy something that was not recorded.
fn blocked(root: &Path, change: &Change) -> Result<Option<&'static str>> {
    let path = os_path(&change.path);
    if !parents_are_directories(root, &path)? {
        return Ok(Some("a file or symlink is in the way"));
    }
    let full = root.join(&path);
    match fs::symlink_metadata(&full) {
        Ok(metadata) if metadata.is_dir() => Ok(match fs::remove_dir(&full) {
            Ok(()) => None,
            Err(_) => Some("a directory with other files is in the way"),
        }),
        // Not part of the current tree, so its content is ignored or was too large to store.
        Ok(_) if change.status == b'A' => Ok(Some("an ignored or unstored file is in the way")),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn remove(root: &Path, change: &Change, outcome: &mut Outcome) -> Result<()> {
    let path = os_path(&change.path);
    if !parents_are_directories(root, &path)? {
        outcome.skip(change, "a file or symlink is in the way");
        return Ok(());
    }
    match fs::remove_file(root.join(&path)) {
        Ok(()) => outcome.removed.push(change.name()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    for parent in path.ancestors().skip(1) {
        // Fails on the first directory that still has content.
        if parent.as_os_str().is_empty() || fs::remove_dir(root.join(parent)).is_err() {
            break;
        }
    }
    Ok(())
}
