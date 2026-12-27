import type { Api } from "../contract/client";
import { parseWire } from "./wire";

export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
  ) {
    super(message);
    this.name = "ApiError";
  }
}

export type Fetch = (input: string, init?: RequestInit) => Promise<Response>;

export function createApi(fetcher: Fetch, onUnauthorized: () => void = () => {}): Api {
  async function request<T>(method: string, path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
    const init: RequestInit = { method, credentials: "same-origin" };
    if (body !== undefined) {
      init.body = JSON.stringify(body);
      init.headers = { "content-type": "application/json" };
    }
    if (signal) init.signal = signal;
    let response: Response;
    try {
      response = await fetcher(path, init);
    } catch (error) {
      if (signal?.aborted) throw error;
      throw new ApiError(0, "unreachable", "ocode did not answer");
    }
    if (!response.ok) {
      const failure = (await response.json().catch(() => null)) as {
        error?: { code?: string; message?: string };
      } | null;
      if (response.status === 401) onUnauthorized();
      throw new ApiError(
        response.status,
        failure?.error?.code ?? "internal",
        failure?.error?.message ?? `HTTP ${response.status}`,
      );
    }
    const text = await response.text();
    return (text ? parseWire(text) : undefined) as T;
  }

  const get = <T>(path: string, signal?: AbortSignal) => request<T>("GET", path, undefined, signal);
  const post = <T>(path: string, body?: unknown) => request<T>("POST", path, body);
  const session = (id: string) => `/api/sessions/${encodeURIComponent(id)}`;
  const query = (values: Record<string, string | number | undefined>) => {
    const params = new URLSearchParams();
    for (const [key, value] of Object.entries(values)) {
      if (value !== undefined) params.set(key, String(value));
    }
    const text = params.toString();
    return text ? `?${text}` : "";
  };

  return {
    signIn: (token) => post("/api/auth", { token }),
    state: () => get("/api/state"),
    sessions: {
      list: async () => (await get<{ sessions: never[] }>("/api/sessions")).sessions,
      get: (id) => get(session(id)),
      create: (body) => post("/api/sessions", body),
      patch: (id, body) => request("PATCH", session(id), body),
      remove: (id) => request("DELETE", session(id)),
      send: (id, text) => post(`${session(id)}/messages`, { text }),
      interrupt: (id) => post(`${session(id)}/interrupt`),
      compact: (id, instructions) => post(`${session(id)}/compact`, instructions ? { instructions } : {}),
      context: (id) => get(`${session(id)}/context`),
    },
    approvals: {
      answer: (requestId, decision) => post(`/api/approvals/${encodeURIComponent(requestId)}`, { decision }),
    },
    diff: {
      get: (id, base) =>
        get(
          `${session(id)}/diff${query({
            base: base.type,
            name: base.type === "branch" ? base.name : undefined,
            checkpoint: base.type === "checkpoint" ? base.id : undefined,
          })}`,
        ),
      revert: (id, paths, base) => post(`${session(id)}/revert`, { paths, base }),
    },
    checkpoints: {
      list: async (id) => (await get<{ checkpoints: never[] }>(`${session(id)}/checkpoints`)).checkpoints,
      restore: (id, checkpoint) => post(`${session(id)}/checkpoints/${checkpoint}/restore`),
    },
    models: (cwd) => get(`/api/models${query({ cwd })}`),
    files: (cwd, q, limit, signal) => get(`/api/files${query({ cwd, q, limit })}`, signal),
    auth: {
      providers: () => get("/api/auth/providers"),
      login: () => post("/api/auth/claude/login"),
      loginStatus: () => get("/api/auth/claude/login"),
      cancelLogin: () => post("/api/auth/claude/login/cancel"),
    },
    settings: {
      get: () => get("/api/settings"),
      patch: (changes) => request("PATCH", "/api/settings", { changes }),
    },
    trust: {
      get: (cwd) => get(`/api/trust${query({ cwd })}`),
      grant: (cwd, fingerprint) => post("/api/trust", { cwd, fingerprint }),
    },
  };
}
