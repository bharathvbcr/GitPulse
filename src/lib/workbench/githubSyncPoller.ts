/**
 * Foreground-only adaptive poller for linked GitHub issues.
 *
 * Guarantees:
 * - Runs only while the desktop window is visible (`liveOnScreen()`).
 * - Uses `createAdaptiveTimer` so cadence stretches under host load and pauses
 *   automatically when the window is hidden.
 * - Caps concurrent `gh` CLI calls to at most one active poll per repository.
 * - Applies exponential backoff on GitHub API rate-limit errors.
 */

import { createAdaptiveTimer, type AdaptiveHost } from "../runtime/adaptiveTimer";
import { liveOnScreen } from "./liveLoader";
import type { IssueSyncLink } from "./githubSync";

export const DEFAULT_SYNC_POLL_MS = 60_000;
export const MAX_SYNC_POLL_MS = 300_000;
export const RATE_LIMIT_BASE_BACKOFF_MS = 60_000;
export const RATE_LIMIT_MAX_BACKOFF_MS = 600_000;

const SLUG_RE = /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/;

/**
 * Extract a normalized `owner/repo` slug from a GitHub remote URL, issue URL,
 * repository identity key (`remote:github.com/owner/repo`), or bare slug.
 */
export function parseGitHubRepoSlug(value: string | null | undefined): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  if (!trimmed) return null;

  if (SLUG_RE.test(trimmed)) {
    return trimmed.replace(/\.git$/i, "");
  }

  // `remote:github.com/owner/repo` (workbench identity_key format)
  const identityMatch = /^remote:github\.com\/([^/\s]+)\/([^/\s#?]+)/i.exec(trimmed);
  if (identityMatch) {
    const repo = identityMatch[2].replace(/\.git$/i, "");
    if (SLUG_RE.test(`${identityMatch[1]}/${repo}`)) return `${identityMatch[1]}/${repo}`;
  }

  // SCP-style SSH: `git@github.com:owner/repo.git`
  const sshMatch = /^(?:ssh:\/\/)?(?:[^@\s]+@)?github\.com[:/]([^/\s]+)\/([^/\s#?]+)/i.exec(trimmed);
  if (sshMatch) {
    const repo = sshMatch[2].replace(/\.git$/i, "");
    if (SLUG_RE.test(`${sshMatch[1]}/${repo}`)) return `${sshMatch[1]}/${repo}`;
  }

  // HTTPS URLs (repo URL or issue URL like `https://github.com/owner/repo/issues/42`)
  try {
    const url = new URL(trimmed);
    if (url.hostname.toLowerCase() === "github.com") {
      const parts = url.pathname.split("/").filter(Boolean);
      if (parts.length >= 2) {
        const owner = parts[0];
        const repo = parts[1].replace(/\.git$/i, "");
        if (SLUG_RE.test(`${owner}/${repo}`)) return `${owner}/${repo}`;
      }
    }
  } catch {
    // Not a URL
  }

  return null;
}

/** Detect GitHub API rate-limit or secondary rate-limit errors. */
export function isRateLimitError(cause: unknown): boolean {
  const raw =
    typeof cause === "string"
      ? cause
      : cause && typeof cause === "object"
        ? `${"code" in cause ? String((cause as { code?: unknown }).code ?? "") : ""} ${
            "message" in cause ? String((cause as { message?: unknown }).message ?? "") : String(cause)
          }`
        : String(cause ?? "");
  const lower = raw.toLowerCase();
  return (
    lower.includes("rate limit") ||
    lower.includes("rate_limit") ||
    lower.includes("secondary rate") ||
    lower.includes("api rate limit exceeded") ||
    lower.includes("http 429") ||
    lower.includes("status 429") ||
    lower.includes("retry-after") ||
    (lower.includes("403") && lower.includes("limit"))
  );
}

export interface SyncPollTarget {
  repoPath: string;
  repoSlug?: string | null;
}

export interface PollRepoResult {
  repoPath: string;
  repoSlug: string | null;
  skipped: "hidden" | "in_flight" | "rate_limited" | "no_links" | null;
  polled: number;
  updated: number;
  rateLimited: boolean;
  retryAt: number | null;
  errors: Array<{ linkId: string; issueNumber: number; message: string }>;
}

export interface GitHubSyncPollerDeps {
  getLinksForRepo: (repoSlug: string | null) => readonly IssueSyncLink[];
  pollLink: (link: IssueSyncLink, repoPath: string) => Promise<IssueSyncLink>;
  onLinkUpdated?: (link: IssueSyncLink) => void;
  onPollingStateChange?: (repoKey: string, polling: boolean) => void;
  onRateLimitChange?: (repoKey: string, retryAt: number | null) => void;
  isVisible?: () => boolean;
  now?: () => number;
  intervalMs?: number;
  maxIntervalMs?: number;
  rateLimitBaseMs?: number;
  rateLimitMaxMs?: number;
  host?: AdaptiveHost | null;
}

export interface GitHubSyncPoller {
  start(): void;
  stop(): void;
  isRunning(): boolean;
  setTarget(target: SyncPollTarget | null): void;
  getTarget(): SyncPollTarget | null;
  isRepoPolling(repoKey: string): boolean;
  getRateLimitUntil(repoKey: string): number | null;
  pollRepository(
    repoPath: string,
    repoSlug?: string | null,
    options?: { force?: boolean },
  ): Promise<PollRepoResult>;
  dispose(): void;
}

function normalizeRepoKey(repoPath: string, repoSlug: string | null): string {
  return (repoSlug?.trim().toLowerCase() || repoPath.trim());
}

export function createGitHubSyncPoller(deps: GitHubSyncPollerDeps): GitHubSyncPoller {
  const isVisible = deps.isVisible ?? liveOnScreen;
  const now = deps.now ?? (() => Date.now());
  const intervalMs = deps.intervalMs ?? DEFAULT_SYNC_POLL_MS;
  const maxIntervalMs = deps.maxIntervalMs ?? MAX_SYNC_POLL_MS;
  const rateLimitBaseMs = deps.rateLimitBaseMs ?? RATE_LIMIT_BASE_BACKOFF_MS;
  const rateLimitMaxMs = deps.rateLimitMaxMs ?? RATE_LIMIT_MAX_BACKOFF_MS;

  let target: SyncPollTarget | null = null;
  let stopTimer: (() => void) | null = null;
  let disposed = false;

  const inFlightRepos = new Set<string>();
  const rateLimitBackoff = new Map<string, { failures: number; untilMs: number }>();

  async function pollRepository(
    repoPath: string,
    repoSlugInput: string | null = null,
    options: { force?: boolean } = {},
  ): Promise<PollRepoResult> {
    const trimmedPath = repoPath.trim();
    const repoSlug = parseGitHubRepoSlug(repoSlugInput) ?? (repoSlugInput?.trim() || null);
    const repoKey = normalizeRepoKey(trimmedPath, repoSlug);

    if (!trimmedPath) {
      return {
        repoPath: trimmedPath,
        repoSlug,
        skipped: "no_links",
        polled: 0,
        updated: 0,
        rateLimited: false,
        retryAt: null,
        errors: [],
      };
    }

    if (!options.force && !isVisible()) {
      return {
        repoPath: trimmedPath,
        repoSlug,
        skipped: "hidden",
        polled: 0,
        updated: 0,
        rateLimited: false,
        retryAt: null,
        errors: [],
      };
    }

    // Single-flight cap: at most one active `gh` poll per repository.
    if (inFlightRepos.has(repoKey)) {
      return {
        repoPath: trimmedPath,
        repoSlug,
        skipped: "in_flight",
        polled: 0,
        updated: 0,
        rateLimited: false,
        retryAt: rateLimitBackoff.get(repoKey)?.untilMs ?? null,
        errors: [],
      };
    }

    const existingBackoff = rateLimitBackoff.get(repoKey);
    if (!options.force && existingBackoff && now() < existingBackoff.untilMs) {
      return {
        repoPath: trimmedPath,
        repoSlug,
        skipped: "rate_limited",
        polled: 0,
        updated: 0,
        rateLimited: true,
        retryAt: existingBackoff.untilMs,
        errors: [],
      };
    }

    const links = deps.getLinksForRepo(repoSlug);
    if (links.length === 0) {
      return {
        repoPath: trimmedPath,
        repoSlug,
        skipped: "no_links",
        polled: 0,
        updated: 0,
        rateLimited: false,
        retryAt: null,
        errors: [],
      };
    }

    inFlightRepos.add(repoKey);
    deps.onPollingStateChange?.(repoKey, true);

    let polled = 0;
    let updated = 0;
    let rateLimited = false;
    let retryAt: number | null = null;
    const errors: Array<{ linkId: string; issueNumber: number; message: string }> = [];

    try {
      for (const link of links) {
        if (disposed) break;
        if (!options.force && !isVisible()) break;

        try {
          const next = await deps.pollLink(link, trimmedPath);
          polled += 1;
          if (next.revision !== link.revision || next.pending_proposal !== null) {
            updated += 1;
          }
          deps.onLinkUpdated?.(next);
        } catch (cause) {
          const message = cause instanceof Error ? cause.message : String(cause);
          errors.push({ linkId: link.id, issueNumber: link.issue_number, message });
          if (isRateLimitError(cause)) {
            rateLimited = true;
            const prevFailures = rateLimitBackoff.get(repoKey)?.failures ?? 0;
            const nextFailures = prevFailures + 1;
            const delay = Math.min(rateLimitMaxMs, rateLimitBaseMs * 2 ** (nextFailures - 1));
            retryAt = now() + delay;
            rateLimitBackoff.set(repoKey, { failures: nextFailures, untilMs: retryAt });
            deps.onRateLimitChange?.(repoKey, retryAt);
            break;
          }
        }
      }

      if (!rateLimited && polled > 0 && rateLimitBackoff.has(repoKey)) {
        rateLimitBackoff.delete(repoKey);
        deps.onRateLimitChange?.(repoKey, null);
      }

      return {
        repoPath: trimmedPath,
        repoSlug,
        skipped: null,
        polled,
        updated,
        rateLimited,
        retryAt,
        errors,
      };
    } finally {
      inFlightRepos.delete(repoKey);
      deps.onPollingStateChange?.(repoKey, false);
    }
  }

  function tick() {
    if (disposed || !target) return;
    if (!isVisible()) return;
    void pollRepository(target.repoPath, target.repoSlug ?? null, { force: false });
  }

  function start() {
    if (disposed || stopTimer) return;
    stopTimer =
      deps.host === undefined
        ? createAdaptiveTimer(tick, intervalMs, undefined, { maxMs: maxIntervalMs })
        : createAdaptiveTimer(tick, intervalMs, deps.host, { maxMs: maxIntervalMs });
  }

  function stop() {
    if (!stopTimer) return;
    stopTimer();
    stopTimer = null;
  }

  return {
    start,
    stop,
    isRunning: () => stopTimer !== null && !disposed,
    setTarget(next: SyncPollTarget | null) {
      target = next && next.repoPath.trim() ? { repoPath: next.repoPath.trim(), repoSlug: next.repoSlug ?? null } : null;
    },
    getTarget: () => target,
    isRepoPolling: (repoKey: string) => inFlightRepos.has(repoKey.trim().toLowerCase()) || inFlightRepos.has(repoKey.trim()),
    getRateLimitUntil: (repoKey: string) => {
      const entry = rateLimitBackoff.get(repoKey.trim().toLowerCase()) ?? rateLimitBackoff.get(repoKey.trim());
      if (!entry) return null;
      return entry.untilMs > now() ? entry.untilMs : null;
    },
    pollRepository,
    dispose() {
      disposed = true;
      stop();
      target = null;
    },
  };
}
