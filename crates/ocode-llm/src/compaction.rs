//! Token estimation, turn-boundary splitting, checkpointing, and old tool-result truncation.

use ocode_core::{ContentBlock, Message, Role};

const MESSAGE_OVERHEAD_CHARS: usize = 4;

pub fn estimate_tokens(messages: &[Message], system: Option<&str>) -> usize {
    let mut chars = system.map(|text| text.chars().count()).unwrap_or(0);
    for message in messages {
        chars += MESSAGE_OVERHEAD_CHARS;
        for block in &message.content {
            chars += match block {
                ContentBlock::Text { text } => text.chars().count(),
                ContentBlock::Thinking { text, .. } => text.chars().count(),
                ContentBlock::ToolUse { name, input, .. } => {
                    name.chars().count() + input.to_string().chars().count()
                }
                ContentBlock::ToolResult { content, .. } => content.chars().count(),
            };
        }
    }
    chars.div_ceil(4)
}

pub fn should_compact(estimated_tokens: usize, context_window: u32, trigger_ratio: f64) -> bool {
    if context_window == 0 {
        return false;
    }
    estimated_tokens as f64 >= context_window as f64 * trigger_ratio
}

pub fn split_for_compaction(
    messages: &[Message],
    keep_recent_turns: usize,
) -> (Vec<Message>, Vec<Message>) {
    if messages.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if keep_recent_turns == 0 {
        return (messages.to_vec(), Vec::new());
    }
    let starts = turn_starts(messages);
    if keep_recent_turns >= starts.len() {
        return (Vec::new(), messages.to_vec());
    }
    let cut = starts[starts.len() - keep_recent_turns];
    let cut = adjust_for_pairing(messages, cut);
    (messages[..cut].to_vec(), messages[cut..].to_vec())
}

pub fn apply_compaction(
    messages: &[Message],
    keep_recent_turns: usize,
    checkpoint: &str,
) -> Vec<Message> {
    let (older, recent) = split_for_compaction(messages, keep_recent_turns);
    if older.is_empty() {
        return recent;
    }
    let mut compacted = Vec::with_capacity(recent.len() + 1);
    compacted.push(Message::user(checkpoint));
    compacted.extend(recent);
    compacted
}

pub fn truncate_old_tool_results(
    messages: &[Message],
    keep_recent_turns: usize,
    max_bytes: usize,
) -> Vec<Message> {
    let starts = turn_starts(messages);
    let old_turns = starts.len().saturating_sub(keep_recent_turns);
    if old_turns == 0 {
        return messages.to_vec();
    }
    let old_boundary = if old_turns >= starts.len() {
        messages.len()
    } else {
        starts[old_turns]
    };
    let mut result = Vec::with_capacity(messages.len());
    for (index, message) in messages.iter().enumerate() {
        if index >= old_boundary {
            result.push(message.clone());
            continue;
        }
        let mut content = Vec::with_capacity(message.content.len());
        for block in &message.content {
            match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content: text,
                    is_error,
                } if text.len() > max_bytes => content.push(ContentBlock::ToolResult {
                    tool_use_id: tool_use_id.clone(),
                    content: format!("[truncated {} bytes; re-read path if needed]", text.len()),
                    is_error: *is_error,
                }),
                other => content.push(other.clone()),
            }
        }
        result.push(Message::new(message.role, content));
    }
    result
}

fn is_turn_start(message: &Message) -> bool {
    if message.role != Role::User {
        return false;
    }
    !message
        .content
        .iter()
        .all(|block| matches!(block, ContentBlock::ToolResult { .. }))
}

fn turn_starts(messages: &[Message]) -> Vec<usize> {
    let mut starts = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if index == 0 || is_turn_start(message) {
            starts.push(index);
        }
    }
    starts
}

// A cut moves earlier when an older tool_use would keep its result in the recent slice.
fn adjust_for_pairing(messages: &[Message], cut: usize) -> usize {
    let recent_result_ids = messages[cut..]
        .iter()
        .flat_map(|message| message.tool_results())
        .map(|(tool_use_id, _, _)| tool_use_id.to_owned())
        .collect::<Vec<_>>();
    if recent_result_ids.is_empty() {
        return cut;
    }
    for index in (0..cut).rev() {
        let has_split_use = messages[index]
            .tool_uses()
            .iter()
            .any(|(id, _, _)| recent_result_ids.iter().any(|result_id| result_id == id));
        if has_split_use {
            return index;
        }
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool_use(id: &str, name: &str) -> ContentBlock {
        ContentBlock::tool_use(id, name, json!({"path": "src/lib.rs"}))
    }

    fn history_with_two_tool_turns() -> Vec<Message> {
        vec![
            Message::user("first question"),
            Message::new(
                Role::Assistant,
                vec![
                    ContentBlock::text("checking"),
                    tool_use("call-1", "read_file"),
                ],
            ),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("call-1", "old result", false)],
            ),
            Message::assistant("first answer"),
            Message::user("second question"),
            Message::new(
                Role::Assistant,
                vec![
                    tool_use("call-2", "read_file"),
                    tool_use("call-3", "search_text"),
                ],
            ),
            Message::new(
                Role::Tool,
                vec![
                    ContentBlock::tool_result("call-2", "recent result", false),
                    ContentBlock::tool_result("call-3", "recent error", true),
                ],
            ),
            Message::assistant("second answer"),
            Message::user("third question"),
            Message::assistant("third answer"),
        ]
    }

    fn assert_pairing(messages: &[Message]) {
        let uses = messages
            .iter()
            .flat_map(|message| message.tool_uses())
            .map(|(id, _, _)| id.to_owned())
            .collect::<Vec<_>>();
        let results = messages
            .iter()
            .flat_map(|message| message.tool_results())
            .map(|(id, _, _)| id.to_owned())
            .collect::<Vec<_>>();
        for id in &uses {
            assert!(results.contains(id), "tool_use {id} lost its result");
        }
        for id in &results {
            assert!(uses.contains(id), "tool_result {id} lost its tool_use");
        }
    }

    #[test]
    fn estimate_tokens_counts_text_system_and_tool_payloads() {
        let empty = estimate_tokens(&[], None);
        assert_eq!(empty, 0);
        let messages = vec![
            Message::user("12345678"),
            Message::new(
                Role::Assistant,
                vec![ContentBlock::ToolUse {
                    id: "call-1".into(),
                    name: "read_file".into(),
                    input: json!({"path": "a"}),
                }],
            ),
        ];
        let without_system = estimate_tokens(&messages, None);
        let with_system = estimate_tokens(&messages, Some("system"));
        assert!(with_system > without_system);
        assert!(without_system > 2);
        let longer = vec![Message::user("12345678901234567890")];
        assert!(estimate_tokens(&longer, None) > estimate_tokens(&messages[..1], None));
    }

    #[test]
    fn should_compact_triggers_at_ratio_and_ignores_zero_window() {
        assert!(should_compact(780, 1000, 0.78));
        assert!(should_compact(800, 1000, 0.78));
        assert!(!should_compact(779, 1000, 0.78));
        assert!(!should_compact(100, 0, 0.78));
    }

    #[test]
    fn split_keeps_recent_turns_verbatim_on_turn_boundaries() {
        let messages = history_with_two_tool_turns();
        let (older, recent) = split_for_compaction(&messages, 2);
        assert_eq!(older.len(), 4);
        assert_eq!(recent, messages[4..].to_vec());
        assert_eq!(recent[0].text(), "second question");
        assert_eq!(recent.len(), 6);
    }

    #[test]
    fn split_keeps_more_turns_than_present_as_recent() {
        let messages = history_with_two_tool_turns();
        let (older, recent) = split_for_compaction(&messages, 10);
        assert!(older.is_empty());
        assert_eq!(recent, messages);
    }

    #[test]
    fn split_with_zero_recent_turns_moves_everything_to_older() {
        let messages = history_with_two_tool_turns();
        let (older, recent) = split_for_compaction(&messages, 0);
        assert_eq!(older, messages);
        assert!(recent.is_empty());
    }

    #[test]
    fn split_never_leaves_a_tool_use_without_its_result() {
        let messages = vec![
            Message::user("q1"),
            Message::new(Role::Assistant, vec![tool_use("call-1", "read_file")]),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("call-1", "r1", false)],
            ),
            Message::user("q2"),
            Message::assistant("a2"),
        ];
        for keep in 0..5 {
            let (older, recent) = split_for_compaction(&messages, keep);
            let mut combined = older.clone();
            combined.extend(recent.clone());
            assert_eq!(combined, messages);
            assert_pairing(&older);
            let older_uses = older.iter().flat_map(Message::tool_uses).count();
            let older_results = older.iter().flat_map(Message::tool_results).count();
            assert_eq!(older_uses, older_results, "keep={keep}");
            let recent_uses = recent.iter().flat_map(Message::tool_uses).count();
            let recent_results = recent.iter().flat_map(Message::tool_results).count();
            assert_eq!(recent_uses, recent_results, "keep={keep}");
        }
    }

    #[test]
    fn apply_compaction_replaces_older_turns_with_one_user_checkpoint() {
        let messages = history_with_two_tool_turns();
        let compacted = apply_compaction(&messages, 2, "checkpoint: goal done");
        assert_eq!(compacted.len(), 7);
        assert_eq!(compacted[0].role, Role::User);
        assert_eq!(compacted[0].text(), "checkpoint: goal done");
        assert_eq!(compacted[1..], messages[4..]);
        assert_pairing(&compacted);
    }

    #[test]
    fn apply_compaction_with_nothing_older_leaves_messages_unchanged() {
        let messages = vec![Message::user("q"), Message::assistant("a")];
        let compacted = apply_compaction(&messages, 4, "checkpoint");
        assert_eq!(compacted, messages);
    }

    #[test]
    fn truncate_old_tool_results_replaces_only_large_old_results() {
        let big = "x".repeat(100);
        let small = "ok";
        let messages = vec![
            Message::user("q1"),
            Message::new(Role::Assistant, vec![tool_use("call-1", "read_file")]),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("call-1", big.clone(), false)],
            ),
            Message::assistant("a1"),
            Message::user("q2"),
            Message::new(Role::Assistant, vec![tool_use("call-2", "read_file")]),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("call-2", small, false)],
            ),
            Message::assistant("a2"),
            Message::user("q3"),
            Message::new(Role::Assistant, vec![tool_use("call-3", "read_file")]),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("call-3", big.clone(), true)],
            ),
            Message::assistant("a3"),
        ];
        let truncated = truncate_old_tool_results(&messages, 2, 32);
        assert_eq!(
            truncated[2].tool_results()[0].1,
            "[truncated 100 bytes; re-read path if needed]"
        );
        assert_eq!(truncated[6], messages[6]);
        assert_eq!(truncated[10], messages[10]);
        assert!(truncated[10].tool_results()[0].2);
        assert_eq!(truncated[0], messages[0]);
    }

    #[test]
    fn truncate_old_tool_results_with_zero_recent_turns_truncates_every_turn() {
        let big = "z".repeat(64);
        let messages = vec![
            Message::user("q1"),
            Message::new(Role::Assistant, vec![tool_use("call-1", "read_file")]),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("call-1", big, false)],
            ),
        ];
        let truncated = truncate_old_tool_results(&messages, 0, 16);
        assert_eq!(
            truncated[2].tool_results()[0].1,
            "[truncated 64 bytes; re-read path if needed]"
        );
    }

    #[test]
    fn truncate_old_tool_results_leaves_recent_turns_untouched() {
        let big = "y".repeat(100);
        let messages = vec![
            Message::user("q1"),
            Message::assistant("a1"),
            Message::user("q2"),
            Message::new(Role::Assistant, vec![tool_use("call-1", "read_file")]),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("call-1", big.clone(), false)],
            ),
        ];
        let truncated = truncate_old_tool_results(&messages, 2, 10);
        assert_eq!(truncated, messages);
    }
}
