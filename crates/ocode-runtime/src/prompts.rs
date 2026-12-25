//! Built-in system prompts vendored from the production spec.

pub const MAIN: &str = include_str!("../prompts/main.md");
pub const SUBAGENT: &str = include_str!("../prompts/subagent.md");
pub const REVIEWER: &str = include_str!("../prompts/reviewer.md");
pub const EXTRACTOR: &str = include_str!("../prompts/extractor.md");

pub fn builtin(kind: &str) -> Option<&'static str> {
    match kind {
        "main" => Some(MAIN),
        "subagent" => Some(SUBAGENT),
        "reviewer" => Some(REVIEWER),
        "extractor" => Some(EXTRACTOR),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_prompts_are_present() {
        for kind in ["main", "subagent", "reviewer", "extractor"] {
            let prompt = builtin(kind).unwrap();
            assert!(!prompt.trim().is_empty(), "{kind} prompt is empty");
        }
        assert!(builtin("unknown").is_none());
    }

    #[test]
    fn reviewer_prompt_requires_strict_json_verdict() {
        assert!(REVIEWER.contains("strict JSON only"));
        assert!(REVIEWER.contains("CHANGES_REQUESTED"));
    }
}
