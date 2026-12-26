//! Approval guard: path canonicalization, command risk heuristics, and env scrubbing.

mod rules;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use ocode_config::PolicyConfig;
use ocode_core::{ApprovalCategory, PolicyMode};

pub use rules::{
    PermissionRule, RuleEffect, always_rule, append_rule, evaluate as evaluate_rules, load_rules,
    parse_rules, rules_path, wildcard_match,
};

const MAX_NESTING_DEPTH: usize = 8;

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
    mode: Mutex<PolicyMode>,
}

impl PolicyEngine {
    pub fn new(
        config: PolicyConfig,
        workspace_root: PathBuf,
        secret_env_keys: Vec<String>,
    ) -> Self {
        let root = canonicalize_path(&workspace_root);
        let mut rules: Vec<PermissionRule> = config
            .rules
            .iter()
            .filter_map(|raw| PermissionRule::parse(raw).ok())
            .collect();
        rules.extend(load_rules(&root));
        Self {
            mode: Mutex::new(config.mode),
            config,
            workspace_root: root,
            secret_env_keys,
            rules: Mutex::new(rules),
        }
    }

    pub fn allow_always(&self, rule: &PermissionRule) -> Result<(), String> {
        append_rule(&self.workspace_root, rule)?;
        if let Ok(mut rules) = self.rules.lock() {
            rules.push(rule.clone());
        }
        Ok(())
    }

    fn rule_decision(&self, tool: &str, subject: &str) -> Option<PolicyDecision> {
        let effect = {
            let rules = self.rules.lock().ok()?;
            evaluate_rules(&rules, tool, subject)?
        };
        Some(match effect {
            RuleEffect::Allow => PolicyDecision::Allow,
            RuleEffect::Ask => PolicyDecision::Ask(
                ApprovalCategory::PermissionRule,
                format!("permission rule requires approval: {tool}: {subject}"),
            ),
            RuleEffect::Deny => {
                PolicyDecision::Deny(format!("permission rule denied: {tool}: {subject}"))
            }
        })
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

    pub fn check_path(&self, path: &Path, write: bool) -> PolicyDecision {
        self.check_path_for(if write { "write" } else { "read" }, path, write)
    }

    pub fn path_subject(&self, path: &Path) -> String {
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace_root.join(path)
        };
        let resolved = canonicalize_path(&joined);
        match resolved.strip_prefix(&self.workspace_root) {
            Ok(relative) if !relative.as_os_str().is_empty() => {
                relative.to_string_lossy().into_owned()
            }
            _ => path.to_string_lossy().into_owned(),
        }
    }

    pub fn check_path_for(&self, tool: &str, path: &Path, write: bool) -> PolicyDecision {
        if write {
            let subject = self.path_subject(path);
            match self.mode() {
                PolicyMode::Plan => {
                    return PolicyDecision::Deny(format!("plan mode is read-only: {subject}"));
                }
                PolicyMode::Ask => match self.rule_decision(tool, &subject) {
                    Some(decision) => return decision,
                    None => {
                        return PolicyDecision::Ask(
                            ApprovalCategory::PermissionRule,
                            format!("ask mode: {tool} {subject}"),
                        );
                    }
                },
                PolicyMode::Safe | PolicyMode::Bypass => {}
            }
        }
        if let Some(decision) = self.rule_decision(tool, &self.path_subject(path)) {
            return decision;
        }
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace_root.join(path)
        };
        let resolved = canonicalize_path(&joined);
        if resolved.starts_with(&self.workspace_root) {
            return PolicyDecision::Allow;
        }
        if self.is_bypass() {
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
        if !(self.is_bypass() && self.config.ignore_deny_on_bypass) {
            let segments = segment_tokens(command);
            if let Some(entry) = self.matching_deny_command(&segments) {
                return PolicyDecision::Deny(format!(
                    "command matches deny_commands entry {entry:?}"
                ));
            }
        }
        let mode = self.mode();
        if mode == PolicyMode::Plan {
            return PolicyDecision::Deny(format!("plan mode does not run commands: {command}"));
        }
        if let Some(decision) = self.rule_decision(tool, command) {
            return decision;
        }
        match (mode, self.check_command_depth(command, 0)) {
            (PolicyMode::Ask, PolicyDecision::Allow) => PolicyDecision::Ask(
                ApprovalCategory::PermissionRule,
                format!("ask mode: {tool}: {command}"),
            ),
            (PolicyMode::Plan | PolicyMode::Ask | PolicyMode::Safe | PolicyMode::Bypass, other) => {
                other
            }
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
        let domain = normalize_domain(domain);
        if let Some(decision) = self.rule_decision(tool, &domain) {
            return decision;
        }
        let allowed = allow_domains.iter().any(|entry| {
            let entry = normalize_domain(entry).trim_start_matches("*.").to_owned();
            domain == entry || domain.ends_with(&format!(".{entry}"))
        });
        if allowed {
            return PolicyDecision::Allow;
        }
        if self.is_bypass() {
            return PolicyDecision::Allow;
        }
        PolicyDecision::Ask(
            ApprovalCategory::WebAccess,
            format!("domain {domain} is not in allow_domains"),
        )
    }

    pub fn scrub_env(&self, env: &mut BTreeMap<String, String>) {
        env.retain(|key, _| {
            !self
                .secret_env_keys
                .iter()
                .any(|secret| secret.eq_ignore_ascii_case(key))
        });
    }

    fn check_command_depth(&self, command: &str, depth: usize) -> PolicyDecision {
        if depth > MAX_NESTING_DEPTH {
            return PolicyDecision::Deny("command nesting is too deep".into());
        }
        let segments = segment_tokens(command);
        if !(self.is_bypass() && self.config.ignore_deny_on_bypass)
            && let Some(entry) = self.matching_deny_command(&segments)
        {
            return PolicyDecision::Deny(format!("command matches deny_commands entry {entry:?}"));
        }
        for segment in &segments {
            if let Some(nested) = nested_shell_command(segment) {
                match self.check_command_depth(&nested, depth + 1) {
                    PolicyDecision::Allow => {}
                    decision => return decision,
                }
            }
        }
        if self.is_bypass() {
            return PolicyDecision::Allow;
        }
        for segment in &segments {
            if let Some(decision) = self.check_segment_risk(segment, command) {
                return decision;
            }
        }
        PolicyDecision::Allow
    }

    fn matching_deny_command(&self, segments: &[Vec<String>]) -> Option<String> {
        for entry in &self.config.deny_commands {
            let needle = tokenize_flat(entry);
            if needle.is_empty() {
                continue;
            }
            if segments
                .iter()
                .any(|segment| contains_subsequence(segment, &needle))
            {
                return Some(entry.clone());
            }
        }
        None
    }

    fn check_segment_risk(&self, segment: &[String], raw: &str) -> Option<PolicyDecision> {
        let name = command_name(segment)?;
        if is_destructive(name, segment) {
            return Some(PolicyDecision::Ask(
                ApprovalCategory::ShellDestructive,
                format!("destructive command requires approval: {raw}"),
            ));
        }
        if !self.config.allow_shell_network && is_network(name, segment) {
            return Some(PolicyDecision::Ask(
                ApprovalCategory::ShellNetwork,
                format!("network command requires approval: {raw}"),
            ));
        }
        if name == "git" && segment.get(1).map(String::as_str) == Some("push") {
            return Some(PolicyDecision::Ask(
                ApprovalCategory::GitPush,
                format!("git push requires approval: {raw}"),
            ));
        }
        if name == "gh"
            && segment.get(1).map(String::as_str) == Some("pr")
            && segment.get(2).map(String::as_str) == Some("create")
        {
            return Some(PolicyDecision::Ask(
                ApprovalCategory::PrCreate,
                format!("creating a pull request requires approval: {raw}"),
            ));
        }
        for token in segment {
            for candidate in absolute_path_tokens(token) {
                if is_device_path(&candidate) {
                    continue;
                }
                let resolved = canonicalize_path(Path::new(&candidate));
                if !resolved.starts_with(&self.workspace_root) {
                    return Some(PolicyDecision::Ask(
                        ApprovalCategory::OutsideWorktree,
                        format!("command references path outside workspace: {candidate}"),
                    ));
                }
            }
        }
        None
    }
}

fn canonicalize_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let components: Vec<Component<'_>> = path.components().collect();
    for split in (0..components.len()).rev() {
        let mut prefix = PathBuf::new();
        for component in &components[..split] {
            prefix.push(component.as_os_str());
        }
        if let Ok(canonical) = std::fs::canonicalize(&prefix) {
            let mut result = canonical;
            for component in &components[split..] {
                match component {
                    Component::ParentDir => {
                        result.pop();
                    }
                    Component::CurDir => {}
                    Component::Normal(name) => result.push(name),
                    Component::RootDir | Component::Prefix(_) => {
                        result.push(component.as_os_str());
                    }
                }
            }
            return result;
        }
    }
    path.to_path_buf()
}

fn command_name(segment: &[String]) -> Option<&str> {
    let program = segment.first()?;
    Some(
        Path::new(program)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(program.as_str()),
    )
}

fn is_destructive(name: &str, segment: &[String]) -> bool {
    match name {
        "rm" => {
            let mut recursive = false;
            let mut force = false;
            for token in &segment[1..] {
                if token == "--recursive" {
                    recursive = true;
                } else if token == "--force" {
                    force = true;
                } else if token.starts_with('-') && !token.starts_with("--") {
                    let flags = token.trim_start_matches('-');
                    if flags.chars().any(|flag| flag == 'r' || flag == 'R') {
                        recursive = true;
                    }
                    if flags.contains('f') {
                        force = true;
                    }
                }
            }
            recursive && force
        }
        "dd" | "shutdown" | "reboot" | "halt" | "poweroff" => true,
        "mkfs" => true,
        _ if name.starts_with("mkfs.") => true,
        "chmod" => {
            let recursive = segment[1..].iter().any(|token| {
                token == "--recursive"
                    || (token.starts_with('-') && !token.starts_with("--") && token.contains('R'))
            });
            let mode = segment[1..].iter().any(|token| token == "777");
            recursive && mode
        }
        "kill" => segment[1..]
            .iter()
            .any(|token| matches!(token.as_str(), "-9" | "-KILL" | "-SIGKILL")),
        _ => false,
    }
}

fn is_network(name: &str, segment: &[String]) -> bool {
    if matches!(
        name,
        "curl" | "wget" | "nc" | "ncat" | "netcat" | "ssh" | "scp" | "sftp" | "telnet"
    ) {
        return true;
    }
    name == "git"
        && matches!(
            segment.get(1).map(String::as_str),
            Some("fetch" | "pull" | "clone")
        )
}

fn nested_shell_command(segment: &[String]) -> Option<String> {
    let program = segment.first()?;
    let name = Path::new(program).file_name()?.to_str()?;
    if !matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh") {
        return None;
    }
    for (index, token) in segment.iter().enumerate().skip(1) {
        let is_command_flag = token == "-c"
            || (token.starts_with('-') && !token.starts_with("--") && token.contains('c'));
        if is_command_flag {
            return segment.get(index + 1).cloned();
        }
    }
    None
}

fn absolute_path_tokens(token: &str) -> Vec<String> {
    if token.starts_with('-') {
        return token
            .split_once('=')
            .map(|(_, value)| value)
            .filter(|value| is_absolute_path(value) && !is_url(value))
            .map(str::to_owned)
            .into_iter()
            .collect();
    }
    let candidate = strip_redirection(token);
    if is_absolute_path(candidate) && !is_url(candidate) {
        vec![candidate.to_owned()]
    } else {
        Vec::new()
    }
}

fn strip_redirection(token: &str) -> &str {
    match token.find(['>', '<']) {
        Some(index) => token[index + 1..].trim_start_matches(['>', '<']),
        None => token,
    }
}

fn is_device_path(candidate: &str) -> bool {
    matches!(
        candidate,
        "/dev/null" | "/dev/zero" | "/dev/stdin" | "/dev/stdout" | "/dev/stderr" | "/dev/tty"
    ) || candidate.starts_with("/dev/fd/")
        || candidate.starts_with("/dev/pts/")
}

fn is_absolute_path(value: &str) -> bool {
    if value.starts_with('/') {
        return true;
    }
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn is_url(value: &str) -> bool {
    value.contains("://")
}

fn normalize_domain(domain: &str) -> String {
    domain.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn contains_subsequence(haystack: &[String], needle: &[String]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn tokenize_flat(text: &str) -> Vec<String> {
    segment_tokens(text).into_iter().flatten().collect()
}

fn segment_tokens(command: &str) -> Vec<Vec<String>> {
    let mut segments = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars();
    while let Some(ch) = chars.next() {
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else if active == '"' && ch == '\\' {
                if let Some(next) = chars.next() {
                    token.push(next);
                }
            } else {
                token.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                has_token = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    token.push(next);
                    has_token = true;
                }
            }
            ch if ch.is_whitespace() => {
                flush_token(&mut token, &mut has_token, &mut current);
                if ch == '\n' {
                    flush_segment(&mut current, &mut segments);
                }
            }
            ';' | '|' | '&' | '(' | ')' => {
                flush_token(&mut token, &mut has_token, &mut current);
                flush_segment(&mut current, &mut segments);
            }
            _ => {
                token.push(ch);
                has_token = true;
            }
        }
    }
    flush_token(&mut token, &mut has_token, &mut current);
    flush_segment(&mut current, &mut segments);
    segments
}

fn flush_token(token: &mut String, has_token: &mut bool, current: &mut Vec<String>) {
    if *has_token {
        current.push(std::mem::take(token));
        *has_token = false;
    }
}

fn flush_segment(current: &mut Vec<String>, segments: &mut Vec<Vec<String>>) {
    if !current.is_empty() {
        segments.push(std::mem::take(current));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use ocode_config::PolicyConfig;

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
    fn allow_always_persists_project_rule_for_a_fresh_engine() {
        let (_dir, root, _outside) = workspace();
        let config = PolicyConfig::default();
        let engine = PolicyEngine::new(config.clone(), root.to_path_buf(), Vec::new());
        assert!(matches!(
            engine.check_command("git push origin main"),
            PolicyDecision::Ask(ApprovalCategory::GitPush, _)
        ));
        let rule = always_rule("shell", "git push origin main");
        assert_eq!(rule.render(), "allow shell: git push *");
        engine.allow_always(&rule).unwrap();
        assert_eq!(
            engine.check_command("git push origin main"),
            PolicyDecision::Allow
        );
        let saved = std::fs::read_to_string(rules_path(&root)).unwrap();
        assert_eq!(saved.trim(), "allow shell: git push *");
        let reloaded = PolicyEngine::new(config, root.to_path_buf(), Vec::new());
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
        let engine = PolicyEngine::new(config, root.to_path_buf(), Vec::new());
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
        assert_eq!(engine.check_command("ls"), PolicyDecision::Allow);
        engine.set_mode(PolicyMode::Ask);
        assert!(matches!(
            engine.check_command("ls"),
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
}
