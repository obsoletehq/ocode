# ocode UI API

The HTTP and WebSocket API of `ocode ui`, implemented in `crates/ocode-server`.

- Base URL: `http://127.0.0.1:{port}`. Only loopback is bound.
- Bodies are JSON (`Content-Type: application/json`), at most 2 MiB.
- Times named `updated_at` and `created_at` are Unix milliseconds. Durations are `*_ms`.

## Signing in

`ocode ui` prints `http://127.0.0.1:{port}/#token={token}`. The web app reads the fragment,
exchanges it, then removes it from the address bar (`history.replaceState`).

### `POST /api/auth`

```json
{"token": "4f0c…"}
```

`204` with `Set-Cookie: ocode_session_{port}=…; HttpOnly; SameSite=Strict; Path=/`.
The token works once. A request that already carries a valid cookie also gets `204`, so a reload
with the fragment still present is harmless. A wrong or used token is `401 unauthorized`.

Every other `/api` request needs the cookie. `Host` must be `127.0.0.1:{port}` or
`localhost:{port}`. `Origin`, when sent, must be `http://` plus one of those; it is required on
WebSocket upgrades.

## Errors

```json
{"error": {"code": "not_found", "message": "not found: chat session \"c-1\""}}
```

| Status | `code` | Meaning |
| --- | --- | --- |
| 400 | `invalid_request` | malformed body or query, unknown field, bad value |
| 400 | `config_error` | the configuration (file or requested change) is invalid |
| 401 | `unauthorized` | no or wrong cookie or token |
| 403 | `forbidden_host`, `forbidden_origin` | failed the loopback checks |
| 404 | `not_found` | no such session, checkpoint, approval or endpoint |
| 405 | `method_not_allowed` | |
| 409 | `busy` | the session is working; try again when it is idle |
| 409 | `conflict` | the state changed or a directory disappeared |
| 413 | `payload_too_large` | |
| 415 | `unsupported_media_type` | body is not `application/json` |
| 422 | `git_error` | |
| 500 | `internal` | |
| 502 | `provider_error`, `login_unavailable` | the model provider or `claude` CLI failed |
| 503 | `unavailable` | shutting down |

## Server state

### `GET /api/state`

```json
{
  "version": "0.1.0",
  "protocol_version": 2,
  "project": {"root": "/work/app", "name": "app", "branch": "main"},
  "git": {"available": true, "reason": null, "root": "/work/app", "branch": "main", "head": "4c2d…",
    "upstream": null, "ahead": 0, "behind": 0, "staged": 0, "unstaged": 1, "untracked": 0,
    "conflicted": 0, "operation": null, "linked_worktree": false},
  "providers": [{"name": "claude", "dialect": "claude_cli"}],
  "modes": ["plan", "ask", "safe", "bypass"],
  "efforts": ["off", "low", "medium", "high", "max"],
  "agents": [{"name": "build", "description": "…", "subagent": false}],
  "defaults": {"provider": "claude", "model": "sonnet", "effort": null, "mode": "safe", "auto_compact": true}
}
```

`git.operation`: `merge`, `rebase`, `cherry_pick`, `revert` or `null`.
`branch`, `defaults.provider`, `defaults.model` and `defaults.effort` may be `null`.

## Sessions

### Session summary

```json
{
  "id": "c-0f3a9b21cd",
  "title": "Fix the login bug",
  "cwd": "/work/app",
  "provider": "claude",
  "model": "sonnet",
  "effort": "high",
  "mode": "safe",
  "agent": null,
  "updated_at": 1798300000000,
  "message_count": 12,
  "running": false,
  "compacting": false,
  "needs_approval": false
}
```

`provider`, `model`, `effort`, `mode`, `cwd` and `agent` are remembered across restarts.

### `GET /api/sessions`

`{"sessions": [Summary]}`, newest first.

### `POST /api/sessions`

All fields optional; unknown fields are rejected.

```json
{"cwd": "/work/app", "provider": "claude", "model": "opus", "effort": "high", "mode": "ask", "agent": "build"}
```

`cwd` must be an absolute path to an existing directory (default: the project root). Its project
config supplies the other defaults; a directory inside the project without its own
`.ocode/config.toml` uses the project's. `201` with a session detail.

### `GET /api/sessions/{id}`

The session detail: the summary fields plus

```json
{
  "seq": 1798300000000123,
  "items": [],
  "pending_approvals": [],
  "todos": [{"id": "1", "text": "Read the code", "status": "in_progress"}],
  "context": {
    "context_window": 200000, "used_tokens": 5400, "free_tokens": 194600,
    "auto_compact": true, "auto_compact_at": 156000, "buffer_tokens": 44000,
    "estimated": false,
    "categories": [{"key": "messages", "label": "Messages", "tokens": 900}]
  }
}
```

In a context meter, show `free_tokens - buffer_tokens` (not below 0) as free space: the buffer
is kept in reserve for auto-compaction and is its own slice.

`seq` is the last event included. Connect the WebSocket with `after={seq}` to continue without
gaps or duplicates. `context` is `null` when the session cannot be started (for example its
directory is gone); the transcript is still returned.

#### Transcript items

`id` is unique within one snapshot and the events that follow it.

```json
{"kind": "user", "id": "i1", "text": "Fix the bug", "steered": false}
{"kind": "thinking", "id": "i2", "text": "The handler…", "duration_ms": 2100}
{"kind": "assistant", "id": "i3", "text": "I will read it."}
{"kind": "tool", "id": "i4", "call_id": "call_1", "name": "read_file", "input": {"path": "src/a.rs"},
 "status": "done", "output": "", "result": "fn main() {}"}
{"kind": "compaction", "id": "i5", "status": "done", "trigger": "auto",
 "tokens_before": 160000, "tokens_after": 20000, "summary": "…"}
{"kind": "error", "id": "i6", "code": "turn_failed", "message": "llm error: …"}
```

- `duration_ms` is `null` while thinking streams, or when unknown.
- Tool and compaction `status`: `running`, `done`, `error`. `output` is live output (last 64 KiB),
  kept only while the session stays in memory. `result` is `null` while running.
- A compaction loaded from disk may have `trigger` and token counts `null`. A compaction that
  could not shrink anything has `tokens_after == tokens_before` and says why in `summary`.
- `error` items are not persisted.

### `PATCH /api/sessions/{id}`

```json
{"title": "New name", "provider": "claude", "model": "opus", "effort": "max", "mode": "bypass"}
```

Returns the summary. `title` and `mode` apply at once, also during a turn. `provider`, `model` and
`effort` need an idle session, otherwise `409 busy` and nothing changes. Switching to `bypass`
does not answer questions that are already pending.

### `DELETE /api/sessions/{id}`

Interrupts, waits, deletes. `204`.

### `POST /api/sessions/{id}/messages`

```json
{"text": "Also add a test"}
```

`202 {"steered": false}` started a turn. `202 {"steered": true}`: a turn was running and the
message was added to it; if it arrives too late for that turn, a follow-up turn answers it.
`409 busy` while compacting or restoring.

### `POST /api/sessions/{id}/interrupt`

`200 {"interrupted": true}`. Stops the turn or compaction and denies its pending approvals.
`false` when the session was idle.

### `POST /api/sessions/{id}/compact`

```json
{"instructions": "keep the API decisions"}
```

The body is required; `{}` is fine. `202`; progress arrives as `compaction.started`,
`compaction.completed`, `context.usage`, or `error` with code `compaction_failed`.

### `GET /api/sessions/{id}/context`

The `context` object shown above.

### `GET /api/sessions/{id}/diff?base=&name=&checkpoint=`

Changes of the working tree (untracked files included) of the session's repository. `base` is
`head` (default, uncommitted changes), `branch` with `name` (since the merge base with it) or
`checkpoint` with `checkpoint={cid}`. Paths are relative to the repository root.

```json
{
  "is_repo": true,
  "base": {"type": "head"},
  "total_files": 1, "additions": 1, "deletions": 1, "truncated": false,
  "files": [{
    "path": "src/a.rs", "old_path": null, "status": "modified", "untracked": false,
    "binary": false, "old_mode": "100644", "new_mode": "100644",
    "additions": 1, "deletions": 1, "truncated": false,
    "hunks": [{
      "old_start": 1, "old_lines": 2, "new_start": 1, "new_lines": 2, "header": "fn main()",
      "lines": [
        {"kind": "removed", "content": "let a = 1;", "old_line": 1, "new_line": null, "no_newline": false},
        {"kind": "added", "content": "let a = 2;", "old_line": null, "new_line": 1, "no_newline": false},
        {"kind": "context", "content": "}", "old_line": 2, "new_line": 2, "no_newline": false}
      ]
    }]
  }]
}
```

`status`: `added`, `modified`, `deleted`, `renamed`, `type_changed`. Without a usable repository
the body is `{"is_repo": false, "reason": "…", "files": []}`.

### `GET /api/sessions/{id}/checkpoints`

A checkpoint of the files is taken before every turn in a git repository. Newest first; at most 50
are kept.

```json
{"checkpoints": [{"id": 3, "session": "c-0f3a9b21cd", "commit": "9a1b…", "label": "Fix the bug",
  "created_at_ms": 1798300000000, "head": "4c2d…", "skipped": []}]}
```

### `POST /api/sessions/{id}/checkpoints/{cid}/restore`

No body. Makes the files match the checkpoint. Ignored files, the git index, commits and the
conversation are not touched. The state before is saved as checkpoint `undo`.

```json
{"restored": ["src/a.rs"], "removed": ["new.txt"], "skipped": [{"path": "big.bin", "reason": "…"}], "undo": 4}
```

### `POST /api/sessions/{id}/revert`

Puts single files back to their content in `base` (default `{"type": "head"}`), deleting those it
lacks. Give both names of a renamed file.

```json
{"paths": ["src/a.rs"], "base": {"type": "checkpoint", "session": "c-0f3a9b21cd", "id": 3}}
```

The base may also be `{"type": "branch", "name": "main"}`. Returns the same shape as restore.

Restore and revert answer `409 busy` while any session in the same repository is working, and
`422 git_error` for a path outside the repository.

## Approvals

### `POST /api/approvals/{request_id}`

```json
{"decision": "approve"}
```

`decision`: `approve`, `approve_always` (also saves `rule_preview` to `.ocode/permissions`), or
`deny`. `204`. `404` when already answered, timed out or withdrawn.

## Models and files

### `GET /api/models?cwd=`

```json
{
  "default_role": "worker",
  "roles": [{"role": "worker", "provider": "claude", "model": "sonnet", "effort": "medium", "context_window": 200000}],
  "providers": [{"name": "claude", "dialect": "claude_cli", "ready": true, "models": [{"id": "sonnet", "display_name": "sonnet", "context_window": null}], "error": null}]
}
```

Listings are cached for 60 seconds. `ready` is `false` when the key variable is not set; `error`
says why a listing is missing. Configured models are always included.

### `GET /api/files?cwd=&q=&limit=`

Fuzzy path search for `@` completion. Honours `.gitignore`. `limit` defaults to 50, at most 200.

```json
{"files": [{"path": "src/main.rs", "is_dir": false}], "truncated": false}
```

## Sign-in to providers

### `GET /api/auth/providers`

```json
{
  "providers": [
    {"name": "openai", "dialect": "openai", "kind": "api_key", "api_key_env": "OPENAI_API_KEY", "key_set": true},
    {"name": "claude", "dialect": "claude_cli", "kind": "claude_cli", "api_key_env": null, "key_set": false}
  ],
  "claude": {
    "status": {"installed": true, "version": "2.1.0", "logged_in": false, "plan": null, "email": null},
    "error": null
  }
}
```

When the status cannot be read, `status` is `null` and `error` says why.

### `POST /api/auth/claude/login`

No body. Starts `claude auth login`, which opens its own browser page. `202`:

```json
{"state": "running", "message": null}
```

A second call while it runs returns the same status. ocode never reads the CLI's output or
credentials.

### `GET /api/auth/claude/login`

Poll this.

```json
{"login": {"state": "succeeded", "message": null}, "claude": {"status": {}, "error": null}}
```

`state`: `idle`, `running`, `succeeded`, `failed` (with `message`). A login is abandoned after
10 minutes.

### `POST /api/auth/claude/login/cancel`

`204`.

## Settings

### `GET /api/settings`

```json
{
  "settings": {
    "policy.mode": "safe",
    "runtime.auto_compact": true,
    "runtime.auto_compact_tokens": 0,
    "runtime.compaction_trigger_ratio": 0.78,
    "runtime.max_steps_per_task": 40,
    "budgets.max_tokens_per_task": 250000,
    "budgets.max_cost_usd_per_task": 5.0,
    "roles.worker.provider": "claude",
    "roles.worker.model": "sonnet",
    "roles.worker.effort": null,
    "roles.worker.show_thinking": true,
    "roles.worker.context_window": 200000,
    "roles.worker.max_tokens": 4096
  },
  "overridden_by_project": ["roles.worker.model"],
  "providers": [{"name": "openai", "dialect": "openai", "base_url": "https://api.openai.com/v1", "api_key_env": "OPENAI_API_KEY", "key_set": true}],
  "path": "/home/u/.config/ocode/config.toml"
}
```

`settings` holds effective values. Keys in `overridden_by_project` are set by the project file, so
changing them globally has no visible effect there. Key values are never returned.

### `PATCH /api/settings`

```json
{"changes": {"runtime.auto_compact": false, "roles.worker.effort": "high", "roles.worker.max_tokens": null}}
```

Writes the global config file (comments in it are not preserved). Only the keys listed above, and
the six role fields of any role, are accepted; `null` removes a key. The result must be a valid
config, otherwise nothing is written. Returns the same shape as `GET`. Idle sessions reread the
config on their next use.

## Project trust

MCP servers and hooks from a project's `.ocode/config.toml` run only after the user trusted them.

### `GET /api/trust?cwd=`

```json
{
  "cwd": "/work/app",
  "has_extensions": true,
  "trusted": false,
  "fingerprint": "b3…",
  "mcp_servers": [{"name": "db", "command": "npx", "args": ["server"], "env": {}, "url": null, "header_names": [], "enabled": true}],
  "hooks": [{"event": "pre_tool", "matcher": "shell", "command": "./check.sh", "timeout_ms": 60000}]
}
```

### `POST /api/trust`

```json
{"cwd": "/work/app", "fingerprint": "b3…"}
```

Send the `fingerprint` of what was shown. `409 conflict` if the file changed since. Returns the
same shape as `GET`.

## WebSocket

Server to client only; each message is one JSON object in a text frame. Send commands over HTTP.
The server pings every 20 seconds. On `1000` close or a lost connection, reconnect.

### Session list: `GET /api/ws`

The first message is the list, then changes:

```json
{"type": "sessions", "sessions": [Summary]}
{"type": "session.created", "session": Summary}
{"type": "session.updated", "session": Summary}
{"type": "session.deleted", "id": "c-0f3a9b21cd"}
```

Apply `session.created` and `session.updated` as upserts by `session.id`.

### One session: `GET /api/ws?session={id}&after={seq}`

If the server still has every event after `after`, they are replayed. Otherwise (no `after`, too
old, or the server or session was restarted) the first message is a snapshot that replaces all
client state:

```json
{"type": "snapshot", "seq": 1798300000000123, "session": SessionDetail}
```

Live events follow. Each carries `seq` (rising by 1; it does not start at 1), `type` and
`task_id` (the session id). Keep the last `seq` and pass it as `after` when reconnecting.
Text, thinking and tool output deltas are merged over about 30 ms.

| `type` | Other fields | Effect on the transcript |
| --- | --- | --- |
| `turn.started` | | the session is running |
| `user.message` | `text`, `steered?` | add a `user` item |
| `thinking.delta` | `text` | append to the open `thinking` item, or add one |
| `thinking.done` | `duration_ms` | set the duration, close the item |
| `agent.delta` | `text` | append to the open `assistant` item, or add one |
| `agent.message` | `text` | if `text` is not empty it is the whole message: replace the open item or add one. Close the item |
| `tool.call` | `call_id`, `name`, `input` | add a `tool` item, `running`; closes open items |
| `tool.output` | `call_id`, `chunk` | append to its `output` |
| `tool.result` | `call_id`, `content`, `is_error` | set `result` and `status` |
| `approval.request` | `request_id`, `category`, `description`, `command`, `tool`, `rule_preview` | add to `pending_approvals` |
| `approval.resolved` | `request_id`, `decision` (`approve`, `approve_always`, `deny`, `timeout`) | remove it |
| `compaction.started` | `trigger`, `tokens_before` | add a `compaction` item, `running` |
| `compaction.completed` | `trigger`, `tokens_before`, `tokens_after`, `summary` | complete it |
| `context.usage` | `usage` | replace `context` |
| `todos.updated` | `items` | replace `todos` |
| `subagent.status` | `agent_id`, `goal`, `status` | |
| `mode.changed` | `mode` | |
| `model.changed` | `model` | |
| `session.renamed` | `title` | |
| `checkpoint.created` | `id` (number) | |
| `budget.warning`, `budget.exceeded` | `snapshot` | |
| `turn.completed` | `stop`, `duration_ms`, `snapshot` | the session is idle; items still `running` become `error` |
| `error` | `code`, `message` | add an `error` item |

`stop`: `completed`, `max_steps`, `paused_budget`, `cancelled`, `awaiting_input`, `failed`.
`category`: `shell_destructive`, `shell_network`, `outside_worktree`, `git_push`, `pr_create`,
`web_access`, `computer_use`, `write_outside`, `permission_rule`.
`error` codes: `turn_failed`, `compaction_failed`, `model_unavailable`, `rename_failed`,
`session_deleted` (the stream then closes), `internal`.

A message sent too late for its turn is answered by a second `turn.started` …
`turn.completed` pair that follows the first.

## Static files

Everything outside `/api` serves the web app: embedded in the binary, or from the `assets`
directory during development. Paths without an extension that match no file return `index.html`.
Files whose names carry a content hash (`app-3f9a1c2b.js`) are cached as immutable; the rest are
revalidated by `ETag`. The content security policy allows no inline or remote scripts.

## Lifetime

A closed tab does not stop a turn. Sessions idle for 30 minutes with no subscriber are dropped
from memory and reload on demand. On Ctrl-C or SIGTERM running turns are interrupted and their
transcripts saved. A busy `port` falls back to a free one.
