use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use ocode_core::{PonytailMode, PolicyMode, Pricing, WorkflowMode, WriteMode};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConfigScope {
    #[default]
    Global,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Dialect {
    #[default]
    Openai,
    Anthropic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MaxTokensField {
    #[default]
    MaxTokens,
    MaxCompletionTokens,
}

impl MaxTokensField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MaxTokens => "max_tokens",
            Self::MaxCompletionTokens => "max_completion_tokens",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SearchProvider {
    #[default]
    Searxng,
    Brave,
    Tavily,
    Exa,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FetchExtractor {
    #[default]
    Legible,
    DomSmoothie,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CuBackend {
    #[default]
    Native,
    Mcp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaxParallel {
    #[default]
    Auto,
    Fixed(u32),
}

impl Serialize for MaxParallel {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::Fixed(count) => serializer.serialize_u32(*count),
        }
    }
}

impl<'de> Deserialize<'de> for MaxParallel {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MaxParallelVisitor;

        impl Visitor<'_> for MaxParallelVisitor {
            type Value = MaxParallel;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("\"auto\" or a positive integer")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                if value == "auto" {
                    Ok(MaxParallel::Auto)
                } else {
                    Err(E::custom(format!(
                        "expected \"auto\" or an integer, got {value:?}"
                    )))
                }
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                u32::try_from(value)
                    .map(MaxParallel::Fixed)
                    .map_err(|_| E::custom("max_parallel does not fit in u32"))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                u32::try_from(value)
                    .map(MaxParallel::Fixed)
                    .map_err(|_| E::custom("max_parallel must be a positive integer"))
            }
        }

        deserializer.deserialize_any(MaxParallelVisitor)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub workflow: WorkflowConfig,
    pub runtime: RuntimeConfig,
    pub budgets: BudgetsConfig,
    pub subagents: SubagentsConfig,
    pub policy: PolicyConfig,
    pub optimization: OptimizationConfig,
    pub taste: TasteConfig,
    pub prompts: PromptsConfig,
    pub tools: ToolsConfig,
    pub github: GithubConfig,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub roles: BTreeMap<String, RoleConfig>,
    pub web: WebConfig,
    pub computer_use: ComputerUseConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            workflow: WorkflowConfig::default(),
            runtime: RuntimeConfig::default(),
            budgets: BudgetsConfig::default(),
            subagents: SubagentsConfig::default(),
            policy: PolicyConfig::default(),
            optimization: OptimizationConfig::default(),
            taste: TasteConfig::default(),
            prompts: PromptsConfig::default(),
            tools: ToolsConfig::default(),
            github: GithubConfig::default(),
            providers: BTreeMap::new(),
            roles: BTreeMap::new(),
            web: WebConfig::default(),
            computer_use: ComputerUseConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowConfig {
    pub default_mode: WorkflowMode,
}

impl Default for WorkflowConfig {
    fn default() -> Self {
        Self {
            default_mode: WorkflowMode::Direct,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeConfig {
    pub max_steps_per_task: u32,
    pub max_review_rounds: u32,
    pub shell_timeout_ms: u64,
    pub shell_kill_grace_ms: u64,
    pub max_output_bytes: usize,
    pub worktree_dir: String,
    pub branch_prefix: String,
    pub sessions_db: String,
    pub compaction_trigger_ratio: f64,
    pub compaction_keep_recent_turns: usize,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            max_steps_per_task: 40,
            max_review_rounds: 3,
            shell_timeout_ms: 60_000,
            shell_kill_grace_ms: 1_500,
            max_output_bytes: 12_288,
            worktree_dir: ".ocode/worktrees".into(),
            branch_prefix: "ocode/".into(),
            sessions_db: "auto".into(),
            compaction_trigger_ratio: 0.78,
            compaction_keep_recent_turns: 4,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BudgetsConfig {
    pub max_tokens_per_task: u64,
    pub max_cost_usd_per_task: f64,
    pub warn_at_ratio: f64,
}

impl Default for BudgetsConfig {
    fn default() -> Self {
        Self {
            max_tokens_per_task: 250_000,
            max_cost_usd_per_task: 5.0,
            warn_at_ratio: 0.8,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SubagentsConfig {
    pub max_parallel: MaxParallel,
    pub max_parallel_cap: u32,
    pub max_depth: u32,
    pub ram_reserve_mb: u64,
    pub auto_worktree_on_write: bool,
}

impl Default for SubagentsConfig {
    fn default() -> Self {
        Self {
            max_parallel: MaxParallel::Auto,
            max_parallel_cap: 12,
            max_depth: 3,
            ram_reserve_mb: 2048,
            auto_worktree_on_write: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicyConfig {
    pub mode: PolicyMode,
    pub approval_timeout_ms: u64,
    pub confirm_pr: bool,
    pub auto_pr_on_bypass: bool,
    pub ignore_deny_on_bypass: bool,
    pub allow_shell_network: bool,
    pub deny_commands: Vec<String>,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            mode: PolicyMode::Safe,
            approval_timeout_ms: 300_000,
            confirm_pr: true,
            auto_pr_on_bypass: false,
            ignore_deny_on_bypass: false,
            allow_shell_network: false,
            deny_commands: vec![
                "rm -rf /".into(),
                "git push --force".into(),
                "git push -f".into(),
                "sudo".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OptimizationConfig {
    pub rtk_enabled: bool,
    pub rtk_bin: String,
    pub rtk_skip_cmds: Vec<String>,
    pub caveman_output: bool,
    pub caveman_compress_taste: bool,
    pub ponytail_mode: PonytailMode,
}

impl Default for OptimizationConfig {
    fn default() -> Self {
        Self {
            rtk_enabled: true,
            rtk_bin: "rtk".into(),
            rtk_skip_cmds: vec!["git diff".into(), "git show".into(), "difft".into()],
            caveman_output: true,
            caveman_compress_taste: true,
            ponytail_mode: PonytailMode::Full,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TasteConfig {
    pub global_db: String,
    pub project_graph: String,
    pub project_md: String,
    pub project_local_db: String,
    pub project_write_mode: WriteMode,
    pub global_write_mode: WriteMode,
    pub context_token_budget: u32,
    pub auto_export_md: bool,
}

impl Default for TasteConfig {
    fn default() -> Self {
        Self {
            global_db: "auto".into(),
            project_graph: ".ocode/taste.graph.jsonl".into(),
            project_md: ".ocode/taste.md".into(),
            project_local_db: ".ocode/local.db".into(),
            project_write_mode: WriteMode::Propose,
            global_write_mode: WriteMode::Auto,
            context_token_budget: 450,
            auto_export_md: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptsConfig {
    pub main: String,
    pub subagent: String,
    pub reviewer: String,
    pub extractor: String,
}

impl Default for PromptsConfig {
    fn default() -> Self {
        Self {
            main: "builtin".into(),
            subagent: "builtin".into(),
            reviewer: "builtin".into(),
            extractor: "builtin".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolsConfig {
    pub search_text: Vec<String>,
    pub find_files: Vec<String>,
    pub json: Vec<String>,
    pub awk: Vec<String>,
    pub disk_usage: Vec<String>,
    pub ast_search: Vec<String>,
    pub diff: Vec<String>,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            search_text: vec!["bgrep".into(), "rg".into(), "grep".into()],
            find_files: vec!["bfd".into(), "fd".into(), "find".into()],
            json: vec!["bjq".into(), "jaq".into(), "jq".into()],
            awk: vec!["bawk".into(), "mawk".into(), "awk".into()],
            disk_usage: vec!["bdu".into(), "dua".into(), "dust".into()],
            ast_search: vec!["sg".into(), "ast-grep".into()],
            diff: vec!["difft".into(), "git".into()],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GithubConfig {
    pub cli: String,
    pub default_base: String,
    pub default_draft: bool,
}

impl Default for GithubConfig {
    fn default() -> Self {
        Self {
            cli: "gh".into(),
            default_base: "main".into(),
            default_draft: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderConfig {
    pub dialect: Dialect,
    pub base_url: String,
    pub api_key_env: String,
    pub anthropic_version: Option<String>,
    pub max_tokens_field: MaxTokensField,
    pub supports_temperature: bool,
    pub supports_prompt_cache: bool,
    pub stream_include_usage: bool,
    pub reasoning_field: Option<String>,
    pub pricing: Pricing,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            dialect: Dialect::Openai,
            base_url: String::new(),
            api_key_env: String::new(),
            anthropic_version: None,
            max_tokens_field: MaxTokensField::MaxTokens,
            supports_temperature: true,
            supports_prompt_cache: false,
            stream_include_usage: false,
            reasoning_field: None,
            pricing: Pricing::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RoleConfig {
    pub provider: String,
    pub model: String,
    pub context_window: u32,
    pub temperature: Option<f32>,
    pub max_tokens: u32,
}

impl Default for RoleConfig {
    fn default() -> Self {
        Self {
            provider: String::new(),
            model: String::new(),
            context_window: 200_000,
            temperature: None,
            max_tokens: 4096,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebConfig {
    pub enabled: bool,
    pub search_provider: SearchProvider,
    pub searxng_url: String,
    pub api_key_env: Option<String>,
    pub fetch_extractor: FetchExtractor,
    pub fetch_max_bytes: usize,
    pub fetch_timeout_ms: u64,
    pub block_private_ips: bool,
    pub allow_domains: Vec<String>,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            search_provider: SearchProvider::Searxng,
            searxng_url: "http://127.0.0.1:8080".into(),
            api_key_env: None,
            fetch_extractor: FetchExtractor::Legible,
            fetch_max_bytes: 262_144,
            fetch_timeout_ms: 15_000,
            block_private_ips: true,
            allow_domains: vec![
                "docs.rs".into(),
                "doc.rust-lang.org".into(),
                "github.com".into(),
                "raw.githubusercontent.com".into(),
                "developer.mozilla.org".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputerUseConfig {
    pub enabled: bool,
    pub backend: CuBackend,
    pub prefer_accessibility_tree: bool,
    pub allow_scripting: bool,
    pub require_approval_per_action: bool,
    pub screenshot_max_width: u32,
}

impl Default for ComputerUseConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            backend: CuBackend::Native,
            prefer_accessibility_tree: true,
            allow_scripting: false,
            require_approval_per_action: true,
            screenshot_max_width: 1280,
        }
    }
}

impl Config {
    pub fn resolve_project_path(&self, configured: &str, project_root: &Path) -> std::path::PathBuf {
        crate::paths::resolve(configured, project_root)
    }
}
