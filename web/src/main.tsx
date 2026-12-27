import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { createApi, type Fetch } from "./api/http";
import { browserSocket, type SocketFactory } from "./api/socket";
import { App } from "./App";
import { createApp, type App as Application } from "./store/app";
import { applyPrefs, prefsStore, watchSystemTheme } from "./store/prefs";
import "./styles/fonts.css";
import "./styles/tokens.css";
import "./styles/base.css";

/** Reads `#token=` and removes it from the address bar at once. */
function takeToken(): string | null {
  const token = new URLSearchParams(location.hash.slice(1)).get("token");
  if (token) history.replaceState(null, "", location.pathname + location.search);
  return token;
}

async function boot() {
  const token = takeToken();
  let fetcher: Fetch = (input, init) => fetch(input, init);
  let socket: SocketFactory = browserSocket;
  if (import.meta.env.MODE === "mock") {
    const { createMockBackend } = await import("./mock");
    const scenario = new URLSearchParams(location.search).get("scenario") ?? "default";
    const mock = createMockBackend({ scenario: scenario as never });
    fetcher = mock.fetch;
    socket = mock.socket;
  }

  let app: Application | null = null;
  const api = createApi(fetcher, () => app?.expire());
  app = createApp({ api, socket, token });
  applyPrefs(prefsStore.getState());
  watchSystemTheme();

  const root = document.getElementById("root");
  if (!root) return;
  createRoot(root).render(
    <StrictMode>
      <App app={app} />
    </StrictMode>,
  );
  await app.start();
}

void boot();
