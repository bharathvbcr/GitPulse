/**
 * Pure TypeScript flat-span diff helpers for virtualized FlashList `<Text>` rendering.
 * Consumes `@waylode/core/diff` (`computeWordDiff` and segment types) directly so mobile
 * and desktop share one intra-line diff engine while rendering 120fps native diffs without WebViews.
 */

import {
  computeWordDiff,
  type DiffChunkKind,
  type DiffSegment,
  type IntraLineDiff,
} from "@waylode/core/diff";
import type { ApprovalTicket, DiffHunkFile, SessionSnapshot } from "../protocol/types";

export { computeWordDiff, type DiffChunkKind, type DiffSegment, type IntraLineDiff };

export interface AnnotatedDiffLine {
  readonly id: string;
  readonly type: "add" | "del" | "ctx" | "hdr" | "meta";
  readonly content: string;
  readonly oldNo?: number;
  readonly newNo?: number;
  readonly segments?: readonly DiffSegment[];
}

const HUNK_HEADER_RE = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/;

const GIT_META_PREFIXES = [
  "diff ",
  "index ",
  "new file mode ",
  "deleted file mode ",
  "old mode ",
  "new mode ",
  "similarity index ",
  "dissimilarity index ",
  "rename from ",
  "rename to ",
  "copy from ",
  "copy to ",
  "Binary files ",
  "GIT binary patch",
  "\\ No newline at end of file",
] as const;

function isGitMetaLine(line: string): boolean {
  if (line.startsWith("+++") || line.startsWith("---")) {
    return true;
  }
  return GIT_META_PREFIXES.some((prefix) => line.startsWith(prefix));
}

export function parseUnifiedDiffToFlatLines(
  filePath: string,
  unifiedDiff: string,
): AnnotatedDiffLine[] {
  const rawLines = unifiedDiff.split(/\r?\n/);
  const parsed: AnnotatedDiffLine[] = [];
  let oldLineNo = 0;
  let newLineNo = 0;

  for (let idx = 0; idx < rawLines.length; idx++) {
    const line = rawLines[idx] ?? "";
    const id = `${filePath}:${idx}`;

    if (line.startsWith("@@")) {
      const match = HUNK_HEADER_RE.exec(line);
      if (match) {
        oldLineNo = Number.parseInt(match[1] ?? "1", 10);
        newLineNo = Number.parseInt(match[2] ?? "1", 10);
      }
      parsed.push({ id, type: "hdr", content: line });
      continue;
    }
    if (isGitMetaLine(line)) {
      parsed.push({ id, type: "meta", content: line });
      continue;
    }
    if (line.startsWith("-")) {
      parsed.push({
        id,
        type: "del",
        content: line.slice(1),
        oldNo: oldLineNo,
      });
      oldLineNo += 1;
      continue;
    }
    if (line.startsWith("+")) {
      parsed.push({
        id,
        type: "add",
        content: line.slice(1),
        newNo: newLineNo,
      });
      newLineNo += 1;
      continue;
    }
    parsed.push({
      id,
      type: "ctx",
      content: line.startsWith(" ") ? line.slice(1) : line,
      oldNo: oldLineNo > 0 ? oldLineNo : undefined,
      newNo: newLineNo > 0 ? newLineNo : undefined,
    });
    if (oldLineNo > 0) oldLineNo += 1;
    if (newLineNo > 0) newLineNo += 1;
  }

  // Pair contiguous del/add runs positionally for intra-line word diff highlights
  let i = 0;
  while (i < parsed.length) {
    if (parsed[i]!.type !== "del") {
      i += 1;
      continue;
    }
    const delStart = i;
    while (i < parsed.length && parsed[i]!.type === "del") {
      i += 1;
    }
    const delEnd = i;
    const addStart = i;
    while (i < parsed.length && parsed[i]!.type === "add") {
      i += 1;
    }
    const addEnd = i;
    const pairCount = Math.min(delEnd - delStart, addEnd - addStart);
    for (let offset = 0; offset < pairCount; offset++) {
      const delLine = parsed[delStart + offset]!;
      const addLine = parsed[addStart + offset]!;
      const intra = computeWordDiff(delLine.content, addLine.content);
      parsed[delStart + offset] = { ...delLine, segments: intra.original_segments };
      parsed[addStart + offset] = { ...addLine, segments: intra.modified_segments };
    }
  }

  return parsed;
}

export interface DiffSummaryStats {
  readonly fileCount: number;
  readonly totalAdditions: number;
  readonly totalDeletions: number;
  readonly previewPaths: readonly string[];
  readonly hiddenFileCount: number;
}

export function summarizeDiffFiles(
  files: readonly { readonly path: string; readonly additions: number; readonly deletions: number }[],
  maxPreviewFiles = 5,
): DiffSummaryStats {
  let totalAdditions = 0;
  let totalDeletions = 0;
  for (const file of files) {
    totalAdditions += file.additions;
    totalDeletions += file.deletions;
  }
  const previewPaths = files.slice(0, maxPreviewFiles).map((file) => file.path);
  return {
    fileCount: files.length,
    totalAdditions,
    totalDeletions,
    previewPaths,
    hiddenFileCount: Math.max(0, files.length - previewPaths.length),
  };
}

const FILE_EDIT_TOOL_RE = /^(edit|multiedit|write|notebookedit|apply_patch|patch|replace_file_content|multi_replace_file_content|write_to_file)$/i;

function parseToolInputObject(toolInput: unknown): Record<string, unknown> | null {
  if (toolInput && typeof toolInput === "object" && !Array.isArray(toolInput)) {
    return toolInput as Record<string, unknown>;
  }
  if (typeof toolInput === "string") {
    try {
      const parsed = JSON.parse(toolInput) as unknown;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        return parsed as Record<string, unknown>;
      }
    } catch {
      return null;
    }
  }
  return null;
}

function splitNonEmptyLines(text: string): string[] {
  if (text.length === 0) return [];
  return text.split(/\r?\n/);
}

function countDiffChanges(unifiedDiff: string): { additions: number; deletions: number } {
  let additions = 0;
  let deletions = 0;
  for (const line of unifiedDiff.split(/\r?\n/)) {
    if (isGitMetaLine(line) || line.startsWith("@@")) continue;
    if (line.startsWith("+")) additions += 1;
    else if (line.startsWith("-")) deletions += 1;
  }
  return { additions, deletions };
}

function buildHunkFromOldNew(oldStr: string, newStr: string): {
  hunk: string;
  additions: number;
  deletions: number;
} {
  const oldLines = splitNonEmptyLines(oldStr);
  const newLines = splitNonEmptyLines(newStr);
  const header = `@@ -1,${oldLines.length} +1,${newLines.length} @@`;
  const lines = [
    header,
    ...oldLines.map((l) => `-${l}`),
    ...newLines.map((l) => `+${l}`),
  ];
  return {
    hunk: lines.join("\n"),
    additions: newLines.length,
    deletions: oldLines.length,
  };
}

/**
 * Extracts `DiffHunkFile[]` for inline diff inspection on the Approval Detail screen.
 * Prefers structured edits inside `ticket.tool_input` (`unified_diff`/`diff`/`patch`,
 * `old_string`/`new_string`, `edits[]`, or `content`) and falls back to `session.diff_files`.
 */
export function extractApprovalDiffFiles(
  ticket: Pick<ApprovalTicket, "tool_name" | "tool_input">,
  session?: Pick<SessionSnapshot, "diff_files">,
): DiffHunkFile[] {
  const input = parseToolInputObject(ticket.tool_input);
  const targetPath =
    (typeof input?.file_path === "string" && input.file_path) ||
    (typeof input?.path === "string" && input.path) ||
    (typeof input?.target_file === "string" && input.target_file) ||
    undefined;

  if (input) {
    const rawDiff =
      (typeof input.unified_diff === "string" && input.unified_diff) ||
      (typeof input.diff === "string" && input.diff) ||
      (typeof input.patch === "string" && input.patch) ||
      undefined;
    if (rawDiff && rawDiff.trim().length > 0) {
      const counts = countDiffChanges(rawDiff);
      return [
        {
          path: targetPath ?? ticket.tool_name,
          additions: counts.additions,
          deletions: counts.deletions,
          unified_diff: rawDiff,
        },
      ];
    }

    if (typeof input.old_string === "string" || typeof input.new_string === "string") {
      const built = buildHunkFromOldNew(
        typeof input.old_string === "string" ? input.old_string : "",
        typeof input.new_string === "string" ? input.new_string : "",
      );
      return [
        {
          path: targetPath ?? ticket.tool_name,
          additions: built.additions,
          deletions: built.deletions,
          unified_diff: built.hunk,
        },
      ];
    }

    if (Array.isArray(input.edits) && input.edits.length > 0) {
      const hunks: string[] = [];
      let additions = 0;
      let deletions = 0;
      for (const edit of input.edits) {
        if (!edit || typeof edit !== "object") continue;
        const rec = edit as Record<string, unknown>;
        if (typeof rec.old_string === "string" || typeof rec.new_string === "string") {
          const built = buildHunkFromOldNew(
            typeof rec.old_string === "string" ? rec.old_string : "",
            typeof rec.new_string === "string" ? rec.new_string : "",
          );
          hunks.push(built.hunk);
          additions += built.additions;
          deletions += built.deletions;
        }
      }
      if (hunks.length > 0) {
        return [
          {
            path: targetPath ?? ticket.tool_name,
            additions,
            deletions,
            unified_diff: hunks.join("\n"),
          },
        ];
      }
    }

    if (targetPath && typeof input.content === "string") {
      const built = buildHunkFromOldNew("", input.content);
      return [
        {
          path: targetPath,
          additions: built.additions,
          deletions: built.deletions,
          unified_diff: built.hunk,
        },
      ];
    }
  }

  const sessionFiles = session?.diff_files;
  if (sessionFiles && sessionFiles.length > 0) {
    if (targetPath) {
      const matched = sessionFiles.filter(
        (f) => f.path === targetPath || targetPath.endsWith(`/${f.path}`) || f.path.endsWith(`/${targetPath}`),
      );
      if (matched.length > 0) {
        return [...matched];
      }
    }
    if (FILE_EDIT_TOOL_RE.test(ticket.tool_name)) {
      return [...sessionFiles];
    }
  }

  return [];
}
