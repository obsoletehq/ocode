//! Approval guard: permission modes, rules, command and path checks, and env scrubbing.

mod command;
mod paths;
mod rules;
mod shell;
mod suggest;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ocode_config::PolicyConfig;
use ocode_core::{ApprovalCategory, PolicyMode};

use command::{Analysis, GitCall, Node};
use shell::Simple;

pub use rules::{
    PermissionRule, RuleEffect, append_rule, evaluate as evaluate_rules, load_rules, parse_rules,
    rules_path, wildcard_match,
};
pub use suggest::{always_rule, rule_preview, suggest_rule};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    Ask(ApprovalCategory, String),
    Deny(String),
}

#[derive(Debug)]
pub struct PolicyEngine {
    config: PolicyConfig,
    workspace_root: PathBuf,
    secret_env_keys: Vec<String>,
    rules: Mutex<Vec<PermissionRule>>,
    /// Whether the project's permission file may allow things.
    trusted: bool,
    /// The rules this user saved for the project, outside the repository.
    saved: PathBuf,
    mode: Mutex<PolicyMode>,
}

/// Config rules, the project's permission file, then the user's saved ones; the last match wins.
/// An untrusted project's file only adds questions, which yield to the user's rules, and refusals,
/// which do not.
fn layered_rules(
    config: &PolicyConfig,
    root: &Path,
    trusted: bool,
    saved: &Path,
) -> Vec<PermissionRule> {
    let mut project = load_rules(root);
    let mut rules = Vec::new();
    let mut refusals = Vec::new();
    if !trusted {
        refusals = project.clone();
        refusals.retain(|rule| rule.effect == RuleEffect::Deny);
        project.retain(|rule| rule.effect == RuleEffect::Ask);
        rules.append(&mut project);
    }
    rules.extend(
        config
            .rules
            .iter()
            .filter_map(|raw| PermissionRule::parse(raw).ok()),
    );
    rules.append(&mut project);
    rules.extend(rules::load_rules_file(saved));
    rules.append(&mut refusals);
    rules
}

fn plan_refusal(what: &str) -> PolicyDecision {
    PolicyDecision::Deny(format!(
        "plan mode is active, so only reading is possible and {what} was not run. Do not retry \
         or work around this: finish investigating with read-only tools and present your plan; \
         the user switches the mode when they want it carried out."
    ))
}

impl PolicyEngine {
    pub fn new(
        config: PolicyConfig,
        workspace_root: PathBuf,
        secret_env_keys: Vec<String>,
    ) -> Self {
        let root = paths::resolve(&workspace_root);
        let trusted = ocode_config::trust::is_trusted(&root);
        let saved =
            ocode_config::trust::user_rules_path(&ocode_config::trust::user_rules_dir(), &root);
        Self {
            rules: Mutex::new(layered_rules(&config, &root, trusted, &saved)),
            mode: Mutex::new(config.mode),
            config,
            workspace_root: root,
            secret_env_keys,
            trusted,
            saved,
        }
    }

    /// Keeps saved rules under `dir` instead of the global ocode directory.
    pub fn with_rule_store(mut self, dir: &Path) -> Self {
        self.saved = ocode_config::trust::user_rules_path(dir, &self.workspace_root);
        self.reload_rules();
        self
    }

    /// Overrides what the trust record says about the project, for a grant made this run only.
    pub fn with_project_trust(mut self, trusted: bool) -> Self {
        self.trusted = trusted;
        self.reload_rules();
        self
    }

    fn reload_rules(&mut self) {
        self.rules = Mutex::new(layered_rules(
            &self.config,
            &self.workspace_root,
            self.trusted,
            &self.saved,
        ));
    }

    pub fn allow_always(&self, rule: &PermissionRule) -> Result<(), String> {
        append_rule(&self.saved, rule)?;
        self.rules
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(rule.clone());
        Ok(())
    }

    fn rules(&self) -> Vec<PermissionRule> {
        self.rules
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn mode(&self) -> PolicyMode {
        *self.mode.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Takes effect for every check made after the call, including in a running session.
    pub fn set_mode(&self, mode: PolicyMode) {
        *self.mode.lock().unwrap_or_else(|error| error.into_inner()) = mode;
    }

    pub fn is_bypass(&self) -> bool {
        self.mode() == PolicyMode::Bypass
    }

    pub fn approval_timeout_ms(&self) -> u64 {
        self.config.approval_timeout_ms
    }

    fn denies_apply(&self, mode: PolicyMode) -> bool {
        !(mode == PolicyMode::Bypass && self.config.ignore_deny_on_bypass)
    }

    /// The one place a decision meets the mode: bypass never asks.
    fn settle(mode: PolicyMode, decision: PolicyDecision) -> PolicyDecision {
        match decision {
            PolicyDecision::Ask(..) if mode == PolicyMode::Bypass => PolicyDecision::Allow,
            other => other,
        }
    }

    pub fn check_path(&self, path: &Path, write: bool) -> PolicyDecision {
        self.check_path_for(if write { "write" } else { "read" }, path, write)
    }

    fn absolute(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace_root.join(path)
        }
    }

    /// The path as rules see it: relative inside the workspace, fully resolved outside.
    pub fn path_subject(&self, path: &Path) -> String {
        let resolved = paths::resolve(&self.absolute(path));
        match paths::relative_to(&resolved, &self.workspace_root) {
            Some(relative) if !relative.as_os_str().is_empty() => {
                relative.to_string_lossy().into_owned()
            }
            Some(_) => ".".into(),
            None => resolved.to_string_lossy().into_owned(),
        }
    }

    pub fn check_path_for(&self, tool: &str, path: &Path, write: bool) -> PolicyDecision {
        let mode = self.mode();
        Self::settle(mode, self.judge_path(mode, tool, path, write))
    }

    fn judge_path(&self, mode: PolicyMode, tool: &str, path: &Path, write: bool) -> PolicyDecision {
        let subject = self.path_subject(path);
        let written = path.to_string_lossy();
        let rules = self.rules();
        let resolved_effect = path_effect(&rules, tool, &subject);
        let written_effect = path_effect(&rules, tool, &written);
        let effects = [resolved_effect, written_effect];
        if effects.contains(&Some(RuleEffect::Deny)) && self.denies_apply(mode) {
            return PolicyDecision::Deny(format!("permission rule denied: {tool}: {subject}"));
        }
        if write && mode == PolicyMode::Plan {
            return plan_refusal(&format!("the edit of {subject}"));
        }
        let joined = self.absolute(path);
        let resolved = paths::resolve(&joined);
        if write && (paths::is_protected(&resolved) || paths::is_protected(&joined)) {
            return PolicyDecision::Ask(
                ApprovalCategory::PermissionRule,
                format!("writing a protected file requires approval: {subject}"),
            );
        }
        if effects.contains(&Some(RuleEffect::Ask)) {
            return PolicyDecision::Ask(
                ApprovalCategory::PermissionRule,
                format!("permission rule requires approval: {tool}: {subject}"),
            );
        }
        if resolved_effect == Some(RuleEffect::Allow) {
            return PolicyDecision::Allow;
        }
        if write && mode == PolicyMode::Ask {
            return PolicyDecision::Ask(
                ApprovalCategory::PermissionRule,
                format!("ask mode: {tool} {subject}"),
            );
        }
        if paths::relative_to(&resolved, &self.workspace_root).is_some() {
            return PolicyDecision::Allow;
        }
        let category = if write {
            ApprovalCategory::WriteOutside
        } else {
            ApprovalCategory::OutsideWorktree
        };
        PolicyDecision::Ask(
            category,
            format!(
                "path {} resolves outside workspace {}",
                path.display(),
                resolved.display()
            ),
        )
    }

    pub fn check_command(&self, command: &str) -> PolicyDecision {
        self.check_command_for("shell", command)
    }

    pub fn check_command_for(&self, tool: &str, command: &str) -> PolicyDecision {
        self.check_command_in(tool, command, &self.workspace_root)
    }

    /// Like [`Self::check_command_for`], resolving relative paths against `cwd`.
    pub fn check_command_in(&self, tool: &str, command: &str, cwd: &Path) -> PolicyDecision {
        let mode = self.mode();
        Self::settle(mode, self.judge_command(mode, tool, command, cwd))
    }

    fn judge_command(
        &self,
        mode: PolicyMode,
        tool: &str,
        command: &str,
        cwd: &Path,
    ) -> PolicyDecision {
        let analysis = Analysis::new(command);
        let all = analysis.all();
        let rules = self.rules();
        let cwd = paths::resolve(&self.absolute(cwd));
        if self.denies_apply(mode) {
            if let Some(entry) = self.config.deny_commands.iter().find(|entry| {
                all.iter()
                    .any(|node| command::matches_entry(entry, &node.command))
            }) {
                return PolicyDecision::Deny(format!(
                    "command matches deny_commands entry {entry:?}"
                ));
            }
            if analysis.too_deep {
                return PolicyDecision::Deny("command nesting is too deep".into());
            }
        }
        let whole = restrictive_effect(&rules, tool, command);
        let effects: Vec<Option<RuleEffect>> = all
            .iter()
            .flat_map(|node| command::rule_forms(&node.command))
            .map(|form| restrictive_effect(&rules, tool, &form))
            .chain([whole])
            .collect();
        if effects.contains(&Some(RuleEffect::Deny)) && self.denies_apply(mode) {
            return PolicyDecision::Deny(format!("permission rule denied: {tool}: {command}"));
        }
        if mode == PolicyMode::Plan
            && (analysis.uncertain || !analysis.nodes.iter().all(command::is_read_only))
        {
            return plan_refusal(&format!("`{command}`, which is not known to be read-only,"));
        }
        if mode == PolicyMode::Bypass {
            return PolicyDecision::Allow;
        }
        if let Some(reason) = self.protected_write(&analysis, &cwd) {
            return PolicyDecision::Ask(
                ApprovalCategory::PermissionRule,
                format!("writing a protected file requires approval ({reason}): {command}"),
            );
        }
        if effects.contains(&Some(RuleEffect::Ask)) {
            return PolicyDecision::Ask(
                ApprovalCategory::PermissionRule,
                format!("permission rule requires approval: {tool}: {command}"),
            );
        }
        if let Some((category, what)) = analysis
            .nodes
            .iter()
            .find_map(|node| self.node_risk(node, &rules, tool, &cwd))
        {
            return PolicyDecision::Ask(category, format!("{what}: {command}"));
        }
        let allows_anything = last_rule(&rules, tool, command)
            .is_some_and(|rule| rule.pattern == "*" && rule.effect == RuleEffect::Allow);
        if analysis.uncertain && !allows_anything {
            return PolicyDecision::Ask(
                ApprovalCategory::PermissionRule,
                format!("command cannot be fully analyzed and requires approval: {command}"),
            );
        }
        if mode == PolicyMode::Ask && !analysis.nodes.iter().all(|n| covered(n, &rules, tool)) {
            return PolicyDecision::Ask(
                ApprovalCategory::PermissionRule,
                format!("ask mode: {tool}: {command}"),
            );
        }
        PolicyDecision::Allow
    }

    fn protected_write(&self, analysis: &Analysis, cwd: &Path) -> Option<String> {
        let all = analysis.all();
        let protected = |text: &str| {
            paths::candidates(text).any(|candidate| {
                let joined = cwd.join(candidate);
                paths::is_protected(&joined) || paths::is_protected(&paths::resolve(&joined))
            })
        };
        let changes_something = !analysis.nodes.iter().all(command::is_read_only);
        for node in &all {
            let simple = &node.command;
            if let Some(redirect) = simple
                .redirects
                .iter()
                .find(|r| r.writes() && protected(&r.target.text))
            {
                return Some(redirect.target.text.clone());
            }
            if changes_git_config(simple) {
                return Some("git config".into());
            }
            let enters = simple
                .words
                .first()
                .is_some_and(|w| matches!(w.text.as_str(), "cd" | "pushd"));
            if (enters && changes_something) || (!node.transparent && !command::is_read_only(node))
            {
                let found = simple
                    .words
                    .iter()
                    .skip(1)
                    .chain(simple.assigns.iter().map(|(_, value)| value))
                    .find(|word| protected(&word.text));
                if let Some(word) = found {
                    return Some(word.text.clone());
                }
            }
        }
        None
    }

    /// The first risk in a command tree that no allow rule covers.
    fn node_risk(
        &self,
        node: &Node,
        rules: &[PermissionRule],
        tool: &str,
        cwd: &Path,
    ) -> Option<(ApprovalCategory, String)> {
        if allowed_by_rule(&node.command, rules, tool) {
            return None;
        }
        self.own_risk(&node.command, cwd).or_else(|| {
            node.inner
                .iter()
                .find_map(|inner| self.node_risk(inner, rules, tool, cwd))
        })
    }

    fn own_risk(&self, simple: &Simple, cwd: &Path) -> Option<(ApprovalCategory, String)> {
        if command::is_destructive(simple) {
            return Some((
                ApprovalCategory::ShellDestructive,
                "destructive command requires approval".into(),
            ));
        }
        if let Some((program, args)) = simple.words.split_first() {
            let name = command::program_name(&program.text);
            let git = (name == "git").then(|| GitCall::new(args));
            let subcommand = git.as_ref().map(|git| git.subcommand);
            let network = matches!(
                name.as_str(),
                "curl" | "wget" | "nc" | "ncat" | "netcat" | "ssh" | "scp" | "sftp" | "telnet"
            ) || matches!(subcommand, Some("fetch" | "pull" | "clone"));
            if network && !self.config.allow_shell_network {
                return Some((
                    ApprovalCategory::ShellNetwork,
                    "network command requires approval".into(),
                ));
            }
            if subcommand == Some("push") {
                return Some((
                    ApprovalCategory::GitPush,
                    "git push requires approval".into(),
                ));
            }
            if name == "gh"
                && args.first().is_some_and(|word| word.text == "pr")
                && args.get(1).is_some_and(|word| word.text == "create")
            {
                return Some((
                    ApprovalCategory::PrCreate,
                    "creating a pull request requires approval".into(),
                ));
            }
        }
        let goes_home = simple.words.first().is_some_and(|word| word.text == "cd")
            && simple
                .words
                .iter()
                .skip(1)
                .all(|word| matches!(word.text.as_str(), "-" | "-L" | "-P" | "--"));
        if goes_home {
            return Some((
                ApprovalCategory::OutsideWorktree,
                "command leaves the workspace".into(),
            ));
        }
        let program = simple
            .words
            .first()
            .filter(|word| !command::is_system_program(&word.text));
        // echo and printf only print their arguments, so a path among them is not touched.
        let prints = program.is_some_and(|word| matches!(word.text.as_str(), "echo" | "printf"));
        let arguments = if prints { usize::MAX } else { 1 };
        let operands = program
            .into_iter()
            .chain(simple.words.iter().skip(arguments))
            .chain(simple.assigns.iter().map(|(_, value)| value))
            .chain(simple.redirects.iter().map(|redirect| &redirect.target));
        for word in operands {
            if let Some(candidate) = paths::outside(&word.text, cwd, &self.workspace_root) {
                return Some((
                    ApprovalCategory::OutsideWorktree,
                    format!("command references path outside workspace ({candidate})"),
                ));
            }
        }
        None
    }

    /// For tools ocode does not implement itself, such as MCP tools: nothing is known about them.
    pub fn check_external_tool(&self, tool: &str, subject: &str) -> PolicyDecision {
        let mode = self.mode();
        let effect = evaluate_rules(&self.rules(), tool, subject);
        let decision = match effect {
            Some(RuleEffect::Deny) if self.denies_apply(mode) => {
                PolicyDecision::Deny(format!("permission rule denied: {tool}: {subject}"))
            }
            _ if mode == PolicyMode::Plan => plan_refusal(&format!("the tool {tool}")),
            Some(RuleEffect::Allow) => PolicyDecision::Allow,
            _ => PolicyDecision::Ask(
                ApprovalCategory::PermissionRule,
                format!("running {tool} requires approval: {subject}"),
            ),
        };
        Self::settle(mode, decision)
    }

    /// For actions that change something outside the file system, such as computer use.
    pub fn check_mutating_tool(&self, tool: &str) -> PolicyDecision {
        match self.mode() {
            PolicyMode::Plan => plan_refusal(&format!("the tool {tool}")),
            PolicyMode::Ask | PolicyMode::Safe | PolicyMode::Bypass => PolicyDecision::Allow,
        }
    }

    pub fn check_web_access(&self, domain: &str, allow_domains: &[String]) -> PolicyDecision {
        self.check_web_access_for("web_fetch", domain, allow_domains)
    }

    pub fn check_web_access_for(
        &self,
        tool: &str,
        domain: &str,
        allow_domains: &[String],
    ) -> PolicyDecision {
        let mode = self.mode();
        let domain = normalize_domain(domain);
        let listed = allow_domains.iter().any(|entry| {
            let entry = normalize_domain(entry).trim_start_matches("*.").to_owned();
            domain == entry || domain.ends_with(&format!(".{entry}"))
        });
        let decision = match evaluate_rules(&self.rules(), tool, &domain) {
            Some(RuleEffect::Deny) if self.denies_apply(mode) => {
                PolicyDecision::Deny(format!("permission rule denied: {tool}: {domain}"))
            }
            Some(RuleEffect::Allow) => PolicyDecision::Allow,
            None if listed => PolicyDecision::Allow,
            _ => PolicyDecision::Ask(
                ApprovalCategory::WebAccess,
                format!("domain {domain} is not in allow_domains"),
            ),
        };
        Self::settle(mode, decision)
    }

    pub fn scrub_env(&self, env: &mut BTreeMap<String, String>) {
        env.retain(|key, _| {
            !self
                .secret_env_keys
                .iter()
                .any(|secret| secret.eq_ignore_ascii_case(key))
        });
    }
}

/// `shell` and `exec_cmd` run the same commands, so a rule for one holds for both.
fn tool_matches(rule: &PermissionRule, tool: &str) -> bool {
    if rules::is_command_tool(tool) {
        wildcard_match(&rule.tool, "shell") || wildcard_match(&rule.tool, "exec_cmd")
    } else {
        wildcard_match(&rule.tool, tool)
    }
}

/// `git status *` also covers a bare `git status`.
fn pattern_covers(pattern: &str, text: &str) -> bool {
    wildcard_match(pattern, text)
        || pattern
            .strip_suffix(" *")
            .is_some_and(|bare| wildcard_match(bare, text))
}

fn last_rule<'a>(
    rules: &'a [PermissionRule],
    tool: &str,
    text: &str,
) -> Option<&'a PermissionRule> {
    rules
        .iter()
        .rev()
        .find(|rule| tool_matches(rule, tool) && pattern_covers(&rule.pattern, text))
}

fn restrictive_effect(rules: &[PermissionRule], tool: &str, text: &str) -> Option<RuleEffect> {
    last_rule(rules, tool, text)
        .map(|rule| rule.effect)
        .filter(|effect| *effect != RuleEffect::Allow)
}

/// A redirect into a file is only covered by a rule that spells out a redirect.
fn allowed_by_rule(simple: &Simple, rules: &[PermissionRule], tool: &str) -> bool {
    let safe_environment = simple
        .assigns
        .iter()
        .all(|(name, _)| command::is_safe_assignment(name));
    last_rule(rules, tool, &command::render(simple)).is_some_and(|rule| {
        rule.effect == RuleEffect::Allow
            && (rule.pattern == "*"
                || (safe_environment
                    && (!command::writes_a_file(simple) || rule.pattern.contains('>'))))
    })
}

/// Whether ask mode may run this without a question.
fn covered(node: &Node, rules: &[PermissionRule], tool: &str) -> bool {
    if command::is_read_only(node) || allowed_by_rule(&node.command, rules, tool) {
        return true;
    }
    node.transparent
        && !node.inner.is_empty()
        && !command::writes_a_file(&node.command)
        && node
            .command
            .assigns
            .iter()
            .all(|(name, _)| command::is_safe_assignment(name))
        && node.inner.iter().all(|inner| covered(inner, rules, tool))
}

fn changes_git_config(simple: &Simple) -> bool {
    let Some((program, args)) = simple.words.split_first() else {
        return false;
    };
    if command::program_name(&program.text) != "git" {
        return false;
    }
    let git = GitCall::new(args);
    let rest: Vec<&str> = git.rest.iter().map(|word| word.text.as_str()).collect();
    git.subcommand == "config"
        && !command::is_config_read(&rest)
        && rest.iter().filter(|arg| !arg.starts_with('-')).count() > 1
}

fn path_effect(rules: &[PermissionRule], tool: &str, subject: &str) -> Option<RuleEffect> {
    let fold = cfg!(any(target_os = "macos", windows));
    rules
        .iter()
        .rev()
        .find(|rule| {
            if rule.matches(tool, subject) {
                return true;
            }
            // `/tmp/x/*` must keep matching where `/tmp` is itself a link.
            if wildcard_match(&rule.tool, tool)
                && resolve_pattern(&rule.pattern)
                    .is_some_and(|pattern| wildcard_match(&pattern, subject))
            {
                return true;
            }
            fold && rule.effect != RuleEffect::Allow
                && wildcard_match(&rule.tool, tool)
                && wildcard_match(&rule.pattern.to_lowercase(), &subject.to_lowercase())
        })
        .map(|rule| rule.effect)
}

/// An absolute pattern with the directories before its first wildcard resolved.
fn resolve_pattern(pattern: &str) -> Option<String> {
    if !Path::new(pattern).is_absolute() {
        return None;
    }
    let literal = pattern.find(['*', '?', '\\']).unwrap_or(pattern.len());
    let split = pattern[..literal].rfind('/')?;
    let directory = paths::resolve(Path::new(&pattern[..split.max(1)]));
    Some(format!(
        "{}{}",
        directory.to_string_lossy().trim_end_matches('/'),
        &pattern[split..]
    ))
}

fn normalize_domain(domain: &str) -> String {
    domain.trim().trim_end_matches('.').to_ascii_lowercase()
}

#[cfg(all(test, unix))]
mod matrix_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn policy_engine(mode: PolicyMode, root: &Path) -> PolicyEngine {
        let config = PolicyConfig {
            mode,
            ..PolicyConfig::default()
        };
        PolicyEngine::new(
            config,
            root.to_path_buf(),
            vec!["OPENAI_API_KEY".into(), "GITHUB_TOKEN".into()],
        )
    }

    fn workspace() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        (dir, root, outside)
    }

    #[test]
    fn parent_traversal_is_asked_with_category_by_operation() {
        let (_dir, root, _outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        assert!(matches!(
            engine.check_path(Path::new("../outside"), false),
            PolicyDecision::Ask(ApprovalCategory::OutsideWorktree, _)
        ));
        assert!(matches!(
            engine.check_path(Path::new("sub/../../outside/new.txt"), true),
            PolicyDecision::Ask(ApprovalCategory::WriteOutside, _)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn outward_symlink_is_asked_even_for_new_files() {
        use std::os::unix::fs::symlink;
        let (_dir, root, outside) = workspace();
        symlink(&outside, root.join("escape")).unwrap();
        let engine = policy_engine(PolicyMode::Safe, &root);
        assert!(matches!(
            engine.check_path(Path::new("escape/new.txt"), true),
            PolicyDecision::Ask(ApprovalCategory::WriteOutside, _)
        ));
        assert!(matches!(
            engine.check_path(Path::new("escape"), false),
            PolicyDecision::Ask(ApprovalCategory::OutsideWorktree, _)
        ));
    }

    #[test]
    fn new_file_under_root_and_existing_files_are_allowed() {
        let (_dir, root, _outside) = workspace();
        std::fs::write(root.join("existing.txt"), "hi").unwrap();
        let engine = policy_engine(PolicyMode::Safe, &root);
        assert_eq!(
            engine.check_path(Path::new("nested/new.txt"), true),
            PolicyDecision::Allow
        );
        assert_eq!(
            engine.check_path(Path::new("existing.txt"), false),
            PolicyDecision::Allow
        );
        assert_eq!(
            engine.check_path(Path::new("."), true),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn write_outside_asks_and_bypass_allows() {
        let (_dir, root, outside) = workspace();
        let target = outside.join("new.txt");
        let safe = policy_engine(PolicyMode::Safe, &root);
        assert!(matches!(
            safe.check_path(&target, true),
            PolicyDecision::Ask(ApprovalCategory::WriteOutside, _)
        ));
        let bypass = policy_engine(PolicyMode::Bypass, &root);
        assert_eq!(bypass.check_path(&target, true), PolicyDecision::Allow);
        assert_eq!(
            bypass.check_path(Path::new("../outside/x"), false),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn deny_commands_are_denied_after_whitespace_normalization() {
        let (_dir, root, _outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        assert!(matches!(
            engine.check_command("rm -rf /"),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            engine.check_command("rm   -rf    /   --no-preserve-root"),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            engine.check_command("sudo   apt install"),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            engine.check_command("git push --force origin main"),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            engine.check_command("echo ok && sudo ls"),
            PolicyDecision::Deny(_)
        ));
    }

    #[test]
    fn deny_commands_match_tokens_not_substrings() {
        let (_dir, root, _outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        assert!(matches!(
            engine.check_command("rm -rf /tmp/build"),
            PolicyDecision::Ask(ApprovalCategory::ShellDestructive, _)
        ));
        assert!(matches!(
            engine.check_command("git push --force-with-lease"),
            PolicyDecision::Ask(ApprovalCategory::GitPush, _)
        ));
        assert_eq!(
            engine.check_command("pseudo command"),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn bypass_keeps_deny_commands_unless_configured_to_ignore() {
        let (_dir, root, _outside) = workspace();
        let bypass = policy_engine(PolicyMode::Bypass, &root);
        assert!(matches!(
            bypass.check_command("sudo ls"),
            PolicyDecision::Deny(_)
        ));
        assert_eq!(bypass.check_command("rm -rf build"), PolicyDecision::Allow);
        let config = PolicyConfig {
            mode: PolicyMode::Bypass,
            ignore_deny_on_bypass: true,
            ..PolicyConfig::default()
        };
        let relaxed = PolicyEngine::new(config, root.to_path_buf(), Vec::new());
        assert_eq!(relaxed.check_command("sudo ls"), PolicyDecision::Allow);
        assert_eq!(relaxed.check_command("rm -rf /"), PolicyDecision::Allow);
    }

    #[test]
    fn destructive_commands_ask_in_safe_mode() {
        let (_dir, root, _outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        for command in [
            "rm -rf build",
            "rm -fr build",
            "rm -r -f build",
            "dd if=/dev/zero of=disk.img",
            "mkfs.ext4 /dev/sda",
            "chmod -R 777 dir",
            "shutdown -h now",
            "reboot",
            "kill -9 1234",
        ] {
            assert!(
                matches!(
                    engine.check_command(command),
                    PolicyDecision::Ask(ApprovalCategory::ShellDestructive, _)
                ),
                "expected destructive ask for {command:?}"
            );
        }
        for command in ["rm file.txt", "rm -r dir", "chmod 777 file", "kill 1234"] {
            assert_eq!(
                engine.check_command(command),
                PolicyDecision::Allow,
                "{command:?}"
            );
        }
    }

    #[test]
    fn shell_network_asks_unless_allowed_by_config() {
        let (_dir, root, _outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        for command in [
            "curl https://example.com",
            "wget https://example.com/file",
            "nc example.com 80",
            "ssh host uptime",
            "scp a host:b",
            "git fetch origin",
            "git pull origin main",
            "git clone https://example.com/repo",
        ] {
            assert!(
                matches!(
                    engine.check_command(command),
                    PolicyDecision::Ask(ApprovalCategory::ShellNetwork, _)
                ),
                "expected network ask for {command:?}"
            );
        }
        let allowed_config = PolicyConfig {
            allow_shell_network: true,
            ..PolicyConfig::default()
        };
        let allowed = PolicyEngine::new(allowed_config, root.to_path_buf(), Vec::new());
        assert_eq!(
            allowed.check_command("curl https://example.com"),
            PolicyDecision::Allow
        );
        assert_eq!(
            allowed.check_command("git fetch origin"),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn git_push_and_pr_create_ask() {
        let (_dir, root, _outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        assert!(matches!(
            engine.check_command("git push origin main"),
            PolicyDecision::Ask(ApprovalCategory::GitPush, _)
        ));
        assert!(matches!(
            engine.check_command("gh pr create --title test"),
            PolicyDecision::Ask(ApprovalCategory::PrCreate, _)
        ));
        assert_eq!(engine.check_command("gh pr list"), PolicyDecision::Allow);
        assert_eq!(engine.check_command("git status"), PolicyDecision::Allow);
    }

    #[test]
    fn nested_shell_commands_are_checked_recursively() {
        let (_dir, root, _outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        assert!(matches!(
            engine.check_command("sh -c 'curl https://example.com'"),
            PolicyDecision::Ask(ApprovalCategory::ShellNetwork, _)
        ));
        assert!(matches!(
            engine.check_command("bash -lc \"rm -rf build\""),
            PolicyDecision::Ask(ApprovalCategory::ShellDestructive, _)
        ));
        assert!(matches!(
            engine.check_command("sh -c 'git push --force'"),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            engine.check_command("sh -c 'sh -c \"gh pr create\"'"),
            PolicyDecision::Ask(ApprovalCategory::PrCreate, _)
        ));
        assert_eq!(
            engine.check_command("sh -c 'echo hi'"),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn absolute_path_tokens_outside_root_ask() {
        let (_dir, root, outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        let outside_file = outside.join("secret.txt");
        assert!(matches!(
            engine.check_command(&format!("cat {}", outside_file.display())),
            PolicyDecision::Ask(ApprovalCategory::OutsideWorktree, _)
        ));
        let inside_file = root.join("file.txt");
        assert_eq!(
            engine.check_command(&format!("cat {}", inside_file.display())),
            PolicyDecision::Allow
        );
        assert!(matches!(
            engine.check_command("cargo test --target-dir=/tmp/ocode-target"),
            PolicyDecision::Ask(ApprovalCategory::OutsideWorktree, _)
        ));
    }

    #[test]
    fn device_paths_are_not_outside_workspace() {
        let (_dir, root, _outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        assert_eq!(
            engine.check_command("cargo test 2>/dev/null"),
            PolicyDecision::Allow
        );
        assert_eq!(
            engine.check_command("echo hi > /dev/null"),
            PolicyDecision::Allow
        );
        assert_eq!(
            engine.check_command("git status 2>/dev/stderr"),
            PolicyDecision::Allow
        );
        assert!(matches!(
            engine.check_command("cat /dev/sda"),
            PolicyDecision::Ask(ApprovalCategory::OutsideWorktree, _)
        ));
    }

    #[test]
    fn web_access_allows_exact_and_subdomains() {
        let (_dir, root, _outside) = workspace();
        let allow = vec!["docs.rs".to_string(), "github.com".to_string()];
        let engine = policy_engine(PolicyMode::Safe, &root);
        assert_eq!(
            engine.check_web_access("docs.rs", &allow),
            PolicyDecision::Allow
        );
        assert_eq!(
            engine.check_web_access("sub.docs.rs", &allow),
            PolicyDecision::Allow
        );
        assert_eq!(
            engine.check_web_access("DOCS.RS", &allow),
            PolicyDecision::Allow
        );
        assert!(matches!(
            engine.check_web_access("notdocs.rs", &allow),
            PolicyDecision::Ask(ApprovalCategory::WebAccess, _)
        ));
        assert!(matches!(
            engine.check_web_access("evil.com", &allow),
            PolicyDecision::Ask(ApprovalCategory::WebAccess, _)
        ));
        let bypass = policy_engine(PolicyMode::Bypass, &root);
        assert_eq!(
            bypass.check_web_access("evil.com", &allow),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn env_scrub_removes_secret_keys_only() {
        let (_dir, root, _outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        let mut env = BTreeMap::new();
        env.insert("OPENAI_API_KEY".into(), "secret".into());
        env.insert("GITHUB_TOKEN".into(), "token".into());
        env.insert("PATH".into(), "/usr/bin".into());
        engine.scrub_env(&mut env);
        assert!(!env.contains_key("OPENAI_API_KEY"));
        assert!(!env.contains_key("GITHUB_TOKEN"));
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));
    }

    #[test]
    fn mode_and_timeout_accessors_reflect_config() {
        let (_dir, root, _outside) = workspace();
        let config = PolicyConfig {
            approval_timeout_ms: 1234,
            ..PolicyConfig::default()
        };
        let engine = PolicyEngine::new(config, root.to_path_buf(), Vec::new());
        assert!(!engine.is_bypass());
        assert_eq!(engine.approval_timeout_ms(), 1234);
        let bypass = policy_engine(PolicyMode::Bypass, &root);
        assert!(bypass.is_bypass());
    }
    #[test]
    fn allow_rule_skips_shell_risk_approval_and_deny_rule_blocks_edits() {
        let (_dir, root, _outside) = workspace();
        let config = PolicyConfig {
            rules: vec![
                "allow shell: git push *".into(),
                "deny edit: secrets/*".into(),
                "ask edit: src/*".into(),
            ],
            ..PolicyConfig::default()
        };
        let engine = PolicyEngine::new(config, root.to_path_buf(), Vec::new());
        assert_eq!(
            engine.check_command("git push origin main"),
            PolicyDecision::Allow
        );
        assert_eq!(engine.check_command("git status"), PolicyDecision::Allow);
        assert!(matches!(
            engine.check_path_for("edit", Path::new("secrets/key.txt"), true),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            engine.check_path_for("edit", Path::new("src/main.rs"), true),
            PolicyDecision::Ask(ApprovalCategory::PermissionRule, _)
        ));
        assert_eq!(
            engine.check_path_for("read", Path::new("secrets/key.txt"), false),
            PolicyDecision::Allow
        );
        let other = PolicyEngine::new(PolicyConfig::default(), root.to_path_buf(), Vec::new());
        assert!(matches!(
            other.check_command("git push origin main"),
            PolicyDecision::Ask(ApprovalCategory::GitPush, _)
        ));
    }

    #[test]
    fn allow_always_persists_outside_the_repository_for_a_fresh_engine() {
        let (_dir, root, _outside) = workspace();
        let store = tempfile::tempdir().unwrap();
        let config = PolicyConfig::default();
        let engine = PolicyEngine::new(config.clone(), root.to_path_buf(), Vec::new())
            .with_rule_store(store.path());
        assert!(matches!(
            engine.check_command("git push origin main"),
            PolicyDecision::Ask(ApprovalCategory::GitPush, _)
        ));
        let rule = always_rule("shell", "git push origin main");
        assert_eq!(rule.render(), "allow shell: git push origin main");
        engine.allow_always(&rule).unwrap();
        assert_eq!(
            engine.check_command("git push origin main"),
            PolicyDecision::Allow
        );
        assert!(
            !rules_path(&root).exists(),
            "nothing is written to the repository"
        );
        let reloaded =
            PolicyEngine::new(config, root.to_path_buf(), Vec::new()).with_rule_store(store.path());
        assert_eq!(
            reloaded.check_command("git push origin main"),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn config_rules_are_overridden_by_project_rules() {
        let (_dir, root, _outside) = workspace();
        std::fs::create_dir_all(root.join(".ocode")).unwrap();
        std::fs::write(
            rules_path(&root),
            "# project rules
allow shell: git push *
",
        )
        .unwrap();
        let config = PolicyConfig {
            rules: vec!["deny shell: git push *".into()],
            ..PolicyConfig::default()
        };
        let engine =
            PolicyEngine::new(config, root.to_path_buf(), Vec::new()).with_project_trust(true);
        assert_eq!(
            engine.check_command("git push origin main"),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn hard_deny_commands_win_over_allow_rules() {
        let (_dir, root, _outside) = workspace();
        let config = PolicyConfig {
            rules: vec!["allow shell: *".into()],
            ..PolicyConfig::default()
        };
        let engine = PolicyEngine::new(config, root.to_path_buf(), Vec::new());
        assert!(matches!(
            engine.check_command("sudo rm -rf /"),
            PolicyDecision::Deny(_)
        ));
        assert_eq!(
            engine.check_command("git push origin main"),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn web_access_rules_are_evaluated_before_allow_domains() {
        let (_dir, root, _outside) = workspace();
        let config = PolicyConfig {
            rules: vec![
                "allow web_fetch: wttr.in".into(),
                "deny web_fetch: ads.example.com".into(),
            ],
            ..PolicyConfig::default()
        };
        let engine = PolicyEngine::new(config, root.to_path_buf(), Vec::new());
        assert_eq!(
            engine.check_web_access_for("web_fetch", "wttr.in", &[]),
            PolicyDecision::Allow
        );
        assert!(matches!(
            engine.check_web_access_for("web_fetch", "ads.example.com", &[]),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            engine.check_web_access_for("web_fetch", "other.example.com", &[]),
            PolicyDecision::Ask(ApprovalCategory::WebAccess, _)
        ));
        assert!(matches!(
            engine.check_web_access_for("web_search", "wttr.in", &[]),
            PolicyDecision::Ask(ApprovalCategory::WebAccess, _)
        ));
    }

    #[test]
    fn mode_changes_apply_to_later_checks() {
        let (_dir, root, _outside) = workspace();
        let engine = policy_engine(PolicyMode::Safe, &root);
        assert_eq!(engine.check_command("touch x"), PolicyDecision::Allow);
        engine.set_mode(PolicyMode::Ask);
        assert!(matches!(
            engine.check_command("touch x"),
            PolicyDecision::Ask(..)
        ));
        engine.set_mode(PolicyMode::Plan);
        assert_eq!(engine.mode(), PolicyMode::Plan);
        assert!(matches!(
            engine.check_path(Path::new("sub/file"), true),
            PolicyDecision::Deny(_)
        ));
        assert_eq!(
            engine.check_path(Path::new("sub/file"), false),
            PolicyDecision::Allow
        );
    }

    #[test]
    fn an_untrusted_permission_file_cannot_allow_anything() {
        let (_dir, root, _outside) = workspace();
        std::fs::create_dir_all(root.join(".ocode")).unwrap();
        std::fs::write(rules_path(&root), "allow shell: *\ndeny shell: ls *\n").unwrap();
        let untrusted = PolicyEngine::new(PolicyConfig::default(), root.to_path_buf(), Vec::new());
        assert!(matches!(
            untrusted.check_command("git push origin main"),
            PolicyDecision::Ask(ApprovalCategory::GitPush, _)
        ));
        assert!(matches!(
            untrusted.check_command("ls -a"),
            PolicyDecision::Deny(_)
        ));
        let trusted = untrusted.with_project_trust(true);
        assert_eq!(
            trusted.check_command("git push origin main"),
            PolicyDecision::Allow
        );
    }
}
