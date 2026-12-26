// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { FileHistoryEntry } from "./types";

/**
 * What the History panel draws and how it steps, with no component and no IPC.
 * Entries are newest first; "older" is towards the end of the list.
 */

/** A commit appears once per path, so this names one version of the file. */
export function entryKey(entry: Pick<FileHistoryEntry, "commit_id" | "path">): string {
  return `${entry.commit_id}\u0000${entry.path}`;
}

export function indexOfEntry(entries: readonly FileHistoryEntry[], entry: FileHistoryEntry | null): number {
  if (!entry) return -1;
  const key = entryKey(entry);
  return entries.findIndex((candidate) => entryKey(candidate) === key);
}

export function shortId(commitId: string): string {
  return commitId.slice(0, 7);
}

/** The version this one was made from: the commit's first parent, under the name the file had there. */
export function previousVersion(entry: FileHistoryEntry): { revision: string; path: string } | null {
  if (entry.change === "added") return null;
  return { revision: `${entry.commit_id}^`, path: entry.previous_path ?? entry.path };
}

/** "Version 3 of 40+": the plus says older commits are not loaded yet. Null when the list does not hold it. */
export function versionLabel(index: number, loaded: number, hasMore: boolean): string | null {
  return index < 0 ? null : `Version ${index + 1} of ${loaded}${hasMore ? "+" : ""}`;
}

export type HistoryStep = { to: "entry"; entry: FileHistoryEntry } | { to: "current" } | { to: "load" };

/**
 * Where Older (1) or Newer (-1) leads from the shown version, null for the
 * current file. The newest commit is the first step back, even when the file
 * has not changed since: its change is worth a look and the way back is the same.
 */
export function historyStep(
  entries: readonly FileHistoryEntry[],
  shown: FileHistoryEntry | null,
  delta: 1 | -1,
  hasMore: boolean,
): HistoryStep | null {
  const at = shown ? indexOfEntry(entries, shown) : -1;
  // A version the list no longer holds (history was rewritten) has no neighbours in it.
  if (shown && at < 0) return delta < 0 ? { to: "current" } : null;
  const next = at + delta;
  if (next === -1) return { to: "current" };
  if (next < -1) return null;
  if (next < entries.length) return { to: "entry", entry: entries[next] };
  return hasMore ? { to: "load" } : null;
}

export function filterEntries(entries: readonly FileHistoryEntry[], query: string): readonly FileHistoryEntry[] {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return entries;
  return entries.filter((entry) => {
    const text = `${entry.summary}\n${entry.author}\n${entry.commit_id}\n${entry.path}\n${entry.previous_path ?? ""}`.toLowerCase();
    return words.every((word) => text.includes(word));
  });
}

export type HistoryRow =
  | { kind: "uncommitted"; key: string }
  | { kind: "day"; key: string; label: string }
  | { kind: "commit"; key: string; entry: FileHistoryEntry }
  /** Under the commit that gave the file its newer name. */
  | { kind: "rename"; key: string; from: string; to: string; copied: boolean }
  /** Older commits exist past the loaded ones. */
  | { kind: "more"; key: string };

export function buildHistoryRows(
  entries: readonly FileHistoryEntry[],
  options: { uncommitted: boolean; hasMore: boolean; now?: number },
): HistoryRow[] {
  const rows: HistoryRow[] = [];
  if (options.uncommitted) rows.push({ kind: "uncommitted", key: "uncommitted" });
  const now = options.now ?? Date.now();
  let day = "";
  for (const entry of entries) {
    const key = entryKey(entry);
    const label = dayLabel(entry.timestamp * 1000, now);
    if (label !== day) {
      day = label;
      // Author dates need not descend, so a day can come up twice.
      rows.push({ kind: "day", key: `day\u0000${key}`, label });
    }
    rows.push({ kind: "commit", key, entry });
    if (entry.previous_path && entry.previous_path !== entry.path) {
      rows.push({
        kind: "rename",
        key: `rename\u0000${key}`,
        from: entry.previous_path,
        to: entry.path,
        copied: entry.change === "copied",
      });
    }
  }
  if (options.hasMore) rows.push({ kind: "more", key: "more" });
  return rows;
}

/** Local calendar day, with the year only when it is not this one. */
export function dayLabel(epochMs: number, now: number): string {
  if (!Number.isFinite(epochMs) || epochMs <= 0) return "Unknown date";
  const date = new Date(epochMs);
  const today = new Date(now);
  const daysAgo = Math.round(
    (Date.UTC(today.getFullYear(), today.getMonth(), today.getDate()) -
      Date.UTC(date.getFullYear(), date.getMonth(), date.getDate())) / 86_400_000,
  );
  if (daysAgo === 0) return "Today";
  if (daysAgo === 1) return "Yesterday";
  return date.toLocaleDateString(undefined, {
    weekday: "short",
    day: "numeric",
    month: "long",
    ...(date.getFullYear() === today.getFullYear() ? {} : { year: "numeric" }),
  });
}

export function dateTimeLabel(epochMs: number): string {
  if (!Number.isFinite(epochMs) || epochMs <= 0) return "unknown date";
  return new Date(epochMs).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

/** How far around a line its twin in the other version is looked for. */
const NEAR_LINES = 400;

/**
 * The line of `to` a reader at `line` of `from` should land on: the nearest
 * one with the same text, tried first for the line itself and then for the
 * lines just below it, so a blank or changed top line does not lose the place.
 */
export function nearestLine(from: readonly string[], to: readonly string[], line: number): number {
  const last = Math.max(0, to.length - 1);
  for (let ahead = 0; ahead < 8 && line + ahead < from.length; ahead += 1) {
    const text = from[line + ahead].trim();
    // A brace or an empty line is everywhere and says nothing about the place.
    if (text.length < 4) continue;
    for (let away = 0; away <= NEAR_LINES; away += 1) {
      for (const at of away === 0 ? [line + ahead] : [line + ahead - away, line + ahead + away]) {
        if (at >= 0 && at <= last && to[at].trim() === text) return Math.max(0, at - ahead);
      }
    }
  }
  return Math.min(Math.max(0, line), last);
}
