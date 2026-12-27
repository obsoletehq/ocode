import { useEffect } from "react";
import { useStore } from "zustand";
import { useT } from "./i18n/core";
import { Shell } from "./shell/Shell";
import { AppContext } from "./store/context";
import type { App as Application } from "./store/app";
import { ToastRegion } from "./ui/Toast";
import { Button, Mark, TooltipProvider } from "./ui";
import css from "./app.module.css";

function Page({ app }: { app: Application }) {
  const t = useT();
  const phase = useStore(app.store, (state) => state.phase);
  if (phase === "ready") return <Shell />;
  return (
    <main className={css.page}>
      <Mark size={32} />
      {phase === "loading" && <p className="sr">{t("app.loading")}</p>}
      {phase === "expired" && (
        <>
          <h1>{t("auth.expired")}</h1>
          <p>{t("auth.expiredBody")}</p>
        </>
      )}
      {phase === "unreachable" && (
        <>
          <p role="alert">{t("connection.down")}</p>
          <Button onClick={() => location.reload()}>{t("connection.retry")}</Button>
        </>
      )}
    </main>
  );
}

export function App({ app }: { app: Application }) {
  useEffect(() => {
    const wake = () => {
      app.wake();
      app.markRead();
    };
    const visibility = () => {
      document.documentElement.classList.toggle("tab-hidden", document.hidden);
      if (!document.hidden) wake();
    };
    window.addEventListener("focus", wake);
    window.addEventListener("online", wake);
    document.addEventListener("visibilitychange", visibility);
    return () => {
      window.removeEventListener("focus", wake);
      window.removeEventListener("online", wake);
      document.removeEventListener("visibilitychange", visibility);
    };
  }, [app]);

  return (
    <AppContext.Provider value={app}>
      <TooltipProvider>
        <Page app={app} />
        <ToastRegion />
      </TooltipProvider>
    </AppContext.Provider>
  );
}
