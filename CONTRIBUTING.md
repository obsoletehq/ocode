# Contributing to ocode

ocode is a headless coding agent harness written in Rust. It runs locally, edits the workspace directly, and streams its work as NDJSON. Contributions are welcome: small, tested, reviewable changes land fastest.

## Before you start

- Rust 1.99 or newer (the workspace uses edition 2024); `rust-toolchain.toml` pins 1.100.1.
- On Linux, install `mold`: `.cargo/config.toml` passes `-fuse-ld=mold` for both Linux targets. On macOS nothing extra is needed. Windows uses `rust-lld`.
- Optional CLI tools that ocode detects and uses when present: `rg`/`bgrep`, `fd`/`bfd`, `jq`/`jaq`/`bjq`, `ast-grep`, `difftastic`, `rtk`, `repomix`, `gh`.

## Setup and checks

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
```

Those three checks (build, test, clippy with warnings denied) are the bar. A change is ready when all of them pass locally.

## Where things live

| Path | What lives there |
| --- | --- |
| `crates/ocode-core` | Shared types: messages, tool specs, approval categories, budgets, modes, errors |
| `crates/ocode-config` | Two-layer TOML config (global + project `.ocode/config.toml`) and its schema |
| `crates/ocode-policy` | Permission rules, path canonicalization, command risk heuristics, env scrubbing |
| `crates/ocode-llm` | OpenAI and Anthropic adapters, SSE streaming, retries, context compaction |
| `crates/ocode-exec` | Process tree control, timeouts, truncation |
| `crates/ocode-tools` | Tool registry and built-in tools (`tools/`), web client, doctor, computer use |
| `crates/ocode-git` | Worktrees, branch merge strategy, diffs, `gh pr create`, snapshots |
| `crates/ocode-protocol` | Versioned NDJSON protocol: sequence numbers, replay, deltas |
| `crates/ocode-runtime` | Agent loop, chat sessions, profiles, subagents, prompts (`prompts/`), PR flow |
| `crates/ocode-cli` | The `ocode` binary and end-to-end evals (`tests/evals.rs`) |

## Making a change

### Adding a tool

1. Add a struct in `crates/ocode-tools/src/tools/` that implements `Tool` (a `spec` and an `execute`).
2. Register it in `register_builtins` in `crates/ocode-tools/src/tools/mod.rs`.
3. If the tool can reach paths or run commands, go through `authorize_path` or `authorize_command` so permission rules and approvals apply to it.
4. Add behaviour tests in `crates/ocode-tools/src/tests.rs`.
5. If the model should know about the tool by default, add a line to `crates/ocode-runtime/prompts/main.md`.

### Adding an LLM provider

Adapters live in `crates/ocode-llm/src` (`openai.rs` and `anthropic.rs` are the templates). Wire the new one into `crates/ocode-llm/src/lib.rs` and the provider schema in `crates/ocode-config/src/schema.rs`. A provider only names the environment variable that holds the key; keys never go into TOML or the repository.

### Adding a config key

Add the field to the matching struct in `crates/ocode-config/src/schema.rs`, keep `#[serde(default)]` and the struct's `Default` implementation. Project values override global ones through the existing merge, so no other code should read the file directly.

### Changing permissions or approvals

Risk categories live in `crates/ocode-core`; rule matching and evaluation live in `crates/ocode-policy`; approval prompts and chat commands live in `crates/ocode-cli/src/main.rs`. Rules are ordered wildcard lines (`allow shell: git push *`, `deny edit: protected/*`) and the last match wins.

### Changing the protocol

`crates/ocode-protocol` is versioned with `PROTOCOL_VERSION`. Bump the version whenever the wire shape changes and cover it with a round-trip test in that crate.

### Changing prompts

Prompts live in `crates/ocode-runtime/prompts/`. A prompt edit is a behaviour change: when it affects tool use or stopping behaviour, add or adjust an eval in `crates/ocode-cli/tests/evals.rs`.

## Tests

- Unit tests live beside the code in `#[cfg(test)] mod tests`.
- End-to-end evals in `crates/ocode-cli/tests/evals.rs` run the real binary against a mock OpenAI-compatible server, so no network or API key is needed.
- Every behaviour change comes with a test that fails before the change.
- Tests must not read a developer's real config or database: point `sessions_db` and the taste database at the temporary project, the way the eval helpers do.

## Style

- `cargo fmt --all`, and clippy clean with `-D warnings`.
- Match the surrounding code before inventing a new pattern, and reuse an existing helper at its second use.
- Comments only where the code cannot say the same thing; no `TODO` comments, work is tracked in issues.
- Propagate errors as `OcodeError`. `unwrap` only where absence is provably impossible.
- No new dependency unless it is the only honest way to do the job; say why in the pull request.

## Commits and pull requests

- Headlines name the behaviour: `feat: ...`, `fix: ...`, `docs: ...`, `chore: ...`, imperative, under 60 characters.
- One behaviour per commit. A fix, its test, and its doc line belong together.
- Running `cargo test --workspace` and clippy before you push is expected, not optional.
- Describe what changed and what you ran. State plainly anything you could not verify, for example a platform you could not build on.
- Never commit secrets, API keys, or machine-specific paths.

## Reporting bugs

Include:

- `ocode doctor` output.
- The command you ran, and the relevant config (without keys).
- For `ocode serve`, the task id and the NDJSON lines around the failure.

## License

ocode is licensed under GPL-3.0-only. By contributing you agree that your contribution is licensed under the same terms. No CLA is required.
