import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ConnectionState } from "../contract/store";
import { connect, type SocketLike } from "./socket";

beforeEach(() => void vi.useFakeTimers());
afterEach(() => void vi.useRealTimers());

it("retries with growing delays, asks for what it missed and reports a long outage", async () => {
  const sockets: (SocketLike & { path: string })[] = [];
  const states: ConnectionState[] = [];
  let after = 0;
  const connection = connect({
    factory: (path) => {
      const socket = { path, onopen: null, onmessage: null, onclose: null, close() {} } as SocketLike & { path: string };
      sockets.push(socket);
      return socket;
    },
    path: () => `/api/ws?after=${after}`,
    onMessage: (data) => (after = (data as { seq: number }).seq),
    onState: (state) => states.push(state),
  });
  sockets[0]!.onopen?.({});
  sockets[0]!.onmessage?.({ data: '{"seq":7}' });
  sockets[0]!.onmessage?.({ data: "not json" });

  sockets[0]!.onclose?.({});
  await vi.advanceTimersByTimeAsync(499);
  expect(sockets).toHaveLength(1);
  expect(states).toEqual(["connecting", "open"]);
  await vi.advanceTimersByTimeAsync(1);
  expect(sockets[1]!.path).toBe("/api/ws?after=7");

  sockets[1]!.onclose?.({});
  await vi.advanceTimersByTimeAsync(999);
  expect(sockets).toHaveLength(2);
  await vi.advanceTimersByTimeAsync(1);
  expect(states.at(-1)).toBe("reconnecting");
  await vi.advanceTimersByTimeAsync(30_000);
  sockets[2]!.onclose?.({});
  expect(states.at(-1)).toBe("down");

  connection.wake();
  expect(sockets).toHaveLength(4);
  sockets[3]!.onopen?.({});
  expect(states.at(-1)).toBe("open");
  connection.close();
  await vi.advanceTimersByTimeAsync(60_000);
  expect(sockets).toHaveLength(4);
});
