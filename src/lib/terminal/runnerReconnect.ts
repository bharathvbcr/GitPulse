// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Reconnecting a remote runner's ended tab where it stands.
 *
 * What a terminal view attaches to is fixed when it mounts, so an ended view is
 * never pointed at a new terminal: a new tab opens on the reconnected one in
 * the ended tab's place, and only then does the ended tab go.
 */
import type { TerminalSpawned } from "./runResult";
import { replacePane, type SplitGroup } from "./splitTree";
import { closeTab, openAttachedChildTab, type TabState } from "./tabs";

type AttachOptions = Omit<Parameters<typeof openAttachedChildTab>[1], "sessionId" | "spawned">;

/**
 * The strip and the splits with `endedTabId` replaced by a tab on `terminal`,
 * at the same position and in the same split pane. Null when there is no such
 * tab, or no tab can open even with its place free: nothing is to be dropped.
 */
export function replaceEndedTab(
  state: TabState,
  groups: readonly SplitGroup[],
  endedTabId: string,
  terminal: TerminalSpawned,
  options: AttachOptions,
): { state: TabState; groups: SplitGroup[]; id: string } | null {
  const at = state.tabs.findIndex((tab) => tab.id === endedTabId);
  const ended = state.tabs[at];
  if (!ended) return null;
  // Its place counts as free, so a full strip can still reconnect.
  const opened = openAttachedChildTab(closeTab(state, endedTabId), {
    ...options,
    title: options.title ?? ended.name ?? null,
    sessionId: terminal.id,
    spawned: terminal,
  });
  const id = opened.id;
  if (!id) return null;
  if (!opened.opened) return { state: opened.state, groups: [...groups], id };
  const fresh = {
    ...opened.state.tabs.find((tab) => tab.id === id)!,
    // What the person and the launch gave the tab, not what its process did.
    ...(ended.name !== undefined && { name: ended.name }),
    ...(ended.launchName !== undefined && { launchName: ended.launchName }),
    ...(ended.userNamed !== undefined && { userNamed: ended.userNamed }),
    ...(ended.pinned !== undefined && { pinned: ended.pinned }),
    ...(ended.checkout !== undefined && { checkout: ended.checkout }),
  };
  const tabs = opened.state.tabs.filter((tab) => tab.id !== id);
  tabs.splice(at, 0, fresh);
  return {
    state: { ...opened.state, tabs },
    groups: groups.map((group) => {
      const tree = replacePane(group.tree, endedTabId, id);
      if (tree === group.tree || tree?.kind !== "branch") return group;
      return { ...group, tree, ...(group.activePaneId === endedTabId ? { activePaneId: id } : {}) };
    }),
    id,
  };
}

/**
 * Reconnects `runnerSessionId` and hands its terminal to `open`. A refused
 * reconnect rejects as it came, with `open` never called, so the ended tab
 * stays. A tab that did not open rejects saying that the session is connected.
 */
export async function reconnectRunnerTab(steps: {
  runnerSessionId: string;
  reconnect: (params: { sessionId: string }) => Promise<TerminalSpawned>;
  open: (terminal: TerminalSpawned) => Promise<void>;
  describe: (cause: unknown) => string;
}): Promise<void> {
  const terminal = await steps.reconnect({ sessionId: steps.runnerSessionId });
  try {
    await steps.open(terminal);
  } catch (cause) {
    throw new Error(`The session is reconnected, but its terminal tab did not open: ${steps.describe(cause)}`);
  }
}
