import { writable } from "svelte/store";
import { repoStore } from "../stores/repoStore";

export interface PendingProposalNavigation {
  repoPath: string;
  proposalRef: string;
  targetBranch?: string | null;
}

/**
 * Carries a conflict proposal ref from WorktreesPanel or PullRequestDetail
 * into ConflictEditor so the Pure-ODB proposal view opens and loads
 * automatically in one click.
 */
export const pendingProposalRef = writable<PendingProposalNavigation | null>(null);

/**
 * Navigates to the Resolve conflicts view and queues `proposalRef` to open
 * automatically in the Pure-ODB proposal resolver.
 */
export function openProposalInConflictEditor(
  repoPath: string,
  proposalRef: string,
  targetBranch?: string | null,
): void {
  pendingProposalRef.set({
    repoPath,
    proposalRef,
    targetBranch: targetBranch ?? null,
  });
  repoStore.setActiveTab("work", "resolve");
}
