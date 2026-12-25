//! Agent profiles: builtin build/plan/general/explore plus custom `.ocode/agents/*.md`.

use std::path::Path;

use ocode_tools::ToolRegistry;

#[derive(Debug, Clone)]
pub struct AgentProfile {
    pub name: String,
    pub description: String,
    pub read_only: bool,
    pub allowed_tools: Option<Vec<String>>,
    pub prompt: String,
    pub is_subagent: bool,
}

const READ_ONLY_TOOLS: &[&str] = &[
    "read",
    "read_file",
    "glob",
    "grep",
    "search_text",
    "find_files",
    "search_ast",
    "web_search",
    "web_fetch",
    "todo_read",
    "todo_write",
    "todo_update",
    "config_get",
    "doctor",
    "taste_query",
    "skill",
];

const EXPLORE_TOOLS: &[&str] = &[
    "read",
    "read_file",
    "glob",
    "grep",
    "search_text",
    "find_files",
    "search_ast",
    "web_search",
    "web_fetch",
    "skill",
];

pub fn builtin() -> Vec<AgentProfile> {
    vec![
        AgentProfile {
            name: "build".into(),
            description: "Full coding agent with all tools.".into(),
            read_only: false,
            allowed_tools: None,
            prompt: String::new(),
            is_subagent: false,
        },
        AgentProfile {
            name: "plan".into(),
            description: "Inspects the codebase and writes a plan without editing files.".into(),
            read_only: true,
            allowed_tools: Some(READ_ONLY_TOOLS.iter().map(|name| (*name).to_owned()).collect()),
            prompt: "You are in plan mode. Inspect the code, decide the approach, and present a concrete plan. Do not modify files; only read, search, and run read-only shell commands.".into(),
            is_subagent: false,
        },
        AgentProfile {
            name: "general".into(),
            description: "Broad tool access for multi-step work and research.".into(),
            read_only: false,
            allowed_tools: None,
            prompt: String::new(),
            is_subagent: true,
        },
        AgentProfile {
            name: "explore".into(),
            description: "Read-only reconnaissance.".into(),
            read_only: true,
            allowed_tools: Some(EXPLORE_TOOLS.iter().map(|name| (*name).to_owned()).collect()),
            prompt: "You are exploring the repository to gather facts. Read only; report findings.".into(),
            is_subagent: true,
        },
    ]
}

pub fn load(project_root: &Path) -> Vec<AgentProfile> {
    let mut profiles = builtin();
    let dir = project_root.join(".ocode").join("agents");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return profiles;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("custom")
            .to_owned();
        let profile = parse_profile(&stem, &content);
        if let Some(existing) = profiles.iter_mut().find(|item| item.name == profile.name) {
            *existing = profile;
        } else {
            profiles.push(profile);
        }
    }
    profiles
}

pub fn find(project_root: &Path, name: &str) -> Option<AgentProfile> {
    load(project_root)
        .into_iter()
        .find(|profile| profile.name == name)
}

pub fn parse_profile(stem: &str, content: &str) -> AgentProfile {
    let mut profile = AgentProfile {
        name: stem.to_owned(),
        description: String::new(),
        read_only: false,
        allowed_tools: None,
        prompt: content.trim().to_owned(),
        is_subagent: false,
    };
    let trimmed = content.trim_start();
    if !trimmed.starts_with("---") {
        return profile;
    }
    let Some(rest) = trimmed.strip_prefix("---") else {
        return profile;
    };
    let Some((front, body)) = rest.split_once("\n---") else {
        return profile;
    };
    profile.prompt = body.trim().to_owned();
    for line in front.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "name" if !value.is_empty() => profile.name = value.to_owned(),
            "description" => profile.description = value.to_owned(),
            "read_only" => profile.read_only = matches!(value, "true" | "yes" | "1"),
            "subagent" => profile.is_subagent = matches!(value, "true" | "yes" | "1"),
            "tools" => {
                let names: Vec<String> = value
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect();
                if !names.is_empty() {
                    profile.allowed_tools = Some(names);
                }
            }
            _ => {}
        }
    }
    profile
}

pub fn filter_registry(registry: &mut ToolRegistry, profile: &AgentProfile) {
    if profile.read_only {
        registry.retain(|name| !matches!(name, "write_file" | "apply_patch" | "edit"));
    }
    if let Some(allowed) = &profile.allowed_tools {
        registry.retain(|name| allowed.iter().any(|item| item == name));
    }
}

pub fn project_instructions(project_root: &Path) -> Option<String> {
    let path = project_root.join("AGENTS.md");
    let content = std::fs::read_to_string(path).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_profiles_cover_the_four_roles() {
        let names: Vec<String> = builtin().into_iter().map(|profile| profile.name).collect();
        assert_eq!(names, vec!["build", "plan", "general", "explore"]);
        let plan = builtin().into_iter().find(|p| p.name == "plan").unwrap();
        assert!(plan.read_only);
        let build = builtin().into_iter().find(|p| p.name == "build").unwrap();
        assert!(!build.read_only);
        assert!(build.allowed_tools.is_none());
    }

    #[test]
    fn custom_profile_parses_frontmatter() {
        let profile = parse_profile(
            "fallback",
            "---\nname: reviewer\ndescription: Checks diffs\ntools: read, grep\nread_only: true\n---\nReview carefully.\n",
        );
        assert_eq!(profile.name, "reviewer");
        assert_eq!(profile.description, "Checks diffs");
        assert!(profile.read_only);
        assert_eq!(
            profile.allowed_tools,
            Some(vec!["read".to_owned(), "grep".to_owned()])
        );
        assert_eq!(profile.prompt, "Review carefully.");
    }

    #[test]
    fn custom_profile_without_frontmatter_uses_stem_and_body() {
        let profile = parse_profile("helper", "Do the thing.");
        assert_eq!(profile.name, "helper");
        assert_eq!(profile.prompt, "Do the thing.");
        assert!(!profile.read_only);
    }

    #[test]
    fn filter_registry_drops_edit_tools_for_read_only_profile() {
        let mut registry = ToolRegistry::with_builtins();
        let plan = builtin().into_iter().find(|p| p.name == "plan").unwrap();
        filter_registry(&mut registry, &plan);
        let names = registry.names();
        assert!(names.iter().any(|name| name == "read"));
        assert!(!names.iter().any(|name| name == "write_file"));
        assert!(!names.iter().any(|name| name == "edit"));
        assert!(!names.iter().any(|name| name == "apply_patch"));
    }

    #[test]
    fn load_reads_custom_profiles_from_project() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".ocode/agents")).unwrap();
        std::fs::write(
            dir.path().join(".ocode/agents/auditor.md"),
            "---\nname: auditor\ntools: read, grep\n---\nAudit only.\n",
        )
        .unwrap();
        let auditor = find(dir.path(), "auditor").unwrap();
        assert_eq!(
            auditor.allowed_tools,
            Some(vec!["read".to_owned(), "grep".to_owned()])
        );
    }
}
