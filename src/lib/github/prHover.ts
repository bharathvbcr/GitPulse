/**
 * Debounced, cached pull request hover preview controller for GitHubPanel.
 *
 * Enforces a 350 ms dwell delay before invoking `cmd_github_pr_preview` so
 * sweeping the pointer across PR rows does not spawn redundant IPC requests.
 * Shares backend TTL caching and in-flight coalescing with `cmd_github_pr_view`.
 */
import { writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { formatError } from "../ui/formatError";
import type { PullRequestPreview } from "./types";

/** Required dwell delay before fetching a PR hover preview. */
export const PR_HOVER_DELAY_MS = 350;
export const PR_HOVER_CACHE_CAPACITY = 64;

export type PrHoverState =
  | { state: "loading"; repoPath: string; number: number }
  | { state: "ready"; repoPath: string; number: number; preview: PullRequestPreview }
  | { state: "error"; repoPath: string; number: number; error: string };

export interface PrHoverDeps {
  fetchPreview?: (repoPath: string, number: number) => Promise<PullRequestPreview>;
  delayMs?: number;
  capacity?: number;
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface PrHoverController extends Readable<PrHoverState | null> {
  show(repoPath: string, number: number): void;
  hide(): void;
  reset(): void;
}

export function fetchPrPreview(repoPath: string, number: number): Promise<PullRequestPreview> {
  return invoke<PullRequestPreview>("cmd_github_pr_preview", { repoPath, number });
}

export function createPrHover(deps: PrHoverDeps = {}): PrHoverController {
  const fetchPreviewFn = deps.fetchPreview ?? fetchPrPreview;
  const delayMs = deps.delayMs ?? PR_HOVER_DELAY_MS;
  const capacity = Math.max(1, deps.capacity ?? PR_HOVER_CACHE_CAPACITY);
  const setTimer = deps.setTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const clearTimer =
    deps.clearTimer ?? ((handle: unknown) => clearTimeout(handle as ReturnType<typeof setTimeout>));

  const { subscribe, set } = writable<PrHoverState | null>(null);
  const cache = new Map<string, PullRequestPreview>();
  let timer: unknown = null;
  let epoch = 0;
  let current: { repoPath: string; number: number } | null = null;

  const keyOf = (repoPath: string, number: number) => `${repoPath}\u0000${number}`;

  function remember(key: string, preview: PullRequestPreview): void {
    cache.delete(key);
    cache.set(key, preview);
    while (cache.size > capacity) {
      const oldest = cache.keys().next().value;
      if (oldest === undefined) break;
      cache.delete(oldest);
    }
  }

  function cancelTimer(): void {
    if (timer !== null) clearTimer(timer);
    timer = null;
  }

  function isShowing(mine: number, repoPath: string, number: number): boolean {
    return mine === epoch && current?.repoPath === repoPath && current.number === number;
  }

  return {
    subscribe,
    show(repoPath, number) {
      if (!repoPath || !number) return;
      if (current?.repoPath === repoPath && current.number === number) return;
      cancelTimer();
      const mine = ++epoch;
      current = { repoPath, number };
      const key = keyOf(repoPath, number);
      const cached = cache.get(key);
      if (cached) {
        set({ state: "ready", repoPath, number, preview: cached });
        return;
      }
      timer = setTimer(() => {
        timer = null;
        if (!isShowing(mine, repoPath, number)) return;
        set({ state: "loading", repoPath, number });
        fetchPreviewFn(repoPath, number).then(
          (preview) => {
            remember(key, preview);
            if (isShowing(mine, repoPath, number)) {
              set({ state: "ready", repoPath, number, preview });
            }
          },
          (error: unknown) => {
            if (isShowing(mine, repoPath, number)) {
              set({ state: "error", repoPath, number, error: formatError(error) });
            }
          },
        );
      }, delayMs);
    },
    hide() {
      cancelTimer();
      epoch += 1;
      current = null;
      set(null);
    },
    reset() {
      cancelTimer();
      epoch += 1;
      cache.clear();
      current = null;
      set(null);
    },
  };
}
