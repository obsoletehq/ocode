//! Permission rules: ordered wildcard rules with allow, ask, or deny; last match wins.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleEffect {
    Allow,
    Ask,
    Deny,
}

impl RuleEffect {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRule {
    pub effect: RuleEffect,
    pub tool: String,
    pub pattern: String,
}

impl PermissionRule {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let line = raw.trim();
        let (effect, rest) = line
            .split_once(char::is_whitespace)
            .ok_or_else(|| format!("permission rule {raw:?} needs an effect and a target"))?;
        let effect = match effect {
            "allow" => RuleEffect::Allow,
            "ask" => RuleEffect::Ask,
            "deny" => RuleEffect::Deny,
            other => return Err(format!("unknown rule effect {other:?} in {raw:?}")),
        };
        let (tool, pattern) = rest
            .split_once(':')
            .ok_or_else(|| format!("permission rule {raw:?} needs \"tool: pattern\""))?;
        let tool = tool.trim();
        let pattern = pattern.trim();
        if tool.is_empty() || pattern.is_empty() {
            return Err(format!(
                "permission rule {raw:?} needs a tool and a pattern"
            ));
        }
        Ok(Self {
            effect,
            tool: tool.to_owned(),
            pattern: pattern.to_owned(),
        })
    }

    pub fn render(&self) -> String {
        format!("{} {}: {}", self.effect.as_str(), self.tool, self.pattern)
    }

    pub fn matches(&self, tool: &str, subject: &str) -> bool {
        wildcard_match(&self.tool, tool) && wildcard_match(&self.pattern, subject)
    }
}

pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut pattern_index, mut text_index) = (0usize, 0usize);
    let mut backtrack: Option<usize> = None;
    let mut mark = 0usize;
    while text_index < text.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == '?' || pattern[pattern_index] == text[text_index])
        {
            pattern_index += 1;
            text_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            backtrack = Some(pattern_index);
            mark = text_index;
            pattern_index += 1;
        } else if let Some(star) = backtrack {
            mark += 1;
            text_index = mark;
            pattern_index = star + 1;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

pub fn evaluate(rules: &[PermissionRule], tool: &str, subject: &str) -> Option<RuleEffect> {
    rules
        .iter()
        .rev()
        .find(|rule| rule.matches(tool, subject))
        .map(|rule| rule.effect)
}

pub fn always_rule(tool: &str, subject: &str) -> PermissionRule {
    let pattern = if is_command_tool(tool) {
        command_pattern(subject)
    } else {
        subject.to_owned()
    };
    PermissionRule {
        effect: RuleEffect::Allow,
        tool: tool.to_owned(),
        pattern,
    }
}

fn is_command_tool(tool: &str) -> bool {
    matches!(tool, "shell" | "exec_cmd")
}

fn command_pattern(subject: &str) -> String {
    let tokens: Vec<&str> = subject.split_whitespace().collect();
    match tokens.as_slice() {
        [] => "*".to_owned(),
        [program] => format!("{program} *"),
        [program, sub, ..] => format!("{program} {sub} *"),
    }
}

pub fn rules_path(root: &Path) -> PathBuf {
    root.join(".ocode").join("permissions")
}

pub fn parse_rules(text: &str) -> Vec<PermissionRule> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| PermissionRule::parse(line).ok())
        .collect()
}

pub fn load_rules(root: &Path) -> Vec<PermissionRule> {
    std::fs::read_to_string(rules_path(root))
        .map(|text| parse_rules(&text))
        .unwrap_or_default()
}

pub fn append_rule(root: &Path, rule: &PermissionRule) -> Result<(), String> {
    let path = rules_path(root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let rendered = rule.render();
    let mut text = std::fs::read_to_string(&path).unwrap_or_default();
    if text.lines().any(|line| line.trim() == rendered) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&rendered);
    text.push('\n');
    std::fs::write(&path, text).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_matches_star_and_question_mark() {
        assert!(wildcard_match("git status *", "git status --short"));
        assert!(wildcard_match("*", "anything"));
        assert!(wildcard_match("src/?.rs", "src/a.rs"));
        assert!(!wildcard_match("src/?.rs", "src/ab.rs"));
        assert!(wildcard_match("*.rs", "crates/a.rs"));
        assert!(!wildcard_match("git push *", "git pull"));
    }

    #[test]
    fn parses_rule_lines_and_rejects_malformed_ones() {
        let rule = PermissionRule::parse("allow shell: git status *").unwrap();
        assert_eq!(rule.effect, RuleEffect::Allow);
        assert_eq!(rule.tool, "shell");
        assert_eq!(rule.pattern, "git status *");
        assert_eq!(rule.render(), "allow shell: git status *");
        assert!(PermissionRule::parse("permit shell: git status").is_err());
        assert!(PermissionRule::parse("allow shell").is_err());
        assert!(PermissionRule::parse("allow shell: ").is_err());
    }

    #[test]
    fn last_matching_rule_wins() {
        let rules = parse_rules(
            "allow shell: git *\ndeny shell: git push *\nallow shell: git push origin doc/*",
        );
        assert_eq!(
            evaluate(&rules, "shell", "git status"),
            Some(RuleEffect::Allow)
        );
        assert_eq!(
            evaluate(&rules, "shell", "git push main"),
            Some(RuleEffect::Deny)
        );
        assert_eq!(
            evaluate(&rules, "shell", "git push origin doc/readme"),
            Some(RuleEffect::Allow)
        );
        assert_eq!(evaluate(&rules, "shell", "ls"), None);
    }

    #[test]
    fn always_rule_widens_commands_and_keeps_paths_exact() {
        assert_eq!(
            always_rule("shell", "git status --short").render(),
            "allow shell: git status *"
        );
        assert_eq!(always_rule("shell", "ls").render(), "allow shell: ls *");
        assert_eq!(
            always_rule("edit", "src/main.rs").render(),
            "allow edit: src/main.rs"
        );
    }
}
