import type { ConnectionState, ProjectGroup, SessionRow, SessionStatus } from "../contract/store";
import type { Summary } from "../contract/types";
import type { AppState } from "./app";

type StatusInput = Pick<AppState, "summaries" | "seen" | "failed">;

export function statusOf(summary: Summary, state: StatusInput): SessionStatus {
  if (summary.needs_approval) return "needs";
  if (summary.running || summary.compacting) return "running";
  if (state.failed[summary.id]) return "failed";
  const seen = state.seen[summary.id];
  return seen === undefined || summary.updated_at > seen ? "unread" : "idle";
}

const parts = (path: string) => path.split(/[\\/]/).filter(Boolean);

/** Folder names, with the parent folder added where two collide. */
export function projectNames(cwds: readonly string[]): Map<string, string> {
  const count = new Map<string, number>();
  for (const cwd of cwds) {
    const name = parts(cwd).at(-1) ?? cwd;
    count.set(name, (count.get(name) ?? 0) + 1);
  }
  return new Map(
    cwds.map((cwd) => {
      const name = parts(cwd).at(-1) ?? cwd;
      return [cwd, (count.get(name) ?? 0) > 1 ? parts(cwd).slice(-2).join("/") : name];
    }),
  );
}

export function groupSessions(
  state: StatusInput & Pick<AppState, "rank">,
): { groups: ProjectGroup[]; waiting: SessionRow[] } {
  const rank = (summary: Summary) => state.rank[summary.id] ?? summary.updated_at;
  const waiting: SessionRow[] = [];
  const byCwd = new Map<string, SessionRow[]>();
  for (const summary of Object.values(state.summaries)) {
    const row = { summary, status: statusOf(summary, state) };
    if (row.status === "needs") {
      waiting.push(row);
      continue;
    }
    const rows = byCwd.get(summary.cwd);
    if (rows) rows.push(row);
    else byCwd.set(summary.cwd, [row]);
  }
  // Oldest question first.
  waiting.sort((a, b) => a.summary.updated_at - b.summary.updated_at);
  const names = projectNames([...byCwd.keys()]);
  const latest = (rows: SessionRow[]) => Math.max(...rows.map((row) => rank(row.summary)));
  const groups = [...byCwd]
    .map(([cwd, rows]) => ({
      cwd,
      name: names.get(cwd) ?? cwd,
      sessions: rows.sort((a, b) => rank(b.summary) - rank(a.summary)),
    }))
    .sort((a, b) => latest(b.sessions) - latest(a.sessions));
  return { groups, waiting };
}

/** One line for both sockets: the worse of the two. */
export function worstConnection(states: readonly (ConnectionState | undefined)[]): ConnectionState {
  if (states.includes("down")) return "down";
  if (states.includes("reconnecting")) return "reconnecting";
  if (states.includes("connecting")) return "connecting";
  return "open";
}
