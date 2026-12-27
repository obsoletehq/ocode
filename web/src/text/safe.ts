/** Model, tool and file text is hostile: what would hide or reorder characters is written out. */

// C0 and C1 controls, bidirectional marks and overrides, zero-width characters. A joiner between
// emoji is part of the emoji and stays.
const HIDDEN =
  // eslint-disable-next-line no-control-regex, no-misleading-character-class
  /[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u061c\u200b\u200c\u200e\u200f\u2028-\u202e\u2060-\u2069\ufeff]|(?<![\p{Extended_Pictographic}\ufe0f\u{1f3fb}-\u{1f3ff}])\u200d/gu;

const code = (char: string) => `U+${char.charCodeAt(0).toString(16).toUpperCase().padStart(4, "0")}`;

export function visibleText(text: string): string {
  return text.replace(/\r\n/g, "\n").replace(HIDDEN, code);
}

const PROTOCOLS = new Set(["http:", "https:", "mailto:"]);

/** Absolute http, https and mailto links only; anything else is not a link. */
export function safeUrl(href: unknown): URL | null {
  if (typeof href !== "string") return null;
  try {
    const url = new URL(href);
    return PROTOCOLS.has(url.protocol) ? url : null;
  } catch {
    return null;
  }
}

export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}
