import type { ResetPreview } from "./types";
import type { ResetMode } from "../repos/storeTypes";
import { plural, shortHash } from "../format";

const MODE_NOTES: Record<ResetMode, string> = {
  soft: "Staged and working-tree changes are kept (git reset --soft).",
  mixed: "Staged changes are unstaged; working-tree edits are kept (git reset --mixed).",
  keep: "Uncommitted changes are kept (git reset --keep); git refuses the reset if one would be overwritten.",
  hard: "All staged and working-tree changes are permanently discarded (git reset --hard).",
};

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
  /** When specified, appends the mode's working-tree/index behavior note. Pass `null` when the dialog renders a mode picker. */
  mode: ResetMode | null = "keep",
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
  if (mode !== null) {
    lines.push("", MODE_NOTES[mode]);
  }
  return {
    title: preview.branch ? "Reset Branch Here" : "Move Detached HEAD Here",
    message: lines.join("\n"),
  };
}
