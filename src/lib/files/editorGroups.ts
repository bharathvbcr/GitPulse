// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The Code page's editor groups: up to three tab strips side by side, one of
 * them active. A group owns only which tabs it has and which is shown; the text
 * and the draft of a file belong to `openDocuments`, so a file open in two
 * groups is one document.
 *
 * Every function here is pure. Closing the last tab of a group removes the
 * group, except that one (possibly empty) group always remains.
 */

import {
  activateEditorTab,
  activeEditorTab,
  closeEditorTabs,
  editorTabKey,
  emptyEditorTabs,
  openPinned,
  type EditorTab,
  type EditorTabState,
} from "./editorTabs";
import { holdDocument } from "./openDocuments";

export const MAX_EDITOR_GROUPS = 3;
/** Fixed, reused ids: a claim left by a closed group is always found again and dropped. */
export const EDITOR_GROUP_IDS: readonly string[] = ["1", "2", "3"];

export interface EditorGroup {
  id: string;
  tabs: EditorTabState;
  /** Share of the editor area's width; the shares of all groups add up to 1. */
  size: number;
}

export interface EditorGroupsState {
  /** Left to right; never empty. */
  groups: EditorGroup[];
  activeId: string;
}

/** The name a group gives the open-file store, so one group's close is not another's. */
export function editorGroupHolder(groupId: string): string {
  return `code-page:${groupId}`;
}

export function singleEditorGroup(tabs: EditorTabState = emptyEditorTabs()): EditorGroupsState {
  return { groups: [{ id: EDITOR_GROUP_IDS[0], tabs, size: 1 }], activeId: EDITOR_GROUP_IDS[0] };
}

export function groupById(state: EditorGroupsState, id: string): EditorGroup | undefined {
  return state.groups.find((group) => group.id === id);
}

export function activeEditorGroup(state: EditorGroupsState): EditorGroup {
  return groupById(state, state.activeId) ?? state.groups[0];
}

/** The path of the file tab `group` shows; null when it shows a diff or nothing. */
export function shownFilePath(group: EditorGroup): string | null {
  const tab = activeEditorTab(group.tabs);
  return tab && tab.kind !== "diff" ? tab.path : null;
}

export function filePathsOf(group: EditorGroup): string[] {
  return group.tabs.tabs.filter((tab) => tab.kind !== "diff").map((tab) => tab.path);
}

export function focusEditorGroup(state: EditorGroupsState, id: string): EditorGroupsState {
  return state.activeId === id || !groupById(state, id) ? state : { ...state, activeId: id };
}

/** Replaces one group's tabs. A group left empty goes, unless it is the only one. */
export function withGroupTabs(
  state: EditorGroupsState,
  id: string,
  change: (tabs: EditorTabState) => EditorTabState,
): EditorGroupsState {
  const group = groupById(state, id);
  if (!group) return state;
  const tabs = change(group.tabs);
  if (tabs === group.tabs) return state;
  return dropEmptyGroups({
    ...state,
    groups: state.groups.map((entry) => (entry.id === id ? { ...entry, tabs } : entry)),
  });
}

function dropEmptyGroups(state: EditorGroupsState): EditorGroupsState {
  let { groups, activeId } = state;
  while (groups.length > 1) {
    const at = groups.findIndex((group) => group.tabs.tabs.length === 0);
    if (at < 0) break;
    const gone = groups[at];
    // The neighbour on the left takes the room (the right one for the first group).
    const heir = at > 0 ? at - 1 : 1;
    groups = groups
      .map((group, index) => (index === heir ? { ...group, size: group.size + gone.size } : group))
      .filter((_, index) => index !== at);
    if (activeId === gone.id) activeId = groups[at > 0 ? at - 1 : 0].id;
  }
  return groups === state.groups ? state : { groups, activeId };
}

export function closeInGroup(state: EditorGroupsState, id: string, keys: readonly string[]): EditorGroupsState {
  return withGroupTabs(state, id, (tabs) => closeEditorTabs(tabs, keys));
}

export function canSplitEditor(state: EditorGroupsState): boolean {
  return state.groups.length < MAX_EDITOR_GROUPS;
}

function insertGroupAfter(state: EditorGroupsState, sourceId: string, tab: EditorTab): EditorGroupsState {
  const at = state.groups.findIndex((group) => group.id === sourceId);
  const id = EDITOR_GROUP_IDS.find((candidate) => !groupById(state, candidate));
  if (at < 0 || !id || !canSplitEditor(state)) return state;
  const half = state.groups[at].size / 2;
  const groups = state.groups.map((group, index) => (index === at ? { ...group, size: half } : group));
  // A tab put in a group of its own is wanted there, so it is kept, not a preview.
  groups.splice(at + 1, 0, { id, size: half, tabs: { tabs: [{ ...tab, preview: false }], active: editorTabKey(tab) } });
  return { groups, activeId: id };
}

/** Shows the same tab in a new group to the right, which becomes active. */
export function splitEditorGroup(state: EditorGroupsState, id: string, key: string): EditorGroupsState {
  const tab = groupById(state, id)?.tabs.tabs.find((entry) => editorTabKey(entry) === key);
  return tab ? insertGroupAfter(state, id, tab) : state;
}

/**
 * Moves a tab to `index` of a group: a gap in that strip as it is before the
 * move. In a group that already has the tab, the two become one. The target
 * group ends up active, showing the moved tab.
 */
export function moveEditorTab(
  state: EditorGroupsState,
  fromId: string,
  key: string,
  toId: string,
  index: number,
): EditorGroupsState {
  const from = groupById(state, fromId);
  const to = groupById(state, toId);
  const moving = from?.tabs.tabs.find((tab) => editorTabKey(tab) === key);
  if (!from || !to || !moving) return state;
  const existingAt = to.tabs.tabs.findIndex((tab) => editorTabKey(tab) === key);
  const gap = Math.max(0, Math.min(to.tabs.tabs.length, Math.trunc(index)));
  const rest = to.tabs.tabs.filter((tab) => editorTabKey(tab) !== key);
  const at = existingAt >= 0 && existingAt < gap ? gap - 1 : gap;
  if (fromId === toId && at === existingAt) {
    return { ...withGroupTabs(state, toId, (tabs) => activateEditorTab(tabs, key)), activeId: toId };
  }
  // A group has one preview tab. One arriving from elsewhere is kept instead.
  const placed: EditorTab = { ...moving, preview: fromId === toId && moving.preview };
  const target: EditorTabState = { tabs: [...rest.slice(0, at), placed, ...rest.slice(at)], active: key };
  const groups = state.groups.map((group) => {
    if (group.id === toId) return { ...group, tabs: target };
    if (group.id === fromId) return { ...group, tabs: closeEditorTabs(group.tabs, [key]) };
    return group;
  });
  return dropEmptyGroups({ groups, activeId: toId });
}

/** The group a tab goes to with "Move to next group", or `"new"` for a split, or null when neither would change anything. */
export function nextGroupFor(state: EditorGroupsState, id: string): string | "new" | null {
  const at = state.groups.findIndex((group) => group.id === id);
  if (at < 0) return null;
  if (state.groups.length > 1) return state.groups[(at + 1) % state.groups.length].id;
  return state.groups[at].tabs.tabs.length > 1 ? "new" : null;
}

export function moveTabToNextGroup(state: EditorGroupsState, id: string, key: string): EditorGroupsState {
  const next = nextGroupFor(state, id);
  if (next === null) return state;
  if (next !== "new") return moveEditorTab(state, id, key, next, Number.MAX_SAFE_INTEGER);
  const tab = groupById(state, id)?.tabs.tabs.find((entry) => editorTabKey(entry) === key);
  if (!tab) return state;
  const split = insertGroupAfter(state, id, tab);
  return split === state ? state : closeInGroup(split, id, [key]);
}

/** Opens a file in the group after the active one, making that group when the active one is the last and there is room. */
export function openFileToSide(state: EditorGroupsState, path: string): EditorGroupsState {
  if (!path) return state;
  const at = state.groups.findIndex((group) => group.id === state.activeId);
  const active = state.groups[at];
  if (!active) return state;
  const open = (tabs: EditorTabState) => openPinned(tabs, path);
  // An empty editor has no side to open to.
  if (active.tabs.tabs.length === 0) return withGroupTabs(state, active.id, open);
  if (at === state.groups.length - 1 && canSplitEditor(state)) {
    return insertGroupAfter(state, active.id, open(emptyEditorTabs()).tabs[0]);
  }
  const next = state.groups[(at + 1) % state.groups.length];
  return { ...withGroupTabs(state, next.id, open), activeId: next.id };
}

/** New shares after the divider right of group `index` moved so the group on its left is `leftWidth` px wide. */
export function resizeEditorGroups(
  state: EditorGroupsState,
  index: number,
  leftWidth: number,
  widths: readonly number[],
  minWidth: number,
): EditorGroupsState {
  const total = widths.reduce((sum, width) => sum + width, 0);
  const pair = (widths[index] ?? 0) + (widths[index + 1] ?? 0);
  if (widths.length !== state.groups.length || index < 0 || index + 1 >= widths.length) return state;
  if (!Number.isFinite(leftWidth) || total <= 0 || pair < 2 * minWidth) return state;
  const left = Math.max(minWidth, Math.min(pair - minWidth, leftWidth));
  const next = widths.map((width, at) => (at === index ? left : at === index + 1 ? pair - left : width));
  return { ...state, groups: state.groups.map((group, at) => ({ ...group, size: next[at] / total })) };
}

/** One closed tab, with where it was, for "Reopen closed tab". */
export interface ClosedEditorTab {
  groupId: string;
  index: number;
  tab: EditorTab;
}

/** Remembers the tabs `keys` of a group just before they close; the last one is reopened first. A tab is remembered once. */
export function rememberClosed(
  closed: readonly ClosedEditorTab[],
  group: EditorGroup,
  keys: readonly string[],
): ClosedEditorTab[] {
  const closing = new Set(keys);
  const added = group.tabs.tabs
    .map((tab, index) => ({ groupId: group.id, index, tab }))
    .filter((entry) => closing.has(editorTabKey(entry.tab)));
  const again = new Set(added.map((entry) => editorTabKey(entry.tab)));
  return [...closed.filter((entry) => !again.has(editorTabKey(entry.tab))), ...added];
}

/** Puts the most recently closed tab back where it was, or last in the active group when its group is gone. */
export function reopenClosedTab(
  state: EditorGroupsState,
  closed: readonly ClosedEditorTab[],
): { state: EditorGroupsState; closed: ClosedEditorTab[] } {
  const last = closed.at(-1);
  if (!last) return { state, closed: [] };
  const home = groupById(state, last.groupId) ?? activeEditorGroup(state);
  const key = editorTabKey(last.tab);
  const next = withGroupTabs(state, home.id, (tabs) => {
    if (tabs.tabs.some((tab) => editorTabKey(tab) === key)) return activateEditorTab(tabs, key);
    const list = tabs.tabs.slice();
    // Its place means nothing in another group's strip, where it goes last.
    list.splice(home.id === last.groupId ? Math.min(last.index, list.length) : list.length, 0, { ...last.tab, preview: false });
    return { tabs: list, active: key };
  });
  return { state: { ...next, activeId: home.id }, closed: closed.slice(0, -1) };
}

export type EditorTabAction =
  | "close"
  | "close-others"
  | "close-right"
  | "close-saved"
  | "close-all"
  | "reopen"
  | "pin"
  | "split-right"
  | "move-next-group"
  | "copy-path"
  | "reveal"
  | "open-file"
  | "open-changes"
  | "send-file"
  | "add-to-tray"
  | "send-diff";

export interface EditorTabMenuItem {
  id: string;
  label: string;
  hint?: string;
  disabled?: boolean;
  separatorBefore?: boolean;
  /** Set for a list of choices: the current one is marked. */
  checked?: boolean;
}

/** The keys an action on `key` closes, in tab order. `isDirty` answers for a path. */
export function tabsToClose(
  tabs: EditorTabState,
  action: EditorTabAction,
  key: string,
  isDirty: (path: string) => boolean,
): string[] {
  const keys = tabs.tabs.map(editorTabKey);
  const at = keys.indexOf(key);
  switch (action) {
    case "close":
      return at < 0 ? [] : [key];
    case "close-others":
      return at < 0 ? [] : keys.filter((other) => other !== key);
    case "close-right":
      return at < 0 ? [] : keys.slice(at + 1);
    case "close-saved":
      // A diff tab holds no edits of its own.
      return tabs.tabs.filter((tab) => tab.kind === "diff" || !isDirty(tab.path)).map(editorTabKey);
    case "close-all":
      return keys;
    default:
      return [];
  }
}

export interface EditorTabMenuContext {
  state: EditorGroupsState;
  groupId: string;
  key: string;
  isDirty: (path: string) => boolean;
  /** The file has uncommitted changes to show or send. */
  hasChanges: boolean;
  /** A plain folder outside any repository: no Git, no agent sends. */
  browsing: boolean;
  canReopen: boolean;
  hints?: Partial<Record<EditorTabAction, string>>;
}

export function editorTabMenuItems(context: EditorTabMenuContext): EditorTabMenuItem[] {
  const { state, groupId, key, isDirty, hasChanges, browsing, canReopen } = context;
  const group = groupById(state, groupId);
  const tab = group?.tabs.tabs.find((entry) => editorTabKey(entry) === key);
  if (!group || !tab) return [];
  const closes = (action: EditorTabAction) => tabsToClose(group.tabs, action, key, isDirty).length > 0;
  const isDiff = tab.kind === "diff";
  const item = (id: EditorTabAction, label: string, extra: Partial<EditorTabMenuItem> = {}): EditorTabMenuItem => ({
    id,
    label,
    ...(context.hints?.[id] ? { hint: context.hints[id] } : {}),
    ...extra,
  });
  const items = [
    item("close", "Close"),
    item("close-others", "Close others", { disabled: !closes("close-others") }),
    item("close-right", "Close to the right", { disabled: !closes("close-right") }),
    item("close-saved", "Close saved", { disabled: !closes("close-saved") }),
    item("close-all", "Close all"),
    item("reopen", "Reopen closed tab", { disabled: !canReopen }),
    item("pin", "Pin", { disabled: !tab.preview, separatorBefore: true }),
    item("split-right", "Split right", {
      disabled: !canSplitEditor(state),
      ...(canSplitEditor(state) ? {} : { hint: `${MAX_EDITOR_GROUPS} groups at most` }),
    }),
    item("move-next-group", "Move to next group", { disabled: nextGroupFor(state, groupId) === null }),
    item("copy-path", "Copy path", { separatorBefore: true }),
    item("reveal", "Reveal in explorer"),
  ];
  if (browsing) return items;
  items.push(
    isDiff
      ? item("open-file", "Open file")
      : item("open-changes", "Open changes", { disabled: !hasChanges }),
    item("send-file", "Send file to agent", { separatorBefore: true }),
    item("add-to-tray", "Add to context tray"),
    item("send-diff", "Send diff to agent", { disabled: !hasChanges }),
  );
  return items;
}

/** One file one group shows. */
export interface ShownDocument {
  groupId: string;
  path: string;
}

/**
 * The open-file store's holds for what the groups show. New holds are taken
 * before old ones are released: a file that moves between groups, or whose
 * group is replaced, would otherwise be dropped with its text in between.
 */
export function createDocumentHolds(hold: typeof holdDocument = holdDocument) {
  const held = new Map<string, () => void>();
  return {
    sync(repo: string | null, shown: readonly ShownDocument[]): void {
      const wanted = new Set<string>();
      if (repo) {
        for (const { groupId, path } of shown) {
          const id = `${groupId}\u0000${repo}\u0000${path}`;
          wanted.add(id);
          if (!held.has(id)) held.set(id, hold(repo, path, editorGroupHolder(groupId)));
        }
      }
      for (const [id, release] of [...held]) {
        if (wanted.has(id)) continue;
        held.delete(id);
        release();
      }
    },
  };
}

/** What an editor group asks the Code page to do. The page owns every group's tabs, so a group changes nothing itself. */
export interface EditorGroupActions {
  focus(groupId: string): void;
  activate(groupId: string, key: string): void;
  pin(groupId: string, key: string): void;
  run(groupId: string, action: EditorTabAction, key: string): void;
  /** Drops the tab `key` of `fromId` into gap `index` of `groupId`. */
  move(fromId: string, key: string, groupId: string, index: number): void;
  revealDirectory(dir: string): void;
  openLinkedFile(path: string, line: number | null, column: number | null): void;
  openFileAt(path: string, line: number | null): void;
  openInEditor(path: string): void;
  openInDefaultApp(path: string): void;
  inspectInDiff(path: string): void;
  /** `wasActive` is whether the group already had the keyboard when the button was pressed. */
  toggleBlame(groupId: string, wasActive: boolean): void;
  save(path: string, content: string): Promise<void>;
  draftChange(path: string, content: string, sourceContent: string): void;
  requestDiscard(path: string): Promise<boolean>;
  reloadFromDisk(path: string): Promise<void>;
  overwrite(path: string): Promise<void>;
}
