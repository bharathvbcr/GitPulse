// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Remembering the splits a restart could not put back.
 *
 * After a restart the sessions of a saved split are gone, its panes find
 * nothing to attach to, and the next write of the dock's state replaced the
 * layout with the fresh shell's. The splits that lost their terminals are kept
 * beside the live layout instead (a `lost` field in the same storage value),
 * so the split layouts menu can offer to open them again.
 *
 * What is kept is what a new pane needs and no more: the kind of session, a
 * saved launcher's id and label, a name the person typed, the pin, and a
 * file's path. Never terminal output, a snippet's text, a title an agent set,
 * a session id or a page's address. It expires after `LOST_SPLIT_DAYS`.
 *
 * Pure, like `reloadRestore`: the panel's `$effect`s do not run under vitest.
 */

import { leafPaneIds, parsePersistedSplitWorkspace, remapSplitTree, type PersistedSplitLeafMeta, type SplitGroup } from "./splitTree";
import { LAUNCHERS, launcherLabel, type CustomLauncherRef, type LauncherKind, type TabState } from "./tabs";

export const LOST_SPLIT_DAYS = 14;
const LOST_SPLIT_MS = LOST_SPLIT_DAYS * 24 * 60 * 60 * 1000;
const MAX_LOST_GROUPS = 8;

/** What a lost pane is reopened from. */
export interface LostLeaf {
  readonly launcher: LauncherKind | "file" | "browser";
  readonly customLauncher?: CustomLauncherRef;
  /** Only a name the person typed. */
  readonly name?: string;
  readonly userNamed?: true;
  readonly pinned?: boolean;
  readonly filePath?: string;
  /** The checkout `filePath` is in, when it is not this repository's. */
  readonly checkout?: string;
}

export interface LostSplits {
  readonly savedAt: number;
  readonly groups: readonly SplitGroup[];
  readonly leaves: Readonly<Record<string, LostLeaf>>;
}

function isTerminal(launcher: string): launcher is LauncherKind {
  return LAUNCHERS.some((entry) => entry.kind === launcher);
}

/** A pane's record cut down to what is kept, or null for one that is not reopened. */
function lostLeaf(meta: PersistedSplitLeafMeta | undefined): LostLeaf | null {
  // A snippet without its text is an empty pane, and an agent's child terminal
  // was opened by its agent, not by the person.
  if (!meta || meta.snippet || meta.parentSessionId) return null;
  const { launcher } = meta;
  if (!isTerminal(launcher) && launcher !== "file" && launcher !== "browser") return null;
  return {
    launcher,
    ...(launcher === "shell" && meta.customLauncher
      ? { customLauncher: { id: meta.customLauncher.id, label: meta.customLauncher.label } }
      : {}),
    ...(meta.userNamed && meta.name ? { name: meta.name, userNamed: true as const } : {}),
    ...(meta.pinned ? { pinned: true } : {}),
    ...(launcher === "file" && meta.filePath
      ? { filePath: meta.filePath, ...(meta.checkout ? { checkout: meta.checkout } : {}) }
      : {}),
  };
}

function expired(savedAt: number, now: number): boolean {
  // A clock that was ahead must not keep it for longer.
  return Math.abs(now - savedAt) > LOST_SPLIT_MS;
}

/** Builds the record from groups and full leaves; null when no split is left. */
function buildLost(
  groups: readonly SplitGroup[],
  metaOf: (paneId: string) => LostLeaf | null,
  savedAt: number,
): LostSplits | null {
  const kept: SplitGroup[] = [];
  const leaves: Record<string, LostLeaf> = {};
  for (const group of groups) {
    if (kept.length >= MAX_LOST_GROUPS) break;
    const known = new Map<string, LostLeaf>();
    for (const id of leafPaneIds(group.tree)) {
      const leaf = metaOf(id);
      if (leaf) known.set(id, leaf);
    }
    const tree = remapSplitTree(group.tree, new Map([...known.keys()].map((id) => [id, id])));
    if (!tree || tree.kind !== "branch") continue;
    const ids = leafPaneIds(tree);
    if (!ids.some((id) => isTerminal(known.get(id)!.launcher))) continue;
    for (const id of ids) leaves[id] = known.get(id)!;
    kept.push({ id: group.id, tree, ...(group.name ? { name: group.name } : {}) });
  }
  return kept.length > 0 ? { savedAt, groups: kept, leaves } : null;
}

/**
 * The saved splits whose terminals did not come back. `paneIdMap` maps each
 * saved pane to the tab it got. When some of a split's terminals did come back
 * they still have their panes, so only the ones that did not are kept, and
 * only when they are still a split among themselves.
 */
export function captureLostGroups(
  workspace: { readonly groups: readonly SplitGroup[]; readonly leaves: Record<string, PersistedSplitLeafMeta> },
  paneIdMap: ReadonlyMap<string, string>,
  now: number = Date.now(),
): LostSplits | null {
  const terminal = (id: string) => isTerminal(workspace.leaves[id]?.launcher ?? "");
  const wanted = new Set<string>();
  const groups = workspace.groups.filter((group) => {
    const ids = leafPaneIds(group.tree);
    if (!ids.some((id) => terminal(id) && workspace.leaves[id].backendSessionId && !paneIdMap.has(id))) return false;
    const someCameBack = ids.some((id) => terminal(id) && paneIdMap.has(id));
    for (const id of ids) if (someCameBack ? terminal(id) && !paneIdMap.has(id) : true) wanted.add(id);
    return true;
  });
  return buildLost(groups, (id) => (wanted.has(id) ? lostLeaf(workspace.leaves[id]) : null), now);
}

/** Reads `lost` back from the saved value. Malformed or expired is null. */
export function parseLostGroups(raw: string | null | undefined, now: number = Date.now()): LostSplits | null {
  if (!raw) return null;
  let value: unknown;
  try {
    value = (JSON.parse(raw) as { lost?: unknown } | null)?.lost;
  } catch {
    return null;
  }
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const { savedAt, groups, leaves } = value as Record<string, unknown>;
  if (typeof savedAt !== "number" || !Number.isFinite(savedAt) || expired(savedAt, now)) return null;
  // The split parser checks the trees and the leaves as it does the live layout's.
  const parsed = parsePersistedSplitWorkspace(JSON.stringify({ version: 3, activeGroupId: null, groups, leaves }));
  return parsed ? buildLost(parsed.groups, (id) => lostLeaf(parsed.leaves[id]), savedAt) : null;
}

/**
 * Adds `lost` to the value about to be saved, so a write of the live layout
 * does not erase it. With nothing lost, or once it has expired, the value is
 * what it would have been without it.
 */
export function composeWithLost(payload: string | null, lost: LostSplits | null, now: number = Date.now()): string | null {
  if (!lost || lost.groups.length === 0 || expired(lost.savedAt, now)) return payload;
  let base: Record<string, unknown> = { version: 3, activeGroupId: null, groups: [], leaves: {} };
  try {
    const parsed: unknown = payload ? JSON.parse(payload) : null;
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) base = parsed as Record<string, unknown>;
  } catch {
    /* written by this page, so it parses; a groupless value is the safe reading of one that does not */
  }
  return JSON.stringify({ ...base, lost });
}

/** `lost` without one split: it was opened again, or the person had it forgotten. */
export function withoutLostGroup(lost: LostSplits | null, groupId: string): LostSplits | null {
  if (!lost) return null;
  const groups = lost.groups.filter((group) => group.id !== groupId);
  if (groups.length === 0) return null;
  const used = new Set(groups.flatMap((group) => leafPaneIds(group.tree)));
  return { ...lost, groups, leaves: Object.fromEntries(Object.entries(lost.leaves).filter(([id]) => used.has(id))) };
}

/** What a lost split held, for example "Claude, 2 shells". */
export function describeLost(lost: LostSplits, group: SplitGroup): string {
  const counts = new Map<string, number>();
  for (const id of leafPaneIds(group.tree)) {
    const leaf = lost.leaves[id];
    if (!leaf) continue;
    const label =
      leaf.launcher === "file" || leaf.launcher === "browser" || (leaf.launcher === "shell" && !leaf.customLauncher)
        ? { file: "file", browser: "page", shell: "shell" }[leaf.launcher]
        : (leaf.customLauncher?.label ?? launcherLabel(leaf.launcher));
    counts.set(label, (counts.get(label) ?? 0) + 1);
  }
  const plain = new Set(["file", "page", "shell"]);
  const what = [...counts].map(([label, n]) => (n === 1 ? label : plain.has(label) ? `${n} ${label}s` : `${n} ${label}`)).join(", ");
  return group.name ? `${group.name} (${what})` : what;
}

/** What opening a lost split again leaves out, for the row that offers it. */
export function lostGroupNote(lost: LostSplits, group: SplitGroup): string {
  const leaves = leafPaneIds(group.tree).map((id) => lost.leaves[id]);
  return [
    ...(leaves.some((leaf) => leaf.customLauncher || (isTerminal(leaf.launcher) && leaf.launcher !== "shell"))
      ? ["Agents start fresh; earlier conversations are not resumed."]
      : []),
    ...(leaves.some((leaf) => leaf.launcher === "browser") ? ["Pages are not restored."] : []),
  ].join(" ");
}

/** Only plain shells and files may open with nobody asking: an agent spends, a saved launcher runs a command. */
export function opensByItself(lost: LostSplits, group: SplitGroup): boolean {
  return leafPaneIds(group.tree).every((id) => {
    const leaf = lost.leaves[id];
    return leaf.launcher === "file" || (leaf.launcher === "shell" && !leaf.customLauncher);
  });
}

/**
 * The open file tabs a lost split may take back instead of opening the file
 * again: the restore opened them, and the live split they are in, if any, has
 * no terminal of its own.
 */
export function reusableFileTabs(state: TabState, liveGroups: readonly SplitGroup[]): (leaf: LostLeaf) => string[] {
  const launcherOf = new Map(state.tabs.map((tab) => [tab.id, tab.launcher]));
  const inTerminalSplit = new Set(
    liveGroups
      .map((group) => leafPaneIds(group.tree))
      .filter((ids) => ids.some((id) => isTerminal(launcherOf.get(id) ?? "")))
      .flat(),
  );
  return (leaf) =>
    leaf.launcher !== "file" || !leaf.filePath
      ? []
      : state.tabs
          .filter(
            (tab) =>
              tab.launcher === "file" &&
              !tab.snippet &&
              !tab.folderMode &&
              !inTerminalSplit.has(tab.id) &&
              tab.filePath === leaf.filePath &&
              (tab.checkout ?? null) === (leaf.checkout ?? null),
          )
          .map((tab) => tab.id);
}

export interface ReopenPane {
  readonly leafId: string;
  readonly leaf: LostLeaf;
  /** An open file tab to use, instead of opening one. */
  readonly reuseTabId: string | null;
}

export type ReopenPlan =
  | { readonly ok: true; readonly panes: readonly ReopenPane[] }
  | { readonly ok: false; readonly reason: "launcher"; readonly label: string }
  /** The first kind of pane there is no room for (or that this computer cannot show). */
  | { readonly ok: false; readonly reason: "tabs" | "sessions" | "browser" };

/** The panes to open, in tree order, or why none is: a split opens whole or not at all. */
export function planReopen(
  lost: LostSplits,
  group: SplitGroup,
  budget: {
    /** Tabs the strip can still take. */
    readonly tabs: number;
    /** Terminal sessions that can still start. */
    readonly sessions: number;
    readonly browser: boolean;
    /** Ids of the saved launchers Settings has. */
    readonly launchers: ReadonlySet<string>;
    readonly reusable: (leaf: LostLeaf) => readonly string[];
  },
): ReopenPlan {
  const taken = new Set<string>();
  const panes: ReopenPane[] = [];
  let tabs = 0;
  let sessions = 0;
  for (const leafId of leafPaneIds(group.tree)) {
    const leaf = lost.leaves[leafId];
    if (leaf.customLauncher && !budget.launchers.has(leaf.customLauncher.id)) {
      return { ok: false, reason: "launcher", label: leaf.customLauncher.label };
    }
    if (leaf.launcher === "browser" && !budget.browser) return { ok: false, reason: "browser" };
    const reuseTabId = budget.reusable(leaf).find((id) => !taken.has(id)) ?? null;
    if (reuseTabId) taken.add(reuseTabId);
    else {
      tabs += 1;
      if (isTerminal(leaf.launcher)) sessions += 1;
    }
    panes.push({ leafId, leaf, reuseTabId });
  }
  if (tabs > budget.tabs) return { ok: false, reason: "tabs" };
  if (sessions > budget.sessions) return { ok: false, reason: "sessions" };
  return { ok: true, panes };
}
