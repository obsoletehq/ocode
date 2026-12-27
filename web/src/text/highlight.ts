/** Highlighting off the critical path: a lazy chunk for short code, a worker for long code. */
import type { Root } from "hast";

const WORKER_LINES = 200;
const MAX_LINES = 5000;
const MAX_CHARS = 200 * 1024;

export function tooLong(code: string): boolean {
  if (code.length > MAX_CHARS) return true;
  return lineCount(code) > MAX_LINES;
}

export function lineCount(text: string): number {
  if (!text) return 0;
  let lines = 1;
  for (let at = text.indexOf("\n"); at >= 0 && at < text.length - 1; at = text.indexOf("\n", at + 1)) lines += 1;
  return lines;
}

let worker: Worker | null | undefined;
let sent = 0;
const waiting = new Map<number, (tree: Root | null) => void>();

function startWorker(): Worker | null {
  if (typeof Worker === "undefined") return null;
  const next = new Worker(new URL("./highlight.worker.ts", import.meta.url), { type: "module" });
  next.onmessage = (event: MessageEvent<{ id: number; tree: Root | null }>) => {
    waiting.get(event.data.id)?.(event.data.tree);
    waiting.delete(event.data.id);
  };
  // A worker that cannot run leaves code plain.
  next.onerror = () => {
    for (const resolve of waiting.values()) resolve(null);
    waiting.clear();
    worker = null;
  };
  return next;
}

/** Null when the language is unknown, the code is too long or the highlighter cannot load. */
export async function highlight(code: string, language: string): Promise<Root | null> {
  const name = language.toLowerCase();
  if (!name || tooLong(code)) return null;
  if (lineCount(code) > WORKER_LINES) {
    worker ??= startWorker();
    const current = worker;
    if (current) {
      sent += 1;
      const id = sent;
      return new Promise((resolve) => {
        waiting.set(id, resolve);
        current.postMessage({ id, code, language: name });
      });
    }
  }
  try {
    const { run } = await import("./highlightCore");
    return run(code, name);
  } catch {
    return null;
  }
}
