/**
 * The scrolling rule of docs/DESIGN.md: the reader's position wins. Stuck to the end, each change of
 * height scrolls there; away from it, the first visible block stays where it is. All corrections
 * happen in `settle`.
 */
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ViewState } from "./viewState";

const NEAR = 48;

export interface Positions {
  /** Start of a block that is not rendered. */
  startOf(key: string): number | undefined;
}

export function useScroll(view: ViewState, positions: Positions) {
  const [scroller, setScroller] = useState<HTMLDivElement | null>(null);
  const [content, setContent] = useState<HTMLDivElement | null>(null);
  const [stuck, setStuckState] = useState(() => view.anchor === null);
  const state = useRef({ stuck: view.anchor === null, lastTop: 0, selecting: false, kept: null as Element | null, keptTop: 0 });
  const latest = useRef(positions);
  latest.current = positions;

  const setStuck = useCallback(
    (next: boolean) => {
      state.current.stuck = next;
      if (next) view.anchor = null;
      setStuckState(next);
    },
    [view],
  );

  const record = useCallback(() => {
    if (!scroller || state.current.stuck) return;
    const top = scroller.getBoundingClientRect().top;
    for (const element of scroller.querySelectorAll<HTMLElement>("[data-key]")) {
      const box = element.getBoundingClientRect();
      if (box.bottom > top) {
        view.anchor = { key: element.dataset.key!, offset: box.top - top };
        return;
      }
    }
  }, [scroller, view]);

  const settle = useCallback(() => {
    if (!scroller) return;
    const now = state.current;
    const top = scroller.getBoundingClientRect().top;
    if (now.kept) {
      if (now.kept.isConnected) scroller.scrollTop += now.kept.getBoundingClientRect().top - top - now.keptTop;
      now.kept = null;
      setStuck(scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= NEAR);
      record();
    } else if (now.stuck) {
      if (!now.selecting) scroller.scrollTop = scroller.scrollHeight;
    } else if (view.anchor) {
      const { key, offset } = view.anchor;
      const element = scroller.querySelector(`[data-key="${CSS.escape(key)}"]`);
      if (element) scroller.scrollTop += element.getBoundingClientRect().top - top - offset;
      else {
        const start = latest.current.startOf(key);
        if (start !== undefined) scroller.scrollTop = start - offset;
      }
    }
    now.lastTop = scroller.scrollTop;
  }, [scroller, view, record, setStuck]);

  useLayoutEffect(settle);

  // Changes that do not come with a render: an image of text arriving late, a taller dock.
  useEffect(() => {
    if (!scroller || !content) return;
    const observer = new ResizeObserver(settle);
    observer.observe(scroller);
    observer.observe(content);
    return () => observer.disconnect();
  }, [scroller, content, settle]);

  useEffect(() => {
    if (!scroller) return;
    const release = () => {
      if (!state.current.stuck || scroller.scrollHeight <= scroller.clientHeight) return;
      setStuck(false);
      record();
    };
    const onWheel = (event: WheelEvent) => event.deltaY < 0 && release();
    const onKey = (event: KeyboardEvent) =>
      ["ArrowUp", "PageUp", "Home"].includes(event.key) && release();
    const onScroll = () => {
      const now = state.current;
      const top = scroller.scrollTop;
      const distance = scroller.scrollHeight - top - scroller.clientHeight;
      // Shrinking content clamps to the end: that is not the reader moving up.
      if (top < now.lastTop - 1 && distance > 1) {
        if (now.stuck) setStuck(false);
      } else if (!now.stuck && top > now.lastTop && distance <= NEAR) setStuck(true);
      now.lastTop = top;
      record();
    };
    const onSelection = () => {
      const selection = document.getSelection();
      const selecting = !!selection && !selection.isCollapsed && scroller.contains(selection.anchorNode);
      const ended = state.current.selecting && !selecting;
      state.current.selecting = selecting;
      if (ended) settle();
    };
    scroller.addEventListener("scroll", onScroll, { passive: true });
    scroller.addEventListener("wheel", onWheel, { passive: true });
    scroller.addEventListener("keydown", onKey);
    document.addEventListener("selectionchange", onSelection);
    return () => {
      scroller.removeEventListener("scroll", onScroll);
      scroller.removeEventListener("wheel", onWheel);
      scroller.removeEventListener("keydown", onKey);
      document.removeEventListener("selectionchange", onSelection);
    };
  }, [scroller, record, settle, setStuck]);

  return useMemo(
    () => ({
      scroller,
      setScroller,
      setContent,
      stuck,
      isStuck: () => state.current.stuck,
      toEnd() {
        setStuck(true);
        if (scroller) {
          scroller.scrollTop = scroller.scrollHeight;
          state.current.lastTop = scroller.scrollTop;
        }
      },
      /** Leaves the end to show a block; `settle` then keeps it at `offset`. */
      show(key: string, offset: number) {
        setStuck(false);
        view.anchor = { key, offset };
        settle();
        // Near the end there is nothing to hold on to.
        if (scroller && scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= NEAR) setStuck(true);
      },
      hold(element: Element) {
        if (!scroller) return;
        state.current.kept = element;
        state.current.keptTop = element.getBoundingClientRect().top - scroller.getBoundingClientRect().top;
      },
    }),
    [scroller, stuck, setStuck, settle, view],
  );
}
