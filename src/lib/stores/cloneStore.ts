import { get, writable } from "svelte/store";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import { reportPanelError } from "../diagnostics/report";
import { isCaseInsensitiveFs } from "../repos/paths";
import { repoStore } from "./repoStore";
import { toastStore } from "./toastStore";

export type CloneJobStatus = "running" | "cancelling" | "completed" | "cancelled" | "failed";

export interface CloneJobOptions {
  branch: string | null;
  depth: number | null;
  recurse_submodules: boolean;
}

export interface CloneProgressEvent {
  id: string;
  phase: string;
  percent: number | null;
}

export interface CloneJob {
  id: string;
  url: string;
  targetDir: string;
  resolvedDestination: string;
  repoName: string;
  status: CloneJobStatus;
  phase: string;
  percent: number | null;
  clonedPath: string | null;
  error: string | null;
  startedAt: number;
  finishedAt: number | null;
}

export interface CloneStoreState {
  jobs: CloneJob[];
  drawerExpanded: boolean;
}

export interface StartCloneRequest {
  url: string;
  targetDir: string;
  options: CloneJobOptions;
}

export type StartCloneResult =
  | { ok: true; job: CloneJob }
  | { ok: false; error: string };

export interface CloneStoreDeps {
  cloneRepo?: (args: {
    url: string;
    targetDir: string;
    options: CloneJobOptions;
    progressId: string;
  }) => Promise<string>;
  cancelClone?: (progressId: string) => Promise<boolean>;
  listenProgress?: (
    handler: (event: { payload: CloneProgressEvent }) => void,
  ) => Promise<UnlistenFn>;
  openRepo?: (path: string) => Promise<unknown>;
  hasOpenRepo?: () => boolean;
  reportError?: (err: unknown) => string;
  toast?: Pick<typeof toastStore, "success" | "info" | "error">;
  caseInsensitive?: boolean;
  now?: () => number;
  makeId?: () => string;
}

/**
 * Mirrors Rust `git_cli::repo_name_from_url` so the drawer displays the same
 * repository name and computes matching destination keys across platforms.
 */
export function repoNameFromUrl(url: string): string {
  let trimmed = url.trim().replace(/[/\\]+$/, "");
  if (trimmed.endsWith(".git")) {
    trimmed = trimmed.slice(0, -4);
  }
  const slashParts = trimmed.split(/[/\\]/);
  const last = slashParts[slashParts.length - 1] ?? "";
  const colonParts = last.split(":");
  const name = colonParts[colonParts.length - 1] ?? "";
  return name.length > 0 ? name : "repo";
}

/**
 * Normalizes a clone destination into a canonical comparison key so concurrent
 * clones targeting the same resolved folder (whether specified as the parent
 * directory or with the repo name appended) are detected before spawning Git.
 */
export function resolveCloneDestinationKey(
  url: string,
  targetDir: string,
  caseInsensitive = isCaseInsensitiveFs(),
): string {
  const repoName = repoNameFromUrl(url);
  const normalizedDir = targetDir.trim().replace(/\\/g, "/").replace(/\/+$/, "");
  const segments = normalizedDir.split("/").filter(Boolean);
  const lastSegment = segments[segments.length - 1] ?? "";
  const sameLeaf = caseInsensitive
    ? lastSegment.toLowerCase() === repoName.toLowerCase()
    : lastSegment === repoName;
  const resolved = sameLeaf
    ? normalizedDir
    : normalizedDir
      ? `${normalizedDir}/${repoName}`
      : repoName;
  return caseInsensitive ? resolved.toLowerCase() : resolved;
}

/** Whether an error returned by `cmd_clone_repo` represents user cancellation. */
export function isCloneCancelledError(err: unknown): boolean {
  const text =
    typeof err === "string"
      ? err
      : err && typeof err === "object" && "message" in err && typeof err.message === "string"
        ? err.message
        : String(err ?? "");
  return /\bclone cancelled\b/i.test(text);
}

const MAX_FINISHED_JOBS = 12;

function isJobActive(job: CloneJob): boolean {
  return job.status === "running" || job.status === "cancelling";
}

/**
 * Owns background clone execution, progress event subscription, cancellation,
 * and completion notifications so clones survive after `CloneModal` closes.
 */
export function createCloneStore(deps: CloneStoreDeps = {}) {
  const cloneRepoFn =
    deps.cloneRepo ?? ((args) => invoke<string>("cmd_clone_repo", args));
  const cancelCloneFn =
    deps.cancelClone ??
    ((progressId) => invoke<boolean>("cmd_cancel_clone", { progressId }));
  const listenProgressFn =
    deps.listenProgress ??
    ((handler) => listen<CloneProgressEvent>("clone-progress", handler));
  const openRepoFn = deps.openRepo ?? ((path) => repoStore.openRepo(path));
  const hasOpenRepoFn =
    deps.hasOpenRepo ?? (() => Boolean(get(repoStore).currentPath));
  const reportErrorFn = deps.reportError ?? ((err) => reportPanelError("clone", err));
  const toast = deps.toast ?? toastStore;
  const caseInsensitive = deps.caseInsensitive ?? isCaseInsensitiveFs();
  const now = deps.now ?? (() => Date.now());
  const makeId =
    deps.makeId ??
    (() => `clone-${now()}-${Math.random().toString(36).slice(2, 10)}`);

  const store = writable<CloneStoreState>({
    jobs: [],
    drawerExpanded: false,
  });

  let unlisten: UnlistenFn | null = null;
  let listenerPromise: Promise<void> | null = null;

  function activeCount(): number {
    return get(store).jobs.filter(isJobActive).length;
  }

  async function ensureProgressListener(): Promise<void> {
    if (unlisten) return;
    if (listenerPromise) return listenerPromise;
    listenerPromise = (async () => {
      try {
        const stop = await listenProgressFn((event) => {
          const { id, phase, percent } = event.payload;
          store.update((state) => ({
            ...state,
            jobs: state.jobs.map((job) =>
              job.id === id && job.status === "running"
                ? { ...job, phase, percent }
                : job,
            ),
          }));
        });
        // If every active job finished while the listener was registering,
        // release it immediately instead of leaking a subscription.
        if (activeCount() === 0) {
          stop();
        } else {
          unlisten = stop;
        }
      } catch {
        // Progress is a courtesy; a clone without it still runs.
        unlisten = null;
      } finally {
        listenerPromise = null;
      }
    })();
    return listenerPromise;
  }

  function releaseListenerIfIdle(): void {
    if (activeCount() === 0 && unlisten) {
      const stop = unlisten;
      unlisten = null;
      stop();
    }
  }

  function trimFinishedJobs(jobs: CloneJob[]): CloneJob[] {
    const active = jobs.filter(isJobActive);
    const finished = jobs.filter((job) => !isJobActive(job));
    if (finished.length <= MAX_FINISHED_JOBS) return jobs;
    const keep = new Set(finished.slice(-MAX_FINISHED_JOBS).map((j) => j.id));
    return jobs.filter((job) => isJobActive(job) || keep.has(job.id));
  }

  function updateJob(id: string, patch: Partial<CloneJob>): void {
    store.update((state) => ({
      ...state,
      jobs: trimFinishedJobs(
        state.jobs.map((job) => (job.id === id ? { ...job, ...patch } : job)),
      ),
    }));
  }

  function startClone(request: StartCloneRequest): StartCloneResult {
    const url = request.url.trim();
    const targetDir = request.targetDir.trim();
    if (!url || !targetDir) {
      return { ok: false, error: "Repository URL and destination directory are required." };
    }

    const resolvedDestination = resolveCloneDestinationKey(
      url,
      targetDir,
      caseInsensitive,
    );
    const duplicate = get(store).jobs.find(
      (job) => isJobActive(job) && job.resolvedDestination === resolvedDestination,
    );
    if (duplicate) {
      return {
        ok: false,
        error: `A clone targeting "${duplicate.repoName}" at this destination is already running.`,
      };
    }

    const id = makeId();
    const repoName = repoNameFromUrl(url);
    const job: CloneJob = {
      id,
      url,
      targetDir,
      resolvedDestination,
      repoName,
      status: "running",
      phase: "Starting clone…",
      percent: null,
      clonedPath: null,
      error: null,
      startedAt: now(),
      finishedAt: null,
    };

    store.update((state) => ({
      ...state,
      jobs: [...state.jobs, job],
    }));

    void runCloneJob(job, request.options);
    return { ok: true, job };
  }

  async function runCloneJob(job: CloneJob, options: CloneJobOptions): Promise<void> {
    await ensureProgressListener();
    try {
      const clonedPath = await cloneRepoFn({
        url: job.url,
        targetDir: job.targetDir,
        options,
        progressId: job.id,
      });

      const current = get(store).jobs.find((entry) => entry.id === job.id);
      if (current?.status === "cancelling") {
        updateJob(job.id, {
          status: "cancelled",
          phase: "Cancelled",
          percent: null,
          error: null,
          finishedAt: now(),
        });
        toast.info(`Cancelled clone of ${job.repoName}`);
        return;
      }

      updateJob(job.id, {
        status: "completed",
        phase: "Completed",
        percent: 100,
        clonedPath,
        error: null,
        finishedAt: now(),
      });

      const hadOpenRepo = hasOpenRepoFn();
      toast.success(`Cloned ${job.repoName}`, {
        label: "Open",
        onClick: async () => {
          await openRepoFn(clonedPath);
        },
      });
      if (!hadOpenRepo) {
        void openRepoFn(clonedPath);
      }
    } catch (err: unknown) {
      const current = get(store).jobs.find((entry) => entry.id === job.id);
      if (current?.status === "cancelling" || isCloneCancelledError(err)) {
        updateJob(job.id, {
          status: "cancelled",
          phase: "Cancelled",
          percent: null,
          error: null,
          finishedAt: now(),
        });
        toast.info(`Cancelled clone of ${job.repoName}`);
      } else {
        const message = reportErrorFn(err);
        updateJob(job.id, {
          status: "failed",
          phase: "Failed",
          error: message,
          finishedAt: now(),
        });
        toast.error(`Clone failed for ${job.repoName}: ${message}`);
      }
    } finally {
      releaseListenerIfIdle();
    }
  }

  async function cancel(id: string): Promise<void> {
    const job = get(store).jobs.find((entry) => entry.id === id);
    if (!job || job.status !== "running") return;
    updateJob(id, {
      status: "cancelling",
      phase: "Cancelling…",
    });
    try {
      await cancelCloneFn(id);
    } catch {
      // Backend may have already finished or exited; final state arrives from cmd_clone_repo.
    }
  }

  async function cancelAll(): Promise<void> {
    const running = get(store).jobs.filter((job) => job.status === "running");
    await Promise.allSettled(running.map((job) => cancel(job.id)));
  }

  function dismiss(id: string): void {
    store.update((state) => {
      const nextJobs = state.jobs.filter((job) => job.id !== id || isJobActive(job));
      return {
        jobs: nextJobs,
        drawerExpanded: nextJobs.length === 0 ? false : state.drawerExpanded,
      };
    });
  }

  function clearFinished(): void {
    store.update((state) => {
      const nextJobs = state.jobs.filter(isJobActive);
      return {
        jobs: nextJobs,
        drawerExpanded: nextJobs.length === 0 ? false : state.drawerExpanded,
      };
    });
  }

  function setDrawerExpanded(expanded: boolean): void {
    store.update((state) => ({ ...state, drawerExpanded: expanded }));
  }

  function toggleDrawer(): void {
    store.update((state) => ({ ...state, drawerExpanded: !state.drawerExpanded }));
  }

  function reset(): void {
    if (unlisten) {
      unlisten();
      unlisten = null;
    }
    listenerPromise = null;
    store.set({ jobs: [], drawerExpanded: false });
  }

  return {
    subscribe: store.subscribe,
    startClone,
    cancel,
    cancelAll,
    dismiss,
    clearFinished,
    setDrawerExpanded,
    toggleDrawer,
    reset,
  };
}

export const cloneStore = createCloneStore();
