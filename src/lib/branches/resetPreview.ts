import type { ResetPreview } from "./types";
import type { ResetMode } from "../repos/storeTypes";
import { plural, shortHash } from "../format";

function describeDirtyImpact(
  mode: ResetMode,
  staged: number,
  unstaged: number,
): string {
  const dirtyParts: string[] = [];
  if (staged > 0) dirtyParts.push(`${plural(staged, "staged file")}`);
  if (unstaged > 0) dirtyParts.push(`${plural(unstaged, "unstaged file")}`);
  const dirtySummary = dirtyParts.join(" and ");

  switch (mode) {
    case "soft":
      return dirtySummary
        ? `Staged and working-tree changes (${dirtySummary}) are kept intact (git reset --soft).`
        : "Staged and working-tree changes are kept intact (git reset --soft).";
    case "mixed":
      if (staged > 0 && unstaged > 0) {
        return `${plural(staged, "staged file")} will be unstaged; ${plural(unstaged, "unstaged file")} remain in the working tree (git reset --mixed).`;
      }
      if (staged > 0) {
        return `${plural(staged, "staged file")} will be unstaged while keeping working-tree edits (git reset --mixed).`;
      }
      return dirtySummary
        ? `Working-tree changes (${dirtySummary}) are kept and index is reset (git reset --mixed).`
        : "Index is reset while keeping working-tree changes (git reset --mixed).";
    case "hard":
      return dirtySummary
        ? `Warning: ${dirtySummary} will be permanently discarded (git reset --hard).`
        : "Index and working tree will be reset to match the target commit (git reset --hard).";
    case "keep":
    default:
      return dirtySummary
        ? `Uncommitted changes (${dirtySummary}) are kept (git reset --keep); git refuses the reset if one would be overwritten.`
        : "Uncommitted changes are kept (git reset --keep); git refuses the reset if one would be overwritten.";
  }
}

/**
 * The confirmation a reset to a commit shows, built from what the backend read.
 *
 * Every commit leaving the branch is named up to the preview's cap, and the
 * remainder is counted rather than dropped, so a capped list never reads as
 * the whole of what moves. The commits no other ref reaches are called out
 * separately: those are the ones that only the reflog will still hold.
 */
export function describeResetPreview(
  preview: ResetPreview,
  /** What the commit is called where it was picked (a reflog selector); optional. */
  selector?: string,
  /** Reset mode being confirmed; defaults to `"keep"`. */
  mode: ResetMode = "keep",
): { title: string; message: string } {
  const subject = preview.branch ? `branch "${preview.branch}"` : "detached HEAD";
  const lines = [
    `Move ${subject} from ${shortHash(preview.head)} to ${shortHash(preview.target)}${selector ? ` (${selector})` : ""}.`,
  ];
  if (preview.leaving_total === 0) {
    lines.push("No commits leave the branch.");
  } else {
    lines.push("", `${plural(preview.leaving_total, "commit")} would leave the branch:`);
    for (const commit of preview.leaving) {
      lines.push(`  ${shortHash(commit.commit_id)} ${commit.summary}`);
    }
    const unlisted = preview.leaving_total - preview.leaving.length;
    if (unlisted > 0) lines.push(`  …and ${unlisted} more`);
    lines.push(
      "",
      preview.unreachable_total > 0
        ? `${preview.unreachable_total} of them ${preview.unreachable_total === 1 ? "is" : "are"} on no other branch, tag or remote; afterwards only the reflog will hold ${preview.unreachable_total === 1 ? "it" : "them"}.`
        : "Every one of them is still reachable from another branch, tag or remote.",
    );
  }
  if (preview.gaining_total > 0) {
    lines.push("", `The branch would gain ${plural(preview.gaining_total, "commit")} it does not have now.`);
  }
  if (!preview.branch) {
    lines.push("", "HEAD is detached, so no branch moves — only HEAD.");
  }
  const staged = preview.dirty_staged_count ?? 0;
  const unstaged = preview.dirty_unstaged_count ?? 0;
  lines.push("", describeDirtyImpact(mode, staged, unstaged));

  const modeLabel = mode === "keep" ? "" : ` (${mode})`;
  return {
    title: preview.branch
      ? `Reset Branch Here${modeLabel}`
      : `Move Detached HEAD Here${modeLabel}`,
    message: lines.join("\n"),
  };
}
