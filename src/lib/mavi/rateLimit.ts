/**
 * Formatting helpers for Mavi rate-limit countdowns and reset timestamps.
 */

/** Formats a remaining duration in milliseconds as a concise tabular countdown (e.g. "14m 19s", "42s", "1h 05m"). */
export function formatRateLimitCountdown(remainingMs: number): string {
  const totalSeconds = Math.max(0, Math.ceil(remainingMs / 1000));
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) {
    return `${hours}h ${String(minutes).padStart(2, "0")}m`;
  }
  if (minutes > 0) {
    return `${minutes}m ${String(seconds).padStart(2, "0")}s`;
  }
  return `${seconds}s`;
}

/** Formats an epoch-millisecond timestamp as a local wall-clock time (e.g. "4:15 PM"). */
export function formatResetClock(epochMs: number): string {
  try {
    return new Date(epochMs).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  } catch {
    return "";
  }
}
