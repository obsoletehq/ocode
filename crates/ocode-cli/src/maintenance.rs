//! doctor, status, cleanup, taste, ui and completions.

use std::path::{Path, PathBuf};

use clap::CommandFactory;
use ocode_config::Config;
use ocode_core::{Result, TaskStatus};
use ocode_runtime::SessionsDb;
use ocode_server::ServerOptions;

use crate::args::{Cli, TasteAction};
use crate::ui::{one_line, sanitize};

pub fn doctor(json: bool, project_root: &Path) -> Result<()> {
    let config = Config::load(Some(project_root))?;
    let report = ocode_tools::doctor::collect(&config, Some(project_root));
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", ocode_tools::doctor::render_text(&report));
    }
    Ok(())
}

pub async fn ui(project_root: PathBuf, port: u16, no_open: bool) -> Result<()> {
    ocode_server::serve(ServerOptions {
        project_root,
        port,
        open_browser: !no_open,
        assets: None,
    })
    .await
}

pub fn completions(shell: clap_complete::Shell) {
    clap_complete::generate(shell, &mut Cli::command(), "ocode", &mut std::io::stdout());
}

pub fn status(json: bool, project_root: &Path) -> Result<()> {
    let config = Config::load(Some(project_root))?;
    let db_path = ocode_config::sessions_db_path(&config.runtime.sessions_db, project_root);
    let db = SessionsDb::open(&db_path)?;
    let _ = db.reconcile()?;
    let records = db.list()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&records)?);
        return Ok(());
    }
    if records.is_empty() {
        println!("no tasks recorded");
        return Ok(());
    }
    for record in records {
        println!(
            "{}  {:<12}  {}",
            record.id,
            status_label(record.status),
            one_line(&record.worktree.unwrap_or_default())
        );
    }
    Ok(())
}

fn status_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "queued",
        TaskStatus::Working => "working",
        TaskStatus::Testing => "testing",
        TaskStatus::Reviewing => "reviewing",
        TaskStatus::Fixing => "fixing",
        TaskStatus::PausedBudget => "paused_budget",
        TaskStatus::Interrupted => "interrupted",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
    }
}

pub fn cleanup(dry_run: bool, project_root: &Path) -> Result<()> {
    let config = Config::load(Some(project_root))?;
    let worktree_dir = project_root.join(&config.runtime.worktree_dir);
    let repo = ocode_git::GitRepo::open(project_root).ok();
    let db_path = ocode_config::sessions_db_path(&config.runtime.sessions_db, project_root);
    let db = SessionsDb::open(&db_path)?;
    let interrupted = db.interrupted()?;
    if dry_run {
        println!(
            "would clean worktrees under {} and clear {} interrupted task(s)",
            worktree_dir.display(),
            interrupted.len()
        );
        return Ok(());
    }
    if let Some(repo) = repo {
        let report = repo.cleanup(&worktree_dir)?;
        println!(
            "removed {} worktree(s), deleted {} branch(es)",
            report.removed_worktrees.len(),
            report.deleted_branches.len()
        );
    }
    for record in interrupted {
        db.remove(&record.id)?;
    }
    Ok(())
}

pub fn taste(action: TasteAction, project_root: &Path) -> Result<()> {
    let config = Config::load(Some(project_root))?;
    let store = ocode_taste::TasteStore::open(&config.taste, project_root)?;
    match action {
        TasteAction::Pending { json } => {
            let nodes = store.pending()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&nodes)?);
            } else if nodes.is_empty() {
                println!("no pending taste nodes");
            } else {
                for node in nodes {
                    println!(
                        "{}  {}: {}",
                        node.id,
                        one_line(&node.label),
                        one_line(&node.payload.to_string())
                    );
                }
            }
        }
        TasteAction::Export => {
            print!("{}", sanitize(&store.export_md()?));
        }
        TasteAction::Review { node_id, approve } => {
            store.review(&node_id, approve)?;
            println!(
                "{} {}",
                node_id,
                if approve { "approved" } else { "rejected" }
            );
        }
        TasteAction::Materialize => {
            store.materialize_project()?;
            println!("materialized project taste graph");
        }
    }
    Ok(())
}
