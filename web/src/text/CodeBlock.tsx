/** Placeholder: track B replaces this file. */
import type { CodeBlockProps } from "../contract/components";

export function CodeBlock({ code, label }: CodeBlockProps) {
  return (
    <pre role="region" aria-label={label}>
      <code>{code}</code>
    </pre>
  );
}
