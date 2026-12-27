/**
 * The two tool families, ocode's and Claude Code's (docs/DESIGN.md 4.8). Input is model output:
 * everything is read defensively, and what does not fit is "other".
 */
import type { DiffFile, DiffHunk, DiffLine, ToolItem } from "../contract/types";

export type ToolKind = "read" | "search" | "edit" | "run" | "web" | "todo" | "subagent" | "other";

const KINDS: Record<string, ToolKind> = {
  read: "read", read_file: "read", Read: "read",
  grep: "search", glob: "search", find_files: "search", search_text: "search", search_ast: "search",
  Grep: "search", Glob: "search", LS: "search",
  edit: "edit", write_file: "edit", apply_patch: "edit", Edit: "edit", MultiEdit: "edit", Write: "edit",
  shell: "run", exec_cmd: "run", Bash: "run",
  web_fetch: "web", web_search: "web", WebFetch: "web", WebSearch: "web",
  todo_read: "todo", todo_write: "todo", todo_update: "todo", TodoWrite: "todo",
  spawn_subagent: "subagent", Task: "subagent", Agent: "subagent",
};

export interface ToolInfo {
  kind: ToolKind;
  /** Path, pattern, command, address, goal or tool name. */
  object: string;
  /** The server of an MCP tool. */
  server: string | null;
  /** A new file, or one written whole. */
  wrote: boolean;
}

type Input = Record<string, unknown>;

const record = (value: unknown): Input =>
  value && typeof value === "object" && !Array.isArray(value) ? (value as Input) : {};

function text(input: Input, ...keys: string[]): string | null {
  for (const key of keys) {
    const value = input[key];
    if (typeof value === "string" && value) return value;
    // `exec_cmd` may pass the command as a list of words.
    if (Array.isArray(value) && value.length && value.every((part) => typeof part === "string")) return value.join(" ");
  }
  return null;
}

function host(address: string): string {
  try {
    return new URL(address).host || address;
  } catch {
    return address;
  }
}

export function toolInfo(item: Pick<ToolItem, "name" | "input">): ToolInfo {
  const input = record(item.input);
  const kind = KINDS[item.name] ?? "other";
  const found = ((): string | null => {
    switch (kind) {
      case "read":
      case "edit":
        return text(input, "path", "file_path", "notebook_path");
      case "search":
        return text(input, "pattern", "query", "name", "path");
      case "run":
        return text(input, "command", "cmd");
      case "web": {
        const url = text(input, "url");
        return url ? host(url) : text(input, "query");
      }
      case "subagent":
        return text(input, "goal", "description", "prompt");
      case "todo":
        return item.name;
      default:
        return null;
    }
  })();
  const wrote = item.name === "Write" || item.name === "write_file";
  if (found !== null) return { kind, object: found, server: null, wrote };
  const mcp = /^mcp__(.+?)__(.+)$/.exec(item.name);
  return { kind: "other", object: mcp?.[2] ?? item.name, server: mcp?.[1] ?? null, wrote: false };
}

export function command(item: ToolItem): string {
  return text(record(item.input), "command", "cmd") ?? "";
}

/** Input of an unknown tool as `key: value` lines, never as raw JSON. */
export function inputLines(input: unknown): string {
  if (typeof input === "string") return input;
  const show = (value: unknown, depth: number): string => {
    if (value === null || typeof value !== "object") return String(value);
    if (depth > 2) return "…";
    const entries = Object.entries(value);
    return entries.map(([key, inner]) => `${key}: ${show(inner, depth + 1)}`).join(depth ? ", " : "\n");
  };
  return input === undefined ? "" : show(input, 0).slice(0, 20_000);
}

/** Paths as the diff names them: relative to the session's folder. */
export function relativePath(path: string, cwd: string): string {
  const root = cwd.endsWith("/") ? cwd : `${cwd}/`;
  if (path.startsWith(root)) return path.slice(root.length);
  return path.startsWith("./") ? path.slice(2) : path;
}

const MAX_CELLS = 1_000_000;
const CONTEXT = 3;

function line(kind: DiffLine["kind"], content: string): DiffLine {
  return { kind, content, old_line: null, new_line: null, no_newline: false };
}

const split = (value: string): string[] => (value === "" ? [] : value.replace(/\n$/, "").split("\n"));

/** Longest common subsequence; very large edits are shown as removed then added. */
export function lineDiff(before: string, after: string): DiffLine[] {
  const a = split(before);
  const b = split(after);
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start += 1;
  let end = 0;
  while (end < a.length - start && end < b.length - start && a[a.length - 1 - end] === b[b.length - 1 - end]) end += 1;
  const x = a.slice(start, a.length - end);
  const y = b.slice(start, b.length - end);
  const middle: DiffLine[] = [];
  if (x.length * y.length > MAX_CELLS) {
    for (const content of x) middle.push(line("removed", content));
    for (const content of y) middle.push(line("added", content));
  } else {
    const width = y.length + 1;
    const table = new Uint32Array((x.length + 1) * width);
    for (let i = x.length - 1; i >= 0; i -= 1) {
      for (let j = y.length - 1; j >= 0; j -= 1) {
        table[i * width + j] =
          x[i] === y[j]
            ? table[(i + 1) * width + j + 1]! + 1
            : Math.max(table[(i + 1) * width + j]!, table[i * width + j + 1]!);
      }
    }
    let i = 0;
    let j = 0;
    while (i < x.length || j < y.length) {
      if (i < x.length && j < y.length && x[i] === y[j]) {
        middle.push(line("context", x[i]!));
        i += 1;
        j += 1;
      } else if (i < x.length && (j >= y.length || table[(i + 1) * width + j]! >= table[i * width + j + 1]!)) {
        middle.push(line("removed", x[i]!));
        i += 1;
      } else {
        middle.push(line("added", y[j]!));
        j += 1;
      }
    }
  }
  return [
    ...a.slice(Math.max(0, start - CONTEXT), start).map((content) => line("context", content)),
    ...middle,
    ...a.slice(a.length - end, a.length - end + CONTEXT).map((content) => line("context", content)),
  ];
}

function hunk(lines: DiffLine[], header = ""): DiffHunk {
  return { old_start: 0, old_lines: 0, new_start: 0, new_lines: 0, header, lines };
}

function patchHunks(patch: string): DiffHunk[] {
  const hunks: DiffHunk[] = [];
  for (const row of split(patch)) {
    if (row.startsWith("@@")) {
      hunks.push(hunk([], row.replace(/^@@[^@]*@@\s?/, "")));
      continue;
    }
    const kind = row[0] === "+" ? "added" : row[0] === "-" ? "removed" : row[0] === " " ? "context" : null;
    // Everything before the first hunk is the file header.
    if (kind) hunks.at(-1)?.lines.push(line(kind, row.slice(1)));
  }
  return hunks;
}

function editHunks(input: Input): DiffHunk[] | null {
  const one = (entry: Input) => {
    const before = entry.oldString ?? entry.old_string;
    const after = entry.newString ?? entry.new_string;
    return typeof before === "string" && typeof after === "string" ? hunk(lineDiff(before, after)) : null;
  };
  if (Array.isArray(input.edits)) {
    const hunks = input.edits.map((entry) => one(record(entry)));
    return hunks.every((entry) => entry !== null) ? hunks : null;
  }
  const single = one(input);
  if (single) return [single];
  const patch = input.unified_diff ?? input.patch;
  if (typeof patch === "string") return patchHunks(patch);
  if (typeof input.content === "string") return [hunk(split(input.content).map((row) => line("added", row)))];
  return null;
}

const diffs = new WeakMap<object, DiffFile | null>();

/** The change an edit asks for, computed here; null when the input does not describe one. */
export function toolDiff(item: ToolItem): DiffFile | null {
  const input = record(item.input);
  const cached = diffs.get(input);
  if (cached !== undefined) return cached;
  const info = toolInfo(item);
  const hunks = info.kind === "edit" ? editHunks(input) : null;
  const count = (kind: DiffLine["kind"]) =>
    hunks?.reduce((sum, entry) => sum + entry.lines.filter((row) => row.kind === kind).length, 0) ?? 0;
  const file: DiffFile | null = hunks?.length
    ? {
        path: info.object,
        old_path: null,
        status: "modified",
        untracked: false,
        binary: false,
        old_mode: null,
        new_mode: null,
        additions: count("added"),
        deletions: count("removed"),
        truncated: false,
        hunks,
      }
    : null;
  if (item.input && typeof item.input === "object") diffs.set(input, file);
  return file;
}
