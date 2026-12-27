import { lazy, memo, Suspense, useMemo } from "react";
import { cx } from "../ui/cx";
import { splitBlocks } from "./blocks";
import css from "./markdown.module.css";
import { visibleText } from "./safe";

const load = () => import("./MarkdownBlock");
const MarkdownBlock = lazy(load);

/** Fetches the parser before the first answer needs it. */
export function preloadMarkdown(): void {
  void load().catch(() => {});
}

export const Markdown = memo(function Markdown({ text, quiet = false }: { text: string; quiet?: boolean }) {
  const blocks = useMemo(() => splitBlocks(text), [text]);
  return (
    <div className={cx(css.prose, quiet && css.quiet)}>
      {blocks.map((block, index) => (
        <Suspense key={index} fallback={<p className={css.raw}>{visibleText(block.text)}</p>}>
          <MarkdownBlock text={block.text} open={block.open} />
        </Suspense>
      ))}
    </div>
  );
});
