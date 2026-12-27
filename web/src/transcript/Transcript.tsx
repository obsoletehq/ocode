/** Placeholder: track B replaces this file. */
import { forwardRef, useImperativeHandle } from "react";
import type { TranscriptHandle, TranscriptProps } from "../contract/components";
import type { Item } from "../contract/types";
import { useItem, useItemIds, useT } from "../store/hooks";
import css from "./placeholder.module.css";

function Row({ sessionId, id }: { sessionId: string; id: string }) {
  const item = useItem<Item>(sessionId, id);
  if (item.kind === "user") return <p className={css.user}>{item.text}</p>;
  if (item.kind === "assistant") return <p className={css.answer}>{item.text}</p>;
  if (item.kind === "tool") return <p className={css.step}>{`${item.name} · ${item.status}`}</p>;
  if (item.kind === "error") return <p className={css.step}>{item.message}</p>;
  return null;
}

export const Transcript = forwardRef<TranscriptHandle, TranscriptProps>(function Transcript(
  { sessionId },
  ref,
) {
  const t = useT();
  const ids = useItemIds(sessionId);
  useImperativeHandle(ref, () => ({ scrollToLatest() {}, scrollToItem() {} }), []);
  return (
    <div className={css.scroll} role="log" aria-live="off" aria-label={t("transcript.log")}>
      <div className={css.column}>
        {ids.map((id) => (
          <Row key={id} sessionId={sessionId} id={id} />
        ))}
      </div>
    </div>
  );
});
