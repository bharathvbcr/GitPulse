import { identityKey, normalizeRepoPath, type PathIdentityOptions } from "./paths";
// Runtime import, and safe: viewRegistry takes only `import type` from this
// module, which the compiler erases, so the two do not form a runtime cycle.
import { resolveSection } from "../views/viewRegistry";
import { restoredHistoryList, type HistoryList } from "../views/historyList";
import {
  MAX_LAST_CLOSED,
  MAX_OPEN_TABS,
  MAX_RECENT_REPOS,
  emptyWorkspace,
  type WorkspaceTabs,
} from "./tabModel";

export const STORAGE_KEY_WORKSPACE = "gitpulse_workspace_v1";
/** Previous good blob. Used only when the primary value does not parse. */
export const STORAGE_KEY_WORKSPACE_BACKUP = "gitpulse_workspace_v1.bak";
export const STORAGE_KEY_RECENT = "gitpulse_recent_repos";
export const STORAGE_KEY_LAST_PATH = "gitpulse_last_repo";

/** The workspace schema version this build writes and understands. */
export const WORKSPACE_VERSION = 1 as const;

import { normalizeGroupName, MAX_COLLAPSED_GROUPS } from "./tabGroups";
import { normalizeTabColor, type GroupColor, type TabColor } from "./tabColors";

export type ViewTab = "work" | "mavi" | "code" | "history" | "insights";

export const VIEW_TABS: readonly ViewTab[] = ["work", "mavi", "code", "history", "insights"];

export interface PersistedTabSummary {
  /** Canonical repository path as last resolved by the backend. */
  path: string;
  name: string;
  commonDir: string | null;
  isBare: boolean;
  currentBranch: string | null;
  changedCount: number;
  conflictedCount: number;
  sync: { ahead: number; behind: number } | null;
  fetchedAt: number | null;
}

/** Maximum total JSON bytes devoted to startup summaries across all tabs. */
export const MAX_PERSISTED_SUMMARY_BYTES = 64 * 1024;
const MAX_SUMMARY_PATH_LEN = 1024;
const MAX_SUMMARY_NAME_LEN = 128;
const MAX_SUMMARY_BRANCH_LEN = 256;
const MAX_SUMMARY_COUNT = 1_000_000;

export interface PersistedTab {
  path: string;
  pinned: boolean;
  group?: string | null;
  /** Own tab color. Omitted when unset so an older build ignores it. */
  color?: TabColor;
  viewTab: ViewTab;
  /**
   * The section last open in each sectioned view, keyed by view id.
   *
   * Per view, not one value, because a section is a lens on that view's
   * subject: leaving History on Diff and coming back through Files should
   * return to Diff, not reset. Additive on the schema — an older build
   * ignores the field and simply opens each view on its default section.
   */
  viewSections?: Record<string, string>;
  /**
   * Whether the terminal dock was showing on this repository tab.
   *
   * Per tab, not per workspace. A single workspace-wide flag meant opening a
   * shell in one repository opened the dock in every other one the user then
   * visited — and, because a hosted panel spawns a shell, started a process
   * nobody asked for in each. The dock belongs to the repository you opened
   * it on.
   *
   * Additive on the schema, exactly as `viewSections` above is: an older
   * build ignores the field and opens every tab with the dock closed, so
   * this needs no `version` bump and cannot push an old client into legacy
   * recovery.
   */
  terminalOpen?: boolean;
  /**
   * Which list History › Graph was drawing (see `views/historyList.ts`).
   * Written only as `"moves"` or `"suspects"`: absent is the commit graph, so
   * a blob from a session that never left it is unchanged, and an older build
   * ignores the field and opens on the graph.
   */
  historyList?: "moves" | "suspects";
  searchQuery: string;
  selectedBranch: string | null;
  /**
   * Additive startup summary cache for instant tab-strip first paint before
   * live `cmd_resolve_repo` and hydration run. Never treated as trusted
   * authorization; older builds ignore this field without a version bump.
   */
  summary?: PersistedTabSummary;
}

export interface PersistedWorkspace {
  version: 1;
  /**
   * Advances on a user edit that is allowed to shrink the tab list or clear
   * groups (close, ungroup, reorder). A write that does not advance it cannot
   * discard tabs or groups the durable copy still has.
   */
  epoch?: number;
  tabs: PersistedTab[];
  activePath: string | null;
  recents: string[];
  lastClosed: string[];
  collapsedGroups?: string[];
  /**
   * Color of each repository group, as pairs rather than a name-keyed object.
   * Additive, like `collapsedGroups`: an older build ignores the field.
   * A same-epoch snapshot that omits a pair cannot clear it; clearing is a
   * newer epoch whose list simply does not contain that group.
   */
  groupColors?: GroupColor[];
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export function memoryStorage(initial: Record<string, string> = {}): StorageLike {
  const map = { ...initial };
  return {
    getItem: (key) => (Object.prototype.hasOwnProperty.call(map, key) ? map[key] : null),
    setItem: (key, value) => {
      map[key] = value;
    },
    removeItem: (key) => {
      delete map[key];
    },
  };
}

export function browserStorage(): StorageLike | null {
  try {
    if (typeof localStorage === "undefined") return null;
    return localStorage;
  } catch {
    return null;
  }
}

export function isViewTab(value: unknown): value is ViewTab {
  return typeof value === "string" && (VIEW_TABS as readonly string[]).includes(value);
}

/**
 * Where a retired view's content now lives.
 *
 * A retirement is not a deletion: the content moved, and a restored session
 * has to land on it rather than being dumped at the start of the app. One
 * that became a dock says so, because reopening the old view id must reopen
 * the dock or the user simply loses the surface they left open.
 */
export interface RetiredView {
  /** The view that shows this content now. */
  readonly tab: ViewTab;
  /**
   * The section within that view, when the content became one lens among
   * several. Without it a restored session lands on the right view showing
   * the wrong pane, which reads as the content having been deleted.
   */
  readonly section?: string;
  /** Set when the content became a dock rather than part of a view. */
  readonly dock?: "terminal";
}

/**
 * Views this build no longer registers, and where their sessions land.
 *
 * `repo` was folded into Work: remotes, stash and submodules are the same
 * repository, shown as a collapsed section on that screen. `terminal` became
 * a dock available beneath every view — the PTY always had to outlive a view
 * switch (App mounted it once and hid it thereafter), so a page you could not
 * leave without closing was the wrong shape for it from the start.
 *
 * Kept as data rather than a chain of `if`s: consolidation retires views in
 * batches, and a map is the thing a test can enumerate.
 */
export const RETIRED_VIEWS: Readonly<Record<string, RetiredView>> = {
  repo: { tab: "work" },
  terminal: { tab: "work", dock: "terminal" },
  // Graph, Diff and Reflog all answer "what happened to this repository".
  // As separate tabs the split forced round trips the Diff view had to grow
  // its own commit picker to avoid; as sections they share the selection.
  // Reflog later folded into Graph as its "HEAD moves" list, which
  // `restoredHistoryList` restores from this same retired id.
  diff: { tab: "history", section: "diff" },
  reflog: { tab: "history", section: "graph" },
  // Pulse, Health, Storage and Coverage are the same shape: an on-demand scan
  // of the repository that must report honestly on its own truncation. Four
  // header entries that are empty until someone runs them became one view
  // with four sections and a single scan-card contract.
  pulse: { tab: "insights", section: "pulse" },
  health: { tab: "insights", section: "health" },
  storage: { tab: "insights", section: "storage" },
  coverage: { tab: "insights", section: "coverage" },
  // Work already joins worktrees, pull requests, runs, verdicts and grants
  // into one row each — the GitHub and MANVI views were rendering halves of
  // the same answer beside it, down to issuing the same `cmd_github_context`
  // call twice. Resolve is not a destination either: it is what a blocked
  // row opens into, and Work already sorts blocked rows first. The conflict
  // editor now leads Overview while a merge or rebase is parked, and MANVI's
  // cards went to the surfaces that own their subject — Overview keeps the
  // cleanup and the policy journal, so that is where a saved Manvi tab lands.
  github: { tab: "work", section: "remote" },
  manvi: { tab: "work", section: "overview" },
  stack: { tab: "work" },
  conflict: { tab: "work", section: "overview" },
  // Files and Blame are two readings of one file. Both keyed off
  // `selectedFilePath`, and Blame had grown its own explorer rail and its own
  // path box so a user would not have to walk back to Files for the file they
  // already had open — the same tell Diff gave. As sections of Code the
  // selection survives the switch, so the second set of pickers is what the
  // merge removes. Blame then folded further, into a toggle on Explorer's
  // open file, so a restored "blame" lands on Explorer with that file open.
  files: { tab: "code", section: "explorer" },
  blame: { tab: "code", section: "explorer" },
};

/** The retirement record for a persisted id, or null when it is not retired. */
export function retiredViewFor(value: unknown): RetiredView | null {
  if (typeof value !== "string") return null;
  return Object.hasOwn(RETIRED_VIEWS, value) ? RETIRED_VIEWS[value] : null;
}

/**
 * Recovers a persisted view id this build no longer registers.
 *
 * A retired id lands where its content went. Unknown or missing ids land on
 * Work — that is where a session starts, and falling back to Graph would open
 * a different surface than the one the user had (or never chose).
 */
export function migrateViewTab(value: unknown): ViewTab {
  if (isViewTab(value)) return value;
  return retiredViewFor(value)?.tab ?? "work";
}

/**
 * The per-view section map for a restored tab.
 *
 * Two sources, in order: whatever the blob recorded, then the section a
 * retired `viewTab` implies. The retirement wins, because it describes the
 * pane the user was actually looking at when the session was written —
 * restoring "History" without "on the Diff" is the retirement reading as a
 * deletion.
 *
 * Every id is narrowed by the registry: a section folded into a sibling lands
 * where its content went (`RETIRED_SECTIONS` in views/viewRegistry.ts), and one
 * renamed or dropped since the blob was written falls back to the view's
 * default rather than selecting a pane that no longer exists.
 */
export function sanitizeViewSections(
  raw: unknown,
  persistedViewTab?: unknown,
): Record<string, string> {
  const out: Record<string, string> = {};
  if (raw && typeof raw === "object" && !Array.isArray(raw)) {
    for (const [view, section] of Object.entries(raw as Record<string, unknown>)) {
      if (!isViewTab(view) || typeof section !== "string") continue;
      const resolved = resolveSection(view, section);
      if (resolved) out[view] = resolved;
    }
  }
  const retired = retiredViewFor(persistedViewTab);
  if (retired?.section) {
    const resolved = resolveSection(retired.tab, retired.section);
    if (resolved) out[retired.tab] = resolved;
  }
  return out;
}

/** A raw, not-yet-validated persisted workspace blob. */
type WorkspaceBlob = Record<string, unknown>;

/**
 * Upgrades a blob written in version N to version N+1. Keyed by the version
 * the blob is written IN; a new schema version ships its step here and old
 * clients keep loading instead of discarding the user's state.
 */
const MIGRATIONS: Record<number, (blob: WorkspaceBlob) => WorkspaceBlob> = {
  1: (v1) => v1,
};

let warnedFutureVersion = false;

/**
 * Walks a raw workspace blob's `version` up to the target schema by applying
 * the registered migrations in order, then validates the result. Returns null
 * when the version is unreadable or from a NEWER GitPulse — the caller then
 * falls back to the legacy recovery keys rather than dropping user state
 * silently. Future-version blobs warn exactly once per session.
 *
 * `migrations` and `targetVersion` are seams for tests (and callers that need
 * to preview an upgrade); production uses the module map up to
 * `WORKSPACE_VERSION`.
 */
export function loadMigrated(
  blob: WorkspaceBlob,
  options: PathIdentityOptions,
  migrations: Record<number, (blob: WorkspaceBlob) => WorkspaceBlob> = MIGRATIONS,
  targetVersion: number = WORKSPACE_VERSION,
): PersistedWorkspace | null {
  const version = typeof blob.version === "number" ? Math.trunc(blob.version) : Number.NaN;
  if (!Number.isInteger(version) || version < 0) return null;
  if (version > targetVersion) {
    // Written by a newer build: migrating down would corrupt it, and wiping
    // it would too — ignore this blob but say why, once, not on every read.
    if (!warnedFutureVersion) {
      warnedFutureVersion = true;
      console.warn(
        `[gitpulse] saved workspace version ${version} is newer than supported ${targetVersion}; falling back to legacy state`,
      );
    }
    return null;
  }
  let current = blob;
  for (let v = version; v < targetVersion; v += 1) {
    const migrate = migrations[v];
    if (!migrate) return null;
    current = migrate(current);
  }
  // The migrated shape is still untrusted wire input; sanitize decides what
  // survives into typed state.
  if (!Array.isArray(current.tabs)) return null;
  return sanitizePersisted(current, options);
}

export function workspaceEpoch(data: { epoch?: number } | null | undefined): number {
  const epoch = data?.epoch;
  return typeof epoch === "number" && Number.isInteger(epoch) && epoch >= 0 && epoch <= 1_000_000_000
    ? epoch
    : 0;
}

function tabIdentity(path: string, options: PathIdentityOptions): string {
  return identityKey(path, options);
}

function unionNames(left: readonly string[] | undefined, right: readonly string[] | undefined): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const name of [...(left ?? []), ...(right ?? [])]) {
    if (!name || seen.has(name)) continue;
    seen.add(name);
    out.push(name);
    if (out.length >= MAX_COLLAPSED_GROUPS) break;
  }
  return out;
}

/**
 * Combines a durable workspace with a snapshot that may have been taken
 * before every tab was restored.
 *
 * A snapshot whose epoch did not advance cannot drop a tab or a group the
 * durable copy still has. A newer epoch is a user edit: tabs it names in
 * `droppedPaths` stay closed, and any other tab it simply forgot is put back.
 * Groups are kept when the newer snapshot does not carry one, unless the
 * epoch advanced — ungroup is a newer epoch with the group cleared.
 */
export function coalescePersistedWorkspace(
  existing: PersistedWorkspace | null,
  incoming: PersistedWorkspace,
  options: PathIdentityOptions,
  droppedPaths: readonly string[] = [],
): PersistedWorkspace {
  if (!existing) return incoming;
  if (workspaceEpoch(incoming) < workspaceEpoch(existing)) return existing;

  const epochAdvanced = workspaceEpoch(incoming) > workspaceEpoch(existing);
  const dropped = new Set(
    (epochAdvanced ? droppedPaths : [])
      .map((path) => tabIdentity(path, options))
      .filter((id) => id.length > 0),
  );
  const incomingById = new Map<string, PersistedTab>();
  for (const tab of incoming.tabs) {
    const id = tabIdentity(tab.path, options);
    if (id) incomingById.set(id, tab);
  }
  const existingById = new Map<string, PersistedTab>();
  for (const tab of existing.tabs) {
    const id = tabIdentity(tab.path, options);
    if (id) existingById.set(id, tab);
  }

  const shrunkWithoutAuthority =
    !epochAdvanced && incoming.tabs.length < existing.tabs.length;

  const merged: PersistedTab[] = [];
  const seen = new Set<string>();
  const push = (tab: PersistedTab, prior: PersistedTab | undefined) => {
    const id = tabIdentity(tab.path, options);
    if (!id || seen.has(id) || dropped.has(id)) return;
    if (merged.length >= MAX_OPEN_TABS) return;
    seen.add(id);
    const group = epochAdvanced ? tab.group : (tab.group ?? prior?.group);
    const color = epochAdvanced
      ? normalizeTabColor(tab.color) ?? undefined
      : normalizeTabColor(tab.color) ?? normalizeTabColor(prior?.color) ?? undefined;
    const next: PersistedTab = { ...tab, group };
    if (color) next.color = color;
    else delete next.color;
    merged.push(next);
  };

  if (shrunkWithoutAuthority) {
    for (const prior of existing.tabs) {
      const id = tabIdentity(prior.path, options);
      const next = incomingById.get(id);
      push(next ? { ...next, group: next.group ?? prior.group } : prior, prior);
    }
  } else {
    for (const tab of incoming.tabs) {
      push(tab, existingById.get(tabIdentity(tab.path, options)));
    }
    for (const prior of existing.tabs) {
      const id = tabIdentity(prior.path, options);
      if (!incomingById.has(id)) push(prior, prior);
    }
  }

  const activePath = merged.some((tab) => tabIdentity(tab.path, options) === tabIdentity(incoming.activePath ?? "", options))
    ? incoming.activePath
    : merged.some((tab) => tabIdentity(tab.path, options) === tabIdentity(existing.activePath ?? "", options))
      ? existing.activePath
      : merged[0]?.path ?? null;

  const forgotTab = existing.tabs.some((tab) => {
    const id = tabIdentity(tab.path, options);
    return id.length > 0 && !dropped.has(id) && !incomingById.has(id);
  });
  const collapsedGroups = !forgotTab
    ? (incoming.collapsedGroups ?? existing.collapsedGroups ?? [])
    : epochAdvanced
      ? unionNames(existing.collapsedGroups, incoming.collapsedGroups)
      : (existing.collapsedGroups ?? []);

  const liveGroups = groupsOnTabs(merged);
  const groupColors = retainLiveGroupColors(
    epochAdvanced
      ? readGroupColors(incoming.groupColors)
      : overlayGroupColors(readGroupColors(existing.groupColors), readGroupColors(incoming.groupColors)),
    liveGroups,
  );

  return {
    ...incoming,
    epoch: Math.max(workspaceEpoch(incoming), workspaceEpoch(existing)),
    tabs: merged,
    activePath,
    collapsedGroups,
    groupColors,
    recents: shrunkWithoutAuthority ? existing.recents : incoming.recents,
    lastClosed: shrunkWithoutAuthority ? existing.lastClosed : incoming.lastClosed,
  };
}

function readStoredWorkspaceVersion(storage: StorageLike, key: string): number | null {
  const parsed = readJsonObject(storage.getItem(key));
  if (!parsed || typeof parsed.version !== "number") return null;
  const version = Math.trunc(parsed.version);
  return Number.isInteger(version) ? version : null;
}

function readStoredWorkspace(
  storage: StorageLike,
  key: string,
  options: PathIdentityOptions,
): PersistedWorkspace | null {
  const parsed = readJsonObject(storage.getItem(key));
  if (!parsed) return null;
  return loadMigrated(parsed, options);
}

export function loadPersistedWorkspace(
  storage: StorageLike | null,
  options: PathIdentityOptions,
): PersistedWorkspace {
  const empty: PersistedWorkspace = {
    version: WORKSPACE_VERSION,
    epoch: 0,
    tabs: [],
    activePath: null,
    recents: [],
    lastClosed: [],
    collapsedGroups: [],
    groupColors: [],
  };
  if (!storage) return empty;

  const primary = readStoredWorkspace(storage, STORAGE_KEY_WORKSPACE, options);
  if (primary) return primary;
  const backup = readStoredWorkspace(storage, STORAGE_KEY_WORKSPACE_BACKUP, options);
  if (backup) return backup;

  const recents = sanitizePathList(readJsonValue(storage.getItem(STORAGE_KEY_RECENT)), options, MAX_RECENT_REPOS);
  const last = normalizeRepoPath(storage.getItem(STORAGE_KEY_LAST_PATH) ?? "");
  const tabs: PersistedTab[] = last
    ? [{ path: last, pinned: false, viewTab: "work", searchQuery: "", selectedBranch: null }]
    : [];
  return {
    version: WORKSPACE_VERSION,
    epoch: 0,
    tabs,
    activePath: last,
    recents: last ? [last, ...recents.filter((path) => identityKey(path, options) !== identityKey(last, options))] : recents,
    lastClosed: [],
    collapsedGroups: [],
    groupColors: [],
  };
}

export function savePersistedWorkspace(
  storage: StorageLike | null,
  data: PersistedWorkspace,
  droppedPaths: readonly string[] = [],
  options: PathIdentityOptions = { caseInsensitive: true },
): boolean {
  if (!storage) return false;
  try {
    const storedVersion = readStoredWorkspaceVersion(storage, STORAGE_KEY_WORKSPACE);
    const hasFutureBlob = storedVersion !== null && storedVersion > WORKSPACE_VERSION;
    const existing = hasFutureBlob
      ? null
      : readStoredWorkspace(storage, STORAGE_KEY_WORKSPACE, options);
    const next = existing
      ? coalescePersistedWorkspace(existing, data, options, droppedPaths)
      : data;
    // Legacy keys first, workspace blob LAST: the loader prefers the blob, so
    // a quota failure mid-write can leave stale legacy keys but never a
    // half-written newer blob contradicting them. The backup is best-effort
    // and only consulted when the primary does not parse.
    storage.setItem(STORAGE_KEY_RECENT, JSON.stringify(next.recents.slice(0, MAX_RECENT_REPOS)));
    if (next.activePath) {
      storage.setItem(STORAGE_KEY_LAST_PATH, next.activePath);
    } else {
      storage.removeItem(STORAGE_KEY_LAST_PATH);
    }
    // Never overwrite a workspace blob written by a newer schema version:
    // downgrading keeps legacy recents/last-repo updated while preserving the
    // future vN+1 blob intact for when the user upgrades back.
    if (hasFutureBlob) {
      return true;
    }
    const bounded: PersistedWorkspace = {
      ...next,
      tabs: enforceSummaryBudget(next.tabs, next.activePath, options),
    };
    if (existing) {
      try {
        storage.setItem(STORAGE_KEY_WORKSPACE_BACKUP, JSON.stringify(existing));
      } catch {
        /* a failed backup must not block the primary write */
      }
    }
    try {
      storage.setItem(STORAGE_KEY_WORKSPACE, JSON.stringify(bounded));
    } catch (err) {
      if (!bounded.tabs.some((tab) => tab.summary !== undefined)) {
        throw err;
      }
      // Quota fallback: drop startup summary caches and retry so core tabs,
      // groups, and settings are never lost to summary size.
      const stripped: PersistedWorkspace = {
        ...bounded,
        tabs: bounded.tabs.map((tab) => {
          if (!tab.summary) return tab;
          const { summary: _summary, ...rest } = tab;
          return rest;
        }),
      };
      storage.setItem(STORAGE_KEY_WORKSPACE, JSON.stringify(stripped));
    }
    return true;
  } catch {
    /* quota / private mode — fail closed, keep in-memory state. The false
       return lets callers retry instead of believing the write landed. */
    return false;
  }
}

export function workspaceToPersisted(
  ws: WorkspaceTabs,
  sessions: Record<
    string,
    {
      path?: string;
      name?: string;
      commonDir?: string | null;
      isBare?: boolean;
      currentBranch?: string | null;
      branches?: readonly {
        name: string;
        is_current?: boolean;
        ahead_count?: number;
        behind_count?: number;
      }[];
      statuses?: readonly { path: string; is_conflicted: boolean }[];
      fetchedAt?: number | null;
      hasHydrated?: boolean;
      error?: string | null;
      trustRequired?: boolean;
      missing?: boolean;
      cachedSummary?: PersistedTabSummary | null;
      activeTab?: ViewTab;
      viewSections?: Record<string, string>;
      searchQuery?: string;
      selectedBranch?: string | null;
      terminalOpen?: boolean;
      historyList?: HistoryList;
    }
  >,
  epoch = 0,
): PersistedWorkspace {
  const active = ws.tabs.find((tab) => tab.id === ws.activeId);
  return {
    version: WORKSPACE_VERSION,
    epoch: workspaceEpoch({ epoch }),
    tabs: ws.tabs.map((tab) => {
      const session = sessions[tab.id];
      const color = normalizeTabColor(tab.color);
      const summary = summarizeSessionForPersist(tab.path, session);
      return {
        path: tab.path,
        pinned: tab.pinned,
        group: tab.group ? (normalizeGroupName(tab.group) ?? undefined) : undefined,
        ...(color ? { color } : {}),
        viewTab: migrateViewTab(session?.activeTab),
        viewSections: sanitizeViewSections(session?.viewSections),
        terminalOpen: session?.terminalOpen === true,
        ...(session?.historyList && session.historyList !== "commits"
          ? { historyList: session.historyList }
          : {}),
        searchQuery: session?.searchQuery ?? "",
        selectedBranch: session?.selectedBranch ?? null,
        ...(summary ? { summary } : {}),
      };
    }),
    activePath: active?.path ?? null,
    recents: ws.recents.slice(0, MAX_RECENT_REPOS),
    lastClosed: ws.lastClosed.slice(0, MAX_LAST_CLOSED),
    collapsedGroups: (ws.collapsedGroups ?? [])
      .map((g) => normalizeGroupName(g))
      .filter((g): g is string => g !== null),
    groupColors: retainLiveGroupColors(readGroupColors(ws.groupColors), groupsOnTabs(ws.tabs)),
  };
}

function sanitizePersisted(raw: Record<string, unknown>, options: PathIdentityOptions): PersistedWorkspace {
  const tabs: PersistedTab[] = [];
  const seen = new Set<string>();
  const incoming = Array.isArray(raw.tabs) ? raw.tabs : [];
  for (const item of incoming) {
    if (!item || typeof item !== "object") continue;
    const record = item as Record<string, unknown>;
    const path = normalizeRepoPath(typeof record.path === "string" ? record.path : "");
    if (!path) continue;
    const id = identityKey(path, options);
    if (seen.has(id)) continue;
    seen.add(id);
    const color = normalizeTabColor(record.color);
    const summary = sanitizeTabSummary(record.summary);
    tabs.push({
      path,
      pinned: record.pinned === true,
      group: normalizeGroupName(record.group) ?? undefined,
      ...(color ? { color } : {}),
      viewTab: migrateViewTab(record.viewTab),
      viewSections: sanitizeViewSections(record.viewSections, record.viewTab),
      // Strict `=== true`: an absent field, and any non-boolean a hand-edited
      // or older blob might carry, both mean "closed". Opening a dock is what
      // spawns a shell, so the permissive reading is the costly one.
      terminalOpen: record.terminalOpen === true,
      // Read from the raw record, before `sanitizeViewSections` narrows a
      // retired `history: "reflog"` or `"suspects"` to Graph and the list with it.
      ...(() => {
        const list = restoredHistoryList(record);
        return list === "commits" ? {} : { historyList: list };
      })(),
      searchQuery: typeof record.searchQuery === "string" ? record.searchQuery : "",
      selectedBranch: typeof record.selectedBranch === "string" ? record.selectedBranch : null,
      ...(summary ? { summary } : {}),
    });
    if (tabs.length >= MAX_OPEN_TABS) break;
  }
  const recents = sanitizePathList(raw.recents, options, MAX_RECENT_REPOS);
  const lastClosed = sanitizePathList(raw.lastClosed, options, MAX_LAST_CLOSED);
  const activePath = normalizeRepoPath(typeof raw.activePath === "string" ? raw.activePath : "");
  const activeExists = activePath && tabs.some((tab) => identityKey(tab.path, options) === identityKey(activePath, options));
  return {
    version: WORKSPACE_VERSION,
    epoch: workspaceEpoch(raw),
    tabs,
    activePath: activeExists ? activePath : tabs[0]?.path ?? null,
    recents,
    lastClosed,
    collapsedGroups: sanitizeGroupList(raw.collapsedGroups),
    groupColors: retainLiveGroupColors(readGroupColors(raw.groupColors), groupsOnTabs(tabs)),
  };
}

function groupsOnTabs(tabs: readonly { group?: string | null }[]): Set<string> {
  const groups = new Set<string>();
  for (const tab of tabs) {
    const group = normalizeGroupName(tab.group);
    if (group) groups.add(group);
  }
  return groups;
}

/** Palette pairs only. Not an object, so a group name cannot be a prototype key. */
function readGroupColors(raw: unknown): GroupColor[] {
  if (!Array.isArray(raw)) return [];
  const out: GroupColor[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (!item || typeof item !== "object") continue;
    const record = item as Record<string, unknown>;
    const group = normalizeGroupName(record.group);
    const color = normalizeTabColor(record.color);
    if (!group || !color || seen.has(group)) continue;
    seen.add(group);
    out.push({ group, color });
    if (out.length >= MAX_OPEN_TABS) break;
  }
  return out;
}

/** Incoming names replace; groups the incoming list forgot stay. */
function overlayGroupColors(base: readonly GroupColor[], incoming: readonly GroupColor[]): GroupColor[] {
  const incomingByGroup = new Map(incoming.map((entry) => [entry.group, entry]));
  const out: GroupColor[] = [];
  const seen = new Set<string>();
  for (const entry of base) {
    if (seen.has(entry.group)) continue;
    seen.add(entry.group);
    out.push(incomingByGroup.get(entry.group) ?? entry);
  }
  for (const entry of incoming) {
    if (seen.has(entry.group)) continue;
    seen.add(entry.group);
    out.push(entry);
  }
  return out;
}

function retainLiveGroupColors(colors: readonly GroupColor[], live: ReadonlySet<string>): GroupColor[] {
  return colors.filter((entry) => live.has(entry.group));
}

function sanitizeGroupList(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    const normalized = normalizeGroupName(item);
    if (!normalized || seen.has(normalized)) continue;
    seen.add(normalized);
    out.push(normalized);
    if (out.length >= MAX_COLLAPSED_GROUPS) break;
  }
  return out;
}

function sanitizePathList(raw: unknown, options: PathIdentityOptions, cap: number): string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    if (typeof item !== "string") continue;
    const path = normalizeRepoPath(item);
    if (!path) continue;
    const id = identityKey(path, options);
    if (seen.has(id)) continue;
    seen.add(id);
    out.push(path);
    if (out.length >= cap) break;
  }
  return out;
}

function readJsonValue(raw: string | null): unknown {
  if (!raw) return null;
  try {
    return JSON.parse(raw) as unknown;
  } catch {
    return null;
  }
}

function readJsonObject(raw: string | null): Record<string, unknown> | null {
  const parsed = readJsonValue(raw);
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
  return parsed as Record<string, unknown>;
}

function clampCount(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) return 0;
  return Math.min(Math.trunc(value), MAX_SUMMARY_COUNT);
}

/** Validates and bounds a persisted startup tab summary; returns undefined if invalid. */
export function sanitizeTabSummary(raw: unknown): PersistedTabSummary | undefined {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const rec = raw as Record<string, unknown>;
  const path = normalizeRepoPath(typeof rec.path === "string" ? rec.path : "");
  if (!path || path.length > MAX_SUMMARY_PATH_LEN) return undefined;
  const rawName = typeof rec.name === "string" ? rec.name.trim() : "";
  if (!rawName) return undefined;
  const name = rawName.slice(0, MAX_SUMMARY_NAME_LEN);
  const rawCommonDir =
    typeof rec.commonDir === "string" ? normalizeRepoPath(rec.commonDir) : null;
  const commonDir =
    rawCommonDir && rawCommonDir.length <= MAX_SUMMARY_PATH_LEN ? rawCommonDir : null;
  const rawBranch = typeof rec.currentBranch === "string" ? rec.currentBranch.trim() : "";
  const currentBranch = rawBranch ? rawBranch.slice(0, MAX_SUMMARY_BRANCH_LEN) : null;
  let sync: { ahead: number; behind: number } | null = null;
  if (rec.sync && typeof rec.sync === "object" && !Array.isArray(rec.sync)) {
    const s = rec.sync as Record<string, unknown>;
    if (typeof s.ahead === "number" && typeof s.behind === "number" && Number.isFinite(s.ahead) && Number.isFinite(s.behind)) {
      sync = { ahead: clampCount(s.ahead), behind: clampCount(s.behind) };
    }
  }
  const fetchedAt =
    typeof rec.fetchedAt === "number" && Number.isFinite(rec.fetchedAt) && rec.fetchedAt >= 0
      ? Math.trunc(rec.fetchedAt)
      : null;
  return {
    path,
    name,
    commonDir,
    isBare: rec.isBare === true,
    currentBranch,
    changedCount: clampCount(rec.changedCount),
    conflictedCount: clampCount(rec.conflictedCount),
    sync,
    fetchedAt,
  };
}

function summarizeSessionForPersist(
  tabPath: string,
  session: Parameters<typeof workspaceToPersisted>[1][string] | undefined,
): PersistedTabSummary | undefined {
  if (!session || session.error || session.trustRequired || session.missing) {
    return undefined;
  }
  if (session.hasHydrated) {
    const statuses = session.statuses ?? [];
    const branches = session.branches ?? [];
    const current = branches.find(
      (item) => item.is_current || (session.currentBranch !== null && item.name === session.currentBranch),
    );
    const sync = current
      ? { ahead: current.ahead_count ?? 0, behind: current.behind_count ?? 0 }
      : (session.cachedSummary?.sync ?? null);
    const fetchedAt =
      typeof session.fetchedAt === "number"
        ? session.fetchedAt
        : (session.cachedSummary?.fetchedAt ?? null);
    return sanitizeTabSummary({
      path: session.path ?? tabPath,
      name: session.name ?? tabPath.split(/[\\/]/).filter(Boolean).pop() ?? tabPath,
      commonDir: session.commonDir ?? null,
      isBare: session.isBare === true,
      currentBranch: session.currentBranch ?? null,
      changedCount: new Set(statuses.map((file) => file.path)).size,
      conflictedCount: statuses.filter((file) => file.is_conflicted).length,
      sync,
      fetchedAt,
    });
  }
  if (session.cachedSummary) {
    return sanitizeTabSummary(session.cachedSummary);
  }
  return undefined;
}

/**
 * Keeps total serialized summary size within `MAX_PERSISTED_SUMMARY_BYTES`,
 * prioritizing the active tab first so `localStorage` quota is never exhausted.
 */
function enforceSummaryBudget(
  tabs: readonly PersistedTab[],
  activePath: string | null,
  options: PathIdentityOptions,
): PersistedTab[] {
  const activeKey = activePath ? identityKey(activePath, options) : "";
  const indices = tabs.map((_, i) => i);
  if (activeKey) {
    const activeIdx = tabs.findIndex((tab) => identityKey(tab.path, options) === activeKey);
    if (activeIdx > 0) {
      indices.splice(activeIdx, 1);
      indices.unshift(activeIdx);
    }
  }
  const kept = new Set<number>();
  let usedBytes = 0;
  for (const idx of indices) {
    const summary = tabs[idx].summary ? sanitizeTabSummary(tabs[idx].summary) : undefined;
    if (!summary) continue;
    const size = JSON.stringify(summary).length;
    if (usedBytes + size <= MAX_PERSISTED_SUMMARY_BYTES) {
      usedBytes += size;
      kept.add(idx);
    }
  }
  return tabs.map((tab, idx) => {
    if (!tab.summary) return tab;
    if (kept.has(idx)) {
      const sanitized = sanitizeTabSummary(tab.summary);
      return sanitized ? { ...tab, summary: sanitized } : tab;
    }
    const { summary: _summary, ...rest } = tab;
    return rest;
  });
}

export { emptyWorkspace };
