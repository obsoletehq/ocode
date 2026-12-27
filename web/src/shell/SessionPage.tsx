/** One session: header, transcript and dock, with the panel beside them or in a drawer. */
import { useEffect, useRef } from "react";
import { useLocation } from "wouter";
import type { TranscriptHandle } from "../contract/components";
import { Dock } from "../dock/Dock";
import { useT } from "../i18n/core";
import { Panel } from "../panel/Panel";
import { useApp } from "../store/context";
import { useApprovals, useItemIds, useSession } from "../store/hooks";
import { closePanel, openFile, PANEL, uiStore, useUi } from "../store/ui";
import { Transcript } from "../transcript/Transcript";
import { Button, Drawer, Notice, StatusGlyph } from "../ui";
import { Header, MenuButton } from "./Header";
import { useDelayed, useWidth, useWindowWidth } from "./hooks";
import { ResizeHandle } from "./ResizeHandle";
import css from "./shell.module.css";

const EDITS = new Set(["edit", "write_file", "apply_patch", "Edit", "MultiEdit", "Write"]);
const MAIN_MIN = 480;
const AUTO_OPEN_WIDTH = 1440;

/** The first edit of a session opens the panel on a wide window, unless it was ever closed. */
function useOpenOnFirstEdit(id: string) {
  const app = useApp();
  useEffect(() => {
    let done = false;
    return app.store.subscribe((state) => {
      const session = state.sessions[id];
      const ui = uiStore.getState();
      if (done || !session || ui.panelOpen || ui.panelClosed || window.innerWidth < AUTO_OPEN_WIDTH) return;
      const edited = Object.keys(session.startedAt).some((itemId) => {
        const item = session.items[itemId];
        return item?.kind === "tool" && item.status === "done" && EDITS.has(item.name);
      });
      if (edited) {
        done = true;
        ui.set({ panelOpen: true, panelTab: "changes" });
      }
    });
  }, [app, id]);
}

export function SessionPage({ id, sheetWidth }: { id: string; sheetWidth: number }) {
  const t = useT();
  const app = useApp();
  const session = useSession(id);
  const approvals = useApprovals(id);
  const items = useItemIds(id);
  const width = useWidth();
  const windowWidth = useWindowWidth();
  const [, navigate] = useLocation();
  const transcript = useRef<TranscriptHandle>(null);
  const tab = useUi((state) => state.panelTab);
  const savedWidth = useUi((state) => state.panelWidth);
  const panelOpen = useUi((state) => state.panelOpen);
  const drawer = useUi((state) => state.drawer);
  const wantsExpanded = useUi((state) => state.expanded);
  const focusFile = useUi((state) => state.focusFile);

  useEffect(() => {
    app.open(id);
    return () => app.open(null);
  }, [app, id]);
  useEffect(() => () => uiStore.getState().set({ drawer: null, expanded: false }), [id]);
  useOpenOnFirstEdit(id);

  const set = uiStore.getState().set;
  const beside = width === "wide" || width === "medium";
  const gone = session?.gone ?? false;
  const panelShown = !gone && (beside ? panelOpen : drawer === "panel");
  const spinner = useDelayed(!session?.loaded && !gone);

  if (!session || gone) {
    return (
      <main className={css.main}>
        <div className={css.head}>
          <MenuButton />
        </div>
        <div className={css.centre}>
          {gone ? (
            <>
              <p>{t("session.gone")}</p>
              <Button onClick={() => navigate("/")}>{t("sidebar.newSession")}</Button>
            </>
          ) : (
            spinner && <StatusGlyph status="running" />
          )}
        </div>
      </main>
    );
  }

  const max = Math.max(PANEL.min, Math.min(PANEL.max, Math.floor(windowWidth / 2), sheetWidth - MAIN_MIN));
  const panelWidth = width === "medium" ? Math.min(380, max) : Math.min(savedWidth, max);
  const folderGone = session.loaded && app.store.getState().sessions[id]?.context === null;
  const empty = session.loaded && items.length === 0;
  const project = session.summary.cwd.split(/[\\/]/).filter(Boolean).at(-1) ?? "";
  const expanded = beside && panelShown && wantsExpanded;
  const panel = (layout: "side" | "drawer" | "full") => (
    <Panel
      sessionId={id}
      tab={tab}
      onTab={(panelTab) => set({ panelTab })}
      layout={layout}
      focusFile={focusFile}
      onClose={closePanel}
      onExpand={(next) => set({ expanded: next })}
    />
  );
  const showQuestion = () => {
    set({ drawer: null });
    // The drawer returns focus to its opener first.
    setTimeout(() => document.querySelector<HTMLElement>("[data-approval]")?.focus(), 50);
  };

  return (
    <>
      <main className={css.main} hidden={expanded}>
        <Header session={session} panelShown={panelShown} />
        <div className={css.body} data-region="transcript" tabIndex={-1}>
          {empty ? (
            <h2 className={css.emptyHeading}>{t("new.heading", { project })}</h2>
          ) : session.loaded || items.length ? (
            <Transcript key={id} ref={transcript} sessionId={id} onOpenFile={openFile} />
          ) : (
            <div className={css.centre}>{spinner && <StatusGlyph status="running" />}</div>
          )}
        </div>
        <div data-region="dock" tabIndex={-1} className={css.dockRegion}>
          {folderGone ? (
            <Notice className={css.folderGone}>{t("session.folderGone", { cwd: session.summary.cwd })}</Notice>
          ) : (
            <Dock key={id} sessionId={id} cwd={session.summary.cwd} />
          )}
        </div>
      </main>
      {beside && panelShown && (
        <aside
          className={css.panel}
          style={expanded ? { flex: 1 } : { width: panelWidth }}
          aria-label={t("region.panel")}
          data-region="panel"
          tabIndex={-1}
        >
          {!expanded && width === "wide" && (
            <ResizeHandle
              label={t("panel.resize")}
              edge="left"
              value={panelWidth}
              min={PANEL.min}
              max={max}
              onChange={(next) => set({ panelWidth: next })}
              onReset={() => set({ panelWidth: PANEL.initial })}
            />
          )}
          {panel(expanded ? "full" : "side")}
        </aside>
      )}
      {!beside && (
        <Drawer open={panelShown} onClose={() => set({ drawer: null })} side="right" label={t("region.panel")}>
          <div className={css.drawerBody}>{panel("drawer")}</div>
          {approvals.length > 0 && (
            <div className={css.waitBar}>
              <span>{t("panel.waiting")}</span>
              <Button onClick={showQuestion}>{t("panel.show")}</Button>
            </div>
          )}
        </Drawer>
      )}
    </>
  );
}
