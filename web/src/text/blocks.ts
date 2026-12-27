/**
 * Cuts Markdown into top-level blocks, so that a streamed delta re-parses only the last one.
 * A cut is made only where CommonMark could not join the two sides: at a blank line outside a
 * fence, before a line that neither is indented nor continues a list.
 */
export interface Block {
  text: string;
  /** A code fence that has not been closed yet. */
  open: boolean;
}

const FENCE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const LIST = /^ {0,3}(?:[-+*]|\d{1,9}[.)])(?:\s|$)/;
/** Definitions act across the whole document. */
const DEFINITION = /^ {0,3}\[[^\]]+\]:/m;

export function splitBlocks(source: string): Block[] {
  if (DEFINITION.test(source)) return [{ text: source, open: false }];
  const blocks: Block[] = [];
  const lines = source.split("\n");
  let start = 0;
  let fence = "";
  let blank = false;
  let list = false;
  const push = (end: number) => {
    const text = lines.slice(start, end).join("\n").replace(/\s+$/, "");
    if (text) blocks.push({ text, open: false });
    start = end;
  };
  for (let at = 0; at < lines.length; at += 1) {
    const line = lines[at] ?? "";
    const mark = FENCE.exec(line);
    if (fence) {
      if (mark && mark[1]!.startsWith(fence) && !mark[2]!.trim()) fence = "";
      continue;
    }
    if (!line.trim()) {
      blank = true;
      continue;
    }
    if (blank && !/^\s/.test(line) && !(list && LIST.test(line))) {
      push(at);
      list = false;
    }
    blank = false;
    if (LIST.test(line)) list = true;
    if (mark && !(mark[1]!.startsWith("`") && mark[2]!.includes("`"))) fence = mark[1]!;
  }
  push(lines.length);
  const last = blocks.at(-1);
  if (fence && last) last.open = true;
  return blocks;
}
