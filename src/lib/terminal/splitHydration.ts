/**
 * Pure split-layout hydration and persistence-guard planner.
 *
 * Mirrors `reloadRestore.ts`: every decision about mapping persisted split
 * leaves to current tabs, spawning replacement terminal tabs on cold restart,
 * filtering durable vs transient metadata, and guarding `localStorage` against
 * incomplete-hydration overwrites lives here as pure functions so Vitest can
 * exercise them directly without mounting `TerminalPanel.svelte`.
 *
 * Two distinct hydration modes:
 * - **Reload** (`restoredIdMap !== null`): detached PTYs survived a webview
 *   reload and `buildRestoredStrip` mapped old tab IDs to new attached tabs.
 *   Split leaves resolve through `restoredIdMap` (or `reclaimAdopted`), apply
 *   full persisted metadata, and never pair a dead `backendSessionId` leaf
 *   with an unrelated live tab.
 * - **Cold restart** (`restoredIdMap === null`): no detached sessions survived.
 *   Saved `tab-N` IDs are NEVER matched by raw identity (which would stamp an
 *   old `tab-1`'s metadata onto a fresh default shell). Instead, terminal
 *   leaves match unused existing tabs by launcher (reusing the default shell
 *   only for a matching shell leaf) and spawn replacement terminal tabs for
 *   remaining leaves while honoring `MAX_SPLIT_PANES`, `MAX_STRIP_TABS`, and
 *   remaining session capacity. Only durable user metadata (`userNamed`,
 *   `name`, `pinned`, `checkout`) is applied to cold-restart terminal tabs;
 *   transient runtime titles and launch names from dead sessions are omitted.
 */

import { composeWorkspaceWithStrip, type PersistedTabStrip } from "./reloadRestore";
import {
  leafPaneIds,
  MAX_SPLIT_PANES,
  parsePersistedSplitWorkspace,
  remapSplitGroups,
  type PersistedSplitLeafMeta,
  type SplitGroup,
} from "./splitTree";
import {
  activateTab,
  LAUNCHERS,
  MAX_STRIP_TABS,
  openAttachedChildTab,
  openBrowserTab,
  openFileTab,
  openSnippetTab,
  openTab,
  renameTab,
  setTabTitle,
  toggleTabPinned,
  type LauncherKind,
  type TabState,
} from "./tabs";

export type SplitHydrationMode = "reload" | "cold-restart";

export interface ReclaimedSessionFact {
  readonly sessionId: string;
  readonly launcher: LauncherKind;
  readonly title?: string;
}

export interface ParsedSplitWorkspace {
  readonly groups: readonly SplitGroup[];
  readonly activeGroupId: string | null;
  readonly leaves: Record<string, PersistedSplitLeafMeta>;
}

export interface SplitHydrationInput {
  /** Parsed persisted split workspace from `gitpulse.terminal.splitLayout:<repo>`. */
  readonly workspace: ParsedSplitWorkspace;
  /** Current tab state before hydration. */
  readonly tabState: TabState;
  /**
   * Mapping from persisted tab id -> new tab id returned by `buildRestoredStrip`
   * on a webview reload, or `null` on a cold restart (when no detached sessions
   * were restored).
   */
  readonly restoredIdMap: ReadonlyMap<string, string> | null;
  /** Whether the host supports browser tabs (`$hostPlatform.browser_sessions`). */
  readonly browserSessions: boolean;
  /**
   * Optional callback to reclaim an adopted detached session by backend id
   * (used when a split leaf references a live detached session not already in
   * `restoredIdMap`). Returns `null` on cold restart or when unavailable.
   */
  readonly reclaimAdopted?: (sessionId: string) => ReclaimedSessionFact | null;
  /**
   * Maximum number of new terminal process tabs that may be spawned without
   * exceeding `currentSessionLimit()`. Existing tabs reused in place do not
   * consume this budget. Defaults to `Infinity`.
   */
  readonly maxNewSessions?: number;
  /** Maximum total tabs allowed in the strip. Defaults to `MAX_STRIP_TABS`. */
  readonly maxStripTabs?: number;
}

export interface SplitHydrationResult {
  readonly tabState: TabState;
  readonly groups: readonly SplitGroup[];
  readonly paneIdMap: ReadonlyMap<string, string>;
  readonly mode: SplitHydrationMode;
  /**
   * True when every persisted split group was reconstructed without dropping
   * any leaf (e.g. due to session capacity limits).
   */
  readonly complete: boolean;
  /** Number of replacement terminal tabs spawned during cold-restart hydration. */
  readonly spawnedCount: number;
  /** Number of persisted split leaves that could not be materialized. */
  readonly droppedLeaves: number;
}

function isProcessLauncher(launcher: string): launcher is LauncherKind {
  return LAUNCHERS.some((entry) => entry.kind === launcher);
}

/**
 * Applies persisted leaf metadata to a hydrated tab.
 *
 * - In `"reload"` mode (default): restores full metadata for a live reattached
 *   session, including `launchName`, `title`, `userNamed`, `name`, `pinned`,
 *   and `kept`.
 * - In `"cold-restart"` mode: applies only durable user metadata (`userNamed`,
 *   `name` when user-named or non-launch-seeded, `pinned`, `checkout`, and
 *   `kept` for file tabs), omitting transient runtime `title` and `launchName`
 *   from dead sessions.
 */
export function applyPersistedLeafMeta(
  state: TabState,
  tabId: string,
  meta: PersistedSplitLeafMeta | undefined,
  options: { mode?: SplitHydrationMode } = {},
): TabState {
  if (!meta) return state;
  const mode = options.mode ?? "reload";
  let next = state;
  const current = next.tabs.find((tab) => tab.id === tabId);
  if (!current) return next;

  if (mode === "reload") {
    if (meta.launchName && !current.launchName) {
      next = {
        ...next,
        tabs: next.tabs.map((tab) =>
          tab.id === tabId
            ? { ...tab, launchName: meta.launchName, ...(tab.name ? {} : { name: meta.launchName }) }
            : tab,
        ),
      };
    }
    if (meta.userNamed && meta.name && !current.userNamed) {
      next = renameTab(next, tabId, meta.name);
    } else if (meta.name && !current.name && !current.userNamed) {
      next = {
        ...next,
        tabs: next.tabs.map((tab) => (tab.id === tabId ? { ...tab, name: tab.name ?? meta.name } : tab)),
      };
    }
    const latest = next.tabs.find((tab) => tab.id === tabId);
    if (meta.title && latest && !latest.title) {
      next = setTabTitle(next, tabId, meta.title);
    }
  } else {
    // Cold restart: apply only durable user metadata (`userNamed`, `name`,
    // `pinned`, `checkout`) and omit transient `title` / `launchName`.
    if (meta.userNamed && meta.name && !current.userNamed) {
      next = renameTab(next, tabId, meta.name);
    } else if (meta.name && !meta.launchName && !current.name && !current.userNamed) {
      next = {
        ...next,
        tabs: next.tabs.map((tab) => (tab.id === tabId ? { ...tab, name: tab.name ?? meta.name } : tab)),
      };
    }
    if (meta.checkout && !current.checkout) {
      next = {
        ...next,
        tabs: next.tabs.map((tab) => (tab.id === tabId ? { ...tab, checkout: meta.checkout } : tab)),
      };
    }
  }

  if (meta.pinned) {
    next = toggleTabPinned(next, tabId, true);
  }
  if (meta.kept) {
    // By id: the restored pane is this tab, whatever its path is spelled as.
    next = {
      ...next,
      tabs: next.tabs.map((tab) => (tab.id === tabId && tab.launcher === "file" ? { ...tab, kept: true } : tab)),
    };
  }
  return next;
}

/**
 * Computes the remaining budget for spawning new terminal process tabs without
 * exceeding `sessionLimit`. Accounts for both already-registered sessions in
 * `registeredKeys` and unmounted terminal tabs already present in `tabState`.
 */
export function remainingSessionBudget(input: {
  sessionLimit: number;
  registeredCount: number;
  registeredKeys: ReadonlySet<string>;
  tabState: TabState;
}): number {
  const unmountedTerminalTabs = input.tabState.tabs.filter(
    (tab) => isProcessLauncher(tab.launcher) && !input.registeredKeys.has(tab.id),
  ).length;
  return Math.max(0, input.sessionLimit - input.registeredCount - unmountedTerminalTabs);
}

/**
 * Plans split-layout hydration for either a webview reload (`restoredIdMap`
 * present) or a cold restart (`restoredIdMap === null`).
 */
export function planSplitHydration(input: SplitHydrationInput): SplitHydrationResult {
  const { workspace, restoredIdMap, browserSessions, reclaimAdopted } = input;
  const maxNewSessions = Math.max(0, input.maxNewSessions ?? Number.POSITIVE_INFINITY);
  const maxStripTabs = Math.max(0, Math.min(MAX_STRIP_TABS, input.maxStripTabs ?? MAX_STRIP_TABS));
  const mode: SplitHydrationMode = restoredIdMap !== null ? "reload" : "cold-restart";

  const paneIdMap = new Map<string, string>();
  // In reload mode, start from the restored strip's old->new tab id map.
  // In cold-restart mode, NEVER pre-populate raw `tab-N -> tab-N` identity:
  // a fresh default shell `tab-1` must not inherit a dead `tab-1`'s metadata.
  if (restoredIdMap !== null) {
    for (const [oldId, newId] of restoredIdMap) {
      paneIdMap.set(oldId, newId);
    }
  }

  let nextState = input.tabState;
  const usedCurrentTabs = new Set<string>();
  const seenPersistedLeaves = new Set<string>();
  let spawnedCount = 0;
  let droppedLeaves = 0;

  for (const group of workspace.groups) {
    const groupLeaves = leafPaneIds(group.tree).slice(0, MAX_SPLIT_PANES);
    for (const leafId of groupLeaves) {
      if (seenPersistedLeaves.has(leafId)) continue;
      seenPersistedLeaves.add(leafId);

      const mappedId = paneIdMap.get(leafId);
      if (mappedId !== undefined && usedCurrentTabs.has(mappedId)) continue;

      const meta = workspace.leaves[leafId];
      if (mappedId !== undefined) {
        usedCurrentTabs.add(mappedId);
        nextState = applyPersistedLeafMeta(nextState, mappedId, meta, { mode: "reload" });
        continue;
      }

      if (!meta) {
        droppedLeaves += 1;
        continue;
      }

      if (meta.launcher === "file") {
        if (nextState.tabs.length >= maxStripTabs) {
          droppedLeaves += 1;
          continue;
        }
        if (meta.snippet) {
          const openedSnippet = openSnippetTab(nextState, {
            title: meta.snippet.title,
            content: meta.snippet.content,
            reuseExisting: false,
            focus: false,
          });
          if (openedSnippet.id) {
            nextState = applyPersistedLeafMeta(openedSnippet.state, openedSnippet.id, meta, { mode });
            paneIdMap.set(leafId, openedSnippet.id);
            usedCurrentTabs.add(openedSnippet.id);
          } else {
            droppedLeaves += 1;
          }
          continue;
        }
        const opened = openFileTab(nextState, {
          filePath: meta.filePath,
          checkout: meta.checkout,
          line: meta.revealLine ?? null,
          column: meta.revealColumn ?? null,
          reuseExisting: false,
          focus: false,
        });
        if (opened.id) {
          nextState = applyPersistedLeafMeta(opened.state, opened.id, meta, { mode });
          paneIdMap.set(leafId, opened.id);
          usedCurrentTabs.add(opened.id);
        } else {
          droppedLeaves += 1;
        }
        continue;
      }

      if (meta.launcher === "browser") {
        if (browserSessions && nextState.tabs.length < maxStripTabs) {
          const opened = openBrowserTab(nextState, meta.url);
          if (opened.id) {
            nextState = applyPersistedLeafMeta(
              { ...opened.state, activeId: nextState.activeId ?? opened.id },
              opened.id,
              meta,
              { mode },
            );
            paneIdMap.set(leafId, opened.id);
            usedCurrentTabs.add(opened.id);
            continue;
          }
        }
        droppedLeaves += 1;
        continue;
      }

      if (meta.backendSessionId && reclaimAdopted) {
        const reclaimed = reclaimAdopted(meta.backendSessionId);
        if (reclaimed && nextState.tabs.length < maxStripTabs) {
          const attached = openAttachedChildTab(nextState, {
            sessionId: reclaimed.sessionId,
            parentSessionId: meta.parentSessionId,
            launcher: reclaimed.launcher,
            title: meta.parentSessionId ? (reclaimed.title ?? null) : null,
            focus: false,
          });
          if (attached.id) {
            let hydrated = attached.state;
            if (!meta.parentSessionId && reclaimed.title) {
              hydrated = setTabTitle(hydrated, attached.id, reclaimed.title);
            }
            nextState = applyPersistedLeafMeta(hydrated, attached.id, meta, { mode: "reload" });
            paneIdMap.set(leafId, attached.id);
            usedCurrentTabs.add(attached.id);
            continue;
          }
        }
      }

      // After a reload restore, a session leaf whose backend PTY is gone has
      // no tab; pairing it with any other tab of its launcher would split the
      // wrong live session.
      if (mode === "reload" && meta.backendSessionId) {
        droppedLeaves += 1;
        continue;
      }

      // Match an unused existing tab of the same launcher (reusing the default
      // shell only for a matching shell leaf, never for claude/codex/etc.).
      const fallbackExisting = nextState.tabs.find(
        (tab) =>
          !usedCurrentTabs.has(tab.id) &&
          tab.launcher === meta.launcher &&
          (!tab.checkout || tab.checkout === meta.checkout),
      );
      if (fallbackExisting) {
        nextState = applyPersistedLeafMeta(nextState, fallbackExisting.id, meta, { mode });
        paneIdMap.set(leafId, fallbackExisting.id);
        usedCurrentTabs.add(fallbackExisting.id);
        continue;
      }

      // Cold restart: spawn a replacement terminal tab for remaining missing
      // terminal leaves while honoring MAX_STRIP_TABS and session capacity.
      if (
        mode === "cold-restart" &&
        isProcessLauncher(meta.launcher) &&
        nextState.tabs.length < maxStripTabs &&
        spawnedCount < maxNewSessions
      ) {
        const openedState = openTab(nextState, meta.launcher);
        if (openedState !== nextState) {
          const created = openedState.tabs[openedState.tabs.length - 1];
          nextState = { ...openedState, activeId: nextState.activeId ?? created.id };
          nextState = applyPersistedLeafMeta(nextState, created.id, meta, { mode: "cold-restart" });
          paneIdMap.set(leafId, created.id);
          usedCurrentTabs.add(created.id);
          spawnedCount += 1;
          continue;
        }
      }

      droppedLeaves += 1;
    }
  }

  const groups = remapSplitGroups(workspace.groups, paneIdMap);
  if (groups.length > 0) {
    const targetGroup =
      (workspace.activeGroupId
        ? groups.find((group) => group.id === workspace.activeGroupId)
        : null) ?? groups[0];
    const preferredPane = targetGroup.activePaneId ?? leafPaneIds(targetGroup.tree)[0];
    if (preferredPane && workspace.activeGroupId !== null) {
      nextState = activateTab(nextState, preferredPane);
    }
  }

  const complete = groups.length === workspace.groups.length && droppedLeaves === 0;
  return {
    tabState: nextState,
    groups,
    paneIdMap,
    mode,
    complete,
    spawnedCount,
    droppedLeaves,
  };
}

/**
 * Decides what to persist to `gitpulse.terminal.splitLayout:<repo>`.
 *
 * When `preserveSavedGroups` is true (hydration was incomplete or produced
 * zero groups while `existingRaw` already holds saved split groups) and the
 * user has not yet performed an explicit layout mutation, never overwrite or
 * erase the saved `groups`. If a live `strip` exists, it is merged alongside
 * the preserved `existingRaw` workspace; otherwise `localStorage` is left
 * untouched.
 */
export function resolveSplitPersistence(input: {
  readonly existingRaw: string | null;
  readonly serializedGroups: string | null;
  readonly strip: PersistedTabStrip | null;
  readonly preserveSavedGroups: boolean;
}): { readonly shouldWrite: boolean; readonly payload: string | null } {
  if (input.preserveSavedGroups && input.existingRaw) {
    const existingWorkspace = parsePersistedSplitWorkspace(input.existingRaw);
    if (existingWorkspace && existingWorkspace.groups.length > 0) {
      if (!input.strip) {
        return { shouldWrite: false, payload: input.existingRaw };
      }
      const merged = composeWorkspaceWithStrip(input.existingRaw, input.strip);
      return { shouldWrite: merged !== input.existingRaw, payload: merged };
    }
  }
  const payload = composeWorkspaceWithStrip(input.serializedGroups, input.strip);
  return { shouldWrite: true, payload };
}
