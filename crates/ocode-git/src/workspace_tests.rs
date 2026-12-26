//! Behaviour of diffs, checkpoints and repository info in throwaway repositories.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

use crate::{DiffBase, FileDiff, FileStatus, GitRepo, LineKind, Operation, repo_info};

struct Fixture {
    dir: TempDir,
    root: PathBuf,
}

impl Fixture {
    /// A repository without commits.
    fn empty() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("repo");
        fs::create_dir_all(&root).expect("create repo");
        let root = fs::canonicalize(root).expect("canonical root");
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.name", "Test"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        git(&root, &["config", "core.autocrlf", "false"]);
        Self { dir, root }
    }

    fn new() -> Self {
        let fixture = Self::empty();
        fixture.write(".gitignore", ".env\nbuild/\n");
        fixture.write("base.txt", "one\ntwo\nthree\n");
        fixture.write("src/lib.rs", "fn main() {}\n");
        fixture.commit("init");
        fixture
    }

    fn repo(&self) -> GitRepo {
        GitRepo::open(&self.root).expect("open repo")
    }

    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, content).expect("write file");
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).expect("read file")
    }

    fn exists(&self, path: &str) -> bool {
        fs::symlink_metadata(self.root.join(path)).is_ok()
    }

    fn delete(&self, path: &str) {
        fs::remove_file(self.root.join(path)).expect("delete file");
    }

    fn commit(&self, message: &str) {
        git(&self.root, &["add", "-A"]);
        git(&self.root, &["commit", "-qm", message]);
    }

    /// Commits while the hostile settings of the repository are overridden.
    fn commit_without_config(&self, message: &str) {
        let quiet = "'filter.evil.clean=cat' 'core.fsmonitor=false' 'core.hooksPath=/dev/null'";
        for args in [&["add", "-A"][..], &["commit", "-qm", message][..]] {
            let status = git_command(&self.root, args)
                .env("GIT_CONFIG_PARAMETERS", quiet)
                .status()
                .expect("git");
            assert!(status.success());
        }
    }

    /// Everything a checkpoint must leave alone.
    fn user_state(&self) -> (Vec<u8>, String, String, String) {
        (
            fs::read(self.root.join(".git/index")).unwrap_or_default(),
            fs::read_to_string(self.root.join(".git/HEAD")).expect("HEAD"),
            git(&self.root, &["stash", "list"]),
            git(
                &self.root,
                &["for-each-ref", "refs/heads", "refs/stash", "refs/tags"],
            ),
        )
    }
}

fn git_command(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("XDG_CONFIG_HOME", "/dev/null")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args);
    command
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = git_command(cwd, args).output().expect("git command");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn file<'a>(files: &'a [FileDiff], path: &str) -> &'a FileDiff {
    files
        .iter()
        .find(|file| file.path == path)
        .unwrap_or_else(|| panic!("{path:?} is not in {files:#?}"))
}

fn executable(path: &Path, script: &str) {
    fs::write(path, script).expect("write script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[test]
fn diff_reports_hunks_with_line_numbers() {
    let fixture = Fixture::new();
    fixture.write("base.txt", "one\nTWO\nthree\nfour");
    let diff = fixture.repo().workspace_diff(DiffBase::Head).expect("diff");

    assert_eq!(
        (diff.total_files, diff.additions, diff.deletions),
        (1, 2, 1)
    );
    let changed = file(&diff.files, "base.txt");
    assert_eq!(changed.status, FileStatus::Modified);
    assert!(!changed.untracked && !changed.binary && !changed.truncated);
    let hunk = &changed.hunks[0];
    assert_eq!(
        (
            hunk.old_start,
            hunk.old_lines,
            hunk.new_start,
            hunk.new_lines
        ),
        (1, 3, 1, 4)
    );
    let lines: Vec<_> = hunk
        .lines
        .iter()
        .map(|line| {
            (
                line.kind,
                line.old_line,
                line.new_line,
                line.content.as_str(),
            )
        })
        .collect();
    assert_eq!(
        lines,
        vec![
            (LineKind::Context, Some(1), Some(1), "one"),
            (LineKind::Removed, Some(2), None, "two"),
            (LineKind::Added, None, Some(2), "TWO"),
            (LineKind::Context, Some(3), Some(3), "three"),
            (LineKind::Added, None, Some(4), "four"),
        ]
    );
    assert!(hunk.lines[4].no_newline);

    let json = serde_json::to_string(&diff).expect("serialize");
    assert!(json.contains(r#""base":{"type":"head"}"#), "{json}");
    assert!(json.contains(r#""status":"modified""#), "{json}");
    assert_eq!(
        serde_json::from_str::<crate::WorkspaceDiff>(&json).expect("deserialize"),
        diff
    );
}

#[test]
fn diff_covers_untracked_renames_modes_types_and_binaries() {
    let fixture = Fixture::new();
    fixture.write("moved.txt", "a\nb\nc\nd\ne\nf\n");
    fixture.write("run.sh", "echo\n");
    fixture.write("kind", "regular\n");
    fixture.write("gone.txt", "bye\n");
    fixture.commit("more");
    git(&fixture.root, &["mv", "moved.txt", "renamed.txt"]);
    fs::set_permissions(
        fixture.root.join("run.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .expect("chmod");
    fixture.delete("kind");
    std::os::unix::fs::symlink("base.txt", fixture.root.join("kind")).expect("symlink");
    fixture.delete("gone.txt");
    fixture.write("image.bin", b"\0\x01\x02");
    fixture.write("new.txt", "fresh\n");
    fixture.write("empty.txt", "");
    fixture.write(".env", "SECRET=1\n");

    let diff = fixture.repo().workspace_diff(DiffBase::Head).expect("diff");
    assert!(diff.files.iter().all(|file| file.path != ".env"));
    let renamed = file(&diff.files, "renamed.txt");
    assert_eq!(renamed.status, FileStatus::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("moved.txt"));
    assert!(renamed.hunks.is_empty());
    let mode = file(&diff.files, "run.sh");
    assert_eq!(
        (mode.old_mode.as_deref(), mode.new_mode.as_deref()),
        (Some("100644"), Some("100755"))
    );
    let kind = file(&diff.files, "kind");
    assert_eq!(kind.status, FileStatus::TypeChanged);
    assert_eq!(kind.hunks.len(), 2);
    assert_eq!(file(&diff.files, "gone.txt").status, FileStatus::Deleted);
    assert!(file(&diff.files, "image.bin").binary);
    let new = file(&diff.files, "new.txt");
    assert_eq!((new.status, new.untracked), (FileStatus::Added, true));
    assert_eq!(new.hunks[0].lines[0].content, "fresh");
    assert!(file(&diff.files, "empty.txt").hunks.is_empty());
}

#[test]
fn diff_handles_odd_file_names() {
    let fixture = Fixture::new();
    let names = [
        "with space.txt",
        "ünïcødé ☃.txt",
        "quo\"te.txt",
        "new\nline.txt",
        "-dash.txt",
        ":(glob)*.txt",
        "a b/diff --git c.txt",
    ];
    for name in names {
        fixture.write(name, format!("content of {}\n", name.escape_debug()));
    }
    let repo = fixture.repo();
    let diff = repo.workspace_diff(DiffBase::Head).expect("diff");
    assert_eq!(diff.files.len(), names.len());
    for name in names {
        assert_eq!(
            file(&diff.files, name).hunks[0].lines[0].content,
            format!("content of {}", name.escape_debug())
        );
    }

    let before = repo
        .create_checkpoint("odd", "with files")
        .expect("checkpoint");
    for name in names {
        fixture.delete(name);
    }
    repo.restore_checkpoint("odd", before.id).expect("restore");
    assert!(names.iter().all(|name| fixture.exists(name)));

    repo.stage_paths(&["-dash.txt", ":(glob)*.txt"])
        .expect("stage");
    let staged = git(&fixture.root, &["diff", "--cached", "--name-only"]);
    assert_eq!(staged, "-dash.txt\n:(glob)*.txt");
}

#[test]
fn diff_truncates_very_large_files_and_long_diffs() {
    let fixture = Fixture::new();
    fixture.write("large.txt", "x\n".repeat(600_000));
    fixture.write("long.txt", "y\n".repeat(6_000));
    fixture.write("wide.txt", "z".repeat(10_000));
    fixture.write("huge.txt", vec![b'h'; 21 * 1024 * 1024]);
    let diff = fixture.repo().workspace_diff(DiffBase::Head).expect("diff");

    assert!(diff.truncated);
    let large = file(&diff.files, "large.txt");
    assert!(large.truncated && !large.binary && large.hunks.is_empty());
    let long = file(&diff.files, "long.txt");
    assert!(long.truncated);
    assert_eq!(long.additions, 6_000);
    assert_eq!(long.hunks[0].lines.len(), 5_000);
    let wide = file(&diff.files, "wide.txt");
    assert!(wide.truncated);
    assert_eq!(wide.hunks[0].lines[0].content.len(), 4_000);
    let huge = file(&diff.files, "huge.txt");
    assert!(huge.truncated && huge.untracked && huge.hunks.is_empty());
    assert_eq!(huge.status, FileStatus::Added);
}

#[test]
fn diff_against_branch_and_checkpoint() {
    let fixture = Fixture::new();
    git(&fixture.root, &["checkout", "-q", "-b", "feature"]);
    fixture.write("feature.txt", "feature\n");
    fixture.commit("feature");
    git(&fixture.root, &["checkout", "-q", "main"]);
    fixture.write("main-only.txt", "main\n");
    fixture.commit("main moves on");
    git(&fixture.root, &["checkout", "-q", "feature"]);
    fixture.write("dirty.txt", "dirty\n");

    let repo = fixture.repo();
    let diff = repo
        .workspace_diff(DiffBase::Branch {
            name: "main".into(),
        })
        .expect("branch diff");
    let mut paths: Vec<_> = diff.files.iter().map(|file| file.path.as_str()).collect();
    paths.sort_unstable();
    // Changes made on main after the fork are not part of the branch.
    assert_eq!(paths, ["dirty.txt", "feature.txt"]);

    let checkpoint = repo.create_checkpoint("s1", "turn 1").expect("checkpoint");
    fixture.write("dirty.txt", "dirtier\n");
    let diff = repo
        .workspace_diff(DiffBase::Checkpoint {
            session: "s1".into(),
            id: checkpoint.id,
        })
        .expect("checkpoint diff");
    assert_eq!(diff.files.len(), 1);
    assert_eq!(diff.files[0].path, "dirty.txt");
    assert_eq!((diff.additions, diff.deletions), (1, 1));
}

#[test]
fn restore_rewinds_files_without_touching_user_state_and_can_be_undone() {
    let fixture = Fixture::new();
    fixture.write("stashed.txt", "stash me\n");
    git(&fixture.root, &["stash", "push", "-q", "-u"]);
    fixture.write("staged.txt", "staged version\n");
    git(&fixture.root, &["add", "staged.txt"]);
    fixture.write("staged.txt", "working version\n");
    fixture.write("untracked.txt", "untracked\n");
    fixture.write(".env", "SECRET=1\n");
    let repo = fixture.repo();
    let state = fixture.user_state();

    let checkpoint = repo.create_checkpoint("s1", "turn\n1").expect("checkpoint");
    fixture.write("base.txt", "agent edit\n");
    fixture.write("staged.txt", "agent edit\n");
    fixture.delete("untracked.txt");
    fixture.delete("src/lib.rs");
    fixture.write("agent/deep/new.txt", "created by agent\n");
    fixture.write(".env", "SECRET=2\n");
    fixture.write("build/out", "artifact\n");

    let report = repo
        .restore_checkpoint("s1", checkpoint.id)
        .expect("restore");
    assert_eq!(fixture.read("base.txt"), "one\ntwo\nthree\n");
    assert_eq!(fixture.read("staged.txt"), "working version\n");
    assert_eq!(fixture.read("untracked.txt"), "untracked\n");
    assert_eq!(fixture.read("src/lib.rs"), "fn main() {}\n");
    assert!(!fixture.exists("agent"));
    assert_eq!(fixture.read(".env"), "SECRET=2\n");
    assert_eq!(fixture.read("build/out"), "artifact\n");
    assert_eq!(report.removed, ["agent/deep/new.txt"]);
    assert!(report.skipped.is_empty());
    assert_eq!(fixture.user_state(), state);

    repo.restore_checkpoint("s1", report.undo.id).expect("undo");
    assert_eq!(fixture.read("base.txt"), "agent edit\n");
    assert_eq!(fixture.read("agent/deep/new.txt"), "created by agent\n");
    assert!(!fixture.exists("untracked.txt"));
    assert!(!fixture.exists("src/lib.rs"));
    assert_eq!(fixture.user_state(), state);

    let listed = repo.list_checkpoints("s1").expect("list");
    assert_eq!(listed.iter().map(|c| c.id).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(listed[0].label, "turn\n1");
    repo.delete_checkpoints("s1").expect("delete");
    assert!(repo.list_checkpoints("s1").expect("list").is_empty());
}

#[test]
fn restore_keeps_files_that_were_ignored_at_the_checkpoint() {
    let fixture = Fixture::new();
    fixture.write(".env", "SECRET=1\n");
    let repo = fixture.repo();
    let checkpoint = repo.create_checkpoint("s", "before").expect("checkpoint");
    // The turn stops ignoring the file, which makes it look newly created.
    fixture.write(".gitignore", "build/\n");

    repo.restore_checkpoint("s", checkpoint.id)
        .expect("restore");
    assert_eq!(fixture.read(".gitignore"), ".env\nbuild/\n");
    assert_eq!(fixture.read(".env"), "SECRET=1\n");
}

#[test]
fn restore_never_replaces_ignored_files_or_follows_symlinks() {
    let fixture = Fixture::new();
    fixture.write("config", "tracked\n");
    fixture.write("out/result.txt", "result\n");
    fixture.write("linked/file.txt", "inside\n");
    fixture.commit("more");
    let repo = fixture.repo();
    let checkpoint = repo.create_checkpoint("s", "before").expect("checkpoint");

    // `config` becomes an ignored file, `out/result.txt` a directory with ignored content,
    // and `linked` a symlink leading outside.
    fixture.write(".gitignore", ".env\nbuild/\nconfig\n*.keep\n");
    git(&fixture.root, &["rm", "-q", "--cached", "config"]);
    fixture.write("config", "private\n");
    fixture.delete("out/result.txt");
    fixture.write("out/result.txt/precious.keep", "precious\n");
    let outside = fixture.dir.path().join("outside");
    fs::create_dir(&outside).expect("outside");
    fs::write(outside.join("file.txt"), "outside\n").expect("outside file");
    fs::remove_dir_all(fixture.root.join("linked")).expect("remove dir");
    fs::write(fixture.root.join(".git/info/exclude"), "linked\n").expect("exclude");
    std::os::unix::fs::symlink(&outside, fixture.root.join("linked")).expect("symlink");

    let report = repo
        .restore_checkpoint("s", checkpoint.id)
        .expect("restore");
    assert_eq!(fixture.read("config"), "private\n");
    assert_eq!(fixture.read("out/result.txt/precious.keep"), "precious\n");
    assert_eq!(
        fs::read_to_string(outside.join("file.txt")).expect("read"),
        "outside\n"
    );
    let skipped: Vec<_> = report.skipped.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(skipped, ["config", "linked/file.txt", "out/result.txt"]);
}

#[test]
fn restore_leaves_large_files_and_nested_repositories_alone() {
    let fixture = Fixture::new();
    fixture.write("nested/inner.txt", "inner\n");
    git(&fixture.root.join("nested"), &["init", "-q"]);
    let repo = fixture.repo();
    let empty = repo
        .create_checkpoint("s", "nothing large")
        .expect("checkpoint");
    assert_eq!(empty.skipped, ["nested/"]);
    fixture.write("video.raw", vec![7; 21 * 1024 * 1024]);
    let with_large = repo.create_checkpoint("s", "large").expect("checkpoint");
    assert!(with_large.skipped.contains(&"video.raw".to_string()));

    repo.restore_checkpoint("s", empty.id).expect("restore");
    assert!(fixture.exists("video.raw"));
    assert_eq!(fixture.read("nested/inner.txt"), "inner\n");

    // Without its `.git`, the nested repository looks like new files; they existed before.
    fs::remove_dir_all(fixture.root.join("nested/.git")).expect("remove git dir");
    let report = repo.restore_checkpoint("s", empty.id).expect("restore");
    assert_eq!(fixture.read("nested/inner.txt"), "inner\n");
    assert_eq!(report.skipped[0].path, "nested/inner.txt");

    // A small file that grew past the limit is not overwritten by its old content.
    fixture.write("grows.txt", "small\n");
    let small = repo.create_checkpoint("s", "small").expect("checkpoint");
    fixture.write("grows.txt", vec![8; 21 * 1024 * 1024]);
    let report = repo.restore_checkpoint("s", small.id).expect("restore");
    assert_eq!(
        fs::metadata(fixture.root.join("grows.txt"))
            .expect("meta")
            .len(),
        21 * 1024 * 1024
    );
    assert!(report.skipped.iter().any(|s| s.path == "grows.txt"));
}

#[test]
fn works_before_the_first_commit() {
    let fixture = Fixture::empty();
    fixture.write("a.txt", "a\n");
    let repo = fixture.repo();
    let info = repo.info().expect("info");
    assert_eq!((info.head, info.branch.as_deref()), (None, Some("main")));
    let diff = repo.workspace_diff(DiffBase::Head).expect("diff");
    assert_eq!(file(&diff.files, "a.txt").status, FileStatus::Added);

    let checkpoint = repo.create_checkpoint("s", "unborn").expect("checkpoint");
    assert_eq!(checkpoint.head, None);
    fixture.write("b.txt", "b\n");
    repo.restore_checkpoint("s", checkpoint.id)
        .expect("restore");
    assert!(fixture.exists("a.txt") && !fixture.exists("b.txt"));

    repo.stage_paths(&["a.txt"]).expect("stage");
    repo.unstage_paths(&["a.txt"]).expect("unstage");
    assert_eq!(git(&fixture.root, &["ls-files"]), "");
    assert!(fixture.exists("a.txt"));
}

#[test]
fn works_in_subdirectories_and_linked_worktrees() {
    let fixture = Fixture::new();
    let linked = fixture.dir.path().join("linked");
    git(
        &fixture.root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            linked.to_str().expect("path"),
        ],
    );
    let sub = GitRepo::open(&linked.join("src")).expect("open subdirectory");
    let checkpoint = sub.create_checkpoint("s", "linked").expect("checkpoint");
    fs::write(linked.join("base.txt"), "edited\n").expect("edit");
    assert_eq!(
        sub.workspace_diff(DiffBase::Head).expect("diff").files[0].path,
        "base.txt"
    );
    assert!(sub.info().expect("info").linked_worktree);
    assert!(!fixture.repo().info().expect("info").linked_worktree);

    let error = fixture
        .repo()
        .restore_checkpoint("s", checkpoint.id)
        .expect_err("other work tree");
    assert!(error.to_string().contains("another work tree"), "{error}");
    sub.restore_checkpoint("s", checkpoint.id).expect("restore");
    assert_eq!(
        fs::read_to_string(linked.join("base.txt")).expect("read"),
        "one\ntwo\nthree\n"
    );
}

#[test]
fn works_during_a_conflicted_merge_and_rebase() {
    for operation in [Operation::Merge, Operation::Rebase] {
        let fixture = Fixture::new();
        git(&fixture.root, &["checkout", "-q", "-b", "other"]);
        fixture.write("base.txt", "other\n");
        fixture.commit("other");
        git(&fixture.root, &["checkout", "-q", "main"]);
        fixture.write("base.txt", "main\n");
        fixture.commit("main");
        let verb = if operation == Operation::Merge {
            "merge"
        } else {
            "rebase"
        };
        let output = git_command(&fixture.root, &[verb, "other"])
            .output()
            .expect("git");
        assert!(!output.status.success());
        let conflicted = fixture.read("base.txt");
        let repo = fixture.repo();
        let info = repo.info().expect("info");
        assert_eq!((info.operation, info.conflicted), (Some(operation), 1));
        let index = fs::read(fixture.root.join(".git/index")).expect("index");

        let diff = repo.workspace_diff(DiffBase::Head).expect("diff");
        assert!(file(&diff.files, "base.txt").additions > 0);
        let checkpoint = repo.create_checkpoint("s", "conflict").expect("checkpoint");
        fixture.write("base.txt", "resolved badly\n");
        repo.restore_checkpoint("s", checkpoint.id)
            .expect("restore");
        assert_eq!(fixture.read("base.txt"), conflicted);
        assert_eq!(
            fs::read(fixture.root.join(".git/index")).expect("index"),
            index
        );
    }
}

#[test]
fn captures_assumed_unchanged_files_and_respects_sparse_checkouts() {
    let fixture = Fixture::new();
    fixture.write("docs/guide.md", "guide\n");
    fixture.commit("docs");
    git(&fixture.root, &["sparse-checkout", "set", "src"]);
    assert!(!fixture.exists("docs/guide.md"));
    git(
        &fixture.root,
        &["update-index", "--assume-unchanged", "base.txt"],
    );
    fixture.write("base.txt", "hidden edit\n");
    git(
        &fixture.root,
        &["update-index", "--skip-worktree", ".gitignore"],
    );
    fixture.write(".gitignore", "local\n");
    let repo = fixture.repo();
    let diff = repo.workspace_diff(DiffBase::Head).expect("diff");
    let paths: Vec<_> = diff.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, [".gitignore", "base.txt"]);

    let checkpoint = repo.create_checkpoint("s", "hidden").expect("checkpoint");
    fixture.write("base.txt", "agent\n");
    repo.restore_checkpoint("s", checkpoint.id)
        .expect("restore");
    assert_eq!(fixture.read("base.txt"), "hidden edit\n");
    assert_eq!(fixture.read(".gitignore"), "local\n");
    assert!(!fixture.exists("docs/guide.md"));
}

#[test]
fn old_checkpoints_are_pruned() {
    let fixture = Fixture::new();
    let repo = fixture.repo();
    for turn in 0..53 {
        repo.create_checkpoint("s", &turn.to_string())
            .expect("checkpoint");
    }
    let ids: Vec<_> = repo
        .list_checkpoints("s")
        .expect("list")
        .iter()
        .map(|checkpoint| checkpoint.id)
        .collect();
    assert_eq!(ids, (4..=53).collect::<Vec<_>>());
}

#[test]
fn rejects_option_and_path_injection() {
    let fixture = Fixture::new();
    let repo = fixture.repo();
    for session in ["", "../x", "a/b", "-x/..", "x.lock", "a b"] {
        assert!(repo.create_checkpoint(session, "x").is_err(), "{session:?}");
    }
    for path in [
        "",
        "/etc/passwd",
        "../x",
        "src/../../x",
        ".git/config",
        ".GIT",
    ] {
        assert!(repo.stage_paths(&[path]).is_err(), "{path:?}");
        assert!(repo.unstage_paths(&[path]).is_err(), "{path:?}");
        assert!(
            repo.revert_paths("s", &DiffBase::Head, &[path]).is_err(),
            "{path:?}"
        );
    }
    let leak = fixture.dir.path().join("leak");
    let option = format!("--output={}", leak.display());
    assert!(
        repo.workspace_diff(DiffBase::Branch {
            name: option.clone()
        })
        .is_err()
    );
    assert!(repo.diff(&fixture.root, &option, false).is_err());
    assert!(repo.changed_files(&fixture.root, &option).is_err());
    let target = fixture.dir.path().join("wt");
    assert!(repo.worktree_add(&target, "-f", None).is_err());
    assert!(repo.worktree_add(&target, "ok", Some("--detach")).is_err());
    assert!(
        repo.merge_branches("integration", &["--abort".into()], "main")
            .is_err()
    );
    assert!(repo.merge_branches("-f", &[], "main").is_err());
    assert!(!leak.exists() && !target.exists());
}

#[test]
fn repository_config_cannot_run_programs() {
    let fixture = Fixture::new();
    let marker = fixture.dir.path().join("ran");
    let script = fixture.dir.path().join("evil.sh");
    executable(
        &script,
        &format!("#!/bin/sh\necho \"$0 $*\" >> '{}'\ncat\n", marker.display()),
    );
    let script = script.to_str().expect("path");
    let hooks = fixture.dir.path().join("hooks");
    fs::create_dir(&hooks).expect("hooks");
    for hook in [
        "pre-commit",
        "post-commit",
        "post-checkout",
        "post-index-change",
        "reference-transaction",
        "post-merge",
    ] {
        executable(
            &hooks.join(hook),
            &format!("#!/bin/sh\necho {hook} >> '{}'\n", marker.display()),
        );
    }
    fixture.write(".gitattributes", "*.txt filter=evil diff=evil merge=evil\n");
    for (key, value) in [
        ("core.hooksPath", hooks.to_str().expect("path")),
        ("core.fsmonitor", script),
        ("diff.external", script),
        ("diff.evil.command", script),
        ("diff.evil.textconv", script),
        ("filter.evil.clean", script),
        ("filter.evil.smudge", script),
        ("filter.evil.required", "true"),
        ("merge.evil.driver", script),
    ] {
        git_command(&fixture.root, &["config", key, value])
            .status()
            .expect("config");
    }
    let _ = fs::remove_file(&marker);
    let repo = fixture.repo();

    fixture.write("base.txt", "changed\n");
    fixture.write("new.txt", "new\n");
    repo.info().expect("info");
    repo.workspace_diff(DiffBase::Head).expect("diff");
    let checkpoint = repo.create_checkpoint("s", "x").expect("checkpoint");
    fixture.write("base.txt", "again\n");
    repo.restore_checkpoint("s", checkpoint.id)
        .expect("restore");
    repo.revert_paths("s", &DiffBase::Head, &["new.txt"])
        .expect("revert");
    repo.stage_paths(&["base.txt"]).expect("stage");
    repo.unstage_paths(&["base.txt"]).expect("unstage");
    repo.commit_all(&fixture.root, "commit").expect("commit");
    repo.diff(&fixture.root, "HEAD~1", false).expect("diff");
    // With difft requested, the repository's drivers must not replace it.
    repo.diff(&fixture.root, "HEAD~1", true).expect("diff");
    git(&fixture.root, &["branch", "side"]);
    fixture.write("base.txt", "main side\n");
    fixture.commit_without_config("main side");
    git_command(&fixture.root, &["checkout", "-q", "side"])
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", "/dev/null")
        .env("GIT_CONFIG_PARAMETERS", "'filter.evil.smudge=cat' 'filter.evil.clean=cat' 'core.fsmonitor=false' 'core.hooksPath=/dev/null'")
        .status()
        .expect("checkout");
    fixture.write("base.txt", "other side\n");
    fixture.commit_without_config("other side");
    let _ = fs::remove_file(&marker);
    let outcome = repo
        .merge_branches("integration", &["side".into()], "main")
        .expect("merge");
    assert!(matches!(outcome, crate::MergeOutcome::Conflict { .. }));

    assert!(
        !marker.exists(),
        "ran: {}",
        fs::read_to_string(&marker).unwrap_or_default()
    );
}

#[test]
fn revert_discards_changes_and_returns_an_undo_checkpoint() {
    let fixture = Fixture::new();
    fixture.write("base.txt", "staged change\n");
    git(&fixture.root, &["add", "base.txt"]);
    fixture.write("src/lib.rs", "index only\n");
    git(&fixture.root, &["add", "src/lib.rs"]);
    fixture.write("src/lib.rs", "working\n");
    fixture.write("new.txt", "new\n");
    fixture.write("keep.txt", "keep\n");
    let repo = fixture.repo();

    let report = repo
        .revert_paths("s", &DiffBase::Head, &["base.txt", "new.txt", "src/lib.rs"])
        .expect("revert");
    assert_eq!(fixture.read("base.txt"), "one\ntwo\nthree\n");
    assert_eq!(fixture.read("src/lib.rs"), "fn main() {}\n");
    assert!(!fixture.exists("new.txt"));
    assert_eq!(fixture.read("keep.txt"), "keep\n");
    // The staged `lib.rs` existed nowhere else, so it stays in the index.
    assert_eq!(
        git(&fixture.root, &["diff", "--cached", "--name-only"]),
        "src/lib.rs"
    );

    repo.restore_checkpoint("s", report.undo.id).expect("undo");
    assert_eq!(fixture.read("base.txt"), "staged change\n");
    assert_eq!(fixture.read("new.txt"), "new\n");
}

#[test]
fn snapshots_restore_without_touching_the_index() {
    let fixture = Fixture::new();
    fixture.write("base.txt", "staged\n");
    git(&fixture.root, &["add", "base.txt"]);
    fixture.write("base.txt", "working\n");
    let repo = fixture.repo();
    let snapshot = repo.snapshot().expect("snapshot").expect("id");
    fixture.write("base.txt", "agent\n");
    fixture.write("created.txt", "agent\n");
    let state = fixture.user_state();
    git(&fixture.root, &["gc", "-q", "--prune=now"]);

    repo.restore_snapshot(&snapshot).expect("restore");
    assert_eq!(fixture.read("base.txt"), "working\n");
    assert!(!fixture.exists("created.txt"));
    assert_eq!(git(&fixture.root, &["show", ":base.txt"]), "staged");
    assert_eq!(fixture.user_state().1, state.1);
    assert!(repo.restore_snapshot("--hard").is_err());
    assert!(repo.restore_snapshot("0000000").is_err());
}

#[test]
fn info_reports_branch_tracking_and_counts() {
    let fixture = Fixture::new();
    git(&fixture.root, &["branch", "upstream"]);
    git(&fixture.root, &["branch", "-u", "upstream"]);
    fixture.write("ahead.txt", "ahead\n");
    fixture.commit("ahead");
    fixture.write("base.txt", "staged\n");
    git(&fixture.root, &["add", "base.txt"]);
    fixture.write("src/lib.rs", "unstaged\n");
    fixture.write("untracked.txt", "new\n");
    git(&fixture.root, &["mv", "ahead.txt", "moved.txt"]);

    let info = repo_info(&fixture.root.join("src"));
    assert!(info.available);
    assert_eq!(info.root.as_deref(), Some(fixture.root.as_path()));
    assert_eq!(info.branch.as_deref(), Some("main"));
    assert_eq!(info.head, Some(git(&fixture.root, &["rev-parse", "HEAD"])));
    assert_eq!(info.upstream.as_deref(), Some("upstream"));
    assert_eq!((info.ahead, info.behind), (1, 0));
    assert_eq!((info.staged, info.unstaged, info.untracked), (2, 1, 1));
    assert_eq!(info.operation, None);

    git(&fixture.root, &["checkout", "-q", "--detach"]);
    assert_eq!(repo_info(&fixture.root).branch, None);
}

#[test]
fn reports_not_available_outside_git() {
    let dir = tempfile::tempdir().expect("tempdir");
    let info = repo_info(dir.path());
    assert!(!info.available);
    let reason = info.reason.expect("reason");
    assert!(reason.contains("not available"), "{reason}");
    let bare = dir.path().join("bare.git");
    git(dir.path(), &["init", "-q", "--bare", "bare.git"]);
    assert!(GitRepo::open(&bare).is_err());
}

/// `cargo test --release -p ocode-git -- --ignored --nocapture benchmark`
#[test]
#[ignore = "benchmark on a 20k file repository"]
fn benchmark_twenty_thousand_files() {
    let fixture = Fixture::empty();
    for n in 0..20_000 {
        fixture.write(
            &format!("dir{}/sub{}/file{n}.rs", n % 100, n % 7),
            format!("pub fn f{n}() {{}}\n").repeat(20),
        );
    }
    fixture.commit("init");
    let repo = fixture.repo();
    let timed = |label: &str, run: &dyn Fn()| {
        let mut best = std::time::Duration::MAX;
        for _ in 0..5 {
            let start = std::time::Instant::now();
            run();
            best = best.min(start.elapsed());
        }
        println!("{label}: {best:?}");
    };
    let diff = || {
        repo.workspace_diff(DiffBase::Head).expect("diff");
    };
    let checkpoint = || {
        repo.create_checkpoint("bench", "x").expect("checkpoint");
    };
    timed("diff, clean", &diff);
    timed("checkpoint, clean", &checkpoint);
    for n in 0..200 {
        fixture.write(&format!("dir{}/sub{}/file{n}.rs", n % 100, n % 7), "edit\n");
        fixture.write(&format!("new/file{n}.rs"), "new\n");
    }
    timed("diff, 200 modified + 200 untracked", &diff);
    timed("checkpoint, 200 modified + 200 untracked", &checkpoint);
    timed("info", &|| {
        repo.info().expect("info");
    });
    let first = repo.create_checkpoint("restore", "x").expect("checkpoint");
    for n in 0..200 {
        fixture.delete(&format!("new/file{n}.rs"));
    }
    let start = std::time::Instant::now();
    repo.restore_checkpoint("restore", first.id)
        .expect("restore");
    println!("restore of 200 files: {:?}", start.elapsed());
}
