import { formatLinesDelta, formatPercentDelta, type CoverageDeltaSummary } from "./delta";

export type VerificationOutcome = "running" | "verifying" | "verified" | "unchanged";

export interface SessionVerificationTracker {
  /** True if this session ID has already triggered an automatic post-exit rescan. */
  hasHandled(sessionId: string): boolean;
  /** Marks a session ID as handled; returns true if this is the first time (caller should rescan). */
  markHandled(sessionId: string): boolean;
  /** Clears tracked session IDs (intended for unit tests). */
  reset(): void;
}

const MAX_TRACKED_SESSIONS = 64;

/**
 * Module-scoped tracker for exited coding-agent sessions so switching tabs or
 * remounting `CoverageAgentPrompt.svelte` never triggers a duplicate rescan
 * for a session that was already verified.
 */
export function createSessionVerificationTracker(
  maxEntries = MAX_TRACKED_SESSIONS,
): SessionVerificationTracker {
  const handled = new Set<string>();
  return {
    hasHandled(sessionId: string): boolean {
      return handled.has(sessionId);
    },
    markHandled(sessionId: string): boolean {
      if (!sessionId || handled.has(sessionId)) return false;
      handled.add(sessionId);
      while (handled.size > maxEntries) {
        const oldest = handled.values().next().value;
        if (oldest === undefined) break;
        handled.delete(oldest);
      }
      return true;
    },
    reset(): void {
      handled.clear();
    },
  };
}

/** Shared tracker used by `CoverageAgentPrompt.svelte` across mounts and tab switches. */
export const coverageSessionVerification = createSessionVerificationTracker();

export interface VerificationStatusCopy {
  outcome: VerificationOutcome;
  message: string;
}

/**
 * Derives live verification copy for the agent session bar from session status,
 * active scan state, and the current coverage delta.
 */
export function describeAgentVerification(
  sessionStatus: string,
  scanning: boolean,
  delta: CoverageDeltaSummary | null,
): VerificationStatusCopy {
  if (sessionStatus !== "exited") {
    return {
      outcome: "running",
      message: "Agent is running. Coverage will rescan automatically when the session exits.",
    };
  }
  if (scanning) {
    return {
      outcome: "verifying",
      message: "Session exited — verifying updated coverage…",
    };
  }
  if (delta?.overall.changed) {
    const parts: string[] = [];
    if (delta.overall.percentageDelta !== 0) {
      parts.push(formatPercentDelta(delta.overall.percentageDelta));
    }
    if (delta.overall.linesHitDelta !== 0) {
      parts.push(formatLinesDelta(delta.overall.linesHitDelta));
    }
    const detail = parts.length > 0 ? ` (${parts.join(", ")})` : "";
    return {
      outcome: "verified",
      message: `Verified: coverage updated${detail}.`,
    };
  }
  if (delta?.hasAnyChange) {
    return {
      outcome: "verified",
      message: `Verified: coverage updated across ${delta.changedFileCount} ${delta.changedFileCount === 1 ? "file" : "files"}.`,
    };
  }
  return {
    outcome: "unchanged",
    message: "Verified: no change in measured coverage totals.",
  };
}
