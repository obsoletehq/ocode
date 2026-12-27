/**
 * A server that lives in the page: the same HTTP paths and sockets as docs/API.md, replaying
 * invented sessions. `npm run dev:mock`; add `?scenario=expired|empty|offline|setup` to the URL.
 */
import type { SocketFactory, SocketLike } from "../api/socket";
import type { Fetch } from "../api/http";
import type {
  Approval,
  Checkpoint,
  LoginState,
  SessionDetail,
  SessionEvent,
  SessionPatch,
  SettingValue,
  Summary,
} from "../contract/types";
import { applyEvent, applySnapshot, type SessionState } from "../store/reducer";
import { context, diff, ORBIT, seedSessions } from "./data";

export type Scenario = "default" | "expired" | "empty" | "offline" | "setup";

type Body = SessionEvent extends infer E ? (E extends SessionEvent ? Omit<E, "seq" | "task_id"> : never) : never;
export type Step = [delayMs: number, event: Body];

interface Held {
  state: SessionState;
  log: SessionEvent[];
  listeners: Set<(line: string) => void>;
  timers: Set<ReturnType<typeof setTimeout>>;
}

export interface MockBackend {
  fetch: Fetch;
  socket: SocketFactory;
  /** Appends events to a session, as the running agent would. */
  emit(id: string, event: Body): void;
  stop(): void;
}

export function createMockBackend(
  options: { scenario?: Scenario; speed?: number; now?: () => number } = {},
): MockBackend {
  const scenario = options.scenario ?? "default";
  const speed = options.speed ?? 1;
  const now = options.now ?? Date.now;
  // Sample sessions keep their times across reloads, so that read ones stay read.
  const store = globalThis.sessionStorage;
  const seededAt = Number(store?.getItem("ocode.mock.time")) || now();
  store?.setItem("ocode.mock.time", String(seededAt));
  const sessions = new Map<string, Held>();
  const listListeners = new Set<(line: string) => void>();
  let created = 0;
  let requests = 0;
  let login: LoginState = { state: "idle", message: null };
  let loggedIn = scenario !== "setup";
  let trusted = false;
  const settings: Record<string, SettingValue> = {
    "policy.mode": "approve",
    "runtime.auto_compact": true,
    "runtime.auto_compact_tokens": 0,
    "runtime.compaction_trigger_ratio": 0.78,
    "runtime.max_steps_per_task": 40,
    "budgets.max_tokens_per_task": 250000,
    "budgets.max_cost_usd_per_task": 5,
    "roles.worker.provider": "claude",
    "roles.worker.model": "sonnet",
    "roles.worker.effort": "high",
    "roles.worker.show_thinking": true,
    "roles.worker.context_window": 200000,
    "roles.worker.max_tokens": 4096,
  };
  const checkpoints = new Map<string, Checkpoint[]>();

  const hold = (detail: SessionDetail): Held => {
    const held: Held = {
      state: applySnapshot(undefined, detail),
      log: [],
      listeners: new Set(),
      timers: new Set(),
    };
    sessions.set(detail.id, held);
    return held;
  };
  if (scenario !== "empty" && scenario !== "setup") seedSessions(seededAt).forEach(hold);

  const detailOf = ({ state }: Held): SessionDetail => ({
    ...state.summary,
    seq: state.seq,
    items: state.ids.flatMap((id) => state.items[id] ?? []),
    pending_approvals: [...state.approvals],
    todos: [...state.todos],
    context: state.context,
  });

  const summaries = (): Summary[] =>
    [...sessions.values()]
      .map((held) => held.state.summary)
      .sort((a, b) => b.updated_at - a.updated_at);

  const tellList = (message: object) => {
    const line = JSON.stringify(message);
    for (const listener of listListeners) listener(line);
  };

  function emit(id: string, body: Body) {
    const held = sessions.get(id);
    if (!held) return;
    const event = { ...body, seq: held.state.seq + 1, task_id: id } as SessionEvent;
    const before = held.state.summary;
    held.state = applyEvent(held.state, event, now());
    held.log.push(event);
    const line = JSON.stringify(event);
    for (const listener of held.listeners) listener(line);
    const after = held.state.summary;
    if (before !== after || event.type === "turn.completed") {
      held.state = { ...held.state, summary: { ...after, updated_at: now() } };
      tellList({ type: "session.updated", session: held.state.summary });
    }
  }

  function cancel(held: Held) {
    for (const timer of held.timers) clearTimeout(timer);
    held.timers.clear();
  }

  function play(id: string, steps: Step[]) {
    const held = sessions.get(id);
    if (!held) return;
    let at = 0;
    for (const [delay, event] of steps) {
      at += delay / speed;
      const timer = setTimeout(() => {
        held.timers.delete(timer);
        emit(id, event);
      }, at);
      held.timers.add(timer);
    }
  }

  const snapshotUsage = {
    input_tokens: 18_200,
    output_tokens: 2_300,
    cache_read_tokens: 40_000,
    estimated_cost_usd: 0,
    max_tokens: 250_000,
    max_cost_usd: 5,
  };
  const done = (stop: "completed" | "cancelled", duration_ms: number): Step => [
    300,
    { type: "turn.completed", stop, duration_ms, snapshot: snapshotUsage },
  ];

  function answerTurn(text: string): Step[] {
    requests += 1;
    const call = `m${requests}`;
    if (/push|approve/i.test(text)) {
      const approval: Approval = {
        request_id: `a-${requests}`,
        category: "git_push",
        description: "git push sends commits to a remote",
        command: "git push origin main",
        tool: "shell",
        rule_preview: "allow shell: git push origin *",
      };
      return [
        [200, { type: "turn.started" }],
        [400, { type: "tool.call", call_id: call, name: "shell", input: { command: "git push origin main" } }],
        [100, { type: "approval.request", ...approval }],
      ];
    }
    return [
      [200, { type: "turn.started" }],
      [300, { type: "thinking.delta", text: "Looking at the request and the files it touches. " }],
      [500, { type: "thinking.delta", text: "The change is small." }],
      [300, { type: "thinking.done", duration_ms: 1100 }],
      [200, { type: "agent.delta", text: "I'll check the current code first." }],
      [200, { type: "agent.message", text: "" }],
      [300, { type: "tool.call", call_id: call, name: "read_file", input: { path: "src/webhooks/deliver.ts" } }],
      [700, { type: "tool.result", call_id: call, content: "export async function deliver() {}", is_error: false }],
      [200, { type: "tool.call", call_id: `${call}t`, name: "shell", input: { command: "pnpm test" } }],
      [600, { type: "tool.output", call_id: `${call}t`, chunk: "✓ webhooks (14)\n" }],
      [600, { type: "tool.output", call_id: `${call}t`, chunk: "✓ events (22)\n" }],
      [400, { type: "tool.result", call_id: `${call}t`, content: "36 passed", is_error: false }],
      [300, { type: "agent.delta", text: "This is a reply from the mock server. " }],
      [300, { type: "agent.delta", text: "All **36 tests** pass." }],
      [200, { type: "agent.message", text: "" }],
      [100, { type: "context.usage", usage: context(81_000) }],
      done("completed", 5400),
    ];
  }

  function create(body: Record<string, unknown>): Held {
    created += 1;
    const id = `c-new${created}`;
    const held = hold({
      id,
      title: "New session",
      cwd: typeof body.cwd === "string" ? body.cwd : ORBIT,
      provider: typeof body.provider === "string" ? body.provider : "claude",
      model: typeof body.model === "string" ? body.model : "sonnet",
      effort: (body.effort as Summary["effort"]) ?? "high",
      mode: (body.mode as Summary["mode"]) ?? "approve",
      agent: null,
      updated_at: now(),
      message_count: 0,
      running: false,
      compacting: false,
      needs_approval: false,
      seq: 1,
      items: [],
      pending_approvals: [],
      todos: [],
      context: context(21_600),
    });
    tellList({ type: "session.created", session: held.state.summary });
    return held;
  }

  function route(method: string, url: URL, body: Record<string, unknown>): [number, unknown] {
    const path = url.pathname.split("/").filter(Boolean).slice(1).map(decodeURIComponent);
    const [area, id, action, sub, verb] = path;
    const missing: [number, unknown] = [404, { error: { code: "not_found", message: "not found" } }];
    if (scenario === "expired") {
      return [401, { error: { code: "unauthorized", message: "open the URL printed by `ocode ui`" } }];
    }
    if (area === "auth" && !id) return [204, null];
    if (area === "state") {
      return [
        200,
        {
          version: "0.1.0",
          protocol_version: 2,
          project: { root: ORBIT, name: "orbit-api", branch: "main" },
          git: { available: true, reason: null, root: ORBIT, branch: "main", head: "4c2d9e1", upstream: null, ahead: 0, behind: 0, staged: 0, unstaged: 2, untracked: 1, conflicted: 0, operation: null, linked_worktree: false },
          providers: [{ name: "claude", dialect: "claude_cli" }],
          modes: ["plan", "ask", "approve", "bypass"],
          efforts: ["off", "low", "medium", "high", "max"],
          agents: [],
          defaults: { provider: "claude", model: "sonnet", effort: "high", mode: "approve", auto_compact: true },
        },
      ];
    }
    if (area === "sessions") {
      if (!id) {
        return method === "POST" ? [201, detailOf(create(body))] : [200, { sessions: summaries() }];
      }
      const held = sessions.get(id);
      if (!held) return missing;
      if (!action) {
        if (method === "DELETE") {
          cancel(held);
          sessions.delete(id);
          tellList({ type: "session.deleted", id });
          return [204, null];
        }
        if (method === "PATCH") {
          const patch = body as SessionPatch;
          if (patch.title) emit(id, { type: "session.renamed", title: patch.title });
          if (patch.mode) emit(id, { type: "mode.changed", mode: patch.mode });
          if (patch.model) emit(id, { type: "model.changed", model: patch.model });
          if (patch.effort) held.state = { ...held.state, summary: { ...held.state.summary, effort: patch.effort } };
          return [200, held.state.summary];
        }
        return [200, detailOf(held)];
      }
      if (action === "messages") {
        const text = String(body.text ?? "");
        const steered = held.state.summary.running;
        emit(id, { type: "user.message", text, steered });
        if (!steered) {
          if (held.state.summary.title === "New session") {
            emit(id, { type: "session.renamed", title: text.slice(0, 60) });
          }
          list(id, text);
          play(id, answerTurn(text));
        }
        return [202, { steered }];
      }
      if (action === "interrupt") {
        const running = held.state.summary.running;
        cancel(held);
        for (const approval of held.state.approvals) {
          emit(id, { type: "approval.resolved", request_id: approval.request_id, decision: "deny" });
        }
        if (running) emit(id, { type: "turn.completed", stop: "cancelled", duration_ms: 48_000, snapshot: snapshotUsage });
        return [200, { interrupted: running }];
      }
      if (action === "compact") {
        play(id, [
          [100, { type: "compaction.started", trigger: "manual", tokens_before: 156_000 }],
          [1500, { type: "compaction.completed", trigger: "manual", tokens_before: 156_000, tokens_after: 21_000, summary: "## So far\n\nRetries moved behind a queue." }],
          [50, { type: "context.usage", usage: context(21_000) }],
        ]);
        return [202, null];
      }
      if (action === "context") return [200, held.state.context];
      if (action === "diff") return [200, diff];
      if (action === "checkpoints" && !sub) return [200, { checkpoints: checkpoints.get(id) ?? [] }];
      if (action === "revert" || (action === "checkpoints" && verb === "restore")) {
        return [200, { restored: ["src/webhooks/deliver.ts"], removed: [], skipped: [], undo: 4 }];
      }
      return missing;
    }
    if (area === "approvals" && id) {
      for (const [sessionId, held] of sessions) {
        const approval = held.state.approvals.find((one) => one.request_id === id);
        if (!approval) continue;
        const decision = body.decision as "approve" | "approve_always" | "deny";
        const tool = held.state.items[held.state.approvalItems[id] ?? ""];
        emit(sessionId, { type: "approval.resolved", request_id: id, decision });
        if (tool?.kind === "tool") {
          const refused = decision === "deny";
          play(sessionId, [
            [400, { type: "tool.result", call_id: tool.call_id, content: refused ? "denied by the user" : "Everything up-to-date", is_error: refused }],
            [400, { type: "agent.message", text: refused ? "I did not push. The commit stays local." : "Pushed." }],
            done("completed", 9000),
          ]);
        }
        return [204, null];
      }
      return missing;
    }
    if (area === "models") {
      return [200, { default_role: "worker", roles: [{ role: "worker", provider: "claude", model: "sonnet", effort: "high", context_window: 200000 }], providers: [{ name: "claude", dialect: "claude_cli", ready: true, models: ["opus", "sonnet", "haiku"].map((model) => ({ id: model, display_name: model, context_window: 200000 })), error: null }, { name: "openai", dialect: "openai", ready: false, models: [], error: null }] }];
    }
    if (area === "files") {
      const q = (url.searchParams.get("q") ?? "").toLowerCase();
      const files = ["src/webhooks/deliver.ts", "src/webhooks/queue.ts", "src/routes/events.ts", "CHANGELOG.md", "README.md"];
      return [200, { files: files.filter((file) => file.toLowerCase().includes(q)).map((file) => ({ path: file, is_dir: false })), truncated: false }];
    }
    if (area === "auth") {
      const claude = () => ({ status: { installed: true, version: "2.1.0", logged_in: loggedIn, plan: loggedIn ? "Max" : null, email: null }, error: null });
      if (id === "providers") {
        return [200, { providers: [{ name: "claude", dialect: "claude_cli", kind: "claude_cli", api_key_env: null, key_set: false }, { name: "openai", dialect: "openai", kind: "api_key", api_key_env: "OPENAI_API_KEY", key_set: false }], claude: claude() }];
      }
      if (action === "login" && sub === "cancel") {
        login = { state: "idle", message: null };
        return [204, null];
      }
      if (action === "login" && method === "POST") {
        login = { state: "running", message: null };
        setTimeout(() => {
          if (login.state !== "running") return;
          loggedIn = true;
          login = { state: "succeeded", message: null };
        }, 3000 / speed);
        return [202, login];
      }
      return [200, { login, claude: claude() }];
    }
    if (area === "settings") {
      if (method === "PATCH") Object.assign(settings, body.changes);
      return [200, { settings, overridden_by_project: [], providers: [], path: "/home/sam/.config/ocode/config.toml" }];
    }
    if (area === "trust") {
      if (method === "POST") trusted = true;
      const cwd = url.searchParams.get("cwd") ?? String(body.cwd ?? ORBIT);
      const has = cwd === ORBIT;
      return [200, { cwd, has_extensions: has, trusted, fingerprint: "b3-mock", mcp_servers: has ? [{ name: "db", command: "npx", args: ["orbit-db-mcp"], env: {}, url: null, header_names: [], enabled: true }] : [], hooks: has ? [{ event: "pre_tool", matcher: "shell", command: "./scripts/check.sh", timeout_ms: 60000 }] : [] }];
    }
    return missing;
  }

  /** A new turn gets a checkpoint, as on the real server. */
  function list(id: string, label: string) {
    const known = checkpoints.get(id) ?? [];
    const next: Checkpoint = { id: known.length + 1, session: id, commit: "9a1b2c3", label, created_at_ms: now(), head: "4c2d9e1", skipped: [] };
    checkpoints.set(id, [next, ...known]);
  }

  const fetcher: Fetch = async (input, init) => {
    if (scenario === "offline") throw new TypeError("offline");
    await Promise.resolve();
    const url = new URL(input, "http://mock.local");
    const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
    const [status, value] = route(init?.method ?? "GET", url, body);
    return new Response(value === null ? null : JSON.stringify(value), { status });
  };

  const socket: SocketFactory = (path) => {
    const url = new URL(path, "http://mock.local");
    const id = url.searchParams.get("session");
    const after = Number(url.searchParams.get("after") ?? 0);
    let detach = () => {};
    const connection: SocketLike = {
      onopen: null,
      onmessage: null,
      onclose: null,
      close: () => detach(),
    };
    const timer = setTimeout(() => {
      const held = id ? sessions.get(id) : undefined;
      if (scenario === "offline" || scenario === "expired" || (id && !held)) {
        connection.onclose?.({});
        return;
      }
      connection.onopen?.({});
      const send = (line: string) => connection.onmessage?.({ data: line });
      if (!held) {
        listListeners.add(send);
        detach = () => listListeners.delete(send);
        send(JSON.stringify({ type: "sessions", sessions: summaries() }));
        return;
      }
      held.listeners.add(send);
      detach = () => held.listeners.delete(send);
      const first = held.log[0]?.seq ?? held.state.seq + 1;
      if (after && after >= first - 1 && after <= held.state.seq) {
        for (const event of held.log) if (event.seq > after) send(JSON.stringify(event));
      } else {
        const detail = detailOf(held);
        send(JSON.stringify({ type: "snapshot", seq: detail.seq, session: detail }));
      }
    }, 0);
    const close = connection.close;
    connection.close = () => {
      clearTimeout(timer);
      close();
    };
    return connection;
  };

  return {
    fetch: fetcher,
    socket,
    emit,
    stop() {
      for (const held of sessions.values()) cancel(held);
    },
  };
}


