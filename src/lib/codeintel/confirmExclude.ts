import { askConfirm } from "../stores/modalStore";
import { initializeDevcouncil } from "./client";
import type { InitReport } from "./types";

export interface ExcludeTarget {
  file: string;
  pattern: string;
}

export interface ConfirmExcludeDeps {
  askConfirm: typeof askConfirm;
  initializeDevcouncil: typeof initializeDevcouncil;
}

/**
 * Formats the confirmation message shown before appending the DevMap state
 * directory pattern to `$GIT_COMMON_DIR/info/exclude`.
 */
export function excludeConfirmText(target: ExcludeTarget): string {
  return [
    "Waylode will append this local ignore rule:",
    "",
    `- File: ${target.file}`,
    `- Pattern: ${target.pattern}`,
    "",
    "Tracked .gitignore files are never modified. Nothing is written unless you confirm.",
  ].join("\n");
}

/**
 * Prompts via Waylode's in-app `askConfirm` dialog with the exact
 * `$GIT_COMMON_DIR/info/exclude` path and `/.devmap/` pattern, then invokes
 * `cmd_devcouncil_init` with `applyExclude: true` only on confirmation.
 *
 * Returns `null` when the user cancels (zero filesystem writes).
 */
export async function confirmAndApplyExclude(
  repoPath: string,
  openRepos: string[],
  target: ExcludeTarget,
  deps: ConfirmExcludeDeps = { askConfirm, initializeDevcouncil },
): Promise<InitReport | null> {
  const confirmed = await deps.askConfirm({
    title: "Hide code map state from git status?",
    message: excludeConfirmText(target),
    confirmLabel: "Add exclude rule",
  });
  if (!confirmed) return null;
  return deps.initializeDevcouncil(repoPath, openRepos, true);
}
