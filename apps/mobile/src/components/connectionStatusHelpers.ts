import type { ConnectionState } from "../client/ControlPlaneClient";

export function formatLastSyncedRelative(
  lastSyncedAtMs: number | null,
  nowMs: number = Date.now(),
): string {
  if (lastSyncedAtMs === null) {
    return "never";
  }
  const elapsedSec = Math.max(0, Math.floor((nowMs - lastSyncedAtMs) / 1000));
  if (elapsedSec < 5) {
    return "just now";
  }
  if (elapsedSec < 60) {
    return `${elapsedSec}s ago`;
  }
  const elapsedMin = Math.floor(elapsedSec / 60);
  if (elapsedMin < 60) {
    return `${elapsedMin}m ago`;
  }
  const elapsedHours = Math.floor(elapsedMin / 60);
  if (elapsedHours < 24) {
    return `${elapsedHours}h ago`;
  }
  const elapsedDays = Math.floor(elapsedHours / 24);
  return `${elapsedDays}d ago`;
}

export interface ConnectionStatusCopy {
  readonly title: string;
  readonly message: string;
  readonly tone: "warning" | "danger";
  readonly showReconnect: boolean;
  readonly reconnectDisabled: boolean;
  readonly reconnectLabel: string;
}

export function getConnectionStatusCopy(
  connectionState: ConnectionState,
  lastSyncedAtMs: number | null,
  nowMs: number = Date.now(),
): ConnectionStatusCopy | null {
  if (connectionState === "connected") {
    return null;
  }

  if (connectionState === "revoked") {
    return {
      title: "Device Revoked",
      message:
        "This device was revoked or downgraded. Re-pair from Waylode Desktop to resume remote control.",
      tone: "danger",
      showReconnect: false,
      reconnectDisabled: true,
      reconnectLabel: "Reconnect",
    };
  }

  const relativeSync = formatLastSyncedRelative(lastSyncedAtMs, nowMs);
  const syncFragment =
    lastSyncedAtMs !== null
      ? `Showing cached data · Last synced ${relativeSync}. Remote actions are paused until reconnected.`
      : "No live relay sync yet. Remote actions are paused until reconnected.";

  if (connectionState === "connecting") {
    return {
      title: "Connecting to Relay…",
      message: syncFragment,
      tone: "warning",
      showReconnect: true,
      reconnectDisabled: true,
      reconnectLabel: "Connecting…",
    };
  }

  if (connectionState === "handshaking") {
    return {
      title: "Establishing Encrypted Tunnel…",
      message: syncFragment,
      tone: "warning",
      showReconnect: true,
      reconnectDisabled: true,
      reconnectLabel: "Connecting…",
    };
  }

  return {
    title: "Relay Disconnected",
    message: syncFragment,
    tone: "warning",
    showReconnect: true,
    reconnectDisabled: false,
    reconnectLabel: "Reconnect",
  };
}
