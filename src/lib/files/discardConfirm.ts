import { maviStore } from "../mavi/store.svelte";
import type { ConfirmPromptOptions } from "../stores/modalStore";

export type DiscardConfirmOptions = Omit<ConfirmPromptOptions, "mode">;

export interface ActiveMaviAgent {
  title: string;
  working: boolean;
}

/**
 * Returns the active Mavi thread editing `filePath` in `repoPath`, if any.
 *
 * Used across every discard entry point so a developer never discards a file,
 * hunk, or line selection out from under a running agent without warning.
 */
export function activeMaviAgentForPath(
  repoPath: string | null | undefined,
  filePath: string,
): ActiveMaviAgent | null {
  if (!repoPath) return null;
  const edits = maviStore.touchedIn(repoPath);
  const match = edits.find((edit) => edit.path === filePath && edit.working);
  return match ? { title: match.title, working: match.working } : null;
}

/**
 * Builds unified `askConfirm` options for discarding all uncommitted changes in
 * a single file, including the active Mavi thread warning when applicable.
 */
export function discardFileConfirmOptions(
  filePath: string,
  repoPath: string | null | undefined,
  agentOverride?: ActiveMaviAgent | null,
): DiscardConfirmOptions {
  const agent = agentOverride !== undefined ? agentOverride : activeMaviAgentForPath(repoPath, filePath);
  return {
    title: "Discard changes",
    message: agent?.working
      ? `The Mavi thread "${agent.title}" is editing ${filePath} right now. Discard all uncommitted changes to it anyway? This cannot be undone, and the agent may write to it again.`
      : `Discard all uncommitted changes to ${filePath}? This cannot be undone.`,
    confirmLabel: "Discard changes",
    destructive: true,
  };
}

/**
 * Builds unified `askConfirm` options for discarding a single hunk or line
 * selection from a tracked file in the working tree, including the active Mavi
 * thread warning when applicable.
 */
export function discardPatchConfirmOptions(
  filePath: string,
  repoPath: string | null | undefined,
  scopeLabel: string,
): DiscardConfirmOptions {
  const agent = activeMaviAgentForPath(repoPath, filePath);
  return {
    title: "Discard changes",
    message: agent?.working
      ? `The Mavi thread "${agent.title}" is editing ${filePath} right now. Discard ${scopeLabel} in ${filePath} anyway? This cannot be undone, and the agent may write to it again.`
      : `Discard ${scopeLabel} in ${filePath}? This cannot be undone.`,
    confirmLabel: "Discard changes",
    destructive: true,
  };
}
