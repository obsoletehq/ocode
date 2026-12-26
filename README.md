# ocode

A coding agent for the terminal, written in Rust. It reads and edits your project, runs commands
under a permission policy, and uses the model you choose: your Claude plan or an API key.

<img width="1344" height="336" alt="obsolete-banner2" src="https://github.com/user-attachments/assets/be8a9c7b-0fbd-450f-87e9-697236a0d6ed" />

Pre-release (`0.1.0`): expect breaking changes until the first tag.

## Quick start

```sh
curl -fsSL https://raw.githubusercontent.com/obsoletehq/ocode/main/install.sh | sh
ocode init          # choose a provider
cd your-project
ocode               # chat
ocode run "fix the flaky test"
```

The installer installs Rust with rustup when it is missing and builds `ocode` with the pinned
toolchain. It needs a C compiler and installs nothing else. To also install system packages
(Homebrew on macOS, if missing) and the optional third-party tools (`ripgrep`, `fd`, `jq`,
`ast-grep`, `difftastic`, `gh`, `moli`, `blood-browser`, `curl-impersonate`), ask for it:

```sh
curl -fsSL https://raw.githubusercontent.com/obsoletehq/ocode/main/install.sh | sh -s -- --with-optional
```

From a checkout, run `./install.sh`. On Linux a checkout build links with `mold` when present.

## Choosing a provider

`ocode init` writes the global config. `ocode auth status` shows what is available.

### Claude plan

Install Claude Code, sign in, and point ocode at it:

```sh
ocode auth login claude       # runs `claude auth login`
ocode init --provider claude
```

ocode starts the official, unmodified `claude` binary you installed. **ocode never sees your
credentials**: it does not read, store, print or forward them, never calls Anthropic endpoints with
a subscription token and does not imitate the Claude Code client. `ANTHROPIC_API_KEY` is removed
from the environment of that process, so your plan is used rather than an API key.

### API key

Export the key and tell ocode the **name** of the variable. Keys are never written to disk, and a
config file containing one is rejected.

```sh
export ANTHROPIC_API_KEY=...            # or OPENAI_API_KEY, OPENROUTER_API_KEY, ...
ocode init --provider anthropic         # or openai, openrouter, custom
```

`custom` takes any OpenAI-compatible endpoint (`--base-url`, `--model`, `--key-env`).

## Chat

```
model · effort · mode · context used · cost
› your message
```

- Answers stream as Markdown with highlighted code. Thinking streams dimmed and collapses to
  `Thought for 4s`. Tool calls show status, duration, a tail of live output and diffs for edits.
- Type while the agent works and press Enter to steer it. Ctrl-C interrupts the turn; twice at the
  prompt exits.
- Alt-Enter, Ctrl-J or a trailing `\` starts a new line. Up and Ctrl-R search history. Tab completes
  slash commands and `@files`.
- Shift-Tab cycles `ask`, `safe` and `plan` (and `bypass` once you have chosen it).
- `NO_COLOR` is respected. With piped input or output there is no line editor and no escape code.

| Command | Does |
| --- | --- |
| `/help` | list commands |
| `/model [provider/model]` | show or switch the model |
| `/effort [off\|low\|medium\|high\|max]` | thinking effort |
| `/mode [plan\|ask\|safe\|bypass]`, `/plan`, `/bypass` | permission mode |
| `/context` | what fills the context window and when it auto-compacts |
| `/compact [instructions]` | summarise older turns now |
| `/diff`, `/undo`, `/redo` | inspect and rewind the work tree (git repositories) |
| `/new`, `/sessions`, `/resume`, `/rename`, `/delete`, `/clear` | sessions |
| `/mcp`, `/login`, `/exit` | MCP servers, Claude sign-in, leave |

## Permission modes

Choose with `--mode`, `/mode` or `policy.mode`.

| Mode | Behaviour |
| --- | --- |
| `plan` | read-only; edits and mutating commands are denied |
| `ask` | asks before every edit and every command not known to be read-only |
| `safe` | default: workspace edits pass, risky actions ask |
| `bypass` | never asks (`--bypass`, alias `--dangerously-skip-permissions`) |

`deny` rules and `deny_commands` still refuse in `bypass` unless `ignore_deny_on_bypass` is set.
An approval prompt is answered with a letter and Enter. Without a terminal, ocode refuses instead of
asking.

## Scripting

```sh
ocode run "explain this crate" --output-format json
git diff | ocode run            # the prompt comes from standard input
ocode run --continue "and the tests?"
```

`--output-format` is `text`, `json` (one result object) or `stream-json` (one event per line, then
the result). `run` and `chat` take `--mode`, `--bypass`, `--model provider/model` and `--effort`.

| Exit code | Meaning |
| --- | --- |
| 0 | completed, or waiting for your answer |
| 1 | failed |
| 2 | invalid command line |
| 3 | setup or configuration needed |
| 4 | budget exceeded |
| 5 | step limit reached |
| 130 | interrupted |

`ocode run --workflow pr` works in an isolated `git worktree`, has a fresh reviewer check the result
and then proposes a pull request (`--yes` opens it without asking).

## Other commands

| Command | Does |
| --- | --- |
| `ocode ui [--port N] [--no-open]` | web interface on `127.0.0.1` |
| `ocode session list\|show\|rename\|delete\|export\|import` | saved chats |
| `ocode trust` | allow this project's MCP servers and hooks, after showing them |
| `ocode mcp list` | configured MCP servers and whether they connect |
| `ocode completions bash\|zsh\|fish\|powershell\|elvish` | shell completions |
| `ocode doctor` | tools, providers, system resources |
| `ocode serve` | NDJSON protocol on stdin and stdout |
| `ocode status`, `ocode cleanup --dry-run` | task journal and leftover worktrees |
| `ocode taste pending\|review\|export\|materialize` | learned preferences |

## Configuration

Two TOML layers, project keys winning:

- Global: `~/Library/Application Support/ocode/config.toml` (macOS), `~/.config/ocode/config.toml`
  (Linux), `%APPDATA%\ocode\config.toml` (Windows). `OCODE_HOME` overrides the directory.
- Project: `.ocode/config.toml`.

```toml
[providers.anthropic]
dialect = "anthropic"               # openai | anthropic | claude_cli
base_url = "https://api.anthropic.com/v1"
api_key_env = "ANTHROPIC_API_KEY"   # the variable's name, never the key

[providers.claude]
dialect = "claude_cli"              # no base_url, no key
cli_bin = "claude"                  # global config only

[roles.worker]                      # the model you chat with
provider = "anthropic"
model = "claude-sonnet-5-6"
effort = "medium"                   # off | low | medium | high | max
show_thinking = true
context_window = 200000
max_tokens = 16384

[policy]
mode = "safe"
rules = ["allow shell: git push *", "deny edit: protected/*"]

[runtime]
auto_compact = true
auto_compact_tokens = 0             # 0 = compaction_trigger_ratio of the window
max_steps_per_task = 40

[budgets]
max_tokens_per_task = 250000
max_cost_usd_per_task = 5.0

[mcp.servers.example]
command = "npx"                     # or url = "https://..."
args = []

[[hooks.pre_tool]]                  # also post_tool, session_start, stop
matcher = "shell"
command = "./check.sh"
```

Other roles, `coordinator`, `reviewer`, `extractor` and `subagent`, are routed independently.

A project file is untrusted input: its MCP servers and hooks run only after `ocode trust`, and
changing them asks again.

Project instructions are read from `AGENTS.md`.

## Contributing

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the layout and conventions.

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
