import { Ellipsis, LockOpen } from "lucide-react";
import { memo } from "react";
import { Link } from "wouter";
import type { SessionRow as Row } from "../contract/store";
import { useT } from "../i18n/core";
import { formatAge } from "../i18n/core/format";
import { useApp } from "../store/context";
import { uiStore } from "../store/ui";
import { cx, IconButton, Menu, MenuItem, MenuSeparator, StatusGlyph } from "../ui";
import { RenameField } from "./SessionActions";
import css from "./shell.module.css";

export const SessionRow = memo(function SessionRow({
  row,
  now,
  current,
  tabbable,
  renaming,
  question,
}: {
  row: Row;
  now: number;
  current: boolean;
  /** The one row of the list that Tab reaches. */
  tabbable: boolean;
  renaming: boolean;
  /** Second line of a waiting session. */
  question?: string;
}) {
  const t = useT();
  const app = useApp();
  const { summary, status } = row;
  const title = summary.title || t("sidebar.untitled");
  const set = uiStore.getState().set;
  const label = [
    title,
    status === "idle" ? "" : t(`status.${status}`),
    summary.mode === "bypass" ? t("sidebar.bypass") : "",
    question ?? "",
  ]
    .filter(Boolean)
    .join(", ");

  if (renaming) {
    return (
      <li className={cx(css.row, css.editing)}>
        <StatusGlyph status={status} />
        <RenameField id={summary.id} title={title} onDone={() => set({ renaming: null })} />
      </li>
    );
  }
  return (
    <li
      className={cx(
        css.row,
        current && css.current,
        (status === "unread" || status === "failed") && css.strong,
        question !== undefined && css.two,
      )}
    >
      <Link
        href={`/s/${encodeURIComponent(summary.id)}`}
        className={css.rowLink}
        data-row={summary.id}
        tabIndex={tabbable ? 0 : -1}
        aria-current={current ? "page" : undefined}
        aria-label={label}
        onClick={() => set({ drawer: null })}
        onKeyDown={(event) => {
          if (event.key === "F2") {
            event.preventDefault();
            set({ renaming: { id: summary.id, where: "sidebar" } });
          }
          if (event.key === "Delete" || (event.key === "Backspace" && event.metaKey)) {
            event.preventDefault();
            set({ deleting: summary.id });
          }
        }}
      >
        <StatusGlyph status={status} decorative />
        <span className={css.rowText}>
          <span className={css.rowTitle}>{title}</span>
          {question !== undefined && <span className={css.rowSub}>{question}</span>}
        </span>
        {summary.mode === "bypass" && <LockOpen size={12} strokeWidth={1.75} className={css.lock} aria-hidden="true" />}
        {question === undefined && <time className={css.age}>{formatAge(summary.updated_at, now)}</time>}
      </Link>
      <Menu
        align="end"
        trigger={
          <IconButton className={css.more} label={t("sidebar.more", { title })} tabIndex={tabbable ? 0 : -1}>
            <Ellipsis size={16} strokeWidth={1.75} aria-hidden="true" />
          </IconButton>
        }
      >
        <MenuItem onSelect={() => set({ renaming: { id: summary.id, where: "sidebar" } })}>{t("session.rename")}</MenuItem>
        <MenuItem onSelect={() => app.markUnread(summary.id)}>{t("session.markUnread")}</MenuItem>
        <MenuItem onSelect={() => void navigator.clipboard?.writeText(summary.cwd)}>{t("session.copyPath")}</MenuItem>
        <MenuSeparator />
        <MenuItem onSelect={() => set({ deleting: summary.id })}>{t("session.delete")}</MenuItem>
      </Menu>
    </li>
  );
});
