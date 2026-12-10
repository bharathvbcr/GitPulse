import type { SessionSnapshot, SessionSpendSnapshot, SpendBreakerState } from "./types";

const NANO_PER_USD = 1_000_000_000;

export interface SpendBreakerBadge {
  readonly label: string;
  readonly shortLabel: string;
  readonly tone: "success" | "warning" | "danger" | "neutral";
  readonly detail: string;
}

/** Formats integer nano-USD into a compact human-readable USD string (e.g. `$0.00`, `$1.42`). */
export function formatNanoUsd(nanoUsd: number): string {
  if (!Number.isFinite(nanoUsd) || nanoUsd <= 0) {
    return "$0.00";
  }
  const usd = nanoUsd / NANO_PER_USD;
  if (usd < 0.01) {
    return `$${usd.toFixed(4)}`;
  }
  return `$${usd.toFixed(2)}`;
}

/** Formats token counts compactly (e.g. `450`, `12.4K`, `1.2M`). */
export function formatTokenCount(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens <= 0) {
    return "0";
  }
  if (tokens >= 1_000_000) {
    return `${(tokens / 1_000_000).toFixed(1)}M`;
  }
  if (tokens >= 1_000) {
    return `${(tokens / 1_000).toFixed(1)}K`;
  }
  return String(Math.round(tokens));
}

/** Returns total tokens (input + output + cache read + cache creation) for a spend snapshot. */
export function totalSessionTokens(spend: SessionSpendSnapshot): number {
  return (
    spend.input_tokens +
    spend.output_tokens +
    (spend.cache_read_tokens ?? 0) +
    (spend.cache_creation_tokens ?? 0)
  );
}

/** Computes clamped 0..1 progress toward an optional cap, or null when no cap is armed. */
export function getCapProgress(costNano: number, capNano?: number): number | null {
  if (capNano === undefined || !Number.isFinite(capNano) || capNano <= 0) {
    return null;
  }
  if (!Number.isFinite(costNano) || costNano <= 0) {
    return 0;
  }
  return Math.min(1, Math.max(0, costNano / capNano));
}

export function isBreakerTripped(state?: SpendBreakerState): boolean {
  return state === "tripped_session" || state === "tripped_daily";
}

/** Derives display labels and visual tone for a session's circuit-breaker status. */
export function getBreakerBadge(spend: SessionSpendSnapshot): SpendBreakerBadge {
  switch (spend.breaker_state) {
    case "tripped_daily":
      return {
        label: "Daily Cap Tripped",
        shortLabel: "DAILY CAP",
        tone: "danger",
        detail:
          spend.breaker_reason ??
          `Daily spend reached ${formatNanoUsd(spend.daily_cost_nano_usd)}.`,
      };
    case "tripped_session":
      return {
        label: "Session Cap Tripped",
        shortLabel: "CAP TRIPPED",
        tone: "danger",
        detail:
          spend.breaker_reason ??
          `Session spend reached ${formatNanoUsd(spend.cost_nano_usd)}.`,
      };
    case "warning":
      return {
        label: "Approaching Cap",
        shortLabel: "NEAR CAP",
        tone: "warning",
        detail: spend.breaker_reason ?? "Spend is approaching the configured circuit-breaker cap.",
      };
    case "ok":
    default:
      return {
        label: "Breaker OK",
        shortLabel: "OK",
        tone: "success",
        detail: "Observed spend is within configured circuit-breaker limits.",
      };
  }
}

/**
 * Evaluates honest remote stop availability from `SessionSnapshot.capabilities`.
 * Never pretends an observe-only or ungated session without a control handle can be stopped.
 */
export function getRemoteStopAvailability(session: SessionSnapshot): {
  readonly supported: boolean;
  readonly channelLabel: string;
  readonly reason?: string;
} {
  const cap = session.capabilities;
  if (!cap.supports_remote_stop || cap.stop_channel === "unsupported") {
    return {
      supported: false,
      channelLabel: "Unsupported",
      reason: cap.ungated
        ? "This ungated session has no desktop control handle; stop it natively on desktop."
        : "Observe-only session: desktop has no remote stop control handle.",
    };
  }
  if (cap.stop_channel === "codex_turn_interrupt") {
    return {
      supported: true,
      channelLabel: "Codex Turn Interrupt",
    };
  }
  if (cap.stop_channel === "mavi_control") {
    return {
      supported: true,
      channelLabel: "Mavi Control Stream",
    };
  }
  return {
    supported: true,
    channelLabel: "Desktop Control Handle",
  };
}
