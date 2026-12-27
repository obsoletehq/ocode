import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createApi } from "../api/http";
import { createMockBackend, type Scenario } from "../mock";
import { createApp } from "./app";
import { groupSessions, statusOf } from "./selectors";

function setup(scenario: Scenario = "default") {
  const mock = createMockBackend({ scenario });
  const app = createApp({
    api: createApi(mock.fetch),
    socket: mock.socket,
    token: null,
    schedule: (flush) => flush(),
    focused: () => true,
  });
  return { mock, app };
}
const settle = () => vi.advanceTimersByTimeAsync(20);

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

describe("app", () => {
  it("shows the expired page on 401", async () => {
    const { app } = setup("expired");
    await app.start();
    expect(app.store.getState().phase).toBe("expired");
  });

  it("lists sessions with the waiting one apart and nothing unread on a first load", async () => {
    const { app } = setup();
    await app.start();
    await settle();
    const state = app.store.getState();
    const { groups, waiting } = groupSessions(state);
    expect(waiting.map((row) => row.summary.id)).toEqual(["c-push"]);
    expect(groups.map((group) => group.name)).toEqual(["orbit-api", "paper-site"]);
    expect(groups[0]!.sessions.map((row) => row.status)).toEqual(["running", "idle", "idle", "idle"]);
    expect(state.waiting["c-push"]?.category).toBe("git_push");
  });

  it("follows a session: a sent message appears at once and exactly once", async () => {
    const { app } = setup();
    await app.start();
    await settle();
    app.open("c-dark");
    await settle();
    const session = () => app.store.getState().sessions["c-dark"]!;
    expect(session().loaded).toBe(true);

    const sent = app.actions.send("c-dark", "Make it darker");
    expect(session().pending.map((item) => item.text)).toEqual(["Make it darker"]);
    await sent;
    await vi.advanceTimersByTimeAsync(10_000);
    const texts = session().ids.map((id) => session().items[id]).filter((item) => item?.kind === "user");
    expect(texts).toHaveLength(2);
    expect(session().pending).toEqual([]);
    expect(session().summary.running).toBe(false);
  });

  it("marks a session unread when it changes while another is open", async () => {
    const { app, mock } = setup();
    await app.start();
    await settle();
    app.open("c-dark");
    await vi.advanceTimersByTimeAsync(1000);
    mock.emit("c-retries", { type: "session.renamed", title: "Renamed elsewhere" });
    const state = app.store.getState();
    expect(statusOf(state.summaries["c-retries"]!, state)).toBe("unread");
    app.open("c-retries");
    const read = app.store.getState();
    expect(statusOf(read.summaries["c-retries"]!, read)).toBe("idle");
  });

  it("answers a question, and says when it was already closed", async () => {
    const { app } = setup();
    await app.start();
    await settle();
    app.open("c-push");
    await settle();
    await app.actions.answer("c-push", "a-push", "approve");
    await vi.advanceTimersByTimeAsync(3000);
    expect(app.store.getState().sessions["c-push"]!.approvals).toEqual([]);
    await app.actions.answer("c-push", "a-push", "approve");
    expect(app.store.getState().toast?.text).toBe("This question is already closed.");
  });

  it("creates a session with its first message and keeps nothing when sending fails", async () => {
    const { app } = setup();
    await app.start();
    await settle();
    const id = await app.actions.create({ cwd: "/home/sam/work/paper-site" }, "Add a footer");
    app.open(id);
    await vi.advanceTimersByTimeAsync(10_000);
    const session = app.store.getState().sessions[id]!;
    expect(session.items[session.ids[0]!]).toMatchObject({ kind: "user", text: "Add a footer" });

    const count = Object.keys(app.store.getState().summaries).length;
    vi.spyOn(app.api.sessions, "send").mockRejectedValueOnce(new Error("no"));
    await expect(app.actions.create({}, "x")).rejects.toThrow("no");
    expect(Object.keys(app.store.getState().summaries)).toHaveLength(count);
  });

  it("shows a deleted session as gone", async () => {
    const { app } = setup();
    await app.start();
    await settle();
    app.open("c-nothing");
    await vi.advanceTimersByTimeAsync(2000);
    expect(app.store.getState().sessions["c-nothing"]?.gone).toBe(true);
  });
});
