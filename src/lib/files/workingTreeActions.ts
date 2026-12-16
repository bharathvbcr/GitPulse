import { invoke } from "../ipc/invoke";
import { askConfirm } from "../stores/modalStore";
import { reportFailure } from "../stores/mutationOutcome";
import { repoStore } from "../stores/repoStore";
import { toastStore } from "../stores/toastStore";

export interface GitignoreRuleOption {
  kind: "file" | "extension" | "folder";
  label: string;
  pattern: string;
}

/**
 * Builds the `.gitignore` submenu choices for a repository-relative path:
 * exact file path, file extension (when the basename has a real extension),
 * and parent folder (when the file lives inside a subdirectory).
 */
export function gitignoreRulesForPath(filePath: string): GitignoreRuleOption[] {
  const normalized = filePath.replaceAll("\\", "/").replace(/^\/+/, "").replace(/\/+$/, "");
  if (!normalized) return [];

  const options: GitignoreRuleOption[] = [
    {
      kind: "file",
      label: "Ignore file",
      pattern: normalized,
    },
  ];

  const slash = normalized.lastIndexOf("/");
  const dir = slash > 0 ? normalized.slice(0, slash) : "";
  const base = slash >= 0 ? normalized.slice(slash + 1) : normalized;

  // Dotfiles without a secondary extension (like `.env` or `.gitignore`) have
  // no extension rule; `.env.local` or `app.log` do.
  const dot = base.lastIndexOf(".");
  if (dot > 0 && dot < base.length - 1) {
    const ext = base.slice(dot + 1);
    options.push({
      kind: "extension",
      label: `Ignore extension (*.${ext})`,
      pattern: `*.${ext}`,
    });
  }

  if (dir) {
    options.push({
      kind: "folder",
      label: `Ignore folder (${dir}/)`,
      pattern: `${dir}/`,
    });
  }

  return options;
}

export interface DiscardConfirmCopy {
  title: string;
  message: string;
  confirmLabel: string;
}

/**
 * Builds explicit confirmation copy naming the file, stating whether Git will
 * restore or delete it, and warning when undo is unavailable (e.g. > 10 MiB).
 */
export function discardConfirmCopy(
  filePath: string,
  opts: { isUntracked: boolean; undoUnavailable?: boolean },
): DiscardConfirmCopy {
  const undoNote = opts.undoUnavailable
    ? " Undo is unavailable for this file because it exceeds the 10 MiB snapshot limit or is not a regular file."
    : " You can undo this from the toast right after.";

  if (opts.isUntracked) {
    return {
      title: "Delete untracked file",
      message: `Delete untracked file "${filePath}"? Git will delete it from disk.${undoNote}`,
      confirmLabel: "Delete file",
    };
  }

  return {
    title: "Discard changes",
    message: `Discard uncommitted changes to "${filePath}"? Git will restore it to the last staged or committed version.${undoNote}`,
    confirmLabel: "Discard changes",
  };
}

/**
 * Lightweight pre-confirm check for whether a pre-discard undo snapshot will
 * be available. Falls back to `true` if the command is unavailable.
 */
export async function checkDiscardUndoEligible(
  repoPath: string | null | undefined,
  filePath: string,
): Promise<boolean> {
  if (!repoPath) return true;
  try {
    const eligible = await invoke<boolean>("cmd_check_discard_undo", {
      repoPath,
      filePath,
    });
    return eligible !== false;
  } catch {
    return true;
  }
}

/**
 * Confirms whole-file discard/deletion, runs `repoStore.discardChanges`, and
 * presents an Undo toast when the backend captured a snapshot.
 */
export async function confirmAndDiscardFile(
  filePath: string,
  opts: { isUntracked: boolean; repoPath?: string | null },
): Promise<boolean> {
  const target = repoStore.captureTarget();
  const eligible = await checkDiscardUndoEligible(opts.repoPath ?? target?.path, filePath);
  const copy = discardConfirmCopy(filePath, {
    isUntracked: opts.isUntracked,
    undoUnavailable: !eligible,
  });
  const confirmed = await askConfirm(copy);
  if (!confirmed) return false;

  const outcome = await repoStore.discardChanges(filePath, target);
  const failHeading = opts.isUntracked
    ? "Couldn't delete the untracked file"
    : "Couldn't discard the changes";
  if (!reportFailure(outcome, failHeading)) return false;

  const result = outcome.output;
  const actionVerb = (result?.was_untracked ?? opts.isUntracked) ? "Deleted" : "Discarded changes to";
  const token = result?.undo_token ?? null;
  if (token) {
    toastStore.action(`${actionVerb} ${filePath}`, "Undo", async () => {
      const undoOutcome = await repoStore.undoDiscardChanges(token, target);
      if (!reportFailure(undoOutcome, "Couldn't restore the discarded file")) {
        return false;
      }
      toastStore.success(`Restored ${filePath}`);
    });
  } else if (result?.undo_skipped_reason) {
    toastStore.info(`${actionVerb} ${filePath}. ${result.undo_skipped_reason}`);
  } else {
    toastStore.success(`${actionVerb} ${filePath}`);
  }
  return true;
}

/**
 * Appends a deduplicated rule to `.gitignore` and warns if the target file is
 * already tracked by Git (since `.gitignore` does not untrack indexed files).
 */
export async function addFileRuleToGitignore(
  pattern: string,
  opts: { filePath: string; isTracked: boolean },
): Promise<boolean> {
  const target = repoStore.captureTarget();
  const outcome = await repoStore.addToGitignore(pattern, target);
  if (!reportFailure(outcome, "Couldn't update .gitignore")) return false;

  const already = outcome.output?.already_present === true;
  if (opts.isTracked) {
    const prefix = already
      ? `"${pattern}" is already in .gitignore.`
      : `Added "${pattern}" to .gitignore.`;
    toastStore.warning(
      `${prefix} "${opts.filePath}" is still tracked by Git until removed from the index.`,
    );
  } else if (already) {
    toastStore.info(`"${pattern}" is already in .gitignore`);
  } else {
    toastStore.success(`Added "${pattern}" to .gitignore`);
  }
  return true;
}
