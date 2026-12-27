// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Open editor files survive quitting the app.
 *
 * Draft text does not: conflict drafts have their own store, and every other
 * unsaved buffer is discarded on purpose. What comes back is which files were
 * open, which one was the preview tab, and which one was active.
 *
 * A save that shrinks the list only sticks when the caller passes `commit`.
 * Preview and activation writes do not, so a partial snapshot cannot close
 * files the user still had open.
 *
 * A record is a flat list of files (`tabs`, `active`), which is all it ever was
 * before editor groups. It still is: a repository with several groups, or a
 * diff tab, adds `groups` beside the flat list, so blobs from before groups
 * read as one group and an older build still finds every open file.
 */

import { formatPathParts } from "./formatPath";
import { browserStorage, type StorageLike } from "../repos/persist";
import { editorTabKey, type EditorTab, type EditorTabState } from "./editorTabs";
import { EDITOR_GROUP_IDS, MAX_EDITOR_GROUPS, singleEditorGroup, type EditorGroupsState } from "./editorGroups";

export const EDITOR_TAB_STORAGE_KEY = "gitpulse_editor_tabs_v1";
/** Tabs remembered per group; a save says how many it left out. */
export const MAX_EDITOR_TABS = 40;
export const MAX_EDITOR_REPOS = 24;

const MAX_PATH = 1024;
const CONTROL = /[\u0000-\u001F\u007F]/;

export interface PersistedEditorTab {
  path: string;
  preview: boolean;
  kind?: "diff";
}

interface PersistedEditorGroup {
  tabs: PersistedEditorTab[];
  /** Index into `tabs`. */
  active: number;
  size: number;
}

interface PersistedEditorRepo {
  epoch: number;
  /** Every open file once, whichever group it is in. */
  tabs: PersistedEditorTab[];
  active: string | null;
  groups?: PersistedEditorGroup[];
  /** Index into `groups`. */
  activeGroup?: number;
}

interface EditorBlob {
  version: 1;
  repos: Record<string, PersistedEditorRepo>;
}

function emptyBlob(): EditorBlob {
  return { version: 1, repos: {} };
}

function cleanPath(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const path = value.replace(/\\/g, "/").trim();
  if (!path || path.length > MAX_PATH || CONTROL.test(path)) return null;
  if (path.startsWith("/") || path.split("/").includes("..")) return null;
  return path;
}

/** Repository keys are absolute paths; file paths inside a repo are not. */
function repoKey(value: string): string | null {
  if (!value || value.length > MAX_PATH || CONTROL.test(value)) return null;
  return value.replace(/\\/g, "/");
}

/** The usable tabs of a stored list, each once. `kinds` keeps diff tabs; the flat list holds files only. */
function cleanTabs(value: unknown, kinds: boolean, limit: number): PersistedEditorTab[] {
  const tabs: PersistedEditorTab[] = [];
  const seen = new Set<string>();
  if (!Array.isArray(value)) return tabs;
  for (const item of value) {
    if (!item || typeof item !== "object") continue;
    const path = cleanPath((item as { path?: unknown }).path);
    if (!path) continue;
    const diff = (item as { kind?: unknown }).kind === "diff";
    if (diff && !kinds) continue;
    const tab: PersistedEditorTab = { path, preview: (item as { preview?: unknown }).preview === true };
    if (diff) tab.kind = "diff";
    const key = editorTabKey(tab);
    if (seen.has(key)) continue;
    seen.add(key);
    tabs.push(tab);
    if (tabs.length >= limit) break;
  }
  return tabs;
}

function cleanGroups(value: unknown): PersistedEditorGroup[] {
  if (!Array.isArray(value)) return [];
  const groups: PersistedEditorGroup[] = [];
  for (const item of value) {
    if (!item || typeof item !== "object") continue;
    const raw = item as { tabs?: unknown; active?: unknown; size?: unknown };
    const tabs = cleanTabs(raw.tabs, true, MAX_EDITOR_TABS);
    if (tabs.length === 0) continue;
    const active = typeof raw.active === "number" && Number.isInteger(raw.active) && tabs[raw.active] ? raw.active : 0;
    const size = typeof raw.size === "number" && raw.size > 0 && raw.size <= 1 ? raw.size : 1 / MAX_EDITOR_GROUPS;
    groups.push({ tabs, active, size });
    if (groups.length >= MAX_EDITOR_GROUPS) break;
  }
  return groups;
}

const MAX_FLAT_TABS = MAX_EDITOR_TABS * MAX_EDITOR_GROUPS;

function readBlob(storage: StorageLike): EditorBlob {
  try {
    const parsed: unknown = JSON.parse(storage.getItem(EDITOR_TAB_STORAGE_KEY) ?? "");
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return emptyBlob();
    const repos = (parsed as { repos?: unknown }).repos;
    if (!repos || typeof repos !== "object" || Array.isArray(repos)) return emptyBlob();
    const out = emptyBlob();
    for (const [repo, raw] of Object.entries(repos as Record<string, unknown>)) {
      const repoPath = repoKey(repo);
      if (!repoPath || !raw || typeof raw !== "object" || Array.isArray(raw)) continue;
      const record = raw as { epoch?: unknown; tabs?: unknown; active?: unknown; groups?: unknown; activeGroup?: unknown };
      const tabs = cleanTabs(record.tabs, false, MAX_FLAT_TABS);
      const groups = cleanGroups(record.groups);
      const active = cleanPath(record.active);
      const epoch = typeof record.epoch === "number" && Number.isInteger(record.epoch) && record.epoch >= 0
        ? record.epoch
        : 0;
      out.repos[repoPath] = {
        epoch,
        tabs,
        active: active && tabs.some((tab) => tab.path === active) ? active : tabs[0]?.path ?? null,
        ...(groups.length > 0
          ? {
              groups,
              activeGroup:
                typeof record.activeGroup === "number" && groups[record.activeGroup] ? record.activeGroup : 0,
            }
          : {}),
      };
    }
    return out;
  } catch {
    return emptyBlob();
  }
}

/** Tabs as the strip holds them, with at most one preview among them. */
function toTabs(stored: readonly PersistedEditorTab[]): EditorTab[] {
  let previewSeen = false;
  return stored.map((tab) => {
    const preview = tab.preview && !previewSeen;
    if (preview) previewSeen = true;
    const name = formatPathParts(tab.path).name;
    return tab.kind === "diff" ? { path: tab.path, name, preview, kind: "diff" } : { path: tab.path, name, preview };
  });
}

/** Every open file of a repository as one list, whichever group it is in. */
export function loadPersistedEditorTabs(
  repo: string,
  storage: StorageLike | null = browserStorage(),
): EditorTabState | null {
  const key = repoKey(repo);
  if (!storage || !key) return null;
  const record = readBlob(storage).repos[key];
  if (!record || record.tabs.length === 0) return null;
  return { tabs: toTabs(record.tabs), active: record.active };
}

/** The editor groups of a repository; one group for a record written before groups existed. */
export function loadPersistedEditorGroups(
  repo: string,
  storage: StorageLike | null = browserStorage(),
): EditorGroupsState | null {
  const key = repoKey(repo);
  if (!storage || !key) return null;
  const record = readBlob(storage).repos[key];
  if (!record?.groups) {
    const flat = loadPersistedEditorTabs(repo, storage);
    return flat ? singleEditorGroup(flat) : null;
  }
  const total = record.groups.reduce((sum, group) => sum + group.size, 0);
  const groups = record.groups.map((group, index) => {
    const tabs = toTabs(group.tabs);
    return { id: EDITOR_GROUP_IDS[index], tabs: { tabs, active: editorTabKey(tabs[group.active]) }, size: group.size / total };
  });
  return { groups, activeId: groups[record.activeGroup ?? 0].id };
}

export interface SavedEditorGroups {
  saved: boolean;
  /** Tabs past `MAX_EDITOR_TABS` in their group, or with a path that cannot be stored: open now, not after a restart. */
  omitted: number;
}

/**
 * @param commit when true, a list with fewer files replaces the saved one.
 * Otherwise a save that would lose a file, from every group at once, is
 * ignored and the saved files stay open.
 */
export function savePersistedEditorGroups(
  repo: string,
  state: EditorGroupsState,
  commit: boolean,
  storage: StorageLike | null = browserStorage(),
): SavedEditorGroups {
  const key = repoKey(repo);
  if (!storage || !key) return { saved: false, omitted: 0 };
  const blob = readBlob(storage);
  const previous = blob.repos[key];
  let omitted = 0;
  const groups: PersistedEditorGroup[] = [];
  let activeGroup = 0;
  let activeFile: string | null = null;
  for (const group of state.groups) {
    const tabs = cleanTabs(group.tabs.tabs, true, MAX_EDITOR_TABS);
    omitted += group.tabs.tabs.length - tabs.length;
    if (tabs.length === 0) continue;
    const active = Math.max(0, tabs.findIndex((tab) => editorTabKey(tab) === group.tabs.active));
    if (group.id === state.activeId) {
      activeGroup = groups.length;
      if (tabs[active].kind !== "diff") activeFile = tabs[active].path;
    }
    groups.push({ tabs, active, size: group.size });
  }
  // A file in two groups is a preview in the flat list only when it is one in both.
  const files = new Map<string, PersistedEditorTab>();
  for (const tab of groups.flatMap((group) => group.tabs)) {
    if (tab.kind === "diff") continue;
    files.set(tab.path, { path: tab.path, preview: tab.preview && (files.get(tab.path)?.preview ?? true) });
  }
  const kept = new Set([...files.keys(), ...groups.flatMap((group) => group.tabs.map(editorTabKey))]);
  const before = [...(previous?.tabs ?? []), ...(previous?.groups ?? []).flatMap((group) => group.tabs)];
  const lost = before.some((tab) => !kept.has(editorTabKey(tab)));
  if (lost && !commit) return { saved: false, omitted };
  const flat = [...files.values()];
  const plain = groups.length <= 1 && flat.length === (groups[0]?.tabs.length ?? 0);
  delete blob.repos[key];
  blob.repos[key] = {
    epoch: (previous?.epoch ?? 0) + (lost ? 1 : 0),
    tabs: flat,
    active: activeFile ?? flat[0]?.path ?? null,
    ...(plain ? {} : { groups, activeGroup }),
  };
  const repos = Object.keys(blob.repos);
  if (repos.length > MAX_EDITOR_REPOS) {
    for (const extra of repos.slice(0, repos.length - MAX_EDITOR_REPOS)) {
      if (extra !== key) delete blob.repos[extra];
    }
  }
  try {
    storage.setItem(EDITOR_TAB_STORAGE_KEY, JSON.stringify(blob));
    return { saved: true, omitted };
  } catch {
    return { saved: false, omitted };
  }
}

/** Saves one flat list of open files, as a single group. */
export function savePersistedEditorTabs(
  repo: string,
  state: { tabs: readonly { path: string; preview: boolean }[]; active: string | null },
  commit: boolean,
  storage: StorageLike | null = browserStorage(),
): boolean {
  const tabs = state.tabs.map((tab) => ({ path: tab.path, name: formatPathParts(tab.path).name, preview: tab.preview }));
  return savePersistedEditorGroups(repo, singleEditorGroup({ tabs, active: state.active }), commit, storage).saved;
}

/** Gives the open files of a repository whose folder moved its new path. */
export function movePersistedEditorTabs(
  from: string,
  to: string,
  storage: StorageLike | null = browserStorage(),
): void {
  const [old, next] = [repoKey(from), repoKey(to)];
  if (!storage || !old || !next || old === next) return;
  const blob = readBlob(storage);
  const tabs = blob.repos[old];
  if (!tabs) return;
  delete blob.repos[old];
  blob.repos[next] = tabs;
  try {
    storage.setItem(EDITOR_TAB_STORAGE_KEY, JSON.stringify(blob));
  } catch {
    /* no room: the files open again from the tree */
  }
}
