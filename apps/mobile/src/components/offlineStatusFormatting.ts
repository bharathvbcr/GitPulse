import type { ConnectionState } from "../client/ControlPlaneClient";

/**
 * Formats the relative age of the last synced snapshot/delta for the compact
 * inline offline strip.
 */
export function formatLastSynced(lastSyncedAtMs: number | null, nowMs: number = Date.now()): string {
  if (lastSyncedAtMs === null || !Number.isFinite(lastSyncedAtMs)) {
    return "Never synced";
  }
  const elapsedSec = Math.max(0, Math.floor((nowMs - lastSyncedAtMs) / 1000));
  if (elapsedSec < 10) {
    return "Last synced just now";
  }
  if (elapsedSec < 60) {
    return `Last synced ${elapsedSec}s ago`;
  }
  const elapsedMin = Math.floor(elapsedSec / 60);
  if (elapsedMin < 60) {
    return `Last synced ${elapsedMin}m ago`;
  }
  const elapsedHr = Math.floor(elapsedMin / 60);
  if (elapsedHr < 24) {
    return `Last synced ${elapsedHr}h ago`;
  }
  const elapsedDays = Math.floor(elapsedHr / 24);
  return `Last synced ${elapsedDays}d ago`;
}

/**
 * Returns the concise left-side status label for the offline strip.
 */
export function getOfflineStripLabel(connectionState: ConnectionState): string {
  switch (connectionState) {
    case "connecting":
    case "handshaking":
      return "Reconnecting · Cached state";
    case "revoked":
      return "Revoked · Disconnected";
    case "disconnected":
    default:
      return "Offline · Cached state";
  }
}
