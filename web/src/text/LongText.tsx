/** Very long text in a dialog: only the lines on screen are rendered. */
import { useVirtualizer } from "@tanstack/react-virtual";
import { useMemo, useState } from "react";
import { useT } from "../i18n/core";
import { Dialog } from "../ui";
import { CopyButton } from "./CopyButton";
import css from "./code.module.css";
import { visibleText } from "./safe";

const LINE = 20;
const MAX_LINE = 2000;

/** Also breaks lines that are too long for one row, so that nothing is left out. */
export function rows(text: string): string[] {
  const out: string[] = [];
  for (const line of text.split("\n")) {
    if (line.length <= MAX_LINE) out.push(line);
    else for (let at = 0; at < line.length; at += MAX_LINE) out.push(line.slice(at, at + MAX_LINE));
  }
  if (out.length > 1 && out.at(-1) === "") out.pop();
  return out;
}

export function LongText({ text, title, onClose }: { text: string; title: string; onClose(): void }) {
  const t = useT();
  const lines = useMemo(() => rows(text), [text]);
  const [scroller, setScroller] = useState<HTMLDivElement | null>(null);
  const virtual = useVirtualizer({
    count: lines.length,
    getScrollElement: () => scroller,
    estimateSize: () => LINE,
    overscan: 20,
    initialRect: { width: 600, height: 400 },
  });
  return (
    <Dialog open onClose={onClose} title={title} wide actions={<CopyButton text={text} label={t("code.copy")} />}>
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex */}
      <div ref={setScroller} className={css.long} tabIndex={0} role="region" aria-label={title}>
        <div style={{ height: virtual.getTotalSize(), position: "relative" }}>
          {virtual.getVirtualItems().map((row) => (
            <div key={row.key} className={css.longLine} style={{ transform: `translateY(${row.start}px)` }}>
              {visibleText(lines[row.index] ?? "")}
            </div>
          ))}
        </div>
      </div>
    </Dialog>
  );
}
