import { invoke } from "@tauri-apps/api/core";
import {
  defaultPolicyFor,
  rateLimitQueueStore,
  type ProviderResumePolicy,
  type RateLimitQueueEntry,
  type RateLimitQueueSnapshot,
} from "./rateLimitQueue.svelte";

export interface ProjectedQueueLane {
  entry: RateLimitQueueEntry;
  rank: number;
  effectiveResumeAtMs: number;
  remainingMs: number;
  staggerOffsetSec: number;
  repoLabel: string;
  displayTitle: string;
}

export interface ProviderQueueGroup {
  provider: string;
  displayName: string;
  policy: ProviderResumePolicy;
  nextResetAtMs: number | null;
  nextResetRemainingMs: number;
  lanes: ProjectedQueueLane[];
}

export function providerDisplayName(provider: string): string {
  switch (provider.toLowerCase()) {
    case "claude":
    case "claude-code":
    case "claude_code":
      return "Claude Code";
    case "codex":
      return "Codex";
    default:
      return provider ? provider.charAt(0).toUpperCase() + provider.slice(1) : "Agent";
  }
}

export function repoDisplayLabel(repoPath?: string | null): string {
  if (!repoPath) return "workspace";
  const normalized = repoPath.replace(/\\/g, "/").replace(/\/+$/, "");
  const parts = normalized.split("/").filter(Boolean);
  if (parts.length === 0) return "workspace";
  if (parts.length === 1) return parts[0];
  return `${parts[parts.length - 2]}/${parts[parts.length - 1]}`;
}

const PROVIDER_SORT_ORDER: Record<string, number> = {
  claude: 0,
  codex: 1,
};

export function groupRateLimitEntries(
  snapshot: RateLimitQueueSnapshot,
  nowMs: number,
): ProviderQueueGroup[] {
  const byProvider = new Map<string, RateLimitQueueEntry[]>();
  for (const entry of snapshot.entries) {
    const key = entry.provider.toLowerCase();
    const list = byProvider.get(key) ?? [];
    list.push(entry);
    byProvider.set(key, list);
  }

  const providers = [...byProvider.keys()].sort((a, b) => {
    const rankA = PROVIDER_SORT_ORDER[a] ?? 99;
    const rankB = PROVIDER_SORT_ORDER[b] ?? 99;
    if (rankA !== rankB) return rankA - rankB;
    return a.localeCompare(b);
  });

  return providers.map((provider) => {
    const raw = (byProvider.get(provider) ?? []).slice().sort((a, b) => {
      if (a.priority !== b.priority) return a.priority - b.priority;
      if (a.resume_at_ms !== b.resume_at_ms) return a.resume_at_ms - b.resume_at_ms;
      return a.enqueued_at_ms - b.enqueued_at_ms;
    });
    const policy =
      snapshot.policies.find((p) => p.provider.toLowerCase() === provider) ??
      defaultPolicyFor(provider);
    const nonStaleTimes = raw
      .filter((e) => !e.stale_requires_confirm)
      .map((e) => e.resume_at_ms);
    const nextResetAtMs = nonStaleTimes.length > 0 ? Math.min(...nonStaleTimes) : null;
    const baseMs = nextResetAtMs ?? nowMs;

    const lanes: ProjectedQueueLane[] = raw.map((entry, idx) => {
      const staggerMs = idx * policy.stagger_interval_ms;
      const effectiveResumeAtMs = entry.stale_requires_confirm
        ? entry.resume_at_ms
        : Math.max(entry.resume_at_ms, baseMs + staggerMs);
      return {
        entry,
        rank: idx + 1,
        effectiveResumeAtMs,
        remainingMs: Math.max(0, effectiveResumeAtMs - nowMs),
        staggerOffsetSec: idx > 0 ? Math.round(staggerMs / 1000) : 0,
        repoLabel: repoDisplayLabel(entry.repo_path),
        displayTitle: entry.title?.trim() || `${providerDisplayName(provider)} session`,
      };
    });

    return {
      provider,
      displayName: providerDisplayName(provider),
      policy,
      nextResetAtMs,
      nextResetRemainingMs: nextResetAtMs === null ? 0 : Math.max(0, nextResetAtMs - nowMs),
      lanes,
    };
  });
}

async function runDrawerAction(
  action: () => Promise<RateLimitQueueSnapshot>,
  sessionId?: string,
): Promise<RateLimitQueueSnapshot> {
  if (sessionId) rateLimitQueueStore.busySessionId = sessionId;
  try {
    const snap = await action();
    rateLimitQueueStore.applySnapshot(snap);
    return snap;
  } catch (err) {
    rateLimitQueueStore.error = err instanceof Error ? err.message : String(err);
    throw err;
  } finally {
    if (sessionId) rateLimitQueueStore.busySessionId = null;
  }
}

export function promoteRateLimitLane(sessionId: string): Promise<RateLimitQueueSnapshot> {
  return runDrawerAction(
    () => invoke<RateLimitQueueSnapshot>("cmd_rate_limit_queue_promote", { sessionId }),
    sessionId,
  );
}

export function reorderRateLimitLanes(
  provider: string,
  orderedSessionIds: string[],
): Promise<RateLimitQueueSnapshot> {
  return runDrawerAction(() =>
    invoke<RateLimitQueueSnapshot>("cmd_rate_limit_queue_reorder", {
      provider,
      orderedSessionIds,
    }),
  );
}

export function setRateLimitQueuePaused(paused: boolean): Promise<RateLimitQueueSnapshot> {
  return runDrawerAction(() =>
    invoke<RateLimitQueueSnapshot>("cmd_rate_limit_queue_set_paused", { paused }),
  );
}

export function resumeRateLimitLaneNow(sessionId: string): Promise<RateLimitQueueSnapshot> {
  return runDrawerAction(
    () => invoke<RateLimitQueueSnapshot>("cmd_rate_limit_queue_resume_now", { sessionId }),
    sessionId,
  );
}

export function cancelRateLimitLane(sessionId: string): Promise<RateLimitQueueSnapshot> {
  return runDrawerAction(
    () => invoke<RateLimitQueueSnapshot>("cmd_rate_limit_queue_cancel", { sessionId }),
    sessionId,
  );
}

export function confirmStaleRateLimitLanes(
  confirmResume: boolean,
): Promise<RateLimitQueueSnapshot> {
  return runDrawerAction(() =>
    invoke<RateLimitQueueSnapshot>("cmd_rate_limit_queue_confirm_stale", { confirmResume }),
  );
}

export function updateRateLimitPolicy(
  policy: ProviderResumePolicy,
): Promise<RateLimitQueueSnapshot> {
  return runDrawerAction(() =>
    invoke<RateLimitQueueSnapshot>("cmd_rate_limit_queue_update_policy", {
      provider: policy.provider,
      autoResumeEnabled: policy.auto_resume_enabled,
      maxAttempts: policy.max_attempts,
      staggerIntervalMs: policy.stagger_interval_ms,
    }),
  );
}
