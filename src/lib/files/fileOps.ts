import { plural } from "../format";
import type { CopyOutcome } from "./types";

/** True when `candidate` is `path` itself or lies inside the directory `path`. */
export function isAtOrUnder(candidate: string, path: string): boolean {
  return candidate === path || candidate.startsWith(`${path}/`);
}

/**
 * Where a selection lands after `from` moved to `to`: the same file at its
 * new place, a file inside a moved directory at its new place, or unchanged.
 */
export function remapPath(selected: string, from: string, to: string): string {
  if (!isAtOrUnder(selected, from)) return selected;
  return `${to}${selected.slice(from.length)}`;
}

/**
 * Computes a conflict-safe sibling path for duplicating `path` (file or folder).
 * Examples:
 * - `src/app.ts` -> `src/app copy.ts`, then `src/app copy 2.ts`
 * - `src/components` (dir) -> `src/components copy`, then `src/components copy 2`
 * - `.env` -> `.env copy`, then `.env copy 2`
 */
export function suggestDuplicatePath(
  path: string,
  kind: "file" | "dir",
  existingPaths: ReadonlySet<string>,
): string {
  const clean = path.replace(/\\/g, "/").replace(/\/+$/, "");
  const slash = clean.lastIndexOf("/");
  const dir = slash >= 0 ? clean.slice(0, slash + 1) : "";
  const base = slash >= 0 ? clean.slice(slash + 1) : clean;

  let stem = base;
  let ext = "";
  if (kind === "file") {
    const dot = base.lastIndexOf(".");
    // Keep dotfiles like `.gitignore` or `.env` intact as the stem.
    if (dot > 0) {
      stem = base.slice(0, dot);
      ext = base.slice(dot);
    }
  }

  const collides = (candidate: string): boolean => {
    if (existingPaths.has(candidate)) return true;
    if (kind === "dir") {
      const prefix = `${candidate}/`;
      for (const existing of existingPaths) {
        if (existing.startsWith(prefix)) return true;
      }
    }
    return false;
  };

  const first = `${dir}${stem} copy${ext}`;
  if (!collides(first)) return first;

  for (let n = 2; n <= 999; n += 1) {
    const next = `${dir}${stem} copy ${n}${ext}`;
    if (!collides(next)) return next;
  }
  return `${dir}${stem} copy ${Date.now()}${ext}`;
}

/** Summarizes a completed `cmd_copy_path` outcome for user feedback. */
export function describeCopyOutcome(outcome: CopyOutcome): string {
  const copied = plural(outcome.files_copied, "file");
  if (outcome.skipped_ignored > 0) {
    const skipped = plural(outcome.skipped_ignored, "ignored entry", "ignored entries");
    return `Duplicated ${outcome.from} to ${outcome.to} (${copied} copied, ${skipped} skipped).`;
  }
  return `Duplicated ${outcome.from} to ${outcome.to} (${copied} copied).`;
}

/**
 * The confirmation a file-tree delete shows.
 *
 * `files` is the explorer's listing (tracked plus untracked, never ignored),
 * and `untracked` the set of those git does not track. Untracked files are
 * named as unrecoverable because git holds no copy of them; tracked ones are
 * restorable until the deletion is committed. Ignored files are never in the
 * listing and the backend never deletes them, which the message says.
 */
export function describeDelete(
  path: string,
  kind: "file" | "dir",
  files: readonly string[],
  untracked: ReadonlySet<string>,
): string {
  const inside = files.filter((file) => isAtOrUnder(file, path));
  const lost = inside.filter((file) => untracked.has(file)).length;
  const kept = inside.length - lost;
  const lines = [
    kind === "dir"
      ? `Delete the folder ${path} and the ${plural(inside.length, "file")} it shows here?`
      : `Delete ${path}?`,
  ];
  if (kept > 0) {
    lines.push(
      `Tracked (${plural(kept, "file")}): removed with git rm and staged — restorable from HEAD until you commit. Uncommitted changes to any of them make git refuse the whole delete.`,
    );
  }
  if (lost > 0) {
    lines.push(
      `Untracked (${plural(lost, "file")}): removed with git clean. Git has no copy, so this cannot be undone.`,
    );
  }
  if (kind === "dir") lines.push("Ignored files inside it are left in place.");
  return lines.join("\n\n");
}
