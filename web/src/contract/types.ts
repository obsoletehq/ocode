/** The wire types of docs/API.md and the Rust types behind them. */

export type PolicyMode = "plan" | "ask" | "approve" | "bypass";
export type Effort = "off" | "low" | "medium" | "high" | "max";
export type AgentStop = "completed" | "max_steps" | "paused_budget" | "cancelled" | "awaiting_input" | "failed";
export type ApprovalCategory =
  | "shell_destructive"
  | "shell_network"
  | "outside_worktree"
  | "git_push"
  | "pr_create"
  | "web_access"
  | "computer_use"
  | "write_outside"
  | "permission_rule";
export type ApprovalDecision = "approve" | "approve_always" | "deny";
export type ResolvedDecision = ApprovalDecision | "timeout";
export type CompactionTrigger = "auto" | "manual";
export type ItemStatus = "running" | "done" | "error";
export type TodoStatus = "pending" | "in_progress" | "done" | "blocked";
export type TaskStatus =
  | "queued"
  | "working"
  | "testing"
  | "reviewing"
  | "fixing"
  | "paused_budget"
  | "interrupted"
  | "completed"
  | "failed"
  | "cancelled";

export interface Summary {
  id: string;
  title: string;
  cwd: string;
  provider: string;
  model: string;
  effort: Effort | null;
  mode: PolicyMode;
  agent: string | null;
  /** Unix milliseconds. */
  updated_at: number;
  message_count: number;
  running: boolean;
  compacting: boolean;
  needs_approval: boolean;
}

export interface UserItem {
  kind: "user";
  id: string;
  text: string;
  steered: boolean;
  /** Client only: sent, not yet announced by the server. */
  pending?: boolean;
}
export interface ThinkingItem {
  kind: "thinking";
  id: string;
  text: string;
  duration_ms: number | null;
}
export interface AssistantItem {
  kind: "assistant";
  id: string;
  text: string;
}
export interface ToolItem {
  kind: "tool";
  id: string;
  call_id: string;
  name: string;
  /** Model output: read defensively. */
  input: unknown;
  status: ItemStatus;
  output: string;
  result: string | null;
}
export interface CompactionItem {
  kind: "compaction";
  id: string;
  status: ItemStatus;
  trigger: CompactionTrigger | null;
  tokens_before: number | null;
  tokens_after: number | null;
  summary: string | null;
}
export interface ErrorItem {
  kind: "error";
  id: string;
  code: string;
  message: string;
}
export type Item = UserItem | ThinkingItem | AssistantItem | ToolItem | CompactionItem | ErrorItem;

export interface Approval {
  request_id: string;
  category: ApprovalCategory;
  description: string;
  command: string | null;
  tool: string | null;
  rule_preview: string | null;
}

export interface TodoItem {
  id: string;
  text: string;
  status: TodoStatus;
  note?: string;
}

export interface ContextCategory {
  key: string;
  label: string;
  tokens: number;
}
export interface ContextUsage {
  context_window: number;
  used_tokens: number;
  free_tokens: number;
  auto_compact: boolean;
  auto_compact_at: number;
  buffer_tokens: number;
  estimated: boolean;
  categories: ContextCategory[];
}

export interface BudgetSnapshot {
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_creation_tokens?: number;
  estimated_cost_usd: number;
  max_tokens: number;
  max_cost_usd: number;
}

export interface SessionDetail extends Summary {
  seq: number;
  items: Item[];
  pending_approvals: Approval[];
  todos: TodoItem[];
  context: ContextUsage | null;
}

export interface SubagentState {
  agent_id: string;
  goal: string;
  status: TaskStatus;
}

interface Seq {
  seq: number;
  task_id: string;
}
export type SessionEvent = Seq &
  (
    | { type: "turn.started" }
    | { type: "user.message"; text: string; steered?: boolean }
    | { type: "thinking.delta"; text: string }
    | { type: "thinking.done"; duration_ms: number }
    | { type: "agent.delta"; text: string }
    | { type: "agent.message"; text: string }
    | { type: "tool.call"; call_id: string; name: string; input: unknown }
    | { type: "tool.output"; call_id: string; chunk: string }
    | { type: "tool.result"; call_id: string; content: string; is_error: boolean }
    | ({ type: "approval.request" } & Approval)
    | { type: "approval.resolved"; request_id: string; decision: ResolvedDecision }
    | { type: "compaction.started"; trigger: CompactionTrigger; tokens_before: number }
    | {
        type: "compaction.completed";
        trigger: CompactionTrigger;
        tokens_before: number;
        tokens_after: number;
        summary: string;
      }
    | { type: "context.usage"; usage: ContextUsage }
    | { type: "todos.updated"; items: TodoItem[] }
    | { type: "subagent.status"; agent_id: string; goal: string; status: TaskStatus }
    | { type: "mode.changed"; mode: PolicyMode }
    | { type: "model.changed"; model: string }
    | { type: "session.renamed"; title: string }
    | { type: "checkpoint.created"; id: number }
    | { type: "budget.warning"; snapshot: BudgetSnapshot }
    | { type: "budget.exceeded"; snapshot: BudgetSnapshot }
    | { type: "turn.completed"; stop: AgentStop; duration_ms: number; snapshot: BudgetSnapshot }
    | { type: "error"; code: string; message: string }
  );
export interface SnapshotMessage {
  type: "snapshot";
  seq: number;
  session: SessionDetail;
}
export type SessionMessage = SessionEvent | SnapshotMessage;

export type ListMessage =
  | { type: "sessions"; sessions: Summary[] }
  | { type: "session.created"; session: Summary }
  | { type: "session.updated"; session: Summary }
  | { type: "session.deleted"; id: string };

export interface GitInfo {
  available: boolean;
  reason: string | null;
  root: string | null;
  branch: string | null;
  head: string | null;
  upstream: string | null;
  ahead: number;
  behind: number;
  staged: number;
  unstaged: number;
  untracked: number;
  conflicted: number;
  operation: "merge" | "rebase" | "cherry_pick" | "revert" | null;
  linked_worktree: boolean;
}
export interface ServerState {
  version: string;
  protocol_version: number;
  project: { root: string; name: string; branch: string | null };
  git: GitInfo;
  providers: { name: string; dialect: string }[];
  modes: PolicyMode[];
  efforts: Effort[];
  agents: { name: string; description: string; subagent: boolean }[];
  defaults: {
    provider: string | null;
    model: string | null;
    effort: Effort | null;
    mode: PolicyMode;
    auto_compact: boolean;
  };
}

export interface NewSession {
  cwd?: string;
  provider?: string;
  model?: string;
  effort?: Effort;
  mode?: PolicyMode;
  agent?: string;
}
export interface SessionPatch {
  title?: string;
  provider?: string;
  model?: string;
  effort?: Effort;
  mode?: PolicyMode;
}

export type DiffBase =
  | { type: "head" }
  | { type: "branch"; name: string }
  | { type: "checkpoint"; session: string; id: number };
export interface DiffLine {
  kind: "added" | "removed" | "context";
  content: string;
  old_line: number | null;
  new_line: number | null;
  no_newline: boolean;
}
export interface DiffHunk {
  old_start: number;
  old_lines: number;
  new_start: number;
  new_lines: number;
  header: string;
  lines: DiffLine[];
}
export interface DiffFile {
  path: string;
  old_path: string | null;
  status: "added" | "modified" | "deleted" | "renamed" | "type_changed";
  untracked: boolean;
  binary: boolean;
  old_mode: string | null;
  new_mode: string | null;
  additions: number;
  deletions: number;
  truncated: boolean;
  hunks: DiffHunk[];
}
export type Diff =
  | {
      is_repo: true;
      base: DiffBase;
      total_files: number;
      additions: number;
      deletions: number;
      truncated: boolean;
      files: DiffFile[];
    }
  | { is_repo: false; reason: string; files: [] };

export interface Checkpoint {
  id: number;
  session: string;
  commit: string;
  label: string;
  created_at_ms: number;
  head: string | null;
  skipped: unknown[];
}
export interface RestoreReport {
  restored: string[];
  removed: string[];
  skipped: { path: string; reason: string }[];
  undo: number;
}

export interface ModelInfo {
  id: string;
  display_name: string;
  context_window: number | null;
}
export interface Models {
  default_role: string;
  roles: { role: string; provider: string; model: string; effort: Effort | null; context_window: number | null }[];
  providers: { name: string; dialect: string; ready: boolean; models: ModelInfo[]; error: string | null }[];
}
export interface FileMatches {
  files: { path: string; is_dir: boolean }[];
  truncated: boolean;
}

export interface ClaudeStatus {
  installed: boolean;
  version: string | null;
  logged_in: boolean;
  plan: string | null;
  email: string | null;
}
export interface ClaudeState {
  status: ClaudeStatus | null;
  error: string | null;
}
export interface AuthProviders {
  providers: {
    name: string;
    dialect: string;
    kind: string;
    api_key_env: string | null;
    key_set: boolean;
  }[];
  claude: ClaudeState;
}
export interface LoginState {
  state: "idle" | "running" | "succeeded" | "failed";
  message: string | null;
}

export type SettingValue = string | number | boolean | null;
export interface Settings {
  settings: Record<string, SettingValue>;
  overridden_by_project: string[];
  providers: { name: string; dialect: string; base_url: string | null; api_key_env: string | null; key_set: boolean }[];
  path: string;
}

export interface Trust {
  cwd: string;
  has_extensions: boolean;
  trusted: boolean;
  fingerprint: string;
  mcp_servers: {
    name: string;
    command: string | null;
    args: string[];
    env: Record<string, string>;
    url: string | null;
    header_names: string[];
    enabled: boolean;
  }[];
  hooks: { event: string; matcher: string | null; command: string; timeout_ms: number }[];
}
