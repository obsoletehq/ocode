//! Chat on a real pseudo terminal: line editor, live rendering, approvals and interrupts.
#![cfg(unix)]

use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::json;

mod support;
use support::{Reply, Sandbox, last_message};

struct Terminal {
    writer: Box<dyn Write + Send>,
    output: Receiver<Vec<u8>>,
    seen: Vec<u8>,
    mark: usize,
    child: Box<dyn portable_pty::Child + Send + Sync>,
}

impl Terminal {
    fn chat(sandbox: &Sandbox, args: &[&str]) -> Self {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 40,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_ocode"));
        command.arg("--project");
        command.arg(sandbox.project());
        command.args(args);
        command.env("OCODE_HOME", sandbox.home());
        command.env("OCODE_TEST_API_KEY", "test-key");
        command.env("TERM", "xterm-256color");
        command.env_remove("NO_COLOR");
        let child = pty.slave.spawn_command(command).unwrap();
        let mut reader = pty.master.try_clone_reader().unwrap();
        let writer = pty.master.take_writer().unwrap();
        let (tx, output) = channel();
        let master = pty.master;
        std::thread::spawn(move || {
            let _master = master;
            let mut chunk = [0; 4096];
            while let Ok(read) = reader.read(&mut chunk) {
                if read == 0 || tx.send(chunk[..read].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            writer,
            output,
            seen: Vec::new(),
            mark: 0,
            child,
        }
    }

    fn send(&mut self, keys: &str) {
        self.writer.write_all(keys.as_bytes()).unwrap();
        self.writer.flush().unwrap();
    }

    /// Text shown since the last match, escape sequences removed.
    fn fresh(&self) -> String {
        let text = String::from_utf8_lossy(&self.seen[self.mark..]);
        let mut out = String::new();
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            if ch != '\x1b' {
                out.push(ch);
            } else if chars.next() == Some('[') {
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() || next == '~' {
                        break;
                    }
                }
            }
        }
        out
    }

    fn expect(&mut self, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let text = self.fresh();
            if text.contains(needle) {
                self.mark = self.seen.len();
                return text;
            }
            assert!(Instant::now() < deadline, "no {needle:?} in {text:?}");
            if let Ok(chunk) = self.output.recv_timeout(Duration::from_millis(50)) {
                // The line editor asks where the cursor is and waits for the answer.
                if chunk.windows(4).any(|window| window == b"\x1b[6n") {
                    self.send("\x1b[1;1R");
                }
                self.seen.extend(chunk);
            }
        }
    }

    fn exit_code(&mut self) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.exit_code();
            }
            assert!(Instant::now() < deadline, "chat did not exit");
            if let Ok(chunk) = self.output.recv_timeout(Duration::from_millis(50)) {
                self.seen.extend(chunk);
            }
        }
    }

    /// Types a line once the editor has had time to take the terminal back.
    fn line(&mut self, text: &str) {
        std::thread::sleep(Duration::from_millis(150));
        self.send(text);
        std::thread::sleep(Duration::from_millis(100));
        self.send("\r");
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

#[test]
fn markdown_thinking_commands_and_mode_cycling() {
    let sandbox = Sandbox::new(|_| Reply::thinking("pondering", "Some **bold** words\n"));
    let mut terminal = Terminal::chat(&sandbox, &["chat"]);
    terminal.expect("safe mode");
    terminal.line("hello");
    let shown = terminal.expect("Some bold words");
    assert!(shown.contains("Thought for"), "{shown:?}");
    terminal.expect("safe mode");
    std::thread::sleep(Duration::from_millis(200));
    terminal.send("\x1b[Z");
    terminal.expect("plan mode");
    terminal.line("/context");
    terminal.expect("Free space");
    terminal.line("first \\");
    terminal.line("second");
    terminal.expect("Some bold words");
    let requests = sandbox.requests.lock().unwrap();
    let sent = last_message(requests.last().unwrap());
    assert!(sent.contains(r"first \nsecond"), "{sent}");
    drop(requests);
    terminal.line("/exit");
    assert_eq!(terminal.exit_code(), 0);
}

#[test]
fn approval_needs_a_deliberate_answer() {
    let sandbox = Sandbox::new(|request| {
        let last = last_message(request);
        if last.contains("\"role\":\"tool\"") {
            Reply::text("finished\n")
        } else {
            let target = if last.contains("first") { "a" } else { "b" };
            Reply::tool("shell", json!({"cmd": format!("rm -rf {target}")}))
        }
    });
    let project = sandbox.project();
    std::fs::create_dir(project.join("a")).unwrap();
    std::fs::create_dir(project.join("b")).unwrap();
    let mut terminal = Terminal::chat(&sandbox, &["chat"]);
    terminal.expect("safe mode");

    terminal.line("first");
    terminal.expect("Permission needed");
    std::thread::sleep(Duration::from_millis(200));
    terminal.send("y");
    std::thread::sleep(Duration::from_millis(300));
    assert!(project.join("a").exists(), "a single key approved");
    terminal.send("\r");
    terminal.expect("finished");
    assert!(!project.join("a").exists());

    terminal.expect("safe mode");
    terminal.line("second");
    terminal.expect("Permission needed");
    terminal.line("n");
    terminal.expect("finished");
    assert!(project.join("b").exists());
}

#[test]
fn typing_steers_and_ctrl_c_interrupts_then_exits() {
    let sandbox = Sandbox::new(|request| {
        let last = last_message(request);
        if last.contains("forever") {
            Reply::text("too late").after(Duration::from_secs(60))
        } else if last.contains("slowly") {
            Reply::tool("shell", json!({"cmd": "sleep 2"}))
        } else {
            Reply::text("acknowledged\n")
        }
    });
    let mut terminal = Terminal::chat(&sandbox, &["chat"]);
    terminal.expect("safe mode");
    terminal.line("work slowly");
    terminal.expect("Run sleep 2");
    terminal.line("and be brief");
    terminal.expect("› and be brief");
    terminal.expect("acknowledged");
    let sent = last_message(sandbox.requests.lock().unwrap().last().unwrap());
    assert!(sent.contains("and be brief"), "{sent}");

    terminal.expect("safe mode");
    terminal.line("think forever");
    terminal.expect("ctrl-c to interrupt");
    terminal.send("\x03");
    terminal.expect("(interrupted)");
    terminal.expect("safe mode");
    std::thread::sleep(Duration::from_millis(200));
    terminal.send("\x03");
    terminal.expect("again to exit");
    std::thread::sleep(Duration::from_millis(200));
    terminal.send("\x03");
    assert_eq!(terminal.exit_code(), 0);
}
