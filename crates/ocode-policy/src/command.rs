//! What a parsed command line would do: wrapped commands, read-only forms, risks, deny entries.

use std::path::Path;

use crate::shell::{self, Script, Simple, Word};

const MAX_WRAP_DEPTH: usize = 8;

/// A simple command and whatever it runs on behalf of the caller.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub command: Simple,
    pub inner: Vec<Node>,
    /// The command adds no effect of its own, so it is judged by what it runs.
    pub transparent: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Analysis {
    pub nodes: Vec<Node>,
    pub uncertain: bool,
    pub too_deep: bool,
}

impl Analysis {
    pub fn new(command: &str) -> Self {
        let mut analysis = Self {
            nodes: Vec::new(),
            uncertain: false,
            too_deep: false,
        };
        analysis.nodes = analysis.script(shell::parse(command), 0);
        analysis
    }

    /// Every command at every level of wrapping.
    pub fn all(&self) -> Vec<&Node> {
        let mut found = Vec::new();
        let mut queue: Vec<&Node> = self.nodes.iter().collect();
        while let Some(node) = queue.pop() {
            found.push(node);
            queue.extend(node.inner.iter());
        }
        found
    }

    fn script(&mut self, script: Script, depth: usize) -> Vec<Node> {
        self.uncertain |= script.uncertain;
        self.too_deep |= script.too_deep;
        script
            .commands
            .into_iter()
            .map(|command| self.node(command, depth))
            .collect()
    }

    fn text(&mut self, text: &str, depth: usize) -> Vec<Node> {
        if depth > MAX_WRAP_DEPTH {
            self.uncertain = true;
            self.too_deep = true;
            return Vec::new();
        }
        self.script(shell::parse(text), depth)
    }

    fn argv(&mut self, words: &[Word], depth: usize) -> Vec<Node> {
        if words.is_empty() {
            return Vec::new();
        }
        if depth > MAX_WRAP_DEPTH {
            self.uncertain = true;
            self.too_deep = true;
            return Vec::new();
        }
        let command = Simple {
            words: words.to_vec(),
            ..Simple::default()
        };
        vec![self.node(command, depth)]
    }

    fn node(&mut self, mut command: Simple, depth: usize) -> Node {
        let mut inner = Vec::new();
        let mut transparent = false;
        let words = command.words.clone();
        self.uncertain |= command
            .redirects
            .iter()
            .any(|redirect| redirect.writes() && redirect.target.glob);
        if let Some(program) = words.first() {
            let special = matches!(program.text.as_str(), "[" | "[[");
            if program.dynamic || (program.glob && !special) {
                self.uncertain = true;
            }
            let name = program_name(&program.text);
            let args = &words[1..];
            let next = depth + 1;
            match name.as_str() {
                "env" => {
                    let start = skip_options(args, &["-u", "--unset", "-C", "--chdir"]);
                    let split = args.iter().position(|word| {
                        word.text == "-S" || word.text.starts_with("--split-string")
                    });
                    if let Some(index) = split {
                        let text = join(&args[index + 1..]);
                        inner = self.text(&text, next);
                    } else {
                        let rest = &args[start..];
                        let program_at = rest
                            .iter()
                            .position(|word| !word.text.contains('='))
                            .unwrap_or(rest.len());
                        for word in &rest[..program_at] {
                            if let Some((key, value)) = word.text.split_once('=') {
                                command.assigns.push((key.to_owned(), Word::literal(value)));
                            }
                        }
                        inner = self.argv(&rest[program_at..], next);
                    }
                    transparent = true;
                }
                "command" | "builtin" => {
                    let query = args
                        .iter()
                        .take_while(|word| word.text.starts_with('-'))
                        .any(|word| word.text.contains(['v', 'V']));
                    if !query {
                        inner = self.argv(&args[skip_options(args, &[])..], next);
                        transparent = true;
                    }
                }
                "nohup" | "setsid" | "chronic" | "unbuffer" => {
                    inner = self.argv(&args[skip_options(args, &[])..], next);
                    transparent = true;
                }
                "exec" => {
                    inner = self.argv(&args[skip_options(args, &["-a"])..], next);
                    transparent = true;
                }
                "time" => {
                    let start = skip_options(args, &["-o", "--output", "-f", "--format"]);
                    let writes = args[..start]
                        .iter()
                        .any(|word| word.text.starts_with("-o") || word.text.starts_with("--out"));
                    inner = self.argv(&args[start..], next);
                    transparent = !writes;
                }
                "nice" => {
                    let start = skip_options(args, &["-n", "--adjustment"]);
                    inner = self.argv(&args[start..], next);
                    transparent = true;
                }
                "ionice" => {
                    let start = skip_options(args, &["-c", "-n", "-p"]);
                    inner = self.argv(&args[start..], next);
                    transparent = true;
                }
                "stdbuf" => {
                    let start = skip_options(args, &["-i", "-o", "-e"]);
                    inner = self.argv(&args[start..], next);
                    transparent = true;
                }
                "caffeinate" => {
                    let start = skip_options(args, &["-t", "-w"]);
                    inner = self.argv(&args[start..], next);
                    transparent = true;
                }
                "timeout" | "gtimeout" => {
                    let start = skip_options(args, &["-k", "--kill-after", "-s", "--signal"]);
                    inner = self.argv(args.get(start + 1..).unwrap_or_default(), next);
                    transparent = true;
                }
                "sudo" | "doas" => {
                    let start = skip_options(
                        args,
                        &[
                            "-u", "-g", "-h", "-p", "-C", "-U", "-r", "-t", "--user", "--group",
                        ],
                    );
                    let rest = &args[start..];
                    let program_at = rest
                        .iter()
                        .position(|word| !word.text.contains('='))
                        .unwrap_or(rest.len());
                    inner = self.argv(&rest[program_at..], next);
                }
                "xargs" => {
                    let start = skip_options(
                        args,
                        &["-I", "-n", "-P", "-L", "-d", "-a", "-E", "-s", "-J", "-R"],
                    );
                    let mut rest = args[start..].to_vec();
                    if !rest.is_empty() {
                        rest.push(Word {
                            text: "{}".into(),
                            dynamic: true,
                            ..Word::default()
                        });
                        inner = self.argv(&rest, next);
                    }
                    transparent = true;
                }
                "watch" => {
                    let start = skip_options(args, &["-n", "--interval"]);
                    let text = join(&args[start..]);
                    inner = self.text(&text, next);
                    transparent = true;
                }
                "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" => {
                    let flag = args.iter().position(|word| {
                        word.text.starts_with('-')
                            && !word.text.starts_with("--")
                            && word.text.contains('c')
                    });
                    let file = args.iter().find(|word| !word.text.starts_with('-'));
                    if let Some(index) = flag {
                        let rest = &args[index + 1..];
                        match rest.iter().find(|word| !word.text.starts_with('-')) {
                            Some(script) => {
                                self.uncertain |= script.dynamic;
                                inner = self.text(&script.text, next);
                                transparent = true;
                            }
                            None => self.uncertain = true,
                        }
                    } else if let Some(body) = command.stdin.clone() {
                        inner = self.text(&body, next);
                        transparent = true;
                    } else if file.is_none() && !args.iter().any(|word| word.text == "--version") {
                        self.uncertain = true;
                    }
                }
                "su" => {
                    if let Some(index) = args.iter().position(|word| word.text == "-c")
                        && let Some(script) = args.get(index + 1)
                    {
                        inner = self.text(&script.text, next);
                    }
                }
                "eval" => {
                    self.uncertain |= args.iter().any(|word| word.dynamic);
                    let text = join(args);
                    inner = self.text(&text, next);
                    transparent = true;
                }
                "trap" => {
                    if let Some(script) = args.iter().find(|word| !word.text.starts_with('-')) {
                        inner = self.text(&script.text, next);
                        transparent = true;
                    }
                }
                "strace" | "ltrace" => {
                    let start = skip_options(args, &["-o", "-e", "-p", "-s", "-u", "-E"]);
                    inner = self.argv(&args[start..], next);
                }
                "flock" => {
                    let start = skip_options(args, &["-w", "--timeout", "-E"]);
                    let rest = args.get(start + 1..).unwrap_or_default();
                    inner = match rest.first().map(|word| word.text.as_str()) {
                        Some("-c") => self.text(&join(&rest[1..]), next),
                        _ => self.argv(rest, next),
                    };
                }
                "parallel" => {
                    self.uncertain = true;
                    let start = skip_options(args, &["-j", "-n", "-P", "-S"]);
                    inner = self.argv(&args[start..], next);
                }
                "find" => {
                    let mut index = 0;
                    while index < args.len() {
                        if matches!(
                            args[index].text.as_str(),
                            "-exec" | "-execdir" | "-ok" | "-okdir"
                        ) {
                            let rest = &args[index + 1..];
                            let end = rest
                                .iter()
                                .position(|word| matches!(word.text.as_str(), ";" | "+"))
                                .unwrap_or(rest.len());
                            inner.extend(self.argv(&rest[..end], next));
                            index += end;
                        }
                        index += 1;
                    }
                    transparent = !inner.is_empty() && !find_writes(args);
                }
                "fd" | "fdfind" => {
                    if let Some(index) = args.iter().position(|word| {
                        matches!(word.text.as_str(), "-x" | "-X" | "--exec" | "--exec-batch")
                    }) {
                        inner = self.argv(&args[index + 1..], next);
                        transparent = true;
                    }
                }
                "rg" => {
                    if let Some(index) = args.iter().position(|word| word.text == "--pre") {
                        inner = self.argv(args.get(index + 1..index + 2).unwrap_or_default(), next);
                    }
                }
                "git" => inner = self.git_inner(args, next),
                _ => {}
            }
        }
        Node {
            command,
            inner,
            transparent,
        }
    }

    /// Commands git itself would run for this invocation.
    fn git_inner(&mut self, args: &[Word], depth: usize) -> Vec<Node> {
        let git = GitCall::new(args);
        for setting in &git.settings {
            let Some((key, value)) = setting.split_once('=') else {
                continue;
            };
            if key.strip_prefix("alias.") == Some(git.subcommand) {
                return match value.strip_prefix('!') {
                    Some(script) => self.text(script, depth),
                    None => {
                        let text = format!("git {value} {}", join(git.rest));
                        self.text(&text, depth)
                    }
                };
            }
        }
        let position = |names: &[&str]| {
            git.rest
                .iter()
                .position(|word| names.contains(&word.text.as_str()))
        };
        let script = match git.subcommand {
            "submodule" => position(&["foreach"]).map(|index| join(&git.rest[index + 1..])),
            "bisect" => position(&["run"]).map(|index| join(&git.rest[index + 1..])),
            "rebase" => position(&["-x", "--exec"])
                .and_then(|index| git.rest.get(index + 1))
                .map(|word| word.text.clone()),
            _ => None,
        };
        script.map_or_else(Vec::new, |script| self.text(&script, depth))
    }
}

pub(crate) struct GitCall<'a> {
    /// `-c key=value` style overrides given before the subcommand.
    pub settings: Vec<&'a str>,
    pub overrides_config: bool,
    pub subcommand: &'a str,
    pub rest: &'a [Word],
}

impl<'a> GitCall<'a> {
    pub fn new(args: &'a [Word]) -> Self {
        let mut settings = Vec::new();
        let mut overrides_config = false;
        let mut index = 0;
        while let Some(word) = args.get(index) {
            let text = word.text.as_str();
            if !text.starts_with('-') || matches!(text, "--version" | "--help") {
                break;
            }
            if text == "-c" {
                overrides_config = true;
                if let Some(value) = args.get(index + 1) {
                    settings.push(value.text.as_str());
                }
                index += 2;
                continue;
            }
            overrides_config |=
                text.starts_with("--config-env") || text.starts_with("--exec-path=");
            let takes_value = matches!(
                text,
                "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
            );
            index += if takes_value { 2 } else { 1 };
        }
        Self {
            settings,
            overrides_config,
            subcommand: args.get(index).map_or("", |word| word.text.as_str()),
            rest: args.get(index + 1..).unwrap_or_default(),
        }
    }
}

fn skip_options(args: &[Word], with_value: &[&str]) -> usize {
    let mut index = 0;
    while let Some(word) = args.get(index) {
        let text = word.text.as_str();
        if text == "--" {
            return index + 1;
        }
        if !text.starts_with('-') || text == "-" {
            break;
        }
        index += if with_value.contains(&text) { 2 } else { 1 };
    }
    index.min(args.len())
}

fn join(words: &[Word]) -> String {
    words
        .iter()
        .map(|word| word.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The program's file name, folded where the file system ignores case.
pub(crate) fn program_name(program: &str) -> String {
    let name = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    if cfg!(any(target_os = "macos", windows)) {
        let lower = name.to_lowercase();
        lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
    } else {
        name.to_owned()
    }
}

pub(crate) fn is_system_program(program: &str) -> bool {
    [
        "/bin/",
        "/sbin/",
        "/usr/bin/",
        "/usr/sbin/",
        "/usr/local/bin/",
        "/opt/homebrew/bin/",
    ]
    .iter()
    .any(|prefix| {
        program
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.contains('/'))
    })
}

pub(crate) fn is_safe_assignment(name: &str) -> bool {
    name.starts_with("LC_")
        || matches!(
            name,
            "RUST_LOG"
                | "RUST_BACKTRACE"
                | "CI"
                | "NO_COLOR"
                | "FORCE_COLOR"
                | "CLICOLOR"
                | "LANG"
                | "TERM"
                | "TZ"
                | "COLUMNS"
                | "LINES"
                | "CARGO_TERM_COLOR"
                | "NODE_ENV"
        )
}

pub(crate) fn is_device_path(candidate: &str) -> bool {
    matches!(
        candidate,
        "/dev/null" | "/dev/zero" | "/dev/stdin" | "/dev/stdout" | "/dev/stderr" | "/dev/tty"
    ) || candidate.starts_with("/dev/fd/")
        || candidate.starts_with("/dev/pts/")
        || (cfg!(windows) && candidate.eq_ignore_ascii_case("nul"))
}

pub(crate) fn writes_a_file(command: &Simple) -> bool {
    command
        .redirects
        .iter()
        .any(|redirect| redirect.writes() && !is_device_path(&redirect.target.text))
}

fn find_writes(args: &[Word]) -> bool {
    args.iter().any(|word| {
        matches!(
            word.text.as_str(),
            "-delete" | "-fprint" | "-fprint0" | "-fprintf" | "-fls"
        )
    })
}

/// Whether the command is known to change nothing. Unknown programs are never read-only.
///
/// Build tools (`cargo check`, `make`, `npm test`) write artifacts and run project code, and
/// `awk` can run commands from its script, so none of them qualify.
pub(crate) fn is_read_only(node: &Node) -> bool {
    let command = &node.command;
    if writes_a_file(command) || command.assigns.iter().any(|(k, _)| !is_safe_assignment(k)) {
        return false;
    }
    if node.transparent && !node.inner.is_empty() {
        return node.inner.iter().all(is_read_only);
    }
    if !node.inner.is_empty() {
        return false;
    }
    let Some(program) = command.words.first() else {
        return true;
    };
    if program.text.contains(['/', '\\']) && !is_system_program(&program.text) {
        return false;
    }
    let args: Vec<&str> = command.words[1..].iter().map(|w| w.text.as_str()).collect();
    let dynamic = command.words[1..].iter().any(|word| word.dynamic);
    let has = |flags: &[&str]| {
        args.iter()
            .any(|arg| flags.iter().any(|flag| arg_is_flag(arg, flag)))
    };
    let positionals = || args.iter().filter(|arg| !arg.starts_with('-')).count();
    match program_name(&program.text).as_str() {
        "ls" | "cat" | "head" | "tail" | "wc" | "pwd" | "echo" | "printf" | "true" | "false"
        | "test" | "[" | "[[" | "which" | "whoami" | "id" | "uname" | "basename" | "dirname"
        | "realpath" | "readlink" | "stat" | "du" | "df" | "grep" | "egrep" | "fgrep" | "cut"
        | "tr" | "nl" | "tac" | "rev" | "column" | "comm" | "cmp" | "md5sum" | "shasum"
        | "sha1sum" | "sha256sum" | "md5" | "jq" | "cd" | "type" | "seq" | "sleep" | "nproc"
        | "ps" | "hexdump" | "od" | "strings" | "printenv" | ":" | "env" => true,
        "command" => args.first().is_some_and(|arg| matches!(*arg, "-v" | "-V")),
        "diff" => !has(&["--output"]),
        "file" => !has(&["-C", "--compile"]),
        "hostname" => args.is_empty(),
        "date" => !dynamic && !has(&["-s", "--set"]) && args.iter().all(|a| !is_digits(a)),
        "tree" => !dynamic && !has(&["-o"]),
        "sort" => !dynamic && !has(&["-o", "--output", "--compress-program"]),
        "uniq" => !dynamic && positionals() <= 1,
        "xxd" => !dynamic && !has(&["-r"]) && positionals() <= 1,
        "rg" => !dynamic && !has(&["--pre", "--hostname-bin"]),
        "fd" | "fdfind" => !dynamic && !has(&["-x", "-X", "--exec", "--exec-batch"]),
        "find" => !dynamic && !find_writes(&command.words[1..]),
        "sed" => !dynamic && is_printing_sed(&args),
        "git" => !dynamic && is_read_only_git(&command.words[1..]),
        "gh" => {
            !dynamic
                && matches!(
                    args.first(),
                    Some(&("pr" | "issue" | "run" | "release" | "repo"))
                )
                && matches!(
                    args.get(1),
                    Some(&("view" | "list" | "status" | "diff" | "checks"))
                )
        }
        "cargo" | "rustc" | "node" | "npm" | "python" | "python3" => {
            matches!(args.as_slice(), ["--version" | "-V"])
        }
        "go" => matches!(args.as_slice(), ["version"]),
        _ => false,
    }
}

fn arg_is_flag(arg: &str, flag: &str) -> bool {
    if flag.starts_with("--") {
        // Long options may be abbreviated, so any leading part of the name counts.
        let name = arg.split('=').next().unwrap_or(arg);
        return name.len() > 2 && flag.starts_with(name);
    }
    let letter = flag.trim_start_matches('-');
    arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(letter)
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|ch| ch.is_ascii_digit())
}

/// Only `sed -n '<lines>p'`: other scripts can write files or run commands.
fn is_printing_sed(args: &[&str]) -> bool {
    let mut args = args.iter();
    if args.next() != Some(&"-n") {
        return false;
    }
    let Some(script) = args.next() else {
        return false;
    };
    script.strip_suffix('p').is_some_and(|range| {
        range
            .chars()
            .all(|ch| ch.is_ascii_digit() || matches!(ch, ',' | '$' | ' '))
    }) && args.all(|arg| !arg.starts_with('-'))
}

fn is_read_only_git(args: &[Word]) -> bool {
    let git = GitCall::new(args);
    if git.overrides_config {
        return false;
    }
    let rest: Vec<&str> = git.rest.iter().map(|word| word.text.as_str()).collect();
    let writes_output = rest
        .iter()
        .any(|arg| arg_is_flag(arg, "--output") || *arg == "--ext-diff" || *arg == "--textconv");
    let only = |allowed: &[&str]| rest.iter().all(|arg| allowed.contains(arg));
    match git.subcommand {
        "status" | "log" | "diff" | "show" | "blame" | "rev-parse" | "rev-list" | "ls-files"
        | "ls-tree" | "cat-file" | "describe" | "shortlog" | "merge-base" | "name-rev" => {
            !writes_output
        }
        "grep" => !rest
            .iter()
            .any(|arg| arg.starts_with("-O") || arg.starts_with("--open-files-in-pager")),
        "branch" => only(&[
            "-a",
            "-r",
            "-v",
            "-vv",
            "--all",
            "--remotes",
            "--verbose",
            "--list",
            "--show-current",
            "--merged",
            "--no-merged",
            "--no-color",
        ]),
        "tag" => rest
            .first()
            .is_none_or(|first| matches!(*first, "-l" | "--list" | "-n")),
        "remote" => match rest.first() {
            None => true,
            Some(&("-v" | "--verbose")) => rest.len() == 1,
            Some(&"get-url") => true,
            Some(_) => false,
        },
        "stash" => matches!(rest.first(), Some(&("list" | "show"))) && !writes_output,
        "worktree" => matches!(rest.first(), Some(&"list")),
        "reflog" => rest
            .first()
            .is_none_or(|first| *first == "show" || first.starts_with('-')),
        "config" => is_config_read(&rest),
        "--version" => true,
        _ => false,
    }
}

pub(crate) fn is_config_read(rest: &[&str]) -> bool {
    rest.iter().any(|arg| {
        matches!(
            *arg,
            "--get" | "--get-all" | "--get-regexp" | "--list" | "-l" | "get" | "list"
        )
    })
}

/// Commands that destroy data or stop processes and machines.
pub(crate) fn is_destructive(command: &Simple) -> bool {
    let Some(program) = command.words.first() else {
        return false;
    };
    let name = program_name(&program.text);
    let args = &command.words[1..];
    let flags = Flags::new(&name, args);
    match name.as_str() {
        "rm" => {
            let dynamic = args.iter().any(|word| word.dynamic);
            (flags.has("r") && flags.has("f")) || (dynamic && flags.has("r"))
        }
        "find" => args.iter().any(|word| word.text == "-delete"),
        "dd" | "shutdown" | "reboot" | "halt" | "poweroff" | "mkfs" => true,
        "chmod" => flags.has("R") && args.iter().any(|word| word.text == "777"),
        "kill" => args
            .iter()
            .any(|word| matches!(word.text.as_str(), "-9" | "-KILL" | "-SIGKILL")),
        _ => name.starts_with("mkfs."),
    }
}

/// Option flags, with short clusters split and aliases of the same option unified.
struct Flags(Vec<String>);

impl Flags {
    fn new(name: &str, args: &[Word]) -> Self {
        let mut flags = Vec::new();
        for word in args {
            let text = word.text.as_str();
            if text == "--" {
                break;
            }
            if let Some(long) = text.strip_prefix("--") {
                flags.push(canonical_long(name, long));
            } else if let Some(cluster) = text.strip_prefix('-') {
                for letter in cluster.chars() {
                    let letter = if name == "rm" && letter == 'R' {
                        'r'
                    } else {
                        letter
                    };
                    flags.push(letter.to_string());
                }
            } else if name == "git" && text.len() > 1 && text.starts_with('+') {
                flags.push("f".into());
            }
        }
        Self(flags)
    }

    fn has(&self, flag: &str) -> bool {
        self.0.iter().any(|found| found == flag)
    }
}

fn canonical_long(name: &str, long: &str) -> String {
    let abbreviates = |full: &str| !long.is_empty() && full.starts_with(long);
    match name {
        "rm" if abbreviates("recursive") => "r".into(),
        "rm" if abbreviates("force") => "f".into(),
        "git" if long == "force" || long == "mirror" => "f".into(),
        "chmod" if abbreviates("recursive") => "R".into(),
        _ => long.to_owned(),
    }
}

/// A command reduced to what a deny entry compares: program, options and operands.
struct Shape {
    name: String,
    flags: Flags,
    operands: Vec<String>,
}

impl Shape {
    fn new(words: &[Word]) -> Option<Self> {
        let (program, args) = words.split_first()?;
        let name = program_name(&program.text);
        let mut operands = Vec::new();
        let args = if name == "git" {
            let git = GitCall::new(args);
            if !git.subcommand.is_empty() {
                operands.push(git.subcommand.to_owned());
            }
            git.rest
        } else {
            args
        };
        let flags = Flags::new(&name, args);
        let mut options_done = false;
        for word in args {
            if !options_done && word.text == "--" {
                options_done = true;
            } else if options_done || !word.text.starts_with('-') {
                operands.push(normalize_operand(&word.text));
            }
        }
        Some(Self {
            name,
            flags,
            operands,
        })
    }
}

/// `//`, `/.`, `/*` and `/usr/..` all name the root directory.
fn normalize_operand(operand: &str) -> String {
    if !operand.starts_with('/') {
        return operand.to_owned();
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in operand.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    if parts.last() == Some(&"*") {
        parts.pop();
    }
    format!("/{}", parts.join("/"))
}

/// Whether a `deny_commands` entry names this command, however it is spelled.
pub(crate) fn matches_entry(entry: &str, command: &Simple) -> bool {
    let needle = shell::parse(entry);
    let Some(needle_words) = needle.commands.first().map(|c| c.words.as_slice()) else {
        return false;
    };
    let same_run = needle_words.len() > 1
        && command.words.windows(needle_words.len()).any(|window| {
            window
                .iter()
                .zip(needle_words)
                .all(|(a, b)| a.text == b.text)
        });
    if same_run {
        return true;
    }
    let (Some(needle), Some(found)) = (Shape::new(needle_words), Shape::new(&command.words)) else {
        return false;
    };
    if needle.name != found.name || !needle.flags.0.iter().all(|flag| found.flags.has(flag)) {
        return false;
    }
    if found.name == "git" && needle.operands.first() != found.operands.first() {
        return needle.operands.is_empty();
    }
    let mut operands = found.operands.iter();
    needle
        .operands
        .iter()
        .all(|wanted| operands.any(|operand| operand == wanted))
}

/// The text allow rules are matched against: exactly what was written, minus quoting.
pub(crate) fn render(command: &Simple) -> String {
    let mut parts: Vec<String> = command.words.iter().map(|word| word.text.clone()).collect();
    for redirect in command.redirects.iter().filter(|r| r.writes()) {
        if !is_device_path(&redirect.target.text) {
            parts.push(format!("{} {}", redirect.op, redirect.target.text));
        }
    }
    parts.join(" ")
}

/// Every spelling deny and ask rules are matched against.
pub(crate) fn rule_forms(command: &Simple) -> Vec<String> {
    let mut forms = vec![render(command)];
    let words: Vec<&str> = command.words.iter().map(|w| w.text.as_str()).collect();
    if let Some((program, args)) = words.split_first() {
        let name = program_name(program);
        let mut plain = vec![name.as_str()];
        plain.extend_from_slice(args);
        forms.push(plain.join(" "));
        if name == "git" {
            let git = GitCall::new(&command.words[1..]);
            let mut bare = vec!["git", git.subcommand];
            bare.extend(git.rest.iter().map(|word| word.text.as_str()));
            forms.push(bare.join(" "));
        }
    }
    forms
}
