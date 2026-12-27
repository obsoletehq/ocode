/** Items to the blocks the transcript draws and virtualises: turns, the ledger, groups, footers. */
import type { TurnEnd } from "../contract/store";
import type {
  AssistantItem,
  CompactionItem,
  ErrorItem,
  Item,
  ThinkingItem,
  ToolItem,
  UserItem,
} from "../contract/types";
import { relativePath, toolDiff, toolInfo } from "./tools";

export interface Counts {
  read: number;
  edited: number;
  commands: number;
  web: number;
  subagents: number;
  failed: number;
}

export interface FileChange {
  path: string;
  additions: number;
  deletions: number;
}

export type Block = { key: string; turn: string; first: boolean } & (
  | { kind: "user"; item: UserItem }
  | { kind: "ledger"; counts: Counts; durationMs: number | null; open: boolean }
  | { kind: "thinking"; item: ThinkingItem }
  | { kind: "tool"; item: ToolItem }
  | { kind: "group"; items: ToolItem[] }
  | { kind: "agents"; items: ToolItem[] }
  | { kind: "answer"; item: AssistantItem }
  | { kind: "compaction"; item: CompactionItem }
  | { kind: "error"; item: ErrorItem }
  | { kind: "footer"; text: string; files: FileChange[] }
  | { kind: "end"; end: TurnEnd; retry: string | null; last: boolean }
);

export interface ModelInput {
  items: readonly Item[];
  running: boolean;
  turns: Readonly<Record<string, TurnEnd>>;
  cwd: string;
  /** Tool items that must stay on their own row: waiting for an answer, or refused. */
  marked: ReadonlySet<string>;
  /** Ledgers opened or closed by hand. */
  ledgers: ReadonlyMap<string, boolean>;
  /** Turns that ended while being read: not folded yet. */
  held: ReadonlySet<string>;
}

export interface Model {
  blocks: Block[];
  /** Where each item is: its block, and the turn whose ledger has to be open to show it. */
  where: Map<string, { key: string; turn: string; folded: boolean }>;
  /** The turn that is running. */
  running: string | null;
  /** Changed files by every name inline code may use for them. */
  files: Map<string, string>;
}

function splitTurns(items: readonly Item[]): Item[][] {
  const turns: Item[][] = [];
  for (const item of items) {
    if (!turns.length || (item.kind === "user" && !item.steered)) turns.push([]);
    turns.at(-1)!.push(item);
  }
  return turns;
}

function visible(item: Item): boolean {
  // Blocks under a second are not shown.
  if (item.kind === "thinking") return item.duration_ms === null || item.duration_ms >= 1000;
  if (item.kind === "tool") return toolInfo(item).kind !== "todo";
  if (item.kind === "assistant") return item.text.trim() !== "";
  return true;
}

export function countWork(items: readonly Item[], cwd: string): Counts {
  const read = new Set<string>();
  const edited = new Set<string>();
  const counts = { commands: 0, web: 0, subagents: 0, failed: 0 };
  for (const item of items) {
    if (item.kind !== "tool") continue;
    const info = toolInfo(item);
    if (item.status === "error") counts.failed += 1;
    if (info.kind === "read") read.add(relativePath(info.object, cwd));
    else if (info.kind === "edit" && item.status === "done") edited.add(relativePath(info.object, cwd));
    else if (info.kind === "run") counts.commands += 1;
    else if (info.kind === "web") counts.web += 1;
    else if (info.kind === "subagent") counts.subagents += 1;
  }
  return { read: read.size, edited: edited.size, ...counts };
}

export function changedFiles(items: readonly Item[], cwd: string): FileChange[] {
  const files = new Map<string, FileChange>();
  for (const item of items) {
    if (item.kind !== "tool" || item.status !== "done" || toolInfo(item).kind !== "edit") continue;
    const path = relativePath(toolInfo(item).object, cwd);
    const file = files.get(path) ?? { path, additions: 0, deletions: 0 };
    const diff = toolDiff(item);
    file.additions += diff?.additions ?? 0;
    file.deletions += diff?.deletions ?? 0;
    files.set(path, file);
  }
  return [...files.values()];
}

/** The answer of a finished turn: its last item, not counting compaction. */
function answerOf(items: readonly Item[]): AssistantItem | null {
  for (let at = items.length - 1; at >= 0; at -= 1) {
    const item = items[at]!;
    if (item.kind === "compaction") continue;
    return item.kind === "assistant" && item.text.trim() ? item : null;
  }
  return null;
}

type Row =
  | { kind: "thinking"; item: ThinkingItem }
  | { kind: "tool"; item: ToolItem }
  | { kind: "group"; items: ToolItem[] }
  | { kind: "agents"; items: ToolItem[] };

function groupOf(item: ToolItem, marked: ReadonlySet<string>): "group" | "agents" | null {
  const { kind } = toolInfo(item);
  if (kind === "subagent") return "agents";
  if ((kind === "read" || kind === "search") && item.status !== "error" && !marked.has(item.id)) return "group";
  return null;
}

export function buildModel(input: ModelInput): Model {
  const blocks: Block[] = [];
  const where: Model["where"] = new Map();
  const files = new Map<string, string>();
  const turns = splitTurns(input.items);
  let running: string | null = null;

  turns.forEach((items, index) => {
    const last = index === turns.length - 1;
    const turn = items[0]!.id;
    const user = items[0]!.kind === "user" ? (items[0] as UserItem) : null;
    const live = last && input.running;
    if (live) running = turn;
    const end = input.turns[turn];
    const answer = live ? null : answerOf(items);
    const stopped = end !== undefined && end.stop !== "completed" && end.stop !== "awaiting_input";
    const shown = items.filter(visible);
    const foldable = (item: Item) =>
      item.kind === "thinking" || item.kind === "tool" || (item.kind === "assistant" && item !== answer);
    const fold =
      answer !== null && !stopped && !input.held.has(turn) && shown.some((item) => item.kind === "tool");
    const open = fold && (input.ledgers.get(turn) ?? false);

    let first = true;
    const add = (block: Block extends infer B ? (B extends Block ? Omit<B, "turn" | "first"> : never) : never) => {
      blocks.push({ ...block, turn, first: first && blocks.length > 0 } as Block);
      first = false;
    };

    let pending: ToolItem[] = [];
    let group: "group" | "agents" = "group";
    let folded = false;
    let groupFolded = false;
    const flush = () => {
      if (!pending.length) return;
      const lead = pending[0]!;
      const row: Row =
        pending.length === 1 ? { kind: "tool", item: lead } : { kind: group, items: pending };
      for (const item of pending) where.set(item.id, { key: lead.id, turn, folded: groupFolded });
      if (!groupFolded || open) add({ ...row, key: lead.id });
      pending = [];
    };

    let ledgerDone = false;
    for (const item of shown) {
      folded = fold && foldable(item);
      if (folded && !ledgerDone) {
        flush();
        add({
          kind: "ledger",
          key: `L:${turn}`,
          counts: countWork(items, input.cwd),
          durationMs: end?.durationMs ?? null,
          open,
        });
        ledgerDone = true;
      }
      if (item.kind === "tool") {
        const next = groupOf(item, input.marked);
        if (pending.length && next !== group) flush();
        if (next) {
          group = next;
          groupFolded = folded;
          pending.push(item);
          continue;
        }
      }
      flush();
      where.set(item.id, { key: item.id, turn, folded });
      if (folded && !open) continue;
      switch (item.kind) {
        case "user":
          add({ kind: "user", key: item.id, item });
          break;
        case "assistant":
          add({ kind: "answer", key: item.id, item });
          break;
        case "thinking":
          add({ kind: "thinking", key: item.id, item });
          break;
        case "tool":
          add({ kind: "tool", key: item.id, item });
          break;
        case "compaction":
          add({ kind: "compaction", key: item.id, item });
          break;
        case "error":
          add({ kind: "error", key: item.id, item });
          break;
      }
    }
    flush();

    const changed = changedFiles(items, input.cwd);
    const footerAt = answer ? blocks.findLastIndex((block) => block.key === answer.id) + 1 : 0;
    for (const file of changed) {
      const name = file.path.slice(file.path.lastIndexOf("/") + 1);
      files.set(file.path, file.path);
      files.set(name, file.path);
    }
    if (answer && !stopped) {
      add({ kind: "footer", key: `F:${turn}`, text: answer.text, files: changed });
      blocks.splice(footerAt, 0, blocks.pop()!);
    }
    // A failure that the transcript already names needs no second notice.
    if (end && stopped && !(end.stop === "failed" && items.some((item) => item.kind === "error"))) {
      add({ kind: "end", key: `N:${turn}`, end, retry: user?.text ?? null, last });
    }
  });
  return { blocks, where, running, files };
}

const same = (x: unknown, y: unknown): boolean =>
  x === y ||
  (typeof x === "object" && typeof y === "object" && x !== null && y !== null &&
    Object.keys(x).length === Object.keys(y).length &&
    // Items are immutable, so one level of references decides.
    Object.entries(x).every(([key, value]) => (y as Record<string, unknown>)[key] === value));

/** Whether two builds of a block draw the same. */
export function sameBlock(a: Block, b: Block): boolean {
  const right = b as unknown as Record<string, unknown>;
  return Object.entries(a).every(([key, value]) =>
    key === "files" ? JSON.stringify(value) === JSON.stringify(right[key]) : same(value, right[key]),
  );
}

/** What "Find in session" searches. */
export function searchText(item: Item): string {
  switch (item.kind) {
    case "user":
    case "assistant":
    case "thinking":
      return item.text;
    case "tool": {
      const info = toolInfo(item);
      return `${info.object}\n${JSON.stringify(item.input) ?? ""}\n${item.result ?? item.output}`;
    }
    case "compaction":
      return item.summary ?? "";
    case "error":
      return item.message;
  }
}

export function findItems(items: readonly Item[], query: string): string[] {
  const needle = query.toLocaleLowerCase();
  if (!needle) return [];
  return items
    .filter((item) => visible(item) && searchText(item).toLocaleLowerCase().includes(needle))
    .map((item) => item.id);
}
