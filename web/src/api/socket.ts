import type { ConnectionState } from "../contract/store";
import { parseWire } from "./wire";

/** The part of `WebSocket` the client uses, so that the mock can stand in. */
export interface SocketLike {
  onopen: ((event: unknown) => void) | null;
  onmessage: ((event: { data: unknown }) => void) | null;
  onclose: ((event: unknown) => void) | null;
  close(): void;
}
export type SocketFactory = (path: string) => SocketLike;

export const browserSocket: SocketFactory = (path) => {
  const scheme = location.protocol === "https:" ? "wss:" : "ws:";
  return new WebSocket(`${scheme}//${location.host}${path}`) as unknown as SocketLike;
};

export const RETRY_DELAYS = [500, 1000, 2000, 4000, 8000, 10_000];
const QUIET_MS = 1000;
const DOWN_MS = 30_000;

export interface Connection {
  /** Drops the socket and connects again at once, for example after a gap in `seq`. */
  restart(): void;
  /** Connects now instead of waiting for the next retry. */
  wake(): void;
  close(): void;
}

export function connect(options: {
  factory: SocketFactory;
  /** Called for every attempt, so that `after` is current. */
  path(): string;
  onMessage(data: unknown): void;
  onState(state: ConnectionState): void;
  /** A socket closed; lets the caller find out why. */
  onDrop?(): void;
}): Connection {
  let socket: SocketLike | null = null;
  let attempts = 0;
  let closed = false;
  let lost = false;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let quiet: ReturnType<typeof setTimeout> | undefined;
  let down: ReturnType<typeof setTimeout> | undefined;

  function detach() {
    if (!socket) return;
    socket.onopen = socket.onmessage = socket.onclose = null;
    socket.close();
    socket = null;
  }

  function open() {
    clearTimeout(retry);
    retry = undefined;
    detach();
    const current = options.factory(options.path());
    socket = current;
    current.onopen = () => {
      attempts = 0;
      lost = false;
      clearTimeout(quiet);
      clearTimeout(down);
      options.onState("open");
    };
    current.onmessage = (event) => {
      if (typeof event.data !== "string") return;
      let message: unknown;
      try {
        message = parseWire(event.data);
      } catch {
        return;
      }
      options.onMessage(message);
    };
    current.onclose = () => {
      socket = null;
      if (!lost) {
        lost = true;
        quiet = setTimeout(() => options.onState("reconnecting"), QUIET_MS);
        down = setTimeout(() => options.onState("down"), DOWN_MS);
      }
      const delay = RETRY_DELAYS[Math.min(attempts, RETRY_DELAYS.length - 1)];
      attempts += 1;
      retry = setTimeout(open, delay);
      options.onDrop?.();
    };
  }

  options.onState("connecting");
  open();

  return {
    restart() {
      if (!closed) open();
    },
    wake() {
      if (!closed && retry !== undefined) open();
    },
    close() {
      closed = true;
      clearTimeout(retry);
      clearTimeout(quiet);
      clearTimeout(down);
      detach();
    },
  };
}
