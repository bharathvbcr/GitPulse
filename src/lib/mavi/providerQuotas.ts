/**
 * Pure formatting and routing helpers for cross-provider rate scheduling and
 * fallback handoffs.
 */
import type {
  FallbackPolicy,
  FallbackTarget,
  MaviBackend,
  ProviderQuotaSnapshot,
  ProviderQuotasSnapshot,
  ResumeJob,
  ThreadRateLimitState,
} from "./types";

/** Formats remaining milliseconds as `MM:SS` (or `H:MM:SS` when >= 1 hour). */
export function formatCooldownCountdown(remainingMs: number): string {
  const totalSeconds = Math.max(0, Math.ceil(remainingMs / 1000));
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  const mm = String(minutes).padStart(2, "0");
  const ss = String(seconds).padStart(2, "0");
  return hours > 0 ? `${hours}:${mm}:${ss}` : `${mm}:${ss}`;
}

/** Human-readable provider name for UI banners and quota pills. */
export function providerDisplayName(provider: string): string {
  switch (provider.toLowerCase()) {
    case "claude":
      return "Claude Code";
    case "codex":
      return "Codex";
    case "acp":
      return "ACP";
    case "agy":
      return "Antigravity";
    default:
      return provider;
  }
}

/** Default fallback targets when no snapshot has been loaded yet. */
export const DEFAULT_FALLBACK_TARGETS: Readonly<Record<MaviBackend, readonly FallbackTarget[]>> = {
  claude: [
    { backend: "codex", model: "gpt-5.3-codex", label: "Codex (gpt-5.3-codex)" },
    { backend: "claude", model: "haiku", label: "Claude Haiku (haiku)" },
    { backend: "claude", model: "sonnet", label: "Claude Sonnet (sonnet)" },
  ],
  codex: [
    { backend: "claude", model: "sonnet", label: "Claude Code (sonnet)" },
    { backend: "claude", model: "haiku", label: "Claude Haiku (haiku)" },
  ],
  acp: [
    { backend: "claude", model: "sonnet", label: "Claude Code (sonnet)" },
    { backend: "codex", model: "gpt-5.3-codex", label: "Codex (gpt-5.3-codex)" },
  ],
};

/** Returns the ordered fallback targets for `primaryBackend`, filtering out non-Claude targets on SSH threads. */
export function fallbackTargetsFor(
  snapshot: ProviderQuotasSnapshot | null,
  primaryBackend: MaviBackend,
  isRemoteSsh: boolean,
): readonly FallbackTarget[] {
  const policy: FallbackPolicy | undefined = snapshot?.policies.find((p) => p.primaryBackend === primaryBackend);
  const raw = policy?.targets.length ? policy.targets : DEFAULT_FALLBACK_TARGETS[primaryBackend];
  return isRemoteSsh ? raw.filter((t) => t.backend === "claude") : raw;
}

/** Computes live remaining cooldown milliseconds for a provider snapshot at `nowMs`. */
export function providerRemainingMs(provider: ProviderQuotaSnapshot, nowMs: number): number {
  if (provider.cooldownUntilMs !== null) {
    return Math.max(0, provider.cooldownUntilMs - nowMs);
  }
  return Math.max(0, provider.backoffRemainingMs);
}

/** Resolves the effective rate-limit recovery state for a thread from live timeline + persisted scheduler jobs. */
export interface ActiveRateLimitView {
  readonly provider: string;
  readonly providerLabel: string;
  readonly resetAtMs: number | null;
  readonly autoResume: boolean;
  readonly attempt: number;
  readonly maxAttempts: number;
  readonly exhausted: boolean;
  readonly message: string | null;
}

export function resolveThreadRateLimit(
  threadKey: string,
  backend: MaviBackend,
  timelineRateLimit: ThreadRateLimitState | null,
  quotas: ProviderQuotasSnapshot | null,
  nowMs: number,
): ActiveRateLimitView | null {
  const job: ResumeJob | undefined = quotas?.jobs.find(
    (j) => j.threadKey === threadKey && (j.status === "scheduled" || j.status === "paused" || j.status === "exhausted"),
  );
  const providerKey = job?.provider ?? timelineRateLimit?.provider ?? backend;
  const providerSnap = quotas?.providers.find((p) => p.provider === providerKey) ?? null;
  const providerCooldownUntil =
    providerSnap && providerRemainingMs(providerSnap, nowMs) > 0 ? providerSnap.cooldownUntilMs : null;

  const resetAtMs = job?.resumeAtMs ?? timelineRateLimit?.resetAtMs ?? providerCooldownUntil;
  const hasTimelineLimit = timelineRateLimit !== null && (resetAtMs === null || resetAtMs > nowMs - 60_000);
  if (!job && !hasTimelineLimit) return null;

  return {
    provider: providerKey,
    providerLabel: providerDisplayName(providerKey),
    resetAtMs,
    autoResume: job ? job.autoResume && !job.paused : true,
    attempt: job?.attempt ?? 0,
    maxAttempts: job?.maxAttempts ?? 5,
    exhausted: job?.status === "exhausted",
    message: job?.lastError ?? timelineRateLimit?.message ?? providerSnap?.lastError ?? null,
  };
}

/**
 * Builds the continuation prompt sent to a fallback provider when switching
 * away from a rate-limited session in the same worktree.
 */
export function buildFallbackHandoffPrompt(opts: {
  readonly fromProvider: string;
  readonly title: string;
  readonly transcript: string;
  readonly draft?: string;
}): string {
  const parts: string[] = [
    `Continuing work on "${opts.title}" in this same worktree after ${providerDisplayName(opts.fromProvider)} hit a usage limit.`,
  ];
  const trimmedTranscript = opts.transcript.trim();
  if (trimmedTranscript) {
    parts.push("Here is the conversation summary and recent tool activity so far:\n\n" + trimmedTranscript);
  }
  const trimmedDraft = opts.draft?.trim();
  if (trimmedDraft) {
    parts.push("Next instruction from the user:\n" + trimmedDraft);
  } else {
    parts.push("Please review the current worktree state and continue completing the task from where the previous agent stopped.");
  }
  return parts.join("\n\n");
}
