//! Git worktrees, branch integration, diffs, and pull request creation.

mod capture;
mod checkpoint;
mod cmd;
mod diff;
mod info;

pub use checkpoint::{Checkpoint, RestoreReport, SkippedPath};
pub use diff::{DiffBase, DiffLine, FileDiff, FileStatus, Hunk, LineKind, WorkspaceDiff};
pub use info::{Operation, RepoInfo, repo_info};

use cmd::{Git, git_error, os_path, stderr_message};

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ocode_core::{OcodeError, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRepo {
    root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeOutcome {
    Merged {
        branch: String,
        sha: String,
    },
    Conflict {
        branch: String,
        files: Vec<String>,
        hunks: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupReport {
    pub removed_worktrees: Vec<PathBuf>,
    pub deleted_branches: Vec<String>,
}

struct WorktreeEntry {
    path: PathBuf,
    branch: Option<String>,
}

impl GitRepo {
    /// Fails with a "not available" error outside a git work tree.
    pub fn open(path: &Path) -> Result<Self> {
        let output = run_git(path, ["rev-parse", "--show-toplevel"])?;
        let mut root = output.stdout.as_slice();
        root = root.strip_suffix(b"\n").unwrap_or(root);
        if !output.status.success() || root.is_empty() {
            return Err(OcodeError::Git(format!(
                "not available: {} is not inside a git work tree ({})",
                path.display(),
                stderr_message(&output)
            )));
        }
        Ok(Self {
            root: os_path(root),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn worktree_add(&self, path: &Path, branch: &str, base: Option<&str>) -> Result<()> {
        let git = Git::new(&self.root)?;
        git.require_branch_name(branch)?;
        if let Some(base) = base {
            git.require_commit(base)?;
        }
        let path = self.resolve_path(path);
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut args: Vec<&OsStr> = vec![
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("-b"),
            OsStr::new(branch),
            path.as_os_str(),
        ];
        if let Some(base) = base {
            args.push(OsStr::new(base));
        }
        run_git_checked(&self.root, args).map(|_| ())
    }

    pub fn worktree_remove(&self, path: &Path, force: bool) -> Result<()> {
        let path = self.resolve_path(path);
        let mut args: Vec<&OsStr> = vec![OsStr::new("worktree"), OsStr::new("remove")];
        if force {
            args.push(OsStr::new("--force"));
        }
        args.push(path.as_os_str());
        let output = run_git(&self.root, args)?;
        if output.status.success() {
            return Ok(());
        }
        if !path.exists() && !self.is_registered_worktree(&path)? {
            return Ok(());
        }
        Err(git_error(&output))
    }

    pub fn commit_all(&self, worktree: &Path, message: &str) -> Result<Option<String>> {
        let worktree = self.resolve_path(worktree);
        run_git_checked(&worktree, ["add", "-A"])?;
        let staged = run_git(&worktree, ["diff", "--cached", "--quiet"])?;
        match staged.status.code() {
            Some(0) => return Ok(None),
            Some(1) => {}
            _ => return Err(git_error(&staged)),
        }
        let mut command = Git::new(&worktree)?.command();
        with_identity(&mut command, &worktree)?;
        cmd::checked(command.args(["commit", "-m", message]).output()?)?;
        let sha = run_git_checked(&worktree, ["rev-parse", "HEAD"])?;
        Ok(Some(sha.trim().to_string()))
    }

    pub fn changed_files(&self, worktree: &Path, base: &str) -> Result<Vec<String>> {
        let worktree = self.resolve_path(worktree);
        Git::new(&worktree)?.require_commit(base)?;
        let range = format!("{base}...HEAD");
        let output = run_git_checked(&worktree, ["diff", "--name-only", &range, "--"])?;
        Ok(parse_lines(&output))
    }

    pub fn diff(&self, worktree: &Path, base: &str, use_difft: bool) -> Result<String> {
        let worktree = self.resolve_path(worktree);
        Git::new(&worktree)?.require_commit(base)?;
        let range = format!("{base}...HEAD");
        if use_difft
            && difft_available()
            && let Some(text) = run_external_diff(&worktree, &range, "difft")?
        {
            return Ok(text);
        }
        run_git_checked(
            &worktree,
            ["diff", "--no-ext-diff", "--no-textconv", &range, "--"],
        )
    }

    /// Merged reports the integration branch tip; Conflict reports the branch that collided.
    pub fn merge_branches(
        &self,
        integration_branch: &str,
        branches: &[String],
        base: &str,
    ) -> Result<MergeOutcome> {
        let git = Git::new(&self.root)?;
        git.require_branch_name(integration_branch)?;
        git.require_commit(base)?;
        for branch in branches {
            git.require_commit(branch)?;
        }
        self.ensure_clean_root()?;
        run_git_checked(
            &self.root,
            ["checkout", "-B", integration_branch, base, "--"],
        )?;
        let mut integrated_files: BTreeSet<String> = BTreeSet::new();
        for branch in branches {
            let range = format!("{base}...{branch}");
            let changed = parse_lines(&run_git_checked(
                &self.root,
                ["diff", "--name-only", &range, "--"],
            )?);
            let overlap: Vec<String> = changed
                .iter()
                .filter(|file| integrated_files.contains(*file))
                .cloned()
                .collect();
            let mut command = Git::new(&self.root)?.command();
            with_identity(&mut command, &self.root)?;
            let merge = command
                .args(["merge", "--no-ff", "--no-edit", branch.as_str()])
                .output()?;
            if !merge.status.success() {
                let unmerged = parse_lines(&run_git_checked(
                    &self.root,
                    ["diff", "--name-only", "--diff-filter=U"],
                )?);
                if !unmerged.is_empty() {
                    let hunks = self.conflict_hunks(&unmerged, base, branch)?;
                    self.abort_merge_if_present()?;
                    return Ok(MergeOutcome::Conflict {
                        branch: branch.clone(),
                        files: unmerged,
                        hunks,
                    });
                }
                self.abort_merge_if_present()?;
                return Err(merge_error(&merge, &overlap));
            }
            integrated_files.extend(changed);
        }
        let sha = run_git_checked(&self.root, ["rev-parse", "HEAD"])?;
        Ok(MergeOutcome::Merged {
            branch: integration_branch.to_string(),
            sha: sha.trim().to_string(),
        })
    }

    pub fn cleanup(&self, worktree_dir: &Path) -> Result<CleanupReport> {
        let worktree_dir = canonical_or_self(&self.resolve_path(worktree_dir));
        let entries = self.worktrees()?;
        let mut removed_worktrees = Vec::new();
        let mut removed_branches = BTreeSet::new();
        for entry in &entries {
            if entry.path == self.root || !entry.path.starts_with(&worktree_dir) {
                continue;
            }
            let output = run_git(
                &self.root,
                [
                    OsStr::new("worktree"),
                    OsStr::new("remove"),
                    OsStr::new("--force"),
                    OsStr::new("--force"),
                    entry.path.as_os_str(),
                ],
            )?;
            if !output.status.success() {
                return Err(git_error(&output));
            }
            removed_worktrees.push(entry.path.clone());
            if let Some(branch) = &entry.branch {
                removed_branches.insert(branch.clone());
            }
        }
        run_git_checked(&self.root, ["worktree", "prune"])?;
        let remaining = self.worktrees()?;
        let checked_out: BTreeSet<String> = remaining
            .iter()
            .filter_map(|entry| entry.branch.clone())
            .collect();
        let current = self.current_branch()?;
        let merged = self.merged_branches()?;
        let mut deleted_branches = Vec::new();
        for branch in self.ocode_branches()? {
            if current.as_deref() == Some(branch.as_str()) {
                continue;
            }
            if checked_out.contains(&branch) {
                continue;
            }
            if !merged.contains(&branch) && !removed_branches.contains(&branch) {
                continue;
            }
            run_git_checked(&self.root, ["branch", "-D", branch.as_str()])?;
            deleted_branches.push(branch);
        }
        Ok(CleanupReport {
            removed_worktrees,
            deleted_branches,
        })
    }

    fn resolve_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        }
    }

    fn is_registered_worktree(&self, path: &Path) -> Result<bool> {
        let target = canonical_or_self(path);
        Ok(self.worktrees()?.iter().any(|entry| entry.path == target))
    }

    fn worktrees(&self) -> Result<Vec<WorktreeEntry>> {
        let output = run_git_checked(&self.root, ["worktree", "list", "--porcelain"])?;
        let mut entries = Vec::new();
        let mut current: Option<WorktreeEntry> = None;
        for line in output.lines() {
            if let Some(rest) = line.strip_prefix("worktree ") {
                if let Some(entry) = current.take() {
                    entries.push(entry);
                }
                current = Some(WorktreeEntry {
                    path: canonical_or_self(Path::new(rest)),
                    branch: None,
                });
            } else if let Some(rest) = line.strip_prefix("branch ")
                && let Some(entry) = current.as_mut()
            {
                entry.branch = rest.strip_prefix("refs/heads/").map(str::to_string);
            } else if line.is_empty()
                && let Some(entry) = current.take()
            {
                entries.push(entry);
            }
        }
        if let Some(entry) = current {
            entries.push(entry);
        }
        Ok(entries)
    }

    fn current_branch(&self) -> Result<Option<String>> {
        let output = run_git(&self.root, ["symbolic-ref", "--quiet", "--short", "HEAD"])?;
        if !output.status.success() {
            return Ok(None);
        }
        let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if name.is_empty() {
            Ok(None)
        } else {
            Ok(Some(name))
        }
    }

    fn merged_branches(&self) -> Result<BTreeSet<String>> {
        let head = run_git(&self.root, ["rev-parse", "--verify", "HEAD"])?;
        if !head.status.success() {
            return Ok(BTreeSet::new());
        }
        let output = run_git_checked(
            &self.root,
            [
                "for-each-ref",
                "--merged",
                "HEAD",
                "--format=%(refname:short)",
                "refs/heads/ocode/",
            ],
        )?;
        Ok(parse_lines(&output).into_iter().collect())
    }

    fn ocode_branches(&self) -> Result<Vec<String>> {
        let output = run_git_checked(
            &self.root,
            [
                "for-each-ref",
                "--format=%(refname:short)",
                "refs/heads/ocode/",
            ],
        )?;
        Ok(parse_lines(&output))
    }

    fn conflict_hunks(&self, files: &[String], base: &str, branch: &str) -> Result<String> {
        let plain = ["diff", "--no-ext-diff", "--no-textconv"].map(OsStr::new);
        let mut args: Vec<&OsStr> = plain.to_vec();
        args.push(OsStr::new("--"));
        args.extend(files.iter().map(|file| OsStr::new(file.as_str())));
        let combined = run_git(&self.root, args)?;
        if combined.status.success() {
            let text = String::from_utf8_lossy(&combined.stdout);
            if !text.trim().is_empty() {
                return Ok(text.into_owned());
            }
        }
        let range = format!("{base}...{branch}");
        let mut args: Vec<&OsStr> = plain.to_vec();
        args.extend([OsStr::new(range.as_str()), OsStr::new("--")]);
        args.extend(files.iter().map(|file| OsStr::new(file.as_str())));
        run_git_checked(&self.root, args)
    }

    fn abort_merge_if_present(&self) -> Result<()> {
        let merge_head = run_git(&self.root, ["rev-parse", "-q", "--verify", "MERGE_HEAD"])?;
        if merge_head.status.success() {
            run_git_checked(&self.root, ["merge", "--abort"])?;
        }
        Ok(())
    }

    fn ensure_clean_root(&self) -> Result<()> {
        let status = run_git_checked(
            &self.root,
            ["status", "--porcelain", "--untracked-files=no"],
        )?;
        if !status.trim().is_empty() {
            return Err(OcodeError::Git(
                "working tree has uncommitted changes".into(),
            ));
        }
        Ok(())
    }
}

pub fn create_pr(
    repo_root: &Path,
    gh_cli: &str,
    title: &str,
    body: &str,
    base: &str,
    draft: bool,
) -> Result<String> {
    let mut command = Command::new(gh_cli);
    command
        .current_dir(repo_root)
        .args([
            "pr", "create", "--base", base, "--title", title, "--body", body,
        ])
        .env("GH_PROMPT_DISABLED", "1");
    if draft {
        command.arg("--draft");
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(OcodeError::Git(format!(
            "{gh_cli} pr create failed: {}",
            stderr_message(&output)
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let url = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty());
    match url {
        Some(url) => Ok(url.to_string()),
        None => Err(OcodeError::Git(format!(
            "{gh_cli} pr create printed no URL"
        ))),
    }
}

pub fn difft_available() -> bool {
    command_available("difft")
}

fn command_available(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success())
}

fn run_external_diff(worktree: &Path, range: &str, program: &str) -> Result<Option<String>> {
    let external = format!("diff.external={program}");
    let output = Git::with_diff_program(worktree, Some(program))?
        .command()
        .args([
            "-c",
            &external,
            "diff",
            "--ext-diff",
            "--no-textconv",
            range,
            "--",
        ])
        .env("DFT_COLOR", "never")
        .output()?;
    if output.status.success() {
        Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
    } else {
        Ok(None)
    }
}

fn run_git<I, S>(cwd: &Path, args: I) -> Result<Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Git::new(cwd)?.output(args)
}

fn run_git_checked<I, S>(cwd: &Path, args: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Git::new(cwd)?.text(args)
}

/// Lets ocode commit on its own branches when git has no identity to use: each missing
/// name or address becomes `ocode`. A configured or detectable identity is kept.
fn with_identity(command: &mut Command, cwd: &Path) -> Result<()> {
    let git = Git::new(cwd)?;
    for role in ["AUTHOR", "COMMITTER"] {
        let ident = format!("GIT_{role}_IDENT");
        if git.output(["var", &ident])?.status.success() {
            continue;
        }
        for (field, key, fallback) in [
            ("NAME", "user.name", "ocode"),
            ("EMAIL", "user.email", "ocode@localhost"),
        ] {
            let variable = format!("GIT_{role}_{field}");
            let set = std::env::var_os(&variable).is_some_and(|value| !value.is_empty())
                || git.query(["config", "--get", key])?.is_some();
            if !set {
                command.env(variable, fallback);
            }
        }
    }
    Ok(())
}

fn merge_error(output: &Output, overlap: &[String]) -> OcodeError {
    let message = stderr_message(output);
    if overlap.is_empty() {
        OcodeError::Git(message)
    } else {
        OcodeError::Git(format!(
            "{message} (overlapping files: {})",
            overlap.join(", ")
        ))
    }
}

fn parse_lines(output: &str) -> Vec<String> {
    output
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn canonical_or_self(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            canonical_or_self(parent).join(name)
        }
        _ => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    struct TestRepo {
        _dir: TempDir,
        root: PathBuf,
        repo: GitRepo,
    }

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .expect("git command");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn configure_repo(root: &Path, hooks: &Path) {
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);
        git(root, &["config", "commit.gpgsign", "false"]);
        git(root, &["config", "core.autocrlf", "false"]);
        let hooks = hooks.to_str().expect("hooks path");
        git(root, &["config", "core.hooksPath", hooks]);
    }

    fn init_repo() -> TestRepo {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("repo");
        fs::create_dir_all(&root).expect("create repo dir");
        let hooks = dir.path().join("hooks");
        fs::create_dir_all(&hooks).expect("create hooks dir");
        git(&root, &["init", "-q", "-b", "main"]);
        configure_repo(&root, &hooks);
        fs::write(root.join(".gitignore"), ".ocode/\n").expect("write gitignore");
        fs::write(root.join("base.txt"), "base\n").expect("write base");
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", "init"]);
        let repo = GitRepo::open(&root).expect("open repo");
        let root = repo.root().to_path_buf();
        TestRepo {
            _dir: dir,
            root,
            repo,
        }
    }

    fn init_empty_repo() -> TestRepo {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("repo");
        fs::create_dir_all(&root).expect("create repo dir");
        let hooks = dir.path().join("hooks");
        fs::create_dir_all(&hooks).expect("create hooks dir");
        git(&root, &["init", "-q", "-b", "main"]);
        configure_repo(&root, &hooks);
        let repo = GitRepo::open(&root).expect("open repo");
        let root = repo.root().to_path_buf();
        TestRepo {
            _dir: dir,
            root,
            repo,
        }
    }

    fn commit_file(worktree: &Path, name: &str, content: &str, message: &str) -> String {
        fs::write(worktree.join(name), content).expect("write file");
        git(worktree, &["add", "-A"]);
        git(worktree, &["commit", "-qm", message]);
        git(worktree, &["rev-parse", "HEAD"])
    }

    #[test]
    fn open_finds_repository_root_from_subdirectory() {
        let test = init_repo();
        let subdir = test.root.join("nested/dir");
        fs::create_dir_all(&subdir).expect("create subdir");
        let repo = GitRepo::open(&subdir).expect("open from subdir");
        assert_eq!(repo.root(), test.root.as_path());
    }

    #[test]
    fn open_rejects_directory_outside_git_repository() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error = GitRepo::open(dir.path()).expect_err("not a repository");
        assert!(
            matches!(error, OcodeError::Git(_)),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn worktree_add_creates_branch_and_parent_directories() {
        let test = init_repo();
        let path = test.root.join(".ocode/worktrees/agent-1");
        test.repo
            .worktree_add(&path, "ocode/task/agent-1", Some("main"))
            .expect("add worktree");
        assert!(path.join("base.txt").exists());
        assert_eq!(
            git(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "ocode/task/agent-1"
        );
        test.repo
            .worktree_remove(&path, false)
            .expect("remove worktree");
        assert!(!path.exists());
        let branches = git(&test.root, &["branch", "--list", "ocode/task/agent-1"]);
        assert!(branches.contains("ocode/task/agent-1"));
    }

    #[test]
    fn worktree_add_resolves_relative_path_against_repository_root() {
        let test = init_repo();
        test.repo
            .worktree_add(
                Path::new(".ocode/worktrees/relative"),
                "ocode/task/relative",
                None,
            )
            .expect("add worktree");
        let path = test.root.join(".ocode/worktrees/relative");
        assert!(path.exists());
        assert_eq!(
            git(&path, &["rev-parse", "HEAD"]),
            git(&test.root, &["rev-parse", "main"])
        );
    }

    #[test]
    fn worktree_remove_requires_force_for_dirty_worktree() {
        let test = init_repo();
        let path = test.root.join(".ocode/worktrees/dirty");
        test.repo
            .worktree_add(&path, "ocode/task/dirty", Some("main"))
            .expect("add worktree");
        fs::write(path.join("dirty.txt"), "dirty\n").expect("write dirty file");
        let error = test
            .repo
            .worktree_remove(&path, false)
            .expect_err("dirty removal");
        assert!(
            matches!(error, OcodeError::Git(_)),
            "unexpected error: {error}"
        );
        assert!(path.exists());
        test.repo
            .worktree_remove(&path, true)
            .expect("forced removal");
        assert!(!path.exists());
    }

    #[test]
    fn worktree_remove_is_idempotent_for_missing_worktree() {
        let test = init_repo();
        let path = test.root.join(".ocode/worktrees/gone");
        test.repo
            .worktree_remove(&path, false)
            .expect("missing worktree removal");
    }

    #[test]
    fn commit_all_returns_none_for_clean_worktree_and_sha_for_changes() {
        let test = init_repo();
        let path = test.root.join(".ocode/worktrees/commit");
        test.repo
            .worktree_add(&path, "ocode/task/commit", Some("main"))
            .expect("add worktree");
        assert_eq!(
            test.repo.commit_all(&path, "empty").expect("clean commit"),
            None
        );
        fs::write(path.join("new.txt"), "new\n").expect("write file");
        let sha = test
            .repo
            .commit_all(&path, "add new file")
            .expect("dirty commit")
            .expect("commit sha");
        assert_eq!(sha, git(&path, &["rev-parse", "HEAD"]));
        assert_eq!(git(&path, &["status", "--porcelain"]), "");
        assert_eq!(
            test.repo.commit_all(&path, "again").expect("clean commit"),
            None
        );
        fs::write(path.join("new.txt"), "changed\n").expect("write file");
        let next = test
            .repo
            .commit_all(&path, "modify new file")
            .expect("dirty commit")
            .expect("commit sha");
        assert_ne!(next, sha);
        assert_eq!(next, git(&path, &["rev-parse", "HEAD"]));
    }

    #[test]
    fn commit_all_commits_on_unborn_branch() {
        let test = init_empty_repo();
        fs::write(test.root.join("first.txt"), "first\n").expect("write file");
        let sha = test
            .repo
            .commit_all(&test.root, "first commit")
            .expect("commit on unborn branch")
            .expect("commit sha");
        assert_eq!(sha, git(&test.root, &["rev-parse", "HEAD"]));
    }

    #[test]
    fn commits_and_merges_work_without_a_git_identity() {
        let test = init_repo();
        git(&test.root, &["config", "--unset", "user.name"]);
        git(&test.root, &["config", "--unset", "user.email"]);
        // What a Linux machine without a mail domain does.
        git(&test.root, &["config", "user.useConfigOnly", "true"]);
        let path = test.root.join(".ocode/worktrees/anonymous");
        test.repo
            .worktree_add(&path, "ocode/task/anonymous", Some("main"))
            .expect("add worktree");
        fs::write(path.join("new.txt"), "new\n").expect("write file");
        test.repo
            .commit_all(&path, "add file")
            .expect("commit without identity");
        assert_eq!(
            git(&path, &["log", "-1", "--format=%an <%ae> %cn <%ce>"]),
            "ocode <ocode@localhost> ocode <ocode@localhost>"
        );
        test.repo
            .merge_branches(
                "ocode/task/integration",
                &["ocode/task/anonymous".to_string()],
                "main",
            )
            .expect("merge without identity");
        assert_eq!(
            git(&test.root, &["log", "-1", "--format=%an %cn"]),
            "ocode ocode"
        );

        // A half configured identity keeps the part that is there.
        git(&test.root, &["config", "user.name", "Somebody"]);
        fs::write(path.join("more.txt"), "more\n").expect("write file");
        test.repo.commit_all(&path, "more").expect("commit");
        assert_eq!(
            git(&path, &["log", "-1", "--format=%an <%ae>"]),
            "Somebody <ocode@localhost>"
        );
    }

    #[test]
    fn changed_files_lists_branch_changes_since_base_only() {
        let test = init_repo();
        let path = test.root.join(".ocode/worktrees/changes");
        test.repo
            .worktree_add(&path, "ocode/task/changes", Some("main"))
            .expect("add worktree");
        assert_eq!(
            test.repo
                .changed_files(&path, "main")
                .expect("clean changes"),
            Vec::<String>::new()
        );
        commit_file(&path, "base.txt", "branch edit\n", "edit base");
        commit_file(&path, "added.txt", "added\n", "add file");
        commit_file(&test.root, "main-only.txt", "main\n", "main change");
        let mut files = test
            .repo
            .changed_files(&path, "main")
            .expect("branch changes");
        files.sort();
        assert_eq!(files, vec!["added.txt".to_string(), "base.txt".to_string()]);
    }

    #[test]
    fn diff_falls_back_to_git_when_difft_is_disabled_or_unavailable() {
        let test = init_repo();
        let path = test.root.join(".ocode/worktrees/diff");
        test.repo
            .worktree_add(&path, "ocode/task/diff", Some("main"))
            .expect("add worktree");
        commit_file(&path, "base.txt", "updated\n", "update base");
        let git_diff = test.repo.diff(&path, "main", false).expect("git diff");
        assert!(git_diff.contains("diff --git"));
        assert!(git_diff.contains("+updated"));
        let auto_diff = test.repo.diff(&path, "main", true).expect("auto diff");
        assert!(auto_diff.contains("updated"));
    }

    #[cfg(unix)]
    #[test]
    fn external_diff_returns_none_when_program_fails_or_is_missing() {
        use std::os::unix::fs::PermissionsExt;

        let test = init_repo();
        let path = test.root.join(".ocode/worktrees/ext");
        test.repo
            .worktree_add(&path, "ocode/task/ext", Some("main"))
            .expect("add worktree");
        commit_file(&path, "base.txt", "updated\n", "update base");
        let range = "main...HEAD";
        assert_eq!(
            run_external_diff(&path, range, "ocode-missing-difft").expect("missing program"),
            None
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = dir.path().join("fake-difft");
        fs::write(&fake, "#!/bin/sh\necho fake-diff\nexit 1\n").expect("write fake");
        let mut permissions = fs::metadata(&fake).expect("metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake, permissions).expect("chmod");
        let program = fake.to_str().expect("fake path");
        assert_eq!(
            run_external_diff(&path, range, program).expect("failing difft"),
            None
        );
        fs::write(&fake, "#!/bin/sh\necho fake-diff\nexit 0\n").expect("write fake");
        assert_eq!(
            run_external_diff(&path, range, program).expect("working difft"),
            Some("fake-diff\n".to_string())
        );
    }

    #[test]
    fn command_availability_detects_existing_and_missing_programs() {
        assert!(command_available("git"));
        assert!(!command_available("ocode-definitely-missing-binary"));
        assert_eq!(difft_available(), command_available("difft"));
    }

    #[test]
    fn merge_branches_merges_non_overlapping_branches_into_integration_branch() {
        let test = init_repo();
        let worktrees = test.root.join(".ocode/worktrees");
        let a = worktrees.join("a");
        let b = worktrees.join("b");
        test.repo
            .worktree_add(&a, "ocode/task/a", Some("main"))
            .expect("add a");
        test.repo
            .worktree_add(&b, "ocode/task/b", Some("main"))
            .expect("add b");
        commit_file(&a, "a.txt", "a\n", "add a");
        commit_file(&b, "b.txt", "b\n", "add b");
        let branches = vec!["ocode/task/a".to_string(), "ocode/task/b".to_string()];
        let outcome = test
            .repo
            .merge_branches("ocode/task/integration", &branches, "main")
            .expect("merge branches");
        let MergeOutcome::Merged { branch, sha } = outcome else {
            panic!("expected merged outcome, got {outcome:?}");
        };
        assert_eq!(branch, "ocode/task/integration");
        assert_eq!(sha, git(&test.root, &["rev-parse", "HEAD"]));
        assert_eq!(
            git(&test.root, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "ocode/task/integration"
        );
        assert_eq!(
            fs::read_to_string(test.root.join("a.txt")).expect("read a"),
            "a\n"
        );
        assert_eq!(
            fs::read_to_string(test.root.join("b.txt")).expect("read b"),
            "b\n"
        );
        assert_eq!(
            git(
                &test.root,
                &["rev-list", "--merges", "--count", "main..HEAD"]
            ),
            "2"
        );
    }

    #[test]
    fn merge_branches_merges_overlapping_non_conflicting_changes() {
        let test = init_repo();
        fs::write(test.root.join("lines.txt"), "one\ntwo\nthree\nfour\nfive\n")
            .expect("write lines");
        git(&test.root, &["add", "-A"]);
        git(&test.root, &["commit", "-qm", "add lines"]);
        let a = test.root.join(".ocode/worktrees/overlap-a");
        let b = test.root.join(".ocode/worktrees/overlap-b");
        test.repo
            .worktree_add(&a, "ocode/task/overlap-a", Some("main"))
            .expect("add a");
        test.repo
            .worktree_add(&b, "ocode/task/overlap-b", Some("main"))
            .expect("add b");
        commit_file(&a, "lines.txt", "ONE\ntwo\nthree\nfour\nfive\n", "edit top");
        commit_file(
            &b,
            "lines.txt",
            "one\ntwo\nthree\nfour\nFIVE\n",
            "edit bottom",
        );
        let branches = vec![
            "ocode/task/overlap-a".to_string(),
            "ocode/task/overlap-b".to_string(),
        ];
        let outcome = test
            .repo
            .merge_branches("ocode/task/integration", &branches, "main")
            .expect("merge branches");
        assert!(matches!(outcome, MergeOutcome::Merged { .. }));
        assert_eq!(
            fs::read_to_string(test.root.join("lines.txt")).expect("read lines"),
            "ONE\ntwo\nthree\nfour\nFIVE\n"
        );
    }

    #[test]
    fn merge_branches_returns_conflict_and_aborts_merge_cleanly() {
        let test = init_repo();
        let a = test.root.join(".ocode/worktrees/conflict-a");
        let b = test.root.join(".ocode/worktrees/conflict-b");
        test.repo
            .worktree_add(&a, "ocode/task/conflict-a", Some("main"))
            .expect("add a");
        test.repo
            .worktree_add(&b, "ocode/task/conflict-b", Some("main"))
            .expect("add b");
        commit_file(&a, "base.txt", "from a\n", "a edit");
        commit_file(&b, "base.txt", "from b\n", "b edit");
        let branches = vec![
            "ocode/task/conflict-a".to_string(),
            "ocode/task/conflict-b".to_string(),
        ];
        let outcome = test
            .repo
            .merge_branches("ocode/task/integration", &branches, "main")
            .expect("merge branches");
        let MergeOutcome::Conflict {
            branch,
            files,
            hunks,
        } = outcome
        else {
            panic!("expected conflict outcome, got {outcome:?}");
        };
        assert_eq!(branch, "ocode/task/conflict-b");
        assert_eq!(files, vec!["base.txt".to_string()]);
        assert!(hunks.contains("<<<<<<<"));
        assert!(hunks.contains("from a"));
        assert!(hunks.contains("from b"));
        assert_eq!(
            git(&test.root, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "ocode/task/integration"
        );
        assert_eq!(git(&test.root, &["status", "--porcelain"]), "");
        let merge_head = Command::new("git")
            .arg("-C")
            .arg(&test.root)
            .args(["rev-parse", "-q", "--verify", "MERGE_HEAD"])
            .output()
            .expect("git");
        assert!(!merge_head.status.success());
        assert_eq!(
            fs::read_to_string(test.root.join("base.txt")).expect("read base"),
            "from a\n"
        );
    }

    #[test]
    fn merge_branches_resets_existing_integration_branch_to_base() {
        let test = init_repo();
        git(
            &test.root,
            &["checkout", "-q", "-b", "ocode/task/integration"],
        );
        commit_file(&test.root, "stale.txt", "stale\n", "stale commit");
        git(&test.root, &["checkout", "-q", "main"]);
        let a = test.root.join(".ocode/worktrees/reset-a");
        test.repo
            .worktree_add(&a, "ocode/task/reset-a", Some("main"))
            .expect("add a");
        commit_file(&a, "fresh.txt", "fresh\n", "fresh");
        let branches = vec!["ocode/task/reset-a".to_string()];
        let outcome = test
            .repo
            .merge_branches("ocode/task/integration", &branches, "main")
            .expect("merge branches");
        assert!(matches!(outcome, MergeOutcome::Merged { .. }));
        assert!(!test.root.join("stale.txt").exists());
        assert_eq!(
            fs::read_to_string(test.root.join("fresh.txt")).expect("read fresh"),
            "fresh\n"
        );
    }

    #[test]
    fn merge_branches_with_no_branches_returns_integration_tip() {
        let test = init_repo();
        let outcome = test
            .repo
            .merge_branches("ocode/task/integration", &[], "main")
            .expect("merge empty");
        assert_eq!(
            outcome,
            MergeOutcome::Merged {
                branch: "ocode/task/integration".to_string(),
                sha: git(&test.root, &["rev-parse", "main"]),
            }
        );
    }

    #[test]
    fn merge_branches_rejects_dirty_working_tree() {
        let test = init_repo();
        fs::write(test.root.join("base.txt"), "dirty\n").expect("write dirty");
        let error = test
            .repo
            .merge_branches("ocode/task/integration", &[], "main")
            .expect_err("dirty tree");
        assert!(
            matches!(error, OcodeError::Git(_)),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn merge_branches_errors_when_merge_fails_without_conflict() {
        let test = init_repo();
        let a = test.root.join(".ocode/worktrees/untracked-a");
        test.repo
            .worktree_add(&a, "ocode/task/untracked-a", Some("main"))
            .expect("add a");
        commit_file(&a, "blocked.txt", "branch\n", "add blocked");
        fs::write(test.root.join("blocked.txt"), "untracked\n").expect("write untracked");
        let branches = vec!["ocode/task/untracked-a".to_string()];
        let error = test
            .repo
            .merge_branches("ocode/task/integration", &branches, "main")
            .expect_err("merge should fail");
        assert!(
            matches!(error, OcodeError::Git(_)),
            "unexpected error: {error}"
        );
        let merge_head = Command::new("git")
            .arg("-C")
            .arg(&test.root)
            .args(["rev-parse", "-q", "--verify", "MERGE_HEAD"])
            .output()
            .expect("git");
        assert!(!merge_head.status.success());
        assert_eq!(
            git(&test.root, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "ocode/task/integration"
        );
        assert_eq!(
            fs::read_to_string(test.root.join("blocked.txt")).expect("read blocked"),
            "untracked\n"
        );
    }

    #[test]
    fn cleanup_removes_task_worktrees_and_eligible_branches() {
        let test = init_repo();
        let worktree_dir = test.root.join(".ocode/worktrees");
        git(
            &test.root,
            &["checkout", "-q", "-b", "ocode/task/merged", "main"],
        );
        commit_file(&test.root, "merged.txt", "merged\n", "merged work");
        git(&test.root, &["checkout", "-q", "main"]);
        git(
            &test.root,
            &["merge", "-q", "--no-ff", "--no-edit", "ocode/task/merged"],
        );

        let active = worktree_dir.join("active");
        test.repo
            .worktree_add(&active, "ocode/task/active", Some("main"))
            .expect("add active");
        commit_file(&active, "active.txt", "active\n", "active work");

        let stale = worktree_dir.join("stale");
        test.repo
            .worktree_add(&stale, "ocode/task/stale", Some("main"))
            .expect("add stale");
        commit_file(&stale, "stale.txt", "stale\n", "stale work");
        fs::remove_dir_all(&stale).expect("delete stale directory");

        git(
            &test.root,
            &["checkout", "-q", "-b", "ocode/task/orphan", "main"],
        );
        commit_file(&test.root, "orphan.txt", "orphan\n", "orphan work");
        git(&test.root, &["checkout", "-q", "main"]);

        let outside = test.root.join("outside-worktree");
        test.repo
            .worktree_add(&outside, "ocode/task/outside", Some("main"))
            .expect("add outside");
        commit_file(&outside, "outside.txt", "outside\n", "outside work");

        git(
            &test.root,
            &["checkout", "-q", "-b", "feature/keep", "main"],
        );
        commit_file(&test.root, "feature.txt", "feature\n", "feature work");
        git(&test.root, &["checkout", "-q", "main"]);
        git(
            &test.root,
            &["merge", "-q", "--no-ff", "--no-edit", "feature/keep"],
        );

        git(
            &test.root,
            &["checkout", "-q", "-b", "ocode/task/current", "main"],
        );

        let report = test
            .repo
            .cleanup(Path::new(".ocode/worktrees"))
            .expect("cleanup");
        let CleanupReport {
            mut removed_worktrees,
            mut deleted_branches,
        } = report;
        assert!(!active.exists());
        assert!(!stale.exists());
        assert!(outside.exists());
        removed_worktrees.sort();
        let mut expected_removed = vec![canonical_or_self(&active), canonical_or_self(&stale)];
        expected_removed.sort();
        assert_eq!(removed_worktrees, expected_removed);
        deleted_branches.sort();
        assert_eq!(
            deleted_branches,
            vec![
                "ocode/task/active".to_string(),
                "ocode/task/merged".to_string(),
                "ocode/task/stale".to_string(),
            ]
        );
        let branches = parse_lines(&git(
            &test.root,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
        ));
        assert!(branches.contains(&"feature/keep".to_string()));
        assert!(branches.contains(&"ocode/task/current".to_string()));
        assert!(branches.contains(&"ocode/task/orphan".to_string()));
        assert!(branches.contains(&"ocode/task/outside".to_string()));
        assert!(!branches.contains(&"ocode/task/active".to_string()));
        assert!(!branches.contains(&"ocode/task/merged".to_string()));
        assert!(!branches.contains(&"ocode/task/stale".to_string()));
        assert_eq!(
            git(&test.root, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "ocode/task/current"
        );
    }

    #[test]
    fn cleanup_on_repository_without_commits_returns_empty_report() {
        let test = init_empty_repo();
        let report = test
            .repo
            .cleanup(&test.root.join(".ocode/worktrees"))
            .expect("cleanup");
        assert_eq!(report, CleanupReport::default());
    }

    #[test]
    fn cleanup_with_missing_worktree_dir_still_deletes_merged_branches() {
        let test = init_repo();
        git(
            &test.root,
            &["checkout", "-q", "-b", "ocode/task/merged", "main"],
        );
        commit_file(&test.root, "merged.txt", "merged\n", "merged work");
        git(&test.root, &["checkout", "-q", "main"]);
        git(&test.root, &["merge", "-q", "ocode/task/merged"]);
        let report = test
            .repo
            .cleanup(&test.root.join(".ocode/worktrees"))
            .expect("cleanup");
        assert!(report.removed_worktrees.is_empty());
        assert_eq!(
            report.deleted_branches,
            vec!["ocode/task/merged".to_string()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn create_pr_passes_expected_arguments_and_returns_url() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let args_file = dir.path().join("args.txt");
        let gh = dir.path().join("fake-gh");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n\
             echo 'Creating pull request'\n\
             echo 'https://github.com/example/repo/pull/42'\n",
            args_file.display()
        );
        fs::write(&gh, script).expect("write fake gh");
        let mut permissions = fs::metadata(&gh).expect("metadata").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&gh, permissions).expect("chmod");
        let gh_cli = gh.to_str().expect("gh path");

        let url = create_pr(dir.path(), gh_cli, "Add feature", "Body text", "main", true)
            .expect("create pr");
        assert_eq!(url, "https://github.com/example/repo/pull/42");
        let args = fs::read_to_string(&args_file).expect("read args");
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            vec![
                "pr",
                "create",
                "--base",
                "main",
                "--title",
                "Add feature",
                "--body",
                "Body text",
                "--draft",
            ]
        );

        let ready_url =
            create_pr(dir.path(), gh_cli, "Ready", "Body", "main", false).expect("create pr");
        assert_eq!(ready_url, url);
        let args = fs::read_to_string(&args_file).expect("read args");
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            vec![
                "pr", "create", "--base", "main", "--title", "Ready", "--body", "Body",
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn create_pr_errors_when_gh_exits_nonzero_or_prints_no_url() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let gh = dir.path().join("fake-gh");
        let write_gh = |body: &str| {
            fs::write(&gh, body).expect("write fake gh");
            let mut permissions = fs::metadata(&gh).expect("metadata").permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&gh, permissions).expect("chmod");
        };
        let gh_cli = gh.to_str().expect("gh path");

        write_gh("#!/bin/sh\necho 'no auth' >&2\nexit 1\n");
        let error =
            create_pr(dir.path(), gh_cli, "Title", "Body", "main", false).expect_err("gh failure");
        assert!(
            matches!(error, OcodeError::Git(_)),
            "unexpected error: {error}"
        );
        assert!(error.to_string().contains("no auth"));

        write_gh("#!/bin/sh\nexit 0\n");
        let error =
            create_pr(dir.path(), gh_cli, "Title", "Body", "main", false).expect_err("missing url");
        assert!(
            matches!(error, OcodeError::Git(_)),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn snapshot_and_restore_return_tracked_files_to_the_saved_tree() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "test"]);
        std::fs::write(dir.path().join("note.txt"), "before").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "init"]);
        let repo = GitRepo::open(dir.path()).unwrap();
        let snapshot = repo.snapshot().unwrap().unwrap();
        std::fs::write(dir.path().join("note.txt"), "after").unwrap();
        std::fs::write(dir.path().join("extra.txt"), "new").unwrap();
        repo.restore_snapshot(&snapshot).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
            "before"
        );
    }
}

#[cfg(all(test, unix))]
mod workspace_tests;
