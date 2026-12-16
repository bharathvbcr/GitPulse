/**
 * Declarative descriptors for the commit graph row context menu.
 *
 * Kept as pure data so menu structure and action coverage can be verified
 * directly without mounting the full virtualized commit graph.
 */

export type CommitActionId =
  | "copy-sha"
  | "copy-message"
  | "create-branch"
  | "create-tag"
  | "reset-keep"
  | "checkout-detached"
  | "cherry-pick"
  | "revert"
  | "filter-author";

export interface CommitMenuItem {
  id: CommitActionId;
  label: string;
  section: "copy" | "mutate" | "filter";
}

export const ITEMS: readonly CommitMenuItem[] = [
  { id: "copy-sha", label: "Copy full SHA", section: "copy" },
  { id: "copy-message", label: "Copy message", section: "copy" },
  { id: "create-branch", label: "Create branch here…", section: "mutate" },
  { id: "create-tag", label: "Create tag here…", section: "mutate" },
  { id: "reset-keep", label: "Reset Branch Here (keep changes)…", section: "mutate" },
  { id: "checkout-detached", label: "Check out commit", section: "mutate" },
  { id: "cherry-pick", label: "Cherry-pick onto current branch", section: "mutate" },
  { id: "revert", label: "Revert this commit", section: "mutate" },
  { id: "filter-author", label: "Filter by this author", section: "filter" },
];

/** Returns the ordered commit context-menu actions available for a commit row. */
export function commitActions(): readonly CommitMenuItem[] {
  return ITEMS;
}
