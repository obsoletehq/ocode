import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createRef } from "react";
import { beforeAll, describe, expect, it, vi } from "vitest";
import type { TranscriptHandle } from "../contract/components";
import type { Item, SessionDetail, SessionEvent } from "../contract/types";
import { createApi } from "../api/http";
import { createMockBackend } from "../mock";
import { createApp } from "../store/app";
import { AppContext } from "../store/context";
import { applyEvent, applySnapshot } from "../store/reducer";
import { start } from "../store/fixtures/turn";
import { TooltipProvider } from "../ui";
import { buildModel, countWork, findItems } from "./model";
import { Transcript } from "./Transcript";
import { lineDiff, toolDiff, toolInfo } from "./tools";

type Body = SessionEvent extends infer E ? (E extends SessionEvent ? Omit<E, "seq" | "task_id"> : never) : never;

const tool = (id: string, name: string, input: unknown, extra: Partial<Extract<Item, { kind: "tool" }>> = {}): Item => ({
  kind: "tool", id, call_id: id, name, input, status: "done", output: "", result: "ok", ...extra,
});
const user = (id: string, text: string, steered = false): Item => ({ kind: "user", id, text, steered });
const answer = (id: string, text: string): Item => ({ kind: "assistant", id, text });

const model = (items: Item[], extra: Partial<Parameters<typeof buildModel>[0]> = {}) =>
  buildModel({ items, running: false, turns: {}, cwd: "/work", marked: new Set(), ledgers: new Map(), held: new Set(), ...extra });

const work: Item[] = [
  user("i1", "Do it"),
  answer("i2", "Looking."),
  tool("i3", "read_file", { path: "a.ts" }),
  tool("i4", "Read", { file_path: "/work/a.ts" }),
  tool("i5", "search_text", { pattern: "x" }),
  user("i6", "also b", true),
  tool("i7", "Edit", { file_path: "/work/src/b.ts", old_string: "a\n", new_string: "b\n" }),
  tool("i8", "shell", { command: "pnpm test" }, { status: "error", result: "boom" }),
  answer("i9", "Done."),
];

describe("model", () => {
  it("folds the work of a finished turn into the ledger and keeps the user's words out of it", () => {
    const built = model(work);
    expect(built.blocks.map((block) => block.kind)).toEqual(["user", "ledger", "user", "answer", "footer"]);
    expect(countWork(work, "/work")).toEqual({ read: 1, edited: 1, commands: 1, web: 0, subagents: 0, failed: 1 });
    const footer = built.blocks.at(-1)!;
    expect(footer.kind === "footer" && footer.files).toEqual([{ path: "src/b.ts", additions: 1, deletions: 1 }]);
    expect(built.files.get("b.ts")).toBe("src/b.ts");
  });

  it("shows every step, with reads grouped, while running, held or without a final text", () => {
    const kinds = ["user", "answer", "group", "user", "tool", "tool", "answer"];
    expect(model(work, { running: true }).blocks.map((block) => block.kind)).toEqual(kinds);
    expect(model(work, { held: new Set(["i1"]) }).blocks.map((block) => block.kind)).toEqual([...kinds, "footer"]);
    expect(model(work.slice(0, -1)).blocks.map((block) => block.kind)).not.toContain("ledger");
  });

  it("does not fold a stopped turn and notes how it ended", () => {
    const turns = { i1: { stop: "cancelled" as const, durationMs: 48_000, snapshot: {} as never } };
    const kinds = model(work, { turns }).blocks.map((block) => block.kind);
    expect(kinds).not.toContain("ledger");
    expect(kinds.at(-1)).toBe("end");
  });

  it("finds text in items that are folded away", () => {
    expect(findItems(work, "PNPM")).toEqual(["i8"]);
    expect(findItems(work, "")).toEqual([]);
  });
});

describe("tools", () => {
  it("reads both families and sends the unexpected to other", () => {
    expect(toolInfo({ name: "Bash", input: { command: "ls" } }).kind).toBe("run");
    expect(toolInfo({ name: "exec_cmd", input: { cmd: ["ls", "-l"] } }).object).toBe("ls -l");
    for (const input of [null, 7, "text", [], { path: 3 }])
      expect(toolInfo({ name: "read_file", input }).kind).toBe("other");
    expect(toolInfo({ name: "mcp__docs__search", input: {} })).toMatchObject({ object: "search", server: "docs" });
    expect(toolInfo({ name: "constructor", input: {} }).object).toBe("constructor");
  });

  it("computes diffs from the input", () => {
    expect(lineDiff("a\nb\nc", "a\nB\nc").map((row) => `${row.kind[0]}${row.content}`)).toEqual(["ca", "rb", "aB", "cc"]);
    const patch = tool("t", "apply_patch", { path: "x", unified_diff: "--- a/x\n+++ b/x\n@@ -1 +1,2 @@\n-a\n+b\n+c\n" });
    expect(toolDiff(patch as never)).toMatchObject({ additions: 2, deletions: 1 });
    expect(toolDiff(tool("w", "Write", { file_path: "x", content: "1\n2\n" }) as never)).toMatchObject({ additions: 2 });
    const huge = "x\n".repeat(3000);
    expect(toolDiff(tool("h", "edit", { path: "x", oldString: huge, newString: "y\n".repeat(3000) }) as never)).toMatchObject({ additions: 3000, deletions: 3000 });
  });
});

// jsdom has no layout: an 800 px window over 40 px blocks.
beforeAll(() => {
  const height = function (this: HTMLElement) {
    return this.getAttribute("role") === "log" ? 800 : 40;
  };
  Object.defineProperties(HTMLElement.prototype, {
    offsetWidth: { configurable: true, get: () => 720 },
    clientWidth: { configurable: true, get: () => 720 },
    offsetHeight: { configurable: true, get: height },
    clientHeight: { configurable: true, get: height },
  });
  HTMLElement.prototype.scrollTo = function (this: HTMLElement, options?: ScrollToOptions | number) {
    this.scrollTop = typeof options === "object" ? (options.top ?? 0) : 0;
    this.dispatchEvent(new Event("scroll"));
  } as HTMLElement["scrollTo"];
});

/** The transcript over a mock server holding `items`, with a way to send events. */
async function mount(items: Item[] = [], running = false) {
  const backend = createMockBackend({ scenario: "empty" });
  const app = createApp({ api: createApi(backend.fetch, () => {}), socket: backend.socket, token: null });
  const detail: SessionDetail = { ...start, items, running, seq: 0 };
  let state = applySnapshot(undefined, detail);
  const commit = () => app.store.setState((current) => ({ sessions: { ...current.sessions, [detail.id]: state }, summaries: { ...current.summaries, [detail.id]: state.summary } }));
  commit();
  const emit = (...events: Body[]) =>
    act(async () => {
      for (const event of events) state = applyEvent(state, { ...event, seq: state.seq + 1, task_id: detail.id } as SessionEvent, Date.now());
      commit();
    });
  const onOpenFile = vi.fn();
  const handle = createRef<TranscriptHandle>();
  const view = render(
    <AppContext.Provider value={app}>
      <TooltipProvider>
        <Transcript ref={handle} sessionId={detail.id} onOpenFile={onOpenFile} />
      </TooltipProvider>
    </AppContext.Provider>,
  );
  return { ...view, emit, onOpenFile, handle, id: detail.id };
}

// Each test gets its own session id: view state is kept per session.
let session = 0;
const fresh = () => {
  start.id = `t-${(session += 1)}`;
};

describe("Transcript", () => {
  it("replays a turn: steps while it runs, then the answer with its ledger", async () => {
    fresh();
    const { emit, container, onOpenFile } = await mount();
    await emit(
      { type: "turn.started" },
      { type: "user.message", text: "Fix the queue" },
      { type: "thinking.delta", text: "Reading the handler first." },
    );
    expect(screen.getByText(/^Thinking/, { selector: "button span" })).toBeTruthy();
    await emit(
      { type: "thinking.done", duration_ms: 12_000 },
      { type: "tool.call", call_id: "a", name: "shell", input: { command: "pnpm test" } },
      { type: "tool.output", call_id: "a", chunk: "\u001b[32m✓ ok\u001b[0m <img src=x onerror=alert(1)>\n50%\r100%\n" },
    );
    expect(screen.getByText("Thought for 12s")).toBeTruthy();
    expect(screen.getByText("Running")).toBeTruthy();
    const output = screen.getByRole("region", { name: "Output of pnpm test" });
    expect(output.textContent).toBe("✓ ok <img src=x onerror=alert(1)>\n100%\n");
    expect(container.querySelector("img")).toBeNull();
    await emit(
      { type: "tool.result", call_id: "a", content: "1 passed", is_error: false },
      { type: "tool.call", call_id: "b", name: "edit", input: { path: "src/q.ts", oldString: "a", newString: "b" } },
      { type: "tool.result", call_id: "b", content: "ok", is_error: false },
      { type: "agent.delta", text: "The queue works." },
      { type: "turn.completed", stop: "completed", duration_ms: 134_000, snapshot: {} as never },
    );
    await screen.findByText("The queue works.", { selector: "p:not([class])" });
    const ledger = screen.getByRole("button", { name: /Worked for 2m 14s/ });
    expect(ledger.textContent).toContain("1 edited");
    expect(screen.queryByText("Ran")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /q\.ts/ }));
    expect(onOpenFile).toHaveBeenCalledWith("src/q.ts");
    fireEvent.click(ledger);
    expect(screen.getByText("Ran")).toBeTruthy();
    expect(screen.getByText("Finished. 1 file edited. The queue works.")).toBeTruthy();
  });

  it("opens a failed command at its last lines and tells denied from failed", async () => {
    fresh();
    const { emit } = await mount([], true);
    await emit(
      { type: "tool.call", call_id: "a", name: "shell", input: { command: "make" } },
      { type: "tool.result", call_id: "a", content: Array.from({ length: 214 }, (_, at) => `e${at + 1}`).join("\n"), is_error: true },
      { type: "tool.call", call_id: "b", name: "shell", input: { command: "git push" } },
      { type: "approval.request", request_id: "r", category: "git_push", description: "", command: "git push", tool: "shell", rule_preview: null },
    );
    expect(screen.getByText("Failed")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Show all 214 lines" })).toBeTruthy();
    expect(screen.getByRole("region", { name: "Output of make" }).textContent).not.toContain("e202\n");
    expect(screen.getByText("Waiting for you")).toBeTruthy();
    await emit({ type: "approval.resolved", request_id: "r", decision: "deny" }, { type: "tool.result", call_id: "b", content: "denied", is_error: true });
    expect(screen.getByText("Denied")).toBeTruthy();
    expect(screen.getByText("by you")).toBeTruthy();
  });

  it("shows notices, compaction and steering", async () => {
    fresh();
    const { emit } = await mount([user("i1", "Go")], true);
    await emit(
      { type: "user.message", text: "and tests", steered: true },
      { type: "compaction.started", trigger: "auto", tokens_before: 156_000 },
    );
    expect(screen.getByText("Added while working")).toBeTruthy();
    expect(screen.getByText("Compacting the context")).toBeTruthy();
    await emit(
      { type: "compaction.completed", trigger: "auto", tokens_before: 156_000, tokens_after: 21_000, summary: "So far" },
      { type: "error", code: "turn_failed", message: "429 rate limit reached" },
      { type: "turn.completed", stop: "failed", duration_ms: 3000, snapshot: {} as never },
    );
    expect(screen.getByRole("button", { name: "Context compacted 156K to 21K" })).toBeTruthy();
    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain("The provider's limit is reached.");
    expect(within(alert).getByRole("button", { name: "Try again" })).toBeTruthy();
  });

  it("renders only what is near the screen of a session with thousands of items", async () => {
    fresh();
    const items = Array.from({ length: 1500 }, (_, at) => [
      user(`i${at * 3 + 1}`, `question ${at}`),
      tool(`i${at * 3 + 2}`, "shell", { command: `run ${at}` }, { result: "x\n".repeat(at === 1499 ? 50_000 : 1) }),
      answer(`i${at * 3 + 3}`, `answer ${at}`),
    ]).flat();
    const began = performance.now();
    const { container, handle } = await mount(items);
    expect(container.querySelectorAll("[data-key]").length).toBeLessThan(80);
    expect(performance.now() - began).toBeLessThan(4000);
    expect(container.textContent!.length).toBeLessThan(5000);
    act(() => handle.current!.scrollToItem("i2"));
    await waitFor(() => expect(container.textContent).toContain("run 0"));
  });

  it("follows the end, and never pulls back a reader who moved up", async () => {
    fresh();
    const { emit } = await mount([user("i1", "Go")], true);
    const log = screen.getByRole("log");
    let height = 5000;
    Object.defineProperty(log, "scrollHeight", { configurable: true, get: () => height });
    await emit({ type: "agent.delta", text: "one " });
    expect(log.scrollTop).toBe(5000);
    // No scroll event yet: the next delta may land before the browser delivers it.
    log.scrollTop = 1000;
    height = 6000;
    await emit({ type: "agent.delta", text: "two" });
    expect(log.scrollTop).toBe(1000);
    expect(screen.getByRole("button", { name: "Latest" })).toBeTruthy();
    fireEvent.keyDown(window, { code: "End" });
    expect(log.scrollTop).toBe(6000);
    expect(screen.queryByRole("button", { name: "Latest" })).toBeNull();
  });

  it("finds in the session and opens the ledger that hides the match", async () => {
    fresh();
    await mount(work);
    fireEvent.keyDown(window, { code: "KeyF", metaKey: true, shiftKey: true });
    const input = screen.getByRole("searchbox");
    fireEvent.change(input, { target: { value: "pnpm" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(await screen.findByText("boom")).toBeTruthy();
    expect(screen.getByText("1 of 1")).toBeTruthy();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(screen.queryByRole("searchbox")).toBeNull();
  });
});
