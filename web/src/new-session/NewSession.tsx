/** Placeholder: track C replaces this file. */
import { Dock } from "../dock/Dock";
import { useServerState, useT } from "../store/hooks";
import { Horizon } from "../ui";
import css from "./placeholder.module.css";

export function NewSession() {
  const t = useT();
  const server = useServerState();
  if (!server) return null;
  return (
    <div className={css.new}>
      <div className={css.inner}>
        <Horizon />
        <h2 className={css.heading}>{t("new.heading", { project: server.project.name })}</h2>
        <Dock sessionId={null} cwd={server.project.root} />
      </div>
    </div>
  );
}
