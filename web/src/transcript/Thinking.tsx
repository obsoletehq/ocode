import { ChevronRight } from "lucide-react";
import { useId } from "react";
import type { ThinkingItem } from "../contract/types";
import { useT } from "../i18n/core";
import { formatElapsed } from "../i18n/core/format";
import { Markdown } from "../text/Markdown";
import { visibleText } from "../text/safe";
import { cx } from "../ui/cx";
import css from "./transcript.module.css";
import { useNow } from "./useNow";
import { useOpen } from "./viewState";

const PREVIEW_CHARS = 600;

export function Thinking({
  item,
  live,
  since,
  show,
}: {
  item: ThinkingItem;
  /** Still streaming. */
  live: boolean;
  since: number | undefined;
  /** `show_thinking`: off leaves the duration only. */
  show: boolean;
}) {
  const t = useT();
  const id = useId();
  const [open, toggle] = useOpen(item.id, false);
  const now = useNow(live && since !== undefined);
  const hasText = show && item.text.trim() !== "";
  const label = live
    ? t("thinking.live", { t: since === undefined ? "" : formatElapsed(now - since) }).trim()
    : item.duration_ms === null
      ? t("thinking.plain")
      : t("thinking.done", { t: formatElapsed(item.duration_ms) });
  const icon = (
    <ChevronRight size={16} strokeWidth={1.75} className={cx(css.chevron, open && css.turned)} aria-hidden="true" />
  );
  return (
    <div>
      {hasText ? (
        <button type="button" className={css.step} aria-expanded={open} aria-controls={id} onClick={(event) => toggle(event.currentTarget)}>
          {icon}
          <span>{label}</span>
        </button>
      ) : (
        <div className={css.step}>
          <span className={css.blank} />
          <span>{label}</span>
        </div>
      )}
      {hasText && open && (
        <div id={id} className={css.sub}>
          <Markdown text={item.text} quiet />
        </div>
      )}
      {hasText && !open && live && (
        // The tail only, in a box of fixed height: thinking must not push the page.
        <div className={css.preview} aria-hidden="true">
          <p>{visibleText(item.text.slice(-PREVIEW_CHARS).trimEnd())}</p>
        </div>
      )}
      {live && <span className="sr" role="status">{t("thinking.live", { t: "" }).trim()}</span>}
    </div>
  );
}
