import { WrapText } from "lucide-react";
import { memo, useLayoutEffect, useRef, useState } from "react";
import type { CodeBlockProps } from "../contract/components";
import { useT } from "../i18n/core";
import { cx } from "../ui/cx";
import { IconButton } from "../ui";
import { CopyButton } from "./CopyButton";
import { lineCount } from "./highlight";
import { Highlighted } from "./Highlighted";
import { LongText } from "./LongText";
import css from "./code.module.css";
import { useHighlight } from "./useHighlight";

const FOLD = 24;
const DIALOG = 2000;
/** A few enormous lines are as heavy as many short ones. */
const FOLD_CHARS = 20_000;
const DIALOG_CHARS = 200_000;

export interface CodeViewProps extends CodeBlockProps {
  /** Still streaming: highlight sparingly. */
  open?: boolean;
  /** No language bar and no frame: the caller provides one. */
  bare?: boolean;
  /** Lines shown before "Show all". */
  fold?: number;
  /** Fold to the end of the text instead of its start. */
  tail?: boolean;
  lineNumbers?: boolean;
  /** Controlled by the caller, so that it survives unmounting. */
  expanded?: boolean;
  onExpand?(): void;
}

function cut(code: string, lines: number, tail: boolean): string {
  let text = code.endsWith("\n") ? code.slice(0, -1) : code;
  let at = tail ? text.length : -1;
  for (let count = 0; count < lines; count += 1) {
    at = tail ? text.lastIndexOf("\n", at - 1) : text.indexOf("\n", at + 1);
    if (at < (tail ? 1 : 0)) break;
    if (count === lines - 1) text = tail ? text.slice(at + 1) : text.slice(0, at);
  }
  if (text.length <= FOLD_CHARS) return text;
  return tail ? text.slice(-FOLD_CHARS) : text.slice(0, FOLD_CHARS);
}

export const CodeView = memo(function CodeView({
  code,
  language,
  label,
  open = false,
  bare = false,
  fold = FOLD,
  tail = false,
  lineNumbers = false,
  expanded,
  onExpand,
}: CodeViewProps) {
  const t = useT();
  const region = useRef<HTMLPreElement>(null);
  const [wrap, setWrap] = useState(false);
  const [own, setOwn] = useState(false);
  const [dialog, setDialog] = useState(false);
  const all = expanded ?? own;
  const total = lineCount(code);
  const long = total > fold || code.length > FOLD_CHARS;
  const huge = total > DIALOG || code.length > DIALOG_CHARS;
  const shown = long && (!all || huge) ? cut(code, fold, tail) : code.endsWith("\n") ? code.slice(0, -1) : code;
  const result = useHighlight(shown, language, open, region);
  const name = label ?? (language ? t("code.labelled", { language }) : t("code.label"));

  // A tail follows its own end while the text grows.
  useLayoutEffect(() => {
    if (tail && !all && region.current) region.current.scrollTop = region.current.scrollHeight;
  }, [shown, tail, all]);

  const numbers = () => {
    const first = tail && shown.length < code.length ? total - lineCount(shown) + 1 : 1;
    return Array.from({ length: Math.max(1, lineCount(shown)) }, (_, at) => first + at).join("\n");
  };

  return (
    <div className={cx(css.code, !bare && css.framed)}>
      {!bare && (
        <div className={css.bar}>
          <span className={css.language}>{language}</span>
          <IconButton label={t("code.wrap")} pressed={wrap} onClick={() => setWrap(!wrap)}>
            <WrapText size={14} strokeWidth={1.75} aria-hidden="true" />
          </IconButton>
          <CopyButton text={code} label={t("code.copy")} />
        </div>
      )}
      {/* A scrollable region has to be reachable to be scrolled with the keyboard. */}
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex */}
      <pre ref={region} className={cx(css.pre, wrap && css.wrap)} tabIndex={0} role="region" aria-label={name}>
        {lineNumbers && (
          <span className={css.numbers} aria-hidden="true">
            {numbers()}
          </span>
        )}
        <code>
          <Highlighted code={shown} result={result} />
        </code>
      </pre>
      {long && (!all || huge) && (
        <button
          type="button"
          className={css.more}
          onClick={() => (huge ? setDialog(true) : onExpand ? onExpand() : setOwn(true))}
        >
          {total > fold ? t("transcript.showAllLines", { n: total }) : t("transcript.showAll")}
        </button>
      )}
      {dialog && <LongText text={code} title={name} onClose={() => setDialog(false)} />}
    </div>
  );
});

export function CodeBlock({ code, language, label }: CodeBlockProps) {
  return <CodeView code={code} language={language} label={label} />;
}
