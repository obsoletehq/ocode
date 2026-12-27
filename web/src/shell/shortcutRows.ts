import type { MessageKey } from "../i18n/core";
import { keys } from "./hooks";

type Name = Exclude<Extract<MessageKey, `shortcuts.${string}`>, "shortcuts.title">;

/** The table of docs/DESIGN.md section 5, for the dialog and for Settings. */
export function shortcutRows(): [Name, string][] {
  return [
    ["shortcuts.palette", keys("mod", "K")],
    ["shortcuts.newSession", keys("mod", "shift", "O")],
    ["shortcuts.nextWaiting", keys("mod", "shift", "A")],
    ["shortcuts.previousSession", keys("alt", "↑")],
    ["shortcuts.nextSession", keys("alt", "↓")],
    ["shortcuts.sidebar", keys("mod", "B")],
    ["shortcuts.panel", keys("mod", "J")],
    ["shortcuts.changes", keys("alt", "1")],
    ["shortcuts.context", keys("alt", "2")],
    ["shortcuts.checkpoints", keys("alt", "3")],
    ["shortcuts.todos", keys("alt", "4")],
    ["shortcuts.composer", "/"],
    ["shortcuts.send", keys("enter")],
    ["shortcuts.newLine", keys("shift", "enter")],
    ["shortcuts.stop", "Esc"],
    ["shortcuts.allowOnce", keys("mod", "enter")],
    ["shortcuts.answer", "1 2 3"],
    ["shortcuts.nextMode", keys("shift", "Tab")],
    ["shortcuts.modelMenu", keys("alt", "M")],
    ["shortcuts.latest", "End"],
    ["shortcuts.foldSteps", keys("alt", "Click")],
    ["shortcuts.find", keys("mod", "shift", "F")],
    ["shortcuts.settings", keys("mod", ",")],
    ["shortcuts.list", "?"],
  ];
}
