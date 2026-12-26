//! The `ocode` binary.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use ocode_config::Config;
use ocode_core::OcodeError;

mod approvals;
mod args;
mod auth;
mod chat;
mod commands;
mod editor;
mod maintenance;
mod markdown;
mod project;
mod render;
mod run;
mod serve;
mod sessions;
mod setup;
mod turn;
mod ui;

use args::{ChatArgs, Cli, Command, McpAction};

const EXIT_FAILURE: u8 = 1;
/// Nothing can run until the setup or the configuration is fixed. 2 is clap's usage error.
const EXIT_CONFIG: u8 = 3;
const EXIT_BUDGET: u8 = 4;
const EXIT_MAX_STEPS: u8 = 5;
const EXIT_INTERRUPTED: u8 = 130;

/// An error with the exit code it ends the process with.
#[derive(Debug)]
pub struct Failure {
    pub code: u8,
    pub message: String,
}

impl Failure {
    pub fn general(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_FAILURE,
            message: message.into(),
        }
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self {
            code: EXIT_CONFIG,
            message: message.into(),
        }
    }
}

impl From<OcodeError> for Failure {
    fn from(error: OcodeError) -> Self {
        let code = match error {
            OcodeError::Config(_) => EXIT_CONFIG,
            _ => EXIT_FAILURE,
        };
        Self {
            code,
            message: error.to_string(),
        }
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        OcodeError::from(error).into()
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let project_root = cli
        .project
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("ocode: failed to start runtime: {error}");
            return ExitCode::from(EXIT_FAILURE);
        }
    };
    let command = cli
        .command
        .unwrap_or_else(|| Command::Chat(ChatArgs::default()));
    let result = runtime.block_on(dispatch(command, project_root));
    // A pending read of standard input must not keep the process alive.
    runtime.shutdown_background();
    match result {
        Ok(code) => ExitCode::from(code),
        Err(failure) => {
            eprintln!("ocode: {}", ui::sanitize(&failure.message));
            ExitCode::from(failure.code)
        }
    }
}

async fn dispatch(command: Command, project_root: PathBuf) -> Result<u8, Failure> {
    let load = || Config::load(Some(&project_root));
    match command {
        Command::Chat(args) => chat::chat(project_root, args).await?,
        Command::Run(args) => return run::run(project_root, args).await,
        Command::Init(args) => auth::init(args, &load()?)?,
        Command::Auth { action } => auth::auth(action, &load()?).await?,
        Command::Trust { yes } => project::trust_project(&project_root, yes)?,
        Command::Mcp {
            action: McpAction::List { json },
        } => project::mcp_list(&project_root, json).await?,
        Command::Ui { port, no_open } => maintenance::ui(project_root, port, no_open).await?,
        Command::Completions { shell } => maintenance::completions(shell),
        Command::Doctor { json } => maintenance::doctor(json, &project_root)?,
        Command::Session { action } => sessions::command(action, &project_root)?,
        Command::Serve => serve::serve(project_root).await?,
        Command::Status { json } => maintenance::status(json, &project_root)?,
        Command::Cleanup { dry_run } => maintenance::cleanup(dry_run, &project_root)?,
        Command::Taste { action } => maintenance::taste(action, &project_root)?,
    }
    Ok(0)
}
