import { PanelLeft, Plus, Search, SlidersHorizontal } from "lucide-react";
import { Link, useLocation, useRoute } from "wouter";
import type { SessionRow } from "../contract/store";
import { useT } from "../i18n/core";
import { useSessions } from "../store/hooks";
import { projectNames } from "../store/selectors";
import { uiStore } from "../store/ui";
import { cx, IconButton, Mark, StatusGlyph, Tooltip } from "../ui";
import { keys } from "./hooks";
import css from "./shell.module.css";

const SHOWN = 8;
const ORDER = { needs: 0, running: 1, failed: 2, unread: 3, idle: 4 };

/** The collapsed sidebar. It never hides that somebody waits. */
export function Rail({ onExpand }: { onExpand(): void }) {
  const t = useT();
  const { groups, waiting } = useSessions();
  const [, navigate] = useLocation();
  const [, params] = useRoute("/s/:id");
  const all: SessionRow[] = [...waiting, ...groups.flatMap((group) => group.sessions)];
  const names = projectNames([...new Set(all.map((row) => row.summary.cwd))]);
  const rows = all
    .filter((row) => row.status !== "idle")
    .sort((a, b) => ORDER[a.status] - ORDER[b.status])
    .slice(0, SHOWN);

  return (
    <nav className={css.rail} aria-label={t("region.sidebar")} data-region="sidebar" tabIndex={-1}>
      <IconButton className={css.railMark} label={t("sidebar.expand")} shortcut={keys("mod", "B")} onClick={onExpand}>
        <Mark />
        <PanelLeft size={16} strokeWidth={1.75} aria-hidden="true" />
      </IconButton>
      <IconButton label={t("sidebar.newSession")} shortcut={keys("mod", "shift", "O")} onClick={() => navigate("/")}>
        <Plus size={16} strokeWidth={1.75} aria-hidden="true" />
      </IconButton>
      <IconButton label={t("sidebar.search")} shortcut={keys("mod", "K")} onClick={() => uiStore.getState().set({ dialog: "palette" })}>
        <Search size={16} strokeWidth={1.75} aria-hidden="true" />
      </IconButton>
      <hr className={css.railRule} />
      <ul className={css.railList}>
        {rows.map(({ summary, status }) => {
          const title = summary.title || t("sidebar.untitled");
          const name = `${title} · ${names.get(summary.cwd) ?? summary.cwd}`;
          return (
            <li key={summary.id}>
              <Tooltip content={name}>
                <Link
                  href={`/s/${encodeURIComponent(summary.id)}`}
                  className={cx(css.railRow, params?.id === summary.id && css.current)}
                  aria-label={status === "idle" ? name : `${name}, ${t(`status.${status}`)}`}
                >
                  <StatusGlyph status={status} decorative />
                </Link>
              </Tooltip>
            </li>
          );
        })}
      </ul>
      <span className={css.spring} />
      <IconButton label={t("sidebar.settings")} shortcut={keys("mod", ",")} onClick={() => navigate("/settings")}>
        <SlidersHorizontal size={16} strokeWidth={1.75} aria-hidden="true" />
      </IconButton>
    </nav>
  );
}
