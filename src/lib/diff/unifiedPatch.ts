/**
 * Pure unified-diff parser shared across PR file diffs (`gh pr diff`) and
 * agent turn-checkpoint diffs (`diff_turn_checkpoint`).
 */

export type DiffLineKind = "add" | "del" | "ctx" | "meta";

export interface UnifiedDiffLine {
  kind: DiffLineKind;
  oldLine: number | null;
  newLine: number | null;
  text: string;
}

export interface UnifiedDiffHunk {
  header: string;
  oldStart: number;
  newStart: number;
  lines: UnifiedDiffLine[];
}

export type UnifiedFileStatus = "added" | "deleted" | "renamed" | "binary" | "modified";

export interface UnifiedPatchFile {
  path: string;
  oldPath: string | null;
  status: UnifiedFileStatus;
  additions: number;
  deletions: number;
  binary: boolean;
  hunks: UnifiedDiffHunk[];
}

const utf8Encoder = new TextEncoder();
const utf8Decoder = new TextDecoder();

function unquoteGitPath(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed.startsWith('"') || !trimmed.endsWith('"') || trimmed.length < 2) {
    return trimmed;
  }
  const inner = trimmed.slice(1, -1);
  const bytes: number[] = [];
  for (let i = 0; i < inner.length; i += 1) {
    const ch = inner[i];
    if (ch === "\\" && i + 1 < inner.length) {
      const next = inner[i + 1];
      const oct = inner.slice(i + 1, i + 4);
      if (/^[0-7]{3}$/.test(oct)) {
        bytes.push(Number.parseInt(oct, 8));
        i += 3;
        continue;
      }
      const esc: Record<string, number> = {
        '"': 34,
        "\\": 92,
        a: 7,
        b: 8,
        f: 12,
        n: 10,
        r: 13,
        t: 9,
        v: 11,
      };
      if (Object.hasOwn(esc, next)) {
        bytes.push(esc[next]);
        i += 1;
        continue;
      }
    }
    for (const byte of utf8Encoder.encode(ch)) {
      bytes.push(byte);
    }
  }
  return utf8Decoder.decode(new Uint8Array(bytes));
}

function stripDiffPrefix(raw: string, prefix: "a/" | "b/"): string {
  const clean = unquoteGitPath(raw);
  if (clean === "/dev/null") return clean;
  return clean.startsWith(prefix) ? clean.slice(prefix.length) : clean;
}

function parseDiffGitHeader(line: string): { oldPath: string; newPath: string } | null {
  const rest = line.slice("diff --git ".length).trim();
  if (!rest) return null;
  if (rest.startsWith('"')) {
    const firstEnd = rest.indexOf('" ', 1);
    if (firstEnd !== -1) {
      const aPart = rest.slice(0, firstEnd + 1);
      const bPart = rest.slice(firstEnd + 2).trim();
      return {
        oldPath: stripDiffPrefix(aPart, "a/"),
        newPath: stripDiffPrefix(bPart, "b/"),
      };
    }
  }
  const bMarker = rest.indexOf(" b/");
  if (bMarker > 0) {
    return {
      oldPath: stripDiffPrefix(rest.slice(0, bMarker), "a/"),
      newPath: stripDiffPrefix(rest.slice(bMarker + 1), "b/"),
    };
  }
  const parts = rest.split(/\s+/);
  if (parts.length >= 2) {
    return {
      oldPath: stripDiffPrefix(parts[0], "a/"),
      newPath: stripDiffPrefix(parts[1], "b/"),
    };
  }
  return null;
}

const HUNK_RE = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;

/** Splits a git unified patch string into per-file sections with hunks and line numbers. */
export function splitUnifiedPatch(patch: string): UnifiedPatchFile[] {
  if (!patch) return [];

  const files: UnifiedPatchFile[] = [];
  let current: UnifiedPatchFile | null = null;
  let currentHunk: UnifiedDiffHunk | null = null;
  let oldCursor = 0;
  let newCursor = 0;
  let oldRemaining = 0;
  let newRemaining = 0;
  let sawNewMode = false;
  let sawDeletedMode = false;
  let renameFrom: string | null = null;
  let renameTo: string | null = null;

  const finalizeFile = () => {
    if (!current) return;
    if (current.binary) {
      current.status = "binary";
    } else if (renameTo !== null && renameFrom !== null && renameFrom !== renameTo) {
      current.status = "renamed";
      current.oldPath = renameFrom;
      current.path = renameTo;
    } else if (sawDeletedMode) {
      current.status = "deleted";
    } else if (sawNewMode) {
      current.status = "added";
    }
    files.push(current);
    current = null;
    currentHunk = null;
    oldRemaining = 0;
    newRemaining = 0;
    sawNewMode = false;
    sawDeletedMode = false;
    renameFrom = null;
    renameTo = null;
  };

  const ensureFile = (fallbackPath = "patch"): UnifiedPatchFile => {
    if (!current) {
      current = {
        path: fallbackPath,
        oldPath: null,
        status: "modified",
        additions: 0,
        deletions: 0,
        binary: false,
        hunks: [],
      };
    }
    return current;
  };

  const applyHunkHeader = (rawLine: string): UnifiedDiffHunk | null => {
    const match = HUNK_RE.exec(rawLine);
    if (!match) return null;
    oldCursor = Number.parseInt(match[1], 10);
    oldRemaining = match[2] === undefined ? 1 : Number.parseInt(match[2], 10);
    newCursor = Number.parseInt(match[3], 10);
    newRemaining = match[4] === undefined ? 1 : Number.parseInt(match[4], 10);
    const hunk: UnifiedDiffHunk = {
      header: rawLine,
      oldStart: oldCursor,
      newStart: newCursor,
      lines: [],
    };
    ensureFile().hunks.push(hunk);
    return hunk;
  };

  for (const rawLine of patch.split(/\r?\n/)) {
    if (rawLine.startsWith("diff --git ")) {
      finalizeFile();
      const parsed = parseDiffGitHeader(rawLine);
      const oldPath = parsed?.oldPath ?? "patch";
      const newPath = parsed?.newPath ?? oldPath;
      current = {
        path: newPath,
        oldPath: oldPath !== newPath ? oldPath : null,
        status: "modified",
        additions: 0,
        deletions: 0,
        binary: false,
        hunks: [],
      };
      continue;
    }

    if (currentHunk !== null) {
      if (rawLine.startsWith("\\")) {
        currentHunk.lines.push({
          kind: "meta",
          oldLine: null,
          newLine: null,
          text: rawLine,
        });
        continue;
      }
      if (oldRemaining === 0 && newRemaining === 0) {
        currentHunk = null;
      } else {
        if (rawLine.startsWith("@@ ")) {
          const nextHunk = applyHunkHeader(rawLine);
          if (nextHunk) {
            currentHunk = nextHunk;
            continue;
          }
        }
        if (rawLine.startsWith("+")) {
          const file = ensureFile();
          file.additions += 1;
          currentHunk.lines.push({
            kind: "add",
            oldLine: null,
            newLine: newCursor,
            text: rawLine.slice(1),
          });
          newCursor += 1;
          if (newRemaining > 0) newRemaining -= 1;
          continue;
        }
        if (rawLine.startsWith("-")) {
          const file = ensureFile();
          file.deletions += 1;
          currentHunk.lines.push({
            kind: "del",
            oldLine: oldCursor,
            newLine: null,
            text: rawLine.slice(1),
          });
          oldCursor += 1;
          if (oldRemaining > 0) oldRemaining -= 1;
          continue;
        }
        if (rawLine.startsWith(" ")) {
          currentHunk.lines.push({
            kind: "ctx",
            oldLine: oldCursor,
            newLine: newCursor,
            text: rawLine.slice(1),
          });
          oldCursor += 1;
          newCursor += 1;
          if (oldRemaining > 0) oldRemaining -= 1;
          if (newRemaining > 0) newRemaining -= 1;
          continue;
        }
        if (rawLine.length === 0) {
          // Empty context line inside an active hunk (whitespace-stripped patch).
          currentHunk.lines.push({
            kind: "ctx",
            oldLine: oldCursor,
            newLine: newCursor,
            text: "",
          });
          oldCursor += 1;
          newCursor += 1;
          if (oldRemaining > 0) oldRemaining -= 1;
          if (newRemaining > 0) newRemaining -= 1;
          continue;
        }
        currentHunk = null;
      }
    }

    // Inside file metadata (before first hunk or between files)
    if (rawLine.startsWith("new file mode ")) {
      ensureFile();
      sawNewMode = true;
      continue;
    }
    if (rawLine.startsWith("deleted file mode ")) {
      ensureFile();
      sawDeletedMode = true;
      continue;
    }
    if (rawLine.startsWith("rename from ")) {
      ensureFile();
      renameFrom = unquoteGitPath(rawLine.slice("rename from ".length));
      continue;
    }
    if (rawLine.startsWith("rename to ")) {
      ensureFile();
      renameTo = unquoteGitPath(rawLine.slice("rename to ".length));
      continue;
    }
    if (rawLine === "GIT binary patch" || (rawLine.startsWith("Binary files ") && rawLine.endsWith(" differ"))) {
      ensureFile().binary = true;
      continue;
    }
    if (rawLine.startsWith("--- ")) {
      if (current && current.hunks.length > 0) {
        finalizeFile();
      }
      const fromPath = stripDiffPrefix(rawLine.slice(4), "a/");
      if (!current) {
        ensureFile(fromPath === "/dev/null" ? "patch" : fromPath);
      }
      if (fromPath === "/dev/null") {
        sawNewMode = true;
      } else if (current && current.oldPath === null) {
        current.oldPath = fromPath;
      }
      continue;
    }
    if (rawLine.startsWith("+++ ")) {
      const toPath = stripDiffPrefix(rawLine.slice(4), "b/");
      const file = ensureFile(toPath === "/dev/null" ? "patch" : toPath);
      if (toPath === "/dev/null") {
        sawDeletedMode = true;
        if (file.oldPath && file.oldPath !== "/dev/null") {
          file.path = file.oldPath;
        }
      } else {
        file.path = toPath;
      }
      continue;
    }
    if (rawLine.startsWith("@@ ")) {
      currentHunk = applyHunkHeader(rawLine);
      continue;
    }
  }

  finalizeFile();
  return files;
}

export const UNIFIED_CONTEXT_EXPAND_STEP = 20;

export interface ExpandedUnifiedDiffHunk extends UnifiedDiffHunk {
  canExpandAbove: number;
  canExpandBelow: boolean;
  canExpandBelowCount: number | null;
}

export interface ExpandedUnifiedPatchFile extends UnifiedPatchFile {
  hunks: ExpandedUnifiedDiffHunk[];
}

const HUNK_FULL_RE = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$/;

function parseHunkHeaderCounts(hunk: UnifiedDiffHunk): {
  oldStart: number;
  oldLines: number;
  newStart: number;
  newLines: number;
  suffix: string;
} {
  const match = HUNK_FULL_RE.exec(hunk.header);
  if (!match) {
    let oldLines = 0;
    let newLines = 0;
    for (const line of hunk.lines) {
      if (line.kind === "ctx") {
        oldLines += 1;
        newLines += 1;
      } else if (line.kind === "del") {
        oldLines += 1;
      } else if (line.kind === "add") {
        newLines += 1;
      }
    }
    return {
      oldStart: hunk.oldStart,
      oldLines,
      newStart: hunk.newStart,
      newLines,
      suffix: "",
    };
  }
  return {
    oldStart: Number.parseInt(match[1], 10),
    oldLines: match[2] === undefined ? 1 : Number.parseInt(match[2], 10),
    newStart: Number.parseInt(match[3], 10),
    newLines: match[4] === undefined ? 1 : Number.parseInt(match[4], 10),
    suffix: match[5],
  };
}

function hunkBounds(hunk: UnifiedDiffHunk): {
  firstOld: number;
  firstNew: number;
  lastOld: number;
  lastNew: number;
  counts: ReturnType<typeof parseHunkHeaderCounts>;
} {
  const counts = parseHunkHeaderCounts(hunk);
  const firstBody = hunk.lines.find((line) => line.kind !== "meta");
  let lastOldLine: number | null = null;
  let lastNewLine: number | null = null;
  for (let i = hunk.lines.length - 1; i >= 0; i -= 1) {
    const line = hunk.lines[i];
    if (line.kind === "meta") continue;
    if (lastOldLine === null && line.oldLine !== null) lastOldLine = line.oldLine;
    if (lastNewLine === null && line.newLine !== null) lastNewLine = line.newLine;
    if (lastOldLine !== null && lastNewLine !== null) break;
  }
  const firstOld = firstBody?.oldLine ?? counts.oldStart;
  const firstNew = firstBody?.newLine ?? counts.newStart;
  const lastOld = lastOldLine ?? (counts.oldStart + Math.max(0, counts.oldLines - 1));
  const lastNew = lastNewLine ?? (counts.newStart + Math.max(0, counts.newLines - 1));
  return { firstOld, firstNew, lastOld, lastNew, counts };
}

/**
 * Splices requested extra context lines from `fileLines` above and below each
 * hunk of a parsed `UnifiedPatchFile`, clamping expansions between adjacent
 * hunks so no line duplicates, and returns rewritten `@@` headers with
 * remaining per-hunk expansion bounds.
 */
export function expandUnifiedPatchFile(
  file: UnifiedPatchFile,
  fileLines: readonly string[] | undefined,
  expandedAbove: ReadonlyMap<number, number>,
  expandedBelow: ReadonlyMap<number, number>,
): ExpandedUnifiedPatchFile {
  const disabled = file.binary || file.status === "deleted" || !file.path;
  if (disabled || file.hunks.length === 0) {
    return {
      ...file,
      hunks: file.hunks.map((hunk) => ({
        ...hunk,
        canExpandAbove: 0,
        canExpandBelow: false,
        canExpandBelowCount: 0,
      })),
    };
  }

  const bounds = file.hunks.map((hunk) => hunkBounds(hunk));
  const expandedHunks: ExpandedUnifiedDiffHunk[] = [];
  let prevHunkEndNew = 0;

  for (let idx = 0; idx < file.hunks.length; idx += 1) {
    const hunk = file.hunks[idx];
    const { firstOld, firstNew, lastOld, lastNew, counts } = bounds[idx];
    const hasNext = idx + 1 < file.hunks.length;
    const nextBounds = hasNext ? bounds[idx + 1] : null;

    const minNewAbove = Math.max(1, prevHunkEndNew + 1);
    const gapAbove = firstNew > 0 ? Math.max(0, firstNew - minNewAbove) : 0;
    const gapOld = firstOld > 0 ? firstOld - 1 : 0;
    const reqAbove = expandedAbove.get(idx) ?? 0;
    const actualAbove = fileLines ? Math.min(reqAbove, gapAbove, gapOld) : 0;
    const canExpandAbove = firstOld <= 1 ? 0 : Math.max(0, Math.min(gapAbove, gapOld) - actualAbove);

    const gapToNext =
      nextBounds && lastNew > 0 && nextBounds.firstNew > 0
        ? Math.max(0, nextBounds.firstNew - lastNew - 1)
        : 0;
    const reqBelow = expandedBelow.get(idx) ?? 0;
    const maxBelow = hasNext
      ? (fileLines && lastNew > 0
          ? Math.min(gapToNext, Math.max(0, fileLines.length - lastNew))
          : gapToNext)
      : (fileLines && lastNew > 0 ? Math.max(0, fileLines.length - lastNew) : 0);
    const actualBelow = fileLines && lastNew > 0 ? Math.min(reqBelow, maxBelow) : 0;
    const nextReqAbove = hasNext ? (expandedAbove.get(idx + 1) ?? 0) : 0;
    const nextGapOld = nextBounds && nextBounds.firstOld > 0 ? nextBounds.firstOld - 1 : 0;
    const nextActualAbove =
      hasNext && fileLines
        ? Math.min(nextReqAbove, Math.max(0, gapToNext - actualBelow), nextGapOld)
        : 0;
    const canExpandBelowCount = hasNext
      ? (lastNew > 0 ? Math.max(0, maxBelow - actualBelow - nextActualAbove) : 0)
      : (fileLines ? Math.max(0, maxBelow - actualBelow) : null);
    const canExpandBelow =
      lastNew > 0 && (canExpandBelowCount === null || canExpandBelowCount > 0);

    const aboveRows: UnifiedDiffLine[] = [];
    if (fileLines && actualAbove > 0) {
      for (let offset = actualAbove; offset >= 1; offset -= 1) {
        const newLine = firstNew - offset;
        const oldLine = firstOld - offset;
        if (newLine >= 1 && newLine - 1 < fileLines.length) {
          aboveRows.push({
            kind: "ctx",
            oldLine: oldLine >= 1 ? oldLine : null,
            newLine,
            text: fileLines[newLine - 1],
          });
        }
      }
    }

    const belowRows: UnifiedDiffLine[] = [];
    if (fileLines && actualBelow > 0) {
      for (let offset = 1; offset <= actualBelow; offset += 1) {
        const newLine = lastNew + offset;
        const oldLine = lastOld + offset;
        if (newLine >= 1 && newLine - 1 < fileLines.length) {
          belowRows.push({
            kind: "ctx",
            oldLine: oldLine >= 1 ? oldLine : null,
            newLine,
            text: fileLines[newLine - 1],
          });
        }
      }
    }

    const addedAbove = aboveRows.length;
    const addedBelow = belowRows.length;
    let header = hunk.header;
    let oldStart = hunk.oldStart;
    let newStart = hunk.newStart;
    if (addedAbove > 0 || addedBelow > 0) {
      oldStart = Math.max(1, counts.oldStart - addedAbove);
      const nextOldLines = counts.oldLines + addedAbove + addedBelow;
      newStart = Math.max(1, counts.newStart - addedAbove);
      const nextNewLines = counts.newLines + addedAbove + addedBelow;
      header = `@@ -${oldStart},${nextOldLines} +${newStart},${nextNewLines} @@${counts.suffix}`;
    }

    expandedHunks.push({
      header,
      oldStart,
      newStart,
      lines: addedAbove > 0 || addedBelow > 0 ? [...aboveRows, ...hunk.lines, ...belowRows] : hunk.lines,
      canExpandAbove,
      canExpandBelow,
      canExpandBelowCount,
    });

    prevHunkEndNew = Math.max(prevHunkEndNew, lastNew + addedBelow);
  }

  return {
    ...file,
    hunks: expandedHunks,
  };
}
