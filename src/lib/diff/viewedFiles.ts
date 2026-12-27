// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Persisted "Viewed" file tracking for DiffViewer & DiffFileRail, plus fast
 * unviewed traversal (`]f` / `[f`).
 *
 * Scoped by `(repo, commit, compareBase, staged)` so switching tabs or
 * reopening a diff remembers which files have already been reviewed. A mark in
 * the working tree is for the content that was viewed, so an edited file has to
 * be viewed again.
 */

import { writable } from "svelte/store";
import { entryKey, type FileRail, type RailEntry } from "./fileRail";
import type { DiffOutline } from "./outline";
import { shownIndexId } from "./patchBuilder";
import type { AnnotatedDiffLine } from "./wordDiff";

const STORAGE_KEY = "waylode.diff.viewed-files.v1";
const MAX_SCOPES = 64;

/** The viewed paths of each scope, as readers of the store see them. */
type ViewedRecord = Record<string, string[]>;

/**
 * One file marked viewed, and which content that was. `id` is "" when it is
 * not known: a mark from before marks had one, or a diff that does not say.
 * A mark whose file has other content now is `stale`: it does not count, but
 * counts again if the file goes back to what was viewed.
 */
interface ViewedMark {
  path: string;
  id: string;
  stale: boolean;
}

type MarkRecord = Record<string, ViewedMark[]>;

/** A stored mark is a bare path, or `[path, id]`, or `[path, id, 1]` when stale. */
function readMark(value: unknown): ViewedMark | null {
  if (typeof value === "string") return value ? { path: value, id: "", stale: false } : null;
  if (!Array.isArray(value)) return null;
  const [path, id, stale] = value as unknown[];
  if (typeof path !== "string" || !path) return null;
  return typeof id === "string" && id ? { path, id, stale: stale === 1 } : { path, id: "", stale: false };
}

function writeMark(mark: ViewedMark): string | (string | number)[] {
  if (!mark.id) return mark.path;
  return mark.stale ? [mark.path, mark.id, 1] : [mark.path, mark.id];
}

function readStorage(): MarkRecord {
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: MarkRecord = {};
    for (const [scope, marks] of Object.entries(parsed as Record<string, unknown>)) {
      if (Array.isArray(marks)) {
        out[scope] = marks.map(readMark).filter((mark): mark is ViewedMark => mark !== null);
      }
    }
    return out;
  } catch {
    return {};
  }
}

function writeStorage(record: MarkRecord): void {
  try {
    const entries = Object.entries(record).slice(-MAX_SCOPES);
    globalThis.localStorage?.setItem(
      STORAGE_KEY,
      JSON.stringify(Object.fromEntries(entries.map(([scope, marks]) => [scope, marks.map(writeMark)]))),
    );
  } catch {
    /* storage unavailable or quota exceeded: keep in-memory state */
  }
}

function viewedPaths(marks: readonly ViewedMark[] | undefined): string[] {
  return (marks ?? []).filter((mark) => !mark.stale).map((mark) => mark.path);
}

function viewedRecord(record: MarkRecord): ViewedRecord {
  return Object.fromEntries(Object.entries(record).map(([scope, marks]) => [scope, viewedPaths(marks)]));
}

/** Git abbreviates an object id, and may use more digits as the repository grows. */
function sameId(a: string, b: string): boolean {
  return a.startsWith(b) || b.startsWith(a);
}

/** A short digest of `rows`, for content Git gave no id for. */
function digestRows(lines: readonly AnnotatedDiffLine[], from: number, to: number): string {
  let a = 0x811c9dc5;
  let b = 0x9e3779b9;
  const mix = (code: number) => {
    a = Math.imul(a ^ code, 0x01000193);
    b = Math.imul(b ^ code, 0x85ebca6b) + a;
  };
  for (let i = from; i < to; i += 1) {
    const { content } = lines[i];
    for (let at = 0; at < content.length; at += 1) mix(content.charCodeAt(at));
    mix(10);
  }
  return `text:${(a >>> 0).toString(16)}-${(b >>> 0).toString(16)}`;
}

/**
 * Which content of each file a diff shows: the new side's id off its
 * `index a..b` line, which stays the same however the diff is drawn (ignoring
 * whitespace, more context). An untracked file's diff has no such line but
 * holds the whole file, so its rows stand in. Any other file is left out.
 */
export function shownContentIds(
  lines: readonly AnnotatedDiffLine[],
  outline: DiffOutline,
): Map<string, string> {
  const ids = new Map<string, string>();
  for (const section of outline.files) {
    if (!section.path) continue;
    const bodyStart = section.hunks[0]?.index ?? section.end;
    let id = shownIndexId(lines.slice(section.index, bodyStart), false);
    if (!id && section.created && bodyStart < section.end) id = digestRows(lines, bodyStart, section.end);
    if (id) ids.set(section.path, id);
  }
  return ids;
}

function createViewedFilesStore() {
  let state: MarkRecord = readStorage();
  const { subscribe, set } = writable<ViewedRecord>(viewedRecord(state));

  function commit(next: MarkRecord) {
    state = next;
    writeStorage(next);
    set(viewedRecord(next));
  }

  return {
    subscribe,
    getSet(scopeKey: string): Set<string> {
      return new Set(viewedPaths(state[scopeKey]));
    },
    /** Paths in `scopeKey` that were previously marked viewed but whose content id changed. */
    getStaleSet(scopeKey: string): Set<string> {
      return new Set((state[scopeKey] ?? []).filter((mark) => mark.stale).map((mark) => mark.path));
    },
    /** `id` names the content that was viewed (see {@link shownContentIds}); "" when it is not known. */
    setViewed(scopeKey: string, path: string, viewed: boolean, id = ""): Set<string> {
      if (!scopeKey || !path) return this.getSet(scopeKey);
      const marks = (state[scopeKey] ?? []).filter((mark) => mark.path !== path);
      if (viewed) marks.push({ path, id, stale: false });
      const next = { ...state };
      // Re-insert at tail for simple LRU retention when capped at MAX_SCOPES.
      delete next[scopeKey];
      if (marks.length > 0) next[scopeKey] = marks;
      commit(next);
      return this.getSet(scopeKey);
    },
    /**
     * Compares a scope's marks with the content now on screen: a file edited
     * since it was viewed is unviewed again. Files that are not on screen keep
     * their marks. A mark without an id takes the one on screen, since nothing
     * says what it was made on.
     */
    reconcile(scopeKey: string, ids: ReadonlyMap<string, string>): void {
      const marks = state[scopeKey];
      if (!marks) return;
      let changed = false;
      const next = marks.map((mark) => {
        const shown = ids.get(mark.path);
        if (!shown) return mark;
        const stale = mark.id !== "" && !sameId(mark.id, shown);
        if (mark.id !== "" && stale === mark.stale) return mark;
        changed = true;
        return { path: mark.path, id: mark.id || shown, stale };
      });
      if (changed) commit({ ...state, [scopeKey]: next });
    },
    /** Moves the marks kept under `oldKey` to `scopeKey`, unless that has marks of its own. */
    adoptScope(scopeKey: string, oldKey: string): void {
      if (scopeKey === oldKey || state[scopeKey]?.length || !state[oldKey]?.length) return;
      const next = { ...state };
      delete next[oldKey];
      // An empty entry would keep its old place in the retention order.
      delete next[scopeKey];
      next[scopeKey] = state[oldKey];
      commit(next);
    },
    clearScope(scopeKey: string): void {
      if (!(scopeKey in state)) return;
      const next = { ...state };
      delete next[scopeKey];
      commit(next);
    },
    reloadForTest(): void {
      state = readStorage();
      set(viewedRecord(state));
    },
  };
}

export const viewedFilesStore = createViewedFilesStore();

/**
 * Returns the next or previous unviewed entry in `rail`, wrapping around once
 * if needed so `]f` / `[f` can always jump to remaining unviewed work.
 * Returns `null` when every entry in `rail` is already viewed.
 */
export function stepUnviewedFile(
  rail: FileRail,
  currentPath: string | null,
  currentIsStaged: boolean,
  viewedPaths: ReadonlySet<string>,
  delta: 1 | -1,
): RailEntry | null {
  const entries = rail.entries;
  if (entries.length === 0) return null;

  const isUnviewed = (entry: RailEntry) => !viewedPaths.has(entry.path);
  if (!entries.some(isUnviewed)) return null;

  const currentKey =
    currentPath !== null
      ? entryKey({
          path: currentPath,
          isStaged: rail.source === "worktree" ? currentIsStaged : false,
        })
      : null;

  const currentIdx = currentKey
    ? entries.findIndex((entry) => entryKey(entry) === currentKey)
    : -1;

  if (currentIdx < 0) {
    if (delta === 1) return entries.find(isUnviewed) ?? null;
    for (let i = entries.length - 1; i >= 0; i -= 1) {
      if (isUnviewed(entries[i])) return entries[i];
    }
    return null;
  }

  for (let step = 1; step <= entries.length; step += 1) {
    const idx = (currentIdx + delta * step + entries.length) % entries.length;
    const candidate = entries[idx];
    if (candidate && isUnviewed(candidate)) {
      if (idx === currentIdx && entries.filter(isUnviewed).length === 1) return null;
      return candidate;
    }
  }
  return null;
}
