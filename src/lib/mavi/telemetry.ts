/**
 * Pure formatting and threshold helpers for Mavi context saturation and
 * rate-limit telemetry across MaviRail, MaviPane, and MaviTimeline.
 */
import type { MaviContextTelemetry } from "./types";

/** Ratio (0..1+) of current context usage relative to autocompact threshold or context window. */
export function contextUsageRatio(telemetry: MaviContextTelemetry | null | undefined): number | null {
  if (!telemetry) return null;
  const used = telemetry.used_tokens;
  if (typeof used !== "number" || !Number.isFinite(used) || used <= 0) return null;
  const ceiling =
    typeof telemetry.autocompact_threshold === "number" && telemetry.autocompact_threshold > 0
      ? telemetry.autocompact_threshold
      : typeof telemetry.context_window === "number" && telemetry.context_window > 0
        ? telemetry.context_window
        : null;
  if (!ceiling) return null;
  return used / ceiling;
}

/** True when the session is near compaction (>= 80% of autocompact threshold or >= 75% of context window). */
export function isHighContext(telemetry: MaviContextTelemetry | null | undefined): boolean {
  if (!telemetry) return false;
  const used = telemetry.used_tokens;
  if (typeof used !== "number" || !Number.isFinite(used) || used <= 0) return false;
  if (typeof telemetry.autocompact_threshold === "number" && telemetry.autocompact_threshold > 0) {
    return used / telemetry.autocompact_threshold >= 0.8;
  }
  if (typeof telemetry.context_window === "number" && telemetry.context_window > 0) {
    return used / telemetry.context_window >= 0.75;
  }
  return false;
}

/** True when the backend reported a rate-limit warning (`allowed_warning`) or hard limit. */
export function isRateLimited(telemetry: MaviContextTelemetry | null | undefined): boolean {
  const status = telemetry?.rate_limit_status?.trim();
  return Boolean(status && status !== "allowed");
}

/** True when the rate limit status is an early warning rather than a hard block. */
export function isRateLimitWarning(telemetry: MaviContextTelemetry | null | undefined): boolean {
  return telemetry?.rate_limit_status === "allowed_warning";
}

/** Compact token formatting (e.g. `842`, `54k`, `1.0M`). */
export function formatCompactTokens(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens < 0) return "0";
  if (tokens >= 1_000_000) {
    const m = tokens / 1_000_000;
    return m >= 10 ? `${Math.round(m)}M` : `${m.toFixed(1)}M`;
  }
  if (tokens >= 1_000) {
    const k = tokens / 1_000;
    return k >= 100 ? `${Math.round(k)}k` : `${k.toFixed(k >= 10 ? 0 : 1)}k`;
  }
  return String(Math.round(tokens));
}

/** Compact badge for MaviRail rows when context pressure or rate-limit warnings are active. */
export function railTelemetryBadge(
  telemetry: MaviContextTelemetry | null | undefined,
): { label: string; tone: "warn" | "danger"; title: string } | null {
  if (!telemetry) return null;
  const ratio = contextUsageRatio(telemetry);
  const pct = ratio !== null ? Math.min(999, Math.round(ratio * 100)) : null;
  if (isRateLimited(telemetry)) {
    const hard = !isRateLimitWarning(telemetry);
    const label = hard ? "Rate limited" : pct !== null && isHighContext(telemetry) ? `${pct}% · Limit` : "Limit warn";
    const title = hard
      ? `Rate limit status: ${telemetry.rate_limit_status}`
      : `Approaching rate limit (${telemetry.rate_limit_status})`;
    return { label, tone: hard ? "danger" : "warn", title };
  }
  if (isHighContext(telemetry) && pct !== null) {
    const used = formatCompactTokens(telemetry.used_tokens ?? 0);
    const limit = formatCompactTokens(telemetry.autocompact_threshold ?? telemetry.context_window ?? 0);
    return {
      label: `${pct}% ctx`,
      tone: pct >= 95 ? "danger" : "warn",
      title: `Context usage: ${used} / ${limit} tokens (${pct}%)`,
    };
  }
  return null;
}

/** Compact context summary for MaviPane header meta row (e.g. `54k / 980k (6%)`). */
export function formatContextHeader(telemetry: MaviContextTelemetry | null | undefined): string | null {
  if (!telemetry) return null;
  const used = telemetry.used_tokens;
  if (typeof used !== "number" || !Number.isFinite(used) || used <= 0) return null;
  const window = telemetry.context_window ?? telemetry.autocompact_threshold ?? null;
  if (window && window > 0) {
    const pct = Math.min(999, Math.round((used / window) * 100));
    return `${formatCompactTokens(used)} / ${formatCompactTokens(window)} (${pct}%)`;
  }
  return `${formatCompactTokens(used)} tok`;
}
