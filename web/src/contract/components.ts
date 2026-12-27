/** Props of components one track builds and another uses. */
import type { PanelTab } from "./store";
import type { DiffFile } from "./types";

/** web/src/diff: `DiffView` (track D). */
export interface DiffViewProps {
  file: DiffFile;
  view: "unified" | "split";
  lineNumbers: boolean;
  maxLines?: number;
}

/** web/src/text: `CodeBlock` (track B). */
export interface CodeBlockProps {
  code: string;
  /** Fence language or file extension; unknown values render plain. */
  language?: string;
  /** Accessible name of the scrollable region. */
  label?: string;
}

/** web/src/transcript: `Transcript` (track B). It owns its scroll container. */
export interface TranscriptProps {
  sessionId: string;
  onOpenFile(path: string): void;
}
export interface TranscriptHandle {
  scrollToLatest(): void;
  scrollToItem(id: string): void;
}

/** web/src/dock: `Dock` (track C). `sessionId` is null on the new-session screen. */
export interface DockProps {
  sessionId: string | null;
  cwd: string;
}

/** web/src/panel: `Panel` (track D). The shell draws the frame or drawer; this draws tabs and body. */
export interface PanelProps {
  sessionId: string;
  tab: PanelTab;
  onTab(tab: PanelTab): void;
  layout: "side" | "drawer" | "full";
  /** Path to scroll to on the Changes tab; `nonce` changes on every request. */
  focusFile: { path: string; nonce: number } | null;
  /** The close button of a drawer. */
  onClose(): void;
  /** The expand toggle of Changes. */
  onExpand(expanded: boolean): void;
}

/** web/src/settings: `Settings` (track D). */
export interface SettingsProps {
  section: string | null;
}

/*
 * DOM hooks the shell relies on:
 * `data-composer` on the composer's text area: `/`, Esc and `F6` move focus to it, and the skip link targets it.
 * `data-approval` on the approval card: the panel drawer's "Show" focuses it (make it focusable).
 * `data-layer` is not needed for Radix menus and dialogs: they mark Esc as handled. A hand-made
 * layer must call `preventDefault()` on the Escape that closes it, or the turn stops as well.
 */
