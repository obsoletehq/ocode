import { useEffect, useState } from "react";
import { useStore } from "zustand";
import { useT } from "../i18n/core";
import { useApp } from "../store/context";
import { Button } from "./Button";
import css from "./ui.module.css";

const SHOWN_MS = 6000;
const UNDO_MS = 10_000;

const inTextField = (target: EventTarget | null) =>
  target instanceof HTMLElement && (target.isContentEditable || /^(INPUT|TEXTAREA)$/.test(target.tagName));

/** One at a time, above the dock; pauses on hover and focus. */
export function ToastRegion() {
  const app = useApp();
  const t = useT();
  const toast = useStore(app.store, (state) => state.toast);
  const [paused, setPaused] = useState(false);

  useEffect(() => {
    if (!toast || paused) return;
    const timer = setTimeout(() => app.dismissToast(toast.id), toast.undo ? UNDO_MS : SHOWN_MS);
    return () => clearTimeout(timer);
  }, [app, toast, paused]);

  useEffect(() => {
    if (!toast?.undo || !toast.action) return;
    const action = toast.action;
    const onKey = (event: KeyboardEvent) => {
      if (event.code !== "KeyZ" || !(event.metaKey || event.ctrlKey) || event.shiftKey) return;
      if (inTextField(event.target)) return;
      event.preventDefault();
      action.run();
      app.dismissToast(toast.id);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [app, toast]);

  return (
    <div className={css.toastRegion} role="status">
      {toast && (
        <div
          key={toast.id}
          className={css.toast}
          onPointerEnter={() => setPaused(true)}
          onPointerLeave={() => setPaused(false)}
          onFocus={() => setPaused(true)}
          onBlur={() => setPaused(false)}
        >
          <span>{toast.text}</span>
          {toast.action && (
            <Button
              onClick={() => {
                toast.action?.run();
                app.dismissToast(toast.id);
              }}
            >
              {toast.action.label || t("common.undo")}
            </Button>
          )}
        </div>
      )}
    </div>
  );
}
