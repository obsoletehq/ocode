import { describe, expect, it } from "vitest";
import type { SessionDetail, SessionEvent } from "../contract/types";
import { end, log, start } from "./fixtures/turn";
import { applyEvent, applySnapshot, type SessionState, summaryOf } from "./reducer";

const replay = (from: SessionState, events: readonly SessionEvent[]) =>
  events.reduce((state, event) => applyEvent(state, event, 5000), from);

const view = (state: SessionState): SessionDetail => ({
  ...state.summary,
  seq: state.seq,
  items: state.ids.map((id) => state.items[id]!),
  pending_approvals: [...state.approvals],
  todos: [...state.todos],
  context: state.context,
});

const event = (state: SessionState, body: object) =>
  ({ ...body, seq: state.seq + 1, task_id: "c-1" }) as SessionEvent;

describe("applyEvent", () => {
  it("gives the same state from the log as from the snapshot", () => {
    expect(view(replay(applySnapshot(undefined, start), log))).toEqual(end);
  });

  it("gives the same items when the snapshot is taken at any point of the log", () => {
    const from = applySnapshot(undefined, start);
    for (let cut = 0; cut <= log.length; cut += 1) {
      const resumed = applySnapshot(undefined, view(replay(from, log.slice(0, cut))));
      expect(view(replay(resumed, log.slice(cut))), `cut ${cut}`).toEqual(end);
    }
  });

  it("ignores events it has seen and leaves the previous state untouched", () => {
    const before = applySnapshot(undefined, start);
    const after = applyEvent(before, log[0]!, 0);
    expect(applyEvent(after, log[0]!, 0)).toBe(after);
    expect(before.ids).toEqual([]);
  });

  it("records the turn's end under the message that started it", () => {
    const state = replay(applySnapshot(undefined, start), log);
    expect(state.turns.i1).toMatchObject({ stop: "completed", durationMs: 9000 });
    expect(state.summary.running).toBe(false);
    expect(state.turnStartedAt).toBeNull();
  });

  it("ties a question to its tool call and remembers a refusal", () => {
    const asked = replay(applySnapshot(undefined, start), log.slice(0, 14));
    expect(asked.approvalItems).toEqual({ r1: "i5" });
    expect(asked.summary.needs_approval).toBe(true);
    const refused = replay(asked, [log[14]!]);
    expect(refused.refusals).toEqual({ i5: "deny" });
    expect(refused.summary.needs_approval).toBe(false);
    expect(refused.timedOut).toBe(false);
  });

  it("notes a timeout until the next message", () => {
    let state = replay(applySnapshot(undefined, start), log.slice(0, 14));
    state = applyEvent(state, event(state, { type: "approval.resolved", request_id: "r1", decision: "timeout" }), 0);
    expect(state.timedOut).toBe(true);
    state = applyEvent(state, event(state, { type: "user.message", text: "go on" }), 0);
    expect(state.timedOut).toBe(false);
  });

  it("drops a pending message when the server announces it", () => {
    const sent = { kind: "user" as const, id: "p1", text: "Fix the login bug", steered: false, pending: true };
    const state = applyEvent({ ...applySnapshot(undefined, start), pending: [sent] }, log[0]!, 0);
    expect(state.pending).toEqual([]);
    expect(state.ids).toEqual(["i1"]);
  });

  it("counts the changes a diff view must refetch for", () => {
    const state = replay(applySnapshot(undefined, start), log);
    // the snapshot, one shell result and the end of the turn
    expect(state.changes).toBe(3);
    expect(state.checkpoints).toBe(1);
    expect(summaryOf(end)).not.toHaveProperty("items");
  });
});
