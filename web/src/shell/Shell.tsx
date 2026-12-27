/** The frame: sidebar or rail on the ground, everything else on one sheet. */
import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Route, Switch, useLocation } from "wouter";
import { useStore } from "zustand";
import { useT } from "../i18n/core";
import { NewSession } from "../new-session/NewSession";
import { Settings } from "../settings/Settings";
import { Setup } from "../setup/Setup";
import { useApp } from "../store/context";
import { SIDEBAR, uiStore, useUi } from "../store/ui";
import { Drawer } from "../ui";
import { MenuButton } from "./Header";
import { useWidth } from "./hooks";
import { Palette } from "./Palette";
import { Rail } from "./Rail";
import { ResizeHandle } from "./ResizeHandle";
import { DeleteDialog } from "./SessionActions";
import { SessionPage } from "./SessionPage";
import css from "./shell.module.css";
import { ShortcutsDialog } from "./ShortcutsDialog";
import { useShortcuts } from "./shortcuts";
import { Sidebar } from "./Sidebar";

/** `● Title · ocode` and the filled favicon while any session waits for the user. */
function useWindowTitle() {
  const t = useT();
  const app = useApp();
  const [location] = useLocation();
  const waiting = useStore(app.store, (state) => Object.values(state.summaries).some((one) => one.needs_approval));
  const title = useStore(app.store, (state) => {
    const id = /^\/s\/([^/]+)/.exec(location)?.[1];
    return id ? (state.summaries[decodeURIComponent(id)]?.title ?? "") : "";
  });
  useEffect(() => {
    let name = title;
    if (!name && location === "/") name = t("sidebar.newSession");
    if (!name && location.startsWith("/settings")) name = t("settings.title");
    if (name) document.title = t(waiting ? "app.titleWaiting" : "app.title", { title: name });
    else document.title = `${waiting ? "● " : ""}${t("app.name")}`;
    document.querySelector('link[rel="icon"]')?.setAttribute("href", waiting ? "/favicon-waiting.svg" : "/favicon.svg");
  }, [t, title, waiting, location]);
}

/** With no usable provider the app starts at `/setup`. */
function useFirstRun() {
  const app = useApp();
  const [location, navigate] = useLocation();
  const asked = useRef(false);
  useEffect(() => {
    if (asked.current || location !== "/") return;
    asked.current = true;
    app.api.auth.providers().then(
      ({ providers, claude }) => {
        const usable =
          claude.status?.logged_in ||
          providers.some((one) => one.kind === "keyless" || (one.kind === "api_key" && one.key_set));
        if (!usable && window.location.pathname === "/") navigate("/setup", { replace: true });
      },
      // Unknown is not unusable: stay where the user is.
      () => {},
    );
  }, [app, location, navigate]);
}

function useElementWidth() {
  const ref = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(() => window.innerWidth);
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    const observer = new ResizeObserver(() => setWidth(element.clientWidth || window.innerWidth));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  return [ref, width] as const;
}

/** A screen without a session header: on a phone it still needs the menu button. */
function Page({ children, title }: { children: ReactNode; title: string }) {
  return (
    <main className={css.main}>
      <div className={css.pageHead}>
        <MenuButton />
        <h1 className="sr">{title}</h1>
      </div>
      {children}
    </main>
  );
}

function Frame() {
  const t = useT();
  const width = useWidth();
  const [location] = useLocation();
  const collapsed = useUi((state) => state.sidebarCollapsed);
  const sidebarWidth = useUi((state) => state.sidebarWidth);
  const panelOpen = useUi((state) => state.panelOpen);
  const drawer = useUi((state) => state.drawer);
  const [sheet, sheetWidth] = useElementWidth();
  const set = uiStore.getState().set;

  const phone = width === "phone";
  // Between 1024 and 1199 the sidebar makes room for the panel.
  const squeezed = width === "medium" && panelOpen && location.startsWith("/s/");
  const rail = !phone && (width === "narrow" || squeezed || collapsed);

  const expand = () => {
    if (width === "narrow") set({ drawer: "sidebar" });
    else set({ sidebarCollapsed: false, ...(squeezed ? { panelOpen: false } : {}) });
  };

  useEffect(() => {
    // Leaving a narrow layout must not leave its drawer open.
    const state = uiStore.getState();
    const beside = width === "wide" || width === "medium";
    if ((state.drawer === "panel" && beside) || (state.drawer === "sidebar" && width === "wide")) {
      state.set({ drawer: null });
    }
  }, [width]);

  return (
    <div className={css.app}>
      <a
        className="skip"
        href="#message"
        onClick={(event) => {
          event.preventDefault();
          document.querySelector<HTMLElement>("[data-composer]")?.focus();
        }}
      >
        {t("app.skip")}
      </a>
      {!phone &&
        (rail ? (
          <Rail onExpand={expand} />
        ) : (
          <div className={css.sideSlot} style={{ width: sidebarWidth }}>
            <Sidebar />
            <ResizeHandle
              label={t("sidebar.resize")}
              edge="right"
              value={sidebarWidth}
              min={SIDEBAR.min}
              max={SIDEBAR.max}
              onChange={(next) => set({ sidebarWidth: next })}
              onReset={() =>
                set(sidebarWidth === SIDEBAR.initial ? { sidebarCollapsed: true } : { sidebarWidth: SIDEBAR.initial })
              }
            />
          </div>
        ))}
      <div className={css.sheet} ref={sheet}>
        <Switch>
          <Route path="/s/:id">
            {(params) => <SessionPage id={decodeURIComponent(params.id)} sheetWidth={sheetWidth} />}
          </Route>
          <Route path="/settings/:section?">
            {(params) => (
              <Page title={t("settings.title")}>
                <Settings section={params.section ?? null} />
              </Page>
            )}
          </Route>
          <Route>
            <Page title={t("sidebar.newSession")}>
              <NewSession />
            </Page>
          </Route>
        </Switch>
      </div>
      {(phone || rail) && (
        <Drawer open={drawer === "sidebar"} onClose={() => set({ drawer: null })} side="left" label={t("region.sidebar")}>
          <Sidebar drawer />
        </Drawer>
      )}
    </div>
  );
}

export function Shell() {
  useShortcuts();
  useWindowTitle();
  useFirstRun();
  return (
    <>
      <Switch>
        <Route path="/setup">
          <Setup />
        </Route>
        <Route>
          <Frame />
        </Route>
      </Switch>
      <Palette />
      <ShortcutsDialog />
      <DeleteDialog />
    </>
  );
}
