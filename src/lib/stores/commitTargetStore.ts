import { get, writable } from "svelte/store";
import { shortHash } from "../format";
import { repoStore } from "./repoStore";
import { sidebarNavStore } from "../sidebar/layoutStore";

export type CommitTargetKind = "fixup" | "squash";

export interface CommitTargetState {
  repoPath: string;
  mode: CommitTargetKind;
  oid: string;
  shortOid: string;
  summary: string;
  /** Monotonically incremented so CommitComposer focuses on each handoff. */
  focusNonce: number;
}

function createCommitTargetStore() {
  const { subscribe, set, update } = writable<CommitTargetState | null>(null);
  let nonce = 0;

  return {
    subscribe,
    setTarget(input: {
      repoPath: string;
      mode: CommitTargetKind;
      oid: string;
      summary: string;
      shortOid?: string;
    }) {
      nonce += 1;
      set({
        repoPath: input.repoPath,
        mode: input.mode,
        oid: input.oid,
        shortOid: input.shortOid ?? shortHash(input.oid, 7),
        summary: input.summary,
        focusNonce: nonce,
      });
    },
    clear() {
      set(null);
    },
    clearIfOtherRepo(repoPath: string | null) {
      update((current) => {
        if (!current) return null;
        return repoPath && current.repoPath === repoPath ? current : null;
      });
    },
  };
}

/**
 * Shared fixup/squash target bound to `CommitComposer.svelte`.
 *
 * Set either from history surfaces (`CommitDetails.svelte`, `CommitRow.svelte`)
 * or inline search inside `CommitComposer.svelte`, scoped to the active
 * repository so switching tabs never applies a target to the wrong repo.
 */
export const commitTargetStore = createCommitTargetStore();

/**
 * Binds `oid` as a `--fixup` or `--squash` target for the active repository,
 * switches the sidebar to the Git view so `CommitComposer` is visible, and
 * bumps `focusNonce` so the composer focuses its input.
 */
export function handoffCommitTarget(
  mode: CommitTargetKind,
  oid: string,
  summary: string,
  shortOid?: string,
): boolean {
  const repoPath = get(repoStore).currentPath;
  if (!repoPath || !oid) return false;
  repoStore.setAmending(false);
  sidebarNavStore.setView("git");
  commitTargetStore.setTarget({
    repoPath,
    mode,
    oid,
    summary: summary.trim(),
    shortOid,
  });
  return true;
}
