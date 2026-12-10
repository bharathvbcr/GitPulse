/**
 * Pure hunk context-expansion logic shared by `DiffViewer.svelte` and
 * `EmbeddedDiffViewer.svelte`.
 */
import type { AnnotatedDiffLine } from "./wordDiff";
import { gitHeaderSides, parseHeaderPath, stripSidePrefix } from "./gitPaths";
import { parseHunkHeaderNumbers } from "./patchBuilder";

export const CONTEXT_EXPAND_STEP = 20;

export interface HunkExpansionMeta {
  key: string;
  filePath: string;
  canExpandAbove: number;
  canExpandBelow: boolean;
  canExpandBelowCount: number | null;
}

/**
 * Splices requested extra context lines from `fileLinesByPath` around `@@`
 * hunks and computes per-hunk expansion bounds without mutating `baseLines`.
 */
export function expandDiffLinesWithContext(
  baseLines: readonly AnnotatedDiffLine[],
  fallbackFilePath: string | null,
  fileLinesByPath: ReadonlyMap<string, readonly string[]>,
  expandedAbove: ReadonlyMap<string, number>,
  expandedBelow: ReadonlyMap<string, number>,
): {
  lines: AnnotatedDiffLine[];
  hunkMetaByHeaderLine: Map<AnnotatedDiffLine, HunkExpansionMeta>;
} {
  const hunkMetaByHeaderLine = new Map<AnnotatedDiffLine, HunkExpansionMeta>();
  const hasExpansions = expandedAbove.size > 0 || expandedBelow.size > 0;
  const out: AnnotatedDiffLine[] = [];

  let activePath = fallbackFilePath ?? "";
  let isDeletedFile = false;
  let hunkIdxInFile = 0;
  let prevHunkEndNew = 0;

  let i = 0;
  while (i < baseLines.length) {
    const line = baseLines[i];
    if (line.type === "meta" && line.content.startsWith("diff --git ")) {
      isDeletedFile = false;
      hunkIdxInFile = 0;
      prevHunkEndNew = 0;
      const sides = gitHeaderSides(line.content);
      if (sides) activePath = sides[1];
      if (hasExpansions) out.push(line);
      i += 1;
      continue;
    }
    if (line.type === "meta" && line.content.startsWith("+++ ")) {
      const parsed = parseHeaderPath(line.content);
      if (parsed === "/dev/null") {
        isDeletedFile = true;
      } else if (parsed) {
        activePath = stripSidePrefix(parsed, "b");
      }
      if (hasExpansions) out.push(line);
      i += 1;
      continue;
    }
    if (line.type === "hdr" && line.content.startsWith("@@")) {
      let hunkEnd = i + 1;
      let hasNextHunkInFile = false;
      while (hunkEnd < baseLines.length) {
        const next = baseLines[hunkEnd];
        if (next.type === "meta" && next.content.startsWith("diff --git ")) break;
        if (next.type === "hdr" && next.content.startsWith("@@")) {
          hasNextHunkInFile = true;
          break;
        }
        hunkEnd += 1;
      }

      const body = baseLines.slice(i + 1, hunkEnd);
      const nums = parseHunkHeaderNumbers(line.content);
      const firstBody = body.find((b) => b.type !== "meta");
      let lastBody: AnnotatedDiffLine | undefined;
      for (let b = body.length - 1; b >= 0; b -= 1) {
        if (body[b].type !== "meta") {
          lastBody = body[b];
          break;
        }
      }
      const firstNew = firstBody?.newNo ?? nums.new_start;
      const firstOld = firstBody?.oldNo ?? nums.old_start;
      const lastNew = lastBody?.newNo ?? (nums.new_start + Math.max(0, nums.new_lines - 1));
      const lastOld = lastBody?.oldNo ?? (nums.old_start + Math.max(0, nums.old_lines - 1));

      const key = `${activePath}\u0000${hunkIdxInFile}`;
      const minNewAbove = Math.max(1, prevHunkEndNew + 1);
      const gapAbove = firstNew > 0 ? Math.max(0, firstNew - minNewAbove) : 0;
      const fileLines = activePath && !isDeletedFile ? fileLinesByPath.get(activePath) : undefined;

      const gapOld = firstOld > 0 ? firstOld - 1 : 0;
      const reqAbove = expandedAbove.get(key) ?? 0;
      const actualAbove = fileLines ? Math.min(reqAbove, gapAbove, gapOld) : 0;
      const remainingAbove = isDeletedFile || !activePath || firstOld <= 1 ? 0 : Math.max(0, gapAbove - actualAbove);

      let gapToNext = 0;
      let nextFirstOld = 0;
      if (hasNextHunkInFile) {
        const nextNums = parseHunkHeaderNumbers(baseLines[hunkEnd].content);
        let nextFirstBody: AnnotatedDiffLine | undefined;
        for (let j = hunkEnd + 1; j < baseLines.length; j += 1) {
          const candidate = baseLines[j];
          if (
            (candidate.type === "meta" && candidate.content.startsWith("diff --git ")) ||
            (candidate.type === "hdr" && candidate.content.startsWith("@@"))
          ) {
            break;
          }
          if (candidate.type !== "meta") {
            nextFirstBody = candidate;
            break;
          }
        }
        const nextFirstNew = nextFirstBody?.newNo ?? nextNums.new_start;
        nextFirstOld = nextFirstBody?.oldNo ?? nextNums.old_start;
        gapToNext = lastNew > 0 && nextFirstNew > 0 ? Math.max(0, nextFirstNew - lastNew - 1) : 0;
      }

      const reqBelow = expandedBelow.get(key) ?? 0;
      const maxBelow = hasNextHunkInFile
        ? (fileLines && lastNew > 0
            ? Math.min(gapToNext, Math.max(0, fileLines.length - lastNew))
            : gapToNext)
        : (fileLines && lastNew > 0 ? Math.max(0, fileLines.length - lastNew) : 0);
      const actualBelow = fileLines && lastNew > 0 ? Math.min(reqBelow, maxBelow) : 0;
      const nextKey = `${activePath}\u0000${hunkIdxInFile + 1}`;
      const nextReqAbove = hasNextHunkInFile ? (expandedAbove.get(nextKey) ?? 0) : 0;
      const nextGapOld = nextFirstOld > 0 ? nextFirstOld - 1 : 0;
      const nextActualAbove =
        hasNextHunkInFile && fileLines
          ? Math.min(nextReqAbove, Math.max(0, gapToNext - actualBelow), nextGapOld)
          : 0;
      const canExpandBelowCount = hasNextHunkInFile
        ? (lastNew > 0 ? Math.max(0, maxBelow - actualBelow - nextActualAbove) : 0)
        : (fileLines ? Math.max(0, maxBelow - actualBelow) : null);
      const canExpandBelow =
        !isDeletedFile &&
        activePath.length > 0 &&
        lastNew > 0 &&
        (canExpandBelowCount === null || canExpandBelowCount > 0);

      const aboveRows: AnnotatedDiffLine[] = [];
      if (hasExpansions && fileLines && actualAbove > 0) {
        for (let offset = actualAbove; offset >= 1; offset -= 1) {
          const newNo = firstNew - offset;
          const oldNo = firstOld - offset;
          if (newNo >= 1 && newNo - 1 < fileLines.length) {
            aboveRows.push({
              type: "ctx",
              content: ` ${fileLines[newNo - 1]}`,
              oldNo: oldNo >= 1 ? oldNo : undefined,
              newNo,
            });
          }
        }
      }
      const belowRows: AnnotatedDiffLine[] = [];
      if (hasExpansions && fileLines && actualBelow > 0) {
        for (let offset = 1; offset <= actualBelow; offset += 1) {
          const newNo = lastNew + offset;
          const oldNo = lastOld + offset;
          if (newNo >= 1 && newNo - 1 < fileLines.length) {
            belowRows.push({
              type: "ctx",
              content: ` ${fileLines[newNo - 1]}`,
              oldNo: oldNo >= 1 ? oldNo : undefined,
              newNo,
            });
          }
        }
      }

      const addedAbove = aboveRows.length;
      const addedBelow = belowRows.length;
      let emittedHeader = line;
      if (hasExpansions && (addedAbove > 0 || addedBelow > 0)) {
        const suffixMatch = /^@@\s+-\d+(?:,\d+)?\s+\+\d+(?:,\d+)?\s+@@(.*)$/.exec(line.content);
        const suffix = suffixMatch ? suffixMatch[1] : "";
        const nextOldStart = Math.max(1, nums.old_start - addedAbove);
        const nextOldLines = nums.old_lines + addedAbove + addedBelow;
        const nextNewStart = Math.max(1, nums.new_start - addedAbove);
        const nextNewLines = nums.new_lines + addedAbove + addedBelow;
        emittedHeader = {
          ...line,
          content: `@@ -${nextOldStart},${nextOldLines} +${nextNewStart},${nextNewLines} @@${suffix}`,
        };
      }

      hunkMetaByHeaderLine.set(emittedHeader, {
        key,
        filePath: activePath,
        canExpandAbove: remainingAbove,
        canExpandBelow,
        canExpandBelowCount,
      });

      if (hasExpansions) {
        out.push(emittedHeader);
        for (const row of aboveRows) out.push(row);
        for (const b of body) out.push(b);
        for (const row of belowRows) out.push(row);
      }

      prevHunkEndNew = Math.max(prevHunkEndNew, lastNew + addedBelow);
      hunkIdxInFile += 1;
      i = hunkEnd;
      continue;
    }

    if (hasExpansions) out.push(line);
    i += 1;
  }

  return {
    lines: hasExpansions ? out : (baseLines as AnnotatedDiffLine[]),
    hunkMetaByHeaderLine,
  };
}
