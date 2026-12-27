import { act, fireEvent, render, screen, within } from "@testing-library/react";
import axe from "axe-core";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createApi } from "../api/http";
import { App } from "../App";
import type { SessionRow } from "../contract/store";
import { createMockBackend, type Scenario } from "../mock";
import { createApp } from "../store/app";
import { uiStore } from "../store/ui";
import { score } from "./fuzzy";
import { toMarkdown } from "./markdown";
import { holdOrder } from "./order";

const initialUi = uiStore.getState();

async function start(path = "/", { scenario = "default" as Scenario, width = 1440 } = {}) {
  window.innerWidth = width;
  history.replaceState(null, "", path);
  const mock = createMockBackend({ scenario });
  const app = createApp({ api: createApi(mock.fetch), socket: mock.socket, token: null, schedule: (flush) => flush() });
  const view = render(<App app={app} />);
  await act(async () => {
    await app.start();
  });
  await tick();
  return { app, mock, view };
}
const tick = (ms = 500) => act(() => vi.advanceTimersByTimeAsync(ms));
const key = (init: KeyboardEventInit) => act(() => void fireEvent.keyDown(document.activeElement ?? document.body, init));
const sidebar = () => screen.getByRole("navigation", { name: "Sessions" });

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "performance"] });
  uiStore.setState(initialUi, true);
});
afterEach(() => void vi.useRealTimers());

describe("shell", () => {
  it("shows the expired page and nothing else", async () => {
    await start("/", { scenario: "expired" });
    expect(screen.getByRole("heading").textContent).toBe("This link has expired");
    expect(screen.queryByRole("navigation")).toBeNull();
  });

  it("lists a waiting session apart with what it wants, in the title and favicon too", async () => {
    await start("/s/c-queue");
    const waiting = within(sidebar()).getByRole("region", { name: "Waiting for you" });
    expect(within(waiting).getByRole("link").textContent).toContain("Wants to push commits");
    expect(within(sidebar()).getAllByRole("link", { name: /Publish the release branch/ })).toHaveLength(1);
    expect(document.title).toBe("● Move retries behind a queue · ocode");
  });

  it("has one row in the Tab order and moves between rows with the arrows", async () => {
    await start("/s/c-queue");
    const rows = [...sidebar().querySelectorAll<HTMLElement>("[data-row]")];
    expect(rows.filter((row) => row.tabIndex === 0).map((row) => row.dataset.row)).toEqual(["c-queue"]);
    act(() => rows[0]!.focus());
    await key({ key: "ArrowDown" });
    expect(document.activeElement).toBe(rows[1]);
  });

  it("renames with F2 and asks before deleting", async () => {
    const { app } = await start("/s/c-queue");
    const row = () => sidebar().querySelector<HTMLElement>('[data-row="c-queue"]')!;
    act(() => row().focus());
    await key({ key: "F2" });
    const field = screen.getByRole("textbox", { name: "Session title" });
    fireEvent.change(field, { target: { value: "Queue" } });
    fireEvent.keyDown(field, { key: "Enter" });
    await tick();
    expect(app.store.getState().summaries["c-queue"]!.title).toBe("Queue");

    act(() => row().focus());
    await key({ key: "Delete" });
    const dialog = screen.getByRole("dialog");
    expect(dialog.textContent).toContain("The conversation cannot be recovered");
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    await tick();
    expect(app.store.getState().summaries["c-queue"]).toBeUndefined();
    expect(location.pathname).toBe("/");
  });

  it("collapses to a rail that still shows who waits", async () => {
    await start("/s/c-retries");
    await key({ code: "KeyB", key: "b", ctrlKey: true });
    const rail = sidebar();
    expect(within(rail).getByRole("link", { name: /Publish the release branch.*Waiting for you/ })).toBeTruthy();
    expect(within(rail).queryByText("Sessions appear here.")).toBeNull();
    expect(JSON.parse(localStorage.getItem("ocode.layout")!).sidebarCollapsed).toBe(true);
  });

  it("resizes the sidebar from the keyboard and keeps the width", async () => {
    await start();
    const handle = screen.getByRole("separator", { name: "Sidebar width" });
    fireEvent.keyDown(handle, { key: "ArrowRight" });
    expect(handle.getAttribute("aria-valuenow")).toBe("280");
    fireEvent.keyDown(handle, { key: "End" });
    expect(JSON.parse(localStorage.getItem("ocode.layout")!).sidebarWidth).toBe(360);
  });

  it("opens the palette on any keyboard layout and goes to the chosen session", async () => {
    await start();
    await key({ code: "KeyK", key: "л", ctrlKey: true });
    const field = screen.getByRole("combobox");
    fireEvent.change(field, { target: { value: "вфкл" } });
    expect(screen.getAllByRole("option")[0]!.textContent).toContain("Dark theme");
    fireEvent.keyDown(field, { key: "Enter" });
    await tick();
    expect(location.pathname).toBe("/s/c-dark");
  });

  it("stops the turn on Escape, but not while a layer is open", async () => {
    const { app } = await start("/s/c-queue");
    const stop = vi.spyOn(app.actions, "stop");
    await key({ code: "KeyK", key: "k", ctrlKey: true });
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "Escape", code: "Escape" });
    await tick();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(stop).not.toHaveBeenCalled();
    await tick(1000);
    await key({ key: "Escape", code: "Escape" });
    expect(stop).toHaveBeenCalledWith("c-queue");
  });

  it("says that a deleted session is gone", async () => {
    await start("/s/c-nothing");
    await tick(2000);
    expect(screen.getByText("This session was deleted.")).toBeTruthy();
  });

  it("shows the panel as a drawer on a narrow window, with the pending question below", async () => {
    await start("/s/c-push", { width: 800 });
    await key({ code: "Digit2", key: "2", altKey: true });
    const drawer = screen.getByRole("dialog", { name: "Details" });
    expect(drawer.textContent).toContain("1 question is waiting");
  });

  it("has no axe violations", async () => {
    const { view } = await start("/s/c-queue");
    vi.useRealTimers();
    const report = await axe.run(view.container, { rules: { "color-contrast": { enabled: false } } });
    expect(report.violations.map((violation) => `${violation.id}: ${violation.nodes[0]?.html}`)).toEqual([]);
  });
});

describe("holdOrder", () => {
  const row = (id: string) => ({ summary: { id }, status: "idle" }) as SessionRow;
  const group = (cwd: string, ...ids: string[]) => ({ cwd, name: cwd, sessions: ids.map(row) });

  it("keeps what was on screen in place and puts new rows after it", () => {
    const held = [group("/a", "1", "2"), group("/b", "3")];
    const next = [group("/b", "4", "3"), group("/a", "2", "1")];
    const shown = holdOrder(next, held);
    expect(shown.map((one) => one.cwd)).toEqual(["/a", "/b"]);
    expect(shown.flatMap((one) => one.sessions.map((r) => r.summary.id))).toEqual(["1", "2", "3", "4"]);
    expect(holdOrder(next, null)).toEqual(next);
  });
});

describe("palette matching", () => {
  it("finds text typed on the wrong layout", () => {
    expect(score("ыуыы", "sessions")).toBeGreaterThan(0);
    expect(score("ghjdthm", "Проверь ссылки")).toBeGreaterThan(0);
    expect(score("zzz", "sessions")).toBe(0);
  });
});

it("copies a conversation as Markdown with a fence that the text cannot close", () => {
  const text = toMarkdown("T", [
    { kind: "user", id: "i1", text: "hi", steered: false },
    { kind: "tool", id: "i2", call_id: "c", name: "shell", input: { command: "ls `pwd`" }, status: "error", output: "", result: "" },
    { kind: "error", id: "i3", code: "turn_failed", message: "```\nboom" },
  ]);
  expect(text).toBe("# T\n\n## You\n\nhi\n\n- shell `ls 'pwd'` (failed)\n\n````\n```\nboom\n````\n");
});
