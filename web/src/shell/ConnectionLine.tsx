/** "Reconnecting" and "ocode is not running", the top part of the dock. Renders nothing while connected. */
import { useT } from "../i18n/core";
import { useApp } from "../store/context";
import { useConnection } from "../store/hooks";
import { Button, StatusGlyph } from "../ui";
import css from "./connection.module.css";

export function ConnectionLine() {
  const t = useT();
  const app = useApp();
  const state = useConnection();
  if (state !== "reconnecting" && state !== "down") return null;
  return (
    <div className={css.line} role="status">
      {state === "reconnecting" && <StatusGlyph status="running" decorative />}
      <span className={css.text}>{t(state === "down" ? "connection.down" : "connection.reconnecting")}</span>
      {state === "down" && <Button onClick={app.wake}>{t("connection.retry")}</Button>}
    </div>
  );
}
