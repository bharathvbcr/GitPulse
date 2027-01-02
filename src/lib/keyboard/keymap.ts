// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { HostOS } from "../platform";

export type KeyActionScope =
  | "global"
  | "diff"
  | "terminal"
  | "tasks"
  | "leader"
  | "view:code"
  | "view:conflicts"
  | "view:github"
  | "view:history"
  | "view:mavi";
export type KeyActionCategory =
  | "Navigation"
  | "Workspace"
  | "Views"
  | "Appearance"
  | "Agents & Triage"
  | "Git"
  | "Diff"
  | "Code"
  | "Tasks"
  | "Conflicts"
  | "GitHub"
  | "Manvi";

export type KeybindingActionId =
  | "palette.open"
  | "shortcuts.open"
  | "settings.open"
  | "dock.toggle"
  | "terminal.dock"
  | "search.find"
  | "repo.open"
  | "repo.open_tab"
  | "repo.clone"
  | "repo.close_tab"
  | "repo.reopen_tab"
  | "repo.next_tab"
  | "repo.prev_tab"
  | "repo.tab_1"
  | "repo.tab_2"
  | "repo.tab_3"
  | "repo.tab_4"
  | "repo.tab_5"
  | "repo.tab_6"
  | "repo.tab_7"
  | "repo.tab_8"
  | "repo.tab_9"
  | "repo.move_tab_left"
  | "repo.move_tab_right"
  | "git.refresh"
  | "appearance.toggle_theme"
  | "zoom.in"
  | "zoom.out"
  | "zoom.reset"
  | "zen.toggle"
  | "surface.fleet"
  | "fleet.open"
  | "surface.agents"
  | "agents.open"
  | "view.work"
  | "view.code"
  | "view.history"
  | "view.insights"
  | "view.mavi"
  | "focus.toggle"
  | "agent.next"
  | "agent.prev"
  | "agent.next_urgent"
  | "mavi.approve"
  | "mavi.deny"
  | "mavi.next_waiting"
  | "mavi.prev_waiting"
  | "worktree.next_review"
  | "worktree.prev_review"
  | "diff.next_file"
  | "diff.prev_file"
  | "diff.next_hunk"
  | "diff.prev_hunk"
  | "diff.rail_next_file"
  | "diff.rail_prev_file"
  | "diff.find"
  | "diff.find_next"
  | "diff.find_prev"
  | "diff.open_in_editor"
  | "diff.toggle_history"
  | "diff.toggle_turns"
  | "diff.stage_line"
  | "diff.unstage_line"
  | "code.goto_definition"
  | "git.stage_file"
  | "git.unstage_file"
  | "git.stage_hunk"
  | "git.unstage_hunk"
  | "git.quick_commit"
  | "git.undo_op"
  | "git.redo_op"
  | "git.amend_commit"
  | "git.discard_changes"
  | "git.fetch"
  | "git.pull"
  | "git.push"
  | "git.stash_save"
  | "git.stash_pop"
  | "git.create_branch"
  | "git.checkout_branch"
  | "git.graph_next"
  | "git.graph_prev"
  | "git.graph_pick"
  | "code.toggle_explorer"
  | "code.toggle_dashboard"
  | "code.split_editor"
  | "code.reopen_closed_tab"
  | "code.next_group"
  | "code.toggle_history"
  | "code.history_older"
  | "code.history_newer"
  | "code.open_in_editor"
  | "code.find"
  | "code.goto_line"
  | "tasks.toggle_select_space"
  | "tasks.delete_selected"
  | "tasks.quick_enhance"
  | "tasks.toggle_select"
  | "tasks.nudge_up"
  | "tasks.nudge_down"
  | "tasks.move_prev_column"
  | "tasks.move_next_column"
  | "tasks.focus_search"
  | "tasks.create"
  | "tasks.focus_quick_add"
  | "tasks.copy_for_agent"
  | "tasks.open_selected"
  | "conflicts.save"
  | "conflicts.next"
  | "conflicts.prev"
  | "github.focus_filter"
  | "github.next_pr"
  | "github.prev_pr"
  | "mavi.find_in_thread"
  | "mavi.rail_next_thread"
  | "mavi.rail_prev_thread";

export interface KeybindingSpec {
  readonly id: KeybindingActionId;
  /** Legacy action ID from the old KEYBINDING_SPECS table, if renamed. */
  readonly legacyId?: KeybindingActionId;
  readonly label: string;
  readonly description: string;
  readonly category: KeyActionCategory;
  readonly scope: KeyActionScope;
  /** macOS-first canonical chord string (e.g. `"⌘K"`, `"⌃`"`, `"⌥⌘1"`, `"F10"`). */
  readonly defaultMac: string;
  /** Windows/Linux canonical chord string. */
  readonly defaultOther: string;
  /** Portable keymapStore config chord (e.g. `"CmdOrCtrl+K"`, `"ViewMod+1"`). */
  readonly defaultConfig: string;
  /** Whether the chord still fires when focus is inside an input/textarea. */
  readonly allowInInput?: boolean;
  /** Optional feature id (spec 005) that must not be off for this binding to run. */
  readonly feature?: string;
  /** Native menu item id, if mirrored into the desktop menu bar. */
  readonly nativeMenuId?: string;
}

/**
 * Single canonical catalog of all managed Waylode keyboard actions.
 * Owns action IDs, labels, descriptions, scopes, default chords, input rules,
 * feature gates, and native menu IDs.
 */
export const UNIFIED_ACTION_CATALOG: readonly KeybindingSpec[] = [
  // Navigation & Workspace
  { id: "palette.open", label: "Command palette", description: "Open command palette", category: "Navigation", scope: "global", defaultMac: "⌘K", defaultOther: "Ctrl+K", defaultConfig: "CmdOrCtrl+K", allowInInput: true, nativeMenuId: "palette" },
  { id: "shortcuts.open", label: "Keyboard shortcuts", description: "Open shortcuts sheet", category: "Navigation", scope: "global", defaultMac: "⌘/", defaultOther: "Ctrl+/", defaultConfig: "CmdOrCtrl+/", allowInInput: true },
  { id: "settings.open", label: "Settings", description: "Open Settings modal", category: "Workspace", scope: "global", defaultMac: "⌘,", defaultOther: "Ctrl+,", defaultConfig: "CmdOrCtrl+,", allowInInput: true, nativeMenuId: "settings" },
  { id: "terminal.dock", legacyId: "dock.toggle", label: "Toggle Terminal dock", description: "Show or hide terminal dock", category: "Workspace", scope: "global", defaultMac: "⌃`", defaultOther: "Ctrl+`", defaultConfig: "Ctrl+`", allowInInput: true, feature: "hide:terminal", nativeMenuId: "terminal-dock" },
  { id: "search.find", label: "Find in Page / Commit Search", description: "Focus page find or commit search", category: "Navigation", scope: "global", defaultMac: "⌘F", defaultOther: "Ctrl+F", defaultConfig: "CmdOrCtrl+F", allowInInput: true, nativeMenuId: "focus-filter" },
  { id: "code.goto_definition", label: "Go to definition", description: "Jump to DevMap symbol definition (F12 / gd)", category: "Navigation", scope: "global", defaultMac: "F12", defaultOther: "F12", defaultConfig: "F12" },

  // File & Repository Tabs
  { id: "repo.open", label: "Open Repository", description: "Open Repository…", category: "Workspace", scope: "global", defaultMac: "⌘O", defaultOther: "Ctrl+O", defaultConfig: "CmdOrCtrl+O", nativeMenuId: "open" },
  { id: "repo.open_tab", label: "Open Repository (new tab)", description: "Open Repository… (new tab)", category: "Workspace", scope: "global", defaultMac: "⌘T", defaultOther: "Ctrl+T", defaultConfig: "CmdOrCtrl+T" },
  { id: "repo.clone", label: "Clone Repository", description: "Clone repository…", category: "Workspace", scope: "global", defaultMac: "⌘⇧O", defaultOther: "Ctrl+Shift+O", defaultConfig: "CmdOrCtrl+Shift+O", nativeMenuId: "clone" },
  { id: "repo.close_tab", label: "Close Repository Tab", description: "Close active repository tab", category: "Workspace", scope: "global", defaultMac: "⌘⇧W", defaultOther: "Ctrl+Shift+W", defaultConfig: "CmdOrCtrl+Shift+W", nativeMenuId: "close-tab" },
  { id: "repo.reopen_tab", label: "Reopen Closed Repository", description: "Reopen closed repository tab", category: "Workspace", scope: "global", defaultMac: "⌘⇧Y", defaultOther: "Ctrl+Shift+Y", defaultConfig: "CmdOrCtrl+Shift+Y", nativeMenuId: "reopen-repo-tab" },
  { id: "repo.next_tab", label: "Next Repository Tab", description: "Cycle to next repository tab", category: "Workspace", scope: "global", defaultMac: "⌃Tab", defaultOther: "Ctrl+Tab", defaultConfig: "Ctrl+Tab", allowInInput: true, nativeMenuId: "next-repo-tab" },
  { id: "repo.prev_tab", label: "Previous Repository Tab", description: "Cycle to previous repository tab", category: "Workspace", scope: "global", defaultMac: "⌃⇧Tab", defaultOther: "Ctrl+Shift+Tab", defaultConfig: "Ctrl+Shift+Tab", allowInInput: true, nativeMenuId: "prev-repo-tab" },
  { id: "repo.tab_1", label: "Repository Tab 1", description: "Jump to repository tab 1", category: "Workspace", scope: "global", defaultMac: "⌘1", defaultOther: "Ctrl+1", defaultConfig: "CmdOrCtrl+1", allowInInput: true, nativeMenuId: "repo-tab-1" },
  { id: "repo.tab_2", label: "Repository Tab 2", description: "Jump to repository tab 2", category: "Workspace", scope: "global", defaultMac: "⌘2", defaultOther: "Ctrl+2", defaultConfig: "CmdOrCtrl+2", allowInInput: true, nativeMenuId: "repo-tab-2" },
  { id: "repo.tab_3", label: "Repository Tab 3", description: "Jump to repository tab 3", category: "Workspace", scope: "global", defaultMac: "⌘3", defaultOther: "Ctrl+3", defaultConfig: "CmdOrCtrl+3", allowInInput: true, nativeMenuId: "repo-tab-3" },
  { id: "repo.tab_4", label: "Repository Tab 4", description: "Jump to repository tab 4", category: "Workspace", scope: "global", defaultMac: "⌘4", defaultOther: "Ctrl+4", defaultConfig: "CmdOrCtrl+4", allowInInput: true, nativeMenuId: "repo-tab-4" },
  { id: "repo.tab_5", label: "Repository Tab 5", description: "Jump to repository tab 5", category: "Workspace", scope: "global", defaultMac: "⌘5", defaultOther: "Ctrl+5", defaultConfig: "CmdOrCtrl+5", allowInInput: true, nativeMenuId: "repo-tab-5" },
  { id: "repo.tab_6", label: "Repository Tab 6", description: "Jump to repository tab 6", category: "Workspace", scope: "global", defaultMac: "⌘6", defaultOther: "Ctrl+6", defaultConfig: "CmdOrCtrl+6", allowInInput: true, nativeMenuId: "repo-tab-6" },
  { id: "repo.tab_7", label: "Repository Tab 7", description: "Jump to repository tab 7", category: "Workspace", scope: "global", defaultMac: "⌘7", defaultOther: "Ctrl+7", defaultConfig: "CmdOrCtrl+7", allowInInput: true, nativeMenuId: "repo-tab-7" },
  { id: "repo.tab_8", label: "Repository Tab 8", description: "Jump to repository tab 8", category: "Workspace", scope: "global", defaultMac: "⌘8", defaultOther: "Ctrl+8", defaultConfig: "CmdOrCtrl+8", allowInInput: true, nativeMenuId: "repo-tab-8" },
  { id: "repo.tab_9", label: "Last Repository Tab", description: "Jump to last repository tab", category: "Workspace", scope: "global", defaultMac: "⌘9", defaultOther: "Ctrl+9", defaultConfig: "CmdOrCtrl+9", allowInInput: true, nativeMenuId: "repo-tab-9" },
  { id: "repo.move_tab_left", label: "Move Repository Tab Left", description: "Move the focused repository tab left", category: "Workspace", scope: "global", defaultMac: "⌃⇧←", defaultOther: "Ctrl+Shift+ArrowLeft", defaultConfig: "Ctrl+Shift+ArrowLeft" },
  { id: "repo.move_tab_right", label: "Move Repository Tab Right", description: "Move the focused repository tab right", category: "Workspace", scope: "global", defaultMac: "⌃⇧→", defaultOther: "Ctrl+Shift+ArrowRight", defaultConfig: "Ctrl+Shift+ArrowRight" },
  { id: "git.refresh", label: "Refresh", description: "Refresh repository status and history", category: "Workspace", scope: "global", defaultMac: "⌘R", defaultOther: "Ctrl+R", defaultConfig: "CmdOrCtrl+R", nativeMenuId: "refresh" },

  // Appearance
  { id: "appearance.toggle_theme", label: "Toggle Dark / Light", description: "Toggle dark / light appearance", category: "Appearance", scope: "global", defaultMac: "⌘⇧T", defaultOther: "Ctrl+Shift+T", defaultConfig: "CmdOrCtrl+Shift+T", nativeMenuId: "toggle-theme" },
  { id: "zoom.in", label: "Zoom in", description: "Increase interface zoom", category: "Appearance", scope: "global", defaultMac: "⌘+", defaultOther: "Ctrl+=", defaultConfig: "CmdOrCtrl+=", allowInInput: true, nativeMenuId: "zoom-in" },
  { id: "zoom.out", label: "Zoom out", description: "Decrease interface zoom", category: "Appearance", scope: "global", defaultMac: "⌘-", defaultOther: "Ctrl+-", defaultConfig: "CmdOrCtrl+-", allowInInput: true, nativeMenuId: "zoom-out" },
  { id: "zoom.reset", label: "Actual size", description: "Reset interface zoom", category: "Appearance", scope: "global", defaultMac: "⌘0", defaultOther: "Ctrl+0", defaultConfig: "CmdOrCtrl+0", allowInInput: true, nativeMenuId: "reset-zoom" },
  { id: "zen.toggle", label: "Toggle Zen Mode", description: "Hide secondary chrome for distraction-free focus", category: "Appearance", scope: "global", defaultMac: "⌥⇧Z", defaultOther: "Alt+Shift+Z", defaultConfig: "Alt+Shift+Z" },

  // Views & Surfaces
  { id: "fleet.open", legacyId: "surface.fleet", label: "Open Fleet", description: "Open Fleet surface", category: "Views", scope: "global", defaultMac: "⌘⇧F", defaultOther: "Ctrl+Shift+F", defaultConfig: "CmdOrCtrl+Shift+F", feature: "surface:fleet", nativeMenuId: "fleet" },
  { id: "agents.open", legacyId: "surface.agents", label: "Open Agents", description: "Open Agents surface", category: "Views", scope: "global", defaultMac: "⌘⇧A", defaultOther: "Ctrl+Shift+A", defaultConfig: "CmdOrCtrl+Shift+A", feature: "surface:agents", nativeMenuId: "agents" },
  { id: "view.work", label: "Open Work", description: "Switch to Work view", category: "Views", scope: "global", defaultMac: "F10", defaultOther: "F10", defaultConfig: "F10", feature: "view:work", nativeMenuId: "tab-work" },
  { id: "view.code", label: "Open Code", description: "Switch to Code view", category: "Views", scope: "global", defaultMac: "⌥⌘1", defaultOther: "Ctrl+Shift+1", defaultConfig: "ViewMod+1", feature: "view:code", nativeMenuId: "tab-code" },
  { id: "view.history", label: "Open History", description: "Switch to History view", category: "Views", scope: "global", defaultMac: "⌥⌘2", defaultOther: "Ctrl+Shift+2", defaultConfig: "ViewMod+2", feature: "view:history", nativeMenuId: "tab-history" },
  { id: "view.insights", label: "Open Insights", description: "Switch to Insights view", category: "Views", scope: "global", defaultMac: "⌥⌘3", defaultOther: "Ctrl+Shift+3", defaultConfig: "ViewMod+3", feature: "view:insights", nativeMenuId: "tab-insights" },
  { id: "view.mavi", label: "Open Manvi", description: "Switch to Manvi view", category: "Views", scope: "global", defaultMac: "⌥⌘4", defaultOther: "Ctrl+Shift+4", defaultConfig: "ViewMod+4", feature: "view:mavi", nativeMenuId: "tab-mavi" },

  // Agents & Triage
  { id: "agent.next", label: "Next agent", description: "Cycle to next agent session", category: "Agents & Triage", scope: "global", defaultMac: "⌘]", defaultOther: "Ctrl+]", defaultConfig: "CmdOrCtrl+]" },
  { id: "agent.prev", label: "Previous agent", description: "Cycle to previous agent session", category: "Agents & Triage", scope: "global", defaultMac: "⌘[", defaultOther: "Ctrl+[", defaultConfig: "CmdOrCtrl+[" },
  // Not ⌘⇧U: on macOS that is the Repository menu's Push (the owner's assignment, 2026-12-07).
  { id: "agent.next_urgent", label: "Next urgent agent", description: "Jump to next agent needing input", category: "Agents & Triage", scope: "global", defaultMac: "⌘⇧J", defaultOther: "Ctrl+Shift+J", defaultConfig: "CmdOrCtrl+Shift+J" },
  { id: "focus.toggle", label: "Toggle Agent Focus", description: "Hide secondary views and focus Work + Manvi + Dock", category: "Agents & Triage", scope: "global", defaultMac: "⌘⇧Z", defaultOther: "Ctrl+Shift+Z", defaultConfig: "CmdOrCtrl+Shift+Z" },
  { id: "mavi.approve", label: "Approve Manvi request", description: "Approve active Manvi permission prompt", category: "Agents & Triage", scope: "global", defaultMac: "⌘Enter", defaultOther: "Ctrl+Enter", defaultConfig: "CmdOrCtrl+Enter" },
  { id: "mavi.deny", label: "Deny Manvi request", description: "Deny active Manvi permission prompt", category: "Agents & Triage", scope: "global", defaultMac: "⌘⌫", defaultOther: "Ctrl+Backspace", defaultConfig: "CmdOrCtrl+Backspace" },
  { id: "mavi.next_waiting", label: "Next waiting Manvi thread", description: "Jump to next Manvi thread awaiting input (]w)", category: "Agents & Triage", scope: "global", defaultMac: "]w", defaultOther: "]w", defaultConfig: "]w" },
  { id: "mavi.prev_waiting", label: "Previous waiting Manvi thread", description: "Jump to previous Manvi thread awaiting input ([w)", category: "Agents & Triage", scope: "global", defaultMac: "[w", defaultOther: "[w", defaultConfig: "[w" },
  { id: "worktree.next_review", label: "Next worktree review", description: "Step to next worktree in review stepper (]l)", category: "Agents & Triage", scope: "global", defaultMac: "]l", defaultOther: "]l", defaultConfig: "]l" },
  { id: "worktree.prev_review", label: "Previous worktree review", description: "Step to previous worktree in review stepper ([l)", category: "Agents & Triage", scope: "global", defaultMac: "[l", defaultOther: "[l", defaultConfig: "[l" },

  // Git workflow actions
  { id: "git.quick_commit", label: "Quick commit", description: "Stage all changes and commit with a message", category: "Git", scope: "global", defaultMac: "⌘⇧Enter", defaultOther: "Ctrl+Shift+Enter", defaultConfig: "CmdOrCtrl+Shift+Enter", nativeMenuId: "quick-commit" },
  { id: "git.undo_op", label: "Undo last Git operation", description: "Undo the most recent recorded Git operation snapshot", category: "Git", scope: "global", defaultMac: "⌥⌘Z", defaultOther: "Ctrl+Alt+Z", defaultConfig: "CmdOrCtrl+Alt+Z", nativeMenuId: "undo-op" },
  { id: "git.redo_op", label: "Redo Git operation", description: "Redo the most recently undone Git operation", category: "Git", scope: "global", defaultMac: "⌥⇧⌘Z", defaultOther: "Ctrl+Alt+Shift+Z", defaultConfig: "CmdOrCtrl+Alt+Shift+Z", nativeMenuId: "redo-op" },
  { id: "git.amend_commit", label: "Amend commit", description: "Toggle amend mode in the commit composer", category: "Git", scope: "global", defaultMac: "⌘⇧M", defaultOther: "Ctrl+Shift+M", defaultConfig: "CmdOrCtrl+Shift+M" },
  { id: "git.fetch", label: "Fetch remotes", description: "Fetch updates from all configured remotes", category: "Git", scope: "global", defaultMac: "⌘⇧K", defaultOther: "Ctrl+Shift+K", defaultConfig: "CmdOrCtrl+Shift+K", nativeMenuId: "fetch" },
  { id: "git.pull", label: "Pull", description: "Pull changes from the upstream branch", category: "Git", scope: "global", defaultMac: "⌘⇧P", defaultOther: "Ctrl+Shift+P", defaultConfig: "CmdOrCtrl+Shift+P", nativeMenuId: "pull" },
  { id: "git.push", label: "Push", description: "Push current branch commits to remote", category: "Git", scope: "global", defaultMac: "⌘⇧G", defaultOther: "Ctrl+Shift+G", defaultConfig: "CmdOrCtrl+Shift+G", nativeMenuId: "push" },
  { id: "git.stash_save", label: "Stash working tree", description: "Save uncommitted changes to a new stash entry", category: "Git", scope: "global", defaultMac: "⌘⇧S", defaultOther: "Ctrl+Shift+S", defaultConfig: "CmdOrCtrl+Shift+S", nativeMenuId: "stash" },
  { id: "git.stash_pop", label: "Pop stash", description: "Apply and remove the latest stash entry", category: "Git", scope: "global", defaultMac: "⌥⌘S", defaultOther: "Ctrl+Alt+S", defaultConfig: "CmdOrCtrl+Alt+S", nativeMenuId: "stash-pop" },
  { id: "git.create_branch", label: "Create branch", description: "Create a new local Git branch", category: "Git", scope: "global", defaultMac: "⌘⇧B", defaultOther: "Ctrl+Shift+B", defaultConfig: "CmdOrCtrl+Shift+B", nativeMenuId: "create-branch" },
  { id: "git.checkout_branch", label: "Checkout branch", description: "Open branch switcher to checkout a branch", category: "Git", scope: "global", defaultMac: "⌥⌘B", defaultOther: "Ctrl+Alt+B", defaultConfig: "CmdOrCtrl+Alt+B" },
  { id: "git.graph_next", label: "Next commit in graph", description: "Select the next commit in the commit graph (]c)", category: "Git", scope: "global", defaultMac: "]c", defaultOther: "]c", defaultConfig: "]c" },
  { id: "git.graph_prev", label: "Previous commit in graph", description: "Select the previous commit in the commit graph ([c)", category: "Git", scope: "global", defaultMac: "[c", defaultOther: "[c", defaultConfig: "[c" },
  { id: "git.graph_pick", label: "Pick commit or branch to move", description: "Pick up the selected commit or branch in the commit graph, to drop with Enter", category: "Git", scope: "view:history", defaultMac: "g", defaultOther: "g", defaultConfig: "g" },

  // Diff & file staging actions
  { id: "diff.find", label: "Find in diff", description: "Find in this diff", category: "Diff", scope: "diff", defaultMac: "⌘F", defaultOther: "Ctrl+F", defaultConfig: "CmdOrCtrl+F", allowInInput: true },
  { id: "diff.find_next", label: "Next diff match", description: "Jump to next search match in diff", category: "Diff", scope: "diff", defaultMac: "F3", defaultOther: "F3", defaultConfig: "F3", allowInInput: true },
  { id: "diff.find_prev", label: "Previous diff match", description: "Jump to previous search match in diff", category: "Diff", scope: "diff", defaultMac: "⇧F3", defaultOther: "Shift+F3", defaultConfig: "Shift+F3", allowInInput: true },
  { id: "diff.open_in_editor", label: "Open diff file in editor", description: "Open active diff file in preferred editor", category: "Diff", scope: "diff", defaultMac: "o", defaultOther: "o", defaultConfig: "o" },
  { id: "diff.toggle_history", label: "Toggle diff history rail", description: "Commit history in the file rail, and back to the files", category: "Diff", scope: "diff", defaultMac: "⌥H", defaultOther: "Alt+H", defaultConfig: "Alt+H" },
  { id: "diff.toggle_turns", label: "Toggle diff turns rail", description: "Toggle agent turns in the diff rail", category: "Diff", scope: "diff", defaultMac: "⌥T", defaultOther: "Alt+T", defaultConfig: "Alt+T" },
  { id: "diff.next_hunk", label: "Next diff hunk", description: "Jump to next block of changes in diff", category: "Diff", scope: "diff", defaultMac: "⌥PgDn", defaultOther: "Alt+PageDown", defaultConfig: "Alt+PageDown" },
  { id: "diff.prev_hunk", label: "Previous diff hunk", description: "Jump to previous block of changes in diff", category: "Diff", scope: "diff", defaultMac: "⌥PgUp", defaultOther: "Alt+PageUp", defaultConfig: "Alt+PageUp" },
  { id: "diff.rail_next_file", label: "Next file in diff change", description: "Open next file in this change", category: "Diff", scope: "diff", defaultMac: "⌥↓", defaultOther: "Alt+ArrowDown", defaultConfig: "Alt+ArrowDown" },
  { id: "diff.rail_prev_file", label: "Previous file in diff change", description: "Open previous file in this change", category: "Diff", scope: "diff", defaultMac: "⌥↑", defaultOther: "Alt+ArrowUp", defaultConfig: "Alt+ArrowUp" },
  { id: "diff.next_file", label: "Next diff file", description: "Jump to next file in diff rail (]f)", category: "Diff", scope: "diff", defaultMac: "]f", defaultOther: "]f", defaultConfig: "]f" },
  { id: "diff.prev_file", label: "Previous diff file", description: "Jump to previous file in diff rail ([f)", category: "Diff", scope: "diff", defaultMac: "[f", defaultOther: "[f", defaultConfig: "[f" },
  { id: "diff.stage_line", label: "Stage diff line", description: "Stage selected line or hunk (s)", category: "Diff", scope: "diff", defaultMac: "s", defaultOther: "s", defaultConfig: "s" },
  { id: "diff.unstage_line", label: "Unstage diff line", description: "Unstage selected line or hunk (u)", category: "Diff", scope: "diff", defaultMac: "u", defaultOther: "u", defaultConfig: "u" },
  { id: "git.stage_file", label: "Stage file", description: "Stage the currently selected file", category: "Git", scope: "diff", defaultMac: "⇧S", defaultOther: "Shift+S", defaultConfig: "Shift+S" },
  { id: "git.unstage_file", label: "Unstage file", description: "Unstage the currently selected file", category: "Git", scope: "diff", defaultMac: "⇧U", defaultOther: "Shift+U", defaultConfig: "Shift+U" },
  { id: "git.stage_hunk", label: "Stage hunk", description: "Stage the active diff hunk", category: "Git", scope: "diff", defaultMac: "a", defaultOther: "a", defaultConfig: "a" },
  { id: "git.unstage_hunk", label: "Unstage hunk", description: "Unstage the active diff hunk", category: "Git", scope: "diff", defaultMac: "⇧A", defaultOther: "Shift+A", defaultConfig: "Shift+A" },
  { id: "git.discard_changes", label: "Discard changes", description: "Discard uncommitted changes to the selected file (with confirmation)", category: "Git", scope: "diff", defaultMac: "⇧D", defaultOther: "Shift+D", defaultConfig: "Shift+D" },

  // Code viewer actions (view:code)
  { id: "code.toggle_explorer", label: "Toggle file explorer", description: "Show or hide the file explorer sidebar", category: "Code", scope: "view:code", defaultMac: "⌘B", defaultOther: "Ctrl+B", defaultConfig: "CmdOrCtrl+B", allowInInput: true },
  { id: "code.toggle_dashboard", label: "Toggle Live pulse", description: "Show or hide the Live pulse side pane", category: "Code", scope: "view:code", defaultMac: "⌘⇧D", defaultOther: "Ctrl+Shift+D", defaultConfig: "CmdOrCtrl+Shift+D", allowInInput: true },
  { id: "code.split_editor", label: "Split editor right", description: "Split the editor to the right", category: "Code", scope: "view:code", defaultMac: "⌘\\", defaultOther: "Ctrl+\\", defaultConfig: "CmdOrCtrl+\\", allowInInput: true },
  { id: "code.reopen_closed_tab", label: "Reopen closed tab", description: "Reopen the last closed tab", category: "Code", scope: "view:code", defaultMac: "⌥⇧T", defaultOther: "Alt+Shift+T", defaultConfig: "Alt+Shift+T" },
  { id: "code.next_group", label: "Next editor group", description: "Go to the next editor group", category: "Code", scope: "view:code", defaultMac: "⌥⇧G", defaultOther: "Alt+Shift+G", defaultConfig: "Alt+Shift+G" },
  { id: "code.toggle_history", label: "Toggle file history", description: "Show or hide the open file's history", category: "Code", scope: "view:code", defaultMac: "⌥⇧H", defaultOther: "Alt+Shift+H", defaultConfig: "Alt+Shift+H" },
  { id: "code.history_older", label: "Older file version", description: "Show an older version of the open file", category: "Code", scope: "view:code", defaultMac: "⌥⇧[", defaultOther: "Alt+Shift+[", defaultConfig: "Alt+Shift+[" },
  { id: "code.history_newer", label: "Newer file version", description: "Show a newer version of the open file", category: "Code", scope: "view:code", defaultMac: "⌥⇧]", defaultOther: "Alt+Shift+]", defaultConfig: "Alt+Shift+]" },
  { id: "code.open_in_editor", label: "Open file in editor", description: "Open the active file in your preferred editor", category: "Code", scope: "view:code", defaultMac: "o", defaultOther: "o", defaultConfig: "o" },
  { id: "code.find", label: "Find in open file", description: "Find in the open file", category: "Code", scope: "view:code", defaultMac: "⌘F", defaultOther: "Ctrl+F", defaultConfig: "CmdOrCtrl+F", allowInInput: true },
  { id: "code.goto_line", label: "Go to line", description: "Jump to a line number in the open file", category: "Code", scope: "view:code", defaultMac: "⌘G", defaultOther: "Ctrl+G", defaultConfig: "CmdOrCtrl+G", allowInInput: true },

  // Tasks board actions (tasks)
  { id: "tasks.toggle_select", label: "Toggle card selection", description: "Select or deselect the focused card", category: "Tasks", scope: "tasks", defaultMac: "x", defaultOther: "x", defaultConfig: "x" },
  { id: "tasks.toggle_select_space", label: "Toggle card selection (Space)", description: "Toggle card selection when cards are selected (or with ⌘)", category: "Tasks", scope: "tasks", defaultMac: "Space", defaultOther: "Space", defaultConfig: "Space" },
  { id: "tasks.delete_selected", label: "Delete selected card(s)", description: "Delete selected card(s)", category: "Tasks", scope: "tasks", defaultMac: "Del", defaultOther: "Delete", defaultConfig: "Delete" },
  { id: "tasks.quick_enhance", label: "Quick-enhance card", description: "Quick-enhance focused card", category: "Tasks", scope: "tasks", defaultMac: "e", defaultOther: "e", defaultConfig: "e" },
  { id: "tasks.nudge_up", label: "Nudge card up", description: "Nudge focused card up in its column", category: "Tasks", scope: "tasks", defaultMac: "⌥↑", defaultOther: "Alt+ArrowUp", defaultConfig: "Alt+ArrowUp" },
  { id: "tasks.nudge_down", label: "Nudge card down", description: "Nudge focused card down in its column", category: "Tasks", scope: "tasks", defaultMac: "⌥↓", defaultOther: "Alt+ArrowDown", defaultConfig: "Alt+ArrowDown" },
  { id: "tasks.move_prev_column", label: "Move card to previous column", description: "Move focused card to previous status column", category: "Tasks", scope: "tasks", defaultMac: "←", defaultOther: "ArrowLeft", defaultConfig: "ArrowLeft" },
  { id: "tasks.move_next_column", label: "Move card to next column", description: "Move focused card to next status column", category: "Tasks", scope: "tasks", defaultMac: "→", defaultOther: "ArrowRight", defaultConfig: "ArrowRight" },
  { id: "tasks.focus_search", label: "Focus task search", description: "Focus task search filter", category: "Tasks", scope: "tasks", defaultMac: "/", defaultOther: "/", defaultConfig: "/" },
  { id: "tasks.create", label: "Create new task", description: "Create a new task", category: "Tasks", scope: "tasks", defaultMac: "n", defaultOther: "n", defaultConfig: "n" },
  { id: "tasks.focus_quick_add", label: "Focus quick-add", description: "Focus quick-add field", category: "Tasks", scope: "tasks", defaultMac: "a", defaultOther: "a", defaultConfig: "a" },
  { id: "tasks.copy_for_agent", label: "Copy cards for agent", description: "Copy selected cards for agent", category: "Tasks", scope: "tasks", defaultMac: "⌘⇧C", defaultOther: "Ctrl+Shift+C", defaultConfig: "CmdOrCtrl+Shift+C" },
  { id: "tasks.open_selected", label: "Open selected task", description: "Open single selected task", category: "Tasks", scope: "tasks", defaultMac: "o", defaultOther: "o", defaultConfig: "o" },

  // Conflict editor actions (view:conflicts)
  { id: "conflicts.save", label: "Save resolved conflicts", description: "Save resolved conflict file", category: "Conflicts", scope: "view:conflicts", defaultMac: "⌘S", defaultOther: "Ctrl+S", defaultConfig: "CmdOrCtrl+S", allowInInput: true },
  { id: "conflicts.next", label: "Next conflict", description: "Jump to next conflict (hold ⇧ for unresolved only)", category: "Conflicts", scope: "view:conflicts", defaultMac: "⌥↓", defaultOther: "Alt+ArrowDown", defaultConfig: "Alt+ArrowDown", allowInInput: true },
  { id: "conflicts.prev", label: "Previous conflict", description: "Jump to previous conflict (hold ⇧ for unresolved only)", category: "Conflicts", scope: "view:conflicts", defaultMac: "⌥↑", defaultOther: "Alt+ArrowUp", defaultConfig: "Alt+ArrowUp", allowInInput: true },

  // GitHub panel actions (view:github)
  { id: "github.focus_filter", label: "Focus PR filter", description: "Focus pull request filter input", category: "GitHub", scope: "view:github", defaultMac: "/", defaultOther: "/", defaultConfig: "/" },
  { id: "github.next_pr", label: "Next pull request", description: "Focus next pull request row", category: "GitHub", scope: "view:github", defaultMac: "j", defaultOther: "j", defaultConfig: "j" },
  { id: "github.prev_pr", label: "Previous pull request", description: "Focus previous pull request row", category: "GitHub", scope: "view:github", defaultMac: "k", defaultOther: "k", defaultConfig: "k" },

  // Manvi actions (view:mavi)
  { id: "mavi.find_in_thread", label: "Find in conversation", description: "Find in the active Manvi conversation", category: "Manvi", scope: "view:mavi", defaultMac: "⌘F", defaultOther: "Ctrl+F", defaultConfig: "CmdOrCtrl+F", allowInInput: true },
  { id: "mavi.rail_next_thread", label: "Next thread in rail", description: "Focus next thread in the Manvi rail", category: "Manvi", scope: "view:mavi", defaultMac: "j", defaultOther: "j", defaultConfig: "j" },
  { id: "mavi.rail_prev_thread", label: "Previous thread in rail", description: "Focus previous thread in the Manvi rail", category: "Manvi", scope: "view:mavi", defaultMac: "k", defaultOther: "k", defaultConfig: "k" },
];

/**
 * Minimal registry of keyboard shortcuts that intentionally remain fixed
 * outside `UNIFIED_ACTION_CATALOG` because they belong to the OS, the system
 * predefined Edit/Window menus, recovery hatches, or ARIA widget roving focus.
 *
 * Shown with a visible `Fixed` badge in `ShortcutsModal.svelte` and enforced by
 * the cross-layer guard test (`shortcutCatalogGuard.test.ts`).
 */
export interface FixedShortcutSpec {
  readonly id: string;
  readonly label: string;
  readonly keysMac: readonly string[];
  readonly keysOther: readonly string[];
  readonly reason: string;
  readonly kind: "os-reserved" | "aria-roving" | "recovery";
  /** Optional native menu item id if backed by a fixed native menu entry. */
  readonly nativeMenuId?: string;
}

export const FIXED_SHORTCUT_CATALOG: readonly FixedShortcutSpec[] = [
  { id: "system.edit.undo", label: "Undo", keysMac: ["⌘", "Z"], keysOther: ["Ctrl", "Z"], reason: "System Edit menu", kind: "os-reserved" },
  { id: "system.edit.redo", label: "Redo", keysMac: ["⌘", "⇧", "Z"], keysOther: ["Ctrl", "Y"], reason: "System Edit menu", kind: "os-reserved" },
  { id: "system.edit.cut", label: "Cut", keysMac: ["⌘", "X"], keysOther: ["Ctrl", "X"], reason: "System Edit menu", kind: "os-reserved" },
  { id: "system.edit.copy", label: "Copy", keysMac: ["⌘", "C"], keysOther: ["Ctrl", "C"], reason: "System Edit menu", kind: "os-reserved" },
  { id: "system.edit.paste", label: "Paste", keysMac: ["⌘", "V"], keysOther: ["Ctrl", "V"], reason: "System Edit menu", kind: "os-reserved" },
  { id: "system.edit.select_all", label: "Select All", keysMac: ["⌘", "A"], keysOther: ["Ctrl", "A"], reason: "System Edit menu", kind: "os-reserved" },
  { id: "system.window.close", label: "Close Window", keysMac: ["⌘", "W"], keysOther: ["Ctrl", "W"], reason: "OS-reserved", kind: "os-reserved" },
  { id: "system.app.quit", label: "Quit Waylode", keysMac: ["⌘", "Q"], keysOther: ["Alt", "F4"], reason: "OS-reserved", kind: "os-reserved" },
  { id: "system.dismiss", label: "Close dialog, popover, or find bar", keysMac: ["Esc"], keysOther: ["Esc"], reason: "OS-reserved", kind: "os-reserved" },
  { id: "system.context_menu", label: "Open context menu", keysMac: ["⇧", "F10"], keysOther: ["Shift", "F10"], reason: "OS-reserved", kind: "os-reserved" },
  { id: "system.shortcuts_menu", label: "Keyboard Shortcuts (Help menu)", keysMac: ["⌘", "/"], keysOther: ["Ctrl", "/"], reason: "Recovery shortcut", kind: "recovery", nativeMenuId: "shortcuts" },
  { id: "recovery.escape_hatch", label: "Reset keymap escape hatch", keysMac: ["Ctrl", "⌥", "⇧", "Esc"], keysOther: ["Ctrl", "Alt", "Shift", "Esc"], reason: "Recovery hatch", kind: "recovery" },
  { id: "aria.roving_tabs", label: "Move focus across tabs, menus, and lists", keysMac: ["← / →", "↑ / ↓", "Home / End"], keysOther: ["← / →", "↑ / ↓", "Home / End"], reason: "ARIA roving focus", kind: "aria-roving" },
  { id: "aria.activate", label: "Activate focused control or step find match", keysMac: ["Enter / Space"], keysOther: ["Enter / Space"], reason: "ARIA widget activation", kind: "aria-roving" },
];

/**
 * Legacy-compatible view of the canonical catalog (preserving historical IDs
 * `dock.toggle`, `surface.fleet`, `surface.agents` for older callers/tests).
 */
export const KEYBINDING_SPECS: readonly KeybindingSpec[] = UNIFIED_ACTION_CATALOG.map((spec) =>
  spec.legacyId ? { ...spec, id: spec.legacyId } : spec,
);

/** Look up a spec by canonical ID or legacy alias ID. */
export function findActionSpec(actionId: string): KeybindingSpec | undefined {
  return UNIFIED_ACTION_CATALOG.find((spec) => spec.id === actionId || spec.legacyId === actionId);
}

export interface ParsedChord {
  readonly meta: boolean;
  readonly ctrl: boolean;
  readonly alt: boolean;
  readonly shift: boolean;
  readonly key: string;
}

const KEY_ALIASES: Readonly<Record<string, string>> = {
  plus: "+",
  equal: "=",
  minus: "-",
  comma: ",",
  slash: "/",
  backquote: "`",
  escape: "esc",
  "⌫": "backspace",
  " ": "space",
  "←": "arrowleft",
  "→": "arrowright",
  "↑": "arrowup",
  "↓": "arrowdown",
  pgup: "pageup",
  pgdn: "pagedown",
};

export function normalizeKeyName(raw: string): string {
  if (raw === " ") return "space";
  const trimmed = raw.trim();
  if (!trimmed) return "";
  const lower = trimmed.toLowerCase();
  if (lower === "=" || lower === "+") return "+";
  return KEY_ALIASES[lower] ?? (trimmed.length === 1 ? lower : lower);
}

/**
 * Parses either symbolic macOS chords (`"⌥⌘1"`, `"⌃`"`, `"⌘⇧Z"`) or
 * `+`-delimited chords (`"Ctrl+Shift+1"`, `"CmdOrCtrl+K"`).
 */
export function parseChord(chord: string, os: HostOS = "macos"): ParsedChord | null {
  const input = chord.trim();
  if (!input) return null;

  let meta = false;
  let ctrl = false;
  let alt = false;
  let shift = false;
  let remainder = input;

  // Symbolic modifier prefixes
  if (/[⌘⌥⌃⇧]/.test(remainder)) {
    for (;;) {
      if (remainder.startsWith("⌘")) { meta = true; remainder = remainder.slice(1); continue; }
      if (remainder.startsWith("⌥")) { alt = true; remainder = remainder.slice(1); continue; }
      if (remainder.startsWith("⌃")) { ctrl = true; remainder = remainder.slice(1); continue; }
      if (remainder.startsWith("⇧")) { shift = true; remainder = remainder.slice(1); continue; }
      break;
    }
    const key = normalizeKeyName(remainder);
    if (!key) return null;
    return { meta, ctrl, alt, shift, key };
  }

  // A chord on the + key itself ends in "++", as formatParsedChord writes it.
  const parts = (input.endsWith("++") ? [...input.slice(0, -2).split("+"), "plus"] : input.split("+"))
    .map((p) => p.trim())
    .filter(Boolean);
  if (parts.length === 0) return null;
  const rawKey = parts.pop()!;
  for (const mod of parts) {
    const m = mod.toLowerCase();
    if (m === "cmdorctrl" || m === "primary" || m === "mod") {
      if (os === "macos") meta = true;
      else ctrl = true;
    } else if (m === "viewmod") {
      if (os === "macos") {
        alt = true;
        meta = true;
      } else {
        ctrl = true;
        shift = true;
      }
    } else if (m === "cmd" || m === "meta" || m === "super" || m === "command") {
      meta = true;
    } else if (m === "ctrl" || m === "control") {
      ctrl = true;
    } else if (m === "alt" || m === "option") {
      alt = true;
    } else if (m === "shift") {
      shift = true;
    } else {
      return null;
    }
  }
  const key = normalizeKeyName(rawKey);
  if (!key) return null;
  return { meta, ctrl, alt, shift, key };
}

export function canonicalChordKey(parsed: ParsedChord): string {
  const mods: string[] = [];
  if (parsed.ctrl) mods.push("ctrl");
  if (parsed.alt) mods.push("alt");
  if (parsed.shift) mods.push("shift");
  if (parsed.meta) mods.push("meta");
  return [...mods, parsed.key].join("+");
}

export function formatParsedChord(parsed: ParsedChord, os: HostOS): string {
  const keyLabel = parsed.key.length === 1 ? parsed.key.toUpperCase() : parsed.key.toUpperCase();
  if (os === "macos") {
    let prefix = "";
    if (parsed.ctrl) prefix += "⌃";
    if (parsed.alt) prefix += "⌥";
    if (parsed.shift) prefix += "⇧";
    if (parsed.meta) prefix += "⌘";
    return `${prefix}${keyLabel}`;
  }
  const parts: string[] = [];
  if (parsed.ctrl) parts.push("Ctrl");
  if (parsed.alt) parts.push("Alt");
  if (parsed.shift) parts.push("Shift");
  if (parsed.meta) parts.push("Meta");
  parts.push(keyLabel);
  return parts.join("+");
}

/** Converts any chord string (symbolic macOS or `+`-delimited) to a portable config chord. */
export function chordToConfigChord(chord: string, os: HostOS): string | null {
  const parsed = parseChord(chord, os);
  if (!parsed) return null;
  const parts: string[] = [];
  const isMac = os === "macos";
  if (isMac ? parsed.meta : parsed.ctrl) parts.push("CmdOrCtrl");
  if (isMac && parsed.ctrl) parts.push("Ctrl");
  if (!isMac && parsed.meta) parts.push("Meta");
  if (parsed.alt) parts.push("Alt");
  if (parsed.shift) parts.push("Shift");
  const key =
    parsed.key === "esc"
      ? "Escape"
      : parsed.key === "enter"
        ? "Enter"
        : parsed.key === "backspace"
          ? "Backspace"
          : parsed.key === "space"
            ? "Space"
            : parsed.key === "+"
              ? "="
              : parsed.key.length === 1
                ? parsed.key.toUpperCase()
                : parsed.key.toUpperCase();
  return parts.length > 0 ? `${parts.join("+")}+${key}` : key;
}

type KeyEventLike = Pick<KeyboardEvent, "metaKey" | "ctrlKey" | "altKey" | "shiftKey" | "key"> & { code?: string };

export function eventMatchesChord(
  event: KeyEventLike,
  chord: string,
  os: HostOS,
): boolean {
  const parsed = parseChord(chord, os);
  if (!parsed) return false;
  if (Boolean(event.metaKey) !== parsed.meta) return false;
  if (Boolean(event.ctrlKey) !== parsed.ctrl) return false;
  if (Boolean(event.altKey) !== parsed.alt) return false;
  // Ignore implicit shift when comparing shifted punctuation like `?` or `+`
  if (parsed.key !== "+" && parsed.key !== "?" && Boolean(event.shiftKey) !== parsed.shift) {
    return false;
  }
  const eventKey = normalizeKeyName(event.key);
  if (eventKey === parsed.key) return true;
  if (parsed.key.length === 1 && /^[a-z0-9]$/i.test(parsed.key)) {
    const expectedCode = /^[0-9]$/.test(parsed.key) ? `Digit${parsed.key}` : `Key${parsed.key.toUpperCase()}`;
    return event.code === expectedCode;
  }
  return false;
}

/**
 * What the app has always accepted for these built-in defaults, on every host:
 * Cmd or Ctrl, and no opinion about extra Alt or Shift (the zoom keys and the
 * palette), or Ctrl with any Shift (the terminal dock). An explicit override
 * never gets this leniency; it matches exactly.
 */
const LENIENT_DEFAULTS: Readonly<Record<string, (event: KeyEventLike) => boolean>> = {
  "zoom.in": (e) => (e.metaKey || e.ctrlKey) && (e.key === "=" || e.key === "+"),
  "zoom.out": (e) => (e.metaKey || e.ctrlKey) && e.key === "-",
  "zoom.reset": (e) => (e.metaKey || e.ctrlKey) && e.key === "0",
  "palette.open": (e) => (e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k",
  "shortcuts.open": (e) => (e.metaKey || e.ctrlKey) && e.key === "/",
  "dock.toggle": (e) => e.ctrlKey && !e.metaKey && !e.altKey && e.key === "`",
  "terminal.dock": (e) => e.ctrlKey && !e.metaKey && !e.altKey && e.key === "`",
  "tasks.toggle_select_space": (e) => e.key === " " && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey,
  "tasks.delete_selected": (e) => e.key === "Backspace" && !e.metaKey && !e.ctrlKey && !e.altKey,
  // Many layouts type "/" with Shift (German, French and others).
  "tasks.focus_search": (e) => e.key === "/" && !e.metaKey && !e.ctrlKey && !e.altKey,
  "github.focus_filter": (e) => e.key === "/" && !e.metaKey && !e.ctrlKey && !e.altKey,
  "conflicts.next": (e) => e.altKey && !e.metaKey && !e.ctrlKey && e.key === "ArrowDown",
  "conflicts.prev": (e) => e.altKey && !e.metaKey && !e.ctrlKey && e.key === "ArrowUp",
};

/** Whether an un-overridden built-in action matches via its historical lenient rule. */
export function eventMatchesLenientDefault(actionId: string, event: KeyEventLike): boolean {
  return LENIENT_DEFAULTS[actionId]?.(event) ?? false;
}

/** Whether a keydown triggers a resolved binding: exactly, or, for an un-overridden built-in, as it always has. */
export function eventMatchesBinding(event: KeyEventLike, binding: ResolvedKeybinding, os: HostOS): boolean {
  if (eventMatchesChord(event, binding.chord, os)) return true;
  return !binding.overridden && (LENIENT_DEFAULTS[binding.id]?.(event) ?? false);
}

export function chordToTauriAccelerator(chord: string, os: HostOS = "macos"): string | null {
  const parsed = parseChord(chord, os);
  if (!parsed) return null;
  const parts: string[] = [];
  if (parsed.ctrl) parts.push("Ctrl");
  if (parsed.alt) parts.push("Alt");
  if (parsed.shift) parts.push("Shift");
  if (parsed.meta) parts.push(os === "macos" ? "Super" : "CmdOrCtrl");
  const TAURI_KEY_NAMES: Readonly<Record<string, string>> = {
    // The one key that types = and +; the menu library has no name for it as +.
    "+": "Equal",
    "-": "Minus",
    "=": "Equal",
    tab: "Tab",
    enter: "Enter",
    backspace: "Backspace",
    space: "Space",
    delete: "Delete",
    home: "Home",
    end: "End",
    pageup: "PageUp",
    pagedown: "PageDown",
    arrowleft: "Left",
    arrowright: "Right",
    arrowup: "Up",
    arrowdown: "Down",
  };
  const key = TAURI_KEY_NAMES[parsed.key] ?? parsed.key.toUpperCase();
  parts.push(key);
  return parts.join("+");
}

export interface ResolvedKeybinding extends KeybindingSpec {
  readonly chord: string;
  readonly overridden: boolean;
}

/** Why a rebinding was refused, for the one place that judges them. */
export interface RejectedKeybinding {
  readonly actionId: string;
  readonly chord: string;
  readonly reason: string;
}

const RESERVED_PRIMARY_LETTERS: ReadonlySet<string> = new Set(["q", "w", "c", "v", "x", "a", "z"]);
const BARE_FUNCTION_KEY = /^f\d{1,2}$/;

/**
 * The keys a chord may end in: what `KeyboardEvent.key` reports for them,
 * normalised like `parseChord` does. Anything else (a typo, "banana", a key
 * no keyboard sends) can never fire, so binding a recovery action to it would
 * silently lose that action.
 */
const VALID_KEY_NAMES: ReadonlySet<string> = new Set([
  ..."abcdefghijklmnopqrstuvwxyz0123456789",
  ...Array.from({ length: 24 }, (_, i) => "f" + String(i + 1)),
  "arrowup",
  "arrowdown",
  "arrowleft",
  "arrowright",
  "enter",
  "tab",
  "space",
  "backspace",
  "delete",
  "home",
  "end",
  "pageup",
  "pagedown",
  "+",
  "-",
  ",",
  ".",
  "/",
  "`",
  "[",
  "]",
  ";",
  "'",
  "\\",
]);

/** Default chords of the recovery doors, reserved for their own action on both hosts. */
export function reservedDefaultOwners(): Map<string, KeybindingActionId> {
  const owners = new Map<string, KeybindingActionId>();
  for (const spec of KEYBINDING_SPECS) {
    if (spec.id !== "palette.open" && spec.id !== "settings.open" && spec.id !== "shortcuts.open") {
      continue;
    }
    for (const chord of [spec.defaultMac, spec.defaultOther]) {
      const parsed = parseChord(chord);
      if (parsed) owners.set(canonicalChordKey(parsed), spec.id);
    }
  }
  return owners;
}

function defaultChordKey(spec: KeybindingSpec, os: HostOS): string | null {
  const parsed = parseChord(os === "macos" ? spec.defaultMac : spec.defaultOther, os);
  return parsed ? canonicalChordKey(parsed) : null;
}

/**
 * The reason an override may not be used, or null. Rules a chord is judged by
 * alone: a printable key needs a modifier (a bare letter would swallow typing),
 * Escape is never rebindable, the editing and quit chords stay the system's,
 * the recovery doors keep their own chords, and an action that fires inside
 * text fields needs Cmd or Ctrl.
 * `taken` maps every other action to the chord it currently uses.
 */
export function overrideProblem(
  spec: KeybindingSpec,
  parsed: ParsedChord | null,
  taken: ReadonlyMap<string, string>,
  owners: ReadonlyMap<string, KeybindingActionId>,
): string | null {
  if (!parsed) return "not a key chord";
  const { meta, ctrl, alt, shift, key } = parsed;
  if (key === "esc") return "Escape cannot be rebound";
  if (!VALID_KEY_NAMES.has(key)) return "not a key this app can bind";
  const modified = meta || ctrl || alt;
  if (spec.scope === "global" && !modified && !BARE_FUNCTION_KEY.test(key)) {
    return "needs Cmd, Ctrl or Alt (a bare key would take over typing)";
  }
  // Only a view's own action: a global one could hand the chord to the native menu,
  // which would then take it from every text field.
  const isNavKey = key.startsWith("arrow") || key === "pageup" || key === "pagedown" || key === "home" || key === "end";
  if (spec.allowInInput && !meta && !ctrl && !(alt && isNavKey && spec.scope !== "global") && !BARE_FUNCTION_KEY.test(key)) {
    return "this shortcut works while typing, so it needs Cmd or Ctrl";
  }
  const onlyPrimary = (meta !== ctrl) && !alt && !shift;
  if (onlyPrimary && RESERVED_PRIMARY_LETTERS.has(key)) {
    return "reserved for quit, close window and text editing";
  }
  // Ctrl+Shift+U starts Unicode entry under IBus on Linux; Cmd+Shift+U is Push in the macOS menu.
  if ((meta !== ctrl) && shift && !alt && key === "u") {
    if (ctrl || spec.id !== "git.push") {
      return "reserved: Cmd+Shift+U is Push in the macOS menu, Ctrl+Shift+U starts Unicode entry on Linux";
    }
  }
  // macOS system screenshot chords (⌘⇧3, ⌘⇧4, ⌘⇧5).
  if (meta && shift && !ctrl && !alt && (key === "3" || key === "4" || key === "5")) {
    return "reserved for macOS system screenshots";
  }
  const canonical = canonicalChordKey(parsed);
  const owner = owners.get(canonical);
  if (owner && owner !== spec.id && owner !== spec.legacyId) {
    return "reserved for Settings, the palette or the shortcut list";
  }
  const holder = taken.get(canonical);
  if (holder) return "already used by " + holder;
  return null;
}

/** `freed` names actions that no longer hold their default chord, so it does not count as theirs. */
export function effectiveChordKeys(
  accepted: Readonly<Record<string, string>>,
  os: HostOS,
  scope: KeyActionScope = "global",
  freed: ReadonlySet<string> = new Set(),
): Map<string, string> {
  // action id -> canonical chord currently bound in `scope`
  const bound = new Map<string, string>();
  for (const spec of KEYBINDING_SPECS) {
    if (spec.scope !== scope) continue;
    const override = accepted[spec.id] ?? (spec.legacyId ? accepted[spec.legacyId] : undefined);
    const parsed = override ? parseChord(override, os) : null;
    const key = parsed ? canonicalChordKey(parsed) : freed.has(spec.id) ? null : defaultChordKey(spec, os);
    if (key) bound.set(spec.id, key);
  }
  return bound;
}

export function takenByOthers(bound: ReadonlyMap<string, string>, actionId: string): Map<string, string> {
  const spec = findActionSpec(actionId);
  const selfIds = new Set<string>([actionId]);
  if (spec) {
    selfIds.add(spec.id);
    if (spec.legacyId) selfIds.add(spec.legacyId);
  }
  const taken = new Map<string, string>();
  for (const [id, key] of bound) if (!selfIds.has(id)) taken.set(key, id);
  return taken;
}

/**
 * The overrides that may be used, judged in action order against what is
 * already bound; the rest are returned with the reason. Settings, import and
 * the key handler all go through here, so none can bind what another refuses.
 */
export function acceptedKeymapOverrides(
  overrides: Readonly<Record<string, string>>,
  os: HostOS,
  freed: ReadonlySet<string> = new Set(),
): { accepted: Record<string, string>; rejected: RejectedKeybinding[] } {
  const accepted: Record<string, string> = {};
  const rejected: RejectedKeybinding[] = [];
  const owners = reservedDefaultOwners();
  const knownIds = new Set<string>();
  for (const spec of KEYBINDING_SPECS) {
    knownIds.add(spec.id);
    const canonicalSpec = UNIFIED_ACTION_CATALOG.find((entry) => entry.legacyId === spec.id || entry.id === spec.id);
    if (canonicalSpec) knownIds.add(canonicalSpec.id);

    const lookupId =
      typeof overrides[spec.id] === "string" && overrides[spec.id] !== ""
        ? spec.id
        : canonicalSpec && typeof overrides[canonicalSpec.id] === "string" && overrides[canonicalSpec.id] !== ""
          ? canonicalSpec.id
          : null;
    if (!lookupId) continue;
    const chord = overrides[lookupId];
    const taken = takenByOthers(effectiveChordKeys(accepted, os, spec.scope, freed), spec.id);
    const reason = overrideProblem(spec, parseChord(chord, os), taken, owners);
    if (reason) rejected.push({ actionId: lookupId, chord, reason });
    else accepted[lookupId] = chord;
  }
  for (const [actionId, chord] of Object.entries(overrides)) {
    if (!knownIds.has(actionId)) {
      rejected.push({ actionId, chord: String(chord), reason: "unknown action" });
    }
  }
  return { accepted, rejected };
}

export function resolveKeymap(
  overrides: Readonly<Record<string, string>>,
  os: HostOS,
  modBindings: Readonly<Record<string, string>> = {},
  freed: ReadonlySet<string> = new Set(),
): ResolvedKeybinding[] {
  const { accepted } = acceptedKeymapOverrides({ ...modBindings, ...overrides }, os, freed);
  return KEYBINDING_SPECS.map((spec) => {
    const defaultChord = os === "macos" ? spec.defaultMac : spec.defaultOther;
    const canonicalSpec = UNIFIED_ACTION_CATALOG.find((entry) => entry.legacyId === spec.id || entry.id === spec.id);
    const rawOverride = accepted[spec.id] ?? (canonicalSpec ? accepted[canonicalSpec.id] : undefined);
    const parsed = rawOverride ? parseChord(rawOverride, os) : null;
    return {
      ...spec,
      chord: parsed ? formatParsedChord(parsed, os) : defaultChord,
      overridden: Boolean(parsed),
    };
  });
}
