//! Context accounting and compaction of a session transcript.

use ocode_config::RuntimeConfig;
use ocode_core::{ContextCategory, ContextUsage, Message, Result, Role, ToolSpec, Usage};
use ocode_llm::LlmClient;
use ocode_llm::compaction::{
    apply_compaction, estimate_tokens, split_for_compaction, truncate_old_tool_results,
};

pub const KEEP_MIN_CHARS_FOR_TRUNCATION: usize = 2048;

/// What [`compute_usage`] measures.
#[derive(Debug, Clone, Copy)]
pub struct ContextInputs<'a> {
    pub context_window: u32,
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    pub skills: &'a str,
    pub mcp_instructions: &'a str,
    /// Usage the provider reported for the last request.
    pub reported: Option<Usage>,
}

#[derive(Debug, Clone)]
pub struct CompactionOutcome {
    pub messages: Vec<Message>,
    pub summary: String,
    pub tokens_before: u64,
    pub tokens_after: u64,
}

/// Tokens at which a session compacts itself.
pub fn auto_compact_threshold(context_window: u32, runtime: &RuntimeConfig) -> u64 {
    let window = u64::from(context_window);
    if runtime.auto_compact_tokens > 0 {
        runtime.auto_compact_tokens.min(window)
    } else {
        (f64::from(context_window) * runtime.compaction_trigger_ratio).ceil() as u64
    }
}

pub fn compute_usage(inputs: ContextInputs<'_>, runtime: &RuntimeConfig) -> ContextUsage {
    let text = |value: &str| value.len().div_ceil(4) as u64;
    let specs = |mcp: bool| {
        inputs
            .tools
            .iter()
            .filter(|tool| tool.name.starts_with("mcp__") == mcp)
            .map(|tool| {
                text(&tool.name) + text(&tool.description) + text(&tool.input_schema.to_string())
            })
            .sum::<u64>()
    };
    let mut categories: Vec<ContextCategory> = [
        (
            "messages",
            "Messages",
            estimate_tokens(inputs.messages, None) as u64,
        ),
        ("mcp_tools", "MCP tools", specs(true)),
        ("system_tools", "System tools", specs(false)),
        ("system_prompt", "System prompt", text(inputs.system)),
        ("skills", "Skills", text(inputs.skills)),
        (
            "mcp_instructions",
            "MCP instructions",
            text(inputs.mcp_instructions),
        ),
    ]
    .into_iter()
    .map(|(key, label, tokens)| ContextCategory {
        key: key.into(),
        label: label.into(),
        tokens,
    })
    .collect();
    let mut used: u64 = categories.iter().map(|category| category.tokens).sum();
    let reported = inputs
        .reported
        .map(|usage| usage.total_tokens() + usage.cache_creation_tokens)
        .filter(|total| *total > 0);
    if let Some(total) = reported
        && used > 0
    {
        for category in &mut categories {
            category.tokens = category.tokens * total / used;
        }
        used = total;
    }
    let window = u64::from(inputs.context_window);
    let auto_compact_at = auto_compact_threshold(inputs.context_window, runtime);
    ContextUsage {
        context_window: window,
        used_tokens: used,
        free_tokens: window.saturating_sub(used),
        auto_compact: runtime.auto_compact,
        auto_compact_at,
        buffer_tokens: window.saturating_sub(auto_compact_at),
        estimated: reported.is_none(),
        categories,
    }
}

/// The transcript size when auto-compaction is due and has something to fold.
pub fn needs_compaction(
    messages: &[Message],
    system: &str,
    context_window: u32,
    runtime: &RuntimeConfig,
) -> Option<u64> {
    if !runtime.auto_compact || context_window == 0 {
        return None;
    }
    let estimated = estimate_tokens(messages, Some(system)) as u64;
    if estimated < auto_compact_threshold(context_window, runtime) {
        return None;
    }
    let (older, _) = split_for_compaction(messages, runtime.compaction_keep_recent_turns);
    (!older.is_empty()).then_some(estimated)
}

/// Folds everything but the recent turns into a summary. `instructions` steers the summary once
/// a model writes it; the current summary is deterministic and ignores `llm` and `role`.
pub async fn compact(
    _llm: &LlmClient,
    _role: &str,
    messages: &[Message],
    system: &str,
    _instructions: Option<&str>,
    keep_recent_turns: usize,
) -> Result<CompactionOutcome> {
    let tokens_before = estimate_tokens(messages, Some(system)) as u64;
    let summary = deterministic_checkpoint(messages, keep_recent_turns);
    let compacted = apply_compaction(messages, keep_recent_turns, &summary);
    let messages =
        truncate_old_tool_results(&compacted, keep_recent_turns, KEEP_MIN_CHARS_FOR_TRUNCATION);
    let tokens_after = estimate_tokens(&messages, Some(system)) as u64;
    Ok(CompactionOutcome {
        messages,
        summary,
        tokens_before,
        tokens_after,
    })
}

/// A deterministic summary used when no extractor model is reachable: enough to keep the model oriented.
pub fn deterministic_checkpoint(messages: &[Message], keep_recent_turns: usize) -> String {
    let older_count = messages.len().saturating_sub(keep_recent_turns * 2);
    let mut notes = Vec::new();
    for message in messages.iter().take(older_count) {
        match message.role {
            Role::User => {
                let text = message.text();
                if !text.trim().is_empty() {
                    notes.push(format!("user: {}", first_line(&text)));
                }
            }
            Role::Assistant => {
                let text = message.text();
                if !text.trim().is_empty() {
                    notes.push(format!("assistant: {}", first_line(&text)));
                }
            }
            _ => {}
        }
    }
    notes.truncate(8);
    if notes.is_empty() {
        "Earlier turns were compacted; continue from recent context.".to_owned()
    } else {
        format!(
            "Compacted history checkpoint (earlier turns folded):\n{}",
            notes.join("\n")
        )
    }
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let max = 160;
    if line.chars().count() > max {
        let clipped: String = line.chars().take(max).collect();
        format!("{clipped}...")
    } else {
        line.to_owned()
    }
}
