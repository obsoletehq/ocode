/** The shapes components read the app in. The hooks are in web/src/store/hooks.ts. */
import type {
  AgentStop,
  ApprovalDecision,
  BudgetSnapshot,
  Effort,
  NewSession,
  PolicyMode,
  ResolvedDecision,
  SubagentState,
  Summary,
} from "./types";

export type SessionStatus = "needs" | "running" | "failed" | "unread" | "idle";

export interface SessionRow {
  summary: Summary;
  status: SessionStatus;
}
export interface ProjectGroup {
  cwd: string;
  /** Folder name, with the parent folder when two names collide. */
  name: string;
  sessions: SessionRow[];
}

/** `down`: more than 30 s without the server. */
export type ConnectionState = "connecting" | "open" | "reconnecting" | "down";

/** How a turn ended, keyed by the id of the user item that started it. */
export interface TurnEnd {
  stop: AgentStop;
  durationMs: number;
  snapshot: BudgetSnapshot;
}

export interface SessionView {
  summary: Summary;
  /** The transcript has arrived. */
  loaded: boolean;
  /** 404 or deleted elsewhere. */
  gone: boolean;
  connection: ConnectionState;
  /** `Date.now()` of `turn.started`; null when unknown (loaded mid-turn) or idle. */
  turnStartedAt: number | null;
  turns: Readonly<Record<string, TurnEnd>>;
  /** When a live thinking or tool item appeared, by item id. */
  startedAt: Readonly<Record<string, number>>;
  /** Tool items whose approval was refused. */
  refusals: Readonly<Record<string, Extract<ResolvedDecision, "deny" | "timeout">>>;
  /** Tool item each pending approval belongs to, by request id, when it can be told. */
  approvalItems: Readonly<Record<string, string>>;
  subagents: Readonly<Record<string, SubagentState>>;
  /** The last `budget.warning` or `budget.exceeded`. */
  budget: { kind: "warning" | "exceeded"; snapshot: BudgetSnapshot; at: number } | null;
  /** The server refused an unanswered question and no message was sent since. */
  timedOut: boolean;
  /** Bumped after edits, commands, turn ends and restores: refetch the diff when it changes. */
  changes: number;
  /** Bumped on `checkpoint.created` and restores. */
  checkpoints: number;
}

export interface Actions {
  /** Shows the message at once. Rejects (and removes it) when the server refuses. */
  send(sessionId: string, text: string): Promise<{ steered: boolean }>;
  /** Creates a session, sends the first message and returns the new id. */
  create(options: NewSession, text: string): Promise<string>;
  stop(sessionId: string): Promise<void>;
  /** Resolves also when the question is already closed; a toast says so. */
  answer(sessionId: string, requestId: string, decision: ApprovalDecision): Promise<void>;
  setMode(sessionId: string, mode: PolicyMode): Promise<void>;
  setModel(sessionId: string, provider: string, model: string, effort: Effort | null): Promise<void>;
  rename(sessionId: string, title: string): Promise<void>;
  remove(sessionId: string): Promise<void>;
  compact(sessionId: string, instructions?: string): Promise<void>;
  /** Tell the store that files changed outside the event stream (restore, revert). */
  filesChanged(sessionId: string): void;
}

export interface Prefs {
  theme: "system" | "dark" | "light";
  textSize: "small" | "default" | "large";
  shiftTabModes: boolean;
  notifications: boolean;
  /** Bypass was confirmed once on this device. */
  bypassConfirmed: boolean;
}

export interface ToastSpec {
  text: string;
  action?: { label: string; run(): void };
  /** An Undo action: stays 10 s and answers ⌘Z. */
  undo?: boolean;
}

export type PanelTab = "changes" | "context" | "checkpoints" | "todos";
