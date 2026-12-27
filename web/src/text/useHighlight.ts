import type { Root } from "hast";
import { useEffect, useRef, useState, type RefObject } from "react";
import { highlight } from "./highlight";

const IDLE_MS = 120;
const STREAM_MS = 250;

/**
 * The tree for `code`, computed once the element is on screen and the text has rested. While `open`
 * (still streaming) at most four times a second; the stale tree then covers a prefix of the text.
 */
export function useHighlight(
  code: string,
  language: string | undefined,
  open: boolean,
  element: RefObject<Element | null>,
): { tree: Root; code: string } | null {
  const [result, setResult] = useState<{ tree: Root; code: string; language: string } | null>(null);
  const [seen, setSeen] = useState(() => typeof IntersectionObserver === "undefined");
  const last = useRef(0);

  useEffect(() => {
    if (seen || !element.current) return;
    const observer = new IntersectionObserver(
      (entries) => entries.some((entry) => entry.isIntersecting) && setSeen(true),
      { rootMargin: "200px" },
    );
    observer.observe(element.current);
    return () => observer.disconnect();
  }, [seen, element]);

  useEffect(() => {
    if (!seen || !language) return;
    let live = true;
    const wait = open ? Math.max(0, last.current + STREAM_MS - Date.now()) : IDLE_MS;
    const timer = setTimeout(() => {
      last.current = Date.now();
      void highlight(code, language).then((tree) => {
        // While streaming a later text does not discard this result: it still covers a prefix.
        if (tree && (live || open)) setResult({ tree, code, language });
      });
    }, wait);
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [code, language, open, seen]);

  if (!result || result.language !== language || !code.startsWith(result.code)) return null;
  return result;
}
