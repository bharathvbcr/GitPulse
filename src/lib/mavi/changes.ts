/**
 * What a thread changed, per file: the "agent + live file changes" view.
 *
 * Three sources, in the order a turn produces them:
 * 1. **Proposed** — an edit waiting for permission. Its hunk is built from
 *    the request's own input (`old_string` → `new_string`, or a Write's
 *    content), so the person sees the change before approving it.
 * 2. **Applied** — an edit the agent made with its own tools. Its exact hunks
 *    come from `structuredPatch` in the tool result, attributed to that call.
 * 3. **Other changes during this turn** — paths whose worktree state moved
 *    between the host's before/after fingerprints but that no edit tool
 *    names: a shell command, a formatter, a generator, or another program.
 *    The view never claims those were the agent's; it opens their patch
 *    against HEAD on request.
 */
import type { MaviHunk, ThreadState, ToolItem } from "./types";
import { isEditTool, shortPath, toolPath } from "./rows";

/**
 * `not_applied`: the call never ran (stopped, or its request was voided when
 * the turn or the agent ended). Distinct from `failed`, which ran and erred.
 */
export type ChangeState = "proposed" | "applying" | "applied" | "denied" | "failed" | "not_applied";

export interface ChangeEdit {
  readonly toolId: string;
  readonly toolName: string;
  readonly turn: number;
  readonly state: ChangeState;
  readonly hunks: readonly MaviHunk[];
  /** True when the hunks were built from the request input, not reported by the agent. */
  readonly fromInput: boolean;
  readonly requestId: string | null;
}

export interface FileChange {
  readonly path: string;
  readonly edits: readonly ChangeEdit[];
  readonly added: number;
  readonly removed: number;
  /** Named by an edit tool (true) or only by the worktree fingerprint (false). */
  readonly attributed: boolean;
  /** Porcelain code from the turn's fingerprint, when the path moved. */
  readonly code: string | null;
  readonly turns: readonly number[];
  readonly latestState: ChangeState | "moved";
}

const MAX_INPUT_LINES = 400;

function splitLines(text: string): string[] {
  const lines = text.split("\n");
  if (lines.length > 1 && lines[lines.length - 1] === "") lines.pop();
  return lines;
}

function capLines(lines: string[], prefix: string): string[] {
  const out = lines.slice(0, MAX_INPUT_LINES).map((l) => prefix + l);
  if (lines.length > MAX_INPUT_LINES) out.push(` … ${lines.length - MAX_INPUT_LINES} more lines`);
  return out;
}

/** Hunks built from an edit request's input (no line numbers are known yet). */
export function hunksFromInput(tool: Pick<ToolItem, "name" | "input">): MaviHunk[] {
  const input = tool.input;
  const one = (oldText: string, newText: string): MaviHunk => {
    const oldLines = oldText ? splitLines(oldText) : [];
    const newLines = newText ? splitLines(newText) : [];
    // Lines the edit keeps at either end are context, not a removal and an
    // addition of the same text.
    let head = 0;
    while (head < oldLines.length && head < newLines.length && oldLines[head] === newLines[head]) head += 1;
    let tail = 0;
    while (
      tail < oldLines.length - head &&
      tail < newLines.length - head &&
      oldLines[oldLines.length - 1 - tail] === newLines[newLines.length - 1 - tail]
    ) tail += 1;
    const removed = oldLines.slice(head, oldLines.length - tail);
    const added = newLines.slice(head, newLines.length - tail);
    return {
      oldStart: 0,
      oldLines: oldLines.length,
      newStart: 0,
      newLines: newLines.length,
      lines: [
        ...capLines(oldLines.slice(0, head), " "),
        ...capLines(removed, "-"),
        ...capLines(added, "+"),
        ...capLines(oldLines.slice(oldLines.length - tail), " "),
      ],
    };
  };
  if (tool.name === "Edit" && typeof input.new_string === "string") {
    return [one(typeof input.old_string === "string" ? input.old_string : "", input.new_string)];
  }
  if (tool.name === "MultiEdit" && Array.isArray(input.edits)) {
    return input.edits
      .map((e) => (e && typeof e === "object" ? (e as Record<string, unknown>) : null))
      .filter((e): e is Record<string, unknown> => !!e && typeof e.new_string === "string")
      .map((e) => one(typeof e.old_string === "string" ? e.old_string : "", e.new_string as string));
  }
  if (tool.name === "Write" && typeof input.content === "string") {
    return [one("", input.content)];
  }
  if (tool.name === "NotebookEdit" && typeof input.new_source === "string") {
    return [one("", input.new_source)];
  }
  return [];
}

export function countLines(hunks: readonly MaviHunk[]): { added: number; removed: number } {
  let added = 0;
  let removed = 0;
  for (const hunk of hunks) {
    for (const line of hunk.lines) {
      if (line.startsWith("+")) added += 1;
      else if (line.startsWith("-")) removed += 1;
    }
  }
  return { added, removed };
}

function editOf(tool: ToolItem): ChangeEdit | null {
  if (!isEditTool(tool.name)) return null;
  let state: ChangeState;
  if (tool.approval?.state === "open") state = "proposed";
  else if (tool.status === "denied" || tool.approval?.state === "denied") state = "denied";
  else if (tool.approval?.state === "void" || tool.status === "interrupted") state = "not_applied";
  else if (tool.status === "error") state = "failed";
  else if (tool.status === "ok") state = "applied";
  else state = "applying";
  const reported = tool.patch && tool.patch.length ? tool.patch : null;
  return {
    toolId: tool.id,
    toolName: tool.name,
    turn: tool.turn,
    state,
    hunks: reported ?? hunksFromInput(tool),
    fromInput: !reported,
    requestId: tool.approval?.requestId ?? null,
  };
}

export type ChangeScope = { readonly kind: "turn"; readonly turn: number } | { readonly kind: "thread" };

/**
 * Every file the scope changed, attributed edits first (by first touch), then
 * other moved paths (alphabetical). Denied and failed edits are listed so a
 * refused change is visible, but they do not count toward +/−.
 */
/**
 * Whether an edit's lines count toward +/−: only what was or is being
 * written. A proposed edit waits for an answer, so it has changed nothing.
 */
function counts(edit: ChangeEdit): boolean {
  return edit.state === "applied" || edit.state === "applying";
}

export function collectChanges(state: ThreadState, root: string | null, scope: ChangeScope): FileChange[] {
  const inScope = (turn: number) => scope.kind === "thread" || turn === scope.turn;
  const byPath = new Map<string, { edits: ChangeEdit[]; turns: Set<number> }>();
  for (const item of state.items) {
    if (item.kind !== "tool" || !inScope(item.turn)) continue;
    const edit = editOf(item);
    const path = toolPath(item);
    if (!edit || !path) continue;
    const key = shortPath(path, root);
    const entry = byPath.get(key) ?? { edits: [], turns: new Set<number>() };
    entry.edits.push(edit);
    entry.turns.add(item.turn);
    byPath.set(key, entry);
  }
  const out: FileChange[] = [];
  const codes = new Map<string, string>();
  for (const [turnText, files] of Object.entries(state.turnFiles)) {
    if (!inScope(Number(turnText))) continue;
    for (const moved of files.moved) codes.set(moved.path, moved.code);
  }
  for (const [path, entry] of byPath) {
    const counted = entry.edits.filter(counts);
    const { added, removed } = countLines(counted.flatMap((e) => e.hunks));
    out.push({
      path,
      edits: entry.edits,
      added,
      removed,
      attributed: true,
      code: codes.get(path) ?? null,
      turns: [...entry.turns].sort((a, b) => a - b),
      latestState: entry.edits[entry.edits.length - 1]!.state,
    });
  }
  const others: FileChange[] = [];
  for (const [turnText, files] of Object.entries(state.turnFiles)) {
    const turn = Number(turnText);
    if (!inScope(turn)) continue;
    for (const moved of files.moved) {
      if (byPath.has(moved.path) || others.some((o) => o.path === moved.path)) continue;
      others.push({
        path: moved.path,
        edits: [],
        added: 0,
        removed: 0,
        attributed: false,
        code: moved.code,
        turns: [turn],
        latestState: "moved",
      });
    }
  }
  others.sort((a, b) => a.path.localeCompare(b.path));
  return [...out, ...others];
}

/** The turns that changed anything, newest first. */
export function changedTurns(state: ThreadState): number[] {
  const turns = new Set<number>();
  for (const item of state.items) {
    if (item.kind === "tool" && isEditTool(item.name)) turns.add(item.turn);
  }
  for (const [turn, files] of Object.entries(state.turnFiles)) {
    if (files.moved.length) turns.add(Number(turn));
  }
  return [...turns].sort((a, b) => b - a);
}

export interface TurnTotals {
  files: number;
  added: number;
  removed: number;
}

interface FinalizedTurnEntry {
  attrFiles: Set<string>;
  added: number;
  removed: number;
  turnFilesRef: ThreadState["turnFiles"][number] | undefined;
  cachedTotal: TurnTotals | null;
}

interface TurnTotalsCache {
  root: string | null;
  firstItem: ThreadState["items"][number] | undefined;
  prefixLen: number;
  prefixLastItem: ThreadState["items"][number] | undefined;
  finalizedTurns: Map<number, FinalizedTurnEntry>;
}

const turnTotalsCache = new WeakMap<readonly ThreadState["items"][number][], TurnTotalsCache>();

function isSettledEditCandidate(item: ThreadState["items"][number]): boolean {
  if (item.kind !== "tool") return true;
  if (!isEditTool(item.name)) return true;
  return item.status !== "running" && item.approval?.state !== "open";
}

function finalizeTurnTotal(
  entry: FinalizedTurnEntry,
  turnFiles: ThreadState["turnFiles"][number] | undefined,
): TurnTotals | null {
  if (entry.turnFilesRef === turnFiles && entry.cachedTotal !== null) return entry.cachedTotal;
  entry.turnFilesRef = turnFiles;
  const movedCount = turnFiles?.moved.length ?? 0;
  if (entry.attrFiles.size === 0 && movedCount === 0) {
    entry.cachedTotal = null;
    return null;
  }
  let fileCount = entry.attrFiles.size;
  if (movedCount > 0 && turnFiles) {
    const union = new Set(entry.attrFiles);
    for (const m of turnFiles.moved) union.add(m.path);
    fileCount = union.size;
  }
  entry.cachedTotal = { files: fileCount, added: entry.added, removed: entry.removed };
  return entry.cachedTotal;
}

/**
 * Every turn's footer totals in one pass over the thread, instead of one
 * pass per turn. A file counts once it was written (or moved outside the
 * edit tools); one only proposed, refused or failed does not.
 *
 * Finalized turns before the active turn are cached per `state.items` array
 * so streaming deltas and active-turn edits only scan the active tail.
 */
export function allTurnTotals(state: ThreadState, root: string | null): Map<number, TurnTotals> {
  const items = state.items;
  const len = items.length;

  let cache = turnTotalsCache.get(items);
  const valid =
    cache !== undefined &&
    cache.root === root &&
    cache.prefixLen > 0 &&
    cache.prefixLen <= len &&
    items[0] === cache.firstItem &&
    items[cache.prefixLen - 1] === cache.prefixLastItem;

  if (!valid) {
    cache = {
      root,
      firstItem: items[0],
      prefixLen: 0,
      prefixLastItem: undefined,
      finalizedTurns: new Map(),
    };
  }

  // Advance the finalized prefix through any newly completed turns strictly
  // before `state.turn` (so no more items will be appended to those turns).
  let allSettled = true;
  let nextPrefixLen = cache!.prefixLen;
  for (let i = cache!.prefixLen; i < len; i++) {
    const item = items[i]!;
    if (!isSettledEditCandidate(item)) {
      allSettled = false;
      break;
    }
    if (allSettled && item.kind === "turn_end" && item.turn < state.turn) {
      nextPrefixLen = i + 1;
    }
  }

  if (nextPrefixLen > cache!.prefixLen) {
    for (let i = cache!.prefixLen; i < nextPrefixLen; i++) {
      const item = items[i]!;
      if (item.kind !== "tool") continue;
      const edit = editOf(item);
      const path = edit && toolPath(item);
      if (!edit || !path || !counts(edit)) continue;
      let entry = cache!.finalizedTurns.get(item.turn);
      if (!entry) {
        entry = { attrFiles: new Set(), added: 0, removed: 0, turnFilesRef: undefined, cachedTotal: null };
        cache!.finalizedTurns.set(item.turn, entry);
      }
      entry.attrFiles.add(shortPath(path, root));
      const { added, removed } = countLines(edit.hunks);
      entry.added += added;
      entry.removed += removed;
      entry.cachedTotal = null;
    }
    cache!.firstItem = items[0];
    cache!.prefixLen = nextPrefixLen;
    cache!.prefixLastItem = items[nextPrefixLen - 1];
    turnTotalsCache.set(items, cache!);
  } else if (!valid && len > 0) {
    turnTotalsCache.delete(items);
  }

  const totals = new Map<number, TurnTotals>();
  const tailFiles = new Map<number, Set<string>>();

  for (const [turn, entry] of cache!.finalizedTurns) {
    const total = finalizeTurnTotal(entry, state.turnFiles[turn]);
    if (total) totals.set(turn, total);
  }

  const ensureTail = (turn: number): TurnTotals => {
    let t = totals.get(turn);
    let set = tailFiles.get(turn);
    if (!set) {
      const finalized = cache!.finalizedTurns.get(turn);
      set = finalized ? new Set(finalized.attrFiles) : new Set();
      tailFiles.set(turn, set);
    }
    if (!t) {
      t = { files: 0, added: 0, removed: 0 };
      totals.set(turn, t);
    } else if (cache!.finalizedTurns.has(turn) && totals.get(turn) === cache!.finalizedTurns.get(turn)?.cachedTotal) {
      // Clone before mutating if a late tail item touches a cached turn.
      t = { ...t };
      totals.set(turn, t);
    }
    return t;
  };

  for (let i = cache!.prefixLen; i < len; i++) {
    const item = items[i]!;
    if (item.kind !== "tool") continue;
    const edit = editOf(item);
    const path = edit && toolPath(item);
    if (!edit || !path || !counts(edit)) continue;
    const t = ensureTail(item.turn);
    tailFiles.get(item.turn)!.add(shortPath(path, root));
    const { added, removed } = countLines(edit.hunks);
    t.added += added;
    t.removed += removed;
  }

  for (const [turnText, moved] of Object.entries(state.turnFiles)) {
    const turn = Number(turnText);
    if (!moved.moved.length) continue;
    if (cache!.finalizedTurns.has(turn) && !tailFiles.has(turn)) continue;
    ensureTail(turn);
    for (const m of moved.moved) tailFiles.get(turn)!.add(m.path);
  }

  for (const [turn, set] of tailFiles) totals.get(turn)!.files = set.size;
  return totals;
}

/** Whether the thread changed any file; stops at the first. */
export function hasAnyChange(state: ThreadState): boolean {
  for (const files of Object.values(state.turnFiles)) if (files.moved.length) return true;
  for (let i = state.items.length - 1; i >= 0; i--) {
    const item = state.items[i]!;
    if (item.kind === "tool" && isEditTool(item.name) && toolPath(item)) return true;
  }
  return false;
}

/** A porcelain code as a word. */
export function describeCode(code: string | null): string {
  if (!code) return "";
  const c = code.trim();
  if (c === "") return "Back to HEAD";
  if (c === "??") return "New";
  if (c.includes("D")) return "Deleted";
  if (c.includes("A")) return "Added";
  if (c.includes("R")) return "Renamed";
  if (c.includes("U")) return "Conflict";
  return "Modified";
}

/** Hunks of a unified patch for one file (the host's `git diff` output). */
export function parsePatch(patch: string): { hunks: MaviHunk[]; binary: boolean } {
  const hunks: MaviHunk[] = [];
  let current: { oldStart: number; oldLines: number; newStart: number; newLines: number; lines: string[] } | null = null;
  let binary = false;
  for (const line of patch.split("\n")) {
    const header = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(line);
    if (header) {
      current = {
        oldStart: Number(header[1]),
        oldLines: header[2] === undefined ? 1 : Number(header[2]),
        newStart: Number(header[3]),
        newLines: header[4] === undefined ? 1 : Number(header[4]),
        lines: [],
      };
      hunks.push(current);
      continue;
    }
    if (/^Binary files /.test(line)) binary = true;
    if (!current) continue;
    if (line.startsWith("+") || line.startsWith("-") || line.startsWith(" ")) current.lines.push(line);
    else if (line.startsWith("\\")) continue;
  }
  return { hunks, binary };
}
