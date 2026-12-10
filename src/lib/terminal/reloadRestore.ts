/**
 * Putting a repository's terminal tabs back after a page reload.
 *
 * A WebContent crash (or any reload) replaces every renderer object while
 * `gitpulse-ptyd` keeps the sessions running. The dock used to come back with
 * one fresh shell, and only the leaves of saved split groups found their
 * sessions again; every other tab became a "Still running — not shown in any
 * tab" record that needed a manual "Go to". Nothing said the work was alive.
 *
 * The strip is saved in the same storage value as the split layout
 * (`gitpulse.terminal.splitLayout:<repo>`, a `strip` field), by backend session
 * id. This module holds every decision about it as pure functions, because the
 * component's `$effect`s never run under vitest: what to save, what to
 * restore, which restored tabs wait until first shown. The component only
 * calls them.
 *
 * A tab is restored only when it was a tab of THIS dock at the reload (it is
 * in the saved strip) AND its session is still adopted by this page. A task
 * terminal, an agent child nobody opened a tab for, and a session some other
 * dock was showing are in no strip of this dock, so they stay in Sessions.
 */

import {
  LAUNCHERS,
  openAttachedChildTab,
  openBrowserTab,
  openFileTab,
  openSnippetTab,
  setTabTitle,
  type LauncherKind,
  type TabKind,
  type TabState,
  type TerminalTab,
} from "./tabs";
import {
  findGroupForPane,
  hasPane,
  leaf,
  leafPaneIds,
  MAX_PERSISTED_SNIPPET_CHARS,
  MAX_SPLIT_PANES,
  parsePersistedLeaves,
  splitPane,
  upsertSplitGroup,
  type PersistedSplitLeafMeta,
  type SplitDirection,
  type SplitGroup,
  type SplitNode,
} from "./splitTree";
import { sameRepo, type PathIdentityOptions } from "../repos/paths";

/** The tab strip as saved: order, the focused tab, and each tab's own record. */
export interface PersistedTabStrip {
  readonly activeId: string | null;
  readonly order: readonly string[];
  readonly leaves: Record<string, PersistedSplitLeafMeta>;
}

/** A session this page has adopted and could hand to a tab (`detachedSessions`). */
export interface AdoptedFact {
  readonly sessionId: string;
  readonly repoPath: string;
  readonly launcher: LauncherKind;
  readonly title?: string;
}

const MAX_STRIP_ENTRIES = 64;
const MAX_ID_LENGTH = 128;

function isSessionLauncher(launcher: string): launcher is LauncherKind {
  return LAUNCHERS.some((entry) => entry.kind === launcher);
}

/**
 * Whether an adopted session belongs to this repository dock: either it runs
 * in the dock's own `repoPath`, or in the sibling worktree `meta.checkout`
 * that the saved tab recorded it was hosted in.
 */
export function belongsHere(
  fact: Pick<AdoptedFact, "repoPath">,
  meta: Pick<PersistedSplitLeafMeta, "checkout">,
  repoPath: string | null | undefined,
  pathOpts: PathIdentityOptions = { caseInsensitive: false },
): boolean {
  if (!repoPath) return false;
  if (sameRepo(fact.repoPath, repoPath, pathOpts)) return true;
  return Boolean(meta.checkout && sameRepo(fact.repoPath, meta.checkout, pathOpts));
}

/** What a tab saves about itself, for a split leaf or a strip entry alike. */
export function leafMetaForTab(tab: TerminalTab, slotIndex: number, backendId: string | null | undefined): PersistedSplitLeafMeta {
  return {
    launcher: tab.launcher,
    slotIndex,
    ...(tab.name ? { name: tab.name } : {}),
    ...(tab.launchName ? { launchName: tab.launchName } : {}),
    ...(tab.userNamed ? { userNamed: true } : {}),
    ...(tab.pinned ? { pinned: true } : {}),
    ...(tab.kept ? { kept: true } : {}),
    ...(backendId ? { backendSessionId: backendId } : {}),
    ...(tab.parentSessionId ? { parentSessionId: tab.parentSessionId } : {}),
    ...(tab.filePath ? { filePath: tab.filePath } : {}),
    ...(tab.revealLine != null ? { revealLine: tab.revealLine } : {}),
    ...(tab.revealColumn != null ? { revealColumn: tab.revealColumn } : {}),
    ...(tab.snippet
      ? { snippet: { title: tab.snippet.title, content: tab.snippet.content.slice(0, MAX_PERSISTED_SNIPPET_CHARS) } }
      : {}),
    ...(tab.url ? { url: tab.url } : {}),
    ...(tab.checkout ? { checkout: tab.checkout } : {}),
  };
}

/**
 * The strip to save: live terminal tabs (with a backend session and not ended)
 * alongside standalone `file`, snippet, and `browser` tabs, in strip order.
 * Null when there are none, so the saved value does not claim a strip that
 * nothing could restore.
 */
export function buildTabStrip(
  tabs: readonly TerminalTab[],
  activeId: string | null,
  backendIdOf: (tab: TerminalTab) => string | null | undefined,
  hasEnded: (tab: TerminalTab) => boolean,
): PersistedTabStrip | null {
  const order: string[] = [];
  const leaves: Record<string, PersistedSplitLeafMeta> = {};
  const seenSessions = new Set<string>();
  const seenIds = new Set<string>();
  tabs.forEach((tab, slotIndex) => {
    if (order.length >= MAX_STRIP_ENTRIES || seenIds.has(tab.id)) return;
    if (tab.launcher === "file" || tab.launcher === "browser") {
      seenIds.add(tab.id);
      order.push(tab.id);
      leaves[tab.id] = leafMetaForTab(tab, slotIndex, null);
      return;
    }
    if (!isSessionLauncher(tab.launcher) || hasEnded(tab)) return;
    const backendId = backendIdOf(tab);
    if (!backendId || seenSessions.has(backendId)) return;
    seenSessions.add(backendId);
    seenIds.add(tab.id);
    order.push(tab.id);
    leaves[tab.id] = leafMetaForTab(tab, slotIndex, backendId);
  });
  if (order.length === 0) return null;
  return { activeId: activeId !== null && order.includes(activeId) ? activeId : null, order, leaves };
}

/**
 * Adds `strip` to a serialized split workspace (or starts one with no groups).
 * The split parser reads a groupless value as "no split layout", so a strip
 * alone never invents a split.
 */
export function composeWorkspaceWithStrip(serialized: string | null, strip: PersistedTabStrip | null): string | null {
  if (!strip) return serialized;
  let payload: Record<string, unknown>;
  try {
    const parsed: unknown = serialized ? JSON.parse(serialized) : null;
    payload =
      parsed && typeof parsed === "object" && !Array.isArray(parsed)
        ? { ...(parsed as Record<string, unknown>) }
        : { version: 3, activeGroupId: null, groups: [], leaves: {} };
  } catch {
    payload = { version: 3, activeGroupId: null, groups: [], leaves: {} };
  }
  payload.strip = strip;
  return JSON.stringify(payload);
}

/** Reads the strip back, dropping anything malformed instead of trusting it. */
export function parsePersistedTabStrip(raw: string | null | undefined): PersistedTabStrip | null {
  if (!raw) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
  const rawStrip = (parsed as Record<string, unknown>).strip;
  if (!rawStrip || typeof rawStrip !== "object" || Array.isArray(rawStrip)) return null;
  const record = rawStrip as Record<string, unknown>;
  const leaves = parsePersistedLeaves(record.leaves);
  const order: string[] = [];
  if (Array.isArray(record.order)) {
    for (const id of record.order.slice(0, MAX_STRIP_ENTRIES)) {
      if (typeof id !== "string" || !id || id.length > MAX_ID_LENGTH || order.includes(id) || !leaves[id]) continue;
      order.push(id);
    }
  }
  if (order.length === 0) return null;
  const activeId = typeof record.activeId === "string" && order.includes(record.activeId) ? record.activeId : null;
  return { activeId, order, leaves };
}

/** One tab to bring back. `eager` tabs attach now; the rest when first shown. */
export interface RestoreTab {
  readonly oldId: string;
  readonly sessionId?: string;
  readonly launcher: TabKind;
  readonly meta: PersistedSplitLeafMeta;
  readonly title: string | undefined;
  readonly eager: boolean;
}

export interface RestorePlan {
  readonly tabs: readonly RestoreTab[];
  /** The old id of the tab to focus, or null when nothing is restored. */
  readonly activeOldId: string | null;
  /** Saved entries that could not be restored (session ended, other dock): reported, not shown. */
  readonly dropped: readonly string[];
}

/**
 * Decides which saved tabs come back.
 *
 * `available` holds the sessions adopted by this page that a tab could take
 * over (the caller has already left out task attempts and records with no
 * terminal to show). `belongsHere` says whether an adopted session is this
 * dock's: its repository, or the checkout the tab recorded it was hosted in.
 * `splitLeafIds` are saved split leaves, which are visible at once and so are
 * attached eagerly, together with the active tab. Standalone `file`, snippet,
 * and `browser` tabs (gated by `browserSessions`) are always eager.
 */
export function planReloadRestore(input: {
  strip: PersistedTabStrip | null;
  available: readonly AdoptedFact[];
  belongsHere: (fact: AdoptedFact, meta: PersistedSplitLeafMeta) => boolean;
  splitLeafIds: ReadonlySet<string>;
  maxTabs: number;
  browserSessions?: boolean;
}): RestorePlan {
  const { strip, available, belongsHere: owns, splitLeafIds, maxTabs, browserSessions = false } = input;
  if (!strip) return { tabs: [], activeOldId: null, dropped: [] };
  const bySession = new Map<string, AdoptedFact>();
  for (const fact of available) if (!bySession.has(fact.sessionId)) bySession.set(fact.sessionId, fact);

  type KeptEntry =
    | { kind: "session"; oldId: string; fact: AdoptedFact; meta: PersistedSplitLeafMeta }
    | { kind: "non-session"; oldId: string; launcher: "file" | "browser"; meta: PersistedSplitLeafMeta };
  const kept: KeptEntry[] = [];
  const dropped: string[] = [];
  const usedSessions = new Set<string>();
  const usedOldIds = new Set<string>();
  for (const oldId of strip.order) {
    const meta = strip.leaves[oldId];
    if (!meta || usedOldIds.has(oldId) || kept.length >= maxTabs) {
      dropped.push(oldId);
      continue;
    }
    if (meta.launcher === "file") {
      usedOldIds.add(oldId);
      kept.push({ kind: "non-session", oldId, launcher: "file", meta });
      continue;
    }
    if (meta.launcher === "browser") {
      if (!browserSessions) {
        dropped.push(oldId);
        continue;
      }
      usedOldIds.add(oldId);
      kept.push({ kind: "non-session", oldId, launcher: "browser", meta });
      continue;
    }
    const sessionId = meta.backendSessionId;
    if (!sessionId || usedSessions.has(sessionId) || !isSessionLauncher(meta.launcher)) {
      dropped.push(oldId);
      continue;
    }
    const fact = bySession.get(sessionId);
    if (!fact || !owns(fact, meta)) {
      dropped.push(oldId);
      continue;
    }
    usedOldIds.add(oldId);
    usedSessions.add(sessionId);
    kept.push({ kind: "session", oldId, fact, meta });
  }
  if (kept.length === 0) return { tabs: [], activeOldId: null, dropped };

  const activeOldId =
    strip.activeId !== null && kept.some((entry) => entry.oldId === strip.activeId) ? strip.activeId : kept[0].oldId;
  return {
    activeOldId,
    dropped,
    tabs: kept.map((entry) =>
      entry.kind === "session"
        ? {
            oldId: entry.oldId,
            sessionId: entry.fact.sessionId,
            launcher: entry.fact.launcher,
            meta: entry.meta,
            title: entry.fact.title,
            eager: entry.oldId === activeOldId || splitLeafIds.has(entry.oldId),
          }
        : {
            oldId: entry.oldId,
            launcher: entry.launcher,
            meta: entry.meta,
            title: entry.meta.title,
            eager: true,
          },
    ),
  };
}

export interface RestoredStrip {
  readonly state: TabState;
  /** Old saved tab id to the new tab id, for the split hydration to remap its leaves. */
  readonly idMap: ReadonlyMap<string, string>;
  /** New ids of tabs that mount their session only when first shown. */
  readonly deferred: ReadonlySet<string>;
}

/**
 * Builds the tab state for a plan: session tabs through `openAttachedChildTab`
 * (forwarding `checkout`), and standalone `file`, snippet, and `browser` tabs
 * through their respective openers, preserving saved strip order and focus.
 */
export function buildRestoredStrip(plan: RestorePlan): RestoredStrip {
  let state: TabState = { tabs: [], activeId: null };
  const idMap = new Map<string, string>();
  const deferred = new Set<string>();
  for (const entry of plan.tabs) {
    if (entry.launcher === "file") {
      const opened = entry.meta.snippet
        ? openSnippetTab(state, {
            title: entry.meta.snippet.title,
            content: entry.meta.snippet.content,
            reuseExisting: false,
            focus: false,
          })
        : openFileTab(state, {
            filePath: entry.meta.filePath,
            checkout: entry.meta.checkout,
            line: entry.meta.revealLine ?? null,
            column: entry.meta.revealColumn ?? null,
            reuseExisting: false,
            focus: false,
          });
      if (!opened.id) continue;
      state = opened.state;
      idMap.set(entry.oldId, opened.id);
      continue;
    }
    if (entry.launcher === "browser") {
      const opened = openBrowserTab(state, entry.meta.url);
      if (!opened.id) continue;
      state = opened.state;
      idMap.set(entry.oldId, opened.id);
      continue;
    }
    if (!entry.sessionId) continue;
    const parentSessionId = entry.meta.parentSessionId;
    const opened = openAttachedChildTab(state, {
      sessionId: entry.sessionId,
      parentSessionId,
      launcher: entry.launcher,
      title: parentSessionId ? (entry.title ?? null) : null,
      checkout: entry.meta.checkout,
      focus: false,
    });
    if (!opened.id) continue;
    state = opened.state;
    if (!parentSessionId && entry.title) state = setTabTitle(state, opened.id, entry.title);
    idMap.set(entry.oldId, opened.id);
    if (!entry.eager) deferred.add(opened.id);
  }
  const activeId = plan.activeOldId ? (idMap.get(plan.activeOldId) ?? null) : null;
  return { state: { ...state, activeId: activeId ?? state.activeId }, idMap, deferred };
}

/** Saved split-group placement for a session leaf that was not hydrated on startup. */
export interface UnhydratedSplitPlacement {
  readonly groupId: string;
  readonly groupName?: string;
  readonly oldLeafId: string;
  readonly peerPaneIds: readonly string[];
  readonly direction: SplitDirection;
  readonly position: "before" | "after";
  readonly ratio: number;
  readonly meta: PersistedSplitLeafMeta;
}

function findParentSplitContext(
  node: SplitNode,
  targetLeafId: string,
): { direction: SplitDirection; position: "before" | "after"; ratio: number; siblingLeafIds: string[] } | null {
  if (node.kind === "leaf") return null;
  if (node.a.kind === "leaf" && node.a.paneId === targetLeafId) {
    return { direction: node.direction, position: "before", ratio: node.ratio, siblingLeafIds: leafPaneIds(node.b) };
  }
  if (node.b.kind === "leaf" && node.b.paneId === targetLeafId) {
    return { direction: node.direction, position: "after", ratio: node.ratio, siblingLeafIds: leafPaneIds(node.a) };
  }
  return findParentSplitContext(node.a, targetLeafId) ?? findParentSplitContext(node.b, targetLeafId);
}

/**
 * Records saved split-group placement context for any persisted split leaf
 * with a `backendSessionId` that could not be hydrated during startup, so a
 * subsequent manual "Go to" attach can re-seat the tab back into its group.
 */
export function collectUnhydratedSplitPlacements(
  groups: readonly SplitGroup[],
  leaves: Readonly<Record<string, PersistedSplitLeafMeta>>,
  paneIdMap: ReadonlyMap<string, string>,
): Map<string, UnhydratedSplitPlacement> {
  const placements = new Map<string, UnhydratedSplitPlacement>();
  for (const group of groups) {
    const groupLeaves = leafPaneIds(group.tree);
    for (const oldLeafId of groupLeaves) {
      if (paneIdMap.has(oldLeafId)) continue;
      const meta = leaves[oldLeafId];
      if (!meta?.backendSessionId || placements.has(meta.backendSessionId)) continue;
      const ctx = findParentSplitContext(group.tree, oldLeafId);
      const preferredOldPeers = [
        ...(ctx?.siblingLeafIds ?? []),
        ...groupLeaves.filter((id) => id !== oldLeafId),
      ];
      const peerPaneIds: string[] = [];
      for (const oldPeerId of preferredOldPeers) {
        const mapped = paneIdMap.get(oldPeerId);
        if (mapped && !peerPaneIds.includes(mapped)) peerPaneIds.push(mapped);
      }
      placements.set(meta.backendSessionId, {
        groupId: group.id,
        ...(group.name ? { groupName: group.name } : {}),
        oldLeafId,
        peerPaneIds,
        direction: ctx?.direction ?? "row",
        position: ctx?.position ?? "after",
        ratio: ctx?.ratio ?? 0.5,
        meta,
      });
    }
  }
  return placements;
}

/**
 * Re-seats a manually reattached tab into its saved split group when that
 * group (or a surviving peer from a collapsed 2-pane group) is still present
 * and has room below `MAX_SPLIT_PANES`. Otherwise returns `seated: false` so
 * the caller keeps it as a flat tab.
 */
export function reseatIntoSavedSplitGroup(
  groups: readonly SplitGroup[],
  tabs: readonly { id: string }[],
  tabId: string,
  placement: UnhydratedSplitPlacement,
): { groups: SplitGroup[]; seated: boolean } {
  if (findGroupForPane(groups, tabId)) return { groups: [...groups], seated: false };
  const liveTabIds = new Set(tabs.map((tab) => tab.id));
  if (!liveTabIds.has(tabId)) return { groups: [...groups], seated: false };

  const existingGroup = groups.find((group) => group.id === placement.groupId);
  if (existingGroup && leafPaneIds(existingGroup.tree).length < MAX_SPLIT_PANES) {
    const anchor =
      placement.peerPaneIds.find((id) => id !== tabId && hasPane(existingGroup.tree, id)) ??
      leafPaneIds(existingGroup.tree).find((id) => id !== tabId);
    if (anchor) {
      const nextTree = splitPane(
        existingGroup.tree,
        anchor,
        tabId,
        placement.direction,
        placement.position,
        placement.ratio,
      );
      if (nextTree && nextTree.kind === "branch") {
        return {
          groups: upsertSplitGroup(groups, nextTree, {
            groupId: existingGroup.id,
            name: existingGroup.name,
            activePaneId: tabId,
          }),
          seated: true,
        };
      }
    }
  }

  const peerId = placement.peerPaneIds.find((id) => id !== tabId && liveTabIds.has(id));
  if (!peerId) return { groups: [...groups], seated: false };

  const peerGroup = findGroupForPane(groups, peerId);
  if (peerGroup) {
    if (leafPaneIds(peerGroup.tree).length >= MAX_SPLIT_PANES) {
      return { groups: [...groups], seated: false };
    }
    const nextTree = splitPane(
      peerGroup.tree,
      peerId,
      tabId,
      placement.direction,
      placement.position,
      placement.ratio,
    );
    if (nextTree && nextTree.kind === "branch") {
      return {
        groups: upsertSplitGroup(groups, nextTree, {
          groupId: peerGroup.id,
          name: peerGroup.name,
          activePaneId: tabId,
        }),
        seated: true,
      };
    }
    return { groups: [...groups], seated: false };
  }

  const nextTree = splitPane(
    leaf(peerId),
    peerId,
    tabId,
    placement.direction,
    placement.position,
    placement.ratio,
  );
  if (nextTree && nextTree.kind === "branch") {
    return {
      groups: upsertSplitGroup(groups, nextTree, {
        groupId: placement.groupId,
        name: placement.groupName,
        activePaneId: tabId,
      }),
      seated: true,
    };
  }
  return { groups: [...groups], seated: false };
}

export type RestoreStep = "wait" | "open-fallback-shell" | "restore";

/**
 * What the panel does next while a saved strip is waiting to be restored.
 *
 * Restoring needs the host's session list, which under load can take longer
 * than any fixed timeout (and a reload after a crash is exactly when the host
 * is busy). So the timeout only releases the fresh-shell fallback, so the dock
 * is not empty; the restore itself waits for the listing to settle and never
 * gives up. Until it has run, the saved strip is left untouched.
 *
 * `settled` means the host was listed. A listing that FAILED is not an empty
 * one: restoring from it would find no session for any saved tab, open a fresh
 * shell and let the persisted strip be overwritten with it, which is how a
 * transient failure used to lose every tab. A failure opens the fallback shell
 * at once (the dock is usable) and waits: the strip stays as saved, and a later
 * successful listing (`retryListing`) restores it. If every retry fails the
 * strip stays frozen for the rest of this page, so new tabs here are not saved
 * and the next reload still finds the old ones.
 */
export function restoreStep(input: {
  pending: boolean;
  settled: boolean;
  /** The host's session listing failed (and may be retried). */
  failed: boolean;
  timedOut: boolean;
  hasTabs: boolean;
  requestWillOpenFirstTab: boolean;
  fallbackOpened: boolean;
}): RestoreStep {
  if (!input.pending) return "wait";
  if (input.settled) return "restore";
  if ((input.timedOut || input.failed) && !input.hasTabs && !input.requestWillOpenFirstTab && !input.fallbackOpened) {
    return "open-fallback-shell";
  }
  return "wait";
}

/**
 * Puts restored tabs ahead of whatever the dock opened while it waited (a
 * request's tab, the fallback shell). Whether the fallback shell was typed
 * into is not known cheaply, so it is kept, after the restored tabs; but it
 * does not keep focus over the tabs being restored. A tab the reader or a
 * request chose keeps focus.
 */
export function mergeRestoredTabs(
  restored: TabState,
  existing: TabState,
  fallbackShellId: string | null,
  maxTabs: number,
): TabState {
  const tabs = [...restored.tabs, ...existing.tabs].slice(0, maxTabs);
  const keepExisting = existing.activeId !== null && existing.activeId !== fallbackShellId;
  const wanted = keepExisting ? existing.activeId : (restored.activeId ?? existing.activeId);
  return { tabs, activeId: wanted !== null && tabs.some((tab) => tab.id === wanted) ? wanted : (tabs[0]?.id ?? null) };
}

/** Whether a saved strip is worth holding the dock empty for until adoption has listed sessions. */
export function stripWorthWaitingFor(strip: PersistedTabStrip | null): boolean {
  return strip !== null && strip.order.some((id) => Boolean(strip.leaves[id]?.backendSessionId));
}
