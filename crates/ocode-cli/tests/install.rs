//! install.sh against stubbed tools: nothing is downloaded or installed.
#![cfg(unix)]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn script() -> String {
    std::fs::read_to_string(repo().join("install.sh")).unwrap()
}

/// Runs `source` piped into `shell` with every external installer replaced by a logging stub.
fn run(shell: &str, source: &[u8], args: &[&str], os: &str) -> (bool, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let log = dir.path().join("log");
    std::fs::write(&log, "").unwrap();
    for name in [
        "cargo", "rustup", "curl", "brew", "sudo", "bash", "cc", "moli", "git",
    ] {
        let path = bin.join(name);
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho \"{name} $*\" >> \"{}\"\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let uname = bin.join("uname");
    std::fs::write(
        &uname,
        format!("#!/bin/sh\n[ \"$1\" = -m ] && echo x86_64 || echo {os}\n"),
    )
    .unwrap();
    std::fs::set_permissions(&uname, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = Command::new(shell)
        .arg("-s")
        .arg("--")
        .args(args)
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(source).unwrap();
    let output = child.wait_with_output().unwrap();
    (
        output.status.success(),
        std::fs::read_to_string(&log).unwrap(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn shells() -> Vec<&'static str> {
    ["/bin/sh", "/bin/dash"]
        .into_iter()
        .filter(|shell| Path::new(shell).exists())
        .collect()
}

#[test]
fn piped_install_builds_ocode_and_nothing_else() {
    for shell in shells() {
        let (ok, log, stderr) = run(shell, script().as_bytes(), &[], "Darwin");
        assert!(ok, "{shell}: {stderr}");
        assert_eq!(
            log,
            "rustup toolchain install 1.100.1 --profile minimal\n\
             rustup run 1.100.1 cargo install --locked --git \
             https://github.com/obsoletehq/ocode.git --force ocode-cli\n",
            "{shell}"
        );
    }
}

#[test]
fn optional_tools_are_installed_only_on_request() {
    let (ok, log, stderr) = run(
        "/bin/sh",
        script().as_bytes(),
        &["--with-optional"],
        "Darwin",
    );
    assert!(ok, "{stderr}");
    assert!(log.contains("brew install curl git"), "{log}");
}

#[test]
fn a_truncated_download_runs_nothing() {
    let source = script();
    let call = source.rfind("main \"$@\"").unwrap();
    // Every line boundary, and the middle of the final call.
    let cuts = source[..call]
        .match_indices('\n')
        .map(|(index, _)| index + 1)
        .chain([call + 2]);
    for cut in cuts {
        let (_, log, _) = run(
            "/bin/sh",
            &source.as_bytes()[..cut],
            &["--with-optional"],
            "Darwin",
        );
        assert_eq!(log, "", "cut at byte {cut}");
    }
}

#[test]
fn runs_from_a_checkout() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("crates/ocode-cli")).unwrap();
    std::fs::write(dir.path().join("crates/ocode-cli/Cargo.toml"), "").unwrap();
    std::fs::write(dir.path().join("install.sh"), script()).unwrap();
    let log = dir.path().join("log");
    for name in ["rustup", "cc"] {
        let path = dir.path().join(name);
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho \"$*\" >> \"{}\"\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let status = Command::new("/bin/sh")
        .arg(dir.path().join("install.sh"))
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let log = std::fs::read_to_string(log).unwrap();
    assert!(
        log.contains("cargo install --locked --path crates/ocode-cli"),
        "{log}"
    );
}

#[test]
fn the_pinned_toolchain_matches_the_repository() {
    let toolchain = std::fs::read_to_string(repo().join("rust-toolchain.toml")).unwrap();
    let pinned = script()
        .lines()
        .find_map(|line| line.strip_prefix("PINNED_TOOLCHAIN="))
        .map(str::to_owned)
        .unwrap();
    assert!(toolchain.contains(&format!("channel = \"{pinned}\"")));
}
