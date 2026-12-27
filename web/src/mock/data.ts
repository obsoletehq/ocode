/** Invented sample data for the mock server. Nothing here comes from a real project. */
import type { Diff, Item, SessionDetail, ContextUsage, Summary } from "../contract/types";

export const ORBIT = "/home/sam/work/orbit-api";
export const PAPER = "/home/sam/work/paper-site";

export function context(used: number): ContextUsage {
  const window = 200_000;
  return {
    context_window: window,
    used_tokens: used,
    free_tokens: window - used,
    auto_compact: true,
    auto_compact_at: 156_000,
    buffer_tokens: 44_000,
    estimated: false,
    categories: [
      { key: "messages", label: "Messages", tokens: used - 21_600 },
      { key: "system_tools", label: "System tools", tokens: 12_400 },
      { key: "mcp_tools", label: "MCP tools", tokens: 5_100 },
      { key: "system_prompt", label: "System prompt", tokens: 4_100 },
    ],
  };
}

type Seed = Omit<SessionDetail, "seq" | keyof Summary> & Partial<Summary> & Pick<Summary, "id" | "title">;

function session(now: number, ago: number, seed: Seed): SessionDetail {
  return {
    cwd: ORBIT,
    provider: "claude",
    model: "sonnet",
    effort: "high",
    mode: "approve",
    agent: null,
    updated_at: now - ago * 60_000,
    message_count: seed.items.length,
    running: false,
    compacting: false,
    needs_approval: seed.pending_approvals.length > 0,
    seq: 1,
    ...seed,
  };
}

const quiet = { pending_approvals: [], todos: [], context: context(31_000) };

const retries: Item[] = [
  { kind: "user", id: "i1", text: "Move webhook retries behind a queue so a slow receiver cannot block the API. Keep @src/webhooks/deliver.ts as the entry point.", steered: false },
  { kind: "thinking", id: "i2", text: "The handler retries inline, so one slow receiver holds the request. A queue keeps the response fast.", duration_ms: 4200 },
  { kind: "assistant", id: "i3", text: "I'll read the delivery code and its tests first." },
  { kind: "tool", id: "i4", call_id: "c1", name: "read_file", input: { path: "src/webhooks/deliver.ts" }, status: "done", output: "", result: "export async function deliver(event: Event) { /* … */ }" },
  { kind: "tool", id: "i5", call_id: "c2", name: "search_text", input: { pattern: "deliver(" }, status: "done", output: "", result: "src/routes/events.ts:41" },
  { kind: "tool", id: "i6", call_id: "c3", name: "edit", input: { path: "src/webhooks/deliver.ts", oldString: "await send(event);", newString: "await queue.push(event);" }, status: "done", output: "", result: "ok" },
  { kind: "tool", id: "i7", call_id: "c4", name: "shell", input: { command: "pnpm test webhooks" }, status: "done", output: "", result: "14 passed" },
  { kind: "assistant", id: "i8", text: "Retries now run from a queue. The API answers as soon as the event is stored, and a failing receiver is retried five times with backoff.\n\n- `deliver.ts` only enqueues\n- `queue.ts` owns the retry schedule\n\nAll 14 webhook tests pass." },
];

export function seedSessions(now: number): SessionDetail[] {
  return [
    session(now, 1, {
      id: "c-queue",
      title: "Move retries behind a queue",
      running: true,
      items: [
        { kind: "user", id: "i1", text: "Add a changelog entry for the queue and run the whole test suite.", steered: false },
        { kind: "assistant", id: "i2", text: "I'll add the entry, then run the tests." },
        { kind: "tool", id: "i3", call_id: "q1", name: "edit", input: { path: "CHANGELOG.md", oldString: "## Unreleased", newString: "## Unreleased\n\n- Webhook retries run from a queue." }, status: "done", output: "", result: "ok" },
        { kind: "tool", id: "i4", call_id: "q2", name: "shell", input: { command: "pnpm test" }, status: "running", output: "✓ webhooks (14)\n✓ events (22)\n", result: null },
      ],
      pending_approvals: [],
      todos: [
        { id: "1", text: "Add a changelog entry", status: "done" },
        { id: "2", text: "Run the whole test suite", status: "in_progress" },
        { id: "3", text: "Summarise the change", status: "pending" },
      ],
      context: context(75_600),
    }),
    session(now, 9, {
      id: "c-push",
      title: "Publish the release branch",
      mode: "ask",
      running: true,
      items: [
        { kind: "user", id: "i1", text: "Commit the fix and push it to the release branch.", steered: false },
        { kind: "tool", id: "i2", call_id: "p1", name: "shell", input: { command: "git push origin release/2.4" }, status: "running", output: "", result: null },
      ],
      pending_approvals: [
        { request_id: "a-push", category: "git_push", description: "git push sends commits to a remote", command: "git push origin release/2.4", tool: "shell", rule_preview: "allow shell: git push origin *" },
      ],
      todos: [],
      context: context(22_000),
    }),
    session(now, 24, { id: "c-retries", title: "Webhook retries block the API", items: retries, ...quiet }),
    session(now, 180, {
      id: "c-limit",
      title: "Rate limit the public endpoints",
      mode: "bypass",
      items: [
        { kind: "user", id: "i1", text: "Add a rate limit to every public endpoint.", steered: false },
        { kind: "assistant", id: "i2", text: "Each public route now has a token bucket of 60 requests per minute." },
      ],
      ...quiet,
    }),
    session(now, 2 * 1440, {
      id: "c-flaky",
      title: "Find the flaky login test",
      items: [
        { kind: "user", id: "i1", text: "The login test fails one run in ten. Why?", steered: false },
        { kind: "assistant", id: "i2", text: "The test compares timestamps with millisecond precision. Freeze the clock in the test." },
      ],
      ...quiet,
    }),
    session(now, 55, {
      id: "c-dark",
      title: "Dark theme for the docs",
      cwd: PAPER,
      items: [
        { kind: "user", id: "i1", text: "Give the documentation a dark theme.", steered: false },
        { kind: "assistant", id: "i2", text: "The theme follows the system setting and can be switched in the header." },
      ],
      ...quiet,
    }),
    session(now, 3 * 1440, {
      id: "c-ru",
      title: "Проверить ссылки на странице цен",
      cwd: PAPER,
      items: [
        { kind: "user", id: "i1", text: "Проверь все ссылки на странице цен.", steered: false },
        { kind: "assistant", id: "i2", text: "I checked 31 links. Two point to a removed page; both are fixed." },
      ],
      ...quiet,
    }),
  ];
}

export const diff: Diff = {
  is_repo: true,
  base: { type: "head" },
  total_files: 2,
  additions: 3,
  deletions: 1,
  truncated: false,
  files: [
    {
      path: "src/webhooks/deliver.ts",
      old_path: null,
      status: "modified",
      untracked: false,
      binary: false,
      old_mode: "100644",
      new_mode: "100644",
      additions: 1,
      deletions: 1,
      truncated: false,
      hunks: [
        {
          old_start: 12,
          old_lines: 3,
          new_start: 12,
          new_lines: 3,
          header: "export async function deliver",
          lines: [
            { kind: "context", content: "  const stored = await store(event);", old_line: 12, new_line: 12, no_newline: false },
            { kind: "removed", content: "  await send(stored);", old_line: 13, new_line: null, no_newline: false },
            { kind: "added", content: "  await queue.push(stored);", old_line: null, new_line: 13, no_newline: false },
            { kind: "context", content: "}", old_line: 14, new_line: 14, no_newline: false },
          ],
        },
      ],
    },
    {
      path: "CHANGELOG.md",
      old_path: null,
      status: "modified",
      untracked: false,
      binary: false,
      old_mode: "100644",
      new_mode: "100644",
      additions: 2,
      deletions: 0,
      truncated: false,
      hunks: [
        {
          old_start: 1,
          old_lines: 1,
          new_start: 1,
          new_lines: 3,
          header: "",
          lines: [
            { kind: "context", content: "## Unreleased", old_line: 1, new_line: 1, no_newline: false },
            { kind: "added", content: "", old_line: null, new_line: 2, no_newline: false },
            { kind: "added", content: "- Webhook retries run from a queue.", old_line: null, new_line: 3, no_newline: false },
          ],
        },
      ],
    },
  ],
};
