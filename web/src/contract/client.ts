import type {
  ApprovalDecision,
  AuthProviders,
  Checkpoint,
  ClaudeState,
  ContextUsage,
  Diff,
  DiffBase,
  FileMatches,
  LoginState,
  Models,
  NewSession,
  RestoreReport,
  ServerState,
  SessionDetail,
  SessionPatch,
  Settings,
  SettingValue,
  Summary,
  Trust,
} from "./types";

/** Every method rejects with `ApiError` (web/src/api/http.ts). Get it with `useApi()`. */
export interface Api {
  signIn(token: string): Promise<void>;
  state(): Promise<ServerState>;
  sessions: {
    list(): Promise<Summary[]>;
    get(id: string): Promise<SessionDetail>;
    create(body: NewSession): Promise<SessionDetail>;
    patch(id: string, body: SessionPatch): Promise<Summary>;
    remove(id: string): Promise<void>;
    send(id: string, text: string): Promise<{ steered: boolean }>;
    interrupt(id: string): Promise<{ interrupted: boolean }>;
    compact(id: string, instructions?: string): Promise<void>;
    context(id: string): Promise<ContextUsage>;
  };
  approvals: {
    answer(requestId: string, decision: ApprovalDecision): Promise<void>;
  };
  diff: {
    get(sessionId: string, base: DiffBase): Promise<Diff>;
    revert(sessionId: string, paths: string[], base: DiffBase): Promise<RestoreReport>;
  };
  checkpoints: {
    list(sessionId: string): Promise<Checkpoint[]>;
    restore(sessionId: string, checkpointId: number): Promise<RestoreReport>;
  };
  models(cwd?: string): Promise<Models>;
  files(cwd: string, query: string, limit?: number, signal?: AbortSignal): Promise<FileMatches>;
  auth: {
    providers(): Promise<AuthProviders>;
    login(): Promise<LoginState>;
    loginStatus(): Promise<{ login: LoginState; claude: ClaudeState }>;
    cancelLogin(): Promise<void>;
  };
  settings: {
    get(): Promise<Settings>;
    patch(changes: Record<string, SettingValue>): Promise<Settings>;
  };
  trust: {
    get(cwd: string): Promise<Trust>;
    grant(cwd: string, fingerprint: string): Promise<Trust>;
  };
}
