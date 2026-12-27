/**
 * What the reader did in a session: what is open, where they are. It outlives the rows, which the
 * virtual list unmounts, and the component, which is remounted per session.
 */
import { createContext, useContext, useSyncExternalStore } from "react";

export class ViewState {
  private readonly open = new Map<string, boolean>();
  private readonly listeners = new Set<() => void>();
  readonly ledgers = new Map<string, boolean>();
  /** Null until the reader leaves the end: then the first visible block and its offset. */
  anchor: { key: string; offset: number } | null = null;
  version = 0;

  get(key: string): boolean | undefined {
    return this.open.get(key);
  }

  set(key: string, value: boolean): void {
    this.open.set(key, value);
    this.changed();
  }

  setLedger(turn: string, value: boolean): void {
    this.ledgers.set(turn, value);
    this.changed();
  }

  private changed(): void {
    this.version += 1;
    for (const listener of this.listeners) listener();
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };
}

const KEPT = 8;
const views = new Map<string, ViewState>();

export function viewState(sessionId: string): ViewState {
  const view = views.get(sessionId) ?? new ViewState();
  views.delete(sessionId);
  views.set(sessionId, view);
  if (views.size > KEPT) views.delete(views.keys().next().value!);
  return view;
}

export interface TranscriptContext {
  view: ViewState;
  cwd: string;
  onOpenFile(path: string): void;
  /** Keeps this element where it is on screen through the next change of height. */
  hold(element: Element): void;
}

export const Context = createContext<TranscriptContext | null>(null);

export function useTranscript(): TranscriptContext {
  return useContext(Context)!;
}

/** Open or closed; once toggled by hand it stays that way. */
export function useOpen(key: string, fallback: boolean): [boolean, (element: Element, next?: boolean) => void] {
  const { view, hold } = useTranscript();
  const chosen = useSyncExternalStore(view.subscribe, () => view.get(key));
  const open = chosen ?? fallback;
  return [
    open,
    (element, next) => {
      hold(element);
      view.set(key, next ?? !open);
    },
  ];
}
