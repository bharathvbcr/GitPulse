// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Clearing the stash list and bringing it back, as the panel shows it. The
 * backend saves the whole list under a ref before it clears anything
 * (`engine/stash_clear.rs`).
 */

import { formatAbsoluteDate } from "../ui/timestampStyle";

/** Where the backups are. Nothing removes one by itself. */
export const STASH_BACKUPS = "refs/gitpulse/stash-backup/";

/** Mirrors `engine::stash_clear::StashBackup`. */
export interface StashBackup {
  reference: string;
  taken_at: number;
  count: number;
  /** How many of its stashes are not on the list now. */
  missing: number;
  problem: string | null;
}

/** Mirrors `engine::stash_clear::StashBackups`. */
export interface StashBackups {
  backups: StashBackup[];
  truncated: boolean;
}

/** Mirrors `engine::stash_clear::StashesCleared`. */
export interface StashesCleared {
  count: number;
  backup: string;
}

/** Mirrors `engine::stash_clear::StashesBroughtBack`. */
export interface StashesBroughtBack {
  count: number;
}

const stashes = (count: number) => (count === 1 ? "1 stash" : `${count} stashes`);

/** What a person has to agree to before the list is cleared. */
export function clearQuestion(count: number): string {
  return `This removes ${count === 1 ? "the only stash" : `all ${count} stashes`} from the list. The list belongs to the repository, so it also holds the stashes made in its other worktrees and by other programs.\n\nWaylode first saves all of them in this repository, under ${STASH_BACKUPS}, and you can bring them back here. A backup stays until you remove it, and with it any password that was in a stash. The line that removes it is shown beside it. "git push --mirror" sends the backups to the remote as well, with every file in them.`;
}

export function clearedNotice(done: StashesCleared): string {
  return `${stashes(done.count)} cleared. The backup is ${done.backup}`;
}

export function broughtBackNotice(done: StashesBroughtBack): string {
  return `${stashes(done.count)} put back on the list`;
}

export function backupTitle(backup: StashBackup): string {
  const when = formatAbsoluteDate(backup.taken_at);
  if (backup.problem !== null) return `Backup of ${when} can't be read`;
  let part = "";
  if (backup.missing === 0) part = " Nothing in it is missing from the list.";
  else if (backup.missing < backup.count) part = ` ${backup.missing} of them ${backup.missing === 1 ? "is" : "are"} not on the list.`;
  return `${stashes(backup.count)}, saved on ${when}.${part}`;
}

/** What to know about the backups, above them. */
export const BACKUPS_STAY =
  "A backup stays until you remove it, and with it any password that was in a stash. To remove one, run the line below it in this repository. Git deletes the contents later, when it cleans up, so change such a password.";

/**
 * Removes one backup, and only that ref. The backend lists no name that holds
 * more than digits, the letters a to f and "-".
 */
export function removalLine(backup: StashBackup): string {
  return `git update-ref --no-deref -d ${backup.reference}`;
}
