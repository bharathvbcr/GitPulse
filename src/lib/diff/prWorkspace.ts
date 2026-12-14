/**
 * Pure adapters and helpers for `PullRequestDiffWorkspace.svelte`.
 *
 * Bridges `splitUnifiedPatch` output onto Waylode's existing diff primitives
 * (`FileRail`, `buildSplitRows`, `viewedFilesStore`, and `ImageDiffViewer`).
 */

import type { FileRail, RailEntry } from "./fileRail";
import type { UnifiedDiffLine, UnifiedFileStatus, UnifiedPatchFile } from "./unifiedPatch";
import type { AnnotatedDiffLine } from "./wordDiff";
import { isImagePath } from "./wordDiff";
import { isSvgFile, svgBlobToPreviewResult, type SvgCanvasSurface } from "../files/svgPreview";
import type { PrFileBlobSide, PullRequestCommit } from "../github/types";

export const PR_MAX_LINES_PER_FILE = 400;
export const PR_LINE_CHUNK_SIZE = 400;
export const PR_MAX_RENDERED_LINES_PER_FILE = 2000;

function statusLetter(status: UnifiedFileStatus): string {
  switch (status) {
    case "added":
      return "A";
    case "deleted":
      return "D";
    case "renamed":
      return "R";
    default:
      return "M";
  }
}

/**
 * Adapts `splitUnifiedPatch` files into the `FileRail` shape consumed by
 * `DiffFileRail.svelte` and `stepUnviewedFile`.
 */
export function buildPrFileRail(
  files: readonly UnifiedPatchFile[],
  truncated = false,
  totalCount = 0,
): FileRail {
  const entries: RailEntry[] = files.map((file) => ({
    path: file.path,
    oldPath: file.oldPath ?? undefined,
    statusCode: statusLetter(file.status),
    additions: file.additions,
    deletions: file.deletions,
    isStaged: false,
  }));
  return {
    source: entries.length > 0 ? "commit" : "none",
    entries,
    truncated,
    totalCount: truncated && totalCount > entries.length ? totalCount : 0,
  };
}

/**
 * Viewed-files scope key for a pull request or a single commit within it.
 * Matches Requirement 6: `pr:${repoPath}:${number}:${head_oid}` (or commit OID).
 */
export function prViewedScopeKey(
  repoPath: string,
  number: number,
  headOid: string,
  commitOid: string | null = null,
): string {
  const oid = commitOid?.trim() || headOid.trim();
  return `pr:${repoPath}:${number}:${oid}`;
}

/**
 * Resolves the base commit OID for blob comparisons:
 * - Full PR patch: the PR's `base_oid`.
 * - Selected commit: the previous commit in `commits`, or `prBaseOid` for the
 *   first commit in the PR.
 */
export function resolveCommitBaseOid(
  commits: readonly PullRequestCommit[],
  selectedCommitOid: string | null,
  prBaseOid: string,
): string {
  if (!selectedCommitOid) return prBaseOid;
  const idx = commits.findIndex((commit) => commit.oid === selectedCommitOid);
  if (idx > 0) return commits[idx - 1].oid;
  return prBaseOid;
}

/** True when a PR file should offer visual image/SVG comparison. */
export function isPreviewableImagePath(path: string | null | undefined): boolean {
  return isImagePath(path) || isSvgFile(path);
}

function normalizeWhitespace(text: string): string {
  return text.replace(/\s+/g, "");
}

function collapseWhitespaceHunkLines(lines: readonly UnifiedDiffLine[]): UnifiedDiffLine[] {
  const out: UnifiedDiffLine[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (line.kind === "del" || line.kind === "add") {
      const delStart = i;
      while (i < lines.length && lines[i].kind === "del") i += 1;
      const addStart = i;
      while (i < lines.length && lines[i].kind === "add") i += 1;
      const delCount = addStart - delStart;
      const addCount = i - addStart;
      const paired = Math.min(delCount, addCount);

      const remainingDels: UnifiedDiffLine[] = [];
      const remainingAdds: UnifiedDiffLine[] = [];
      for (let k = 0; k < paired; k += 1) {
        const delLine = lines[delStart + k];
        const addLine = lines[addStart + k];
        if (normalizeWhitespace(delLine.text) === normalizeWhitespace(addLine.text)) {
          if (remainingDels.length > 0 || remainingAdds.length > 0) {
            out.push(...remainingDels, ...remainingAdds);
            remainingDels.length = 0;
            remainingAdds.length = 0;
          }
          out.push({
            kind: "ctx",
            oldLine: delLine.oldLine,
            newLine: addLine.newLine,
            text: addLine.text,
          });
        } else {
          remainingDels.push(delLine);
          remainingAdds.push(addLine);
        }
      }
      for (let k = paired; k < delCount; k += 1) {
        const delLine = lines[delStart + k];
        if (delLine.text.trim().length > 0) remainingDels.push(delLine);
      }
      for (let k = paired; k < addCount; k += 1) {
        const addLine = lines[addStart + k];
        if (addLine.text.trim().length > 0) remainingAdds.push(addLine);
      }
      out.push(...remainingDels, ...remainingAdds);
      continue;
    }
    out.push(line);
    i += 1;
  }
  return out;
}

export interface PrDiffLinesResult {
  lines: AnnotatedDiffLine[];
  totalLines: number;
  shownLines: number;
}

/**
 * Converts a parsed `UnifiedPatchFile` into `AnnotatedDiffLine[]` suitable for
 * both unified rendering and `buildSplitRows`. Respects whitespace filtering
 * and line rendering caps.
 */
export function buildPrDiffLines(
  file: UnifiedPatchFile,
  options: { ignoreWhitespace?: boolean; maxLines?: number } = {},
): PrDiffLinesResult {
  const ignoreWhitespace = options.ignoreWhitespace ?? false;
  const maxLines = Math.max(
    1,
    Math.min(options.maxLines ?? PR_MAX_LINES_PER_FILE, PR_MAX_RENDERED_LINES_PER_FILE),
  );
  const lines: AnnotatedDiffLine[] = [];
  let totalLines = 0;
  let shownLines = 0;

  for (const hunk of file.hunks) {
    const hunkLines = ignoreWhitespace ? collapseWhitespaceHunkLines(hunk.lines) : hunk.lines;
    totalLines += hunkLines.length;
    if (shownLines >= maxLines) continue;

    lines.push({
      type: "hdr",
      content: hunk.header,
    });
    const budget = maxLines - shownLines;
    const slice = hunkLines.slice(0, budget);
    for (const line of slice) {
      lines.push({
        type: line.kind,
        content: line.text,
        oldNo: line.oldLine ?? undefined,
        newNo: line.newLine ?? undefined,
      });
    }
    shownLines += slice.length;
  }

  return { lines, totalLines, shownLines };
}

/**
 * Converts one side of `cmd_github_pr_file_blobs` into an image data URL or
 * error string for `ImageDiffViewer.svelte`.
 */
export function prBlobToPreviewSrc(
  side: PrFileBlobSide | null | undefined,
  filePath: string,
  svgCanvas: SvgCanvasSurface,
): { readonly src: string | null; readonly error: string | null } {
  if (!side) return { src: null, error: null };
  if (side.error) return { src: null, error: side.error };
  if (!side.exists) return { src: null, error: null };
  if (side.oversized) {
    return {
      src: null,
      error: `File is ${formatByteCount(side.byte_size)}, which exceeds the inline preview limit.`,
    };
  }
  if (side.is_svg || side.mime === "image/svg+xml" || isSvgFile(filePath)) {
    if (typeof side.text !== "string") {
      return { src: null, error: "SVG preview content was not returned." };
    }
    const result = svgBlobToPreviewResult(
      {
        text: side.text,
        base64: null,
      },
      svgCanvas,
    );
    return { src: result.dataUrl, error: result.error };
  }
  if (side.base64) {
    return {
      src: `data:${side.mime || "image/png"};base64,${side.base64}`,
      error: null,
    };
  }
  return { src: null, error: null };
}

export function formatByteCount(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
