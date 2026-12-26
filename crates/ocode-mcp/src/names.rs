const LIMIT: usize = 64;
const HASH_CHARS: usize = 16;

fn allowed(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// A plain name never ends like a hashed one, so the two forms cannot collide.
fn looks_hashed(name: &str) -> bool {
    name.len() > HASH_CHARS
        && name.as_bytes()[name.len() - HASH_CHARS - 1] == b'_'
        && name.as_bytes()[name.len() - HASH_CHARS..]
            .iter()
            .all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn qualified(server: &str, tool: &str) -> String {
    let plain = format!("mcp__{server}__{tool}");
    // A server name containing `__` would make `a__b` + `c` equal to `a` + `b__c`.
    let unambiguous = !server.contains("__") && !server.ends_with('_');
    if unambiguous && plain.len() <= LIMIT && plain.chars().all(allowed) && !looks_hashed(&plain) {
        return plain;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(server.len() as u64).to_le_bytes());
    hasher.update(server.as_bytes());
    hasher.update(tool.as_bytes());
    let hash = hasher.finalize().to_hex();
    let stem: String = plain
        .chars()
        .map(|c| if allowed(c) { c } else { '_' })
        .take(LIMIT - HASH_CHARS - 1)
        .collect();
    format!("{stem}_{}", &hash[..HASH_CHARS])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(name: &str) -> bool {
        !name.is_empty() && name.len() <= LIMIT && name.chars().all(allowed)
    }

    #[test]
    fn plain_names_are_kept() {
        assert_eq!(
            qualified("github", "create_issue"),
            "mcp__github__create_issue"
        );
    }

    #[test]
    fn awkward_names_are_sanitised_shortened_and_stay_distinct() {
        let long = "x".repeat(200);
        let names = [
            qualified("s", "a.b"),
            qualified("s", "a/b"),
            qualified("s", "a_b"),
            qualified("s", &long),
            qualified("s", &format!("{long}y")),
            qualified("a__b", "c"),
            qualified("a", "b__c"),
            qualified("сервер", "инструмент"),
        ];
        for name in &names {
            assert!(valid(name), "{name}");
        }
        let distinct: std::collections::BTreeSet<_> = names.iter().collect();
        assert_eq!(distinct.len(), names.len(), "{names:?}");
        assert_eq!(qualified("s", "a.b"), names[0]);
    }

    #[test]
    fn a_tool_cannot_take_over_a_hashed_name() {
        let hashed = qualified("s", "a.b");
        let imitation = hashed.strip_prefix("mcp__s__").unwrap();
        assert_ne!(qualified("s", imitation), hashed);
    }
}
