/**
 * The app's state and the only code that talks to the server: it signs in, follows the sockets,
 * feeds the reducer and carries out actions.
 */
import { createStore, type StoreApi } from "zustand/vanilla";
import { ApiError } from "../api/http";
import { connect, type Connection, type SocketFactory } from "../api/socket";
import type { Api } from "../contract/client";
import type { Actions, ConnectionState, ToastSpec } from "../contract/store";
import type {
  Approval,
  ListMessage,
  ServerState,
  SessionEvent,
  SessionMessage,
  Summary,
  UserItem,
} from "../contract/types";
import { t } from "../i18n/core";
import { readJson, writeJson } from "./prefs";
import { applyEvent, applySnapshot, emptySession, summaryOf, type SessionState } from "./reducer";

const KEPT_SESSIONS = 8;
const HIDDEN_FLUSH_MS = 250;
const SEEN_KEY = "ocode.seen";

export interface AppState {
  phase: "loading" | "ready" | "expired" | "unreachable";
  server: ServerState | null;
  summaries: Readonly<Record<string, Summary>>;
  listLoaded: boolean;
  listConnection: ConnectionState;
  /** Where each session sorts inside its project: moves only when the user writes to it. */
  rank: Readonly<Record<string, number>>;
  /** `updated_at` when the session was last visible in a focused window. */
  seen: Readonly<Record<string, number>>;
  failed: Readonly<Record<string, true>>;
  /** The question a waiting session asks, for its second line. */
  waiting: Readonly<Record<string, Approval>>;
  sessions: Readonly<Record<string, SessionState>>;
  sessionConnection: Readonly<Record<string, ConnectionState>>;
  openId: string | null;
  toast: (ToastSpec & { id: number }) | null;
}

export interface App {
  api: Api;
  store: StoreApi<AppState>;
  actions: Actions;
  /** Signs in and starts following the session list. */
  start(): Promise<void>;
  /** Follows one session; only the open one has a socket. */
  open(id: string | null): void;
  toast(spec: ToastSpec): void;
  dismissToast(id: number): void;
  /** Reconnect now: the window got focus or the network came back. */
  wake(): void;
  /** Marks the open session as read when the window is focused. */
  markRead(): void;
  markUnread(id: string): void;
  expire(): void;
  stop(): void;
}

export interface AppOptions {
  api: Api;
  socket: SocketFactory;
  /** The one-time token from the URL fragment, already removed from the address bar. */
  token: string | null;
  now?: () => number;
  /** Batches events; tests run it at once. */
  schedule?: (flush: () => void) => void;
  focused?: () => boolean;
}

const defaultSchedule = (flush: () => void) => {
  if (document.hidden) setTimeout(flush, HIDDEN_FLUSH_MS);
  else requestAnimationFrame(() => flush());
};

export function createApp(options: AppOptions): App {
  const { api, socket } = options;
  const now = options.now ?? Date.now;
  const schedule = options.schedule ?? defaultSchedule;
  const focused = options.focused ?? (() => document.hasFocus() && !document.hidden);

  const store = createStore<AppState>()(() => ({
    phase: "loading",
    server: null,
    summaries: {},
    listLoaded: false,
    listConnection: "connecting",
    rank: {},
    seen: readJson<Record<string, number>>(SEEN_KEY, {}),
    failed: {},
    waiting: {},
    sessions: {},
    sessionConnection: {},
    openId: null,
    toast: null,
  }));
  const { getState: get, setState: set } = store;

  let list: Connection | null = null;
  let stream: Connection | null = null;
  let queue: SessionEvent[] = [];
  let scheduled = false;
  let serial = 0;
  const recent: string[] = [];
  const asked = new Set<string>();

  const without = <T>(record: Readonly<Record<string, T>>, key: string) => {
    const { [key]: _gone, ...rest } = record;
    return rest;
  };

  function expire() {
    list?.close();
    stream?.close();
    list = stream = null;
    set({ phase: "expired" });
  }

  function setSeen(id: string, at: number) {
    if (get().seen[id] === at) return;
    const seen = { ...get().seen, [id]: at };
    set({ seen });
    writeJson(SEEN_KEY, seen);
  }

  function markRead() {
    const { openId, summaries, failed } = get();
    const summary = openId ? summaries[openId] : undefined;
    if (!openId || !summary || !focused()) return;
    setSeen(openId, summary.updated_at);
    if (failed[openId]) set({ failed: without(failed, openId) });
  }

  /** Fetches what a newly waiting session asks. */
  function ask(summary: Summary) {
    const id = summary.id;
    if (!summary.needs_approval) {
      asked.delete(id);
      if (get().waiting[id]) set({ waiting: without(get().waiting, id) });
      return;
    }
    if (asked.has(id)) return;
    asked.add(id);
    api.sessions.get(id).then(
      (detail) => {
        const first = detail.pending_approvals[0];
        if (first && asked.has(id)) set({ waiting: { ...get().waiting, [id]: first } });
      },
      () => asked.delete(id),
    );
  }

  function upsert(summary: Summary) {
    const { summaries, rank, sessions } = get();
    const session = sessions[summary.id];
    set({
      summaries: { ...summaries, [summary.id]: summary },
      rank: summary.id in rank ? rank : { ...rank, [summary.id]: summary.updated_at },
      sessions: session ? { ...sessions, [summary.id]: { ...session, summary } } : sessions,
    });
    ask(summary);
    markRead();
  }

  function removeLocal(id: string) {
    const { summaries, sessions } = get();
    const session = sessions[id];
    set({
      summaries: without(summaries, id),
      sessions: session ? { ...sessions, [id]: { ...session, gone: true } } : sessions,
    });
  }

  function onList(data: unknown) {
    const message = data as ListMessage;
    switch (message.type) {
      case "sessions": {
        const first = !get().listLoaded;
        const summaries = Object.fromEntries(message.sessions.map((summary) => [summary.id, summary]));
        const { rank, seen } = get();
        const nextRank = { ...rank };
        const nextSeen = { ...seen };
        for (const summary of message.sessions) {
          nextRank[summary.id] ??= summary.updated_at;
          // Sessions this device has never shown count as read on the first load.
          if (first) nextSeen[summary.id] ??= summary.updated_at;
        }
        set({ summaries, rank: nextRank, seen: nextSeen, listLoaded: true });
        writeJson(SEEN_KEY, nextSeen);
        for (const summary of message.sessions) ask(summary);
        markRead();
        break;
      }
      case "session.created":
      case "session.updated":
        upsert(message.session);
        break;
      case "session.deleted":
        removeLocal(message.id);
        break;
    }
  }

  function commit(id: string, session: SessionState) {
    const { sessions, summaries } = get();
    const before = sessions[id]?.summary;
    set({
      sessions: { ...sessions, [id]: session },
      // The list socket is the other source; only pass on what the event stream changed.
      summaries: before !== session.summary ? { ...summaries, [id]: session.summary } : summaries,
    });
  }

  function flush() {
    scheduled = false;
    const id = get().openId;
    const events = queue;
    queue = [];
    let session = id ? get().sessions[id] : undefined;
    if (!id || !session) return;
    for (const event of events) {
      if (event.task_id !== id) continue;
      if (session.seq && event.seq > session.seq + 1) {
        stream?.restart();
        break;
      }
      session = applyEvent(session, event, now());
      if (event.type === "turn.completed" && event.stop === "failed" && !focused()) {
        set({ failed: { ...get().failed, [id]: true } });
      }
    }
    commit(id, session);
    ask(session.summary);
    markRead();
  }

  function onSession(id: string, data: unknown) {
    if (get().openId !== id) return;
    const message = data as SessionMessage;
    if (message.type === "snapshot") {
      queue = [];
      commit(id, applySnapshot(get().sessions[id], message.session));
      markRead();
      return;
    }
    queue.push(message);
    if (!scheduled) {
      scheduled = true;
      schedule(flush);
    }
  }

  function markGone(id: string) {
    const session = get().sessions[id];
    const summary: Summary = session?.summary ?? {
      id,
      title: "",
      cwd: "",
      provider: "",
      model: "",
      effort: null,
      mode: "approve",
      agent: null,
      updated_at: 0,
      message_count: 0,
      running: false,
      compacting: false,
      needs_approval: false,
    };
    commit(id, { ...(session ?? emptySession(summary)), gone: true, loaded: true });
    if (get().openId === id) {
      stream?.close();
      stream = null;
    }
  }

  /** Why did a socket close? A 401 shows the expired page, a 404 the deleted one. */
  function probe(id: string | null) {
    const request = id ? api.sessions.get(id) : api.state();
    request.catch((error: unknown) => {
      if (error instanceof ApiError && error.status === 401) expire();
      else if (error instanceof ApiError && error.status === 404 && id) markGone(id);
    });
  }

  function open(id: string | null) {
    if (get().openId === id && (stream || !id)) return;
    stream?.close();
    stream = null;
    queue = [];
    set({ openId: id });
    if (!id || get().phase !== "ready") return;

    const summary = get().summaries[id];
    if (!get().sessions[id] && summary) commit(id, emptySession(summary));
    const at = recent.indexOf(id);
    if (at >= 0) recent.splice(at, 1);
    recent.unshift(id);
    for (const old of recent.splice(KEPT_SESSIONS)) set({ sessions: without(get().sessions, old) });
    markRead();

    stream = connect({
      factory: socket,
      path: () => {
        const session = get().sessions[id];
        const after = session?.loaded && session.seq ? `&after=${session.seq}` : "";
        return `/api/ws?session=${encodeURIComponent(id)}${after}`;
      },
      onMessage: (data) => onSession(id, data),
      onState: (state) => set({ sessionConnection: { ...get().sessionConnection, [id]: state } }),
      onDrop: () => probe(id),
    });
  }

  function toast(spec: ToastSpec) {
    serial += 1;
    set({ toast: { ...spec, id: serial } });
  }

  const reason = (error: unknown) => (error instanceof Error ? error.message : String(error));

  function patchLocal(id: string, patch: Partial<Summary>): () => void {
    const before = get().summaries[id] ?? get().sessions[id]?.summary;
    if (!before) return () => {};
    upsert({ ...before, ...patch });
    return () => upsert(before);
  }

  function setPending(id: string, update: (pending: readonly UserItem[]) => readonly UserItem[]) {
    const session = get().sessions[id];
    if (session) commit(id, { ...session, pending: update(session.pending) });
  }

  async function send(id: string, text: string) {
    serial += 1;
    const item: UserItem = {
      kind: "user",
      id: `p${serial}`,
      text,
      steered: get().summaries[id]?.running ?? false,
      pending: true,
    };
    setPending(id, (pending) => [...pending, item]);
    set({ rank: { ...get().rank, [id]: now() } });
    try {
      return await api.sessions.send(id, text);
    } catch (error) {
      setPending(id, (pending) => pending.filter((other) => other.id !== item.id));
      throw error;
    }
  }

  const actions: Actions = {
    send,
    async create(options, text) {
      const detail = await api.sessions.create(options);
      const summary = summaryOf(detail);
      upsert(summary);
      // Not loaded until the socket's snapshot: the message may be announced before it connects.
      commit(detail.id, emptySession(summary));
      try {
        await send(detail.id, text);
      } catch (error) {
        // Stay on the new-session screen with the text; do not leave an empty session behind.
        await api.sessions.remove(detail.id).catch(() => {});
        removeLocal(detail.id);
        throw error;
      }
      return detail.id;
    },
    async stop(id) {
      await api.sessions.interrupt(id);
    },
    async answer(id, requestId, decision) {
      try {
        await api.approvals.answer(requestId, decision);
      } catch (error) {
        if (!(error instanceof ApiError && error.status === 404)) throw error;
        const session = get().sessions[id];
        if (session) {
          const approvals = session.approvals.filter((approval) => approval.request_id !== requestId);
          commit(id, { ...session, approvals });
        }
        toast({ text: t("approval.closed") });
      }
    },
    async setMode(id, mode) {
      const undo = patchLocal(id, { mode });
      try {
        await api.sessions.patch(id, { mode });
      } catch (error) {
        undo();
        toast({ text: t("common.failed", { reason: reason(error) }) });
        throw error;
      }
    },
    async setModel(id, provider, model, effort) {
      const summary = await api.sessions.patch(id, { provider, model, ...(effort ? { effort } : {}) });
      upsert(summary);
    },
    async rename(id, title) {
      const undo = patchLocal(id, { title });
      try {
        await api.sessions.patch(id, { title });
      } catch (error) {
        undo();
        toast({ text: t("common.failed", { reason: reason(error) }) });
        throw error;
      }
    },
    async remove(id) {
      await api.sessions.remove(id);
      removeLocal(id);
    },
    async compact(id, instructions) {
      await api.sessions.compact(id, instructions);
    },
    filesChanged(id) {
      const session = get().sessions[id];
      if (session) {
        commit(id, { ...session, changes: session.changes + 1, checkpoints: session.checkpoints + 1 });
      }
    },
  };

  async function start() {
    try {
      if (options.token) await api.signIn(options.token);
      const server = await api.state();
      set({ server, phase: "ready" });
    } catch (error) {
      if (error instanceof ApiError && error.status === 401) expire();
      else set({ phase: "unreachable" });
      return;
    }
    list = connect({
      factory: socket,
      path: () => "/api/ws",
      onMessage: onList,
      onState: (listConnection) => set({ listConnection }),
      onDrop: () => probe(null),
    });
    const { openId } = get();
    if (openId) open(openId);
  }

  return {
    api,
    store,
    actions,
    start,
    open,
    toast,
    expire,
    markRead,
    dismissToast(id) {
      if (get().toast?.id === id) set({ toast: null });
    },
    wake() {
      list?.wake();
      stream?.wake();
    },
    markUnread(id) {
      setSeen(id, (get().summaries[id]?.updated_at ?? 1) - 1);
    },
    stop() {
      list?.close();
      stream?.close();
      list = stream = null;
    },
  };
}
