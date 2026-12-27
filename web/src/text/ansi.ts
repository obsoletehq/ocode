/** Command output: colours become syntax tokens, other escape codes go, `\r` overwrites the line. */
export interface Span {
  text: string;
  /** A foreground name, or null for the default ink. */
  color: "red" | "green" | "yellow" | "blue" | "magenta" | "cyan" | "gray" | null;
}

const COLORS = [null, "red", "green", "yellow", "blue", "magenta", "cyan", null] as const;
// CSI, OSC (ended by BEL or ST), then any other two-byte escape.
const ESCAPE =
  // eslint-disable-next-line no-control-regex
  /\u001b(?:\[([0-?]*)[ -/]*([@-~])|\][^\u0007\u001b]*(?:\u0007|\u001b\\)?|[ -/]*[0-~])?/g;

function overwrite(line: string): string {
  if (!line.includes("\r")) return line;
  return line.split("\r").reduce((shown, next) => next + shown.slice(next.length), "");
}

export function ansiLines(text: string): Span[][] {
  let color: Span["color"] = null;
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  if (lines.length > 1 && lines.at(-1) === "") lines.pop();
  return lines.map((raw) => {
    const line = overwrite(raw);
    const spans: Span[] = [];
    let at = 0;
    const push = (end: number) => {
      if (end > at) spans.push({ text: line.slice(at, end), color });
    };
    for (const match of line.matchAll(ESCAPE)) {
      push(match.index);
      at = match.index + match[0].length;
      if (match[2] !== "m") continue;
      for (const code of (match[1] || "0").split(";").map(Number)) {
        if (code === 0 || code === 39) color = null;
        else if (code === 90) color = "gray";
        else if (code >= 30 && code <= 37) color = COLORS[code - 30] ?? null;
        else if (code >= 91 && code <= 97) color = COLORS[code - 90] ?? null;
      }
    }
    push(line.length);
    return spans;
  });
}

export const stripAnsi = (text: string): string =>
  ansiLines(text)
    .map((spans) => spans.map((span) => span.text).join(""))
    .join("\n");
