/**
 * One session's state and the pure event reducer. It follows the table in docs/API.md and
 * crates/ocode-server/src/transcript.rs, so that applying a log equals the snapshot.
 */
import type { SessionView, TurnEnd } from "../contract/store";
import type {
  Approval,
  ContextUsage,
  Item,
  SessionDetail,
  SessionEvent,
  Summary,
  TodoItem,
  ToolItem,
  UserItem,
} from "../contract/types";

const MAX_TOOL_OUTPUT = 64 * 1024;
const CHANGING_TOOLS = new Set([
  "edit",
  "write_file",
  "apply_patch",
  "Edit",
  "MultiEdit",
  "Write",
  "shell",
  "exec_cmd",
  "Bash",
]);

export interface SessionState extends Omit<SessionView, "connection"> {
  seq: number;
  ids: readonly string[];
  items: Readonly<Record<string, Item>>;
  /** Number of the next item id, mirroring the server's counter. */
  next: number;
  /** The assistant or thinking item that still receives deltas. */
  open: string | null;
  approvals: readonly Approval[];
  todos: readonly TodoItem[];
  context: ContextUsage | null;
  /** The user item that started the running turn. */
  turnUser: string | null;
  /** Messages sent and not yet announced by the server. */
  pending: readonly UserItem[];
}

export function emptySession(summary: Summary): SessionState {
  return {
    summary,
    loaded: false,
    gone: false,
    seq: 0,
    ids: [],
    items: {},
    next: 1,
    open: null,
    approvals: [],
    todos: [],
    context: null,
    turnStartedAt: null,
    turnUser: null,
    turns: {},
    startedAt: {},
    refusals: {},
    approvalItems: {},
    subagents: {},
    budget: null,
    timedOut: false,
    changes: 0,
    checkpoints: 0,
    pending: [],
  };
}

export function summaryOf(detail: SessionDetail): Summary {
  const {
    seq: _seq,
    items: _items,
    pending_approvals: _approvals,
    todos: _todos,
    context: _context,
    ...summary
  } = detail;
  return summary;
}

/** A snapshot replaces all server state; what only this tab knows is carried over. */
export function applySnapshot(previous: SessionState | undefined, detail: SessionDetail): SessionState {
  const items: Record<string, Item> = {};
  const ids: string[] = [];
  let highest = 0;
  for (const item of detail.items) {
    items[item.id] = item;
    ids.push(item.id);
    highest = Math.max(highest, Number(item.id.slice(1)) || 0);
  }
  const last = detail.items.at(-1);
  const open =
    detail.running &&
    last &&
    (last.kind === "assistant" || (last.kind === "thinking" && last.duration_ms === null))
      ? last.id
      : null;
  const users = detail.items.filter((item): item is UserItem => item.kind === "user");
  const announced = new Set(users.slice(-3).map((item) => item.text));
  const base = previous ?? emptySession(summaryOf(detail));
  const next: SessionState = {
    ...base,
    summary: summaryOf(detail),
    loaded: true,
    gone: false,
    seq: detail.seq,
    ids,
    items,
    next: highest + 1,
    open,
    approvals: detail.pending_approvals,
    todos: detail.todos,
    context: detail.context,
    turnStartedAt: detail.running ? base.turnStartedAt : null,
    turnUser: users.filter((item) => !item.steered).at(-1)?.id ?? null,
    approvalItems: {},
    pending: base.pending.filter((item) => !announced.has(item.text)),
    changes: base.changes + 1,
  };
  for (const approval of next.approvals) link(next, approval);
  return next;
}

/** `record.approvalItems[request] = tool item`, matched as docs/DESIGN.md section 8 says. */
function link(state: SessionState, approval: Approval): void {
  for (let index = state.ids.length - 1; index >= 0; index -= 1) {
    const item = state.items[state.ids[index] ?? ""];
    if (item?.kind !== "tool" || item.status !== "running") continue;
    if (approval.tool && item.name !== approval.tool) continue;
    const input = (item.input ?? {}) as Record<string, unknown>;
    const target = input.command ?? input.cmd ?? input.path ?? input.file_path;
    if (approval.command && typeof target === "string" && target !== approval.command) continue;
    state.approvalItems = { ...state.approvalItems, [approval.request_id]: item.id };
    return;
  }
}

function add(state: SessionState, item: Item): void {
  state.items = { ...state.items, [item.id]: item };
  state.ids = [...state.ids, item.id];
  state.next += 1;
}

function put(state: SessionState, item: Item): void {
  state.items = { ...state.items, [item.id]: item };
}

function newId(state: SessionState): string {
  return `i${state.next}`;
}

function openItem(state: SessionState): Item | undefined {
  return state.open ? state.items[state.open] : undefined;
}

function findLast<T extends Item>(state: SessionState, matches: (item: Item) => item is T): T | undefined {
  for (let index = state.ids.length - 1; index >= 0; index -= 1) {
    const item = state.items[state.ids[index] ?? ""];
    if (item && matches(item)) return item;
  }
  return undefined;
}

function runningTool(state: SessionState, callId: string): ToolItem | undefined {
  return findLast(
    state,
    (item): item is ToolItem => item.kind === "tool" && item.status === "running" && item.call_id === callId,
  );
}

/** Closes what can no longer change: the turn is over. */
function settle(state: SessionState): void {
  state.open = null;
  for (const id of state.ids) {
    const item = state.items[id];
    if (item?.kind === "tool" && item.status === "running") {
      put(state, { ...item, status: "error", result: item.result ?? "interrupted" });
    } else if (item?.kind === "compaction" && item.status === "running") {
      put(state, { ...item, status: "error" });
    }
  }
}

function patchSummary(state: SessionState, patch: Partial<Summary>): void {
  state.summary = { ...state.summary, ...patch };
}

/** Pure. Events at or below `state.seq` are ignored; the caller handles gaps. */
export function applyEvent(previous: SessionState, event: SessionEvent, now: number): SessionState {
  if (event.seq <= previous.seq) return previous;
  const state: SessionState = { ...previous, seq: event.seq };
  switch (event.type) {
    case "turn.started":
      state.turnStartedAt = now;
      state.turnUser = null;
      state.budget = null;
      patchSummary(state, { running: true });
      // The message that starts a turn may be announced first.
      {
        const last = state.items[state.ids.at(-1) ?? ""];
        if (last?.kind === "user" && !last.steered) state.turnUser = last.id;
      }
      break;
    case "user.message": {
      state.open = null;
      const id = newId(state);
      const steered = event.steered ?? false;
      add(state, { kind: "user", id, text: event.text, steered });
      const index = state.pending.findIndex((item) => item.text === event.text);
      if (index >= 0) state.pending = state.pending.filter((_, at) => at !== index);
      if (!steered) state.turnUser = id;
      state.timedOut = false;
      break;
    }
    case "thinking.delta": {
      const open = openItem(state);
      if (open?.kind === "thinking" && open.duration_ms === null) {
        put(state, { ...open, text: open.text + event.text });
      } else {
        const id = newId(state);
        state.open = id;
        state.startedAt = { ...state.startedAt, [id]: now };
        add(state, { kind: "thinking", id, text: event.text, duration_ms: null });
      }
      break;
    }
    case "thinking.done": {
      const open = openItem(state);
      if (open?.kind === "thinking") put(state, { ...open, duration_ms: event.duration_ms });
      state.open = null;
      break;
    }
    case "agent.delta": {
      const open = openItem(state);
      if (open?.kind === "assistant") {
        put(state, { ...open, text: open.text + event.text });
      } else {
        const id = newId(state);
        state.open = id;
        add(state, { kind: "assistant", id, text: event.text });
      }
      break;
    }
    case "agent.message": {
      const open = openItem(state);
      if (open?.kind === "assistant") {
        if (event.text) put(state, { ...open, text: event.text });
      } else if (event.text) {
        add(state, { kind: "assistant", id: newId(state), text: event.text });
      }
      state.open = null;
      break;
    }
    case "tool.call": {
      state.open = null;
      const id = newId(state);
      state.startedAt = { ...state.startedAt, [id]: now };
      add(state, {
        kind: "tool",
        id,
        call_id: event.call_id,
        name: event.name,
        input: event.input,
        status: "running",
        output: "",
        result: null,
      });
      break;
    }
    case "tool.output": {
      const tool = runningTool(state, event.call_id);
      if (tool) put(state, { ...tool, output: (tool.output + event.chunk).slice(-MAX_TOOL_OUTPUT) });
      break;
    }
    case "tool.result": {
      const tool = runningTool(state, event.call_id);
      if (tool) {
        put(state, { ...tool, status: event.is_error ? "error" : "done", result: event.content });
        if (CHANGING_TOOLS.has(tool.name)) state.changes += 1;
      }
      break;
    }
    case "approval.request": {
      const { type: _type, seq: _seq, task_id: _task, ...approval } = event;
      state.approvals = [...state.approvals, approval];
      patchSummary(state, { needs_approval: true });
      link(state, approval);
      break;
    }
    case "approval.resolved": {
      const item = state.approvalItems[event.request_id];
      if (event.decision === "deny" || event.decision === "timeout") {
        if (item) state.refusals = { ...state.refusals, [item]: event.decision };
        if (event.decision === "timeout") state.timedOut = true;
      }
      state.approvals = state.approvals.filter((approval) => approval.request_id !== event.request_id);
      patchSummary(state, { needs_approval: state.approvals.length > 0 });
      break;
    }
    case "compaction.started": {
      state.open = null;
      add(state, {
        kind: "compaction",
        id: newId(state),
        status: "running",
        trigger: event.trigger,
        tokens_before: event.tokens_before,
        tokens_after: null,
        summary: null,
      });
      patchSummary(state, { compacting: true });
      break;
    }
    case "compaction.completed": {
      const running = findLast(
        state,
        (item): item is Extract<Item, { kind: "compaction" }> =>
          item.kind === "compaction" && item.status === "running",
      );
      if (running) {
        put(state, {
          ...running,
          status: "done",
          tokens_before: event.tokens_before,
          tokens_after: event.tokens_after,
          summary: event.summary,
        });
      }
      patchSummary(state, { compacting: false });
      break;
    }
    case "context.usage":
      state.context = event.usage;
      break;
    case "todos.updated":
      state.todos = event.items;
      break;
    case "subagent.status":
      state.subagents = {
        ...state.subagents,
        [event.agent_id]: { agent_id: event.agent_id, goal: event.goal, status: event.status },
      };
      break;
    case "mode.changed":
      patchSummary(state, { mode: event.mode });
      break;
    case "model.changed":
      patchSummary(state, { model: event.model });
      break;
    case "session.renamed":
      patchSummary(state, { title: event.title });
      break;
    case "checkpoint.created":
      state.checkpoints += 1;
      break;
    case "budget.warning":
    case "budget.exceeded":
      state.budget = {
        kind: event.type === "budget.warning" ? "warning" : "exceeded",
        snapshot: event.snapshot,
        at: now,
      };
      break;
    case "turn.completed": {
      settle(state);
      const key = state.turnUser ?? state.ids.at(-1);
      if (key) {
        const end: TurnEnd = { stop: event.stop, durationMs: event.duration_ms, snapshot: event.snapshot };
        state.turns = { ...state.turns, [key]: end };
      }
      state.turnStartedAt = null;
      state.turnUser = null;
      state.changes += 1;
      patchSummary(state, { running: false, needs_approval: false });
      break;
    }
    case "error": {
      state.open = null;
      add(state, { kind: "error", id: newId(state), code: event.code, message: event.message });
      // A failed compaction never completes.
      for (const id of state.ids) {
        const item = state.items[id];
        if (item?.kind === "compaction" && item.status === "running") {
          put(state, { ...item, status: "error" });
          patchSummary(state, { compacting: false });
        }
      }
      if (event.code === "session_deleted") state.gone = true;
      break;
    }
    default:
      // A newer server may send events this build does not know.
      break;
  }
  return state;
}
