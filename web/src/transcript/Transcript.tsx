import { useVirtualizer } from "@tanstack/react-virtual";
import { ArrowDown } from "lucide-react";
import {
  forwardRef,
  memo,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { useStore } from "zustand";
import type { TranscriptHandle, TranscriptProps } from "../contract/components";
import type { SessionView } from "../contract/store";
import type { Item, ToolItem } from "../contract/types";
import { useApi, useApprovals, useItemIds, useSession, useSessions, useT } from "../store/hooks";
import { useApp } from "../store/context";
import { Markdown, preloadMarkdown } from "../text/Markdown";
import { MarkdownContext } from "../text/markdownContext";
import { cx } from "../ui/cx";
import { Find } from "./Find";
import { Compaction, EndNotice, ErrorNotice, Footer, Ledger, UserMessage } from "./Messages";
import { buildModel, sameBlock, type Block, type Model } from "./model";
import { Agents, Group, ToolRow, type ToolState } from "./Steps";
import { Thinking } from "./Thinking";
import css from "./transcript.module.css";
import { useScroll } from "./useScroll";
import { Context, viewState } from "./viewState";

const OVERSCAN = 8;
const ESTIMATE = 40;
const NOTHING: Readonly<Record<string, Item>> = Object.freeze({});

interface RowContext {
  sessionId: string;
  session: SessionView;
  model: Model;
  lastItem: string | undefined;
  marked: ReadonlySet<string>;
  waiting: ReadonlySet<string>;
  held: ReadonlySet<string>;
  showThinking: boolean;
  maxSteps: number | null;
}

interface RowProps {
  block: Block;
  highlighted: boolean;
  context: RowContext;
  /** What of the context this block draws from; a change redraws it. */
  stamp: string;
}

function toolsOf(block: Block): readonly ToolItem[] {
  return block.kind === "tool" ? [block.item] : block.kind === "group" || block.kind === "agents" ? block.items : [];
}

function stampOf(block: Block, context: RowContext): string {
  const { session } = context;
  const live = context.model.running === block.turn || context.held.has(block.turn);
  if (block.kind === "thinking") return `${context.showThinking} ${context.lastItem === block.item.id && session.summary.running}`;
  if (block.kind === "end") return `${context.maxSteps}`;
  const tools = toolsOf(block);
  if (!tools.length) return "";
  const state = tools.map((item) => `${context.waiting.has(item.id)} ${session.refusals[item.id]}`);
  const agents = block.kind === "agents" ? Object.values(session.subagents).map((agent) => agent.status) : [];
  return `${live} ${state.join()} ${agents.join()}`;
}

function Content({ block, context }: { block: Block; context: RowContext }) {
  const { session, sessionId } = context;
  const stateOf = (item: ToolItem): ToolState => ({
    waiting: context.waiting.has(item.id),
    refusal: session.refusals[item.id],
    since: session.startedAt[item.id],
  });
  const live = context.model.running === block.turn || context.held.has(block.turn);
  switch (block.kind) {
    case "user":
      return <UserMessage item={block.item} />;
    case "ledger":
      return (
        <Ledger
          turn={block.turn}
          counts={block.counts}
          durationMs={block.durationMs}
          open={block.open}
          steps={() => [...context.model.where].flatMap(([id, at]) => (at.turn === block.turn && at.folded ? [id] : []))}
        />
      );
    case "thinking":
      return (
        <Thinking
          item={block.item}
          live={block.item.duration_ms === null && session.summary.running && context.lastItem === block.item.id}
          since={session.startedAt[block.item.id]}
          show={context.showThinking}
        />
      );
    case "tool":
      return <ToolRow item={block.item} state={stateOf(block.item)} live={live} />;
    case "group":
      return <Group items={block.items} stateOf={stateOf} live={live} />;
    case "agents":
      return <Agents items={block.items} stateOf={stateOf} subagents={session.subagents} />;
    case "answer":
      return <Markdown text={block.item.text} />;
    case "compaction":
      return <Compaction item={block.item} />;
    case "error": {
      const retry = block.item.id === context.lastItem && !session.summary.running ? lastSent(context) : null;
      return <ErrorNotice item={block.item} retry={block.item.code === "turn_failed" ? retry : null} sessionId={sessionId} />;
    }
    case "footer":
      return <Footer text={block.text} files={block.files} />;
    case "end":
      return <EndNotice end={block.end} retry={block.retry} last={block.last} sessionId={sessionId} maxSteps={context.maxSteps} />;
  }
}

function lastSent({ model }: RowContext): string | null {
  for (let at = model.blocks.length - 1; at >= 0; at -= 1) {
    const block = model.blocks[at]!;
    if (block.kind === "user" && !block.item.steered) return block.item.text;
  }
  return null;
}

const Row = memo(
  function Row({ block, context }: RowProps) {
    return <Content block={block} context={context} />;
  },
  (a, b) => a.stamp === b.stamp && a.highlighted === b.highlighted && sameBlock(a.block, b.block),
);

/** Settings the transcript reads: whether to show thinking, and the step limit it may name. */
function useRuntimeSettings() {
  const api = useApi();
  const [settings, setSettings] = useState({ showThinking: true, maxSteps: null as number | null });
  useEffect(() => {
    let live = true;
    api.settings.get().then(
      ({ settings: values }) => {
        const steps = values["runtime.max_steps_per_task"];
        if (live) {
          setSettings({
            showThinking: values["roles.worker.show_thinking"] !== false,
            maxSteps: typeof steps === "number" ? steps : null,
          });
        }
      },
      // The defaults stand: thinking is shown and the limit is not named.
      () => {},
    );
    return () => {
      live = false;
    };
  }, [api]);
  return settings;
}

function useItems(sessionId: string): readonly Item[] {
  const app = useApp();
  const ids = useItemIds(sessionId);
  const byId = useStore(app.store, (state) => state.sessions[sessionId]?.items ?? NOTHING);
  const pending = useStore(app.store, (state) => state.sessions[sessionId]?.pending);
  return useMemo(
    () => ids.flatMap((id) => byId[id] ?? pending?.find((item) => item.id === id) ?? []),
    [ids, byId, pending],
  );
}

const Loaded = forwardRef<TranscriptHandle, TranscriptProps & { session: SessionView }>(function Loaded(
  { sessionId, onOpenFile, session },
  ref,
) {
  const t = useT();
  const items = useItems(sessionId);
  const settings = useRuntimeSettings();
  const view = useMemo(() => viewState(sessionId), [sessionId]);
  const version = useSyncExternalStore(view.subscribe, () => view.version);
  const { groups } = useSessions();
  // Read once, before opening marks the session as read.
  const [wasUnread] = useState(() =>
    items.length > 0 &&
    groups.some((group) => group.sessions.some((row) => row.summary.id === sessionId && row.status === "unread")),
  );

  const running = session.summary.running;
  // An answered question keeps its link to the item, so only the pending ones count.
  const approvals = useApprovals(sessionId);
  const waiting = useMemo(
    () => new Set(approvals.flatMap((approval) => session.approvalItems[approval.request_id] ?? [])),
    [approvals, session.approvalItems],
  );
  const marked = useMemo(() => new Set([...waiting, ...Object.keys(session.refusals)]), [waiting, session.refusals]);

  const positions = useRef<(key: string) => number | undefined>(() => undefined);
  const scroll = useScroll(view, { startOf: (key) => positions.current(key) });

  // A turn that ends while it is being read stays unfolded until it is off screen.
  const turnIds = items.filter((item) => item.kind === "user" && !item.steered);
  const liveTurn = running ? (turnIds.at(-1)?.id ?? items[0]?.id ?? null) : null;
  const [turn, setTurn] = useState({ live: liveTurn, held: new Set<string>() as ReadonlySet<string> });
  if (turn.live !== liveTurn) {
    const hold = turn.live !== null && !scroll.isStuck();
    setTurn({ live: liveTurn, held: hold ? new Set([...turn.held, turn.live!]) : turn.held });
  }
  const held = turn.held;

  const model = useMemo(
    () => {
      void version;
      return buildModel({
        items,
        running,
        turns: session.turns,
        cwd: session.summary.cwd,
        marked,
        ledgers: view.ledgers,
        held,
      });
    },
    [items, running, session.turns, session.summary.cwd, marked, view, version, held],
  );
  const blocks = model.blocks;

  const virtual = useVirtualizer({
    count: blocks.length,
    getScrollElement: () => scroll.scroller,
    getItemKey: (index) => blocks[index]!.key,
    estimateSize: () => ESTIMATE,
    overscan: OVERSCAN,
    initialRect: { width: 720, height: 800 },
    initialOffset: () => (view.anchor ? 0 : blocks.length * ESTIMATE),
  });
  // Positions are corrected in one place: useScroll.
  virtual.shouldAdjustScrollPositionOnItemSizeChange = () => false;
  const indexOfKey = useCallback((key: string) => blocks.findIndex((block) => block.key === key), [blocks]);
  positions.current = (key) => virtual.measurementsCache[indexOfKey(key)]?.start;

  const rows = virtual.getVirtualItems();
  const before = rows[0]?.start ?? 0;
  const after = rows.length ? virtual.getTotalSize() - rows.at(-1)!.end : 0;

  // Release held turns once nothing of them is on screen.
  const top = virtual.scrollOffset ?? 0;
  const bottom = top + (scroll.scroller?.clientHeight ?? 0);
  useEffect(() => {
    if (!held.size) return;
    const onScreen = new Set(rows.filter((row) => row.end > top && row.start < bottom).map((row) => blocks[row.index]?.turn));
    const still = [...held].filter((id) => onScreen.has(id));
    if (still.length < held.size) setTurn((current) => ({ ...current, held: new Set(still) }));
  }, [held, rows, top, bottom, blocks]);

  // A message just sent always brings the reader to it.
  const lastUser = items.findLast((item) => item.kind === "user")?.id;
  const sent = useRef(lastUser);
  const count = useRef(items.length);
  const [news, setNews] = useState(false);
  useLayoutEffect(() => {
    if (lastUser !== sent.current) {
      sent.current = lastUser;
      scroll.toEnd();
    }
  }, [lastUser, scroll]);
  useEffect(() => {
    if (scroll.stuck) setNews(false);
    else if (items.length > count.current) setNews(true);
    count.current = items.length;
  }, [items.length, scroll.stuck]);

  const [highlighted, setHighlighted] = useState<string | null>(null);
  const [wanted, setWanted] = useState<string | null>(null);
  const reveal = useCallback((id: string) => setWanted(id), []);
  useLayoutEffect(() => {
    if (!wanted) return;
    const at = model.where.get(wanted);
    if (!at) {
      setWanted(null);
      return;
    }
    if (at.folded && !view.ledgers.get(at.turn)) {
      view.setLedger(at.turn, true);
      return;
    }
    // Open what hides the item: its group, then its own details.
    const block = model.blocks.find((entry) => entry.key === at.key);
    if (block?.kind === "group") view.set(`G:${at.key}`, true);
    if (block && block.kind !== "answer") view.set(wanted, true);
    const index = indexOfKey(at.key);
    virtual.scrollToIndex(index, { align: "start" });
    scroll.show(at.key, 48);
    setHighlighted(at.key);
    setWanted(null);
  }, [wanted, model, view, virtual, scroll, indexOfKey]);

  // An unread session opens at the last message of the reader.
  const opened = useRef(false);
  useLayoutEffect(() => {
    if (opened.current || !scroll.scroller || !blocks.length) return;
    opened.current = true;
    if (wasUnread && lastUser && !view.anchor) reveal(lastUser);
  }, [scroll.scroller, blocks.length, wasUnread, lastUser, view, reveal]);

  const [finding, setFinding] = useState(false);
  const findInput = useRef<HTMLInputElement>(null);
  const closeFind = () => {
    setFinding(false);
    setHighlighted(null);
    scroll.scroller?.focus();
  };
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      if (event.code === "KeyF" && event.shiftKey && (event.metaKey || event.ctrlKey)) {
        event.preventDefault();
        setFinding(true);
        findInput.current?.select();
      } else if (event.code === "End" && !(event.target as Element).closest?.("input, textarea, [contenteditable]")) {
        event.preventDefault();
        scroll.toEnd();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [scroll]);

  useImperativeHandle(ref, () => ({ scrollToLatest: scroll.toEnd, scrollToItem: reveal }), [scroll, reveal]);
  useEffect(preloadMarkdown, []);

  // Said once when a turn ends; the log itself is not live.
  const [announcement, setAnnouncement] = useState("");
  const wasRunning = useRef(running);
  useEffect(() => {
    if (wasRunning.current && !running) {
      const footer = model.blocks.findLast((block) => block.kind === "footer");
      if (footer?.kind === "footer") {
        const done = footer.files.length ? t("announce.finished", { n: footer.files.length }) : t("announce.done");
        setAnnouncement(`${done} ${footer.text.slice(0, 200)}`);
      }
    } else if (running) setAnnouncement("");
    wasRunning.current = running;
  }, [running, model, t]);

  const lastItem = items.at(-1)?.id;
  const context: RowContext = {
    sessionId,
    session,
    model,
    lastItem,
    marked,
    waiting,
    held,
    showThinking: settings.showThinking,
    maxSteps: settings.maxSteps,
  };
  const transcriptContext = useMemo(
    () => ({ view, cwd: session.summary.cwd, onOpenFile, hold: scroll.hold }),
    [view, session.summary.cwd, onOpenFile, scroll.hold],
  );
  // Answers are redrawn when the set of changed files changes, not on every delta.
  const fileNames = JSON.stringify([...model.files]);
  const markdownContext = useMemo(
    () => ({ files: new Map<string, string>(JSON.parse(fileNames)), onOpenFile }),
    [fileNames, onOpenFile],
  );

  return (
    <div className={css.frame}>
      {finding && <Find items={items} input={findInput} onReveal={reveal} onClose={closeFind} />}
      {/* The log is focusable so that the keyboard can scroll it. */}
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex */}
      <div ref={scroll.setScroller} className={css.scroll} role="log" aria-live="off" aria-label={t("transcript.log")} tabIndex={0}>
        <Context.Provider value={transcriptContext}>
          <MarkdownContext.Provider value={markdownContext}>
            <div ref={scroll.setContent} className={css.column} style={{ paddingTop: before, paddingBottom: after }}>
              {rows.map((row) => {
                const block = blocks[row.index]!;
                return (
                  <div
                    key={block.key}
                    ref={virtual.measureElement}
                    data-index={row.index}
                    data-key={block.key}
                    className={cx(css.row, css[block.kind], block.first && css.turn, highlighted === block.key && css.found)}
                  >
                    <Row block={block} context={context} stamp={stampOf(block, context)} highlighted={highlighted === block.key} />
                  </div>
                );
              })}
            </div>
          </MarkdownContext.Provider>
        </Context.Provider>
      </div>
      {!scroll.stuck && (running || news) && (
        <button type="button" className={css.latest} onClick={scroll.toEnd}>
          <ArrowDown size={14} strokeWidth={1.75} aria-hidden="true" />
          {t("transcript.latest")}
        </button>
      )}
      <div className="sr" role="status">
        {announcement}
      </div>
    </div>
  );
});

export const Transcript = forwardRef<TranscriptHandle, TranscriptProps>(function Transcript(props, ref) {
  const session = useSession(props.sessionId);
  return session ? <Loaded key={props.sessionId} {...props} session={session} ref={ref} /> : null;
});
