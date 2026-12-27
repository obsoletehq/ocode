/** Placeholder: track C replaces this file. It can send, stop and answer. */
import { useState, type FormEvent } from "react";
import type { DockProps } from "../contract/components";
import { ConnectionLine } from "../shell/ConnectionLine";
import { useActions, useApprovals, useSession, useT, useToast } from "../store/hooks";
import { Button } from "../ui";
import css from "./placeholder.module.css";

export function Dock({ sessionId, cwd }: DockProps) {
  const t = useT();
  const actions = useActions();
  const toast = useToast();
  const session = useSession(sessionId ?? "");
  const approval = useApprovals(sessionId ?? "")[0];
  const [text, setText] = useState("");
  const running = session?.summary.running ?? false;

  const fail = (error: unknown) =>
    toast({ text: t("composer.sendFailed", { reason: error instanceof Error ? error.message : String(error) }) });
  const submit = (event: FormEvent) => {
    event.preventDefault();
    const message = text.trim();
    if (!message) return;
    setText("");
    const sent = sessionId ? actions.send(sessionId, message) : actions.create({ cwd }, message);
    sent.catch((error: unknown) => {
      setText(message);
      fail(error);
    });
  };

  return (
    <div className={css.dock}>
      <form className={css.box} onSubmit={submit}>
        <ConnectionLine />
        {sessionId && approval && (
          <div className={css.ask} data-approval tabIndex={-1}>
            <code>{approval.command}</code>
            <Button variant="primary" onClick={() => void actions.answer(sessionId, approval.request_id, "approve").catch(fail)}>
              {t("approval.allowOnce")}
            </Button>
            <Button onClick={() => void actions.answer(sessionId, approval.request_id, "deny").catch(fail)}>
              {t("approval.deny")}
            </Button>
          </div>
        )}
        <textarea
          data-composer
          className={css.input}
          rows={2}
          aria-label={t("composer.label")}
          placeholder={running ? t("composer.running") : t("composer.placeholder")}
          value={text}
          onChange={(event) => setText(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
              submit(event);
            }
          }}
        />
        <div className={css.bar}>
          {sessionId && running && (
            <Button onClick={() => void actions.stop(sessionId).catch(fail)}>{t("composer.stop")}</Button>
          )}
          <Button type="submit" variant={text.trim() ? "primary" : "default"}>
            {t("composer.send")}
          </Button>
        </div>
      </form>
    </div>
  );
}
