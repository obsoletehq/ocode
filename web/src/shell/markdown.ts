import type { Item } from "../contract/types";

const target = (input: unknown): string => {
  const fields = (input ?? {}) as Record<string, unknown>;
  const value = fields.command ?? fields.cmd ?? fields.path ?? fields.file_path ?? fields.pattern;
  return typeof value === "string" ? value : "";
};

/** A fence longer than any run of backticks inside. */
function fenced(text: string): string {
  const longest = Math.max(2, ...(text.match(/`+/g) ?? []).map((run) => run.length));
  const fence = "`".repeat(longest + 1);
  return `${fence}\n${text}\n${fence}`;
}

/** "Copy as Markdown": what was said, and one line per tool call. */
export function toMarkdown(title: string, items: readonly Item[]): string {
  const parts = [`# ${title}`];
  let steps: string[] = [];
  const flush = () => {
    if (steps.length) parts.push(steps.join("\n"));
    steps = [];
  };
  for (const item of items) {
    if (item.kind === "tool") {
      const at = target(item.input).replaceAll("\n", " ").replaceAll("`", "'");
      steps.push(`- ${item.name}${at ? ` \`${at}\`` : ""}${item.status === "error" ? " (failed)" : ""}`);
      continue;
    }
    flush();
    if (item.kind === "user") parts.push(`## You\n\n${item.text}`);
    else if (item.kind === "assistant") parts.push(item.text);
    else if (item.kind === "error") parts.push(fenced(item.message));
    else if (item.kind === "compaction" && item.summary) parts.push(`## Summary\n\n${item.summary}`);
  }
  flush();
  return `${parts.join("\n\n")}\n`;
}
