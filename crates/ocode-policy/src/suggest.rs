//! The rule offered by "always allow": as narrow as stays useful.

use std::path::Path;

use crate::command::{self, Analysis, GitCall, Node};
use crate::paths;
use crate::rules::{PermissionRule, RuleEffect, escape_pattern, is_command_tool};

/// The rule "always allow" would save, or `None` when no rule should outlive this one approval.
pub fn suggest_rule(tool: &str, subject: &str) -> Option<PermissionRule> {
    if subject.contains(['\n', '\r']) || subject.trim().is_empty() {
        return None;
    }
    let pattern = if is_command_tool(tool) {
        command_pattern(subject)?
    } else if paths::is_protected(Path::new(subject)) {
        return None;
    } else {
        escape_pattern(subject)
    };
    Some(allow(tool, pattern))
}

/// [`suggest_rule`] as the line an approval prompt shows.
pub fn rule_preview(tool: &str, subject: &str) -> Option<String> {
    suggest_rule(tool, subject).map(|rule| rule.render())
}

/// Like [`suggest_rule`], falling back to a rule for exactly this subject.
pub fn always_rule(tool: &str, subject: &str) -> PermissionRule {
    suggest_rule(tool, subject).unwrap_or_else(|| allow(tool, escape_pattern(subject.trim())))
}

fn allow(tool: &str, pattern: String) -> PermissionRule {
    PermissionRule {
        effect: RuleEffect::Allow,
        tool: tool.to_owned(),
        pattern,
    }
}

fn command_pattern(subject: &str) -> Option<String> {
    let analysis = Analysis::new(subject);
    let [node] = analysis.nodes.as_slice() else {
        return None;
    };
    let simple = &node.command;
    let plain = node.inner.is_empty()
        && !analysis.uncertain
        && !command::writes_a_file(simple)
        && simple
            .assigns
            .iter()
            .all(|(name, _)| command::is_safe_assignment(name));
    let protected = simple
        .words
        .iter()
        .any(|word| paths::is_protected(Path::new(&word.text)));
    if !plain || simple.words.is_empty() || (protected && !command::is_read_only(node)) {
        return None;
    }
    let exact = escape_pattern(&command::render(simple));
    Some(prefix_pattern(node).unwrap_or(exact))
}

/// `program sub *` for commands whose remaining arguments cannot make them much worse.
fn prefix_pattern(node: &Node) -> Option<String> {
    let words = &node.command.words;
    let (program, args) = words.split_first()?;
    let name = command::program_name(&program.text);
    if command::is_destructive(&node.command)
        || program.text.contains(['/', '\\'])
        || words.iter().any(|word| {
            word.dynamic || word.text.starts_with(['/', '~']) || word.text.contains("..")
        })
    {
        return None;
    }
    let bare = |index: usize| {
        args.get(index)
            .map(|word| word.text.as_str())
            .filter(|text| {
                text.chars()
                    .next()
                    .is_some_and(|first| first.is_ascii_alphabetic())
                    && text
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || "-_:".contains(ch))
            })
    };
    let prefix = match name.as_str() {
        "rm" | "mv" | "cp" | "chmod" | "chown" | "kill" | "curl" | "wget" | "nc" | "ssh"
        | "scp" | "sftp" | "telnet" | "sh" | "bash" | "zsh" | "python" | "python3" | "node"
        | "ruby" | "perl" | "awk" | "sed" | "find" | "fd" | "xargs" | "env" | "sudo" | "doas"
        | "eval" | "source" | "." | "tee" | "ln" | "truncate" => return None,
        "git" => {
            let git = GitCall::new(args);
            if git.overrides_config || bare(0) != Some(git.subcommand) {
                return None;
            }
            if !matches!(
                git.subcommand,
                "status"
                    | "log"
                    | "diff"
                    | "show"
                    | "add"
                    | "commit"
                    | "blame"
                    | "rev-parse"
                    | "ls-files"
                    | "describe"
            ) {
                return None;
            }
            format!("git {}", git.subcommand)
        }
        "gh" => {
            let (group, action) = (bare(0)?, bare(1)?);
            if !matches!(action, "view" | "list" | "status" | "diff" | "checks") {
                return None;
            }
            format!("gh {group} {action}")
        }
        "cargo" | "npm" | "pnpm" | "yarn" | "go" | "docker" | "kubectl" | "make" | "just" => {
            let sub = bare(0)?;
            if sub == "run" && name != "cargo" {
                format!("{name} run {}", bare(1)?)
            } else if matches!(sub, "publish" | "exec" | "dlx" | "push" | "delete" | "rm") {
                return None;
            } else {
                format!("{name} {sub}")
            }
        }
        _ if command::is_read_only(node) => name.clone(),
        _ => format!("{name} {}", bare(0)?),
    };
    Some(format!("{prefix} *"))
}
