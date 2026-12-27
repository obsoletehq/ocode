/** Where the shell's parts are: sizes persist per device, open layers do not. */
import { useStore } from "zustand";
import { createStore } from "zustand/vanilla";
import type { PanelTab } from "../contract/store";
import { readJson, writeJson } from "./prefs";

const KEY = "ocode.layout";

export const SIDEBAR = { min: 220, max: 360, initial: 264 } as const;
export const PANEL = { min: 320, max: 760, initial: 400 } as const;

interface Saved {
  sidebarWidth: number;
  sidebarCollapsed: boolean;
  panelWidth: number;
  panelOpen: boolean;
  /** Once closed by hand the panel never opens by itself. */
  panelClosed: boolean;
  panelTab: PanelTab;
  foldedGroups: string[];
}

export interface UiState extends Saved {
  drawer: "sidebar" | "panel" | null;
  /** The session the delete question is about. */
  deleting: string | null;
  /** The session being renamed, and where the field is. */
  renaming: { id: string; where: "sidebar" | "header" } | null;
  dialog: "palette" | "shortcuts" | null;
  expanded: boolean;
  focusFile: { path: string; nonce: number } | null;
  set(patch: Partial<Omit<UiState, "set">>): void;
}

const defaults: Saved = {
  sidebarWidth: SIDEBAR.initial,
  sidebarCollapsed: false,
  panelWidth: PANEL.initial,
  panelOpen: false,
  panelClosed: false,
  panelTab: "changes",
  foldedGroups: [],
};

export const uiStore = createStore<UiState>()((set, get) => ({
  ...readJson<Saved>(KEY, defaults),
  drawer: null,
  deleting: null,
  renaming: null,
  dialog: null,
  expanded: false,
  focusFile: null,
  set(patch) {
    set(patch);
    const state = get();
    writeJson(KEY, Object.fromEntries(Object.keys(defaults).map((key) => [key, state[key as keyof Saved]])));
  },
}));

export function useUi<T>(selector: (state: UiState) => T): T {
  return useStore(uiStore, selector);
}

export type Width = "wide" | "medium" | "narrow" | "phone";

export const widthOf = (pixels: number): Width =>
  pixels >= 1200 ? "wide" : pixels >= 1024 ? "medium" : pixels >= 640 ? "narrow" : "phone";

/** Opens the panel on a tab, beside the column or as a drawer, whatever the window allows. */
export function openPanel(tab?: PanelTab): void {
  const beside = window.innerWidth >= 1024;
  uiStore.getState().set({
    ...(tab ? { panelTab: tab } : {}),
    ...(beside ? { panelOpen: true } : { drawer: "panel" }),
  });
}

export function openFile(path: string): void {
  const nonce = (uiStore.getState().focusFile?.nonce ?? 0) + 1;
  uiStore.getState().set({ focusFile: { path, nonce } });
  openPanel("changes");
}

export function closePanel(): void {
  uiStore.getState().set({ panelOpen: false, panelClosed: true, expanded: false, drawer: null });
}
