import { emit, listen, type UnlistenFn } from "@tauri-apps/api/event";
import { isTauri } from "../platform";
import type { SelectionKind } from "../repos/storeTypes";

export const DIFF_SELECTION_CHANGED_EVENT = "waylode://diff-selection-changed";
export const TERMINAL_HANDOFF_RELEASED_EVENT = "waylode://terminal-handoff-released";
export const TERMINAL_HANDOFF_REVERTED_EVENT = "waylode://terminal-handoff-reverted";
export const TERMINAL_HANDOFF_INCOMING_EVENT = "waylode://terminal-handoff-incoming";

export interface DiffSelectionEventPayload {
  repoPath: string;
  selectionKind: SelectionKind;
  filePath: string | null;
  isStaged: boolean;
  commitId: string | null;
  compareBase: string | null;
}

export interface TerminalHandoffReleasedPayload {
  session_id: string;
  popout_id: string;
}

export interface TerminalHandoffRevertedPayload {
  session_id: string;
  popout_id: string;
  repo_path: string;
  launcher: string;
  title: string | null;
  reason: string;
}

export interface TerminalHandoffIncomingPayload {
  session_id: string;
  popout_id: string;
  repo_path: string;
  launcher: string;
  title: string | null;
}

/** True when the current document is a detached popout window (`?popout=diff|terminal`). */
export function isPopoutWindow(): boolean {
  if (typeof window === "undefined" || !window.location?.search) return false;
  const raw = new URLSearchParams(window.location.search).get("popout");
  return raw === "diff" || raw === "terminal";
}

/** Returns the current Tauri window label, defaulting to `"main"` outside Tauri. */
export async function currentWindowLabel(): Promise<string> {
  if (!isTauri()) return "main";
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    return getCurrentWindow().label || "main";
  } catch {
    return "main";
  }
}

/** Closes the current Tauri window (used by Re-dock in a detached terminal popout). */
export async function closeCurrentPopoutWindow(): Promise<void> {
  if (!isTauri()) return;
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    await getCurrentWindow().close();
  } catch {
    /* window already closing */
  }
}

/**
 * Broadcasts a main-window diff selection change to detached diff windows.
 * Never broadcasts from inside a popout window to prevent feedback loops.
 */
export function emitDiffSelectionChanged(
  payload: DiffSelectionEventPayload,
  deps: { tauri?: boolean; popout?: boolean; emitFn?: typeof emit } = {},
): void {
  const inTauri = deps.tauri ?? isTauri();
  const inPopout = deps.popout ?? isPopoutWindow();
  if (!inTauri || inPopout) return;
  const send = deps.emitFn ?? emit;
  void Promise.resolve(send(DIFF_SELECTION_CHANGED_EVENT, payload)).catch(() => {
    /* no listeners or window closing */
  });
}

/** Subscribes to `waylode://diff-selection-changed` events from the main window. */
export function listenDiffSelectionChanged(
  handler: (payload: DiffSelectionEventPayload) => void,
  deps: { tauri?: boolean; listenFn?: typeof listen } = {},
): () => void {
  const inTauri = deps.tauri ?? isTauri();
  if (!inTauri) return () => {};
  const subscribe = deps.listenFn ?? listen;
  let disposed = false;
  let unlisten: UnlistenFn | null = null;
  void subscribe<DiffSelectionEventPayload>(DIFF_SELECTION_CHANGED_EVENT, (event) => {
    if (!disposed && event?.payload) handler(event.payload);
  })
    .then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    })
    .catch(() => {});
  return () => {
    disposed = true;
    unlisten?.();
    unlisten = null;
  };
}

/**
 * Subscribes to atomic PTY handoff lifecycle events for the current window.
 * Kept in this module so `TerminalPanel.svelte` owns no direct `@tauri-apps/api/event`
 * subscription (`TerminalPanel.lifecycle.test.ts`).
 */
export function listenTerminalHandoffEvents(
  handlers: {
    onReleased?: (payload: TerminalHandoffReleasedPayload) => void;
    onReverted?: (payload: TerminalHandoffRevertedPayload) => void;
    onIncoming?: (payload: TerminalHandoffIncomingPayload) => void;
  },
  deps: { tauri?: boolean; listenFn?: typeof listen } = {},
): () => void {
  const inTauri = deps.tauri ?? isTauri();
  if (!inTauri) return () => {};
  const subscribe = deps.listenFn ?? listen;
  let disposed = false;
  const unlisteners: UnlistenFn[] = [];

  const bind = <T>(eventName: string, fn: ((payload: T) => void) | undefined) => {
    if (!fn) return;
    void subscribe<T>(eventName, (event) => {
      if (!disposed && event?.payload) fn(event.payload);
    })
      .then((un) => {
        if (disposed) un();
        else unlisteners.push(un);
      })
      .catch(() => {});
  };

  bind(TERMINAL_HANDOFF_RELEASED_EVENT, handlers.onReleased);
  bind(TERMINAL_HANDOFF_REVERTED_EVENT, handlers.onReverted);
  bind(TERMINAL_HANDOFF_INCOMING_EVENT, handlers.onIncoming);

  return () => {
    disposed = true;
    for (const un of unlisteners) un();
    unlisteners.length = 0;
  };
}
