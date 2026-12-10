/**
 * Hands a saved workbench task to Mavi's new-thread composer with the task
 * brief, resolved checkout path, and suggested worktree branch prefilled.
 */
import { composeMaviThread } from "../mavi/navigate";
import { slugFromMessage } from "../mavi/worktreeStart";
import { getTaskBrief } from "./client";
import { bounded } from "./taskActions";
import { wrapSavedBriefForAgent } from "./taskCompose";

export interface MaviTaskHandoffInput {
  taskId: string;
  revision: number;
  title: string;
  description?: string;
  acceptanceCriteria?: readonly string[];
  repoPath?: string;
  now?: number;
}

/** Fallback brief when the store's canonical brief cannot be read. */
export function formatFallbackTaskBrief(input: Pick<MaviTaskHandoffInput, "taskId" | "revision" | "title" | "description" | "acceptanceCriteria">): string {
  const lines = [
    `# ${input.title.trim() || "Untitled task"}`,
    `Task: ${input.taskId} (revision ${input.revision})`,
  ];
  const desc = input.description?.trim();
  if (desc) {
    lines.push("", "## Description", desc);
  }
  const criteria = (input.acceptanceCriteria ?? []).map((item) => item.trim()).filter(Boolean);
  if (criteria.length > 0) {
    lines.push("", "## Acceptance criteria", ...criteria.map((item) => `- [ ] ${item}`));
  }
  return lines.join("\n");
}

/** Builds the suggested Mavi worktree branch name for a task title. */
export function suggestedTaskBranch(title: string, now?: number): string {
  return `mavi/${slugFromMessage(title, now)}`;
}

/**
 * Formats the saved task brief (falling back to inline task fields if needed)
 * and opens Mavi's composer with the checkout path and suggested worktree branch.
 */
export async function handoffTaskToMavi(input: MaviTaskHandoffInput): Promise<void> {
  let message = "";
  try {
    const brief = await bounded(getTaskBrief(input.taskId, input.revision));
    message = wrapSavedBriefForAgent(brief.markdown) ?? brief.markdown.trim();
  } catch {
    message = "";
  }
  if (!message) {
    message = formatFallbackTaskBrief(input);
  }
  const repoPath = input.repoPath?.trim() || undefined;
  const branchName = suggestedTaskBranch(input.title, input.now);
  composeMaviThread(message, {
    repoPath,
    newWorktree: true,
    branchName,
  });
}
