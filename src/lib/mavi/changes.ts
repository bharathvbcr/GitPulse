// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
import type { MaviHunk, ThreadState, TimelineItem, ToolItem } from "./types";
import { currentMutationEpoch, lowestMutatedIndexSince } from "./mutationTracker";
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
  return lines.slice(0, MAX_INPUT_LINES).map((l) => prefix + l);
}

const pastCap = (lines: string[]) => Math.max(0, lines.length - MAX_INPUT_LINES);

/** `splitLines` gives both texts the same lines when only this differs. */
function endBreakOf(oldText: string, newText: string): MaviHunk["endBreak"] {
  if (!oldText || !newText || oldText.endsWith("\n") === newText.endsWith("\n")) return undefined;
  return newText.endsWith("\n") ? "added" : "removed";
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
    const before = oldLines.slice(0, head);
    const after = oldLines.slice(oldLines.length - tail);
    const dropped = { context: pastCap(before) + pastCap(after), removed: pastCap(removed), added: pastCap(added) };
    const endBreak = endBreakOf(oldText, newText);
    return {
      oldStart: 0,
      oldLines: oldLines.length,
      newStart: 0,
      newLines: newLines.length,
      lines: [
        ...capLines(before, " "),
        ...capLines(removed, "-"),
        ...capLines(added, "+"),
        ...capLines(after, " "),
      ],
      ...(dropped.context + dropped.removed + dropped.added > 0 ? { dropped } : {}),
      ...(endBreak ? { endBreak } : {}),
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
    added += hunk.dropped?.added ?? 0;
    removed += hunk.dropped?.removed ?? 0;
    for (const line of hunk.lines) {
      if (line.startsWith("+")) added += 1;
      else if (line.startsWith("-")) removed += 1;
    }
  }
  return { added, removed };
}

function stateOf(tool: ToolItem): ChangeState {
  if (tool.approval?.state === "open") return "proposed";
  if (tool.status === "denied" || tool.approval?.state === "denied") return "denied";
  if (tool.approval?.state === "void" || tool.status === "interrupted") return "not_applied";
  if (tool.status === "error") return "failed";
  if (tool.status === "ok") return "applied";
  return "applying";
}

function editOf(tool: ToolItem): ChangeEdit | null {
  if (!isEditTool(tool.name)) return null;
  const reported = tool.patch && tool.patch.length ? tool.patch : null;
  return {
    toolId: tool.id,
    toolName: tool.name,
    turn: tool.turn,
    state: stateOf(tool),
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
function writes(state: ChangeState): boolean {
  return state === "applied" || state === "applying";
}

function counts(edit: ChangeEdit): boolean {
  return writes(edit.state);
}

/**
 * An edit's +/− counts, by the hunks or input they were read from. The
 * reducer replaces either whole, never in place, so counts found here hold.
 */
const lineCounts = new WeakMap<object, { name: string; added: number; removed: number }>();

function lineCountsOf(tool: ToolItem): { added: number; removed: number } {
  const reported = tool.patch && tool.patch.length ? tool.patch : null;
  const source = reported ?? tool.input;
  let found = lineCounts.get(source);
  // What an input means depends on the tool it was sent to.
  if (!found || found.name !== tool.name) {
    found = { name: tool.name, ...countLines(reported ?? hunksFromInput(tool)) };
    lineCounts.set(source, found);
  }
  return found;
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

interface TrackedEdit {
  tool: ToolItem;
  name: string;
  status: ToolItem["status"];
  approvalState: string | undefined;
  patch: ToolItem["patch"];
  input: ToolItem["input"];
}

interface TotalsPrefixCache {
  root: string | null;
  len: number;
  headRef: TimelineItem | undefined;
  tailRef: TimelineItem | undefined;
  epoch: number;
  itemFiles: Map<number, Set<string>>;
  itemTotals: Map<number, { added: number; removed: number }>;
  trackedEdits: TrackedEdit[];
  turnFilesSnapshot: Map<number, readonly { path: string; code: string }[]>;
  finalTotals: Map<number, TurnTotals>;
}

const totalsPrefixCache = new WeakMap<readonly TimelineItem[], TotalsPrefixCache>();

function accumulateItemIntoTotals(
  item: TimelineItem,
  root: string | null,
  itemFiles: Map<number, Set<string>>,
  itemTotals: Map<number, { added: number; removed: number }>,
  trackedEdits: TrackedEdit[],
): number | null {
  if (item.kind !== "tool" || !isEditTool(item.name)) return null;
  trackedEdits.push({
    tool: item,
    name: item.name,
    status: item.status,
    approvalState: item.approval?.state,
    patch: item.patch,
    input: item.input,
  });
  if (!writes(stateOf(item))) return null;
  const path = toolPath(item);
  if (!path) return null;
  let t = itemTotals.get(item.turn);
  let set = itemFiles.get(item.turn);
  if (!t || !set) {
    t = { added: 0, removed: 0 };
    set = new Set<string>();
    itemTotals.set(item.turn, t);
    itemFiles.set(item.turn, set);
  }
  set.add(shortPath(path, root));
  const { added, removed } = lineCountsOf(item);
  t.added += added;
  t.removed += removed;
  return item.turn;
}

function snapshotTurnFiles(turnFiles: ThreadState["turnFiles"]): Map<number, readonly { path: string; code: string }[]> {
  const snap = new Map<number, readonly { path: string; code: string }[]>();
  for (const turnText in turnFiles) {
    const entry = turnFiles[Number(turnText)];
    if (entry && entry.moved.length > 0) {
      snap.set(Number(turnText), entry.moved);
    }
  }
  return snap;
}

function turnFilesUnchanged(
  snapshot: Map<number, readonly { path: string; code: string }[]>,
  turnFiles: ThreadState["turnFiles"],
): boolean {
  let count = 0;
  for (const turnText in turnFiles) {
    const entry = turnFiles[Number(turnText)];
    if (!entry || entry.moved.length === 0) continue;
    count += 1;
    if (snapshot.get(Number(turnText)) !== entry.moved) return false;
  }
  return count === snapshot.size;
}

function finalizeTurnTotals(
  itemFiles: Map<number, Set<string>>,
  itemTotals: Map<number, { added: number; removed: number }>,
  turnFiles: ThreadState["turnFiles"],
): Map<number, TurnTotals> {
  const totals = new Map<number, TurnTotals>();
  for (const [turn, t] of itemTotals) {
    const set = itemFiles.get(turn);
    totals.set(turn, { files: set ? set.size : 0, added: t.added, removed: t.removed });
  }
  for (const turnText in turnFiles) {
    const turn = Number(turnText);
    const moved = turnFiles[turn];
    if (!moved || !moved.moved.length) continue;
    const baseSet = itemFiles.get(turn);
    const merged = new Set<string>(baseSet);
    for (const m of moved.moved) merged.add(m.path);
    const existing = totals.get(turn);
    if (existing) {
      existing.files = merged.size;
    } else {
      totals.set(turn, { files: merged.size, added: 0, removed: 0 });
    }
  }
  return totals;
}

function trackedEditsUnchanged(edits: readonly TrackedEdit[]): boolean {
  for (let i = 0; i < edits.length; i++) {
    const e = edits[i]!;
    const t = e.tool;
    if (
      t.name !== e.name ||
      t.status !== e.status ||
      t.approval?.state !== e.approvalState ||
      t.patch !== e.patch ||
      t.input !== e.input
    ) {
      return false;
    }
  }
  return true;
}

/**
 * Every turn's footer totals in one pass over the thread, reusing immutable
 * prefix summaries when items append to the tail and falling back to full
 * recomputation on `TRIM_CHUNK` trims or edits to older items.
 */
export function allTurnTotals(state: ThreadState, root: string | null): Map<number, TurnTotals> {
  const items = state.items;
  const epoch = currentMutationEpoch(items);
  const cached = totalsPrefixCache.get(items);

  if (
    cached &&
    cached.root === root &&
    items.length >= cached.len &&
    (cached.len === 0 || (items[0] === cached.headRef && items[cached.len - 1] === cached.tailRef)) &&
    lowestMutatedIndexSince(items, cached.epoch) >= cached.len
  ) {
    const tfSame = turnFilesUnchanged(cached.turnFilesSnapshot, state.turnFiles);
    if (items.length === cached.len) {
      // Same length and no reducer mutation: verify direct external mutations (e.g. unit tests) on tracked edits.
      if (trackedEditsUnchanged(cached.trackedEdits)) {
        if (tfSame) return cached.finalTotals;
        cached.turnFilesSnapshot = snapshotTurnFiles(state.turnFiles);
        cached.finalTotals = finalizeTurnTotals(cached.itemFiles, cached.itemTotals, state.turnFiles);
        return cached.finalTotals;
      }
    } else {
      // Tail append only: process solely the newly appended items.
      let touchedTurn: number | null = null;
      let multipleTurns = false;
      for (let i = cached.len; i < items.length; i++) {
        const turn = accumulateItemIntoTotals(items[i]!, root, cached.itemFiles, cached.itemTotals, cached.trackedEdits);
        if (turn !== null) {
          if (touchedTurn === null) touchedTurn = turn;
          else if (touchedTurn !== turn) multipleTurns = true;
        }
      }
      cached.len = items.length;
      cached.headRef = items[0];
      cached.tailRef = items[items.length - 1];
      cached.epoch = epoch;

      if (tfSame && touchedTurn === null) {
        return cached.finalTotals;
      }
      if (tfSame && touchedTurn !== null && !multipleTurns) {
        const nextTotals = new Map(cached.finalTotals);
        const t = cached.itemTotals.get(touchedTurn)!;
        const baseSet = cached.itemFiles.get(touchedTurn);
        const moved = state.turnFiles[touchedTurn];
        let fileCount = baseSet ? baseSet.size : 0;
        if (moved && moved.moved.length > 0) {
          const merged = new Set<string>(baseSet);
          for (const m of moved.moved) merged.add(m.path);
          fileCount = merged.size;
        }
        nextTotals.set(touchedTurn, { files: fileCount, added: t.added, removed: t.removed });
        cached.finalTotals = nextTotals;
        return nextTotals;
      }
      cached.turnFilesSnapshot = snapshotTurnFiles(state.turnFiles);
      cached.finalTotals = finalizeTurnTotals(cached.itemFiles, cached.itemTotals, state.turnFiles);
      return cached.finalTotals;
    }
  }

  const itemFiles = new Map<number, Set<string>>();
  const itemTotals = new Map<number, { added: number; removed: number }>();
  const trackedEdits: TrackedEdit[] = [];
  for (let i = 0; i < items.length; i++) {
    accumulateItemIntoTotals(items[i]!, root, itemFiles, itemTotals, trackedEdits);
  }
  const turnFilesSnapshot = snapshotTurnFiles(state.turnFiles);
  const finalTotals = finalizeTurnTotals(itemFiles, itemTotals, state.turnFiles);
  totalsPrefixCache.set(items, {
    root,
    len: items.length,
    headRef: items[0],
    tailRef: items[items.length - 1],
    epoch,
    itemFiles,
    itemTotals,
    trackedEdits,
    turnFilesSnapshot,
    finalTotals,
  });
  return finalTotals;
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
