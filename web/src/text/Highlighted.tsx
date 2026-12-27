import type { Root, RootContent } from "hast";
import type { ReactNode } from "react";
import { visibleText } from "./safe";

function node(child: RootContent, key: number): ReactNode {
  if (child.type === "text") return visibleText(child.value);
  if (child.type !== "element") return null;
  const names = child.properties.className;
  return (
    <span key={key} className={Array.isArray(names) ? names.join(" ") : undefined}>
      {child.children.map(node)}
    </span>
  );
}

/** The highlighter's tree as elements, plus whatever streamed in after it was computed. */
export function Highlighted({ code, result }: { code: string; result: { tree: Root; code: string } | null }) {
  if (!result) return visibleText(code);
  return (
    <>
      {result.tree.children.map(node)}
      {visibleText(code.slice(result.code.length))}
    </>
  );
}
