/** The app's actions, as the palette and the shortcut handler share them. */
import type { PanelTab, SessionRow } from "../contract/store";
import type { TFunction } from "../i18n/core";
import type { App } from "../store/app";
import { groupSessions } from "../store/selectors";
import { closePanel, openPanel, uiStore } from "../store/ui";
import { keys } from "./hooks";

export interface Command {
  id: string;
  group: "actions" | "settings";
  label: string;
  shortcut?: string;
  run(): void;
}

const TABS: PanelTab[] = ["changes", "context", "checkpoints", "todos"];
const SECTIONS = ["general", "models", "permissions", "context", "limits", "providers", "extensions", "shortcuts"] as const;

export const openSessionId = (): string | null => {
  const match = /^\/s\/([^/]+)/.exec(location.pathname);
  return match?.[1] ? decodeURIComponent(match[1]) : null;
};

/** Waiting first, then each project's sessions, as the sidebar lists them. */
export function listedSessions(app: App): SessionRow[] {
  const { groups, waiting } = groupSessions(app.store.getState());
  return [...waiting, ...groups.flatMap((group) => group.sessions)];
}

export function goToSession(app: App, navigate: (to: string) => void, step: "waiting" | 1 | -1): void {
  const rows = listedSessions(app);
  const current = openSessionId();
  const at = rows.findIndex((row) => row.summary.id === current);
  let next: SessionRow | undefined;
  if (step === "waiting") {
    const waiting = rows.filter((row) => row.status === "needs");
    const from = waiting.findIndex((row) => row.summary.id === current);
    next = waiting[(from + 1) % waiting.length];
  } else {
    next = at < 0 ? rows[0] : rows[at + step];
  }
  if (next) navigate(`/s/${encodeURIComponent(next.summary.id)}`);
}

export function toggleSidebar(): void {
  const ui = uiStore.getState();
  if (window.innerWidth < 1024) ui.set({ drawer: ui.drawer === "sidebar" ? null : "sidebar" });
  else ui.set({ sidebarCollapsed: !ui.sidebarCollapsed });
}

export function togglePanel(): void {
  const ui = uiStore.getState();
  if (!openSessionId()) return;
  if (window.innerWidth >= 1024 ? ui.panelOpen : ui.drawer === "panel") closePanel();
  else openPanel();
}

export function commands(app: App, t: TFunction, navigate: (to: string) => void): Command[] {
  const action = (id: string, label: string, run: () => void, shortcut?: string): Command => ({
    id,
    group: "actions",
    label,
    run,
    ...(shortcut ? { shortcut } : {}),
  });
  const set = uiStore.getState().set;
  const list = [
    action("new", t("sidebar.newSession"), () => navigate("/"), keys("mod", "shift", "O")),
    action("waiting", t("shortcuts.nextWaiting"), () => goToSession(app, navigate, "waiting"), keys("mod", "shift", "A")),
    action("sidebar", t("shortcuts.sidebar"), toggleSidebar, keys("mod", "B")),
  ];
  const id = openSessionId();
  if (id) {
    list.push(action("panel", t("shortcuts.panel"), togglePanel, keys("mod", "J")));
    TABS.forEach((tab, index) => {
      list.push(action(tab, t(`tabs.${tab}`), () => openPanel(tab), keys("alt", String(index + 1))));
    });
    const compact = () =>
      void app.actions.compact(id).catch((error: unknown) =>
        app.toast({ text: t("common.failed", { reason: error instanceof Error ? error.message : String(error) }) }),
      );
    list.push(
      action("rename", t("session.rename"), () => set({ renaming: { id, where: "header" } })),
      action("compact", t("session.compact"), compact),
      action("delete", t("session.delete"), () => set({ deleting: id })),
    );
  }
  list.push(action("shortcuts", t("shortcuts.list"), () => set({ dialog: "shortcuts" }), "?"));
  return [
    ...list,
    ...SECTIONS.map((section): Command => ({
      id: `settings-${section}`,
      group: "settings",
      label: t(`settings.${section}`),
      run: () => navigate(`/settings/${section}`),
    })),
  ];
}
