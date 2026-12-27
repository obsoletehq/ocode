/** Everything in the transcript that is not work: messages, the ledger, footers and notices. */
import { ChevronRight, Square } from "lucide-react";
import { useId, useState } from "react";
import { useLocation } from "wouter";
import type { TurnEnd } from "../contract/store";
import type { CompactionItem, ErrorItem, UserItem } from "../contract/types";
import { useT } from "../i18n/core";
import { formatElapsed, formatMoney, formatTokens } from "../i18n/core/format";
import { CopyButton } from "../text/CopyButton";
import { Markdown } from "../text/Markdown";
import { visibleText } from "../text/safe";
import { useActions } from "../store/hooks";
import { Button } from "../ui/Button";
import { Notice } from "../ui/Notice";
import { StatusGlyph } from "../ui/StatusGlyph";
import { cx } from "../ui/cx";
import type { Counts, FileChange } from "./model";
import css from "./transcript.module.css";
import { useOpen, useTranscript } from "./viewState";

const USER_LINES = 12;
const USER_CHARS = 1500;
const CHIPS = 6;
const ERROR_LINES = 6;

export function UserMessage({ item }: { item: UserItem }) {
  const t = useT();
  const [open, toggle] = useOpen(item.id, false);
  const lines = item.text.split("\n");
  const long = lines.length > USER_LINES || item.text.length > USER_CHARS;
  const text = visibleText(long && !open ? lines.slice(0, USER_LINES).join("\n").slice(0, USER_CHARS) : item.text);
  return (
    <div className={css.userRow}>
      <div className={cx(css.user, item.pending && css.pending)}>
        {text.split(/((?<=^|\s)@[^\s]+)/).map((part, at) =>
          at % 2 ? (
            <code key={at}>{part}</code>
          ) : (
            part
          ),
        )}
        {long && !open && (
          <button type="button" className={css.showAll} onClick={(event) => toggle(event.currentTarget, true)}>
            {t("transcript.showAll")}
          </button>
        )}
      </div>
      {item.steered && <p className={css.note}>{t("transcript.added")}</p>}
    </div>
  );
}

export function Ledger({
  turn,
  counts,
  durationMs,
  open,
  steps,
}: {
  turn: string;
  counts: Counts;
  durationMs: number | null;
  open: boolean;
  /** Keys whose open state Alt-click sets together with the ledger. */
  steps(): readonly string[];
}) {
  const t = useT();
  const { view, hold } = useTranscript();
  const parts: string[] = [];
  if (counts.read) parts.push(t("ledger.read", { n: counts.read }));
  if (counts.edited) parts.push(t("ledger.edited", { n: counts.edited }));
  if (counts.commands) parts.push(t("ledger.commands", { n: counts.commands }));
  if (counts.web) parts.push(t("ledger.web", { n: counts.web }));
  if (counts.subagents) parts.push(t("ledger.subagents", { n: counts.subagents }));
  return (
    <button
      type="button"
      className={css.ledgerLine}
      aria-expanded={open}
      onClick={(event) => {
        hold(event.currentTarget);
        if (event.altKey) for (const key of steps()) view.set(key, !open);
        view.setLedger(turn, !open);
      }}
    >
      <ChevronRight size={14} strokeWidth={1.75} className={cx(css.chevron, open && css.turned)} aria-hidden="true" />
      {durationMs !== null && <b>{t("ledger.worked", { t: formatElapsed(durationMs) })}</b>}
      {parts.map((part) => (
        <span key={part}>{part}</span>
      ))}
      {counts.failed > 0 && <span className={css.bad}>{t("ledger.failed", { n: counts.failed })}</span>}
    </button>
  );
}

export function Footer({ text, files }: { text: string; files: FileChange[] }) {
  const t = useT();
  const { onOpenFile } = useTranscript();
  const [all, setAll] = useState(false);
  const shown = all ? files : files.slice(0, CHIPS);
  return (
    <div className={css.footerLine}>
      {shown.map((file) => (
        <button key={file.path} type="button" className={css.chip} title={visibleText(file.path)} onClick={() => onOpenFile(file.path)}>
          {visibleText(file.path.slice(file.path.lastIndexOf("/") + 1))}
          <span className={css.stat}>
            <span className={css.add}>+{file.additions}</span> <span className={css.del}>−{file.deletions}</span>
          </span>
        </button>
      ))}
      {shown.length < files.length && (
        <button type="button" className={css.chip} onClick={() => setAll(true)}>
          {t("ledger.moreFiles", { n: files.length - shown.length })}
        </button>
      )}
      <CopyButton text={text} label={t("transcript.copy")} className={css.copy} />
    </div>
  );
}

export function Compaction({ item }: { item: CompactionItem }) {
  const t = useT();
  const id = useId();
  const [open, toggle] = useOpen(item.id, false);
  if (item.status === "error") return <Notice tone="danger" title={t("compaction.unchanged")} />;
  if (item.status === "running") {
    return (
      <div className={css.divider}>
        <StatusGlyph status="running" decorative />
        <span>{t("compaction.running")}</span>
      </div>
    );
  }
  const { tokens_before: before, tokens_after: after, summary } = item;
  if (before !== null && before === after) {
    return (
      <div className={css.divider}>
        <span>
          {t("compaction.nothing")}
          {summary && `: ${visibleText(summary)}`}
        </span>
      </div>
    );
  }
  const label = t("compaction.done", {
    a: before === null ? "" : formatTokens(before),
    b: after === null ? "" : formatTokens(after),
  });
  return (
    <>
      <div className={css.divider}>
        <button type="button" aria-expanded={open} aria-controls={id} disabled={!summary} onClick={(event) => toggle(event.currentTarget)}>
          {label}
        </button>
      </div>
      {open && summary && (
        <div id={id} className={css.summary}>
          <Markdown text={summary} quiet />
        </div>
      )}
    </>
  );
}

const LIMIT = /429|rate.?limit|overloaded|usage limit/i;

export function ErrorNotice({ item, retry, sessionId }: { item: ErrorItem; retry: string | null; sessionId: string }) {
  const t = useT();
  const actions = useActions();
  const [details, setDetails] = useState(false);
  const limit = LIMIT.test(item.message);
  const title =
    item.code === "compaction_failed"
      ? t("compaction.unchanged")
      : limit
        ? t("notice.providerLimit")
        : item.code === "turn_failed"
          ? t("notice.providerFailed")
          : undefined;
  const lines = item.message.split("\n");
  const long = lines.length > ERROR_LINES || item.message.length > 600;
  return (
    <Notice
      tone="danger"
      title={title}
      actions={
        (long && !details) || retry !== null ? (
          <>
            {long && !details && (
              <Button variant="quiet" onClick={() => setDetails(true)}>
                {t("transcript.showDetails")}
              </Button>
            )}
            {retry !== null && (
              <Button onClick={() => void actions.send(sessionId, retry).catch(() => {})}>{t("notice.tryAgain")}</Button>
            )}
          </>
        ) : undefined
      }
    >
      <span className={css.message}>
        {visibleText(details || !long ? item.message : lines.slice(0, ERROR_LINES).join("\n").slice(0, 600))}
      </span>
    </Notice>
  );
}

export function EndNotice({
  end,
  retry,
  last,
  sessionId,
  maxSteps,
}: {
  end: TurnEnd;
  retry: string | null;
  last: boolean;
  sessionId: string;
  maxSteps: number | null;
}) {
  const t = useT();
  const actions = useActions();
  const [, navigate] = useLocation();
  const send = (text: string) => void actions.send(sessionId, text).catch(() => {});
  const resume = last && (
    <>
      <Button onClick={() => send("Continue")}>{t("notice.continue")}</Button>
      <Button variant="quiet" onClick={() => navigate("/settings")}>
        {t("notice.changeLimit")}
      </Button>
    </>
  );
  const { snapshot } = end;
  switch (end.stop) {
    case "cancelled":
      return (
        <Notice icon={<Square size={16} strokeWidth={1.75} aria-hidden="true" />}>
          {t("notice.stopped", { t: formatElapsed(end.durationMs) })}
        </Notice>
      );
    case "max_steps":
      return <Notice actions={resume}>{maxSteps ? t("notice.steps", { n: maxSteps }) : t("notice.stepsUnknown")}</Notice>;
    case "paused_budget": {
      const money = snapshot.max_cost_usd > 0 && snapshot.estimated_cost_usd >= snapshot.max_cost_usd;
      return (
        <Notice actions={resume}>
          {t("notice.budget", {
            used: money
              ? formatMoney(snapshot.estimated_cost_usd)
              : formatTokens(snapshot.input_tokens + snapshot.output_tokens),
            max: money ? formatMoney(snapshot.max_cost_usd) : formatTokens(snapshot.max_tokens),
          })}
        </Notice>
      );
    }
    case "failed":
      return (
        <Notice
          tone="danger"
          title={t("notice.providerFailed")}
          actions={last && retry !== null ? <Button onClick={() => send(retry)}>{t("notice.tryAgain")}</Button> : undefined}
        />
      );
    default:
      return null;
  }
}
