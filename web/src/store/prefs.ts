/** Device settings. `public/theme.js` reads the same key before the first paint. */
import { createStore } from "zustand/vanilla";
import type { Prefs } from "../contract/store";

const KEY = "ocode.prefs";

const DEFAULTS: Prefs = {
  theme: "system",
  textSize: "default",
  shiftTabModes: true,
  notifications: false,
  bypassConfirmed: false,
};

export function readJson<T extends object>(key: string, fallback: T): T {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(key) ?? "null");
    return value && typeof value === "object" ? { ...fallback, ...value } : fallback;
  } catch {
    return fallback;
  }
}

export function writeJson(key: string, value: unknown): void {
  try {
    localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // A full or blocked storage only loses the preference.
  }
}

const systemLight = () => globalThis.matchMedia?.("(prefers-color-scheme: light)");

export function applyPrefs(prefs: Prefs): void {
  const root = document.documentElement;
  const light = prefs.theme === "light" || (prefs.theme === "system" && systemLight()?.matches);
  root.dataset.theme = light ? "light" : "dark";
  if (prefs.textSize === "default") delete root.dataset.text;
  else root.dataset.text = prefs.textSize;
}

export const prefsStore = createStore<Prefs & { set(patch: Partial<Prefs>): void }>()((set, get) => ({
  ...readJson(KEY, DEFAULTS),
  set(patch) {
    set(patch);
    const { set: _set, ...prefs } = get();
    writeJson(KEY, prefs);
    applyPrefs(prefs);
  },
}));

export function watchSystemTheme(): void {
  systemLight()?.addEventListener("change", () => applyPrefs(prefsStore.getState()));
}
