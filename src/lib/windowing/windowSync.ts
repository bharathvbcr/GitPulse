/**
 * Cross-window state synchronization bridge between `"main"` and detached
 * `"waylode-popout-*"` workspace windows.
 *
 * Uses Tauri's `cmd_window_sync_publish` + `waylode-window-sync` events in
 * desktop builds (and falls back to `BroadcastChannel` in browser/test envs)
 * to keep editor draft ownership, serial file saves, and active surface
 * handoffs synchronized without split-brain mutations.
 */

import { isTauri } from "../platform";
import { invoke } from "../ipc/invoke";
import {
  clearRemoteWindowDrafts,
  onLocalEditorDraftsChange,
  setRemoteWindowDrafts,
} from "../files/editorDraftRegistry";
import {
  noteRemoteFileSave,
  onFileSaveLifecycle,
  type SaveLifecyclePhase,
} from "../files/serialSave";

export const WINDOW_SYNC_EVENT = "waylode-window-sync";
export const WINDOW_REDOCK_EVENT = "waylode-window-redock";
export const WINDOW_CLOSED_EVENT = "waylode-window-closed";
const BROADCAST_CHANNEL_NAME = "waylode-window-sync-v1";

export type WindowSyncChannel =
  | "editor-drafts"
  | "file-save"
  | "surface-state"
  | "window-heartbeat";

export interface WindowSyncEnvelope {
  sourceLabel: string;
  channel: WindowSyncChannel;
  payload: Record<string, unknown>;
  sentAtMs?: number;
}

type SyncHandler = (envelope: WindowSyncEnvelope) => void;
const handlers = new Set<SyncHandler>();

function hasTauriInternals(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window && isTauri();
}

export function currentWindowLabel(): string {
  if (typeof window !== "undefined") {
    const params = new URLSearchParams(window.location.search);
    const explicit = params.get("window")?.trim();
    if (explicit) return explicit;
  }
  return "main";
}

export function onWindowSync(handler: SyncHandler): () => void {
  handlers.add(handler);
  return () => {
    handlers.delete(handler);
  };
}

function dispatchIncoming(envelope: WindowSyncEnvelope, selfLabel: string): void {
  if (!envelope || envelope.sourceLabel === selfLabel) return;

  if (envelope.channel === "editor-drafts") {
    const repo = typeof envelope.payload.repo === "string" ? envelope.payload.repo : "";
    const paths = Array.isArray(envelope.payload.paths)
      ? envelope.payload.paths.filter((p): p is string => typeof p === "string")
      : [];
    if (repo) {
      setRemoteWindowDrafts(envelope.sourceLabel, repo, paths);
    }
  } else if (envelope.channel === "file-save") {
    const key = typeof envelope.payload.key === "string" ? envelope.payload.key : "";
    const phase = envelope.payload.phase as SaveLifecyclePhase | undefined;
    if (key && (phase === "start" || phase === "finish")) {
      noteRemoteFileSave(key, phase);
    }
  }

  for (const handler of handlers) {
    handler(envelope);
  }
}

export async function publishWindowSync(
  channel: WindowSyncChannel,
  payload: Record<string, unknown>,
  sourceLabel = currentWindowLabel(),
): Promise<void> {
  const envelope: WindowSyncEnvelope = {
    sourceLabel,
    channel,
    payload,
    sentAtMs: Date.now(),
  };

  if (hasTauriInternals()) {
    try {
      await invoke<number>("cmd_window_sync_publish", { envelope });
      return;
    } catch {
      // Fall through to BroadcastChannel if IPC is unavailable.
    }
  }

  if (typeof BroadcastChannel !== "undefined") {
    try {
      const bc = new BroadcastChannel(BROADCAST_CHANNEL_NAME);
      bc.postMessage(envelope);
      bc.close();
    } catch {
      // Ignore BroadcastChannel errors in restricted contexts.
    }
  }
}

/**
 * Installs the cross-window sync bridge for the lifetime of the current
 * window, forwarding local editor draft and serial-save transitions to sibling
 * windows and mirroring remote updates locally.
 */
export function installWindowSyncBridge(selfLabel = currentWindowLabel()): () => void {
  let disposed = false;
  const cleanups: Array<() => void> = [];

  cleanups.push(
    onLocalEditorDraftsChange((repo, paths, owner) => {
      void publishWindowSync("editor-drafts", { repo, paths, owner }, selfLabel);
    }),
  );

  cleanups.push(
    onFileSaveLifecycle((key, phase) => {
      void publishWindowSync("file-save", { key, phase }, selfLabel);
    }),
  );

  if (hasTauriInternals()) {
    void import("@tauri-apps/api/event").then(async ({ listen }) => {
      if (disposed) return;
      const unlistenSync = await listen<WindowSyncEnvelope>(WINDOW_SYNC_EVENT, (event) => {
        dispatchIncoming(event.payload, selfLabel);
      });
      const unlistenClosed = await listen<{ label?: string }>(WINDOW_CLOSED_EVENT, (event) => {
        if (event.payload?.label) {
          clearRemoteWindowDrafts(event.payload.label);
        }
      });
      if (disposed) {
        unlistenSync();
        unlistenClosed();
      } else {
        cleanups.push(unlistenSync, unlistenClosed);
      }
    });
  } else if (typeof BroadcastChannel !== "undefined") {
    try {
      const bc = new BroadcastChannel(BROADCAST_CHANNEL_NAME);
      bc.onmessage = (event: MessageEvent<WindowSyncEnvelope>) => {
        dispatchIncoming(event.data, selfLabel);
      };
      cleanups.push(() => bc.close());
    } catch {
      // Ignore in environments where BroadcastChannel is disabled.
    }
  }

  return () => {
    disposed = true;
    for (const cleanup of cleanups) cleanup();
  };
}
