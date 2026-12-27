/** One block of Markdown as React elements. Loaded on demand: the parser is large. */
import type { Element, Nodes, Root } from "hast";
import { memo, useContext } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { useT } from "../i18n/core";
import { CodeView } from "./CodeBlock";
import css from "./markdown.module.css";
import { MarkdownContext } from "./markdownContext";
import { safeUrl, visibleText } from "./safe";

/** Entities can spell hidden characters, so this runs on the parsed tree. Code draws its own. */
function writeOutHidden() {
  return (tree: Root) => {
    const walk = (node: Nodes) => {
      if (node.type === "text") node.value = visibleText(node.value);
      else if (node.type === "element" && node.tagName === "pre") return;
      else if ("children" in node) node.children.forEach(walk);
    };
    walk(tree);
  };
}

function plainText(node: Element | undefined): string {
  return (node?.children ?? [])
    .map((child) => (child.type === "text" ? child.value : child.type === "element" ? plainText(child) : ""))
    .join("");
}

function Anchor({ url, children }: { url: URL; children: React.ReactNode }) {
  return (
    <a href={url.href} title={url.host || url.href} target="_blank" rel="noopener noreferrer">
      {children}
    </a>
  );
}

function InlineCode({ node, children }: { node?: Element; children?: React.ReactNode }) {
  const { files, onOpenFile } = useContext(MarkdownContext);
  const path = files.get(plainText(node));
  if (path === undefined) return <code>{children}</code>;
  return (
    <button type="button" className={css.file} onClick={() => onOpenFile(path)}>
      <code>{children}</code>
    </button>
  );
}

function Image({ src, alt }: { src?: unknown; alt?: string }) {
  const t = useT();
  const label = t("transcript.image", { alt: visibleText(alt ?? "") });
  const url = safeUrl(src);
  // Never loaded: fetching a remote image can leak what is in its address.
  return url ? <Anchor url={url}>{label}</Anchor> : <span>{label}</span>;
}

const components = (open: boolean): Components => ({
  a({ href, children }) {
    const url = safeUrl(href);
    return url ? <Anchor url={url}>{children}</Anchor> : <span>{children}</span>;
  },
  img: ({ src, alt }) => <Image src={src} alt={alt} />,
  pre({ node }) {
    const code = node?.children.find((child): child is Element => child.type === "element");
    const names = code?.properties.className;
    const language = Array.isArray(names)
      ? names.map(String).find((name) => name.startsWith("language-"))?.slice(9)
      : undefined;
    return <CodeView code={plainText(code)} language={language} open={open} />;
  },
  code: ({ node, children }) => <InlineCode node={node}>{children}</InlineCode>,
  table: ({ children }) => (
    <div className={css.table}>
      <table>{children}</table>
    </div>
  ),
});
const settled = components(false);
const streaming = components(true);

export default memo(function MarkdownBlock({ text, open }: { text: string; open: boolean }) {
  return (
    <ReactMarkdown
      remarkPlugins={[remarkGfm]}
      rehypePlugins={[writeOutHidden]}
      components={open ? streaming : settled}
    >
      {text}
    </ReactMarkdown>
  );
});
