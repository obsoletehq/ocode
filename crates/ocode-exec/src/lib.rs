//! Process execution with process-tree cleanup, RTK wrapping, and head+tail truncation.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ocode_core::{OcodeError, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub command: String,
    pub cwd: PathBuf,
    pub timeout_ms: u64,
    pub kill_grace_ms: u64,
    pub max_output_bytes: usize,
    pub env: BTreeMap<String, String>,
    pub raw: bool,
    pub use_rtk: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub truncated: bool,
    pub duration_ms: u64,
}

/// Receives output while the command runs, as it is read from stdout or stderr.
pub type OutputSink = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct Executor {
    rtk_enabled: bool,
    rtk_bin: String,
    rtk_skip_cmds: Vec<String>,
    scrub_keys: Vec<String>,
}

impl Executor {
    pub fn new(
        rtk_enabled: bool,
        rtk_bin: String,
        rtk_skip_cmds: Vec<String>,
        scrub_keys: Vec<String>,
    ) -> Self {
        Self {
            rtk_enabled,
            rtk_bin,
            rtk_skip_cmds,
            scrub_keys,
        }
    }

    pub async fn run(
        &self,
        request: ExecRequest,
        cancel: Option<CancellationToken>,
    ) -> Result<ExecOutput> {
        self.run_streaming(request, cancel, None).await
    }

    /// [`Self::run`] that also hands each chunk to `sink` as it arrives. Each stream sends at
    /// most `max_output_bytes`, then a single notice.
    pub async fn run_streaming(
        &self,
        request: ExecRequest,
        cancel: Option<CancellationToken>,
        sink: Option<OutputSink>,
    ) -> Result<ExecOutput> {
        if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Err(OcodeError::Cancelled);
        }
        let started = Instant::now();
        let mut command = self.build_command(&request);
        command
            .current_dir(&request.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command.env_clear();
        for (key, value) in &request.env {
            if self
                .scrub_keys
                .iter()
                .any(|secret| secret.eq_ignore_ascii_case(key))
            {
                continue;
            }
            command.env(key, value);
        }
        #[cfg(unix)]
        command.process_group(0);

        let mut child = command.spawn()?;
        let tree = attach_tree(&child);
        let stdout_capture = Arc::new(Mutex::new(StreamCapture::new(request.max_output_bytes)));
        let stderr_capture = Arc::new(Mutex::new(StreamCapture::new(request.max_output_bytes)));
        let stdout_task = child.stdout.take().map(|pipe| {
            let live = LiveStream::new(sink.clone(), request.max_output_bytes);
            tokio::spawn(capture_stream(pipe, Arc::clone(&stdout_capture), live))
        });
        let stderr_task = child.stderr.take().map(|pipe| {
            let live = LiveStream::new(sink.clone(), request.max_output_bytes);
            tokio::spawn(capture_stream(pipe, Arc::clone(&stderr_capture), live))
        });

        let deadline = tokio::time::Instant::now() + Duration::from_millis(request.timeout_ms);
        let mut timed_out = false;
        let mut cancelled = false;
        let outcome = {
            let wait = child.wait();
            tokio::pin!(wait);
            tokio::select! {
                result = &mut wait => WaitOutcome::Exited(result),
                _ = tokio::time::sleep_until(deadline) => WaitOutcome::TimedOut,
                _ = wait_for_cancel(&cancel) => WaitOutcome::Cancelled,
            }
        };
        let status = match outcome {
            WaitOutcome::Exited(result) => result?,
            WaitOutcome::TimedOut => {
                timed_out = true;
                stop_tree(tree.as_ref(), &mut child, request.kill_grace_ms).await?
            }
            WaitOutcome::Cancelled => {
                cancelled = true;
                stop_tree(tree.as_ref(), &mut child, request.kill_grace_ms).await?
            }
        };

        let (stdout, stdout_truncated) = finish_capture(stdout_task, &stdout_capture).await;
        let (stderr, stderr_truncated) = finish_capture(stderr_task, &stderr_capture).await;
        if cancelled {
            return Err(OcodeError::Cancelled);
        }
        Ok(ExecOutput {
            stdout,
            stderr,
            exit_code: status.code(),
            timed_out,
            truncated: stdout_truncated || stderr_truncated,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }

    fn build_command(&self, request: &ExecRequest) -> Command {
        if request.use_rtk
            && self.rtk_enabled
            && !request.raw
            && let Some(rtk_path) = find_in_path(&self.rtk_bin)
            && let Some(argv) = wrap_rtk(&request.command, &self.rtk_bin, &self.rtk_skip_cmds)
            && let Some((_, args)) = argv.split_first()
        {
            let mut command = Command::new(rtk_path);
            command.args(args);
            return command;
        }
        shell_command(&request.command)
    }
}

enum WaitOutcome {
    Exited(std::io::Result<ExitStatus>),
    TimedOut,
    Cancelled,
}

async fn wait_for_cancel(cancel: &Option<CancellationToken>) {
    match cancel {
        Some(token) => token.cancelled().await,
        None => std::future::pending().await,
    }
}

async fn stop_tree(
    tree: Option<&ProcessTree>,
    child: &mut Child,
    kill_grace_ms: u64,
) -> Result<ExitStatus> {
    let status = match tree {
        Some(tree) => terminate_tree(tree, child, kill_grace_ms).await,
        None => {
            let _ = child.kill().await;
            None
        }
    };
    match status {
        Some(status) => Ok(status),
        None => Ok(child.wait().await?),
    }
}

#[cfg(unix)]
struct ProcessTree {
    pgid: i32,
}

#[cfg(unix)]
fn attach_tree(child: &Child) -> Option<ProcessTree> {
    let pid = child.id()?;
    Some(ProcessTree { pgid: pid as i32 })
}

#[cfg(unix)]
fn signal_group(pgid: i32, signal: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // SAFETY: kill takes plain integers and does not dereference pointers.
    unsafe {
        kill(-pgid, signal);
    }
}

#[cfg(unix)]
async fn terminate_tree(
    tree: &ProcessTree,
    child: &mut Child,
    kill_grace_ms: u64,
) -> Option<ExitStatus> {
    const SIGTERM: i32 = 15;
    const SIGKILL: i32 = 9;
    signal_group(tree.pgid, SIGTERM);
    let grace = Duration::from_millis(kill_grace_ms);
    let waited = tokio::time::timeout(grace, child.wait()).await;
    signal_group(tree.pgid, SIGKILL);
    match waited {
        Ok(Ok(status)) => Some(status),
        _ => None,
    }
}

#[cfg(windows)]
struct ProcessTree {
    job: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        // SAFETY: the job handle is owned by this struct and closed once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.job);
        }
    }
}

#[cfg(windows)]
fn attach_tree(child: &Child) -> Option<ProcessTree> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    let handle = child.raw_handle()?;
    // SAFETY: all pointers reference local values that outlive each call.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if configured == 0 || AssignProcessToJobObject(job, handle) == 0 {
            CloseHandle(job);
            return None;
        }
        Some(ProcessTree { job })
    }
}

#[cfg(windows)]
async fn terminate_tree(
    tree: &ProcessTree,
    child: &mut Child,
    kill_grace_ms: u64,
) -> Option<ExitStatus> {
    use windows_sys::Win32::System::JobObjects::TerminateJobObject;
    // SAFETY: the job handle is valid for the lifetime of ProcessTree.
    unsafe {
        TerminateJobObject(tree.job, 1);
    }
    let grace = Duration::from_millis(kill_grace_ms);
    match tokio::time::timeout(grace, child.wait()).await {
        Ok(Ok(status)) => Some(status),
        _ => None,
    }
}

#[cfg(not(any(unix, windows)))]
struct ProcessTree;

#[cfg(not(any(unix, windows)))]
fn attach_tree(_child: &Child) -> Option<ProcessTree> {
    None
}

#[cfg(not(any(unix, windows)))]
async fn terminate_tree(
    _tree: &ProcessTree,
    _child: &mut Child,
    _kill_grace_ms: u64,
) -> Option<ExitStatus> {
    None
}

#[cfg(unix)]
fn shell_command(command: &str) -> Command {
    let shell = find_in_path("sh").unwrap_or_else(|| PathBuf::from("/bin/sh"));
    let mut cmd = Command::new(shell);
    cmd.arg("-c").arg(command);
    cmd
}

#[cfg(windows)]
fn shell_command(command: &str) -> Command {
    let shell = find_in_path("cmd").unwrap_or_else(|| PathBuf::from("cmd"));
    let mut cmd = Command::new(shell);
    cmd.arg("/C").arg(command);
    cmd
}

#[cfg(not(any(unix, windows)))]
fn shell_command(command: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(command);
    cmd
}

pub fn wrap_rtk(command: &str, rtk_bin: &str, skip_cmds: &[String]) -> Option<Vec<String>> {
    if command.contains(['|', '&', ';', '<', '>', '`', '\n']) || command.contains("$(") {
        return None;
    }
    let tokens = tokenize_command(command);
    if tokens.is_empty() {
        return None;
    }
    for skip in skip_cmds {
        let skip_tokens = tokenize_command(skip);
        if !skip_tokens.is_empty() && tokens.starts_with(&skip_tokens) {
            return None;
        }
    }
    let rest = &tokens[1..];
    let mut argv = vec![rtk_bin.to_owned()];
    match tokens[0].as_str() {
        "git" => {
            argv.push("git".into());
            argv.extend(rest.iter().cloned());
        }
        "cargo" => match tokens.get(1).map(String::as_str) {
            Some("test") => {
                argv.push("test".into());
                argv.push("cargo".into());
                argv.push("test".into());
                argv.extend(tokens[2..].iter().cloned());
            }
            Some("build" | "check" | "clippy") => {
                argv.push("err".into());
                argv.push("cargo".into());
                argv.extend(rest.iter().cloned());
            }
            _ => return None,
        },
        "pytest" => {
            argv.push("test".into());
            argv.push("pytest".into());
            argv.extend(rest.iter().cloned());
        }
        "pnpm" => {
            argv.push("pnpm".into());
            argv.extend(rest.iter().cloned());
        }
        "npm" => {
            argv.push("summary".into());
            argv.push("npm".into());
            argv.extend(rest.iter().cloned());
        }
        "gh" => {
            argv.push("gh".into());
            argv.extend(rest.iter().cloned());
        }
        "ls" => {
            argv.push("ls".into());
            argv.extend(rest.iter().cloned());
        }
        "rg" => {
            argv.push("rg".into());
            argv.extend(rest.iter().cloned());
        }
        "grep" => {
            argv.push("grep".into());
            argv.extend(rest.iter().cloned());
        }
        "find" => {
            argv.push("find".into());
            argv.extend(rest.iter().cloned());
        }
        _ => return None,
    }
    Some(argv)
}

fn tokenize_command(command: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut has_token = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars();
    while let Some(ch) = chars.next() {
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else if active == '"' && ch == '\\' {
                if let Some(next) = chars.next() {
                    token.push(next);
                }
            } else {
                token.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                has_token = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    token.push(next);
                    has_token = true;
                }
            }
            ch if ch.is_whitespace() => {
                if has_token {
                    tokens.push(std::mem::take(&mut token));
                    has_token = false;
                }
            }
            _ => {
                token.push(ch);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(token);
    }
    tokens
}

pub fn truncate_head_tail(text: &str, max_bytes: usize) -> (String, bool) {
    let bytes = text.as_bytes();
    format_head_tail(bytes, bytes, bytes.len(), max_bytes)
}

fn format_head_tail(head: &[u8], tail: &[u8], total: usize, max_bytes: usize) -> (String, bool) {
    if total <= max_bytes {
        return (String::from_utf8_lossy(head).into_owned(), false);
    }
    if max_bytes == 0 {
        return (String::new(), true);
    }
    let initial_marker = format!("\n... [{total} bytes truncated] ...\n");
    if initial_marker.len() >= max_bytes {
        let end = floor_char_boundary(head, max_bytes);
        return (String::from_utf8_lossy(&head[..end]).into_owned(), true);
    }
    let available = max_bytes - initial_marker.len();
    let head_budget = available / 2;
    let tail_budget = available - head_budget;
    let head_end = floor_char_boundary(head, head_budget.min(head.len()));
    let tail_start = ceil_char_boundary(tail, tail.len().saturating_sub(tail_budget));
    let omitted = total.saturating_sub(head_end + (tail.len() - tail_start));
    let marker = format!("\n... [{omitted} bytes truncated] ...\n");
    let mut out = String::with_capacity(head_end + marker.len() + tail.len() - tail_start);
    out.push_str(&String::from_utf8_lossy(&head[..head_end]));
    out.push_str(&marker);
    out.push_str(&String::from_utf8_lossy(&tail[tail_start..]));
    (out, true)
}

fn floor_char_boundary(bytes: &[u8], mut index: usize) -> usize {
    if index >= bytes.len() {
        return bytes.len();
    }
    while index > 0 && (bytes[index] & 0b1100_0000) == 0b1000_0000 {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(bytes: &[u8], mut index: usize) -> usize {
    if index >= bytes.len() {
        return bytes.len();
    }
    while index < bytes.len() && (bytes[index] & 0b1100_0000) == 0b1000_0000 {
        index += 1;
    }
    index
}

struct StreamCapture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: usize,
    max_bytes: usize,
}

impl StreamCapture {
    fn new(max_bytes: usize) -> Self {
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            total: 0,
            max_bytes,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.total += chunk.len();
        if self.head.len() < self.max_bytes {
            let take = (self.max_bytes - self.head.len()).min(chunk.len());
            self.head.extend_from_slice(&chunk[..take]);
            self.push_tail(&chunk[take..]);
        } else {
            self.push_tail(chunk);
        }
    }

    fn push_tail(&mut self, chunk: &[u8]) {
        if self.max_bytes == 0 || chunk.is_empty() {
            return;
        }
        if chunk.len() >= self.max_bytes {
            self.tail.clear();
            self.tail.extend(&chunk[chunk.len() - self.max_bytes..]);
            return;
        }
        self.tail.extend(chunk);
        while self.tail.len() > self.max_bytes {
            self.tail.pop_front();
        }
    }

    fn finish(&mut self) -> (String, bool) {
        let head = std::mem::take(&mut self.head);
        let tail: Vec<u8> = std::mem::take(&mut self.tail).into_iter().collect();
        format_head_tail(&head, &tail, self.total, self.max_bytes)
    }
}

const LIVE_LIMIT_NOTICE: &str = "\n... [live output limit reached] ...\n";

/// Turns raw reads into text chunks, holding back a character split across two reads.
struct LiveStream {
    sink: Option<OutputSink>,
    pending: Vec<u8>,
    remaining: usize,
}

impl LiveStream {
    fn new(sink: Option<OutputSink>, limit: usize) -> Self {
        Self {
            sink,
            pending: Vec::new(),
            remaining: limit,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if self.sink.is_none() {
            return;
        }
        self.pending.extend_from_slice(chunk);
        let complete = complete_utf8_len(&self.pending);
        self.emit(complete);
    }

    fn finish(&mut self) {
        self.emit(self.pending.len());
    }

    fn emit(&mut self, length: usize) {
        let Some(sink) = &self.sink else {
            return;
        };
        if length == 0 {
            return;
        }
        let bytes: Vec<u8> = self.pending.drain(..length).collect();
        if bytes.len() <= self.remaining {
            self.remaining -= bytes.len();
            sink(&String::from_utf8_lossy(&bytes));
            return;
        }
        let end = floor_char_boundary(&bytes, self.remaining);
        if end > 0 {
            sink(&String::from_utf8_lossy(&bytes[..end]));
        }
        sink(LIVE_LIMIT_NOTICE);
        self.sink = None;
    }
}

/// The length of `bytes` without a trailing, not yet finished UTF-8 sequence.
fn complete_utf8_len(bytes: &[u8]) -> usize {
    let tail = bytes.len().saturating_sub(3);
    for start in (tail..bytes.len()).rev() {
        let width = match bytes[start] {
            0x00..=0x7F => 1,
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xFF => 4,
            0x80..=0xBF => continue,
        };
        return if start + width > bytes.len() {
            start
        } else {
            bytes.len()
        };
    }
    bytes.len()
}

async fn capture_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    capture: Arc<Mutex<StreamCapture>>,
    mut live: LiveStream,
) {
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                let mut guard = capture
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.push(&buffer[..read]);
                drop(guard);
                live.push(&buffer[..read]);
            }
            Err(_) => break,
        }
    }
    live.finish();
}

async fn finish_capture(
    task: Option<tokio::task::JoinHandle<()>>,
    capture: &Arc<Mutex<StreamCapture>>,
) -> (String, bool) {
    if let Some(mut handle) = task
        && tokio::time::timeout(Duration::from_secs(2), &mut handle)
            .await
            .is_err()
    {
        handle.abort();
    }
    let mut guard = capture
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.finish()
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() || path.components().count() > 1 {
        return is_executable(path).then(|| path.to_path_buf());
    }
    let env_path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&env_path) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        for suffix in ["exe", "cmd", "bat"] {
            let candidate = dir.join(format!("{name}.{suffix}"));
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(command: &str, cwd: &Path) -> ExecRequest {
        ExecRequest {
            command: command.to_owned(),
            cwd: cwd.to_path_buf(),
            timeout_ms: 5_000,
            kill_grace_ms: 500,
            max_output_bytes: 64 * 1024,
            env: BTreeMap::new(),
            raw: false,
            use_rtk: false,
        }
    }

    fn executor() -> Executor {
        Executor::new(false, "rtk".into(), Vec::new(), Vec::new())
    }

    #[cfg(unix)]
    fn process_alive(pid: i32) -> bool {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // SAFETY: signal 0 only checks whether the process exists.
        unsafe { kill(pid, 0) == 0 }
    }

    #[cfg(unix)]
    async fn wait_until_dead(pid: i32) {
        for _ in 0..100 {
            if !process_alive(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("process {pid} is still alive");
    }

    #[tokio::test]
    async fn echo_hi_captures_stdout_and_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let output = executor()
            .run(request("echo hi", dir.path()), None)
            .await
            .unwrap();
        assert_eq!(output.stdout, "hi\n");
        assert_eq!(output.stderr, "");
        assert_eq!(output.exit_code, Some(0));
        assert!(!output.timed_out);
        assert!(!output.truncated);
    }

    #[tokio::test]
    async fn stderr_and_nonzero_exit_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let output = executor()
            .run(request("echo oops >&2; exit 3", dir.path()), None)
            .await
            .unwrap();
        assert_eq!(output.stderr, "oops\n");
        assert_eq!(output.exit_code, Some(3));
    }

    #[tokio::test]
    async fn cwd_is_respected() {
        let dir = tempfile::tempdir().unwrap();
        let output = executor()
            .run(request("pwd", dir.path()), None)
            .await
            .unwrap();
        let printed = std::fs::canonicalize(output.stdout.trim()).unwrap();
        let expected = std::fs::canonicalize(dir.path()).unwrap();
        assert_eq!(printed, expected);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_the_whole_process_tree() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let command = format!("sh -c 'sleep 60 & echo $! > {}; wait'", pid_file.display());
        let mut req = request(&command, dir.path());
        req.timeout_ms = 1500;
        req.kill_grace_ms = 200;
        let output = executor().run(req, None).await.unwrap();
        assert!(output.timed_out);
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("child pid")
            .trim()
            .parse()
            .expect("child pid");
        wait_until_dead(pid).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_kills_the_whole_process_tree() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let command = format!("sh -c 'sleep 60 & echo $! > {}; wait'", pid_file.display());
        let mut req = request(&command, dir.path());
        req.timeout_ms = 10_000;
        req.kill_grace_ms = 200;
        let token = CancellationToken::new();
        let cancel = token.clone();
        let handle = tokio::spawn(async move { executor().run(req, Some(cancel)).await });
        let mut pid = None;
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(&pid_file)
                && let Ok(parsed) = text.trim().parse::<i32>()
            {
                pid = Some(parsed);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let pid = pid.expect("child pid file");
        token.cancel();
        let result = handle.await.unwrap();
        assert!(matches!(result, Err(OcodeError::Cancelled)));
        wait_until_dead(pid).await;
    }

    #[tokio::test]
    async fn pre_cancelled_token_does_not_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let token = CancellationToken::new();
        token.cancel();
        let req = request(&format!("touch {}", marker.display()), dir.path());
        let result = executor().run(req, Some(token)).await;
        assert!(matches!(result, Err(OcodeError::Cancelled)));
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn large_output_is_truncated_head_and_tail() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request("seq 1 500", dir.path());
        req.max_output_bytes = 200;
        let output = executor().run(req, None).await.unwrap();
        assert!(output.truncated);
        assert!(output.stdout.len() <= 200, "len {}", output.stdout.len());
        assert!(output.stdout.starts_with("1\n2\n"));
        assert!(output.stdout.ends_with("500\n"));
        assert!(output.stdout.contains("bytes truncated"));
    }

    #[tokio::test]
    async fn env_scrub_removes_secret_keys_and_does_not_inherit_parent_env() {
        let dir = tempfile::tempdir().unwrap();
        let executor = Executor::new(false, "rtk".into(), Vec::new(), vec!["SECRET_KEY".into()]);
        let mut req = request(
            "sh -c 'echo \"[$HOME][$VISIBLE][$SECRET_KEY]\"'",
            dir.path(),
        );
        req.env.insert("SECRET_KEY".into(), "top-secret".into());
        req.env.insert("VISIBLE".into(), "ok".into());
        let output = executor.run(req, None).await.unwrap();
        assert_eq!(output.stdout, "[][ok][]\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rtk_wrapper_runs_when_binary_exists_and_raw_bypasses_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-rtk");
        std::fs::write(&script, "#!/bin/sh\necho \"rtk:$*\"\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let executor = Executor::new(
            true,
            script.display().to_string(),
            vec!["git diff".into()],
            Vec::new(),
        );
        let mut req = request("git status", dir.path());
        req.use_rtk = true;
        let output = executor.run(req, None).await.unwrap();
        assert_eq!(output.stdout, "rtk:git status\n");

        let mut raw_req = request("git status", dir.path());
        raw_req.use_rtk = true;
        raw_req.raw = true;
        let output = executor.run(raw_req, None).await.unwrap();
        assert_ne!(output.stdout, "rtk:git status\n");
        assert_ne!(output.exit_code, Some(0));
    }

    #[tokio::test]
    async fn missing_rtk_binary_falls_back_to_direct_execution() {
        let dir = tempfile::tempdir().unwrap();
        let executor = Executor::new(
            true,
            "definitely-missing-rtk-binary".into(),
            Vec::new(),
            Vec::new(),
        );
        let mut req = request("echo hi", dir.path());
        req.use_rtk = true;
        let output = executor.run(req, None).await.unwrap();
        assert_eq!(output.stdout, "hi\n");
    }

    fn collector() -> (OutputSink, Arc<Mutex<Vec<String>>>) {
        let chunks = Arc::new(Mutex::new(Vec::new()));
        let sink_chunks = Arc::clone(&chunks);
        let sink: OutputSink = Arc::new(move |chunk: &str| {
            sink_chunks.lock().unwrap().push(chunk.to_owned());
        });
        (sink, chunks)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_is_delivered_while_the_command_is_still_running() {
        let dir = tempfile::tempdir().unwrap();
        let go = dir.path().join("go");
        let (sink, chunks) = collector();
        let release = go.clone();
        let seen = Arc::clone(&chunks);
        let watcher = tokio::spawn(async move {
            while seen.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            std::fs::write(release, "").unwrap();
        });
        let command = format!(
            "echo first; while [ ! -f '{}' ]; do sleep 0.02; done; echo second >&2",
            go.display()
        );
        let output = executor()
            .run_streaming(request(&command, dir.path()), None, Some(sink))
            .await
            .unwrap();
        watcher.await.unwrap();
        assert!(!output.timed_out);
        assert_eq!(*chunks.lock().unwrap(), ["first\n", "second\n"]);
    }

    #[test]
    fn live_chunks_keep_characters_whole_and_stop_at_the_limit() {
        let (sink, chunks) = collector();
        let mut live = LiveStream::new(Some(sink), 8);
        let text = "h\u{e9}\u{20ac}".as_bytes();
        for byte in text {
            live.push(std::slice::from_ref(byte));
        }
        live.push(b"abcdef");
        live.push(b"more");
        live.finish();
        assert_eq!(
            *chunks.lock().unwrap(),
            ["h", "\u{e9}", "\u{20ac}", "ab", LIVE_LIMIT_NOTICE]
        );
    }

    #[test]
    fn wrap_rtk_maps_known_commands() {
        let skip = vec![
            "git diff".to_string(),
            "git show".to_string(),
            "difft".to_string(),
        ];
        let cases: &[(&str, &[&str])] = &[
            ("git status", &["rtk", "git", "status"]),
            ("git log --oneline", &["rtk", "git", "log", "--oneline"]),
            (
                "cargo test --lib",
                &["rtk", "test", "cargo", "test", "--lib"],
            ),
            (
                "cargo build --release",
                &["rtk", "err", "cargo", "build", "--release"],
            ),
            ("cargo check", &["rtk", "err", "cargo", "check"]),
            (
                "cargo clippy --all-targets",
                &["rtk", "err", "cargo", "clippy", "--all-targets"],
            ),
            ("pytest -q", &["rtk", "test", "pytest", "-q"]),
            ("pnpm install", &["rtk", "pnpm", "install"]),
            ("npm test", &["rtk", "summary", "npm", "test"]),
            ("gh pr list", &["rtk", "gh", "pr", "list"]),
            ("ls -la", &["rtk", "ls", "-la"]),
            ("rg foo", &["rtk", "rg", "foo"]),
            ("grep foo", &["rtk", "grep", "foo"]),
            ("find . -name x", &["rtk", "find", ".", "-name", "x"]),
        ];
        for (command, expected) in cases {
            let argv = wrap_rtk(command, "rtk", &skip)
                .unwrap_or_else(|| panic!("no mapping for {command}"));
            let expected: Vec<String> = expected.iter().map(|part| (*part).to_owned()).collect();
            assert_eq!(argv, expected, "{command}");
        }
    }

    #[test]
    fn wrap_rtk_skips_configured_commands_and_unknowns() {
        let skip = vec![
            "git diff".to_string(),
            "git show".to_string(),
            "difft".to_string(),
        ];
        assert_eq!(wrap_rtk("git diff HEAD", "rtk", &skip), None);
        assert_eq!(wrap_rtk("git show HEAD", "rtk", &skip), None);
        assert_eq!(wrap_rtk("difft a.rs b.rs", "rtk", &skip), None);
        assert_eq!(wrap_rtk("echo hi", "rtk", &skip), None);
        assert_eq!(wrap_rtk("cargo run", "rtk", &skip), None);
        assert_eq!(wrap_rtk("git status && ls", "rtk", &skip), None);
        assert_eq!(wrap_rtk("", "rtk", &skip), None);
        let custom = wrap_rtk("git status", "myrtk", &[]).unwrap();
        assert_eq!(custom[0], "myrtk");
        let custom_skip = vec!["git status".to_string()];
        assert_eq!(wrap_rtk("git status", "rtk", &custom_skip), None);
    }

    #[test]
    fn wrap_rtk_preserves_quoted_arguments() {
        let argv = wrap_rtk("git commit -m \"hello world\"", "rtk", &[]).unwrap();
        assert_eq!(
            argv,
            vec!["rtk", "git", "commit", "-m", "hello world"]
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn truncate_head_tail_keeps_both_ends_within_budget() {
        let text = "0123456789".repeat(10);
        let (short, truncated) = truncate_head_tail(&text, 1000);
        assert_eq!(short, text);
        assert!(!truncated);
        let (cut, truncated) = truncate_head_tail(&text, 60);
        assert!(truncated);
        assert!(cut.len() <= 60, "len {}", cut.len());
        assert!(cut.starts_with("0123456789"));
        assert!(cut.ends_with("6789"));
        assert!(cut.contains("bytes truncated"));
    }

    #[test]
    fn truncate_head_tail_handles_tiny_budgets_and_utf8() {
        let (cut, truncated) = truncate_head_tail("hello", 3);
        assert!(truncated);
        assert_eq!(cut, "hel");
        let (empty, truncated) = truncate_head_tail("hello", 0);
        assert!(truncated);
        assert!(empty.is_empty());
        let text = "héllo wörld ".repeat(20);
        let (cut, truncated) = truncate_head_tail(&text, 50);
        assert!(truncated);
        assert!(cut.len() <= 50, "len {}", cut.len());
        assert!(cut.contains("bytes truncated"));
    }
}
