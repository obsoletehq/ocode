import type { SessionStatus } from "../contract/store";
import { useT } from "../i18n/core";
import { cx } from "./cx";
import { Mark } from "./Mark";
import css from "./ui.module.css";

/** 14 px status of a session or step. `decorative` when the row's label already says the state. */
export function StatusGlyph({ status, decorative = false }: { status: SessionStatus; decorative?: boolean }) {
  const t = useT();
  if (status === "idle") return <span className={css.glyph} aria-hidden="true" />;
  const name = t(`status.${status}`);
  return (
    <span
      className={cx(css.glyph, css[status])}
      {...(decorative ? { "aria-hidden": true } : { role: "img", "aria-label": name })}
    >
      {status === "running" && <Mark size={14} />}
      {status === "needs" && <Mark size={14} waiting />}
      {status === "failed" && (
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="3.4" strokeLinecap="round">
          <path d="M5.5 5.5l13 13M18.5 5.5l-13 13" />
        </svg>
      )}
    </span>
  );
}
