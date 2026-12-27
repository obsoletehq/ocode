# ocode production plan

Goal: take ocode from a headless pre-release to a coding agent people can use every day, with a
polished UI, a Claude plan login that needs no API key, visible thinking, auto-compaction and a
true bypass mode.

Languages: new code is Rust (core, CLI, server, desktop shell) or TypeScript (web UI). No new code in
Blood: ocode only calls the external `blood-browser` tool, and that glue gets fixes, not features.

## Phases

1. Foundation: shared types, config keys, stubs, pinned toolchain.
2. Features: nine parallel tracks (table below).
3. Integration: merge, full tests, live checks.
4. Design: reference research, then `docs/DESIGN.md`.
5. UI: web app embedded in the binary (`ocode ui`) and a thin desktop shell.
6. Verification in a real browser and on the desktop, then fixes.

## Tracks and file ownership

A track edits only its own paths. Anything else goes through the integrator.

| Track | Delivers | Owns |
| --- | --- | --- |
| foundation | contracts below, stubs, toolchain | everything, before the others start |
| claude | Claude plan provider | `crates/ocode-claude` |
| llm | thinking requests, effort, model list, provider presets | `crates/ocode-llm` except `compaction.rs` |
| context | context accounting, LLM compaction | `ocode-llm/src/compaction.rs`, `ocode-runtime/src/context.rs` |
| policy | permission modes, compound command safety | `crates/ocode-policy`, `ocode-tools/src/tools/exec.rs` |
| server | HTTP and WebSocket API, session hub | `crates/ocode-server` |
| mcp | MCP client over stdio and streamable HTTP | `crates/ocode-mcp` |
| loop | agent loop, chat engine, interrupt, parallel reads, hooks | `ocode-runtime/src/{agent,chat,runner,approval,hooks}.rs` |
| cli | terminal chat, `auth`, `ui`, installer | `crates/ocode-cli`, `install.sh`, `README.md` |
| workspace | diffs, checkpoints, CI and release workflows | `crates/ocode-git`, `.github` |

## Contracts

### Permission modes (`ocode_core::PolicyMode`)

| Mode | Behaviour |
| --- | --- |
| `plan` | read-only tools; edits and mutating commands are denied |
| `ask` | asks before every edit and every command that is not known to be read-only |
| `safe` | default, as today: workspace edits pass, risky actions ask |
| `bypass` | never asks, for anything, including `ask` rules, web, computer use and PR creation |

`deny` rules and `deny_commands` still refuse in `bypass` unless `ignore_deny_on_bypass` is set.
A refusal is not a question. The mode can change while a session is running.
`PolicyEngine::mode()` and `PolicyEngine::set_mode(PolicyMode)` take `&self`. Use `mode()`, not
`config.policy.mode`, for anything decided while a session runs.

An allow rule covers a compound command only when every segment is allowed on its own.

### Protocol v2 events (added to `ocode_protocol::Event`)

For chat, `task_id` equals the session id.

- `turn.started {task_id}`
- `turn.completed {task_id, stop, duration_ms, snapshot}`
- `user.message {task_id, text}`
- `thinking.delta {task_id, text}`, `thinking.done {task_id, duration_ms}`
- `tool.output {task_id, call_id, chunk}`
- `context.usage {task_id, usage: ContextUsage}`
- `compaction.started {task_id, trigger, tokens_before}`
- `compaction.completed {task_id, trigger, tokens_before, tokens_after, summary}`
- `mode.changed {task_id, mode}`, `model.changed {task_id, model}`
- `todos.updated {task_id, items}`
- `subagent.status {task_id, agent_id, goal, status}`
- `session.renamed {task_id, title}`

`stop` is `ocode_core::AgentStop` (`completed`, `max_steps`, `paused_budget`, `cancelled`,
`awaiting_input`, `failed`); todo items are `ocode_core::TodoItem`. Live tool output goes through
`ToolContext::output`.

`tool.call` gains nothing; `approval.request` gains optional `tool` and `rule_preview`.

### Context usage (`ocode_core::ContextUsage`)

`{context_window, used_tokens, free_tokens, auto_compact, auto_compact_at, buffer_tokens, estimated, categories}`
with `categories: [{key, label, tokens}]`. Keys: `messages`, `mcp_tools`, `system_tools`,
`system_prompt`, `skills`, `mcp_instructions`. When the provider reported real usage for the last
request, scale to it and set `estimated: false`.

### Config additions

```toml
[runtime]
auto_compact = true
auto_compact_tokens = 0        # 0 = compaction_trigger_ratio of the window

[roles.worker]
effort = "medium"              # off | low | medium | high | max
show_thinking = true

[providers.claude]
dialect = "claude_cli"         # no api_key_env, no base_url
cli_bin = "claude"

[mcp.servers.github]
command = "npx"                # or url = "https://..."
args = []
env = {}
enabled = true

[[hooks.pre_tool]]             # also post_tool, session_start, stop
matcher = "shell"
command = "./check.sh"
```

A project config is untrusted input: MCP servers and hooks that come from a project file run only
after the user trusted that project. They are loaded into `Config::project_mcp` and
`Config::project_hooks`, never into `mcp` and `hooks`; get the runnable set from
`Config::mcp_servers(trusted)` and `Config::effective_hooks(trusted)`, with `trusted` from
`ocode_config::trust::is_config_trusted(root, &config)`. `trust::trust(root)` records a hash of
both sections, so editing them asks again. A project file cannot set `cli_bin`.

### Claude plan provider

ocode starts the official, unmodified `claude` binary the user installed and signed in to. Login is
`claude auth login`, status is `claude auth status`. ocode never reads, stores, prints or forwards
Claude credentials, never calls Anthropic endpoints with a subscription token and never imitates the
Claude Code client. `ANTHROPIC_API_KEY` is removed from the child environment so the plan is used.

### Chat engine

`ChatSession` drives either the native loop or the Claude CLI behind one interface:

- `send(&mut self, input: &str) -> Result<AgentStop>`
- `handle(&self) -> ChatHandle` where `ChatHandle: Clone + Send + Sync` has `interrupt()`,
  `steer(text)`, `set_mode(PolicyMode)`, `mode()`
- `set_model(&mut self, provider: &str, model: &str, effort: Option<Effort>) -> Result<()>`
- `compact(&mut self, instructions: Option<&str>) -> Result<CompactionOutcome>`,
  `context_usage(&self) -> ContextUsage`, `messages(&self) -> &[Message]`

The Claude side is `ocode_claude::ClaudeSession`; `ClaudeSession::control()` returns a cloneable
handle that changes mode or steers while `run_turn` holds the session.

An interrupt ends the turn, keeps the session usable and leaves a valid transcript: every tool call
has a result.

### HTTP API (`ocode-server`, `ocode ui`)

Binds to `127.0.0.1` only. Checks `Host` and `Origin`. A one-time token in the URL fragment is
exchanged for an `HttpOnly; SameSite=Strict` cookie at `POST /api/auth`.

| Method and path | Purpose |
| --- | --- |
| `GET /api/state` | version, project, providers, modes, defaults |
| `GET /api/sessions`, `POST /api/sessions` | list, create `{cwd?, provider?, model?, effort?, mode?, agent?}` |
| `GET`, `PATCH`, `DELETE /api/sessions/{id}` | transcript, rename or change model, effort, mode; delete |
| `POST /api/sessions/{id}/messages` | `{text}`; steers when a turn is running |
| `POST /api/sessions/{id}/interrupt`, `/compact` | stop, compact |
| `GET /api/sessions/{id}/context`, `/diff` | context usage, workspace diff |
| `GET /api/sessions/{id}/checkpoints`, `POST .../checkpoints/{cid}/restore` | rewind |
| `POST /api/approvals/{request_id}` | `{decision}` |
| `GET /api/models`, `GET /api/files?cwd=&q=` | model picker, `@` completion |
| `GET /api/auth/providers`, `POST /api/auth/claude/login` | sign-in state, start the CLI login |
| `GET`, `PATCH /api/settings` | config values, never secrets |
| `GET /api/ws?session={id}&after={seq}` | sequenced events with replay |

Errors are `{error: {code, message}}`.

## Definition of done

`cargo fmt --all --check`, clippy with `-D warnings` and all tests pass; each feature has a test that
fails without it; each feature was used in the running app, not only in tests.

## Later (not scheduled)

Ideas the project owner wants kept in mind. Do not start them without an explicit request.

- Browser control: the agent drives an isolated Chrome over the DevTools Protocol, from Rust. Needs images in tool results.
- Computer use on macOS: per-app permission, background operation, blocked sensitive actions, instant stop.
- Control of the user's own Chrome through an extension.
