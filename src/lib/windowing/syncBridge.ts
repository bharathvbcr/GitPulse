/**
 * Typed BroadcastChannel bridge for cross-window frontend synchronization.
 *
 * Each webview (main or detached popout) receives a unique `windowId`. Every
 * outgoing message is stamped with `senderId` and incoming self-originated
 * messages are ignored to prevent echo loops.
 *
 * Only lightweight metadata crosses the channel: terminal session records
 * (never raw PTY byte streams), unsaved draft paths (never file buffer
 * contents), and popout-initiated workspace edits forwarded to the main
 * window.
 *
 * Degrades cleanly to a no-op in headless Vitest or browser environments
 * where `BroadcastChannel` is absent.
 */

import type { RepositoryDrafts } from "../files/editorDraftRegistry";
import type { PersistedWorkspace } from "../repos/persist";
import type { RemoteTerminalSessionData } from "../terminal/sessionRegistry";
import { isPopoutWindow } from "./popout";

export const SYNC_CHANNEL_NAME = "waylode.window.sync.v1";
export const DEFAULT_HEARTBEAT_INTERVAL_MS = 5_000;
export const DEFAULT_HEARTBEAT_TIMEOUT_MS = 15_000;

export type WindowRole = "main" | "popout";

export interface SyncMessageBase {
  senderId: string;
  sentAt: number;
}

export type SyncPayload =
  | { type: "peer:hello"; role: WindowRole }
  | { type: "peer:heartbeat" }
  | { type: "peer:bye" }
  | { type: "terminal:snapshot"; sessions: RemoteTerminalSessionData[] }
  | { type: "terminal:upsert"; session: RemoteTerminalSessionData }
  | { type: "terminal:remove"; key: string }
  | { type: "drafts:snapshot"; drafts: RepositoryDrafts[] }
  | { type: "drafts:update"; repo: string; paths: string[] }
  | { type: "workspace:edit"; workspace: PersistedWorkspace; droppedPaths: string[] };

export type SyncMessage = SyncPayload & SyncMessageBase;

export interface BroadcastChannelLike {
  postMessage(message: unknown): void;
  addEventListener(type: "message", listener: (event: { data: unknown }) => void): void;
  removeEventListener(type: "message", listener: (event: { data: unknown }) => void): void;
  close(): void;
}

export interface WindowSyncBridgeOptions {
  channelName?: string;
  windowId?: string;
  role?: WindowRole;
  heartbeatIntervalMs?: number;
  heartbeatTimeoutMs?: number;
  now?: () => number;
  channelFactory?: (name: string) => BroadcastChannelLike | null;
  /** Disable automatic window `pagehide`/`beforeunload` listeners (for isolated tests). */
  bindWindowLifecycle?: boolean;
}

export interface WindowSyncBridge {
  readonly windowId: string;
  readonly role: WindowRole;
  readonly active: boolean;
  /** Broadcasts a typed payload stamped with this window's ID. */
  post(payload: SyncPayload): void;
  /** Subscribes to non-self messages arriving on the channel. */
  subscribe(listener: (message: SyncMessage) => void): () => void;
  /** Invoked whenever a remote peer announces itself via `peer:hello`. */
  onPeerHello(listener: (peerId: string, role: WindowRole) => void): () => void;
  /** Invoked when a remote peer leaves (`peer:bye`) or misses heartbeat timeout. */
  onPeerGone(listener: (peerId: string) => void): () => void;
  /** Announces this window is leaving (also triggered on `pagehide` / `beforeunload`). */
  announceBye(): void;
  /** Checks tracked peers and expires any past `heartbeatTimeoutMs`. */
  pruneExpiredPeers(): string[];
  /** Tears down listeners, timers, and the underlying channel. */
  destroy(): void;
}

function generateWindowId(): string {
  try {
    if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
      return crypto.randomUUID();
    }
  } catch {
    // Fall back to timestamp + random entropy.
  }
  return `win-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function defaultChannelFactory(name: string): BroadcastChannelLike | null {
  if (typeof BroadcastChannel === "undefined") return null;
  try {
    return new BroadcastChannel(name);
  } catch {
    return null;
  }
}

function isSyncMessage(value: unknown): value is SyncMessage {
  if (!value || typeof value !== "object") return false;
  const candidate = value as Record<string, unknown>;
  return (
    typeof candidate.type === "string" &&
    typeof candidate.senderId === "string" &&
    candidate.senderId.length > 0 &&
    typeof candidate.sentAt === "number"
  );
}

/**
 * Creates a typed cross-window BroadcastChannel sync bridge with unique window
 * identity, echo suppression, and heartbeat-based peer cleanup.
 */
export function createWindowSyncBridge(options: WindowSyncBridgeOptions = {}): WindowSyncBridge {
  const windowId = options.windowId ?? generateWindowId();
  const role: WindowRole = options.role ?? (isPopoutWindow() ? "popout" : "main");
  const channelName = options.channelName ?? SYNC_CHANNEL_NAME;
  const heartbeatIntervalMs = options.heartbeatIntervalMs ?? DEFAULT_HEARTBEAT_INTERVAL_MS;
  const heartbeatTimeoutMs = options.heartbeatTimeoutMs ?? DEFAULT_HEARTBEAT_TIMEOUT_MS;
  const now = options.now ?? (() => Date.now());
  const channelFactory = options.channelFactory ?? defaultChannelFactory;
  const bindWindowLifecycle = options.bindWindowLifecycle ?? true;

  const channel = channelFactory(channelName);
  const messageListeners = new Set<(message: SyncMessage) => void>();
  const peerHelloListeners = new Set<(peerId: string, role: WindowRole) => void>();
  const peerGoneListeners = new Set<(peerId: string) => void>();
  const peerLastSeen = new Map<string, number>();

  let destroyed = false;
  let byeSent = false;
  let heartbeatTimer: ReturnType<typeof setInterval> | null = null;

  function post(payload: SyncPayload): void {
    if (destroyed || !channel) return;
    const message: SyncMessage = {
      ...payload,
      senderId: windowId,
      sentAt: now(),
    };
    try {
      channel.postMessage(message);
    } catch {
      // Ignore closed channel or structured-clone failures.
    }
  }

  function notifyPeerGone(peerId: string): void {
    peerLastSeen.delete(peerId);
    for (const listener of [...peerGoneListeners]) {
      try {
        listener(peerId);
      } catch {
        // Isolate subscriber errors so every cleanup handler runs.
      }
    }
  }

  function pruneExpiredPeers(): string[] {
    const cutoff = now() - heartbeatTimeoutMs;
    const expired: string[] = [];
    for (const [peerId, lastSeen] of peerLastSeen) {
      if (lastSeen < cutoff) {
        expired.push(peerId);
      }
    }
    for (const peerId of expired) {
      notifyPeerGone(peerId);
    }
    return expired;
  }

  function handleMessage(event: { data: unknown }): void {
    if (destroyed) return;
    const message = event.data;
    if (!isSyncMessage(message)) return;
    // Ignore self-originated messages to prevent echo loops.
    if (message.senderId === windowId) return;

    if (message.type === "peer:bye") {
      notifyPeerGone(message.senderId);
      return;
    }

    peerLastSeen.set(message.senderId, now());

    if (message.type === "peer:hello") {
      for (const listener of [...peerHelloListeners]) {
        try {
          listener(message.senderId, message.role);
        } catch {
          // Isolate subscriber errors.
        }
      }
    }

    for (const listener of [...messageListeners]) {
      try {
        listener(message);
      } catch {
        // Isolate subscriber errors.
      }
    }
  }

  function announceBye(): void {
    if (destroyed || byeSent) return;
    byeSent = true;
    post({ type: "peer:bye" });
  }

  const onUnload = () => {
    announceBye();
  };

  if (channel) {
    channel.addEventListener("message", handleMessage);
    if (heartbeatIntervalMs > 0 && typeof setInterval === "function") {
      heartbeatTimer = setInterval(() => {
        if (destroyed) return;
        pruneExpiredPeers();
        post({ type: "peer:heartbeat" });
      }, heartbeatIntervalMs);
      if (heartbeatTimer && typeof heartbeatTimer === "object" && "unref" in heartbeatTimer) {
        (heartbeatTimer as { unref?: () => void }).unref?.();
      }
    }
    if (
      bindWindowLifecycle &&
      typeof window !== "undefined" &&
      typeof window.addEventListener === "function"
    ) {
      window.addEventListener("pagehide", onUnload);
      window.addEventListener("beforeunload", onUnload);
    }
    // Announce presence so existing windows share their snapshots.
    post({ type: "peer:hello", role });
  }

  return {
    windowId,
    role,
    active: channel !== null,
    post,
    subscribe(listener) {
      messageListeners.add(listener);
      return () => {
        messageListeners.delete(listener);
      };
    },
    onPeerHello(listener) {
      peerHelloListeners.add(listener);
      return () => {
        peerHelloListeners.delete(listener);
      };
    },
    onPeerGone(listener) {
      peerGoneListeners.add(listener);
      return () => {
        peerGoneListeners.delete(listener);
      };
    },
    announceBye,
    pruneExpiredPeers,
    destroy() {
      if (destroyed) return;
      announceBye();
      destroyed = true;
      if (heartbeatTimer !== null) {
        clearInterval(heartbeatTimer);
        heartbeatTimer = null;
      }
      if (
        bindWindowLifecycle &&
        typeof window !== "undefined" &&
        typeof window.removeEventListener === "function"
      ) {
        window.removeEventListener("pagehide", onUnload);
        window.removeEventListener("beforeunload", onUnload);
      }
      if (channel) {
        channel.removeEventListener("message", handleMessage);
        try {
          channel.close();
        } catch {
          // Ignore close errors.
        }
      }
      messageListeners.clear();
      peerHelloListeners.clear();
      peerGoneListeners.clear();
      peerLastSeen.clear();
    },
  };
}

export const windowSyncBridge: WindowSyncBridge = createWindowSyncBridge();
