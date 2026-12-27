/**
 * Global keys. They compare `event.code`, so they work on any keyboard layout. The composer's and
 * the approval card's own keys belong to the dock.
 */
import { useEffect } from "react";
import { useLocation } from "wouter";
import type { PanelTab } from "../contract/store";
import { useApp } from "../store/context";
import { openPanel, uiStore } from "../store/ui";
import { goToSession, openSessionId, togglePanel, toggleSidebar } from "./commands";
import { isMac } from "./hooks";

const TABS: PanelTab[] = ["changes", "context", "checkpoints", "todos"];
const QUIET_AFTER_LAYER_MS = 300;

const typing = (target: EventTarget | null) =>
  target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName));

const composer = () => document.querySelector<HTMLElement>("[data-composer]");

/** F6 walks the regions that are on screen. */
function nextRegion(back: boolean) {
  const regions = ["sidebar", "header", "transcript", "dock", "panel"].flatMap((name) => {
    const found = document.querySelector<HTMLElement>(`[data-region="${name}"]`);
    return found && !found.closest("[hidden]") ? [found] : [];
  });
  if (!regions.length) return;
  const at = regions.findIndex((region) => region.contains(document.activeElement));
  const step = at < 0 && back ? 0 : back ? -1 : 1;
  const next = regions[(at + step + regions.length) % regions.length];
  if (next?.dataset.region === "dock") (composer() ?? next).focus();
  else next?.focus();
}

export function useShortcuts(): void {
  const app = useApp();
  const [, navigate] = useLocation();

  useEffect(() => {
    let layerClosed = -Infinity;
    const onKey = (event: KeyboardEvent) => {
      // A menu, dialog or field that handled the key has said so.
      if (event.defaultPrevented) {
        if (event.key === "Escape") layerClosed = performance.now();
        return;
      }
      if (event.isComposing) return;
      const ui = uiStore.getState();
      const mod = isMac() ? event.metaKey : event.ctrlKey;
      const take = (run: () => void) => {
        event.preventDefault();
        run();
      };
      if (event.code === "F6") return take(() => nextRegion(event.shiftKey));
      if (ui.dialog === "palette" && mod && event.code === "KeyK") return take(() => ui.set({ dialog: null }));
      // Nothing else reaches past an open dialog or drawer.
      if (ui.dialog || ui.drawer || ui.deleting) return;

      if (mod && !event.altKey) {
        if (event.shiftKey) {
          if (event.code === "KeyO") return take(() => navigate("/"));
          if (event.code === "KeyA") return take(() => goToSession(app, navigate, "waiting"));
          return;
        }
        if (event.code === "KeyK") return take(() => ui.set({ dialog: "palette" }));
        if (event.code === "KeyB") return take(toggleSidebar);
        if (event.code === "KeyJ") return take(togglePanel);
        if (event.code === "Comma") return take(() => navigate("/settings"));
        return;
      }
      if (event.altKey && !event.metaKey && !event.ctrlKey) {
        if (event.code === "ArrowUp") return take(() => goToSession(app, navigate, -1));
        if (event.code === "ArrowDown") return take(() => goToSession(app, navigate, 1));
        const tab = TABS[["Digit1", "Digit2", "Digit3", "Digit4"].indexOf(event.code)];
        if (tab && openSessionId()) return take(() => openPanel(tab));
        return;
      }
      if (event.metaKey || event.ctrlKey) return;

      if (event.key === "Escape") {
        if (ui.expanded) return take(() => ui.set({ expanded: false }));
        if (event.target instanceof Element && event.target.closest("[data-approval]")) {
          return take(() => composer()?.focus());
        }
        const id = openSessionId();
        if (!id || event.repeat || performance.now() - layerClosed < QUIET_AFTER_LAYER_MS) return;
        const summary = app.store.getState().summaries[id];
        if (summary?.running || summary?.compacting) {
          return take(() => void app.actions.stop(id).catch(() => {}));
        }
        return;
      }
      if (typing(event.target)) return;
      if (event.code === "Slash") {
        return take(() => {
          if (event.shiftKey) ui.set({ dialog: "shortcuts" });
          else composer()?.focus();
        });
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [app, navigate]);
}
