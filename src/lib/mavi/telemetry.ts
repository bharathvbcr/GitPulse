/**
 * Pure formatting and threshold helpers for Mavi context-window telemetry,
 * per-turn token counts, and byte sizes.
 */

export type ContextMeterTone = "normal" | "warn" | "danger";

export interface ContextMeterView {
  readonly used: number;
  readonly window: number;
  readonly threshold: number | null;
  readonly percent: number;
  readonly tone: ContextMeterTone;
  readonly label: string;
  readonly tooltip: string;
}

/** Formats a token count compactly (`317`, `54k`, `1.2M`). */
export function formatCompactTokens(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens < 0) return "0";
  if (tokens < 1_000) return String(Math.round(tokens));
  if (tokens < 1_000_000) {
    const k = tokens / 1_000;
    return k >= 100 ? `${Math.round(k)}k` : `${Math.round(k)}k`;
  }
  const m = tokens / 1_000_000;
  return `${m >= 10 ? Math.round(m) : m.toFixed(1)}M`;
}

/** Formats a per-turn token count with one decimal place in the thousands (`54.0k`, `317`). */
export function formatTurnTokens(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens < 0) return "0";
  if (tokens < 1_000) return String(Math.round(tokens));
  if (tokens < 1_000_000) return `${(tokens / 1_000).toFixed(1)}k`;
  return `${(tokens / 1_000_000).toFixed(2)}M`;
}

/** Formats a byte count for live output tails and full-output badges (`48 KB`, `1.4 MB`). */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/** Computes the inline context meter view model, or null when window/usage is unknown. */
export function buildContextMeter(params: {
  used: number | null | undefined;
  window: number | null | undefined;
  threshold: number | null | undefined;
  inputTokens?: number;
  cacheReadTokens?: number;
  cacheCreationTokens?: number;
  outputTokens?: number;
}): ContextMeterView | null {
  const { used, window } = params;
  if (used == null || window == null || !Number.isFinite(used) || !Number.isFinite(window) || window <= 0) {
    return null;
  }
  const threshold = params.threshold != null && Number.isFinite(params.threshold) && params.threshold > 0
    ? params.threshold
    : null;
  const percent = Math.max(0, Math.min(100, Math.round((used / window) * 100)));
  let tone: ContextMeterTone = "normal";
  if ((threshold !== null && used >= threshold) || percent >= 95) {
    tone = "danger";
  } else if ((threshold !== null && used >= threshold * 0.85) || percent >= 80) {
    tone = "warn";
  }

  const label = `${formatCompactTokens(used)} / ${formatCompactTokens(window)} (${percent}%)`;
  const parts = [
    `Context: ${used.toLocaleString()} / ${window.toLocaleString()} tokens (${percent}%)`,
    `Input: ${(params.inputTokens ?? 0).toLocaleString()}`,
    `Cache read: ${(params.cacheReadTokens ?? 0).toLocaleString()}`,
    `Cache write: ${(params.cacheCreationTokens ?? 0).toLocaleString()}`,
    `Output: ${(params.outputTokens ?? 0).toLocaleString()}`,
  ];
  if (threshold !== null) {
    parts.push(`Autocompact threshold: ${threshold.toLocaleString()}`);
  }
  return {
    used,
    window,
    threshold,
    percent,
    tone,
    label,
    tooltip: parts.join(" · "),
  };
}
