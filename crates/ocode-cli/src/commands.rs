//! The slash commands of chat.

pub struct Spec {
    pub name: &'static str,
    pub args: &'static str,
    pub help: &'static str,
}

macro_rules! specs {
    ($($name:literal $args:literal $help:literal),+ $(,)?) => {
        pub const COMMANDS: &[Spec] = &[$(Spec { name: $name, args: $args, help: $help }),+];
    };
}

specs! {
    "help" "" "show this help",
    "model" "[provider/model]" "show or switch the model",
    "effort" "[off|low|medium|high|max]" "show or set the thinking effort",
    "mode" "[plan|ask|safe|bypass]" "show or set the permission mode",
    "plan" "" "read-only: research and propose",
    "bypass" "" "never ask for permission",
    "compact" "[instructions]" "summarise older turns now",
    "context" "" "what fills the context window",
    "diff" "" "uncommitted changes of the work tree",
    "undo" "" "restore the tree to before the last turn",
    "redo" "" "re-apply what /undo restored",
    "new" "" "start a new session",
    "sessions" "" "list saved sessions",
    "resume" "<id|#>" "switch to a saved session",
    "rename" "<title>" "rename this session",
    "delete" "<id|#>" "delete a saved session",
    "clear" "" "forget the conversation of this session",
    "mcp" "" "configured MCP servers",
    "login" "" "sign in to your Claude plan",
    "exit" "" "leave chat",
}

#[derive(Debug, PartialEq, Eq)]
pub enum Parsed<'a> {
    Command {
        name: &'static str,
        rest: &'a str,
    },
    Unknown {
        name: &'a str,
        suggestion: Option<&'static str>,
    },
}

pub fn parse(input: &str) -> Option<Parsed<'_>> {
    let body = input.strip_prefix('/')?;
    let (name, rest) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
    // `/usr/bin/env is missing` is a prompt that starts with a path.
    if name.contains('/') {
        return None;
    }
    let lookup = if name == "quit" { "exit" } else { name };
    Some(match COMMANDS.iter().find(|spec| spec.name == lookup) {
        Some(spec) => Parsed::Command {
            name: spec.name,
            rest: rest.trim(),
        },
        None => Parsed::Unknown {
            name,
            suggestion: suggest(name),
        },
    })
}

fn suggest(name: &str) -> Option<&'static str> {
    if let Some(spec) = COMMANDS
        .iter()
        .find(|spec| !name.is_empty() && spec.name.starts_with(name))
    {
        return Some(spec.name);
    }
    COMMANDS
        .iter()
        .map(|spec| (distance(name, spec.name), spec.name))
        .min_by_key(|(distance, _)| *distance)
        .filter(|(distance, _)| *distance <= 2)
        .map(|(_, name)| name)
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let next = (diagonal + usize::from(ca != *cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            diagonal = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

pub fn help_lines() -> Vec<String> {
    let mut lines: Vec<String> = COMMANDS
        .iter()
        .map(|spec| {
            let usage = format!("/{} {}", spec.name, spec.args);
            format!("  {usage:<36} {}", spec.help)
        })
        .collect();
    lines.push(String::new());
    lines.push("  @path completes files. Alt-Enter or a trailing \\ starts a new line.".into());
    lines.push("  Shift-Tab cycles the permission mode. Ctrl-C interrupts, twice exits.".into());
    lines.push("  Text typed while the agent works is sent to it at its next step.".into());
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse_and_typos_get_a_suggestion() {
        assert_eq!(
            parse("/compact keep the plan"),
            Some(Parsed::Command {
                name: "compact",
                rest: "keep the plan"
            })
        );
        assert!(matches!(
            parse("/quit"),
            Some(Parsed::Command { name: "exit", .. })
        ));
        for (typo, meant) in [
            ("/contxt", "context"),
            ("/sess", "sessions"),
            ("/mdoel", "model"),
        ] {
            assert!(
                matches!(parse(typo), Some(Parsed::Unknown { suggestion: Some(s), .. }) if s == meant),
                "{typo}"
            );
        }
        assert!(matches!(
            parse("/zzzzzz"),
            Some(Parsed::Unknown {
                suggestion: None,
                ..
            })
        ));
        assert_eq!(parse("/usr/bin/env fails"), None);
        assert_eq!(parse("hello"), None);
    }
}
