//! Turns the resolved effort into each provider's thinking and effort request fields.

use ocode_config::{ProviderConfig, RoleConfig};
use ocode_core::{CompletionRequest, ContentBlock, Effort, Message, Role};
use serde_json::{Value, json};

/// Marks a `redacted_thinking` payload kept in a thinking block's signature. Signatures are
/// base64, so the prefix cannot collide with a real one.
pub(crate) const REDACTED_PREFIX: &str = "redacted:";
/// Marks vendor data attached to an OpenAI-dialect tool call, kept so it can be echoed back.
pub(crate) const TOOL_EXTRA_PREFIX: &str = "extra:";
/// Marks a Responses API item kept to be sent back.
pub(crate) const RESPONSES_PREFIX: &str = "openai:";

/// Whether the signature is one Anthropic issued, not data another adapter keeps there.
pub(crate) fn is_vendor_data(signature: &str) -> bool {
    signature.starts_with(TOOL_EXTRA_PREFIX) || signature.starts_with(RESPONSES_PREFIX)
}

const INTERLEAVED_BETA: &str = "interleaved-thinking-2025-05-14";
const MIN_BUDGET: u32 = 1024;
const ADAPTIVE_OUTPUT_CAP: u32 = 128_000;
const BUDGET_OUTPUT_CAP: u32 = 64_000;
const OPUS_4_OUTPUT_CAP: u32 = 32_000;

pub(crate) fn resolve_effort(role: &RoleConfig, request: &CompletionRequest) -> Option<Effort> {
    request.effort.or(role.effort)
}

/// Tokens of thinking to make room for at each level.
fn headroom(effort: Effort) -> u32 {
    match effort {
        Effort::Off => 0,
        Effort::Low => 2_048,
        Effort::Medium => 8_192,
        Effort::High => 16_384,
        Effort::Max => 32_000,
    }
}

/// `max_tokens` keeps its configured meaning, room for the answer; thinking goes on top.
fn with_headroom(max_tokens: u32, effort: Effort, cap: u32) -> u32 {
    max_tokens
        .saturating_add(headroom(effort))
        .min(cap.max(max_tokens))
}

#[derive(Debug, Clone, Copy)]
struct ClaudeModel<'a> {
    family: &'a str,
    /// `None` for names without a version, which are treated as current models.
    version: Option<(u32, u32)>,
}

impl ClaudeModel<'_> {
    fn parse(model: &str) -> Option<ClaudeModel<'_>> {
        let rest = &model[model.find("claude")? + "claude".len()..];
        let mut family = "";
        let mut numbers = Vec::new();
        for part in rest.split(['-', '.', '@', ':', '_']) {
            match part.parse::<u32>() {
                // Longer numbers are snapshot dates.
                Ok(number) if part.len() <= 2 => numbers.push(number),
                Ok(_) => {}
                Err(_) if matches!(part, "opus" | "sonnet" | "haiku" | "fable" | "mythos") => {
                    family = part;
                }
                Err(_) => {}
            }
        }
        let version = numbers
            .first()
            .map(|major| (*major, numbers.get(1).copied().unwrap_or(0)));
        Some(ClaudeModel { family, version })
    }

    /// Models that predate adaptive thinking and take a fixed budget.
    fn takes_budget(&self) -> bool {
        self.version.is_some_and(|version| version < (4, 6))
    }

    fn thinks_at_all(&self) -> bool {
        self.version.is_none_or(|version| version >= (3, 7))
    }

    fn thinks_by_default(&self) -> bool {
        matches!(self.family, "fable" | "mythos")
            || self.version.is_some_and(|version| version >= (5, 0))
    }

    fn cannot_disable(&self) -> bool {
        matches!(self.family, "fable" | "mythos")
            || (matches!(self.family, "opus" | "sonnet")
                && self.version.is_some_and(|version| version >= (5, 5)))
    }

    fn rejects_temperature(&self) -> bool {
        self.version.is_none_or(|version| version >= (4, 7))
    }

    fn output_cap(&self) -> u32 {
        match self.version {
            Some((4, 0 | 1)) if self.family == "opus" => OPUS_4_OUTPUT_CAP,
            _ => BUDGET_OUTPUT_CAP,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct AnthropicThinking {
    pub thinking: Option<Value>,
    pub output_config: Option<Value>,
    pub max_tokens: u32,
    pub omit_temperature: bool,
    pub beta: Option<&'static str>,
}

/// `send` is false once the server has rejected these fields.
pub(crate) fn anthropic(
    model: &str,
    role: &RoleConfig,
    request: &CompletionRequest,
    max_tokens: u32,
    send: bool,
) -> AnthropicThinking {
    let claude = ClaudeModel::parse(model);
    let mut out = AnthropicThinking {
        max_tokens,
        omit_temperature: claude.is_some_and(|claude| claude.rejects_temperature()),
        ..AnthropicThinking::default()
    };
    if !send {
        return out;
    }
    let effort = resolve_effort(role, request);
    let display = if role.show_thinking {
        "summarized"
    } else {
        "omitted"
    };
    match (claude, effort) {
        // Changes only what is returned: these models think without being asked.
        (Some(claude), None) if claude.thinks_by_default() && role.show_thinking => {
            out.thinking = Some(json!({"type": "adaptive", "display": display}));
        }
        (_, None) => {}
        (None, Some(Effort::Off)) => out.thinking = Some(json!({"type": "disabled"})),
        (Some(claude), Some(Effort::Off)) => {
            if claude.cannot_disable() {
                out.output_config = Some(json!({"effort": "low"}));
                if claude.family == "sonnet" && claude.version == Some((5, 5)) {
                    out.thinking = Some(json!({"type": "between_tools"}));
                }
            } else if claude.thinks_by_default() {
                out.thinking = Some(json!({"type": "disabled"}));
            }
        }
        (Some(claude), Some(effort)) if !claude.takes_budget() => {
            out.thinking = Some(json!({"type": "adaptive", "display": display}));
            out.output_config = Some(json!({"effort": effort.as_str()}));
            out.max_tokens = with_headroom(max_tokens, effort, ADAPTIVE_OUTPUT_CAP);
            out.omit_temperature = true;
        }
        (claude, Some(effort)) => {
            if claude.is_some_and(|claude| !claude.thinks_at_all())
                || tool_turn_lacks_thinking(&request.messages)
            {
                return out;
            }
            let cap = claude.map_or(BUDGET_OUTPUT_CAP, |claude| claude.output_cap());
            let total = with_headroom(max_tokens, effort, cap);
            let budget = headroom(effort).min(total.saturating_sub(MIN_BUDGET));
            if budget < MIN_BUDGET {
                return out;
            }
            out.thinking = Some(json!({"type": "enabled", "budget_tokens": budget}));
            out.max_tokens = total;
            out.omit_temperature = true;
            let interleaves = claude
                .is_some_and(|claude| claude.version.is_some_and(|version| version >= (4, 0)));
            if interleaves && !request.tools.is_empty() {
                out.beta = Some(INTERLEAVED_BETA);
            }
        }
    }
    out
}

/// With a fixed budget the API refuses to continue a tool loop whose turn did not start with a
/// signed thinking block, as happens after a model switch or a switch from effort off.
fn tool_turn_lacks_thinking(messages: &[Message]) -> bool {
    let continues_tools = messages
        .last()
        .is_some_and(|message| !message.tool_results().is_empty());
    if !continues_tools {
        return false;
    }
    let turn_start = messages
        .iter()
        .rposition(|message| message.role == Role::User && message.tool_results().is_empty())
        .map_or(0, |index| index + 1);
    messages[turn_start..]
        .iter()
        .find(|message| message.role == Role::Assistant)
        .is_some_and(|message| {
            !message.content.iter().any(|block| {
                matches!(block, ContentBlock::Thinking { signature: Some(signature), .. }
                    if !is_vendor_data(signature))
            })
        })
}

pub(crate) fn is_claude(model: &str) -> bool {
    ClaudeModel::parse(model).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Vendor {
    Openai,
    Openrouter,
    Deepseek,
    Groq,
    Gemini,
    Other,
}

fn vendor(base_url: &str) -> Vendor {
    let rest = base_url
        .split_once("://")
        .map_or(base_url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    match host.split(':').next().unwrap_or_default() {
        "api.openai.com" => Vendor::Openai,
        "openrouter.ai" => Vendor::Openrouter,
        "api.deepseek.com" => Vendor::Deepseek,
        "api.groq.com" => Vendor::Groq,
        "generativelanguage.googleapis.com" => Vendor::Gemini,
        _ => Vendor::Other,
    }
}

#[derive(Debug, Default)]
pub(crate) struct OpenaiThinking {
    pub fields: Vec<(&'static str, Value)>,
    pub max_tokens: u32,
    pub omit_temperature: bool,
}

pub(crate) fn openai(
    provider: &ProviderConfig,
    effort: Option<Effort>,
    max_tokens: u32,
) -> OpenaiThinking {
    let mut out = OpenaiThinking {
        max_tokens,
        ..OpenaiThinking::default()
    };
    let Some(effort) = effort else {
        return out;
    };
    let vendor = vendor(&provider.base_url);
    let level = match (effort, vendor) {
        (Effort::Off, _) => "none",
        (Effort::Max, Vendor::Openrouter | Vendor::Deepseek) => "max",
        (Effort::Max, Vendor::Groq) => "high",
        (Effort::Max, _) => "xhigh",
        (effort, _) => effort.as_str(),
    };
    match vendor {
        Vendor::Openrouter => out.fields.push(("reasoning", json!({"effort": level}))),
        Vendor::Deepseek if effort == Effort::Off => {
            out.fields.push(("thinking", json!({"type": "disabled"})));
        }
        Vendor::Deepseek => {
            out.fields.push(("thinking", json!({"type": "enabled"})));
            out.fields.push(("reasoning_effort", json!(level)));
        }
        _ => out.fields.push(("reasoning_effort", json!(level))),
    }
    // Only where reasoning is known to share the output limit and the limit is large.
    if matches!(vendor, Vendor::Openai | Vendor::Deepseek) {
        out.max_tokens = with_headroom(max_tokens, effort, ADAPTIVE_OUTPUT_CAP);
    }
    out.omit_temperature = vendor == Vendor::Openai && effort != Effort::Off;
    out
}

#[derive(Debug)]
pub(crate) struct ResponsesThinking {
    pub effort: Option<&'static str>,
    pub wants_summary: bool,
    pub max_tokens: u32,
    pub omit_temperature: bool,
}

/// OpenAI's reasoning families, which think even when not asked to.
fn is_openai_reasoning_model(model: &str) -> bool {
    model.starts_with("gpt-5")
        || model.starts_with("gpt-6")
        || model
            .strip_prefix('o')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

pub(crate) fn responses(
    provider: &ProviderConfig,
    model: &str,
    effort: Option<Effort>,
    max_tokens: u32,
) -> ResponsesThinking {
    let official = vendor(&provider.base_url) == Vendor::Openai;
    let reasons = official && is_openai_reasoning_model(model);
    let active = effort.is_some_and(|effort| effort != Effort::Off);
    let mut out = ResponsesThinking {
        effort: effort.map(|effort| crate::responses::level(effort, model)),
        wants_summary: active || (effort.is_none() && reasons),
        max_tokens,
        omit_temperature: official && (active || (effort.is_none() && reasons)),
    };
    // The limit covers reasoning too, and unset effort means medium.
    if official {
        let room = effort.or(reasons.then_some(Effort::Medium));
        if let Some(room) = room {
            out.max_tokens = with_headroom(max_tokens, room, ADAPTIVE_OUTPUT_CAP);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(effort: Option<Effort>) -> CompletionRequest {
        CompletionRequest {
            model: String::new(),
            system: None,
            messages: vec![Message::user("hi")],
            tools: Vec::new(),
            max_tokens: 0,
            temperature: None,
            effort,
        }
    }

    fn plan(model: &str, effort: Option<Effort>) -> AnthropicThinking {
        anthropic(model, &RoleConfig::default(), &request(effort), 4096, true)
    }

    #[test]
    fn model_names_parse_across_platform_spellings() {
        for (name, family, version) in [
            ("claude-opus-5-6", "opus", Some((5, 6))),
            ("claude-sonnet-4-20250514", "sonnet", Some((4, 0))),
            ("claude-3-7-sonnet-20250219", "sonnet", Some((3, 7))),
            ("anthropic/claude-sonnet-4.5", "sonnet", Some((4, 5))),
            ("claude-opus-4-5@20251101", "opus", Some((4, 5))),
            ("claude-mythos-preview", "mythos", None),
        ] {
            let model = ClaudeModel::parse(name).unwrap();
            assert_eq!((model.family, model.version), (family, version), "{name}");
        }
        assert!(ClaudeModel::parse("glm-4.6").is_none());
    }

    #[test]
    fn current_models_get_adaptive_thinking_and_effort() {
        for model in ["claude-sonnet-4-6", "claude-opus-4-8", "claude-opus-5-6"] {
            let plan = plan(model, Some(Effort::Max));
            assert_eq!(
                plan.thinking,
                Some(json!({"type": "adaptive", "display": "summarized"})),
                "{model}"
            );
            assert_eq!(plan.output_config, Some(json!({"effort": "max"})));
            assert_eq!(plan.max_tokens, 4096 + 32_000);
            assert!(plan.omit_temperature);
            assert_eq!(plan.beta, None);
        }
    }

    #[test]
    fn older_models_get_a_budget_below_max_tokens() {
        let haiku = plan("claude-haiku-4-5", Some(Effort::High));
        assert_eq!(
            haiku.thinking,
            Some(json!({"type": "enabled", "budget_tokens": 16_384}))
        );
        assert_eq!(haiku.output_config, None);
        assert_eq!(haiku.max_tokens, 4096 + 16_384);

        let mut big = request(Some(Effort::Max));
        big.max_tokens = 30_000;
        let opus = anthropic(
            "claude-opus-4-1",
            &RoleConfig::default(),
            &big,
            30_000,
            true,
        );
        assert_eq!(opus.max_tokens, 32_000);
        assert_eq!(opus.thinking.unwrap()["budget_tokens"], 30_976);

        assert_eq!(plan("claude-3-5-haiku", Some(Effort::High)).thinking, None);
    }

    #[test]
    fn interleaving_beta_is_sent_only_for_budget_models_with_tools() {
        let mut with_tools = request(Some(Effort::Low));
        with_tools.tools = vec![ocode_core::ToolSpec {
            name: "t".into(),
            description: "d".into(),
            input_schema: json!({"type": "object"}),
        }];
        let role = RoleConfig::default();
        let old = anthropic("claude-sonnet-4-5", &role, &with_tools, 4096, true);
        assert_eq!(old.beta, Some(INTERLEAVED_BETA));
        let new = anthropic("claude-sonnet-4-6", &role, &with_tools, 4096, true);
        assert_eq!(new.beta, None);
    }

    #[test]
    fn budget_thinking_is_left_off_inside_a_tool_turn_without_thinking() {
        let mut pending = request(Some(Effort::Low));
        let call = ContentBlock::tool_use("t1", "read", json!({}));
        pending.messages = vec![
            Message::user("go"),
            Message::new(Role::Assistant, vec![call.clone()]),
            Message::new(
                Role::Tool,
                vec![ContentBlock::tool_result("t1", "ok", false)],
            ),
        ];
        let role = RoleConfig::default();
        let without = anthropic("claude-haiku-4-5", &role, &pending, 4096, true);
        assert_eq!(without.thinking, None);
        assert_eq!(without.max_tokens, 4096);

        pending.messages[1].content.insert(
            0,
            ContentBlock::Thinking {
                text: "why".into(),
                signature: Some("sig".into()),
            },
        );
        let with = anthropic("claude-haiku-4-5", &role, &pending, 4096, true);
        assert!(with.thinking.is_some());
    }

    #[test]
    fn off_disables_only_where_the_model_allows_it() {
        for model in ["claude-opus-5", "claude-sonnet-5", "claude-haiku-5-5"] {
            let plan = plan(model, Some(Effort::Off));
            assert_eq!(plan.thinking, Some(json!({"type": "disabled"})), "{model}");
            assert_eq!(plan.output_config, None);
        }
        for model in ["claude-opus-5-6", "claude-sonnet-5-6", "claude-fable-5"] {
            let plan = plan(model, Some(Effort::Off));
            assert_eq!(plan.thinking, None, "{model}");
            assert_eq!(plan.output_config, Some(json!({"effort": "low"})));
        }
        assert_eq!(
            plan("claude-sonnet-5-5", Some(Effort::Off)).thinking,
            Some(json!({"type": "between_tools"}))
        );
        for model in ["claude-opus-4-8", "claude-haiku-4-5"] {
            let plan = plan(model, Some(Effort::Off));
            assert_eq!((plan.thinking, plan.output_config), (None, None), "{model}");
        }
    }

    #[test]
    fn unset_effort_only_asks_to_see_thinking_that_already_happens() {
        let current = plan("claude-opus-5-6", None);
        assert_eq!(
            current.thinking,
            Some(json!({"type": "adaptive", "display": "summarized"}))
        );
        assert_eq!(current.output_config, None);
        assert_eq!(current.max_tokens, 4096);
        assert_eq!(plan("claude-sonnet-4-6", None).thinking, None);
        assert_eq!(plan("some-local-model", None).thinking, None);

        let hidden = RoleConfig {
            show_thinking: false,
            ..RoleConfig::default()
        };
        let plan = anthropic("claude-opus-5-6", &hidden, &request(None), 4096, true);
        assert_eq!(plan.thinking, None);
    }

    #[test]
    fn request_effort_beats_role_effort() {
        let role = RoleConfig {
            effort: Some(Effort::Low),
            ..RoleConfig::default()
        };
        assert_eq!(resolve_effort(&role, &request(None)), Some(Effort::Low));
        assert_eq!(
            resolve_effort(&role, &request(Some(Effort::High))),
            Some(Effort::High)
        );
        assert_eq!(resolve_effort(&RoleConfig::default(), &request(None)), None);
    }

    fn openai_at(base_url: &str, effort: Effort) -> OpenaiThinking {
        let provider = ProviderConfig {
            base_url: base_url.into(),
            ..ProviderConfig::default()
        };
        openai(&provider, Some(effort), 4096)
    }

    #[test]
    fn official_reasoning_models_get_summaries_and_room_without_effort() {
        let at = |url: &str, model: &str, effort| {
            let provider = ProviderConfig {
                base_url: url.into(),
                ..ProviderConfig::default()
            };
            responses(&provider, model, effort, 4096)
        };
        let official = "https://api.openai.com/v1";
        let unset = at(official, "gpt-6-sol", None);
        assert!(unset.wants_summary && unset.omit_temperature);
        assert_eq!((unset.effort, unset.max_tokens), (None, 4096 + 8_192));
        let plain = at(official, "gpt-4.1", None);
        assert!(!plain.wants_summary && !plain.omit_temperature);
        assert_eq!(plain.max_tokens, 4096);
        let local = at("http://localhost:1/v1", "gpt-6-sol", None);
        assert!(!local.wants_summary);
        assert_eq!(local.max_tokens, 4096);
        let max = |model| at(official, model, Some(Effort::Max)).effort;
        assert_eq!(max("gpt-5.4"), Some("xhigh"));
        assert_eq!(max("gpt-6-sol"), Some("max"));
        assert_eq!(at(official, "o3", Some(Effort::Off)).effort, Some("none"));
    }

    #[test]
    fn openai_compatible_fields_follow_the_vendor() {
        let cases = [
            ("https://api.openai.com/v1", json!("xhigh")),
            ("http://localhost:11434/v1", json!("xhigh")),
            ("https://api.groq.com/openai/v1", json!("high")),
        ];
        for (url, level) in cases {
            assert_eq!(
                openai_at(url, Effort::Max).fields,
                vec![("reasoning_effort", level)],
                "{url}"
            );
        }
        assert_eq!(
            openai_at("https://openrouter.ai/api/v1", Effort::Off).fields,
            vec![("reasoning", json!({"effort": "none"}))]
        );
        assert_eq!(
            openai_at("https://api.deepseek.com", Effort::Low).fields,
            vec![
                ("thinking", json!({"type": "enabled"})),
                ("reasoning_effort", json!("low")),
            ]
        );
        assert_eq!(
            openai_at("https://api.deepseek.com", Effort::Off).fields,
            vec![("thinking", json!({"type": "disabled"}))]
        );
        let official = openai_at("https://api.openai.com/v1", Effort::Medium);
        assert!(official.omit_temperature);
        assert_eq!(official.max_tokens, 4096 + 8_192);
        let local = openai_at("http://localhost:1234/v1", Effort::Medium);
        assert!(!local.omit_temperature);
        assert_eq!(local.max_tokens, 4096);
    }
}
