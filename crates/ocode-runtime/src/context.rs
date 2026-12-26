//! Context accounting and compaction of a session transcript.

use ocode_config::RuntimeConfig;
use ocode_core::{ContextCategory, ContextUsage, Message, OcodeError, Result, ToolSpec, Usage};
use ocode_llm::LlmClient;
use ocode_llm::compaction::{
    assemble_compacted, checkpoint, estimate_text_tokens, estimate_tokens, estimate_tool_tokens,
    excerpt_tool_results, foldable_tokens, original_request, plan_cut, sanitize_transcript,
    split_for_compaction,
};

pub const KEEP_MIN_CHARS_FOR_TRUNCATION: usize = 2048;

/// Output room assumed when the caller does not know the model's limit.
const DEFAULT_OUTPUT_RESERVE: u64 = 4_096;
/// Share of the window the verbatim tail may take after compaction, in percent.
const TAIL_BUDGET_PERCENT: u64 = 35;
const MIN_FOLD_TOKENS: u64 = 32;
/// Auto-compaction waits for more than this, so that every run makes real progress.
const MIN_AUTO_FOLD_TOKENS: u64 = 200;
const MAX_AUTO_FOLD_TOKENS: u64 = 4_000;
const FALLBACK_PREFIX: &str = "Model summary unavailable";
const UNCHANGED_PREFIX: &str = "Not compacted: ";

/// What [`compute_usage`] measures. `skills` and `mcp_instructions` are counted on their own, so
/// they must not be repeated inside `system`.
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
    /// What happened, for the user: the summary, or why it is not a model summary.
    pub summary: String,
    pub tokens_before: u64,
    pub tokens_after: u64,
}

impl CompactionOutcome {
    /// False when the transcript was returned as it was; `summary` then says why.
    pub fn changed(&self) -> bool {
        self.tokens_after < self.tokens_before
    }

    /// True when the model could not summarise and a checkpoint was built without it.
    pub fn used_fallback(&self) -> bool {
        self.summary.starts_with(FALLBACK_PREFIX)
    }
}

/// Real usage of a request, and how long the transcript was once its reply had been appended.
#[derive(Debug, Clone, Copy)]
pub struct UsageAnchor {
    pub usage: Usage,
    pub message_count: usize,
}

/// What [`needs_compaction_with`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct CompactionCheck<'a> {
    pub messages: &'a [Message],
    pub system: &'a str,
    pub context_window: u32,
    /// The request's output limit; 0 when unknown.
    pub max_output_tokens: u32,
    /// Tokens sent besides system and messages, such as tool definitions. Ignored with `anchor`.
    pub overhead_tokens: u64,
    pub anchor: Option<UsageAnchor>,
}

fn reported_total(usage: Usage) -> u64 {
    usage
        .input_tokens
        .saturating_add(usage.cache_read_tokens)
        .saturating_add(usage.cache_creation_tokens)
        .saturating_add(usage.output_tokens)
}

/// Size of the next request: the reported size of the last one plus an estimate of the messages
/// added since, or an estimate of everything when there is no usable report.
pub fn projected_tokens(check: &CompactionCheck<'_>) -> u64 {
    if let Some(anchor) = check.anchor
        && let Some(added) = check.messages.get(anchor.message_count..)
    {
        let reported = reported_total(anchor.usage);
        if reported > 0 {
            return reported.saturating_add(estimate_tokens(added, None) as u64);
        }
    }
    check
        .overhead_tokens
        .saturating_add(estimate_tokens(check.messages, Some(check.system)) as u64)
}

/// Tokens at which a session compacts itself.
pub fn auto_compact_threshold(context_window: u32, runtime: &RuntimeConfig) -> u64 {
    auto_compact_threshold_with_output(context_window, runtime, 0)
}

/// [`auto_compact_threshold`] that leaves room for `max_output_tokens` of reply (0: unknown).
pub fn auto_compact_threshold_with_output(
    context_window: u32,
    runtime: &RuntimeConfig,
    max_output_tokens: u32,
) -> u64 {
    let window = u64::from(context_window);
    let reserve = if max_output_tokens == 0 {
        DEFAULT_OUTPUT_RESERVE.min(window / 5)
    } else {
        u64::from(max_output_tokens).min(window / 2)
    };
    let ceiling = window - reserve;
    let floor = (window / 100).min(1_000).min(ceiling);
    let wanted = if runtime.auto_compact_tokens > 0 {
        runtime.auto_compact_tokens
    } else {
        (f64::from(context_window) * runtime.compaction_trigger_ratio).ceil() as u64
    };
    wanted.clamp(floor, ceiling)
}

pub fn compute_usage(inputs: ContextInputs<'_>, runtime: &RuntimeConfig) -> ContextUsage {
    compute_usage_with_output(inputs, runtime, 0)
}

/// Splits `total` in proportion to `parts`, so that the shares add up to it exactly.
fn scale_to(parts: &mut [u64], total: u64) {
    let sum: u128 = parts.iter().map(|&part| u128::from(part)).sum();
    if sum == 0 {
        if let Some(first) = parts.first_mut() {
            *first = total;
        }
        return;
    }
    let mut remainders = Vec::with_capacity(parts.len());
    let mut assigned = 0;
    for (index, part) in parts.iter_mut().enumerate() {
        let scaled = u128::from(*part) * u128::from(total);
        *part = (scaled / sum) as u64;
        assigned += *part;
        remainders.push((scaled % sum, index));
    }
    remainders.sort_unstable_by(|a, b| b.cmp(a));
    for &(_, index) in remainders.iter().take((total - assigned) as usize) {
        parts[index] += 1;
    }
}

/// [`compute_usage`] with the threshold reserving `max_output_tokens`.
///
/// `used_tokens + free_tokens` equals the window, and the categories add up to `used_tokens`.
/// `buffer_tokens` is the part of the free space above `auto_compact_at` (0 when auto-compaction
/// is off), so a panel shows `free_tokens - buffer_tokens` (saturating) as free space.
pub fn compute_usage_with_output(
    inputs: ContextInputs<'_>,
    runtime: &RuntimeConfig,
    max_output_tokens: u32,
) -> ContextUsage {
    let text = |value: &str| estimate_text_tokens(value) as u64;
    let specs = |mcp: bool| {
        inputs
            .tools
            .iter()
            .filter(|tool| tool.name.starts_with("mcp__") == mcp)
            .map(|tool| estimate_tool_tokens(tool) as u64)
            .sum::<u64>()
    };
    let labels = [
        ("messages", "Messages"),
        ("mcp_tools", "MCP tools"),
        ("system_tools", "System tools"),
        ("system_prompt", "System prompt"),
        ("skills", "Skills"),
        ("mcp_instructions", "MCP server instructions"),
    ];
    let mut tokens = [
        estimate_tokens(inputs.messages, None) as u64,
        specs(true),
        specs(false),
        text(inputs.system),
        text(inputs.skills),
        text(inputs.mcp_instructions),
    ];
    let reported = inputs
        .reported
        .map(reported_total)
        .filter(|total| *total > 0);
    let window = u64::from(inputs.context_window);
    let mut used = reported.unwrap_or_else(|| tokens.iter().sum());
    if window > 0 {
        used = used.min(window);
    }
    if used != tokens.iter().sum::<u64>() {
        scale_to(&mut tokens, used);
    }
    let auto_compact_at =
        auto_compact_threshold_with_output(inputs.context_window, runtime, max_output_tokens);
    let free_tokens = window.saturating_sub(used);
    ContextUsage {
        context_window: window,
        used_tokens: used,
        free_tokens,
        auto_compact: runtime.auto_compact,
        auto_compact_at,
        buffer_tokens: if runtime.auto_compact {
            window - auto_compact_at
        } else {
            0
        },
        estimated: reported.is_none(),
        categories: labels
            .into_iter()
            .zip(tokens)
            .map(|((key, label), tokens)| ContextCategory {
                key: key.into(),
                label: label.into(),
                tokens,
            })
            .collect(),
    }
}

fn tail_budget(context_window: u32) -> usize {
    if context_window == 0 {
        return usize::MAX;
    }
    usize::try_from(u64::from(context_window) * TAIL_BUDGET_PERCENT / 100).unwrap_or(usize::MAX)
}

fn has_long_results(messages: &[Message]) -> bool {
    messages
        .iter()
        .flat_map(Message::tool_results)
        .any(|(_, content, _)| content.chars().count() > KEEP_MIN_CHARS_FOR_TRUNCATION)
}

/// The transcript size when auto-compaction is due and can make progress.
pub fn needs_compaction(
    messages: &[Message],
    system: &str,
    context_window: u32,
    runtime: &RuntimeConfig,
) -> Option<u64> {
    needs_compaction_with(
        &CompactionCheck {
            messages,
            system,
            context_window,
            max_output_tokens: 0,
            overhead_tokens: 0,
            anchor: None,
        },
        runtime,
    )
}

/// [`needs_compaction`] with tool overhead, the output limit and real usage taken into account.
///
/// Answers `None` while there is too little new history to fold, so a session whose fixed parts
/// alone exceed the threshold does not compact over and over.
pub fn needs_compaction_with(check: &CompactionCheck<'_>, runtime: &RuntimeConfig) -> Option<u64> {
    if !runtime.auto_compact || check.context_window == 0 {
        return None;
    }
    let threshold =
        auto_compact_threshold_with_output(check.context_window, runtime, check.max_output_tokens);
    let tokens = projected_tokens(check);
    if tokens < threshold {
        return None;
    }
    let budget = tail_budget(check.context_window);
    let cut = plan_cut(check.messages, runtime.compaction_keep_recent_turns, budget).unwrap_or(0);
    let (older, tail) = check.messages.split_at(cut);
    let min_fold = (threshold / 50).clamp(MIN_AUTO_FOLD_TOKENS, MAX_AUTO_FOLD_TOKENS);
    let foldable = foldable_tokens(older) as u64 >= min_fold;
    let shrinkable = estimate_tokens(tail, None) > budget && has_long_results(tail);
    (foldable || shrinkable).then_some(tokens)
}

// Shortens tool results of the kept tail until it fits, never below the minimum excerpt.
fn fit_tail(tail: &[Message], budget: usize) -> Vec<Message> {
    let mut fitted = tail.to_vec();
    let mut limit = KEEP_MIN_CHARS_FOR_TRUNCATION * 8;
    while limit >= KEEP_MIN_CHARS_FOR_TRUNCATION && estimate_tokens(&fitted, None) > budget {
        fitted = excerpt_tool_results(tail, limit);
        limit /= 2;
    }
    fitted
}

fn failure_reason(error: &OcodeError) -> String {
    let text = error.to_string();
    // A provider's error body may echo request data; the status says enough.
    if let Some((_, rest)) = text.split_once("http ") {
        let status: String = rest.chars().take_while(char::is_ascii_digit).collect();
        return format!("http {status}");
    }
    text.chars().take(160).collect()
}

/// Replaces everything but the recent turns with a summary written by the role's model, guided by
/// `instructions`. Falls back to a checkpoint built without a model, and returns the transcript
/// unchanged when nothing would get smaller. `tokens_after < tokens_before` whenever it changes.
pub async fn compact(
    llm: &LlmClient,
    role: &str,
    messages: &[Message],
    system: &str,
    instructions: Option<&str>,
    keep_recent_turns: usize,
) -> Result<CompactionOutcome> {
    let tokens_before = estimate_tokens(messages, Some(system)) as u64;
    let unchanged = |reason: &str| CompactionOutcome {
        messages: messages.to_vec(),
        summary: format!("{UNCHANGED_PREFIX}{reason}."),
        tokens_before,
        tokens_after: tokens_before,
    };
    let finished = |messages: Vec<Message>, summary: String| {
        let tokens_after = estimate_tokens(&messages, Some(system)) as u64;
        (tokens_after < tokens_before).then_some(CompactionOutcome {
            messages,
            summary,
            tokens_before,
            tokens_after,
        })
    };
    let window = llm
        .role_limits(role)
        .map_or(0, |limits| limits.context_window);
    let budget = tail_budget(window);
    let cut = plan_cut(messages, keep_recent_turns, budget).unwrap_or(0);
    let (older, tail) = messages.split_at(cut);
    let fitted = fit_tail(tail, budget);

    if (foldable_tokens(older) as u64) < MIN_FOLD_TOKENS {
        let shortened = fit_tail(messages, budget);
        let outcome = (shortened != messages)
            .then(|| {
                finished(
                    sanitize_transcript(&shortened),
                    "Shortened long tool results; there was no older history to summarise.".into(),
                )
            })
            .flatten();
        return Ok(
            outcome.unwrap_or_else(|| unchanged("there is too little older history to summarise"))
        );
    }

    let goal = original_request(messages);
    let reason = match llm.summarize(role, older, instructions).await {
        Ok(summary) => {
            let compacted = assemble_compacted(goal.as_deref(), &summary, &fitted);
            match finished(compacted, summary) {
                Some(outcome) => return Ok(outcome),
                None => "its summary was not smaller than the history".to_owned(),
            }
        }
        Err(error) => failure_reason(&error),
    };

    for max_chars in [foldable_tokens(older).clamp(600, 12_000), 300] {
        let text = checkpoint(older, max_chars);
        let compacted = assemble_compacted(goal.as_deref(), &text, &fitted);
        let notice = format!("{FALLBACK_PREFIX} ({reason}); used a checkpoint.\n\n{text}");
        if let Some(outcome) = finished(compacted, notice) {
            return Ok(outcome);
        }
    }
    Ok(unchanged(&format!(
        "no summary would be smaller than the history (model: {reason})"
    )))
}

/// The checkpoint used when no model is reachable: enough to keep the next one oriented.
pub fn deterministic_checkpoint(messages: &[Message], keep_recent_turns: usize) -> String {
    let (older, _) = split_for_compaction(messages, keep_recent_turns);
    if older.is_empty() {
        "Earlier turns were compacted; continue from recent context.".to_owned()
    } else {
        checkpoint(&older, 4_000)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use ocode_config::{Config, Dialect, ProviderConfig, RoleConfig};
    use ocode_core::{ContentBlock, Role};
    use ocode_llm::compaction::validate_transcript;
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[derive(Clone, Copy)]
    enum Reply {
        Summary(&'static str),
        Huge,
        Fail,
    }

    // A local OpenAI-compatible endpoint that records each request body.
    async fn mock(window: u32, reply: Reply) -> (LlmClient, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut data = Vec::new();
                let body = loop {
                    let mut buffer = [0; 4096];
                    let read = socket.read(&mut buffer).await.unwrap();
                    data.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&data);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length: usize = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|value| value.trim().parse().ok())
                            })
                            .unwrap();
                        if body.len() >= length {
                            break serde_json::from_str::<Value>(body).unwrap();
                        }
                    }
                    assert!(read > 0, "request cut short");
                };
                seen.lock().unwrap().push(body);
                let (status, content) = match reply {
                    Reply::Summary(text) => ("200 OK", text.to_owned()),
                    Reply::Huge => ("200 OK", "very long ".repeat(20_000)),
                    Reply::Fail => ("400 Bad Request", String::new()),
                };
                let payload = if status.starts_with("200") {
                    let chunk = json!({"choices": [{"index": 0,
                        "delta": {"content": content}, "finish_reason": "stop"}]});
                    format!("data: {chunk}\n\ndata: [DONE]\n\n")
                } else {
                    json!({"error": {"message": "bad key sk-secret"}}).to_string()
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let mut config = Config::default();
        config.providers.insert(
            "mock".into(),
            ProviderConfig {
                dialect: Dialect::Openai,
                base_url: format!("http://{address}"),
                // Cargo sets this for every test run; the mock ignores the key.
                api_key_env: "CARGO_PKG_NAME".into(),
                ..ProviderConfig::default()
            },
        );
        config.roles.insert(
            "worker".into(),
            RoleConfig {
                provider: "mock".into(),
                model: "m".into(),
                context_window: window,
                ..RoleConfig::default()
            },
        );
        (LlmClient::new(Arc::new(config)).unwrap(), requests)
    }

    fn step(id: &str, output: &str) -> [Message; 2] {
        [
            Message::new(
                Role::Assistant,
                vec![
                    ContentBlock::Thinking {
                        text: "plan".into(),
                        signature: Some("sig".into()),
                    },
                    ContentBlock::tool_use(id, "read_file", json!({"path": "src/a.rs"})),
                ],
            ),
            Message::new(
                Role::User,
                vec![ContentBlock::tool_result(id, output, false)],
            ),
        ]
    }

    fn history(turns: usize) -> Vec<Message> {
        let mut messages = Vec::new();
        for turn in 0..turns {
            messages.push(Message::user(format!("request number {turn}")));
            messages.extend(step(&format!("c{turn}"), &"file line\n".repeat(200)));
            messages.push(Message::assistant(format!("done {turn}")));
        }
        messages
    }

    fn prompt(request: &Value) -> String {
        request["messages"].to_string()
    }

    #[tokio::test]
    async fn summary_replaces_old_turns_and_keeps_recent_ones() {
        let (llm, requests) = mock(100_000, Reply::Summary("## Goal\nship it")).await;
        let messages = history(6);
        let outcome = compact(&llm, "worker", &messages, "sys", Some("keep paths"), 2)
            .await
            .unwrap();
        assert!(outcome.changed() && !outcome.used_fallback());
        assert_eq!(outcome.summary, "## Goal\nship it");
        validate_transcript(&outcome.messages).unwrap();
        let first = outcome.messages[0].text();
        assert!(first.contains("request number 0") && first.contains("ship it"));
        assert_eq!(outcome.messages.last(), messages.last());
        assert!(
            outcome
                .messages
                .iter()
                .any(|m| m.text() == "request number 4")
        );
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].get("tools").is_none());
        let sent = prompt(&requests[0]);
        assert!(sent.contains("keep paths") && sent.contains("request number 3"));
        assert!(!sent.contains("request number 4"), "recent turns stay out");
    }

    #[tokio::test]
    async fn repeated_compaction_builds_on_the_previous_summary() {
        let (llm, requests) = mock(100_000, Reply::Summary("FIRST SUMMARY")).await;
        let once = compact(&llm, "worker", &history(5), "", None, 1)
            .await
            .unwrap();
        let mut messages = once.messages;
        messages.extend(history(4).split_off(4));
        let twice = compact(&llm, "worker", &messages, "", None, 1)
            .await
            .unwrap();
        assert!(twice.changed());
        validate_transcript(&twice.messages).unwrap();
        assert!(twice.messages[0].text().contains("request number 0"));
        assert!(prompt(&requests.lock().unwrap()[1]).contains("FIRST SUMMARY"));
    }

    #[tokio::test]
    async fn oversized_history_is_summarised_in_chunks() {
        let (llm, requests) = mock(4_000, Reply::Summary("running notes")).await;
        let outcome = compact(&llm, "worker", &history(20), "", None, 1)
            .await
            .unwrap();
        assert!(outcome.changed() && !outcome.used_fallback());
        let requests = requests.lock().unwrap();
        assert!(requests.len() > 1, "{}", requests.len());
        assert!(prompt(&requests[1]).contains("running notes"));
        for request in requests.iter() {
            assert!(estimate_text_tokens(&prompt(request)) < 4_000);
        }
    }

    #[tokio::test]
    async fn failed_model_call_falls_back_to_a_checkpoint_without_leaking_the_error() {
        let (llm, _) = mock(100_000, Reply::Fail).await;
        let outcome = compact(&llm, "worker", &history(5), "", None, 1)
            .await
            .unwrap();
        assert!(outcome.changed() && outcome.used_fallback());
        assert!(outcome.summary.contains("http 400"), "{}", outcome.summary);
        assert!(!outcome.summary.contains("sk-secret"));
        assert!(outcome.messages[0].text().contains("src/a.rs (read_file)"));
        validate_transcript(&outcome.messages).unwrap();
    }

    #[tokio::test]
    async fn a_summary_that_grows_the_history_is_rejected() {
        let (llm, _) = mock(1_000_000, Reply::Huge).await;
        let outcome = compact(&llm, "worker", &history(5), "", None, 1)
            .await
            .unwrap();
        assert!(outcome.used_fallback());
        assert!(outcome.tokens_after < outcome.tokens_before);
    }

    #[tokio::test]
    async fn nothing_to_fold_returns_the_transcript_unchanged_without_a_call() {
        let (llm, requests) = mock(100_000, Reply::Summary("x")).await;
        let messages = vec![Message::user("hi"), Message::assistant("hello")];
        let outcome = compact(&llm, "worker", &messages, "", None, 4)
            .await
            .unwrap();
        assert!(!outcome.changed());
        assert_eq!(outcome.messages, messages);
        assert!(outcome.summary.starts_with("Not compacted:"));
        assert!(requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn one_huge_result_is_shortened_without_a_model() {
        let (llm, requests) = mock(8_000, Reply::Summary("x")).await;
        let mut messages = vec![Message::user("read it")];
        messages.extend(step("big", &"data ".repeat(20_000)));
        let runtime = RuntimeConfig::default();
        assert!(needs_compaction(&messages, "", 8_000, &runtime).is_some());
        let outcome = compact(&llm, "worker", &messages, "", None, 4)
            .await
            .unwrap();
        assert!(outcome.changed());
        validate_transcript(&outcome.messages).unwrap();
        assert!(outcome.tokens_after < 2_800);
        assert!(requests.lock().unwrap().is_empty());
        assert_eq!(
            needs_compaction(&outcome.messages, "", 8_000, &runtime),
            None
        );
    }

    // A system prompt alone over the threshold must not make every step compact again.
    #[tokio::test]
    async fn auto_compaction_cannot_loop() {
        let (llm, requests) = mock(10_000, Reply::Summary("short")).await;
        let runtime = RuntimeConfig {
            compaction_keep_recent_turns: 2,
            ..RuntimeConfig::default()
        };
        let system = "rule ".repeat(9_000);
        let mut messages = history(6);
        let mut runs = 0;
        while needs_compaction(&messages, &system, 10_000, &runtime).is_some() {
            let outcome = compact(&llm, "worker", &messages, &system, None, 2)
                .await
                .unwrap();
            assert!(outcome.tokens_after < outcome.tokens_before);
            messages = outcome.messages;
            runs += 1;
            assert!(runs < 3, "compaction keeps triggering");
        }
        assert_eq!(runs, 1);
        assert!(
            requests.lock().unwrap().len() <= 2,
            "one summary in two chunks"
        );
    }

    #[test]
    fn a_large_first_request_alone_is_not_worth_compacting() {
        let mut messages = vec![Message::user("spec line\n".repeat(390))];
        messages.extend(step("a", "ok"));
        messages.extend(step("b", "ok"));
        let runtime = RuntimeConfig {
            compaction_keep_recent_turns: 1,
            ..RuntimeConfig::default()
        };
        assert_eq!(needs_compaction(&messages, "", 1_200, &runtime), None);
    }

    #[test]
    fn threshold_honours_override_and_output_reserve() {
        let mut runtime = RuntimeConfig::default();
        assert_eq!(auto_compact_threshold(200_000, &runtime), 156_000);
        assert_eq!(
            auto_compact_threshold_with_output(200_000, &runtime, 64_000),
            136_000
        );
        runtime.auto_compact_tokens = 120_000;
        assert_eq!(auto_compact_threshold(200_000, &runtime), 120_000);
        runtime.auto_compact_tokens = u64::MAX;
        assert_eq!(auto_compact_threshold(200_000, &runtime), 195_904);
        runtime.auto_compact_tokens = 1;
        assert_eq!(auto_compact_threshold(200_000, &runtime), 1_000);
        assert_eq!(auto_compact_threshold(0, &runtime), 0);
        runtime.auto_compact = false;
        assert_eq!(needs_compaction(&history(50), "", 2_000, &runtime), None);
    }

    #[test]
    fn real_usage_plus_new_messages_drives_the_trigger() {
        let messages = history(10);
        let runtime = RuntimeConfig::default();
        assert_eq!(needs_compaction(&messages, "", 100_000, &runtime), None);
        let check = CompactionCheck {
            messages: &messages,
            system: "",
            context_window: 100_000,
            max_output_tokens: 0,
            overhead_tokens: 0,
            anchor: Some(UsageAnchor {
                usage: Usage {
                    input_tokens: 10,
                    cache_read_tokens: 70_000,
                    cache_creation_tokens: 8_000,
                    output_tokens: 100,
                },
                message_count: messages.len() - 1,
            }),
        };
        let added = estimate_tokens(&messages[messages.len() - 1..], None) as u64;
        assert_eq!(projected_tokens(&check), 78_110 + added);
        assert_eq!(
            needs_compaction_with(&check, &runtime),
            Some(78_110 + added)
        );
    }

    fn tool(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: "Reads a file from the workspace".into(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }
    }

    #[test]
    fn usage_splits_categories_and_keeps_its_invariants() {
        let messages = history(3);
        let tools = [tool("read_file"), tool("mcp__gh__search")];
        for window in [0, 100, 5_000, 1_000_000] {
            for reported in [0, 1, 777, 104_500, u64::MAX / 2] {
                for auto_compact in [true, false] {
                    let runtime = RuntimeConfig {
                        auto_compact,
                        ..RuntimeConfig::default()
                    };
                    let usage = compute_usage(
                        ContextInputs {
                            context_window: window,
                            system: "You are a coding agent.",
                            messages: &messages,
                            tools: &tools,
                            skills: "skill: review",
                            mcp_instructions: "Use search first.",
                            reported: (reported > 0).then_some(Usage {
                                cache_creation_tokens: reported,
                                ..Usage::default()
                            }),
                        },
                        &runtime,
                    );
                    let sum: u64 = usage.categories.iter().map(|c| c.tokens).sum();
                    assert_eq!(sum, usage.used_tokens);
                    assert_eq!(usage.estimated, reported == 0);
                    if window > 0 {
                        assert_eq!(usage.used_tokens + usage.free_tokens, usage.context_window);
                    }
                    let buffer = if auto_compact {
                        usage.context_window - usage.auto_compact_at
                    } else {
                        0
                    };
                    assert_eq!(usage.buffer_tokens, buffer);
                    if reported == 104_500 && window == 1_000_000 {
                        assert_eq!(usage.used_tokens, 104_500);
                        assert!(usage.categories.iter().all(|c| c.tokens > 0));
                    }
                }
            }
        }
    }
}
