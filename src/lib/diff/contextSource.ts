// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { PopoutDiffSelection } from "../windowing/popoutSelection";
import type { AnnotatedDiffLine } from "./wordDiff";

/** The version of a file a diff's new side shows, as `cmd_get_file_content` names it. */
export interface ContextSource {
  /** A commit or branch; null for the working tree or the index. */
  commitId: string | null;
  /** The staged text. Only ever true without a `commitId`. */
  fromIndex: boolean;
}

/**
 * Where the unchanged lines around a hunk come from: the same version as the
 * hunk itself, never a newer one that has drifted from it.
 */
export function contextSourceFor(selection: PopoutDiffSelection | null): ContextSource | null {
  if (!selection) return null;
  switch (selection.kind) {
    case "file":
      return { commitId: null, fromIndex: selection.staged };
    case "commit":
    case "compare":
      return selection.commitId ? { commitId: selection.commitId, fromIndex: false } : null;
    case "range": {
      // The store keeps a range as `from...to` in the file field.
      const path = selection.filePath ?? "";
      const sep = path.indexOf("...");
      const target = sep > 0 ? path.slice(sep + 3) : "";
      return target ? { commitId: target, fromIndex: false } : null;
    }
  }
}

/**
 * `text` as lines that can stand beside the rows of the diff it was read for.
 *
 * A "\r" is part of its line there, and a patch without it is not one git can
 * apply. Text from the working tree is the exception: with `core.autocrlf` git
 * drops the "\r" before it compares, so the rows have none and the index holds
 * none. There it stays only when the diff's own new side shows one.
 */
export function contextLines(
  text: string,
  source: ContextSource,
  rows: readonly AnnotatedDiffLine[],
): string[] {
  const fromDisk = source.commitId === null && !source.fromIndex;
  const keepsCr =
    !fromDisk || rows.some((row) => (row.type === "add" || row.type === "ctx") && row.content.endsWith("\r"));
  const lines = text.split(keepsCr ? "\n" : /\r?\n/);
  if (lines[lines.length - 1] === "") lines.pop();
  return lines;
}
