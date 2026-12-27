//! The chat loop and its slash commands.

use std::io::{BufRead, IsTerminal};
use std::path::PathBuf;
use std::sync::Arc;

use ocode_claude::ClaudeCli;
use ocode_config::{Config, Dialect, app_data_dir};
use ocode_core::{AgentStop, Effort, PolicyMode};
use ocode_git::{DiffBase, FileStatus, LineKind, WorkspaceDiff};
use ocode_protocol::Event;
use ocode_runtime::{ChatSession, ChatStore, ChatSummary, EventSink};
use reedline::{Reedline, Signal};
use tokio::sync::mpsc;

use crate::approvals::InteractiveApproval;
use crate::args::{ChatArgs, SessionFlags};
use crate::commands::{self, Parsed};
use crate::editor::{self, CYCLE_MODE, ChatPrompt};
use crate::render::{context_panel, tokens};
use crate::turn::{ChannelSink, Driver, next_mode};
use crate::ui::{self, one_line};
use crate::{Failure, auth, project, sessions, setup};

enum Flow {
    Continue,
    Exit,
}

struct Chat {
    config: Arc<Config>,
    root: PathBuf,
    agent: Option<String>,
    store: Arc<ChatStore>,
    sink: Arc<dyn EventSink>,
    approval: Arc<InteractiveApproval>,
    driver: Driver,
    session: ChatSession,
    mode: PolicyMode,
    repo: Option<ocode_git::GitRepo>,
    /// `(session, checkpoint)` pairs.
    undo: Vec<(String, u32)>,
    redo: Vec<(String, u32)>,
    listing: Vec<ChatSummary>,
}

pub async fn chat(project_root: PathBuf, args: ChatArgs) -> Result<(), Failure> {
    let config = Arc::new(setup::load(&project_root, &args.flags)?);
    let store = Arc::new(sessions::open_store(&config, &project_root)?);
    let (tx, rx) = mpsc::unbounded_channel();
    let sink: Arc<dyn EventSink> = Arc::new(ChannelSink { tx });
    let approval = Arc::new(InteractiveApproval::default());
    let resume = match args.resume.or(args.session) {
        Some(id) => Some(sessions::resolve(&store, &[], &id)?),
        None => None,
    };
    let session = ChatSession::open_with_agent(
        config.clone(),
        project_root.clone(),
        approval.clone(),
        sink.clone(),
        store.clone(),
        resume.as_deref(),
        args.agent.as_deref(),
    )?;
    approval.follow(session.handle());
    let mode = config.policy.mode;
    let mut driver = Driver::new(rx, approval.asker.clone());
    driver.bypass_allowed = mode == PolicyMode::Bypass;
    let mut chat = Chat {
        repo: ocode_git::GitRepo::open(&project_root).ok(),
        config,
        root: project_root,
        agent: args.agent,
        store,
        sink,
        approval,
        driver,
        session,
        mode,
        undo: Vec::new(),
        redo: Vec::new(),
        listing: Vec::new(),
    };
    chat.banner();
    if chat.driver.interactive {
        chat.edit_loop().await
    } else {
        chat.pipe_loop().await
    }
}

impl Chat {
    fn say(&mut self, text: &str) {
        self.driver.screen.line(text);
    }

    fn dim(&mut self, text: &str) {
        let line = self.driver.view.style.paint(ui::DIM, text);
        self.say(&line);
    }

    fn banner(&mut self) {
        let line = format!(
            "ocode chat | session {} | {}",
            self.session.session_id(),
            one_line(self.session.title())
        );
        self.say(&line);
        self.dim("/help for commands, /exit to leave");
    }

    fn role(&self) -> Option<&ocode_config::RoleConfig> {
        self.config.roles.get(setup::active_role(&self.config))
    }

    fn model_label(&self) -> String {
        self.role().map_or_else(
            || "no model".to_owned(),
            |role| one_line(&format!("{}/{}", role.provider, role.model)),
        )
    }

    fn status_line(&self) -> String {
        let effort = self
            .role()
            .and_then(|role| role.effort)
            .map_or("default", Effort::as_str);
        let percent = self
            .driver
            .view
            .context_percent
            .unwrap_or_else(|| crate::render::percent(&self.session.context_usage()));
        let text = format!(
            "{} · {effort} · {} mode · {percent}% context · ${:.2}",
            self.model_label(),
            self.mode,
            self.driver.view.cost_usd
        );
        let (columns, _) = ui::terminal_size();
        let code = if self.mode == PolicyMode::Bypass {
            ui::RED
        } else {
            ui::DIM
        };
        self.driver
            .view
            .style
            .paint(code, &ui::truncate(&text, columns.saturating_sub(1)))
    }

    async fn edit_loop(&mut self) -> Result<(), Failure> {
        let history = app_data_dir().join("history");
        let color = self.driver.view.style.color;
        let mut editor: Option<Reedline> = Some(editor::build(&self.root, &history, color));
        let mut armed = false;
        loop {
            let Some(mut line_editor) = editor.take() else {
                return Err(Failure::general("the line editor stopped"));
            };
            // Whatever was typed but not sent during the last turn is still wanted.
            let leftover = std::mem::take(&mut self.driver.leftover);
            if !leftover.is_empty() {
                line_editor.run_edit_commands(&[reedline::EditCommand::InsertString(leftover)]);
            }
            let prompt = ChatPrompt {
                status: self.status_line(),
            };
            let (returned, signal) = tokio::task::spawn_blocking(move || {
                let signal = line_editor.read_line(&prompt);
                (line_editor, signal)
            })
            .await
            .map_err(|error| Failure::general(format!("line editor: {error}")))?;
            editor = Some(returned);
            match signal.map_err(|error| Failure::general(format!("line editor: {error}")))? {
                Signal::Success(line) => {
                    armed = false;
                    let input = editor::join_continuations(line.trim());
                    if let Flow::Exit = self.submit(&input).await? {
                        return Ok(());
                    }
                }
                Signal::HostCommand(command) if command == CYCLE_MODE => {
                    armed = false;
                    self.set_mode(next_mode(self.mode, self.driver.bypass_allowed));
                }
                Signal::CtrlC(buffer) => {
                    if armed && buffer.is_empty() {
                        return Ok(());
                    }
                    armed = buffer.is_empty();
                    if armed {
                        self.dim("press Ctrl-C again to exit");
                    }
                }
                Signal::CtrlD => return Ok(()),
                _ => {}
            }
        }
    }

    async fn pipe_loop(&mut self) -> Result<(), Failure> {
        loop {
            let read = tokio::task::spawn_blocking(|| {
                let mut line = String::new();
                std::io::stdin()
                    .lock()
                    .read_line(&mut line)
                    .map(|read| (read > 0).then_some(line))
            });
            // A turn installs a Ctrl-C handler that stays, so leaving has to be explicit.
            let line = tokio::select! {
                line = read => {
                    line.map_err(|error| Failure::general(format!("cannot read input: {error}")))??
                }
                Ok(()) = tokio::signal::ctrl_c() => return Ok(()),
            };
            let Some(line) = line else {
                return Ok(());
            };
            if let Flow::Exit = self.submit(line.trim()).await? {
                return Ok(());
            }
        }
    }

    /// Runs one line of input. Only failures that end chat are returned.
    async fn submit(&mut self, input: &str) -> Result<Flow, Failure> {
        if input.is_empty() {
            return Ok(Flow::Continue);
        }
        let result = match commands::parse(input) {
            Some(Parsed::Command { name, rest }) => self.command(name, rest).await,
            Some(Parsed::Unknown { name, suggestion }) => {
                let hint = suggestion.map_or_else(
                    || "try /help".to_owned(),
                    |meant| format!("did you mean /{meant}?"),
                );
                let line = format!("(unknown command /{}; {hint})", one_line(name));
                self.say(&line);
                Ok(Flow::Continue)
            }
            None => self.turn(input).await.map(|()| Flow::Continue),
        };
        result.or_else(|failure| {
            let line = format!("({})", ui::sanitize(&failure.message));
            let line = self.driver.view.style.paint(ui::RED, &line);
            self.say(&line);
            Ok(Flow::Continue)
        })
    }

    async fn turn(&mut self, input: &str) -> Result<(), Failure> {
        self.checkpoint(input);
        let handle = self.session.handle();
        let stopper = handle.clone();
        let outcome = self
            .driver
            .drive(
                self.session.send(input),
                Some(&handle),
                &move || stopper.interrupt(),
                &mut |_| {},
            )
            .await;
        self.approval.clear_rejections();
        self.mode = handle.mode();
        match outcome {
            Some(Ok(AgentStop::PausedBudget)) => {
                self.say("(budget exceeded: use /new or raise [budgets] in the config)");
            }
            Some(Ok(AgentStop::MaxSteps)) => {
                self.say("(step limit reached: say continue to go on)");
            }
            Some(Ok(AgentStop::Cancelled)) | None => self.dim("(interrupted)"),
            Some(Ok(_)) => {}
            Some(Err(error)) => return Err(error.into()),
        }
        if !self.driver.interactive {
            self.say("");
        }
        Ok(())
    }

    /// Records the tree before a turn, so /undo can return to it.
    fn checkpoint(&mut self, input: &str) {
        let Some(repo) = self.repo.as_ref() else {
            return;
        };
        let session = self.session.session_id().to_owned();
        let label = ui::truncate(&one_line(input), 72);
        match repo.create_checkpoint(&session, &label) {
            Ok(checkpoint) => {
                self.undo.push((session, checkpoint.id));
                self.redo.clear();
            }
            Err(error) => {
                let line = format!(
                    "(no checkpoint, /undo cannot revert this turn: {})",
                    one_line(&error.to_string())
                );
                self.dim(&line);
            }
        }
    }

    fn set_mode(&mut self, mode: PolicyMode) {
        self.mode = mode;
        self.driver.bypass_allowed |= mode == PolicyMode::Bypass;
        self.session.handle().set_mode(mode);
        // The status line already shows it.
        while self.driver.events.try_recv().is_ok() {}
    }

    fn open(&mut self, resume: Option<&str>) -> Result<(), Failure> {
        self.session = ChatSession::open_with_agent(
            self.config.clone(),
            self.root.clone(),
            self.approval.clone(),
            self.sink.clone(),
            self.store.clone(),
            resume,
            self.agent.as_deref(),
        )?;
        self.approval.follow(self.session.handle());
        self.set_mode(self.mode);
        self.driver.view.context_percent = None;
        self.driver.view.cost_usd = 0.0;
        self.banner();
        Ok(())
    }

    fn switch_model(&mut self, model: Option<&str>, effort: Option<Effort>) -> Result<(), Failure> {
        let mut config = (*self.config).clone();
        setup::apply_flags(
            &mut config,
            &SessionFlags {
                model: model.map(str::to_owned),
                effort,
                mode: None,
                bypass: false,
            },
        )?;
        setup::require_provider(&config)?;
        let role = config
            .roles
            .get(setup::active_role(&config))
            .ok_or_else(|| Failure::config(setup::NO_PROVIDER))?;
        self.session
            .set_model(&role.provider, &role.model, role.effort)?;
        self.config = Arc::new(config);
        self.driver.view.context_percent = None;
        while self.driver.events.try_recv().is_ok() {}
        Ok(())
    }

    async fn command(&mut self, name: &str, rest: &str) -> Result<Flow, Failure> {
        match name {
            "exit" => return Ok(Flow::Exit),
            "help" => {
                for line in commands::help_lines() {
                    self.say(&line);
                }
            }
            "model" if rest.is_empty() => {
                let line = format!("model: {}", self.model_label());
                self.say(&line);
                let providers: Vec<&str> =
                    self.config.providers.keys().map(String::as_str).collect();
                let line = format!("providers: {}", providers.join(", "));
                self.dim(&line);
            }
            "model" => {
                self.switch_model(Some(rest), None)?;
                let line = format!("model: {}", self.model_label());
                self.say(&line);
            }
            "effort" if rest.is_empty() => {
                let effort = self
                    .role()
                    .and_then(|role| role.effort)
                    .map_or("default", Effort::as_str);
                self.say(&format!("effort: {effort}"));
            }
            "effort" => {
                let effort = rest
                    .parse::<Effort>()
                    .map_err(|_| Failure::general("expected off, low, medium, high or max"))?;
                self.switch_model(None, Some(effort))?;
                self.say(&format!("effort: {effort}"));
            }
            "mode" | "plan" | "bypass" => {
                let wanted = match (name, rest) {
                    ("plan", _) => Some(PolicyMode::Plan),
                    ("bypass", _) => Some(PolicyMode::Bypass),
                    (_, "") => None,
                    (_, value) => Some(
                        value
                            .parse()
                            .map_err(|_| Failure::general("expected plan, ask, safe or bypass"))?,
                    ),
                };
                if let Some(mode) = wanted {
                    self.set_mode(mode);
                    if mode == PolicyMode::Bypass {
                        self.say(setup::BYPASS_WARNING);
                    }
                }
                let line = format!("mode: {}", self.mode);
                self.say(&line);
            }
            "compact" => self.compact(rest).await?,
            "context" => {
                let usage = self.session.context_usage();
                let style = self.driver.view.style;
                let (columns, _) = ui::terminal_size();
                for line in context_panel(&usage, columns, style) {
                    self.say(&line);
                }
            }
            "diff" => self.diff()?,
            "undo" | "redo" => self.restore(name == "undo")?,
            "new" => self.open(None)?,
            "sessions" => {
                self.listing = self.store.list()?;
                for line in sessions::list_lines(&self.listing) {
                    self.say(&line);
                }
            }
            "resume" => {
                let target = sessions::resolve(&self.store, &self.listing, rest)?;
                self.open(Some(&target))?;
            }
            "rename" => {
                if rest.is_empty() {
                    return Err(Failure::general("usage: /rename <title>"));
                }
                self.session.rename(rest)?;
                while self.driver.events.try_recv().is_ok() {}
                let line = format!("(renamed to {})", one_line(self.session.title()));
                self.say(&line);
            }
            "delete" => {
                let target = sessions::resolve(&self.store, &self.listing, rest)?;
                self.store.delete(&target)?;
                if let Some(repo) = self.repo.as_ref() {
                    repo.delete_checkpoints(&target)?;
                }
                self.undo.retain(|(session, _)| *session != target);
                self.redo.retain(|(session, _)| *session != target);
                self.say(&format!("(deleted {target})"));
                if target == self.session.session_id() {
                    self.open(None)?;
                }
            }
            "clear" => {
                self.session.clear()?;
                self.driver.view.context_percent = None;
                self.say("(context cleared)");
            }
            "mcp" => {
                for line in project::mcp_lines(&self.root, &self.config).await? {
                    self.say(&line);
                }
            }
            "login" => {
                let bin = self
                    .config
                    .providers
                    .values()
                    .find(|provider| provider.dialect == Dialect::ClaudeCli)
                    .map_or("claude", |provider| provider.cli_bin.as_str());
                let cli = ClaudeCli::new(bin);
                if !std::io::stdin().is_terminal() {
                    return Err(Failure::general("signing in needs a terminal"));
                }
                auth::login(&cli).await?;
                self.say("(signed in; use /model claude/sonnet to use your plan)");
            }
            other => return Err(Failure::general(format!("/{other} is not available"))),
        }
        Ok(Flow::Continue)
    }

    async fn compact(&mut self, instructions: &str) -> Result<(), Failure> {
        let handle = self.session.handle();
        let stopper = handle.clone();
        let instructions = (!instructions.is_empty()).then_some(instructions);
        let mut shown = false;
        let outcome = self
            .driver
            .drive(
                self.session.compact(instructions),
                None,
                &move || stopper.interrupt(),
                &mut |event| shown |= matches!(event, Event::CompactionCompleted { .. }),
            )
            .await;
        self.driver.view.context_percent = None;
        match outcome {
            Some(Ok(outcome)) if !outcome.changed() => {
                let line = format!("({})", ui::sanitize(&outcome.summary));
                self.say(&line);
            }
            Some(Ok(outcome)) if !shown => {
                let line = format!(
                    "Compacted {} → {}",
                    tokens(outcome.tokens_before),
                    tokens(outcome.tokens_after)
                );
                self.say(&line);
            }
            Some(Ok(_)) => {}
            Some(Err(error)) => return Err(error.into()),
            None => self.dim("(compaction abandoned)"),
        }
        Ok(())
    }

    fn diff(&mut self) -> Result<(), Failure> {
        let Some(repo) = self.repo.as_ref() else {
            self.say("(not a git repository)");
            return Ok(());
        };
        let diff = repo.workspace_diff(DiffBase::Head)?;
        for line in diff_lines(&diff, self.driver.view.style) {
            self.say(&line);
        }
        Ok(())
    }

    fn restore(&mut self, undo: bool) -> Result<(), Failure> {
        let Some(repo) = self.repo.as_ref() else {
            self.say("(not a git repository: nothing to restore)");
            return Ok(());
        };
        let (from, to) = if undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let Some((session, id)) = from.last().cloned() else {
            let what = if undo { "undo" } else { "redo" };
            self.say(&format!("(nothing to {what})"));
            return Ok(());
        };
        let report = repo.restore_checkpoint(&session, id)?;
        from.pop();
        to.push((session, report.undo.id));
        self.say(&format!(
            "(restored the working tree: {} written, {} removed)",
            report.restored.len(),
            report.removed.len()
        ));
        for skipped in &report.skipped {
            let line = format!(
                "  skipped {}: {}",
                one_line(&skipped.path),
                one_line(&skipped.reason)
            );
            self.say(&line);
        }
        Ok(())
    }
}

fn diff_lines(diff: &WorkspaceDiff, style: ui::Style) -> Vec<String> {
    if diff.files.is_empty() {
        return vec!["(no changes)".to_owned()];
    }
    let mut lines = Vec::new();
    for file in &diff.files {
        let status = match file.status {
            FileStatus::Added => "A",
            FileStatus::Modified => "M",
            FileStatus::Deleted => "D",
            FileStatus::Renamed => "R",
            FileStatus::TypeChanged => "T",
        };
        let from = file
            .old_path
            .as_deref()
            .map_or_else(String::new, |old| format!("{} → ", one_line(old)));
        let kind = if file.binary { " binary" } else { "" };
        lines.push(style.paint(
            ui::BOLD,
            &format!(
                "{status} {from}{} (+{} -{}){kind}",
                one_line(&file.path),
                file.additions,
                file.deletions
            ),
        ));
        for hunk in &file.hunks {
            let header = format!(
                "@@ -{},{} +{},{} @@ {}",
                hunk.old_start,
                hunk.old_lines,
                hunk.new_start,
                hunk.new_lines,
                one_line(&hunk.header)
            );
            lines.push(style.paint(ui::CYAN, header.trim_end()));
            for line in &hunk.lines {
                let content = ui::sanitize(&line.content);
                let content = content.trim_end_matches('\n');
                lines.push(match line.kind {
                    LineKind::Added => style.paint(ui::GREEN, &format!("+{content}")),
                    LineKind::Removed => style.paint(ui::RED, &format!("-{content}")),
                    LineKind::Context => format!(" {content}"),
                });
            }
        }
        if file.truncated {
            lines.push(style.paint(ui::DIM, "  … cut short"));
        }
    }
    let shown = diff.files.len();
    if diff.total_files > shown {
        lines.push(format!("… {} more files", diff.total_files - shown));
    }
    lines
}
