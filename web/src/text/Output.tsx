import { memo, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useT } from "../i18n/core";
import { cx } from "../ui/cx";
import { ansiLines, stripAnsi } from "./ansi";
import css from "./code.module.css";
import { LongText } from "./LongText";
import { visibleText } from "./safe";

const DIALOG = 2000;
const MAX_LINE = 4000;

/** Plain or coloured program output. `tail` keeps the end: live output and failures. */
export const Output = memo(function Output({
  text,
  label,
  fold,
  tail = false,
  live = false,
  expanded = false,
  onExpand,
}: {
  text: string;
  label: string;
  fold: number;
  tail?: boolean;
  /** Still growing: follows its end, and its height only grows. */
  live?: boolean;
  expanded?: boolean;
  onExpand?(): void;
}) {
  const t = useT();
  const region = useRef<HTMLPreElement>(null);
  const [dialog, setDialog] = useState(false);
  const [height, setHeight] = useState(0);
  const lines = useMemo(() => ansiLines(text), [text]);
  const huge = lines.length > DIALOG;
  const all = expanded && !huge && !live;
  const long = lines.length > fold;
  const shown = all ? lines : tail ? lines.slice(-fold) : lines.slice(0, fold);

  useLayoutEffect(() => {
    const element = region.current;
    if (!live || !element) return;
    element.scrollTop = element.scrollHeight;
    if (element.offsetHeight > height) setHeight(element.offsetHeight);
  }, [live, text, height]);

  return (
    <div className={css.code}>
      {/* A scrollable region has to be reachable to be scrolled with the keyboard. */}
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex */}
      <pre ref={region} className={cx(css.pre, css.output)} style={{ minHeight: live ? height : undefined }} tabIndex={0} role="region" aria-label={label}>
        <code>
          {shown.map((spans, line) => (
            <span key={line}>
              {spans.map((span, at) => (
                <span key={at} className={span.color ? css[span.color] : undefined}>
                  {visibleText(span.text.length > MAX_LINE ? `${span.text.slice(0, MAX_LINE)}…` : span.text)}
                </span>
              ))}
              {"\n"}
            </span>
          ))}
        </code>
      </pre>
      {long && !all && !live && (
        <button type="button" className={css.more} onClick={() => (huge ? setDialog(true) : onExpand?.())}>
          {t("transcript.showAllLines", { n: lines.length })}
        </button>
      )}
      {dialog && <LongText text={stripAnsi(text)} title={label} onClose={() => setDialog(false)} />}
    </div>
  );
});
