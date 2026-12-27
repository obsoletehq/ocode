/** Placeholder: track D replaces this file. */
import type { DiffViewProps } from "../contract/components";

export function DiffView({ file }: DiffViewProps) {
  return (
    <pre>
      {file.hunks
        .flatMap((hunk) => hunk.lines)
        .map((line) => `${line.kind === "added" ? "+" : line.kind === "removed" ? "-" : " "}${line.content}`)
        .join("\n")}
    </pre>
  );
}
