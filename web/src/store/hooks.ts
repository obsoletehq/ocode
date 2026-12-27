/** The hooks every track reads the app through. */
import { useMemo } from "react";
import { useStore } from "zustand";
import { useShallow } from "zustand/react/shallow";
import type { Api } from "../contract/client";
import type {
  Actions,
  ConnectionState,
  Prefs,
  ProjectGroup,
  SessionRow,
  SessionView,
  ToastSpec,
} from "../contract/store";
import type { Approval, ContextUsage, Item, ServerState, TodoItem } from "../contract/types";
import type { AppState } from "./app";
import { useApp } from "./context";
import { prefsStore } from "./prefs";
import { groupSessions, worstConnection } from "./selectors";

export { useT } from "../i18n/core";

function useAppState<T>(selector: (state: AppState) => T): T {
  return useStore(useApp().store, selector);
}

export function useSessions(): { groups: ProjectGroup[]; waiting: SessionRow[] } {
  const input = useAppState(
    useShallow((state) => ({
      summaries: state.summaries,
      seen: state.seen,
      failed: state.failed,
      rank: state.rank,
    })),
  );
  return useMemo(() => groupSessions(input), [input]);
}

export function useSession(id: string): SessionView | undefined {
  return useAppState(
    useShallow((state) => {
      const session = state.sessions[id];
      const summary = session?.summary ?? state.summaries[id];
      if (!summary) return undefined;
      return {
        summary,
        loaded: session?.loaded ?? false,
        gone: session?.gone ?? false,
        connection: worstConnection([state.listConnection, state.sessionConnection[id]]),
        turnStartedAt: session?.turnStartedAt ?? null,
        turns: session?.turns ?? EMPTY,
        startedAt: session?.startedAt ?? EMPTY,
        refusals: session?.refusals ?? EMPTY,
        approvalItems: session?.approvalItems ?? EMPTY,
        subagents: session?.subagents ?? EMPTY,
        budget: session?.budget ?? null,
        timedOut: session?.timedOut ?? false,
        changes: session?.changes ?? 0,
        checkpoints: session?.checkpoints ?? 0,
      };
    }),
  );
}

const EMPTY = Object.freeze({});
const NONE: readonly never[] = Object.freeze([]);

/** Ids in order, messages still on their way last. Changes only when an item is added. */
export function useItemIds(id: string): readonly string[] {
  const [ids, pending] = useAppState(
    useShallow((state) => [state.sessions[id]?.ids ?? NONE, state.sessions[id]?.pending ?? NONE] as const),
  );
  return useMemo(
    () => (pending.length ? [...ids, ...pending.map((item) => item.id)] : ids),
    [ids, pending],
  );
}

/** Call with an id from `useItemIds`. */
export function useItem<T extends Item>(id: string, itemId: string): T {
  return useAppState((state) => {
    const session = state.sessions[id];
    return (session?.items[itemId] ?? session?.pending.find((item) => item.id === itemId)) as T;
  });
}

export function useApprovals(id: string): readonly Approval[] {
  return useAppState((state) => state.sessions[id]?.approvals ?? NONE);
}

export function useTodos(id: string): readonly TodoItem[] {
  return useAppState((state) => state.sessions[id]?.todos ?? NONE);
}

export function useContextUsage(id: string): ContextUsage | null {
  return useAppState((state) => state.sessions[id]?.context ?? null);
}

export function useActions(): Actions {
  return useApp().actions;
}

export function useApi(): Api {
  return useApp().api;
}

export function useServerState(): ServerState | null {
  return useAppState((state) => state.server);
}

export function useConnection(): ConnectionState {
  return useAppState((state) =>
    worstConnection([
      state.listConnection,
      state.openId ? state.sessionConnection[state.openId] : undefined,
    ]),
  );
}

export function useToast(): (spec: ToastSpec) => void {
  return useApp().toast;
}

export function usePrefs(): Prefs & { set(patch: Partial<Prefs>): void } {
  return useStore(prefsStore);
}

/** `openPanel("context")`, `openFile(path)`: for menus and file chips. */
export { openFile, openPanel } from "./ui";
