//! `ocode serve`: the NDJSON protocol on stdin and stdout.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ocode_config::Config;
use ocode_core::SessionId;
use ocode_protocol::{
    Command as ProtocolCommand, Event, PROTOCOL_VERSION, ServerMessage, SessionLog, decode_line,
    encode_line,
};
use ocode_runtime::{EventSink, StartTask, TaskManager};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct StdoutSink {
    log: Arc<Mutex<SessionLog>>,
    tx: tokio::sync::mpsc::UnboundedSender<String>,
}

impl EventSink for StdoutSink {
    fn emit(&self, event: Event) {
        let message = match self.log.lock() {
            Ok(mut log) => log.push(event),
            Err(_) => return,
        };
        if let Ok(line) = encode_line(&message) {
            let _ = self.tx.send(line);
        }
    }
}

pub async fn serve(project_root: PathBuf) -> ocode_core::Result<()> {
    let config = Arc::new(Config::load(Some(&project_root))?);
    let log = Arc::new(Mutex::new(SessionLog::default()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let sink = Arc::new(StdoutSink {
        log: log.clone(),
        tx: tx.clone(),
    });
    let session_id = SessionId::new(format!("s-{}", &uuid::Uuid::now_v7().to_string()[..8]));
    sink.emit(Event::SessionStarted {
        session_id: session_id.clone(),
        protocol_version: PROTOCOL_VERSION,
    });

    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    });

    let manager = TaskManager::new(config, project_root, sink.clone())?;
    let _ = manager.reconcile();

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let command: ProtocolCommand = match decode_line(&line) {
            Ok(command) => command,
            Err(error) => {
                sink.emit(Event::Error {
                    code: "invalid_command".into(),
                    message: error.to_string(),
                });
                continue;
            }
        };
        match command {
            ProtocolCommand::TaskStart {
                task_id,
                prompt,
                mode,
                cwd,
            } => {
                let request = StartTask {
                    task_id,
                    prompt,
                    mode,
                    cwd: cwd.map(PathBuf::from),
                    agent: None,
                };
                if let Err(error) = manager.start(request) {
                    sink.emit(Event::Error {
                        code: "task_start_failed".into(),
                        message: error.to_string(),
                    });
                }
            }
            ProtocolCommand::TaskCancel { task_id } => {
                if !manager.cancel(&task_id) {
                    sink.emit(Event::Error {
                        code: "unknown_task".into(),
                        message: format!("no such task {task_id}"),
                    });
                }
            }
            ProtocolCommand::ApprovalRespond {
                request_id,
                decision,
            } => {
                manager.resolve_approval(&request_id, decision);
            }
            ProtocolCommand::PrConfirm { task_id, decision } => {
                manager.confirm_pr(&task_id, decision);
            }
            ProtocolCommand::SessionResume {
                session_id: resume_id,
                last_seq,
            } => {
                let replayed: Vec<ServerMessage> = log
                    .lock()
                    .map(|log| log.replay_after(last_seq))
                    .unwrap_or_default();
                let count = replayed.len() as u64;
                for message in replayed {
                    if let Ok(line) = encode_line(&message) {
                        let _ = tx.send(line);
                    }
                }
                sink.emit(Event::SessionResumed {
                    session_id: resume_id,
                    from_seq: last_seq,
                    replayed: count,
                });
            }
            ProtocolCommand::BudgetContinue {
                task_id,
                extra_tokens,
                extra_cost_usd,
            } => {
                manager.continue_budget(&task_id, extra_tokens, extra_cost_usd);
            }
            ProtocolCommand::StatusGet { task_id } => {
                for summary in manager.summaries() {
                    if task_id.as_ref().is_none_or(|id| id == &summary.id) {
                        sink.emit(Event::TaskStatus {
                            task_id: summary.id,
                            status: summary.status,
                        });
                    }
                }
            }
            ProtocolCommand::Shutdown => break,
        }
    }

    // The manager holds the sink, which holds a sender: the writer ends once all are gone.
    drop(manager);
    drop(sink);
    drop(tx);
    let _ = writer.await;
    Ok(())
}
