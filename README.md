# ocode

Headless coding agent harness written in Rust. Runs locally, edits the workspace directly, and streams its work as NDJSON.

<img width="1344" height="336" alt="obsolete-banner2" src="https://github.com/user-attachments/assets/be8a9c7b-0fbd-450f-87e9-697236a0d6ed" />

Two operating modes:

- **`direct`** (default) — answers, edits, and verification happen in the current workspace. No branches, no reviewers, no PR prompts.
- **`pr`** (opt-in via `--workflow pr` or `workflow.default_mode`) — work happens in an isolated `git worktree` (`ocode/<task-id>`), passes an independent reviewer with a fresh context, and only then proposes a pull request.

## Status

Pre-release (`0.1.0`). The workspace builds and the protocol is at `v1`; expect breaking changes to internal crate APIs until the first tag.

## Requirements

- Rust 1.99+ (edition 2024); `rust-toolchain.toml` pins 1.100.1
- Linux: `mold` as the configured linker (see `.cargo/config.toml`), or override the target rustflags
- Optional CLI tools, auto-detected and used when present: `rg`/`bgrep`, `fd`/`bfd`, `jq`/`jaq`/`bjq`, `ast-grep`, `difftastic`, `rtk`, `repomix`, `gh`, `curl-impersonate` for browser-fingerprinted HTTP in `web_fetch`, and `moli` or `blood-browser` for rendering JavaScript pages

## Install

From a checkout:

```sh
./install.sh
```

Or without a checkout:

```sh
curl -fsSL https://raw.githubusercontent.com/obsoletehq/ocode/main/install.sh | sh
```

The script detects macOS or Linux, installs Rust when missing, installs or updates `ocode` with `cargo install`, and installs the optional tools it knows how to fetch (`ripgrep`, `fd`, `jq`, `ast-grep`, `difftastic`, `gh`, `moli`, `blood-browser`, `curl-impersonate`). Set `OCODE_SKIP_OPTIONAL=1` to install only `ocode`.

## Build and test

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Crates

| Crate | Role |
| --- | --- |
| `ocode-core` | Shared types: messages, tool specs, budgets, modes, taste records, errors |
| `ocode-config` | Two-layer TOML config (global + project `.ocode/config.toml`) |
| `ocode-policy` | Path canonicalization, command risk categories, approvals, env scrubbing |
| `ocode-taste` | Two-layer taste graph (SQLite WAL index + mergeable JSONL log) |
| `ocode-llm` | OpenAI and Anthropic adapters, SSE streaming, retries, context compaction |
| `ocode-exec` | Process tree control, timeouts, RTK wrapper, head+tail truncation |
| `ocode-tools` | Tool registry, CLI autodetection, `doctor`, web fetch/search, computer use |
| `ocode-git` | Worktrees, branch merge strategy, `difft`, `gh pr create`, cleanup |
| `ocode-protocol` | NDJSON v1 protocol: sequence numbers, replay, delta backpressure |
| `ocode-runtime` | Agent loop, subagent pool, budgets, crash recovery, PR flow |
| `ocode-cli` | The `ocode` binary: `run`, `serve`, `status`, `cleanup`, `taste`, `doctor` |

## Usage

```sh
ocode doctor                  # tools, linkers, providers, CPU/RAM, platform permissions
ocode run "fix the flaky test" # run one task in direct mode
ocode run --workflow pr "..." # run through the worktree + reviewer flow
ocode serve                   # NDJSON protocol on stdin/stdout
ocode status                  # task journal
ocode cleanup --dry-run       # what would be removed
ocode taste pending           # taste nodes awaiting review
```

The project root defaults to the current directory; override it with `--project <path>`.

## Configuration

Config is two layers, merged with project keys winning:

- Global: `~/Library/Application Support/ocode/config.toml` (macOS), `~/.config/ocode/config.toml` (Linux), `%APPDATA%\ocode\config.toml` (Windows). `OCODE_HOME` overrides the root.
- Project: `.ocode/config.toml`, committed with the repository.

API keys are never stored in TOML. A provider only names the environment variable that holds the key:

```toml
[workflow]
default_mode = "direct"

[providers.openai]
kind = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"

[roles]
coordinator = { provider = "openai", model = "gpt-5" }
worker = { provider = "openai", model = "gpt-5-mini" }
reviewer = { provider = "openai", model = "gpt-5" }
```

Roles are routed independently: `coordinator`, `worker`, `reviewer`, `extractor`, `subagent`. Any OpenAI-compatible (`/chat/completions`) or Anthropic-compatible (`/messages`) endpoint works.

## Taste graph

Preferences are a graph, not a flat file: nodes carry type, scope, confidence, and edges (`refines`, `overrides`, `applies_to`, `caused_by`). Contradictions never erase history — a new node overrides the old one and lowers its confidence.

- Global, per device: `taste.db`
- Per project: `.ocode/taste.graph.jsonl` (committed, merge-friendly source of truth), `.ocode/taste.md` (human-readable export), `.ocode/local.db` (gitignored index, rebuilt from the JSONL)

Resolution order: explicit instruction in the current turn, then project, then global.

## Protocol

`ocode serve` speaks newline-delimited JSON over stdin/stdout, version `1`: requests in, `Event` messages out, each carry a monotonically increasing sequence number for replay and delta coalescing.

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request. It covers the workspace layout, how to add a tool or an LLM provider, the test bar, and commit conventions.

## License

GNU General Public License v3.0, version 3 only (`GPL-3.0-only`). The full text is in [LICENSE](LICENSE).

    This program is free software: you can redistribute it and/or modify
    it under the terms of the GNU General Public License as published by
    the Free Software Foundation, version 3 of the License.

    This program is distributed in the hope that it will be useful,
    but WITHOUT ANY WARRANTY; without even the implied warranty of
    MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
    GNU General Public License for more details.

    You should have received a copy of the GNU General Public License
    along with this program.  If not, see <https://www.gnu.org/licenses/>.
