// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What to offer before anything is typed: the commands the repository's own
 * state calls for, each with the fact that called for it.
 */
import { hasUnstagedChanges } from "../files/fileStatus";
import type { RepoState } from "../stores/repoStore";
import { activeSelection } from "../terminal/activeSelection";
import type { PaletteItem } from "./model";

export const MAX_SUGGESTIONS = 5;

const counted = (count: number, one: string, many = `${one}s`) => `${count.toLocaleString("en-US")} ${count === 1 ? one : many}`;

type Situation = Pick<RepoState, "statuses" | "conflictedCount" | "stagedCount" | "operation" | "branches" | "currentBranch" | "defaultBranch" | "selectedFilePath" | "currentPath">;

/** The backend answers with the first branch when nothing names a default; that is a guess, and not worth suggesting. */
function knownDefault({ defaultBranch, branches }: Situation): boolean {
  return ["main", "master", "trunk", "develop"].includes(defaultBranch ?? "")
    || branches.some((branch) => branch.is_remote && branch.name.slice(branch.name.indexOf("/") + 1) === defaultBranch);
}

/** Command ids in the order they matter now, with why. */
export function suggestedCommands(state: Situation, selection = activeSelection()): Array<{ id: string; reason: string }> {
  if (!state.currentPath) {
    return [
      { id: "open_repo", reason: "No repository is open" },
      { id: "clone_repo", reason: "No repository is open" },
    ];
  }
  const found: Array<{ id: string; reason: string }> = [];
  const suggest = (id: string, reason: string) => found.push({ id, reason });
  if (state.conflictedCount > 0) suggest("work:conflicts", `${counted(state.conflictedCount, "conflicted file")} to resolve`);
  else if (state.operation.operation) suggest("work:conflicts", "A Git operation is waiting to be finished");
  if (selection) suggest("agent-send-selection", `Lines ${selection.startLine}–${selection.endLine} are selected in ${selection.path}`);
  if (state.statuses.length > 0) {
    suggest("quick_commit", counted(state.statuses.length, "uncommitted file"));
    const unstaged = state.statuses.filter(hasUnstagedChanges).length;
    if (unstaged > 0) suggest("stage_all", `${counted(unstaged, "file")} not fully staged`);
  }
  const branch = state.branches.find((entry) => entry.is_current && !entry.is_remote);
  const [ahead, behind] = [branch?.ahead_count ?? 0, branch?.behind_count ?? 0];
  // Git refuses both a plain pull and a push once the two have diverged.
  if (ahead > 0 && behind > 0) suggest("pull-rebase", `${counted(ahead, "commit")} ahead, ${behind.toLocaleString("en-US")} behind`);
  else if (behind > 0) suggest("pull", `${counted(behind, "commit")} behind`);
  else if (ahead > 0) suggest("push", `${counted(ahead, "commit")} ahead`);
  if (!state.currentBranch) suggest("new_branch", "HEAD is not on a branch");
  if (state.selectedFilePath) suggest("file-open-in-editor", `Open now: ${state.selectedFilePath}`);
  if (state.currentBranch && state.currentBranch !== state.defaultBranch && knownDefault(state)) suggest("checkout_default", `On ${state.currentBranch}`);
  return found;
}

/** The runnable rows behind those ids, reworded to say why each is offered. */
export function suggestionRows(commands: readonly PaletteItem[], state: Situation): PaletteItem[] {
  const byId = new Map(commands.map((command) => [command.id, command]));
  return suggestedCommands(state)
    .flatMap(({ id, reason }) => {
      const command = byId.get(id);
      return command && !command.disabledReason ? [{ ...command, description: reason }] : [];
    })
    .slice(0, MAX_SUGGESTIONS);
}
