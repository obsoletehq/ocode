//! The command line.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use ocode_core::{Effort, PolicyMode, WorkflowMode};

#[derive(Debug, Parser)]
#[command(name = "ocode", version, about = "Coding agent for the terminal")]
pub struct Cli {
    #[arg(
        long,
        global = true,
        help = "Project root (defaults to the current directory)"
    )]
    pub project: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Permission and model flags of `run` and `chat`.
#[derive(Debug, Args, Default, Clone)]
pub struct SessionFlags {
    #[arg(long, value_parser = parse_mode, help = "Permission mode: plan, ask, safe or bypass")]
    pub mode: Option<PolicyMode>,
    #[arg(
        long,
        alias = "dangerously-skip-permissions",
        conflicts_with = "mode",
        help = "Never ask for permission (same as --mode bypass)"
    )]
    pub bypass: bool,
    #[arg(long, value_name = "PROVIDER/MODEL", help = "Model for this session")]
    pub model: Option<String>,
    #[arg(long, value_parser = parse_effort, help = "Thinking effort: off, low, medium, high or max")]
    pub effort: Option<Effort>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
    StreamJson,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// The prompt; read from standard input when absent or `-`
    #[arg(trailing_var_arg = true)]
    pub prompt: Vec<String>,
    #[arg(long, value_parser = parse_workflow)]
    pub workflow: Option<WorkflowMode>,
    #[arg(long, help = "Approve the PR without prompting")]
    pub yes: bool,
    #[arg(
        long,
        help = "Agent profile: build, plan, general, explore, or a custom name"
    )]
    pub agent: Option<String>,
    #[arg(long, help = "Continue a saved chat session by id or id prefix")]
    pub session: Option<String>,
    #[arg(
        long = "continue",
        help = "Continue the most recent chat session, or start one"
    )]
    pub continue_session: bool,
    #[arg(long, value_enum, default_value_t)]
    pub output_format: OutputFormat,
    #[command(flatten)]
    pub flags: SessionFlags,
}

#[derive(Debug, Args, Default)]
pub struct ChatArgs {
    #[arg(long, help = "Resume a saved chat session by id or id prefix")]
    pub resume: Option<String>,
    #[arg(long, help = "Open a specific chat session by id or id prefix")]
    pub session: Option<String>,
    #[arg(
        long,
        help = "Agent profile: build, plan, general, explore, or a custom name"
    )]
    pub agent: Option<String>,
    #[command(flatten)]
    pub flags: SessionFlags,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    #[command(about = "Talk to the agent in one conversation that keeps context (default)")]
    Chat(ChatArgs),
    #[command(about = "Run one task and exit")]
    Run(RunArgs),
    #[command(about = "First-run setup: choose a provider")]
    Init(InitArgs),
    #[command(about = "Sign-in state of the providers")]
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    #[command(about = "Allow this project's MCP servers and hooks to run")]
    Trust {
        #[arg(long, help = "Trust without asking")]
        yes: bool,
    },
    #[command(about = "Model Context Protocol servers")]
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    #[command(about = "Open the web interface")]
    Ui {
        #[arg(long, default_value_t = 0, help = "0 picks a free port")]
        port: u16,
        #[arg(long, help = "Do not open a browser")]
        no_open: bool,
    },
    #[command(about = "Print a shell completion script")]
    Completions { shell: clap_complete::Shell },
    #[command(about = "Inspect available tools, linkers, providers, and system resources")]
    Doctor {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "List, inspect, export, import, or delete chat sessions")]
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },
    #[command(about = "Serve the NDJSON protocol on stdin/stdout")]
    Serve,
    #[command(about = "Show the task journal")]
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Remove worktrees and clear interrupted tasks")]
    Cleanup {
        #[arg(long)]
        dry_run: bool,
    },
    #[command(about = "Inspect or review the taste graph")]
    Taste {
        #[command(subcommand)]
        action: TasteAction,
    },
}

#[derive(Debug, Args, Default)]
pub struct InitArgs {
    #[arg(long, help = "claude, custom, or a known service such as anthropic")]
    pub provider: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(
        long,
        help = "Name of the environment variable holding the API key (never the key)"
    )]
    pub key_env: Option<String>,
    #[arg(long, help = "Endpoint of a custom OpenAI-compatible provider")]
    pub base_url: Option<String>,
    #[arg(long, help = "Replace an already configured model")]
    pub force: bool,
}

#[derive(Debug, Subcommand)]
pub enum AuthAction {
    #[command(about = "Show who is signed in and which key variables are set")]
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Sign in through the provider's own tool")]
    Login {
        #[arg(value_parser = ["claude"])]
        provider: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum McpAction {
    #[command(about = "List configured servers")]
    List {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SessionAction {
    #[command(about = "List saved chat sessions")]
    List {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Print a saved transcript")]
    Show { id: String },
    #[command(about = "Delete a saved chat session")]
    Delete { id: String },
    #[command(about = "Rename a saved chat session")]
    Rename { id: String, title: String },
    #[command(about = "Export a session as JSON")]
    Export {
        id: String,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    #[command(about = "Import a session from a JSON export")]
    Import { file: PathBuf },
}

#[derive(Debug, Subcommand)]
pub enum TasteAction {
    Pending {
        #[arg(long)]
        json: bool,
    },
    Export,
    Review {
        node_id: String,
        #[arg(long)]
        approve: bool,
    },
    Materialize,
}

fn parse_workflow(value: &str) -> Result<WorkflowMode, String> {
    match value {
        "direct" => Ok(WorkflowMode::Direct),
        "pr" => Ok(WorkflowMode::Pr),
        other => Err(format!("expected direct or pr, got {other:?}")),
    }
}

fn parse_mode(value: &str) -> Result<PolicyMode, String> {
    value
        .parse()
        .map_err(|_| "expected plan, ask, safe or bypass".to_owned())
}

fn parse_effort(value: &str) -> Result<Effort, String> {
    value
        .parse()
        .map_err(|_| "expected off, low, medium, high or max".to_owned())
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn the_command_line_is_consistent() {
        Cli::command().debug_assert();
        let cli = Cli::parse_from(["ocode", "run", "--dangerously-skip-permissions", "hi"]);
        let Some(Command::Run(run)) = cli.command else {
            panic!("not run")
        };
        assert!(run.flags.bypass);
        assert!(Cli::try_parse_from(["ocode", "chat", "--bypass", "--mode", "plan"]).is_err());
    }
}
