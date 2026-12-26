//! Asking the user: permission requests and other one-key questions.

use std::io::{BufRead, IsTerminal, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use ocode_core::{ApprovalDecision, PolicyMode};
use ocode_runtime::ChatHandle;
use ocode_tools::{ApprovalBroker, ApprovalRequest};
use tokio::sync::{mpsc, oneshot};

use crate::ui::{self, Style, sanitize};

/// A question answered with one of a few letters; anything else means `fallback`.
pub struct Question {
    pub title: String,
    pub body: String,
    pub options: String,
    pub fallback: char,
    pub reply: oneshot::Sender<char>,
}

impl Question {
    pub fn permission(
        description: &str,
        command: Option<&str>,
        rule_preview: &str,
    ) -> (Self, oneshot::Receiver<char>) {
        let (reply, answer) = oneshot::channel();
        let mut body = sanitize(description);
        if let Some(command) = command.map(sanitize)
            && !body.contains(&command)
        {
            body.push('\n');
            body.push_str(&command);
        }
        let question = Self {
            title: "Permission needed".to_owned(),
            body,
            options: format!(
                "[y] once  [a] always ({})  [n] no  [r] reject all this turn",
                ui::one_line(rule_preview)
            ),
            fallback: 'n',
            reply,
        };
        (question, answer)
    }

    pub fn text(&self, style: Style) -> String {
        let body: String = self
            .body
            .lines()
            .map(|line| format!("  {line}\n"))
            .collect();
        format!(
            "{}\n{body}{}\n",
            style.paint("1;33", &self.title),
            style.paint(ui::DIM, &format!("  {}", self.options))
        )
    }
}

pub fn decision(answer: char) -> ApprovalDecision {
    match answer.to_ascii_lowercase() {
        'y' => ApprovalDecision::Approve,
        'a' => ApprovalDecision::ApproveAlways,
        _ => ApprovalDecision::Deny,
    }
}

/// Where answers come from.
#[derive(Default)]
pub struct Asker {
    /// The turn driver, while it owns the keyboard.
    driver: Mutex<Option<mpsc::UnboundedSender<Question>>>,
}

impl Asker {
    pub fn attach(&self, sender: Option<mpsc::UnboundedSender<Question>>) {
        *self.driver.lock().unwrap_or_else(|e| e.into_inner()) = sender;
    }

    /// Answers through the driver, else on the terminal. Without a terminal it is the fallback,
    /// so piped input is never mistaken for consent.
    pub async fn ask(&self, question: Question, answer: oneshot::Receiver<char>) -> char {
        let fallback = question.fallback;
        let driver = self
            .driver
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let question = match driver {
            Some(driver) => match driver.send(question) {
                Ok(()) => return answer.await.unwrap_or(fallback),
                Err(mpsc::error::SendError(question)) => question,
            },
            None => question,
        };
        if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
            eprintln!(
                "ocode: {}: no terminal to ask on, refusing (use --bypass or an allow rule)",
                ui::one_line(&question.body)
            );
            return fallback;
        }
        tokio::task::spawn_blocking(move || {
            let mut err = std::io::stderr();
            let style = Style::detect(true);
            let _ = write!(err, "{}> ", question.text(style));
            let _ = err.flush();
            let mut line = String::new();
            match std::io::stdin().lock().read_line(&mut line) {
                Ok(_) => line.trim().chars().next().unwrap_or(question.fallback),
                Err(_) => question.fallback,
            }
        })
        .await
        .unwrap_or(fallback)
    }
}

/// The broker of chat sessions.
#[derive(Default)]
pub struct InteractiveApproval {
    pub asker: std::sync::Arc<Asker>,
    reject_rest: AtomicBool,
    handle: Mutex<Option<ChatHandle>>,
}

impl InteractiveApproval {
    /// Follows the live permission mode of the session being served.
    pub fn follow(&self, handle: ChatHandle) {
        *self.handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }

    pub fn clear_rejections(&self) {
        self.reject_rest.store(false, Ordering::Relaxed);
    }

    fn mode(&self) -> Option<PolicyMode> {
        let handle = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        handle.as_ref().map(ChatHandle::mode)
    }
}

#[async_trait]
impl ApprovalBroker for InteractiveApproval {
    async fn request(&self, request: ApprovalRequest) -> ApprovalDecision {
        if self.mode() == Some(PolicyMode::Bypass) {
            return ApprovalDecision::Approve;
        }
        if self.reject_rest.load(Ordering::Relaxed) {
            return ApprovalDecision::Deny;
        }
        let rule = ocode_policy::always_rule(&request.tool, &request.subject).render();
        let (question, answer) =
            Question::permission(&request.description, request.command.as_deref(), &rule);
        let answer = self.asker.ask(question, answer).await;
        if answer.eq_ignore_ascii_case(&'r') {
            self.reject_rest.store(true, Ordering::Relaxed);
        }
        decision(answer)
    }
}

#[cfg(test)]
mod tests {
    use ocode_core::ApprovalCategory;

    use super::*;

    fn request() -> ApprovalRequest {
        ApprovalRequest {
            category: ApprovalCategory::ShellDestructive,
            description: "run rm".into(),
            command: Some("rm x\u{202e}\x1b[2K".into()),
            tool: "shell".into(),
            subject: "rm x".into(),
        }
    }

    async fn answer_with(broker: &InteractiveApproval, answer: char) -> (ApprovalDecision, String) {
        let (tx, mut rx) = mpsc::unbounded_channel::<Question>();
        broker.asker.attach(Some(tx));
        let ui = async {
            let question = rx.recv().await.expect("a question");
            let text = question.text(Style::default());
            let _ = question.reply.send(answer);
            text
        };
        tokio::join!(broker.request(request()), ui)
    }

    #[tokio::test]
    async fn answers_map_to_decisions_and_reject_rest_sticks() {
        let broker = InteractiveApproval::default();
        let (got, text) = answer_with(&broker, 'a').await;
        assert_eq!(got, ApprovalDecision::ApproveAlways);
        assert!(text.contains("rm x[2K\n"), "{text:?}");
        assert!(!text.contains('\x1b') && !text.contains('\u{202e}'));
        assert_eq!(answer_with(&broker, 'x').await.0, ApprovalDecision::Deny);
        assert_eq!(answer_with(&broker, 'r').await.0, ApprovalDecision::Deny);
        assert_eq!(broker.request(request()).await, ApprovalDecision::Deny);
        broker.clear_rejections();
        assert_eq!(answer_with(&broker, 'y').await.0, ApprovalDecision::Approve);
    }
}
