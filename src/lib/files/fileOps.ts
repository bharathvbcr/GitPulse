// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { plural } from "../format";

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
 * The confirmation a file-tree delete shows.
 *
 * `files` is the explorer's listing (tracked plus untracked, never ignored),
 * and `untracked` every path a status read reports as untracked. Untracked
 * files are named as unrecoverable because git holds no copy of them; tracked
 * ones are restorable until the deletion is committed. Ignored files are never
 * in the listing and the backend never deletes them, which the message says.
 *
 * The untracked count comes from `untracked` itself, not from the part of it
 * the listing holds: the backend removes every untracked file it finds under
 * the path, and a listing that is capped, held or older than the status read
 * shows fewer. Those it does not show are counted and said to be unlisted.
 * A listing shown to be behind may also miss tracked files, so the total is
 * then given as a minimum.
 */
export function describeDelete(
  path: string,
  kind: "file" | "dir",
  files: readonly string[],
  untracked: ReadonlySet<string>,
): string {
  const listed = new Set(files);
  const lostPaths = [...untracked].filter((file) => isAtOrUnder(file, path));
  const lost = lostPaths.length;
  const unlisted = lostPaths.filter((file) => !listed.has(file)).length;
  const kept = files.filter((file) => isAtOrUnder(file, path) && !untracked.has(file)).length;
  const lines = [
    kind === "dir"
      ? unlisted > 0
        ? `Delete the folder ${path} and at least ${plural(kept + lost, "file")} in it?`
        : `Delete the folder ${path} and the ${plural(kept + lost, "file")} it shows here?`
      : `Delete ${path}?`,
  ];
  if (kept > 0) {
    lines.push(
      `Tracked (${plural(kept, "file")}): removed with git rm and staged — restorable from HEAD until you commit. Uncommitted changes to any of them make git refuse the whole delete.`,
    );
  }
  if (lost > 0) {
    lines.push(
      `Untracked (${plural(lost, "file")}${unlisted > 0 ? `, ${unlisted} not shown in this list` : ""}): removed with git clean. Git has no copy, so this cannot be undone.`,
    );
  }
  if (kind === "dir") lines.push("Ignored files inside it are left in place.");
  return lines.join("\n\n");
}
