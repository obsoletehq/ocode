/** Tool rows: one call, a group of reads and searches, or subagents working side by side. */
import { Bot, ChevronRight, FilePen, FileText, Globe, Search, Terminal, Wrench, X } from "lucide-react";
import { useEffect, useId, useState, type ReactNode } from "react";
import type { SubagentState, TaskStatus, ToolItem } from "../contract/types";
import { useT } from "../i18n/core";
import { formatElapsed } from "../i18n/core/format";
import { DiffView } from "../diff/DiffView";
import { CodeView } from "../text/CodeBlock";
import { Output } from "../text/Output";
import { visibleText } from "../text/safe";
import { StatusGlyph } from "../ui/StatusGlyph";
import { cx } from "../ui/cx";
import css from "./transcript.module.css";
import { command, inputLines, toolDiff, toolInfo, type ToolInfo, type ToolKind } from "./tools";
import { useNow } from "./useNow";
import { useOpen, useTranscript } from "./viewState";

const SMALL_EDIT = 16;
const LIVE_LINES = 8;
const FAILED_LINES = 12;
const OPEN_LINES = 24;

export interface ToolState {
  waiting: boolean;
  refusal: "deny" | "timeout" | undefined;
  since: number | undefined;
}

const ICONS: Record<ToolKind, typeof Wrench> = {
  read: FileText, search: Search, edit: FilePen, run: Terminal,
  web: Globe, subagent: Bot, other: Wrench, todo: Wrench,
};

const VERBS = {
  read: ["step.read", "step.reading"],
  search: ["step.searched", "step.searching"],
  edit: ["step.edited", "step.editing"],
  wrote: ["step.wrote", "step.writing"],
  run: ["step.ran", "step.running"],
  web: ["step.fetched", "step.fetching"],
} as const;

function useVerb(item: ToolItem, info: ToolInfo, state: ToolState): string {
  const t = useT();
  if (state.waiting) return t("step.waiting");
  if (state.refusal) return t("step.denied");
  if (item.status === "error") return t(item.result === "interrupted" ? "step.interrupted" : "step.failed");
  const key = info.kind === "edit" && info.wrote ? "wrote" : info.kind;
  if (key === "other" || key === "todo" || key === "subagent") return "";
  return t(VERBS[key][item.status === "running" ? 1 : 0]);
}

function Glyph({ item, kind, state }: { item: ToolItem; kind: ToolKind; state: ToolState }) {
  if (state.waiting) return <StatusGlyph status="needs" decorative />;
  if (item.status === "error") return <X size={16} strokeWidth={1.75} className={css.bad} aria-hidden="true" />;
  if (item.status === "running") return <StatusGlyph status="running" decorative />;
  const Icon = ICONS[kind];
  return <Icon size={16} strokeWidth={1.75} aria-hidden="true" />;
}

function Elapsed({ since }: { since: number }) {
  const now = useNow(true);
  return now - since >= 1000 ? formatElapsed(now - since) : null;
}

const extension = (path: string) => /\.([a-z0-9]+)$/i.exec(path)?.[1]?.toLowerCase();
/** Claude Code's reads already carry line numbers. */
const numbered = (text: string) => /^\s*\d+(→|\t)/.test(text);

function Body({ item, info, state }: { item: ToolItem; info: ToolInfo; state: ToolState }) {
  const t = useT();
  const [all, showAll] = useOpen(`${item.id}:all`, false);
  const label = t("step.output", { name: visibleText(info.object.slice(0, 80)) });
  const result = item.result ?? item.output;
  const failed = item.status === "error";
  const expand = () => {
    const element = document.activeElement;
    if (element) showAll(element, true);
  };
  const output = (text: string) =>
    text && text !== "interrupted" ? (
      <Output text={text} label={label} fold={failed ? FAILED_LINES : OPEN_LINES} tail={failed} expanded={all} onExpand={expand} />
    ) : null;
  const diff = info.kind === "edit" ? toolDiff(item) : null;
  const full = info.kind === "run" ? command(item) : "";
  return (
    <>
      {full && (full.includes("\n") || full.length > 60) && <CodeView code={full} language="bash" bare label={label} />}
      {diff && !failed && <DiffView file={diff} view="unified" lineNumbers={false} maxLines={all ? undefined : OPEN_LINES * 2} />}
      {info.kind === "read" && !failed ? (
        result && (
          <CodeView
            code={result}
            language={numbered(result) ? undefined : extension(info.object)}
            lineNumbers={!numbered(result)}
            fold={OPEN_LINES}
            expanded={all}
            onExpand={expand}
            bare
            label={label}
          />
        )
      ) : (
        <>
          {info.kind === "other" && <CodeView code={inputLines(item.input)} bare label={t("code.label")} />}
          {/* A diff says what a successful edit did; its result only says "ok". */}
          {(!diff || failed) && (state.refusal ? null : output(result))}
        </>
      )}
    </>
  );
}

/** Output of a running command: it follows the command and leaves a second after it succeeds. */
function Live({ item, label }: { item: ToolItem; label: string }) {
  const running = item.status === "running";
  const [ran] = useState(running);
  const [held, setHeld] = useState(false);
  const [gone, setGone] = useState(false);
  useEffect(() => {
    if (running || held || !ran) return;
    const timer = setTimeout(() => setGone(true), 1000);
    return () => clearTimeout(timer);
  }, [running, held, ran]);
  if (!ran || gone || !item.output || item.status === "error") return null;
  return (
    <div
      className={css.block}
      onPointerEnter={() => setHeld(true)}
      onPointerLeave={() => setHeld(false)}
      onFocus={() => setHeld(true)}
      onBlur={() => setHeld(false)}
    >
      <Output text={item.output} label={label} fold={LIVE_LINES} tail live />
    </div>
  );
}

export function ToolRow({
  item,
  state,
  live,
  lead,
}: {
  item: ToolItem;
  state: ToolState;
  /** The turn is running or still shown unfolded: small edits stay open. */
  live: boolean;
  /** Replaces the verb and object, for a group. */
  lead?: ReactNode;
}) {
  const t = useT();
  const id = useId();
  const { onOpenFile } = useTranscript();
  const info = toolInfo(item);
  const diff = info.kind === "edit" ? toolDiff(item) : null;
  const small = diff !== null && diff.additions + diff.deletions <= SMALL_EDIT;
  const failed = item.status === "error" && !state.refusal;
  const [open, toggle] = useOpen(item.id, failed || (live && small));
  const verb = useVerb(item, info, state);
  const openable =
    info.kind !== "run"
      ? Boolean(diff || item.result || info.kind === "other")
      : Boolean(item.result || item.output || command(item).length > 60);
  const running = item.status === "running" && !state.waiting;
  const object = visibleText(info.object.replace(/\s*\n\s*/g, " ↵ ").slice(0, 300));
  const content = (
    <>
      <Glyph item={item} kind={info.kind} state={state} />
      {verb && <span className={cx(failed && css.bad)}>{verb}</span>}
      <span className={cx(css.object, info.kind === "subagent" && css.goal)} title={object}>
        {object}
      </span>
      <span className={css.meta}>
        {info.server && <span>{visibleText(info.server)}</span>}
        {diff && (
          <span className={css.stat}>
            <span className={css.add}>+{diff.additions}</span> <span className={css.del}>−{diff.deletions}</span>
          </span>
        )}
        {state.refusal && <span>{t(state.refusal === "deny" ? "step.byYou" : "step.timedOut")}</span>}
        {running && state.since !== undefined && <Elapsed since={state.since} />}
      </span>
      {openable && (
        <ChevronRight size={14} strokeWidth={1.75} className={cx(css.chevron, css.after, open && css.turned)} aria-hidden="true" />
      )}
    </>
  );
  return (
    <div data-item={item.id}>
      {lead}
      {openable ? (
        <button type="button" className={css.step} aria-expanded={open} aria-controls={id} onClick={(event) => toggle(event.currentTarget)}>
          {content}
        </button>
      ) : (
        <div className={css.step}>{content}</div>
      )}
      {openable && open && (
        <div id={id} className={css.block}>
          {info.kind === "edit" && diff && (
            <button type="button" className={css.openFile} onClick={() => onOpenFile(info.object)}>
              {object}
            </button>
          )}
          <Body item={item} info={info} state={state} />
        </div>
      )}
      {info.kind === "run" && !(openable && open) && <Live item={item} label={t("step.output", { name: object.slice(0, 80) })} />}
    </div>
  );
}

export function Group({ items, stateOf, live }: { items: ToolItem[]; stateOf(item: ToolItem): ToolState; live: boolean }) {
  const t = useT();
  const id = useId();
  const [open, toggle] = useOpen(`G:${items[0]!.id}`, false);
  const running = items.filter((item) => item.status === "running").at(-1);
  const reads = items.filter((item) => toolInfo(item).kind === "read").length;
  const searches = items.length - reads;
  const searched = searches ? t("step.groupSearched", { n: searches }) : "";
  const summary = reads
    ? [t("step.groupRead", { n: reads }), searched].filter(Boolean).join(", ")
    : searched.charAt(0).toUpperCase() + searched.slice(1);
  if (running && !open) return <ToolRow item={running} state={stateOf(running)} live={live} />;
  return (
    <div>
      <button type="button" className={css.step} aria-expanded={open} aria-controls={id} onClick={(event) => toggle(event.currentTarget)}>
        <ChevronRight size={16} strokeWidth={1.75} className={cx(css.chevron, open && css.turned)} aria-hidden="true" />
        <span>{summary}</span>
      </button>
      {open && (
        <div id={id} className={css.sub}>
          {items.map((item) => (
            <ToolRow key={item.id} item={item} state={stateOf(item)} live={live} />
          ))}
        </div>
      )}
    </div>
  );
}

const STATUS: Record<TaskStatus, "queued" | "working_status" | "testing" | "reviewing" | "fixing" | "done" | "failed" | "stopped" | "budget"> = {
  queued: "queued",
  working: "working_status",
  testing: "testing",
  reviewing: "reviewing",
  fixing: "fixing",
  completed: "done",
  failed: "failed",
  cancelled: "stopped",
  interrupted: "stopped",
  paused_budget: "budget",
};

export function Agents({
  items,
  stateOf,
  subagents,
}: {
  items: ToolItem[];
  stateOf(item: ToolItem): ToolState;
  subagents: Readonly<Record<string, SubagentState>>;
}) {
  const t = useT();
  const working = items.filter((item) => item.status === "running").length;
  const status = (goal: string) => Object.values(subagents).find((agent) => agent.goal === goal)?.status;
  const row = (item: ToolItem) => {
    // After a reload there is no status event: the tool item alone says how it went.
    const known = item.status === "running" ? status(toolInfo(item).object) : undefined;
    return (
      <ToolRow
        key={item.id}
        item={item}
        state={stateOf(item)}
        live={false}
        lead={known && <span className="sr">{t(`subagents.${STATUS[known]}`)}</span>}
      />
    );
  };
  return (
    <div>
      {items.length > 1 && (
        <div className={css.step}>
          <Bot size={16} strokeWidth={1.75} aria-hidden="true" />
          <span>{working ? t("subagents.working", { n: working }) : t("ledger.subagents", { n: items.length })}</span>
        </div>
      )}
      <div className={items.length > 1 ? css.sub : undefined}>{items.map(row)}</div>
    </div>
  );
}
