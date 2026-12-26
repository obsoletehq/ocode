//! How this crate runs git: nothing stored in a repository may make it execute a program.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ocode_core::{OcodeError, Result};

/// Variables that would point git at another repository, index or diff program.
const INHERITED: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_NAMESPACE",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
];

/// Git bound to one directory, with the program hooks of its own config switched off.
#[derive(Debug, Clone)]
pub(crate) struct Git {
    cwd: PathBuf,
    overrides: Vec<(String, String)>,
}

impl Git {
    pub(crate) fn new(cwd: &Path) -> Result<Self> {
        Self::with_diff_program(cwd, None)
    }

    /// `diff_program` replaces any diff driver command the repository config defines.
    pub(crate) fn with_diff_program(cwd: &Path, diff_program: Option<&str>) -> Result<Self> {
        let mut git = Self {
            cwd: cwd.to_path_buf(),
            overrides: Vec::new(),
        };
        let output = git.output([
            "config",
            "--show-scope",
            "--null",
            "--get-regexp",
            r"^(filter|merge|diff|gpg)\.",
        ])?;
        // Exit code 1 means no key matched.
        if !output.status.success() && output.status.code() != Some(1) {
            return Err(git_error(&output));
        }
        git.overrides = neutralize(&output.stdout, diff_program);
        Ok(git)
    }

    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.cwd);
        for setting in [
            "core.quotepath=false",
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "core.safecrlf=false",
            "diff.ignoreSubmodules=dirty",
            "advice.addEmbeddedRepo=false",
        ] {
            command.args(["-c", setting]);
        }
        for name in INHERITED {
            command.env_remove(name);
        }
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_LITERAL_PATHSPECS", "1");
        let first = std::env::var("GIT_CONFIG_COUNT")
            .ok()
            .and_then(|count| count.parse::<usize>().ok())
            .unwrap_or(0);
        for (offset, (key, value)) in self.overrides.iter().enumerate() {
            let index = first + offset;
            command
                .env(format!("GIT_CONFIG_KEY_{index}"), key)
                .env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }
        if !self.overrides.is_empty() {
            command.env(
                "GIT_CONFIG_COUNT",
                (first + self.overrides.len()).to_string(),
            );
        }
        #[cfg(test)]
        command
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("XDG_CONFIG_HOME", "/dev/null");
        command
    }

    pub(crate) fn output<I, S>(&self, args: I) -> Result<Output>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Ok(self.command().args(args).output()?)
    }

    /// Standard output of a command that must succeed.
    pub(crate) fn bytes<I, S>(&self, args: I) -> Result<Vec<u8>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        checked(self.output(args)?)
    }

    pub(crate) fn text<I, S>(&self, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        Ok(String::from_utf8_lossy(&self.bytes(args)?).into_owned())
    }

    /// The first line of output, or `None` when the command fails.
    pub(crate) fn query<I, S>(&self, args: I) -> Result<Option<String>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let output = self.output(args)?;
        if !output.status.success() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(text
            .lines()
            .next()
            .map(str::to_string)
            .filter(|line| !line.is_empty()))
    }

    /// The object a revision names. Revisions that look like options are refused.
    pub(crate) fn resolve(&self, revision: &str, kind: &str) -> Result<Option<String>> {
        if revision.starts_with('-') {
            return Err(OcodeError::Git(format!("invalid revision {revision:?}")));
        }
        self.query([
            "rev-parse",
            "--quiet",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{{kind}}}"),
        ])
    }

    pub(crate) fn require_commit(&self, revision: &str) -> Result<String> {
        self.resolve(revision, "commit")?
            .ok_or_else(|| OcodeError::Git(format!("unknown revision {revision:?}")))
    }

    pub(crate) fn require_branch_name(&self, name: &str) -> Result<()> {
        let valid = !name.starts_with('-')
            && self
                .output(["check-ref-format", "--branch", name])?
                .status
                .success();
        if valid {
            Ok(())
        } else {
            Err(OcodeError::Git(format!("invalid branch name {name:?}")))
        }
    }

    /// Runs `command` feeding it `input`.
    pub(crate) fn feed(mut command: Command, input: &[u8]) -> Result<Output> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take();
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || match stdin {
                Some(mut stdin) => stdin.write_all(input),
                None => Ok(()),
            });
            let output = child.wait_with_output()?;
            match writer.join() {
                // A command that failed early closes the pipe; its status says why.
                Ok(Err(error)) if output.status.success() => Err(error.into()),
                Ok(_) => Ok(output),
                Err(_) => Err(OcodeError::Git("writing to git failed".into())),
            }
        })
    }
}

fn neutralize(config: &[u8], diff_program: Option<&str>) -> Vec<(String, String)> {
    let mut overrides = Vec::new();
    let mut fields = config.split(|byte| *byte == 0);
    while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
        if scope != b"local" && scope != b"worktree" {
            continue;
        }
        let entry = String::from_utf8_lossy(entry);
        let (key, value) = entry.split_once('\n').unwrap_or((&entry, ""));
        let Some((section, rest)) = key.split_once('.') else {
            continue;
        };
        let (name, variable) = rest.rsplit_once('.').unwrap_or(("", rest));
        match (section, variable) {
            ("filter", "clean" | "smudge" | "process") if !is_git_lfs(value) => {
                overrides.push((key.to_string(), String::new()));
                overrides.push((format!("filter.{name}.required"), "false".into()));
            }
            // A failing driver reports a conflict; an empty one would silently keep one side.
            ("merge", "driver") => overrides.push((key.to_string(), "false".into())),
            ("diff", "command") => {
                if let Some(program) = diff_program {
                    overrides.push((key.to_string(), program.to_string()));
                }
            }
            ("gpg", "program") => {
                overrides.push(("commit.gpgsign".into(), "false".into()));
                overrides.push(("tag.gpgsign".into(), "false".into()));
            }
            _ => {}
        }
    }
    overrides
}

fn is_git_lfs(command: &str) -> bool {
    matches!(
        command,
        "git-lfs clean -- %f"
            | "git-lfs smudge -- %f"
            | "git-lfs smudge --skip -- %f"
            | "git-lfs filter-process"
            | "git-lfs filter-process --skip"
    )
}

pub(crate) fn checked(output: Output) -> Result<Vec<u8>> {
    if !output.status.success() {
        return Err(git_error(&output));
    }
    Ok(output.stdout)
}

pub(crate) fn git_error(output: &Output) -> OcodeError {
    OcodeError::Git(stderr_message(output))
}

pub(crate) fn stderr_message(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let message = stderr.trim();
    if message.is_empty() {
        format!("command exited with {}", output.status)
    } else {
        message.to_string()
    }
}

#[cfg(unix)]
pub(crate) fn os_path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(OsString::from_vec(bytes.to_vec()))
}

#[cfg(not(unix))]
pub(crate) fn os_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsString::from(String::from_utf8_lossy(bytes).into_owned()))
}

/// NUL separated list, the format git reads with `-z --stdin`.
pub(crate) fn nul_list<'a>(items: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut list = Vec::new();
    for item in items {
        list.extend_from_slice(item);
        list.push(0);
    }
    list
}

pub(crate) fn nul_fields(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
}
