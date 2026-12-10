/**
 * Compact display helpers for Mavi token telemetry, context window saturation,
 * and rate-limit warnings. Pure functions shared between `MaviPane` and `MaviTimeline`.
 */
import type { RateLimitState, ThreadState, TokenUsage } from "./types";

export interface ContextMeter {
  readonly used: number;
  readonly limit: number;
  readonly percent: number;
  readonly threshold: number | null;
  readonly tone: "neutral" | "warn" | "danger";
  readonly title: string;
}

/** Formats a token count compactly (e.g. `850`, `1.2k`, `54k`, `1.0M`). */
export function formatTokenCount(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens <= 0) return "0";
  const rounded = Math.round(tokens);
  if (rounded < 1000) return String(rounded);
  if (rounded < 1_000_000) {
    const k = rounded / 1000;
    return k >= 10 ? `${Math.round(k)}k` : `${k.toFixed(1).replace(/\.0$/, "")}k`;
  }
  const m = rounded / 1_000_000;
  return m >= 10 ? `${Math.round(m)}M` : `${m.toFixed(1).replace(/\.0$/, "")}M`;
}

/** Detailed tooltip text for per-turn or cumulative token usage. */
export function formatTokenBreakdown(usage: TokenUsage): string {
  const parts: string[] = [];
  if (usage.inputTokens > 0) parts.push(`${formatTokenCount(usage.inputTokens)} in`);
  if (usage.cacheReadTokens > 0) parts.push(`${formatTokenCount(usage.cacheReadTokens)} cached`);
  if (usage.cacheCreationTokens > 0) parts.push(`${formatTokenCount(usage.cacheCreationTokens)} cache write`);
  if (usage.outputTokens > 0) parts.push(`${formatTokenCount(usage.outputTokens)} out`);
  return parts.length > 0 ? `${formatTokenCount(usage.totalTokens)} tokens (${parts.join(" · ")})` : `${formatTokenCount(usage.totalTokens)} tokens`;
}

/**
 * Computes the header context saturation meter from a replayed `ThreadState`.
 * Returns `null` when either current context fill or window size is unknown.
 */
export function contextMeter(
  thread: Pick<ThreadState, "contextTokens" | "contextWindow" | "autocompact"> | null | undefined,
): ContextMeter | null {
  if (!thread) return null;
  const used = thread.contextTokens ?? null;
  const limit = thread.contextWindow ?? thread.autocompact?.effectiveWindow ?? null;
  if (used === null || limit === null || !Number.isFinite(used) || !Number.isFinite(limit) || limit <= 0 || used < 0) {
    return null;
  }
  const percent = Math.min(100, Math.round((used / limit) * 100));
  const threshold =
    thread.autocompact?.enabled && thread.autocompact.threshold && thread.autocompact.threshold > 0
      ? thread.autocompact.threshold
      : null;

  let tone: "neutral" | "warn" | "danger" = "neutral";
  if ((threshold !== null && used >= threshold) || percent >= 95) {
    tone = "danger";
  } else if ((threshold !== null && used >= threshold * 0.85) || percent >= 80) {
    tone = "warn";
  }

  const parts = [`Context: ${formatTokenCount(used)} / ${formatTokenCount(limit)} (${percent}%)`];
  if (threshold !== null) {
    parts.push(`Autocompact at ${formatTokenCount(threshold)}`);
  }
  return {
    used,
    limit,
    percent,
    threshold,
    tone,
    title: parts.join(" · "),
  };
}

/** Active rate-limit badge info, or `null` when status is `allowed` or absent. */
export function rateLimitNotice(
  rateLimit: RateLimitState | null | undefined,
): { label: string; tone: "warn" | "danger"; title: string } | null {
  if (!rateLimit || !rateLimit.status || rateLimit.status === "allowed") return null;
  const isWarning = rateLimit.status === "allowed_warning";
  const label = isWarning ? "Limit warning" : "Rate limited";
  const details: string[] = [isWarning ? "Approaching usage limit" : `Usage limit (${rateLimit.status})`];
  if (rateLimit.rateLimitType) details.push(rateLimit.rateLimitType);
  if (rateLimit.message) details.push(rateLimit.message);
  return {
    label,
    tone: isWarning ? "warn" : "danger",
    title: details.join(" · "),
  };
}
