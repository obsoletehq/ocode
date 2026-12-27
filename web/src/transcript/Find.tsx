/** Find in session: searches the loaded items, including those not on screen. */
import { ChevronDown, ChevronUp, X } from "lucide-react";
import { useMemo, useState, type RefObject } from "react";
import type { Item } from "../contract/types";
import { useT } from "../i18n/core";
import { IconButton } from "../ui/Button";
import { findItems } from "./model";
import css from "./transcript.module.css";

export function Find({
  items,
  input,
  onReveal,
  onClose,
}: {
  items: readonly Item[];
  input: RefObject<HTMLInputElement | null>;
  onReveal(id: string): void;
  onClose(): void;
}) {
  const t = useT();
  const [query, setQuery] = useState("");
  const [current, setCurrent] = useState<string | null>(null);
  const matches = useMemo(() => findItems(items, query), [items, query]);
  const at = current === null ? -1 : matches.indexOf(current);

  const go = (id: string | undefined) => {
    if (!id) return;
    setCurrent(id);
    onReveal(id);
  };
  // The newest match first, then towards the start of the session.
  const step = (by: number) =>
    go(at < 0 ? matches.at(-1) : matches[(at + by + matches.length) % matches.length]);

  return (
    <div className={css.find} role="search">
      <input
        ref={input}
        type="search"
        aria-label={t("transcript.find")}
        placeholder={t("transcript.find")}
        value={query}
        autoFocus
        onChange={(event) => {
          setQuery(event.target.value);
          setCurrent(null);
        }}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if (event.key === "Enter") {
            event.preventDefault();
            step(event.shiftKey ? 1 : -1);
          } else if (event.key === "Escape") {
            // Handled here: the turn must not stop.
            event.preventDefault();
            onClose();
          }
        }}
      />
      <span className={css.findCount} role="status">
        {!query ? "" : !matches.length ? t("find.none") : t("find.count", { n: at + 1 || "–", total: matches.length })}
      </span>
      <IconButton label={t("find.previous")} onClick={() => step(-1)}>
        <ChevronUp size={14} strokeWidth={1.75} aria-hidden="true" />
      </IconButton>
      <IconButton label={t("find.next")} onClick={() => step(1)}>
        <ChevronDown size={14} strokeWidth={1.75} aria-hidden="true" />
      </IconButton>
      <IconButton label={t("find.close")} onClick={onClose}>
        <X size={14} strokeWidth={1.75} aria-hidden="true" />
      </IconButton>
    </div>
  );
}
