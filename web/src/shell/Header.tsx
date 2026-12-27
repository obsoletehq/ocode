import { Ellipsis, GitBranch, Menu as MenuIcon, PanelRight } from "lucide-react";
import { useEffect, useState } from "react";
import type { SessionView } from "../contract/store";
import type { Diff, Item } from "../contract/types";
import { useT } from "../i18n/core";
import { useApp } from "../store/context";
import { useServerState } from "../store/hooks";
import { closePanel, openPanel, uiStore, useUi } from "../store/ui";
import { Button, IconButton, Menu, MenuItem, MenuSeparator } from "../ui";
import { keys, useWidth } from "./hooks";
import { toMarkdown } from "./markdown";
import { RenameField } from "./SessionActions";
import css from "./shell.module.css";

/** `+48 −12` for the header while the Changes tab is out of sight. */
function useChangeCount(id: string, changes: number, wanted: boolean) {
  const app = useApp();
  const [count, setCount] = useState<{ id: string; added: number; removed: number } | null>(null);
  useEffect(() => {
    if (!wanted) return;
    let stale = false;
    // Edits come in bursts.
    const timer = setTimeout(() => {
      app.api.diff.get(id, { type: "head" }).then(
        (diff: Diff) => {
          if (!stale) setCount(diff.is_repo ? { id, added: diff.additions, removed: diff.deletions } : null);
        },
        () => !stale && setCount(null),
      );
    }, 300);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [app, id, changes, wanted]);
  return wanted && count?.id === id && count.added + count.removed > 0 ? count : null;
}

export function MenuButton() {
  const t = useT();
  return (
    <IconButton className={css.menuButton} label={t("sidebar.open")} onClick={() => uiStore.getState().set({ drawer: "sidebar" })}>
      <MenuIcon size={16} strokeWidth={1.75} aria-hidden="true" />
    </IconButton>
  );
}

export function Header({ session, panelShown }: { session: SessionView; panelShown: boolean }) {
  const t = useT();
  const app = useApp();
  const server = useServerState();
  const width = useWidth();
  const { summary } = session;
  const tab = useUi((state) => state.panelTab);
  const renaming = useUi((state) => state.renaming?.where === "header" && state.renaming.id === summary.id);
  const count = useChangeCount(summary.id, session.changes, !(panelShown && tab === "changes"));
  const title = summary.title || t("sidebar.untitled");
  const project = summary.cwd.split(/[\\/]/).filter(Boolean).at(-1);
  const branch = server && summary.cwd === server.project.root ? server.project.branch : null;
  const set = uiStore.getState().set;
  const report = (error: unknown) =>
    app.toast({ text: t("common.failed", { reason: error instanceof Error ? error.message : String(error) }) });

  const copy = () => {
    const state = app.store.getState().sessions[summary.id];
    const items = state?.ids.map((id) => state.items[id]).filter((item): item is Item => item !== undefined) ?? [];
    navigator.clipboard?.writeText(toMarkdown(title, items)).then(() => app.toast({ text: t("common.copied") }), report);
  };

  return (
    <header className={css.head} data-region="header" tabIndex={-1}>
      <MenuButton />
      {renaming ? (
        <RenameField id={summary.id} title={title} onDone={() => set({ renaming: null })} />
      ) : (
        <h1 className={css.title}>
          <button type="button" title={t("session.rename")} onClick={() => set({ renaming: { id: summary.id, where: "header" } })}>
            {title}
          </button>
        </h1>
      )}
      <span className={css.crumb}>
        {project}
        {branch && (
          <span className={css.branch}>
            <GitBranch size={14} strokeWidth={1.75} aria-hidden="true" />
            {branch}
          </span>
        )}
      </span>
      <span className={css.spring} />
      {count && (
        <Button
          variant="quiet"
          className={css.stat}
          aria-label={t("session.changes", { added: count.added, removed: count.removed })}
          onClick={() => openPanel("changes")}
        >
          <span className={css.added}>+{count.added}</span>
          <span className={css.removed}>−{count.removed}</span>
        </Button>
      )}
      <Menu
        align="end"
        trigger={
          <IconButton label={t("session.menu")}>
            <Ellipsis size={16} strokeWidth={1.75} aria-hidden="true" />
          </IconButton>
        }
      >
        <MenuItem
          onSelect={() => void app.actions.compact(summary.id).catch(report)}
          disabled={summary.running || summary.compacting}
        >
          {t("session.compact")}
        </MenuItem>
        <MenuItem onSelect={copy}>{t("session.copyMarkdown")}</MenuItem>
        <MenuSeparator />
        <MenuItem onSelect={() => set({ deleting: summary.id })}>{t("session.delete")}</MenuItem>
      </Menu>
      <IconButton
        label={t("panel.toggle")}
        shortcut={keys("mod", "J")}
        pressed={panelShown}
        onClick={() => (panelShown && (width === "wide" || width === "medium") ? closePanel() : openPanel())}
      >
        <PanelRight size={16} strokeWidth={1.75} aria-hidden="true" />
      </IconButton>
    </header>
  );
}
