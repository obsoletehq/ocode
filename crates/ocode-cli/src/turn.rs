//! Drives a running turn: renders its events, answers questions and reads the keyboard.

use std::future::Future;
use std::io::IsTerminal;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ocode_core::PolicyMode;
use ocode_protocol::Event;
use ocode_runtime::{ChatHandle, EventSink};
use tokio::sync::mpsc;

use crate::approvals::{Asker, Question};
use crate::render::TurnView;
use crate::ui::{self, Screen, Style};

pub struct ChannelSink {
    pub tx: mpsc::UnboundedSender<Event>,
}

impl EventSink for ChannelSink {
    fn emit(&self, event: Event) {
        let _ = self.tx.send(event);
    }
}

/// The next permission mode of the Shift-Tab cycle. Bypass is only offered once chosen.
pub fn next_mode(mode: PolicyMode, bypass_allowed: bool) -> PolicyMode {
    match mode {
        PolicyMode::Ask => PolicyMode::Safe,
        PolicyMode::Safe => PolicyMode::Plan,
        PolicyMode::Plan if bypass_allowed => PolicyMode::Bypass,
        PolicyMode::Plan | PolicyMode::Bypass => PolicyMode::Ask,
    }
}

/// What the keyboard did during a turn.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyAction {
    None,
    Interrupt,
    Steer(String),
    CycleMode,
    Answer(char),
}

/// The line typed while a turn runs.
#[derive(Debug, Default)]
pub struct Typed {
    pub steer: String,
    pub answer: String,
}

impl Typed {
    /// An answer needs Enter, so text typed as a question appears cannot approve it.
    pub fn key(&mut self, key: KeyEvent, asking: bool) -> KeyAction {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c' | 'd') if control => return KeyAction::Interrupt,
            KeyCode::BackTab => return KeyAction::CycleMode,
            _ => {}
        }
        let buffer = if asking {
            &mut self.answer
        } else {
            &mut self.steer
        };
        match key.code {
            KeyCode::Char('u') if control => buffer.clear(),
            KeyCode::Char('j') if control => buffer.push('\n'),
            KeyCode::Char(ch) if !control => buffer.push(ch),
            KeyCode::Backspace => {
                buffer.pop();
            }
            KeyCode::Esc => buffer.clear(),
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                buffer.push('\n');
            }
            KeyCode::Enter => {
                let text = std::mem::take(buffer);
                if asking {
                    return KeyAction::Answer(text.trim().chars().next().unwrap_or('\0'));
                }
                if !text.trim().is_empty() {
                    return KeyAction::Steer(text.trim().to_owned());
                }
            }
            _ => {}
        }
        KeyAction::None
    }
}

struct KeyReader {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    keys: mpsc::UnboundedReceiver<Input>,
}

impl KeyReader {
    fn start() -> std::io::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        let _ = crossterm::execute!(std::io::stdout(), event::EnableBracketedPaste);
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, keys) = mpsc::unbounded_channel();
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                match event::poll(Duration::from_millis(30)) {
                    Ok(true) => {
                        let Ok(input) = event::read() else { break };
                        if tx.send(input).is_err() {
                            break;
                        }
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            stop,
            thread: Some(thread),
            keys,
        })
    }
}

impl Drop for KeyReader {
    fn drop(&mut self) {
        // Joined before the line editor reads again, or the two would split the keystrokes.
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = crossterm::execute!(std::io::stdout(), event::DisableBracketedPaste);
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// Everything needed to show turns, shared by chat and run.
pub struct Driver {
    pub view: TurnView,
    pub screen: Screen,
    pub events: mpsc::UnboundedReceiver<Event>,
    pub asker: Arc<Asker>,
    /// Draw a live region and read keys; off when either side is not a terminal.
    pub interactive: bool,
    /// Text typed but not sent when the turn ended.
    pub leftover: String,
    pub bypass_allowed: bool,
    /// Where rendered output goes; off for `--output-format json`.
    pub quiet: bool,
}

impl Driver {
    pub fn new(events: mpsc::UnboundedReceiver<Event>, asker: Arc<Asker>) -> Self {
        let tty = std::io::stdout().is_terminal();
        let interactive = tty && std::io::stdin().is_terminal();
        let (columns, _) = ui::terminal_size();
        Self {
            view: TurnView::new(Style::detect(tty), tty, columns),
            screen: Screen::stdout(),
            events,
            asker,
            interactive,
            leftover: String::new(),
            bypass_allowed: false,
            quiet: false,
        }
    }

    pub fn show(&mut self, output: &str) {
        if !self.quiet {
            self.screen.print(output);
        }
    }

    pub fn render(&mut self, event: &Event) {
        let output = self.view.handle(event);
        self.show(&output);
    }

    /// Shows events that are already queued.
    pub fn drain(&mut self, on_event: &mut dyn FnMut(&Event)) {
        while let Ok(event) = self.events.try_recv() {
            on_event(&event);
            self.render(&event);
        }
    }

    /// Runs `turn` to completion. A first Ctrl-C calls `interrupt`, a second one abandons the
    /// turn and returns `None`.
    pub async fn drive<T>(
        &mut self,
        turn: impl Future<Output = T>,
        handle: Option<&ChatHandle>,
        interrupt: &dyn Fn(),
        on_event: &mut dyn FnMut(&Event),
    ) -> Option<T> {
        let mut turn = std::pin::pin!(turn);
        let (ask_tx, mut asks) = mpsc::unbounded_channel::<Question>();
        let mut reader = None;
        if self.interactive && !self.quiet {
            reader = KeyReader::start().ok();
        }
        if reader.is_some() {
            self.asker.attach(Some(ask_tx));
            self.screen.raw = true;
        }
        let mut typed = Typed::default();
        let mut pending: Vec<Question> = Vec::new();
        let mut interrupted = false;
        let started = Instant::now();
        let mut frame = 0;
        let mut tick = tokio::time::interval(Duration::from_millis(80));
        let outcome = loop {
            let mut action = KeyAction::None;
            tokio::select! {
                biased;
                Some(event) = self.events.recv() => {
                    on_event(&event);
                    self.render(&event);
                }
                Some(question) = asks.recv() => {
                    self.drain(on_event);
                    if pending.is_empty() {
                        let text = question.text(self.view.style);
                        self.screen.print(&text);
                        typed.answer.clear();
                    }
                    pending.push(question);
                }
                Some(input) = next_input(&mut reader) => match input {
                    Input::Key(key) if key.kind != KeyEventKind::Release => {
                        action = typed.key(key, !pending.is_empty());
                    }
                    Input::Paste(text) => {
                        if pending.is_empty() {
                            typed.steer.push_str(&ui::sanitize(&text));
                        }
                    }
                    Input::Resize(columns, _) => {
                        self.view.columns = usize::from(columns).max(20);
                    }
                    _ => {}
                },
                signal = tokio::signal::ctrl_c(), if reader.is_none() => {
                    if signal.is_ok() {
                        action = KeyAction::Interrupt;
                    }
                }
                result = &mut turn => break Some(result),
                _ = tick.tick() => frame += 1,
            }
            match action {
                KeyAction::None => {}
                KeyAction::Interrupt if interrupted => break None,
                KeyAction::Interrupt => {
                    interrupted = true;
                    for question in pending.drain(..) {
                        let fallback = question.fallback;
                        let _ = question.reply.send(fallback);
                    }
                    interrupt();
                    let note = self.view.style.paint(ui::YELLOW, "Interrupting…");
                    self.screen.line(&note);
                }
                KeyAction::Steer(text) => match handle {
                    Some(handle) => {
                        let echo = format!("› {}", ui::sanitize(&text));
                        let echo = self.view.style.paint(ui::BOLD, &echo);
                        self.screen.line(&echo);
                        handle.steer(text);
                    }
                    None => typed.steer = text,
                },
                KeyAction::CycleMode => {
                    if let Some(handle) = handle {
                        handle.set_mode(next_mode(handle.mode(), self.bypass_allowed));
                    }
                }
                KeyAction::Answer(answer) => {
                    if !pending.is_empty() {
                        let question = pending.remove(0);
                        let answer = if answer == '\0' {
                            question.fallback
                        } else {
                            answer
                        };
                        let echo = format!("  → {}", answer.to_ascii_lowercase());
                        let echo = self.view.style.paint(ui::DIM, &ui::sanitize(&echo));
                        self.screen.line(&echo);
                        let _ = question.reply.send(answer);
                        if let Some(next) = pending.first() {
                            let text = next.text(self.view.style);
                            self.screen.print(&text);
                        }
                    }
                }
            }
            if reader.is_some() {
                self.draw(frame, started.elapsed(), &typed, !pending.is_empty());
            }
        };
        self.asker.attach(None);
        self.screen.clear_live();
        drop(reader);
        self.screen.raw = false;
        self.drain(on_event);
        let mut rest = String::new();
        self.view.finish(&mut rest);
        self.show(&rest);
        self.leftover = typed.steer;
        outcome
    }

    fn draw(&mut self, frame: usize, elapsed: Duration, typed: &Typed, asking: bool) {
        let (columns, rows) = ui::terminal_size();
        let style = self.view.style;
        let mut lines = if asking {
            vec![format!(
                "{} {}",
                style.paint("1;33", "answer, then Enter:"),
                ui::sanitize(&typed.answer)
            )]
        } else {
            self.view.live(frame, elapsed, rows.saturating_sub(3))
        };
        if !asking && !typed.steer.is_empty() {
            let text = ui::one_line(&typed.steer);
            let keep = columns.saturating_sub(4);
            let mut from = 0;
            while ui::width(&text[from..]) > keep {
                from += text[from..].chars().next().map_or(1, char::len_utf8);
            }
            lines.push(format!("{} {}", style.paint(ui::BOLD, "›"), &text[from..]));
        }
        self.screen.set_live(&lines, columns);
    }
}

async fn next_input(reader: &mut Option<KeyReader>) -> Option<Input> {
    match reader {
        Some(reader) => reader.keys.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn typing_steers_and_answers_need_enter() {
        let mut typed = Typed::default();
        for ch in "yes".chars() {
            assert_eq!(typed.key(key(KeyCode::Char(ch)), false), KeyAction::None);
        }
        // A question appearing now must not be answered by what was being typed.
        assert_eq!(
            typed.key(key(KeyCode::Enter), true),
            KeyAction::Answer('\0')
        );
        assert_eq!(typed.key(key(KeyCode::Char('y')), true), KeyAction::None);
        assert_eq!(typed.key(key(KeyCode::Enter), true), KeyAction::Answer('y'));
        assert_eq!(
            typed.key(key(KeyCode::Enter), false),
            KeyAction::Steer("yes".into())
        );
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(typed.key(ctrl_c, false), KeyAction::Interrupt);
    }

    #[test]
    fn mode_cycle_reaches_bypass_only_when_allowed() {
        let mut mode = PolicyMode::Safe;
        for _ in 0..6 {
            mode = next_mode(mode, false);
            assert_ne!(mode, PolicyMode::Bypass);
        }
        assert_eq!(next_mode(PolicyMode::Plan, true), PolicyMode::Bypass);
        assert_eq!(next_mode(PolicyMode::Bypass, true), PolicyMode::Ask);
    }
}
