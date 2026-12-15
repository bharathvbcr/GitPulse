import type { FileViewedState, PullRequestFileViewed } from "./types";

export type ViewedSyncStatus = "idle" | "loading" | "syncing" | "synced" | "error";

export interface ViewedSyncSnapshot {
  states: Record<string, FileViewedState>;
  pendingPaths: Set<string>;
  status: ViewedSyncStatus;
  error: string | null;
}

export interface ViewedSyncMutation {
  path: string;
  viewed: boolean;
}

/** Normalizes any string returned by GitHub GraphQL into a typed `FileViewedState`. */
export function normalizeViewedState(raw: string | null | undefined): FileViewedState {
  if (raw === "VIEWED") return "VIEWED";
  if (raw === "DISMISSED") return "DISMISSED";
  return "UNVIEWED";
}

/** Converts a list of `PullRequestFileViewed` records into a path-indexed map. */
export function buildViewedStateMap(
  files: readonly PullRequestFileViewed[],
): Record<string, FileViewedState> {
  const map: Record<string, FileViewedState> = {};
  for (const file of files) {
    if (!file.path) continue;
    map[file.path] = normalizeViewedState(file.state);
  }
  return map;
}

/**
 * Formats a GitHub GraphQL / network failure into a clear, actionable message
 * without blocking diff reading.
 */
export function formatViewedSyncError(error: unknown, action: "load" | "update"): string {
  const raw =
    error instanceof Error
      ? error.message
      : typeof error === "string"
        ? error
        : typeof error === "object" && error !== null && "message" in error
          ? String((error as { message: unknown }).message)
          : String(error ?? "Unknown error");
  const lower = raw.toLowerCase();
  if (lower.includes("rate_limited") || lower.includes("rate limit") || lower.includes("http 429")) {
    return "GitHub API rate limit reached. Viewed state changes are paused — try again shortly.";
  }
  if (
    lower.includes("forbidden") ||
    lower.includes("http 403") ||
    lower.includes("resource not accessible") ||
    lower.includes("insufficient")
  ) {
    return "GitHub denied updating viewed state (missing permission or token scope).";
  }
  if (
    lower.includes("not logged in") ||
    lower.includes("gh auth login") ||
    lower.includes("http 401") ||
    lower.includes("bad credentials")
  ) {
    return "GitHub CLI is not authenticated. Run `gh auth login` to sync viewed files.";
  }
  if (
    lower.includes("could not resolve host") ||
    lower.includes("network") ||
    lower.includes("dial tcp") ||
    lower.includes("offline") ||
    lower.includes("timed out") ||
    lower.includes("connection refused")
  ) {
    return action === "load"
      ? "Offline or unreachable: could not load GitHub viewed state. Diff remains read-only."
      : "Offline or unreachable: could not sync viewed state to GitHub.";
  }
  const verb = action === "load" ? "load GitHub viewed state" : "update GitHub viewed state";
  return raw ? `Couldn't ${verb}: ${raw}` : `Couldn't ${verb}.`;
}

export interface DebouncedViewedSyncOptions {
  debounceMs?: number;
  mutate: (req: ViewedSyncMutation) => Promise<PullRequestFileViewed>;
  onChange: (snapshot: ViewedSyncSnapshot) => void;
}

/**
 * Coordinates optimistic viewed-state toggles with per-path debouncing,
 * stale-response rejection, and automatic rollback on failure.
 */
export function createDebouncedViewedSync(options: DebouncedViewedSyncOptions) {
  const debounceMs = options.debounceMs ?? 250;
  let confirmed: Record<string, FileViewedState> = {};
  let optimistic: Record<string, FileViewedState> = {};
  let status: ViewedSyncStatus = "idle";
  let error: string | null = null;
  let generation = 0;

  const timers = new Map<string, ReturnType<typeof setTimeout>>();
  const pending = new Set<string>();
  const pathSeq = new Map<string, number>();

  function emit() {
    options.onChange({
      states: { ...optimistic },
      pendingPaths: new Set(pending),
      status,
      error,
    });
  }

  function clearTimers() {
    for (const timer of timers.values()) {
      clearTimeout(timer);
    }
    timers.clear();
  }

  function nextStatusAfterSettle(): ViewedSyncStatus {
    if (pending.size > 0) return "syncing";
    return error ? "error" : "synced";
  }

  return {
    setLoading() {
      status = "loading";
      error = null;
      emit();
    },

    hydrate(files: readonly PullRequestFileViewed[]) {
      clearTimers();
      pending.clear();
      confirmed = buildViewedStateMap(files);
      optimistic = { ...confirmed };
      status = "synced";
      error = null;
      emit();
    },

    setLoadError(err: unknown) {
      status = "error";
      error = formatViewedSyncError(err, "load");
      emit();
    },

    toggle(path: string, viewed: boolean) {
      if (!path) return;
      const targetState: FileViewedState = viewed ? "VIEWED" : "UNVIEWED";
      const prevTimer = timers.get(path);
      if (prevTimer) {
        clearTimeout(prevTimer);
        timers.delete(path);
      }

      const seq = (pathSeq.get(path) ?? 0) + 1;
      pathSeq.set(path, seq);
      const gen = generation;

      optimistic = { ...optimistic, [path]: targetState };
      error = null;
      pending.add(path);
      status = "syncing";
      emit();

      const timer = setTimeout(() => {
        timers.delete(path);
        if (gen !== generation || pathSeq.get(path) !== seq) return;

        // If user toggled back to the already-confirmed server state within the
        // debounce window, skip the unnecessary GraphQL mutation.
        const serverState = confirmed[path] ?? "UNVIEWED";
        if (serverState === targetState) {
          pending.delete(path);
          status = nextStatusAfterSettle();
          emit();
          return;
        }

        void options
          .mutate({ path, viewed })
          .then((result) => {
            if (gen !== generation || pathSeq.get(path) !== seq) return;
            const settled = normalizeViewedState(result.state);
            confirmed = { ...confirmed, [path]: settled };
            optimistic = { ...optimistic, [path]: settled };
            pending.delete(path);
            status = nextStatusAfterSettle();
            emit();
          })
          .catch((err) => {
            if (gen !== generation || pathSeq.get(path) !== seq) return;
            const rollback = confirmed[path] ?? "UNVIEWED";
            optimistic = { ...optimistic, [path]: rollback };
            pending.delete(path);
            error = formatViewedSyncError(err, "update");
            status = pending.size > 0 ? "syncing" : "error";
            emit();
          });
      }, debounceMs);

      timers.set(path, timer);
    },

    reset() {
      generation += 1;
      clearTimers();
      pending.clear();
      pathSeq.clear();
      confirmed = {};
      optimistic = {};
      status = "idle";
      error = null;
      emit();
    },

    dispose() {
      generation += 1;
      clearTimers();
      pending.clear();
      pathSeq.clear();
    },
  };
}
