/**
 * A recorded turn and the snapshot the server would send after it: the item list follows
 * crates/ocode-server/src/transcript.rs. All content is invented.
 */
import type { SessionDetail, SessionEvent } from "../../contract/types";

type Body = SessionEvent extends infer E ? (E extends SessionEvent ? Omit<E, "seq" | "task_id"> : never) : never;

const usage = {
  context_window: 200000,
  used_tokens: 5400,
  free_tokens: 194600,
  auto_compact: true,
  auto_compact_at: 156000,
  buffer_tokens: 44000,
  estimated: false,
  categories: [{ key: "messages", label: "Messages", tokens: 900 }],
};
const snapshot = {
  input_tokens: 10,
  output_tokens: 5,
  cache_read_tokens: 0,
  estimated_cost_usd: 0,
  max_tokens: 1000,
  max_cost_usd: 5,
};

export const start: SessionDetail = {
  id: "c-1",
  title: "New session",
  cwd: "/work/app",
  provider: "claude",
  model: "sonnet",
  effort: "high",
  mode: "approve",
  agent: null,
  updated_at: 1,
  message_count: 0,
  running: false,
  compacting: false,
  needs_approval: false,
  seq: 100,
  items: [],
  pending_approvals: [],
  todos: [],
  context: null,
};

const bodies: Body[] = [
  { type: "user.message", text: "Fix the login bug", steered: false },
  { type: "turn.started" },
  { type: "session.renamed", title: "Fix the login bug" },
  { type: "thinking.delta", text: "The handler " },
  { type: "thinking.delta", text: "compares seconds." },
  { type: "thinking.done", duration_ms: 2100 },
  { type: "agent.delta", text: "I will " },
  { type: "agent.delta", text: "read it." },
  { type: "agent.message", text: "" },
  { type: "tool.call", call_id: "a", name: "read_file", input: { path: "src/login.rs" } },
  { type: "tool.result", call_id: "a", content: "fn login() {}", is_error: false },
  { type: "todos.updated", items: [{ id: "1", text: "Fix it", status: "in_progress" }] },
  { type: "tool.call", call_id: "b", name: "shell", input: { command: "git push" } },
  { type: "approval.request", request_id: "r1", category: "git_push", description: "push", command: "git push", tool: "shell", rule_preview: null },
  { type: "approval.resolved", request_id: "r1", decision: "deny" },
  { type: "tool.result", call_id: "b", content: "denied", is_error: true },
  { type: "user.message", text: "Also add a test", steered: true },
  { type: "tool.call", call_id: "c", name: "shell", input: { command: "cargo test" } },
  { type: "tool.output", call_id: "c", chunk: "running 1 test\n" },
  { type: "tool.output", call_id: "c", chunk: "ok\n" },
  { type: "compaction.started", trigger: "auto", tokens_before: 160000 },
  { type: "compaction.completed", trigger: "auto", tokens_before: 160000, tokens_after: 20000, summary: "so far" },
  { type: "context.usage", usage },
  { type: "mode.changed", mode: "bypass" },
  { type: "agent.delta", text: "Done" },
  { type: "agent.message", text: "Done: the check used seconds." },
  { type: "checkpoint.created", id: 3 },
  { type: "turn.completed", stop: "completed", duration_ms: 9000, snapshot },
  { type: "error", code: "rename_failed", message: "no" },
];

export const log: SessionEvent[] = bodies.map(
  (body, index) => ({ ...body, seq: 101 + index, task_id: "c-1" }) as SessionEvent,
);

export const end: SessionDetail = {
  ...start,
  title: "Fix the login bug",
  mode: "bypass",
  seq: 100 + bodies.length,
  todos: [{ id: "1", text: "Fix it", status: "in_progress" }],
  context: usage,
  items: [
    { kind: "user", id: "i1", text: "Fix the login bug", steered: false },
    { kind: "thinking", id: "i2", text: "The handler compares seconds.", duration_ms: 2100 },
    { kind: "assistant", id: "i3", text: "I will read it." },
    { kind: "tool", id: "i4", call_id: "a", name: "read_file", input: { path: "src/login.rs" }, status: "done", output: "", result: "fn login() {}" },
    { kind: "tool", id: "i5", call_id: "b", name: "shell", input: { command: "git push" }, status: "error", output: "", result: "denied" },
    { kind: "user", id: "i6", text: "Also add a test", steered: true },
    { kind: "tool", id: "i7", call_id: "c", name: "shell", input: { command: "cargo test" }, status: "error", output: "running 1 test\nok\n", result: "interrupted" },
    { kind: "compaction", id: "i8", status: "done", trigger: "auto", tokens_before: 160000, tokens_after: 20000, summary: "so far" },
    { kind: "assistant", id: "i9", text: "Done: the check used seconds." },
    { kind: "error", id: "i10", code: "rename_failed", message: "no" },
  ],
};
