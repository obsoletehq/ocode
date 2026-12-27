import { ChevronDown, ChevronRight, Folder, PanelLeft, Plus, Search, SlidersHorizontal } from "lucide-react";
import { useState, type KeyboardEvent } from "react";
import { Link, useLocation, useRoute } from "wouter";
import { useStore } from "zustand";
import type { ProjectGroup, SessionRow as Row, SessionStatus } from "../contract/store";
import { useT } from "../i18n/core";
import { useApp } from "../store/context";
import { useServerState, useSessions } from "../store/hooks";
import { uiStore, useUi } from "../store/ui";
import { Button, IconButton, Mark, StatusGlyph } from "../ui";
import { keys, useNow } from "./hooks";
import { holdOrder } from "./order";
import { shortQuestion } from "./questions";
import { SessionRow } from "./SessionRow";
import css from "./shell.module.css";

const FIRST = 6;
const MORE = 12;
const STRONGEST: SessionStatus[] = ["needs", "running", "failed", "unread"];

const strongest = (rows: readonly Row[]): SessionStatus =>
  STRONGEST.find((status) => rows.some((row) => row.status === status)) ?? "idle";

/** ↑ ↓ Home End move between rows. */
function moveInList(event: KeyboardEvent<HTMLElement>) {
  const step = { ArrowDown: 1, ArrowUp: -1, Home: -Infinity, End: Infinity }[event.key];
  if (step === undefined || event.altKey || event.metaKey || event.ctrlKey) return;
  const rows = [...event.currentTarget.querySelectorAll<HTMLElement>("[data-row]")];
  const at = rows.indexOf(document.activeElement as HTMLElement);
  if (at < 0) return;
  event.preventDefault();
  rows[Math.max(0, Math.min(rows.length - 1, at + step))]?.focus();
}

/** Keeps the order the list had when the pointer or focus entered it. */
function useStillOrder(groups: ProjectGroup[]) {
  const [inside, setInside] = useState({ pointer: false, focus: false });
  const [held, setHeld] = useState<ProjectGroup[] | null>(null);
  const ordered = holdOrder(groups, held);
  const hold = (part: "pointer" | "focus", on: boolean) => {
    const next = { ...inside, [part]: on };
    setInside(next);
    if (!next.pointer && !next.focus) setHeld(null);
    else if (!held) setHeld(ordered);
  };
  return [ordered, hold] as const;
}

export function Sidebar({ drawer = false }: { drawer?: boolean }) {
  const t = useT();
  const app = useApp();
  const server = useServerState();
  const { groups, waiting } = useSessions();
  const loaded = useStore(app.store, (state) => state.listLoaded);
  const questions = useStore(app.store, (state) => state.waiting);
  const folded = useUi((state) => state.foldedGroups);
  const renaming = useUi((state) => state.renaming);
  const [, params] = useRoute("/s/:id");
  const [, navigate] = useLocation();
  const [shown, setShown] = useState<Record<string, number>>({});
  const [ordered, hold] = useStillOrder(groups);
  const now = useNow();

  const openId = params?.id ? decodeURIComponent(params.id) : null;
  const visible = ordered.map((group) => ({
    group,
    open: !folded.includes(group.cwd),
    rows: group.sessions.slice(0, shown[group.cwd] ?? FIRST),
  }));
  const rowIds = [...waiting, ...visible.flatMap((part) => (part.open ? part.rows : []))].map((row) => row.summary.id);
  const tabbable = openId && rowIds.includes(openId) ? openId : rowIds[0];
  const row = (item: Row, question?: string) => (
    <SessionRow
      key={item.summary.id}
      row={item}
      now={now}
      current={item.summary.id === openId}
      tabbable={item.summary.id === tabbable}
      renaming={renaming?.where === "sidebar" && renaming.id === item.summary.id}
      {...(question === undefined ? {} : { question })}
    />
  );
  const set = uiStore.getState().set;

  return (
    <nav className={css.sidebar} aria-label={t("region.sidebar")} data-region="sidebar" tabIndex={-1}>
      <div className={css.sideTop}>
        <span className={css.word}>
          <Mark />
          {t("app.name")}
        </span>
        <span className={css.spring} />
        <IconButton label={t("sidebar.search")} shortcut={keys("mod", "K")} onClick={() => set({ dialog: "palette", drawer: null })}>
          <Search size={16} strokeWidth={1.75} aria-hidden="true" />
        </IconButton>
        <IconButton
          label={t(drawer ? "sidebar.close" : "sidebar.collapse")}
          shortcut={keys("mod", "B")}
          onClick={() => (drawer ? set({ drawer: null }) : set({ sidebarCollapsed: true }))}
        >
          <PanelLeft size={16} strokeWidth={1.75} aria-hidden="true" />
        </IconButton>
      </div>
      <Button
        variant="quiet"
        className={css.newSession}
        icon={<Plus size={16} strokeWidth={1.75} aria-hidden="true" />}
        onClick={() => {
          set({ drawer: null });
          navigate("/");
        }}
      >
        {t("sidebar.newSession")}
      </Button>
      {/* Rows are links and buttons; these handlers only move focus and hold the order. */}
      {/* eslint-disable-next-line jsx-a11y/no-static-element-interactions */}
      <div
        className={css.list}
        onKeyDown={moveInList}
        onPointerEnter={() => hold("pointer", true)}
        onPointerLeave={() => hold("pointer", false)}
        onFocus={() => hold("focus", true)}
        onBlur={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget)) hold("focus", false);
        }}
      >
        {!loaded && <p className={css.listNote}>{t("sidebar.loading")}</p>}
        {loaded && groups.length + waiting.length === 0 && <p className={css.listNote}>{t("sidebar.empty")}</p>}
        {waiting.length > 0 && (
          <section aria-labelledby="waiting-heading">
            <h2 id="waiting-heading" className={css.sectionWaiting}>
              {t("sidebar.waiting")}
            </h2>
            <ul>{waiting.map((item) => row(item, shortQuestion(t, questions[item.summary.id])))}</ul>
          </section>
        )}
        {visible.map(({ group, open, rows }) => {
          const rest = group.sessions.length - rows.length;
          const Chevron = open ? ChevronDown : ChevronRight;
          return (
            <section key={group.cwd}>
              <h2>
                <button
                  type="button"
                  className={css.section}
                  aria-expanded={open}
                  title={group.cwd}
                  onClick={() =>
                    set({ foldedGroups: open ? [...folded, group.cwd] : folded.filter((cwd) => cwd !== group.cwd) })
                  }
                >
                  <Folder size={14} strokeWidth={1.75} aria-hidden="true" />
                  <span className={css.truncate}>{group.name}</span>
                  <Chevron size={12} strokeWidth={1.75} className={css.chevron} aria-hidden="true" />
                  <span className={css.spring} />
                  {!open && <StatusGlyph status={strongest(group.sessions)} />}
                </button>
              </h2>
              {open && <ul>{rows.map((item) => row(item))}</ul>}
              {open && rest > 0 && (
                <button type="button" className={css.showMore} onClick={() => setShown({ ...shown, [group.cwd]: rows.length + MORE })}>
                  {t("sidebar.showMore", { n: Math.min(rest, MORE) })}
                </button>
              )}
            </section>
          );
        })}
      </div>
      <div className={css.sideFoot}>
        <Link href="/settings" className={css.footLink} onClick={() => set({ drawer: null })}>
          <SlidersHorizontal size={16} strokeWidth={1.75} aria-hidden="true" />
          {t("sidebar.settings")}
        </Link>
        <span className={css.spring} />
        {server && <span className={css.version}>{server.version}</span>}
      </div>
    </nav>
  );
}
