use std::collections::BTreeMap;

/// Values expanded from a server's configuration, kept out of every message we produce.
#[derive(Debug, Clone, Default)]
pub(crate) struct Secrets(Vec<String>);

impl Secrets {
    pub fn redact(&self, text: &str) -> String {
        self.0.iter().fold(text.to_string(), |text, secret| {
            text.replace(secret.as_str(), "***")
        })
    }

    fn remember(&mut self, value: &str) {
        // Short values such as "1" or "true" are settings, and hiding them ruins messages.
        if value.len() >= 6 {
            self.0.push(value.to_string());
            // `Bearer abc` must also hide a bare `abc`.
            if let Some((_, token)) = value.rsplit_once(' ')
                && token.len() >= 6
            {
                self.0.push(token.to_string());
            }
            // Longest first, so that no secret is only partly replaced.
            self.0.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        }
    }

    /// Replaces `${NAME}` in every value. A variable that is not set is an error.
    pub fn expand(
        &mut self,
        values: &BTreeMap<String, String>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut expanded = BTreeMap::new();
        for (key, template) in values {
            let mut value = String::new();
            let mut rest = template.as_str();
            while let Some(start) = rest.find("${") {
                let after = &rest[start + 2..];
                let Some(end) = after.find('}') else { break };
                let name = &after[..end];
                let variable = lookup(name)
                    .ok_or_else(|| format!("{key}: environment variable {name} is not set"))?;
                self.remember(&variable);
                value.push_str(&rest[..start]);
                value.push_str(&variable);
                rest = &after[end + 1..];
            }
            value.push_str(rest);
            self.remember(&value);
            expanded.insert(key.clone(), value);
        }
        Ok(expanded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(value: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("Authorization".to_string(), value.to_string())])
    }

    #[test]
    fn expands_variables_and_redacts_them() {
        let mut secrets = Secrets::default();
        let expanded = secrets
            .expand(&map("Bearer ${TOKEN}"), |name| {
                (name == "TOKEN").then(|| "sk-123456".to_string())
            })
            .unwrap();
        assert_eq!(expanded["Authorization"], "Bearer sk-123456");
        assert_eq!(
            secrets.redact("bad sk-123456 / Bearer sk-123456"),
            "bad *** / ***"
        );
    }

    #[test]
    fn a_missing_variable_is_named() {
        let error = Secrets::default()
            .expand(&map("${NOPE}"), |_| None)
            .unwrap_err();
        assert!(error.contains("NOPE"), "{error}");
    }

    #[test]
    fn an_unclosed_reference_stays_literal() {
        let expanded = Secrets::default().expand(&map("a${b"), |_| None).unwrap();
        assert_eq!(expanded["Authorization"], "a${b");
    }
}
