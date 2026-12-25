use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ocode_config::Config;

#[derive(Debug, Parser)]
#[command(name = "ocode", version, about = "Headless coding agent harness")]
struct Cli {
    #[arg(long, global = true, help = "Project root (defaults to the current directory)")]
    project: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(about = "Inspect available tools, linkers, providers, and system resources")]
    Doctor {
        #[arg(long, help = "Print the report as JSON")]
        json: bool,
    },
    #[command(about = "Run a task")]
    Run,
    #[command(about = "Serve the NDJSON protocol on stdio")]
    Serve,
    #[command(about = "Show task status")]
    Status,
    #[command(about = "Clean up worktrees and interrupted tasks")]
    Cleanup,
    #[command(about = "Inspect or review the taste graph")]
    Taste,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let project_root = cli
        .project
        .clone()
        .or_else(|| std::env::current_dir().ok());
    match cli.command {
        Command::Doctor { json } => {
            let config = match Config::load(project_root.as_deref()) {
                Ok(config) => config,
                Err(error) => {
                    eprintln!("ocode: {error}");
                    return ExitCode::from(2);
                }
            };
            let report = ocode_tools::doctor::collect(&config, project_root.as_deref());
            if json {
                match serde_json::to_string_pretty(&report) {
                    Ok(rendered) => println!("{rendered}"),
                    Err(error) => {
                        eprintln!("ocode: {error}");
                        return ExitCode::from(1);
                    }
                }
            } else {
                print!("{}", ocode_tools::doctor::render_text(&report));
            }
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("ocode: {:?} is not implemented yet", other);
            ExitCode::from(2)
        }
    }
}
