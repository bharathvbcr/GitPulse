// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable } from "svelte/store";
import { harnessStore, type PolicyVerdict } from "../stores/harnessStore";
import { describeError } from "../ui/copy/describeFailure";
import { IpcError, readIpcError } from "../ipc/invoke";
import { isSectionOnScreen } from "../views/viewRegistry";
import { clampSession } from "../features/clamp";
import { disabledFeatures } from "../features/featureStore";
import type { ViewTab } from "./persist";
import type { HydrationFacet } from "./hydration";
import { isCaseInsensitiveFs, sameRepo } from "./paths";
import type { MutationOutcome, MutationTarget, RepoSession } from "./storeTypes";

/**
 * Whether History → Diff is what the person sees. The stored session keeps a
 * turned-off view or section (so turning it back on restores it), so it is
 * read through the same clamp the published state goes through.
 */
export function diffPaneShown(
  activeTab: ViewTab,
  viewSections: Readonly<Record<string, string>>,
  disabled: readonly string[],
): boolean {
  const shown = clampSession(activeTab, viewSections, disabled);
  return isSectionOnScreen(shown.activeTab, shown.viewSections, "history", "diff");
}

/** The refusal a mutation returns when its captured target no longer names the repository. */
export const REPOSITORY_CHANGED =
  "The repository changed while this was waiting; nothing was run.";

/**
 * `runMutating` options for a mutation that rewrites the index or worktree
 * bytes and cannot move a ref: stage, unstage, patch staging, discard.
 */
export const WORKTREE_ONLY = {
  facet: "status",
} as const satisfies { facet: HydrationFacet };

/**
 * Mutation kinds that rewrite what the open worktree diff pane shows.
 * After these, the open selection is refetched so the pane stops displaying
 * pre-mutation content.
 */
export const REFETCH_SELECTION_KINDS = new Set([
  "stage",
  "unstage",
  "stage-all",
  "unstage-all",
  "stage-patch",
  "unstage-patch",
  "discard-patch",
  "undo-discard-patch",
  "discard",
  "undo-discard",
  "restore",
  "commit",
]);

/**
 * Files a `Guarded<T>` result's verdict with the harness store, and clears the
 * last verdict for an action that carried none.
 */
export function recordPolicyVerdict(
  result: unknown,
  repoPath: string,
): PolicyVerdict | undefined {
  if (result && typeof result === "object" && "policy" in result) {
    const policy = (result as { policy: PolicyVerdict }).policy;
    if (policy && typeof policy.status === "string") {
      harnessStore.recordVerdict(policy, repoPath);
      return policy;
    }
  }
  harnessStore.recordVerdict(null, repoPath);
  return undefined;
}

export function mutationOutput<T>(result: unknown): T | undefined {
  if (result && typeof result === "object" && "output" in result) {
    return (result as { output: T }).output;
  }
  return result === undefined ? undefined : (result as T);
}

/** The snapshot a `GuardedOp<T>` result can be undone with. */
function mutationOpSeq(result: unknown): number | undefined {
  if (!result || typeof result !== "object" || !("op_seq" in result)) return undefined;
  return typeof result.op_seq === "number" ? result.op_seq : undefined;
}

export interface MutationRunnerDeps {
  activeSession(): RepoSession | undefined;
  sessionById(id: string): RepoSession | undefined;
  activeId(): string | null;
  resolveTarget(target: MutationTarget): RepoSession | null;
  applyToSession(
    id: string,
    generation: number,
    patch: Partial<RepoSession>,
  ): boolean;
  notifyError?(message: string): void;
  refresh(repoPath?: string, facet?: HydrationFacet): Promise<void>;
  selectFileDiff(filePath: string, isStaged: boolean): Promise<void>;
  markEchoSuccess(path: string): void;
  replayDroppedEchoes(path: string, refreshed: boolean): void;
  /**
   * Asks the person to trust `path` (`repoStore.trustRepo`): resolves to the
   * trusted path, or null when they declined. Absent means a refusal is never
   * turned into a question, which is for tests of the runner itself.
   */
  requestTrust?(path: string): Promise<string | null>;
}

/** What a refused mutation says when the person would not trust the repository: nothing ran. */
export const MUTATION_NOT_TRUSTED =
  "This repository is not trusted for that, so nothing was run. Git and Waylode's read tools work here; changing it needs your approval.";

/**
 * Owns per-repository mutation queuing, active mutation tracking for the quit
 * guard and watch echo rule, policy verdict recording, and post-mutation
 * snapshot/diff refresh.
 */
export function createMutationRunner(deps: MutationRunnerDeps) {
  const mutationActivity = writable<Record<string, string[]>>({});
  const mutations = new Map<number, { path: string; kind: string }>();
  let mutationSequence = 0;

  function beginMutation(path: string, kind: string): () => void {
    const token = ++mutationSequence;
    const publishActivity = () => {
      const activity: Record<string, string[]> = {};
      for (const entry of mutations.values()) {
        (activity[entry.path] ??= []).push(entry.kind);
      }
      mutationActivity.set(activity);
    };
    mutations.set(token, { path, kind });
    publishActivity();
    return () => {
      mutations.delete(token);
      publishActivity();
    };
  }

  function holdsPath(path: string): boolean {
    for (const entry of mutations.values()) {
      if (entry.path === path) return true;
    }
    return false;
  }

  /**
   * Runs `action`, and when the backend refused it because the repository is
   * not trusted (kind `repository_trust_required`, never its text) asks the
   * person to trust it and runs the action once more. A repository that opened
   * as inert reads fine and refuses the writes that run its code (stage, stash,
   * commit); the refusal names the app the person is already in, so the way
   * forward has to be the prompt itself. A decline keeps the refusal's kind and
   * says that nothing ran; it does not mark the tab as blocked, because the
   * tab's reads still work.
   */
  async function runWithTrust(path: string, action: (path: string) => Promise<unknown>): Promise<unknown> {
    try {
      return await action(path);
    } catch (first: unknown) {
      const refusal = readIpcError(first);
      if (refusal?.kind !== "repository_trust_required" || !deps.requestTrust) throw first;
      const named = refusal.detail && typeof refusal.detail === "object" ? (refusal.detail as { path?: unknown }).path : undefined;
      // The refusal's path is asked about only when it belongs to the acting
      // tab (the tab's own checkout or a folder inside it); a refusal about
      // another repository never raises a prompt for it from this tab's action.
      const options = { caseInsensitive: isCaseInsensitiveFs() };
      const belongs = typeof named === "string" && named !== "" && (sameRepo(named, path, options) || named.startsWith(`${path.replace(/[\\/]+$/, "")}/`));
      const trusted = await deps.requestTrust(belongs ? (named as string) : path);
      if (trusted === null) throw new IpcError("repository_trust_required", MUTATION_NOT_TRUSTED, refusal.detail);
      return await action(path);
    }
  }

  const pathQueues = new Map<string, Promise<void>>();
  function enterPathQueue(path: string): Promise<() => void> {
    const previous = pathQueues.get(path) ?? Promise.resolve();
    let release!: () => void;
    const mine = new Promise<void>((resolve) => {
      release = resolve;
    });
    const tail = previous.then(() => mine);
    pathQueues.set(path, tail);
    void tail.then(() => {
      if (pathQueues.get(path) === tail) pathQueues.delete(path);
    });
    return previous.then(() => release);
  }

  async function runMutating<T = unknown>(
    kind: string,
    label: string,
    action: (path: string) => Promise<unknown>,
    opts: {
      skipRefresh?: boolean;
      facet?: HydrationFacet;
      session?: RepoSession;
      target?: MutationTarget | null;
      /**
       * Run against this checkout instead of a tab's: a panel showing another
       * worktree (the explorer's `repoPath` override) names the path it is
       * showing, which may have no session at all. Nothing is refreshed and no
       * error is filed on a session; the caller reports the outcome.
       */
      repoPath?: string | null;
      trackActivity?: boolean;
      expected?: (err: unknown) => boolean;
    } = {},
  ): Promise<MutationOutcome<T>> {
    const explicitPath = opts.repoPath?.trim() ? opts.repoPath : null;
    let session: RepoSession | undefined;
    if (explicitPath) {
      // No session stands behind an explicit checkout.
    } else if (opts.target !== undefined) {
      session = (opts.target && deps.resolveTarget(opts.target)) || undefined;
      if (!session) {
        return {
          ok: false,
          error: REPOSITORY_CHANGED,
          refused: true,
          surfaced: false,
        };
      }
    } else {
      session = opts.session ?? deps.activeSession();
      if (!session) return { ok: false, error: "No repository is open." };
    }
    const path = explicitPath ?? session!.path;
    const generation = session?.generation ?? 0;
    const finishActivity =
      opts.trackActivity === false ? () => {} : beginMutation(path, kind);
    const release = await enterPathQueue(path);
    let succeeded = false;
    let refreshed = false;
    try {
      const stillNamed = !session
        ? true
        : opts.target !== undefined
          ? opts.target !== null && deps.resolveTarget(opts.target) !== null
          : deps.sessionById(session.id) !== undefined;
      if (!stillNamed) {
        return {
          ok: false,
          error: REPOSITORY_CHANGED,
          refused: true,
          surfaced: false,
        };
      }
      const result = await runWithTrust(path, action);
      succeeded = true;
      const policy = recordPolicyVerdict(result, path);
      harnessStore.recordAction({
        repoPath: path,
        kind,
        label,
        ok: true,
        verdict: policy ?? null,
      });
      const still = session ? deps.sessionById(session.id) : undefined;
      if (session && still && still.generation === generation && !opts.skipRefresh) {
        const operationLive =
          still.operation.operation !== null || still.operation.probeFailed;
        const refreshFacet: HydrationFacet =
          opts.facet && still.hasHydrated && !operationLive ? opts.facet : "all";
        await deps.refresh(path, refreshFacet);
        refreshed = true;
        if (
          deps.activeId() === session.id &&
          REFETCH_SELECTION_KINDS.has(kind) &&
          still.selectionKind === "file" &&
          still.selectedFilePath &&
          !still.selectedCommitId &&
          diffPaneShown(still.activeTab, still.viewSections, disabledFeatures())
        ) {
          void deps.selectFileDiff(still.selectedFilePath, still.selectedIsStaged);
        }
      }
      const output = mutationOutput<T>(result);
      const opSeq = mutationOpSeq(result);
      return {
        ok: true,
        policy,
        ...(output === undefined ? {} : { output }),
        ...(opSeq === undefined ? {} : { opSeq }),
      };
    } catch (err: unknown) {
      const error = describeError(err, "repo");
      harnessStore.recordAction({ repoPath: path, kind, label, ok: false });
      if (opts.expected?.(err)) {
        return { ok: false, error, cause: err, surfaced: false };
      }
      if (!session) return { ok: false, error, cause: err, surfaced: false };
      const live = deps.sessionById(session.id);
      const surfaced =
        deps.activeId() === session.id && live?.generation === generation;
      if (surfaced) {
        deps.notifyError?.(error);
      }
      return {
        ok: false,
        error,
        cause: err,
        surfaced,
      };
    } finally {
      release();
      try {
        // An explicit checkout was not refreshed here, so its watcher's
        // events are the only refresh a tab on it gets: do not mute them.
        if (succeeded && session) deps.markEchoSuccess(path);
        finishActivity();
      } finally {
        deps.replayDroppedEchoes(path, refreshed);
      }
    }
  }

  return {
    mutationActivity: { subscribe: mutationActivity.subscribe },
    beginMutation,
    holdsPath,
    enterPathQueue,
    runMutating,
  };
}
