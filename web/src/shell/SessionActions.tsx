/** Rename and delete, shared by the sidebar, header and palette. */
import { useEffect, useRef, useState } from "react";
import { useLocation, useRoute } from "wouter";
import { useT } from "../i18n/core";
import { useApp } from "../store/context";
import { useActions } from "../store/hooks";
import { uiStore, useUi } from "../store/ui";
import { Button, Dialog } from "../ui";
import css from "./shell.module.css";

export function RenameField({ id, title, onDone }: { id: string; title: string; onDone(): void }) {
  const t = useT();
  const actions = useActions();
  const [value, setValue] = useState(title);
  const done = useRef(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    // After a closing menu has given focus back.
    const timer = setTimeout(() => {
      input.current?.focus();
      input.current?.select();
    }, 50);
    return () => clearTimeout(timer);
  }, []);

  const finish = (save: boolean) => {
    if (done.current) return;
    done.current = true;
    const next = value.trim();
    // The action reports its own failure.
    if (save && next && next !== title) void actions.rename(id, next).catch(() => {});
    onDone();
  };

  return (
    <input
      ref={input}
      className={css.rename}
      aria-label={t("session.renameLabel")}
      value={value}
      onChange={(event) => setValue(event.target.value)}
      onBlur={() => finish(true)}
      onKeyDown={(event) => {
        event.stopPropagation();
        if (event.nativeEvent.isComposing) return;
        if (event.key === "Enter") finish(true);
        if (event.key === "Escape") {
          event.preventDefault();
          finish(false);
        }
      }}
    />
  );
}

export function DeleteDialog() {
  const t = useT();
  const app = useApp();
  const id = useUi((state) => state.deleting);
  const [, navigate] = useLocation();
  const [, route] = useRoute("/s/:id");
  if (!id) return null;
  const title = app.store.getState().summaries[id]?.title || t("sidebar.untitled");
  const close = () => uiStore.getState().set({ deleting: null });
  const remove = () => {
    close();
    app.actions.remove(id).then(
      () => {
        if (route?.id === id) navigate("/");
      },
      (error: unknown) =>
        app.toast({ text: t("common.failed", { reason: error instanceof Error ? error.message : String(error) }) }),
    );
  };
  return (
    <Dialog
      open
      onClose={close}
      title={t("session.deleteTitle", { title })}
      description={t("session.deleteBody")}
      actions={
        <>
          <Button onClick={close}>{t("common.cancel")}</Button>
          <Button className={css.danger} onClick={remove}>
            {t("session.delete")}
          </Button>
        </>
      }
    />
  );
}
