import { createAsyncGuard, type AsyncGuard } from "../async/guard";
import type { PullRequestDetailCache } from "./prDetailCache";
import type { PullRequestDetail, PullRequestInfo } from "./types";

/** Intent delay before opening the PR hover/focus preview and hydrating detail. */
export const PR_PREVIEW_DELAY_MS = 250;

export interface PrPreviewState {
  repoPath: string | null;
  pr: PullRequestInfo | null;
  detail: PullRequestDetail | null;
  loading: boolean;
  error: string | null;
}

export const EMPTY_PR_PREVIEW_STATE: PrPreviewState = {
  repoPath: null,
  pr: null,
  detail: null,
  loading: false,
  error: null,
};

export interface PrPreviewController {
  /** Schedules a hover/focus preview after the intent delay. */
  schedule(repoPath: string, pr: PullRequestInfo): void;
  /** Dismisses any open preview and cancels pending timers / in-flight reads. */
  dismiss(): void;
  /** Cleans up timers and guards on unmount. */
  dispose(): void;
}

export interface PrPreviewControllerOptions {
  cache: PullRequestDetailCache;
  fetchDetail: (repoPath: string, number: number, updatedAt: string) => Promise<PullRequestDetail>;
  delayMs?: number;
  onChange: (state: PrPreviewState) => void;
}

/**
 * Debounced PR preview controller.
 *
 * - Pointer sweeps faster than `delayMs` (250 ms) cancel pending timers and
 *   trigger zero `cmd_github_pr_view` IPC calls.
 * - At most 1 in-flight preview request is live at any time (`createAsyncGuard`).
 * - Cache hits resolve synchronously without a loading placeholder or IPC call.
 * - Failed detail fetches preserve the already-rendered local `PullRequestInfo`
 *   stats in the popover.
 */
export function createPrPreviewController(
  options: PrPreviewControllerOptions,
): PrPreviewController {
  const delayMs = options.delayMs ?? PR_PREVIEW_DELAY_MS;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let inflight: AsyncGuard | null = null;
  let current: PrPreviewState = EMPTY_PR_PREVIEW_STATE;

  function emit(next: PrPreviewState): void {
    current = next;
    options.onChange(next);
  }

  function clearPendingTimer(): void {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  }

  function dismiss(): void {
    clearPendingTimer();
    inflight?.cancel();
    inflight = null;
    if (current.pr !== null || current.loading || current.error !== null) {
      emit(EMPTY_PR_PREVIEW_STATE);
    }
  }

  function schedule(repoPath: string, pr: PullRequestInfo): void {
    // Already showing this exact PR snapshot: keep it open without restarting.
    if (
      current.repoPath === repoPath &&
      current.pr?.number === pr.number &&
      current.pr?.updated_at === pr.updated_at &&
      timer === null
    ) {
      return;
    }

    clearPendingTimer();
    inflight?.cancel();
    inflight = null;

    // Moving to a different PR or repository closes any previous popover until
    // the intent delay settles on the new row.
    if (current.pr !== null) {
      emit(EMPTY_PR_PREVIEW_STATE);
    }

    timer = setTimeout(() => {
      timer = null;
      const cached = options.cache.get(repoPath, pr.number, pr.updated_at);
      if (cached) {
        emit({
          repoPath,
          pr,
          detail: cached,
          loading: false,
          error: null,
        });
        return;
      }

      const guard = createAsyncGuard();
      inflight = guard;
      emit({
        repoPath,
        pr,
        detail: null,
        loading: true,
        error: null,
      });

      void options.fetchDetail(repoPath, pr.number, pr.updated_at).then(
        (detail) => {
          if (!guard.isLive()) return;
          if (inflight === guard) inflight = null;
          emit({
            repoPath,
            pr,
            detail,
            loading: false,
            error: null,
          });
        },
        () => {
          if (!guard.isLive()) return;
          if (inflight === guard) inflight = null;
          // Preserve local PullRequestInfo stats in the popover on error.
          emit({
            repoPath,
            pr,
            detail: null,
            loading: false,
            error: "Couldn't load description and mergeability.",
          });
        },
      );
    }, delayMs);
  }

  function dispose(): void {
    clearPendingTimer();
    inflight?.cancel();
    inflight = null;
  }

  return { schedule, dismiss, dispose };
}

/**
 * Collapses markdown/whitespace into a compact, single-block excerpt for the
 * hover preview popover.
 */
export function excerptPrBody(body: string, maxChars = 220): string {
  const normalized = body
    .replace(/\r\n/g, "\n")
    .replace(/```[\s\S]*?```/g, " [code] ")
    .replace(/!\[[^\]]*\]\([^)]*\)/g, "")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/^#{1,6}\s+/gm, "")
    .replace(/\s+/g, " ")
    .trim();
  if (!normalized) return "";
  if (normalized.length <= maxChars) return normalized;
  const slice = normalized.slice(0, maxChars).trimEnd();
  const lastSpace = slice.lastIndexOf(" ");
  const cut = lastSpace > maxChars * 0.6 ? slice.slice(0, lastSpace) : slice;
  return `${cut}…`;
}

export interface MergeabilityBadge {
  label: string;
  tone: "ok" | "danger" | "warn" | "neutral";
}

/** Formats GitHub's `mergeable` + `merge_state` into a concise status badge. */
export function formatMergeability(mergeable: string, mergeState: string): MergeabilityBadge {
  const m = mergeable.trim().toUpperCase();
  const s = mergeState.trim().toUpperCase();

  if (m === "CONFLICTING" || s === "DIRTY") {
    return { label: "Conflicts", tone: "danger" };
  }
  if (m === "MERGEABLE" && (s === "CLEAN" || s === "HAS_HOOKS")) {
    return { label: "Mergeable · clean", tone: "ok" };
  }
  if (s === "BLOCKED") {
    return { label: m === "MERGEABLE" ? "Mergeable · blocked" : "Blocked", tone: "warn" };
  }
  if (s === "BEHIND") {
    return { label: "Behind base", tone: "warn" };
  }
  if (s === "UNSTABLE") {
    return { label: "Unstable checks", tone: "warn" };
  }
  if (m === "MERGEABLE") {
    return {
      label: s ? `Mergeable · ${s.toLowerCase()}` : "Mergeable",
      tone: "ok",
    };
  }
  if (m === "UNKNOWN" || (!m && !s)) {
    return { label: "Mergeability checking", tone: "neutral" };
  }
  return {
    label: [m, s].filter(Boolean).map((part) => part.toLowerCase()).join(" · "),
    tone: "neutral",
  };
}

/** Concise check rollup summary string when counts are available. */
export function formatCheckCounts(pr: PullRequestInfo): string | null {
  const total = pr.checks_total ?? 0;
  if (total <= 0) return null;
  const passed = pr.checks_passed ?? 0;
  const failed = pr.checks_failed ?? 0;
  const pending = pr.checks_pending ?? 0;
  const parts: string[] = [`${passed}/${total} passed`];
  if (failed > 0) parts.push(`${failed} failed`);
  if (pending > 0) parts.push(`${pending} pending`);
  return parts.join(" · ");
}
