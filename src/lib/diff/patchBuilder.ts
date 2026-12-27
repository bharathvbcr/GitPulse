// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { AnnotatedDiffLine } from "./wordDiff";
import { parseHeaderPath, stripSidePrefix } from "./gitPaths";

export type DiffLineType = "Context" | "Addition" | "Deletion";

export interface UnifiedDiffLine {
  line_type: DiffLineType;
  old_line_no?: number;
  new_line_no?: number;
  content: string;
  is_selected: boolean;
  /**
   * Carried from parse time (`AnnotatedDiffLine.noNewline`): the file side
   * this row belongs to lacks a trailing newline, so a patch serializer must
   * emit `\ No newline at end of file` after this line. serde ignores
   * unknown fields, so the extra key is inert until the Rust serializer
   * consumes it.
   */
  no_newline?: boolean;
}

export interface UnifiedDiffHunk {
  old_start: number;
  old_lines: number;
  new_start: number;
  new_lines: number;
  header: string;
  lines: UnifiedDiffLine[];
}

export interface FilePatch {
  old_path: string;
  new_path: string;
  hunks: UnifiedDiffHunk[];
}

const HUNK_HEADER_RE = /^@@\s+-(\d+)(?:,(\d+))?\s+\+(\d+)(?:,(\d+))?\s+@@/;

/**
 * Parses a raw `@@ -X,Y +A,B @@` header string to extract starting numbers and line counts.
 */
export function parseHunkHeaderNumbers(header: string): {
  old_start: number;
  old_lines: number;
  new_start: number;
  new_lines: number;
} {
  const match = HUNK_HEADER_RE.exec(header);
  if (!match) {
    return { old_start: 1, old_lines: 0, new_start: 1, new_lines: 0 };
  }
  return {
    old_start: parseInt(match[1], 10),
    old_lines: match[2] !== undefined ? parseInt(match[2], 10) : 1,
    new_start: parseInt(match[3], 10),
    new_lines: match[4] !== undefined ? parseInt(match[4], 10) : 1,
  };
}

// ---------------------------------------------------------------------------
// Authoritative paths from parsed ---/+++ headers
// ---------------------------------------------------------------------------

interface SourceHeaders {
  /** Raw parsed `--- ` path, or null when absent. */
  oldPath: string | null;
  /** Raw parsed `+++ ` path, or null when absent. */
  newPath: string | null;
}

/**
 * The last ---/+++ pair before the first hunk header is authoritative for
 * where the patch applies. Header rows are hdr-typed by the parser, so ---
 * lines that are really deletion content inside a hunk body never fool this.
 */
function extractSourceHeaders(lines: AnnotatedDiffLine[]): SourceHeaders {
  let oldPath: string | null = null;
  let newPath: string | null = null;
  for (const line of lines) {
    if (line.type === "hdr" && line.content.startsWith("@@")) break;
    if (line.type !== "hdr") continue;
    if (line.content.startsWith("--- ")) oldPath = parseHeaderPath(line.content);
    else if (line.content.startsWith("+++ ")) newPath = parseHeaderPath(line.content);
  }
  return { oldPath, newPath };
}

/**
 * The id of the index entry a file diff was read from, off its `index a..b`
 * line: the old side when staging, the new side when unstaging. The backend
 * refuses the patch when the entry has another id by now. An untracked file's
 * diff has no such line and means "no entry", which git writes as zeros. ""
 * when the diff does not say, which the backend refuses too.
 */
export function shownIndexId(lines: AnnotatedDiffLine[], isStaging: boolean): string {
  for (const line of lines) {
    if (line.type === "hdr" && line.content.startsWith("@@")) break;
    const ids = /^index ([0-9a-f]+)\.\.([0-9a-f]+)(?: |$)/.exec(line.content);
    if (ids) return isStaging ? ids[1] : ids[2];
  }
  return isStaging && extractSourceHeaders(lines).oldPath === "/dev/null" ? "0000000" : "";
}

/**
 * The id of the file content an unstaged diff shows, for discarding part of it.
 * `null` where part of the change can't be discarded: the file is new or
 * deleted (one side has no content), or the diff doesn't say.
 */
export function discardableWorktreeId(lines: AnnotatedDiffLine[]): string | null {
  const id = shownIndexId(lines, false);
  return [shownIndexId(lines, true), id].every((side) => /[1-9a-f]/.test(side)) ? id : null;
}

/**
 * Builds a `FilePatch` targeting specific line indices.
 *
 * Paths come from the diff's own ---/+++ headers when present (falling back
 * to the caller-supplied repo-relative filePath only for header-less input),
 * which keeps staging correct for repos containing a real top-level `a/`
 * directory and for quoted non-ASCII paths.
 */
export function buildFilePatchFromLines(
  lines: AnnotatedDiffLine[],
  filePath: string,
  selectedLineIndices: Set<number>
): FilePatch | null {
  const hunks: UnifiedDiffHunk[] = [];

  let currentHunk: UnifiedDiffHunk | null = null;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];

    if (line.type === "hdr" && line.content.startsWith("@@")) {
      if (currentHunk && currentHunk.lines.length > 0) {
        hunks.push(currentHunk);
      }
      const nums = parseHunkHeaderNumbers(line.content);
      currentHunk = {
        old_start: nums.old_start,
        old_lines: nums.old_lines,
        new_start: nums.new_start,
        new_lines: nums.new_lines,
        header: line.content,
        lines: [],
      };
      continue;
    }

    if (!currentHunk) {
      continue;
    }

    if (line.type === "ctx" || line.type === "add" || line.type === "del") {
      let lineType: DiffLineType = "Context";
      if (line.type === "add") lineType = "Addition";
      else if (line.type === "del") lineType = "Deletion";

      // Strip leading +, -, or space for the backend payload. A trailing
      // "\r" (CRLF files) is content, not a terminator, and survives here
      // verbatim.
      // NOTE: the Rust validator historically rejected "\r" outright; it is
      // being relaxed in parallel to reject only embedded "\n" and NUL —
      // CRLF staging depends on that relaxation.
      const lineContent = line.content.length > 0 ? line.content.slice(1) : "";
      const isSelected = selectedLineIndices.has(i);

      currentHunk.lines.push({
        line_type: lineType,
        old_line_no: line.oldNo,
        new_line_no: line.newNo,
        content: lineContent,
        is_selected: isSelected,
        ...(line.noNewline ? { no_newline: true } : {}),
      });
    }
  }

  if (currentHunk && currentHunk.lines.length > 0) {
    hunks.push(currentHunk);
  }

  const hasAnySelected = hunks.some((h) =>
    h.lines.some(
      (l) => l.is_selected && (l.line_type === "Addition" || l.line_type === "Deletion")
    )
  );

  if (!hasAnySelected) {
    return null;
  }

  const headers = extractSourceHeaders(lines);

  // Whole-file deletion: +++ /dev/null, or every hunk starts the new side at
  // 0,0 with nothing but deletions/context. Emitting "/dev/null" makes the
  // backend write `+++ /dev/null`, which is what actually removes the entry
  // from the index — anything else stages a 0-byte blob instead.
  const deletesFile =
    headers.newPath === "/dev/null" ||
    (hunks.length > 0 &&
      hunks.every((h) => h.new_start === 0 && h.new_lines === 0) &&
      hunks.every((h) => h.lines.every((l) => l.line_type !== "Addition")));

  // Whole-file creation mirrors it: --- /dev/null or -0,0 hunks with only
  // additions/context produce `--- /dev/null`.
  const createsFile =
    headers.oldPath === "/dev/null" ||
    (hunks.length > 0 &&
      hunks.every((h) => h.old_start === 0 && h.old_lines === 0) &&
      hunks.every((h) => h.lines.every((l) => l.line_type !== "Deletion")));

  const oldPath = createsFile
    ? "/dev/null"
    : headers.oldPath !== null
      ? stripSidePrefix(headers.oldPath, "a")
      : filePath;
  const newPath = deletesFile
    ? "/dev/null"
    : headers.newPath !== null
      ? stripSidePrefix(headers.newPath, "b")
      : filePath;

  return {
    old_path: oldPath,
    new_path: newPath,
    hunks,
  };
}

/**
 * Builds a `FilePatch` selecting all addition/deletion lines within a specific hunk.
 */
export function buildFilePatchForHunk(
  lines: AnnotatedDiffLine[],
  filePath: string,
  hunkHeaderIndex: number
): FilePatch | null {
  const selectedIndices = new Set<number>();
  let inTargetHunk = false;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (i === hunkHeaderIndex) {
      inTargetHunk = true;
      continue;
    }
    if (line.type === "hdr" && line.content.startsWith("@@")) {
      if (inTargetHunk) break;
    }
    if (inTargetHunk && (line.type === "add" || line.type === "del")) {
      selectedIndices.add(i);
    }
  }

  return buildFilePatchFromLines(lines, filePath, selectedIndices);
}

/**
 * Serializes a [`FilePatch`] to unified-diff text — the exact wire format
 * `git apply --cached --unidiff-zero --recount -` consumes.
 *
 * This is the byte-level twin of src-tauri/src/diff/patch_builder.rs's
 * `build_selective_patch` (the runtime authority); it exists so contract
 * tests can pin the wire format against real git without booting Tauri.
 * Keep them identical: a divergence here means one of the two is lying.
 */
export function serializeSelectivePatch(filePatch: FilePatch, isStaging: boolean): string {
  const patchBuffer: string[] = [];

  patchBuffer.push(unifiedPathHeader("---", "a", filePatch.old_path));
  patchBuffer.push(unifiedPathHeader("+++", "b", filePatch.new_path));

  /** Lines the hunks written so far add to the text being changed, less those they remove. */
  let shift = 0;

  for (const hunk of filePatch.hunks) {
    const rows: Array<{ sign: string; line: UnifiedDiffLine }> = [];
    let oldCount = 0;
    let newCount = 0;
    const emit = (sign: string, line: UnifiedDiffLine): void => {
      rows.push({ sign, line });
    };

    for (const line of hunk.lines) {
      switch (line.line_type) {
        case "Context":
          emit(" ", line);
          oldCount += 1;
          newCount += 1;
          break;
        case "Addition":
          if (line.is_selected) {
            if (isStaging) {
              emit("+", line);
              newCount += 1;
            } else {
              // Unstaging an addition: deletion in the reverse patch
              emit("-", line);
              oldCount += 1;
            }
          } else if (isStaging) {
            // Skipped addition: stays in the working tree only
          } else {
            emit(" ", line);
            oldCount += 1;
            newCount += 1;
          }
          break;
        case "Deletion":
          if (line.is_selected) {
            if (isStaging) {
              emit("-", line);
              oldCount += 1;
            } else {
              // Unstaging a deletion: restore it
              emit("+", line);
              newCount += 1;
            }
          } else if (isStaging) {
            emit(" ", line);
            oldCount += 1;
            newCount += 1;
          } else {
            // Skipped deletion: leave deleted
          }
          break;
      }
    }

    if (rows.length > 0) {
      // Git looks for a hunk first at its "+" start and takes any copy of its
      // lines it meets. The diff's own "+" start counts every earlier hunk, the
      // unselected ones too, so it would point at the wrong copy of a repeated
      // block. Both starts come from the side this patch is applied to: the
      // diff's old side when staging, its new side when unstaging.
      const start = isStaging ? hunk.old_start : hunk.new_start;
      const linesBefore = oldCount > 0 ? Math.max(0, start - 1) : start;
      const startOf = (before: number, count: number) => (count > 0 ? before + 1 : before);
      patchBuffer.push(
        `@@ -${startOf(linesBefore, oldCount)},${oldCount} +${startOf(linesBefore + shift, newCount)},${newCount} @@\n`,
      );
      shift += newCount - oldCount;
      patchBuffer.push(renderRows(rows));
    }
  }

  return patchBuffer.join("");
}

const NO_NEWLINE_MARKER = "\\ No newline at end of file";

/**
 * Writes one hunk's body rows, placing `\ No newline at end of file` only
 * where the blob it describes actually ends. Twin of the Rust `render_rows`;
 * see its comment for the rules. A row's flag records the newline-ness of the
 * file side it came from, and only the last line of a side can lack one, so a
 * selection that leaves more result lines after a flagged row must not keep
 * the marker there (git would join the two lines).
 */
function renderRows(rows: ReadonlyArray<{ sign: string; line: UnifiedDiffLine }>): string {
  let lastNew = -1;
  for (let i = rows.length - 1; i >= 0; i--) {
    if (rows[i].sign !== "-") {
      lastNew = i;
      break;
    }
  }
  let out = "";
  const push = (sign: string, line: UnifiedDiffLine, marker: boolean): void => {
    out += `${sign}${line.content}\n`;
    if (marker) out += `${NO_NEWLINE_MARKER}\n`;
  };
  rows.forEach(({ sign, line }, i) => {
    const flagged = line.no_newline === true;
    const isLastNew = i === lastNew;
    if (sign === " " && flagged && !isLastNew) {
      push("-", line, true);
      push("+", line, false);
    } else if (sign === "-") {
      push(sign, line, flagged);
    } else {
      push(sign, line, flagged && isLastNew);
    }
  });
  return out;
}

/** `--- a/path` / `+++ b/path`, except `/dev/null` which git expects unprefixed. */
function unifiedPathHeader(marker: string, prefix: string, path: string): string {
  if (path === "/dev/null") {
    return `${marker} /dev/null\n`;
  }
  return `${marker} ${prefix}/${path}\n`;
}
