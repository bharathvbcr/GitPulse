// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable } from "svelte/store";
import { isMacOS, type HostOS } from "../platform";
import { featureReason } from "../features/clamp";
import {
  UNIFIED_ACTION_CATALOG,
  acceptedKeymapOverrides,
  chordToConfigChord,
  eventMatchesLenientDefault,
  findActionSpec,
  type KeyActionScope,
  type KeybindingSpec,
} from "../keyboard/keymap";

export type OptionAsAlt = "auto" | "left" | "right";
export type KeyScope = "global" | "terminal" | "tasks" | "diff" | `view:${string}`;
export type KeymapPresetId = "default" | "vim-triage" | "git-keyboard";
export type KeymapPlatformId = "macos" | "windows" | "linux";

export interface ScopedKeyOverrides {
  global?: Record<string, string>;
  terminal?: Record<string, string>;
  tasks?: Record<string, string>;
  diff?: Record<string, string>;
  views?: Record<string, Record<string, string>>;
  leader?: Record<string, string>;
}

export type PlatformKeyOverrides = Partial<Record<KeymapPlatformId, ScopedKeyOverrides>>;

export interface UserUiConfig {
  appearance?: string;
  density?: string;
  font_ui?: string;
  font_mono?: string;
  ui_font_scale?: number;
  terminal_font_size?: number;
  option_as_alt?: OptionAsAlt;
  unfocused_pane_veil?: number;
  leader_key?: string;
  accent?: string;
  theme?: string;
}

export interface UserKeysConfig {
  version?: number;
  preset?: KeymapPresetId;
  leader_key?: string;
  global: Record<string, string>;
  terminal: Record<string, string>;
  tasks: Record<string, string>;
  diff: Record<string, string>;
  views: Record<string, Record<string, string>>;
  leader: Record<string, string>;
  platform?: PlatformKeyOverrides;
}

export interface ConfigFileError {
  file: string;
  message: string;
  sidecar_path: string;
}

export interface UserConfigSnapshot {
  config_dir: string;
  file_exists?: boolean;
  ui: UserUiConfig;
  keys: UserKeysConfig;
  errors: ConfigFileError[];
  migrated: boolean;
  revision: number;
}

export interface KeyEventLike {
  key: string;
  code?: string;
  ctrlKey: boolean;
  altKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}

export type KeyMatchResult =
  | { kind: "action"; action: string }
  | { kind: "terminal" }
  | { kind: "unbound" }
  | null;

export interface KeybindingConflict {
  scope: string;
  chord: string;
  actions: string[];
}

export interface KeyActionDescriptor {
  id: string;
  label: string;
  scope: KeyActionScope;
  description: string;
  category?: KeybindingSpec["category"];
  allowInInput?: boolean;
  feature?: string;
  nativeMenuId?: string;
}

export const ESCAPE_HATCH_LABEL = "ctrl-alt-shift-escape";
export const TERMINAL_PASSTHROUGH = "terminal";
export const UNBIND_VALUE = "unbind";

const STORAGE_KEY = "waylode.keymap.v1";

/** Canonical action catalog shown in Settings Keybindings Editor, ShortcutsModal & LeaderHud. */
export const KEY_ACTION_CATALOG: readonly KeyActionDescriptor[] = UNIFIED_ACTION_CATALOG;

const MANAGED_CATALOG_SCOPES = [
  "global",
  "diff",
  "tasks",
  "view:code",
  "view:conflicts",
  "view:github",
  "view:history",
  "view:mavi",
] as const;

type ManagedCatalogScope = (typeof MANAGED_CATALOG_SCOPES)[number];

function buildDefaultScopeMap(scope: KeyActionScope): Record<string, string> {
  const map: Record<string, string> = {};
  for (const spec of UNIFIED_ACTION_CATALOG) {
    if (spec.scope === scope && spec.defaultConfig) {
      map[spec.defaultConfig] = spec.id;
    }
  }
  return map;
}

function getScopeBucket(keys: UserKeysConfig, scope: KeyActionScope): Record<string, string> {
  if (scope.startsWith("view:")) {
    const viewName = scope.slice(5);
    return keys.views[viewName] ?? {};
  }
  return keys[scope as "global" | "diff" | "terminal" | "tasks" | "leader"];
}

function ensureScopeBucket(keys: UserKeysConfig, scope: KeyActionScope): Record<string, string> {
  if (scope.startsWith("view:")) {
    const viewName = scope.slice(5);
    if (!keys.views[viewName]) keys.views[viewName] = {};
    return keys.views[viewName];
  }
  return keys[scope as "global" | "diff" | "terminal" | "tasks" | "leader"];
}

export const KEY_ACTION_BY_ID: ReadonlyMap<string, KeyActionDescriptor> = new Map(
  KEY_ACTION_CATALOG.map((entry) => [entry.id, entry]),
);

const DEFAULT_PLATFORM_OVERRIDES: PlatformKeyOverrides = {
  macos: {
    global: {
      "Alt+Cmd+1": "view.code",
      "Alt+Cmd+2": "view.history",
      "Alt+Cmd+3": "view.insights",
      "Alt+Cmd+4": "view.mavi",
    },
  },
  windows: {
    global: {
      "Ctrl+Shift+1": "view.code",
      "Ctrl+Shift+2": "view.history",
      "Ctrl+Shift+3": "view.insights",
      "Ctrl+Shift+4": "view.mavi",
    },
  },
  linux: {
    global: {
      "Ctrl+Shift+1": "view.code",
      "Ctrl+Shift+2": "view.history",
      "Ctrl+Shift+3": "view.insights",
      "Ctrl+Shift+4": "view.mavi",
    },
  },
};

export const DEFAULT_KEYS: UserKeysConfig = {
  version: 2,
  preset: "default",
  leader_key: "Ctrl+Space",
  global: buildDefaultScopeMap("global"),
  terminal: {},
  tasks: buildDefaultScopeMap("tasks"),
  diff: buildDefaultScopeMap("diff"),
  views: {
    code: {
      gd: "code.goto_definition",
      ...buildDefaultScopeMap("view:code"),
    },
    conflicts: buildDefaultScopeMap("view:conflicts"),
    github: buildDefaultScopeMap("view:github"),
    mavi: buildDefaultScopeMap("view:mavi"),
    history: buildDefaultScopeMap("view:history"),
  },
  leader: {
    n: "agent.next",
    p: "agent.prev",
    u: "agent.next_urgent",
    a: "agents.open",
    f: "fleet.open",
    z: "focus.toggle",
    k: "palette.open",
    t: "terminal.dock",
    c: "git.commit",
    b: "git.branch_checkout",
    "?": "shortcuts.open",
  },
  platform: DEFAULT_PLATFORM_OVERRIDES,
};

/**
 * Opt-in Vim triage preset: preserves all standard chords while defaulting
 * leader to `Space` and expanding diff/triage/graph single-key & bracket bindings.
 */
export const VIM_TRIAGE_KEYS: UserKeysConfig = {
  version: 2,
  preset: "vim-triage",
  leader_key: "Space",
  global: {
    ...DEFAULT_KEYS.global,
    "Alt+J": "mavi.next_waiting",
    "Alt+K": "mavi.prev_waiting",
    "Alt+L": "worktree.next_review",
    "Alt+H": "worktree.prev_review",
  },
  terminal: {},
  tasks: {
    ...DEFAULT_KEYS.tasks,
    j: "tasks.next",
    k: "tasks.prev",
  },
  diff: {
    ...DEFAULT_KEYS.diff,
    j: "diff.next_hunk",
    k: "diff.prev_hunk",
  },
  views: {
    ...DEFAULT_KEYS.views,
    code: {
      ...DEFAULT_KEYS.views.code,
      gd: "code.goto_definition",
    },
    history: {
      ...DEFAULT_KEYS.views.history,
      j: "git.graph_next",
      k: "git.graph_prev",
    },
  },
  leader: {
    ...DEFAULT_KEYS.leader,
    w: "mavi.next_waiting",
    l: "worktree.next_review",
    s: "diff.stage_line",
    d: "code.goto_definition",
    g: "git.push",
  },
  platform: DEFAULT_PLATFORM_OVERRIDES,
};

/**
 * Opt-in Git Keyboard preset: preserves standard global chords while adding
 * single-key commit graph navigation (`j`/`k` in History) and Git workflow
 * leader shortcuts for staging, committing, syncing, stashing, and branching.
 */
export const GIT_KEYBOARD_KEYS: UserKeysConfig = {
  version: 2,
  global: {
    ...DEFAULT_KEYS.global,
  },
  terminal: {},
  tasks: {
    ...DEFAULT_KEYS.tasks,
  },
  diff: {
    ...DEFAULT_KEYS.diff,
    j: "diff.next_hunk",
    k: "diff.prev_hunk",
  },
  views: {
    ...DEFAULT_KEYS.views,
    history: {
      ...DEFAULT_KEYS.views.history,
      j: "git.graph_next",
      k: "git.graph_prev",
    },
  },
  leader: {
    ...DEFAULT_KEYS.leader,
    c: "git.quick_commit",
    m: "git.amend_commit",
    g: "git.push",
    l: "git.pull",
    r: "git.fetch",
    s: "git.stash_save",
    S: "git.stash_pop",
    b: "git.checkout_branch",
    B: "git.create_branch",
  },
};

const ALIAS_MAP: Readonly<Record<string, string>> = {
  "waylode.palette": "palette.open",
  "gitpulse.palette": "palette.open",
  "command.palette": "palette.open",
  palette: "palette.open",
  "waylode.shortcuts": "shortcuts.open",
  "gitpulse.shortcuts": "shortcuts.open",
  shortcuts: "shortcuts.open",
  "waylode.settings": "settings.open",
  "gitpulse.settings": "settings.open",
  settings: "settings.open",
  "dock.toggle": "terminal.dock",
  "terminal-dock": "terminal.dock",
  "terminal.toggle": "terminal.dock",
  "surface.agents": "agents.open",
  "surface.fleet": "fleet.open",
  "agents.next": "agent.next",
  "agent-next": "agent.next",
  "agents.prev": "agent.prev",
  "agent-prev": "agent.prev",
  "agents.urgent": "agent.next_urgent",
  "agent-next-urgent": "agent.next_urgent",
  "agent.urgent": "agent.next_urgent",
  agents: "agents.open",
  fleet: "fleet.open",
  "focus.mode": "focus.toggle",
  "agent.focus": "focus.toggle",
  "zoom-in": "zoom.in",
  "zoom-out": "zoom.out",
  "reset-zoom": "zoom.reset",
  refresh: "git.refresh",
  open: "repo.open",
  clone: "repo.clone",
  "close-tab": "repo.close_tab",
  "reopen-repo-tab": "repo.reopen_tab",
  "next-repo-tab": "repo.next_tab",
  "prev-repo-tab": "repo.prev_tab",
  "repo-tab-1": "repo.tab_1",
  "repo-tab-2": "repo.tab_2",
  "repo-tab-3": "repo.tab_3",
  "repo-tab-4": "repo.tab_4",
  "repo-tab-5": "repo.tab_5",
  "repo-tab-6": "repo.tab_6",
  "repo-tab-7": "repo.tab_7",
  "repo-tab-8": "repo.tab_8",
  "repo-tab-9": "repo.tab_9",
  "toggle-theme": "appearance.toggle_theme",
  "focus-filter": "search.find",
  quick_commit: "git.quick_commit",
  fetch: "git.fetch",
  pull: "git.pull",
  push: "git.push",
  stash: "git.stash_save",
  stash_pop: "git.stash_pop",
  new_branch: "git.create_branch",
};

export function canonicalAction(raw: string): string {
  const t = raw.trim();
  if (t === "" || t === UNBIND_VALUE) return UNBIND_VALUE;
  return ALIAS_MAP[t] ?? t;
}

/** Hardcoded, unbindable escape hatch: Ctrl+Alt+Shift+Escape. */
export function isEscapeHatchEvent(e: KeyEventLike): boolean {
  return (
    e.ctrlKey &&
    e.altKey &&
    e.shiftKey &&
    !e.metaKey &&
    (e.key === "Escape" || e.code === "Escape")
  );
}

function normKey(raw: string): string {
  if (raw === " ") return "space";
  const l = raw.trim().toLowerCase();
  if (l === "esc") return "escape";
  if (l === "return") return "enter";
  if (l === "spacebar") return "space";
  if (l === "bracketleft") return "[";
  if (l === "bracketright") return "]";
  if (l === "backquote" || l === "grave") return "`";
  if (l === "←") return "arrowleft";
  if (l === "→") return "arrowright";
  if (l === "↑") return "arrowup";
  if (l === "↓") return "arrowdown";
  if (l === "pgup") return "pageup";
  if (l === "pgdn") return "pagedown";
  return l;
}

/** Normalizes a chord string for a given host (`mac` expands `CmdOrCtrl` -> `cmd`). */
export function normalizeChord(raw: string, mac: boolean): string | null {
  const t = raw.trim();
  if (!t) return null;
  if (/[⌘⌥⌃⇧]/.test(t)) {
    const mods = new Set<string>();
    let rest = t;
    for (;;) {
      if (rest.startsWith("⌘")) { mods.add("cmd"); rest = rest.slice(1); continue; }
      if (rest.startsWith("⌥")) { mods.add("alt"); rest = rest.slice(1); continue; }
      if (rest.startsWith("⌃")) { mods.add("ctrl"); rest = rest.slice(1); continue; }
      if (rest.startsWith("⇧")) { mods.add("shift"); rest = rest.slice(1); continue; }
      break;
    }
    const key = normKey(rest);
    if (!key) return null;
    const sorted = [...mods].sort();
    return sorted.length > 0 ? `${sorted.join("+")}+${key}` : key;
  }
  let parts: string[];
  if (t.includes("+")) {
    parts = t.endsWith("++") ? [...t.slice(0, -2).split("+").filter(Boolean), "+"] : t.split("+");
  } else if (t.length > 1 && t.includes("-")) {
    parts = t.endsWith("--") ? [...t.slice(0, -2).split("-").filter(Boolean), "-"] : t.split("-");
  } else {
    parts = [t];
  }
  const keyRaw = parts.pop();
  if (!keyRaw) return null;
  const mods = new Set<string>();
  for (const m of parts) {
    const l = m.trim().toLowerCase();
    if (l === "cmdorctrl" || l === "commandorcontrol" || l === "mod") mods.add(mac ? "cmd" : "ctrl");
    else if (l === "viewmod") {
      if (mac) {
        mods.add("alt");
        mods.add("cmd");
      } else {
        mods.add("ctrl");
        mods.add("shift");
      }
    } else if (l === "cmd" || l === "command" || l === "meta" || l === "super") mods.add("cmd");
    else if (l === "ctrl" || l === "control") mods.add("ctrl");
    else if (l === "alt" || l === "option" || l === "opt") mods.add("alt");
    else if (l === "shift") mods.add("shift");
    else return null;
  }
  const sorted = [...mods].sort();
  const key = normKey(keyRaw);
  return sorted.length > 0 ? `${sorted.join("+")}+${key}` : key;
}

/** Normalizes a DOM KeyboardEvent into the same canonical chord key. */
export function eventToChord(e: KeyEventLike): string {
  const mods: string[] = [];
  if (e.altKey) mods.push("alt");
  if (e.metaKey) mods.push("cmd");
  if (e.ctrlKey) mods.push("ctrl");
  if (e.shiftKey) mods.push("shift");
  let key = normKey(e.key);
  if (e.altKey && e.code) {
    if (e.code.startsWith("Key") && e.code.length === 4) key = e.code[3].toLowerCase();
    else if (e.code.startsWith("Digit") && e.code.length === 6) key = e.code[5];
    else if (e.code === "BracketLeft") key = "[";
    else if (e.code === "BracketRight") key = "]";
    else if (e.code === "Backquote") key = "`";
  }
  return mods.length > 0 ? `${mods.join("+")}+${key}` : key;
}

/** Converts a KeyboardEvent into a portable config chord (`CmdOrCtrl+...`). */
export function eventToConfigChord(e: KeyEventLike, mac = isMacOS()): string | null {
  let key = normKey(e.key);
  if (["control", "meta", "shift", "alt", "os"].includes(key)) return null;
  if (e.altKey && e.code) {
    if (e.code.startsWith("Key") && e.code.length === 4) key = e.code[3].toLowerCase();
    else if (e.code.startsWith("Digit") && e.code.length === 6) key = e.code[5];
    else if (e.code === "BracketLeft") key = "[";
    else if (e.code === "BracketRight") key = "]";
    else if (e.code === "Backquote") key = "`";
  }
  const mods: string[] = [];
  if (mac ? e.metaKey : e.ctrlKey) mods.push("CmdOrCtrl");
  if (mac && e.ctrlKey) mods.push("Ctrl");
  if (!mac && e.metaKey) mods.push("Meta");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  const displayKey =
    key === "escape"
      ? "Escape"
      : key === "enter"
        ? "Enter"
        : key === "backspace"
          ? "Backspace"
          : key === "space"
            ? "Space"
            : key === "arrowup"
              ? "ArrowUp"
              : key === "arrowdown"
                ? "ArrowDown"
                : key === "arrowleft"
                  ? "ArrowLeft"
                  : key === "arrowright"
                    ? "ArrowRight"
                    : key === "delete"
                      ? "Delete"
                      : key === "pageup"
                        ? "PageUp"
                        : key === "pagedown"
                          ? "PageDown"
                          : key.length === 1
                            ? key.toUpperCase()
                            : key.toUpperCase();
  return mods.length > 0 ? `${mods.join("+")}+${displayKey}` : displayKey;
}

/** Converts a config chord string (e.g. "CmdOrCtrl+Shift+U") into display tokens for `os`. */
export function chordToKeyTokens(chord: string, os: HostOS): string[] {
  const mac = os === "macos";
  const norm = normalizeChord(chord, mac);
  if (!norm) return [];
  const parts = norm.split("+");
  const key = parts.pop() ?? "";
  const tokens: string[] = [];
  if (parts.includes("ctrl")) tokens.push("Ctrl");
  if (parts.includes("alt")) tokens.push(mac ? "⌥" : "Alt");
  if (parts.includes("shift")) tokens.push(mac ? "⇧" : "Shift");
  if (parts.includes("cmd")) tokens.push(mac ? "⌘" : "Ctrl");
  const keyLabel =
    key === "escape"
      ? "Esc"
      : key === "enter"
        ? "Enter"
        : key === "backspace"
          ? "⌫"
          : key === "tab"
            ? "Tab"
            : key === "space"
              ? "Space"
              : key === "arrowup"
                ? "↑"
                : key === "arrowdown"
                  ? "↓"
                  : key === "arrowleft"
                    ? "←"
                    : key === "arrowright"
                      ? "→"
                      : key === "delete"
                        ? "Del"
                        : key === "pageup"
                          ? "PgUp"
                          : key === "pagedown"
                            ? "PgDn"
                            : key === "-"
                              ? "−"
                              : key.length === 1
                                ? key.toUpperCase()
                                : key.toUpperCase();
  tokens.push(keyLabel);
  return tokens;
}

export interface KeymapState {
  keys: UserKeysConfig;
  preset: KeymapPresetId;
  leaderActive: boolean;
  leaderKey: string;
  errors: ConfigFileError[];
  revision: number;
  configDir?: string;
  fileExists?: boolean;
}

/** Deep-cloned keymap state captured before a bulk reset or preset switch so Undo can restore it. */
export interface KeymapUndoSnapshot {
  preset: KeymapPresetId;
  leaderKey: string;
  keys: UserKeysConfig;
}

function captureKeymapSnapshot(current: KeymapState): KeymapUndoSnapshot {
  const keys = cloneKeysConfig(current.keys);
  keys.preset = current.preset;
  keys.leader_key = current.leaderKey;
  return {
    preset: current.preset,
    leaderKey: current.leaderKey,
    keys,
  };
}

export type KeymapPersistenceHandler = (
  keys: UserKeysConfig,
  options?: { force?: boolean; migrated?: boolean },
) => void | Promise<boolean>;

function cloneScopedOverrides(src: ScopedKeyOverrides | undefined): ScopedKeyOverrides | undefined {
  if (!src) return undefined;
  const out: ScopedKeyOverrides = {};
  if (src.global) out.global = { ...src.global };
  if (src.terminal) out.terminal = { ...src.terminal };
  if (src.tasks) out.tasks = { ...src.tasks };
  if (src.diff) out.diff = { ...src.diff };
  if (src.leader) out.leader = { ...src.leader };
  if (src.views) {
    const views: Record<string, Record<string, string>> = {};
    for (const [k, v] of Object.entries(src.views)) views[k] = { ...v };
    out.views = views;
  }
  return out;
}

function clonePlatformOverrides(src: PlatformKeyOverrides | undefined): PlatformKeyOverrides | undefined {
  if (!src) return undefined;
  const out: PlatformKeyOverrides = {};
  if (src.macos) out.macos = cloneScopedOverrides(src.macos);
  if (src.windows) out.windows = cloneScopedOverrides(src.windows);
  if (src.linux) out.linux = cloneScopedOverrides(src.linux);
  return Object.keys(out).length > 0 ? out : undefined;
}

export function cloneKeysConfig(source: UserKeysConfig): UserKeysConfig {
  const views: Record<string, Record<string, string>> = {};
  for (const [k, v] of Object.entries(source.views ?? {})) {
    views[k] = { ...v };
  }
  const cloned: UserKeysConfig = {
    version: source.version ?? 2,
    ...(source.preset ? { preset: source.preset } : {}),
    ...(source.leader_key !== undefined ? { leader_key: source.leader_key } : {}),
    global: { ...(source.global ?? {}) },
    terminal: { ...(source.terminal ?? {}) },
    tasks: { ...(source.tasks ?? {}) },
    diff: { ...(source.diff ?? {}) },
    views,
    leader: { ...(source.leader ?? {}) },
  };
  const platform = clonePlatformOverrides(source.platform);
  if (platform) cloned.platform = platform;
  return cloned;
}

function cloneDefaultKeys(preset: KeymapPresetId = "default"): UserKeysConfig {
  if (preset === "vim-triage") return cloneKeysConfig(VIM_TRIAGE_KEYS);
  if (preset === "git-keyboard") return cloneKeysConfig(GIT_KEYBOARD_KEYS);
  return cloneKeysConfig(DEFAULT_KEYS);
}

/**
 * Actions that joined the catalog after builds had already written
 * keybindings.json. The file holds the whole table, so for these a missing row
 * means the build that wrote it did not know the action. Any other missing row
 * means the person turned the action off, because older builds left no trace of
 * an unbind that followed a rebind. This build writes `unbind` instead
 * (`keepTurnedOff`), so an action added later belongs in this list too.
 */
const ACTIONS_NEW_TO_SAVED_FILES: ReadonlySet<string> = new Set([
  "repo.open",
  "repo.open_tab",
  "repo.clone",
  "repo.close_tab",
  "repo.reopen_tab",
  "repo.next_tab",
  "repo.prev_tab",
  "repo.tab_1",
  "repo.tab_2",
  "repo.tab_3",
  "repo.tab_4",
  "repo.tab_5",
  "repo.tab_6",
  "repo.tab_7",
  "repo.tab_8",
  "repo.tab_9",
  "repo.move_tab_left",
  "repo.move_tab_right",
  "git.refresh",
  "git.undo_op",
  "git.redo_op",
  "appearance.toggle_theme",
  "diff.find",
  "diff.find_next",
  "diff.find_prev",
  "diff.open_in_editor",
  "diff.toggle_history",
  "diff.toggle_turns",
  "diff.next_hunk",
  "diff.prev_hunk",
  "diff.rail_next_file",
  "diff.rail_prev_file",
  "code.toggle_explorer",
  "code.toggle_dashboard",
  "code.split_editor",
  "code.reopen_closed_tab",
  "code.next_group",
  "code.toggle_history",
  "code.history_older",
  "code.history_newer",
  "code.open_in_editor",
  "code.find",
  "code.goto_line",
  "tasks.toggle_select_space",
  "tasks.delete_selected",
  "tasks.quick_enhance",
  "tasks.toggle_select",
  "tasks.nudge_up",
  "tasks.nudge_down",
  "tasks.move_prev_column",
  "tasks.move_next_column",
  "tasks.focus_search",
  "tasks.create",
  "tasks.focus_quick_add",
  "tasks.copy_for_agent",
  "tasks.open_selected",
  "conflicts.save",
  "conflicts.next",
  "conflicts.prev",
  "github.focus_filter",
  "github.next_pr",
  "github.prev_pr",
  "mavi.find_in_thread",
  "mavi.rail_next_thread",
  "mavi.rail_prev_thread",
]);

/**
 * Chords the diff used to answer whatever the table held. The vim-triage and
 * git-keyboard tables saved then bind these actions to j and k only, so having
 * a row does not show that the person gave the chord up.
 */
const ONCE_FIXED_DIFF_CHORDS: Readonly<Record<string, string>> = {
  "Alt+PageDown": "diff.next_hunk",
  "Alt+PageUp": "diff.prev_hunk",
};

/**
 * The default rows `bucket` lacks, leaving out every chord it already spends,
 * however that is spelled. With `only`, just the catalog defaults of those
 * actions; without it, every row of the preset.
 */
function missingDefaults(
  bucket: Readonly<Record<string, string>>,
  scope: ManagedCatalogScope,
  preset: KeymapPresetId,
  only?: ReadonlySet<string>,
): [string, string][] {
  const mac = isMacOS();
  const presetRows = getScopeBucket(cloneDefaultKeys(preset), scope);
  const bound = new Set(Object.values(bucket).map((act) => canonicalAction(act)));
  const spent = new Set(Object.keys(bucket).map((chord) => normalizeChord(chord, mac)));
  const defaultRows = getScopeBucket(DEFAULT_KEYS, scope);
  const rows = only
    ? Object.entries(defaultRows).filter(([, action]) => only.has(action))
    : Object.entries(presetRows);
  return rows.filter(([chord, action]) => {
    if (spent.has(normalizeChord(chord, mac))) return false;
    if (!bound.has(action)) return true;
    // Only beside the preset's own row: an action the person rebound keeps just that chord.
    return (
      ONCE_FIXED_DIFF_CHORDS[chord] === action &&
      Object.entries(bucket).some(([held, act]) => canonicalAction(act) === action && presetRows[held] === action)
    );
  });
}

/**
 * Merge catalog defaults a persisted keymap lacks, without overwriting user customizations or unbinds.
 *
 * The keymap is saved as a whole table, so one from a build that did not know
 * an action has no row for it. Without this that action reads as unbound.
 */
function mergeMissingDefaults(
  keys: UserKeysConfig,
  preset: KeymapPresetId,
  only?: ReadonlySet<string>,
): UserKeysConfig {
  const next = cloneKeysConfig(keys);
  for (const scope of MANAGED_CATALOG_SCOPES) {
    const missing = missingDefaults(getScopeBucket(next, scope), scope, preset, only);
    if (missing.length === 0) continue;
    const bucket = ensureScopeBucket(next, scope);
    for (const [chord, action] of missing) bucket[chord] = action;
  }
  return next;
}

/** `keys` as they come back once saved and read again, so that the two compare equal. */
export function keysAsLoaded(keys: UserKeysConfig, preset: KeymapPresetId): UserKeysConfig {
  return mergeMissingDefaults(retireMovedDefaults(keys), preset, ACTIONS_NEW_TO_SAVED_FILES);
}

/**
 * After an edit, writes `unbind` on each default chord that loading would
 * otherwise give back: those of `action`, and those the edit `released` whose
 * own action has no row left.
 */
function keepTurnedOff(
  bucket: Record<string, string>,
  scope: ManagedCatalogScope,
  preset: KeymapPresetId,
  action: string,
  released: readonly string[] = [],
): void {
  const mac = isMacOS();
  const freed = new Set(released.map((chord) => normalizeChord(chord, mac)));
  for (const [chord, owner] of missingDefaults(bucket, scope, preset)) {
    if (owner === action || freed.has(normalizeChord(chord, mac))) bucket[chord] = UNBIND_VALUE;
  }
}

/**
 * Defaults an earlier build shipped and a later one moved, as [action, old, new].
 * The keymap is saved as a whole table, so a stored copy of an old default is
 * not a choice. Kept, this one would push and jump on a single press.
 */
const MOVED_GLOBAL_DEFAULTS: readonly (readonly [string, string, string])[] = [
  ["agent.next_urgent", "CmdOrCtrl+Shift+U", "CmdOrCtrl+Shift+J"],
];

/** `keys` with every stored old default moved to its new chord, unless that chord or action is already in use. */
export function retireMovedDefaults(keys: UserKeysConfig): UserKeysConfig {
  const next = cloneKeysConfig(keys);
  for (const [action, oldChord, newChord] of MOVED_GLOBAL_DEFAULTS) {
    const old = normalizeChord(oldChord, true);
    const stored = Object.keys(next.global).filter(
      (chord) => canonicalAction(next.global[chord]) === action && normalizeChord(chord, true) === old,
    );
    if (stored.length === 0) continue;
    for (const chord of stored) delete next.global[chord];
    const moved = normalizeChord(newChord, true);
    const inUse = Object.entries(next.global).some(
      ([chord, act]) => canonicalAction(act) === action || normalizeChord(chord, true) === moved,
    );
    if (!inUse) next.global[newChord] = action;
  }
  return next;
}

function resolvePlatformId(mac: boolean, os?: HostOS): KeymapPlatformId {
  if (os === "macos" || os === "windows" || os === "linux") return os;
  return mac ? "macos" : "linux";
}

/** Merges base scope bindings with optional per-platform overrides. */
export function effectiveScopeMap(
  keys: UserKeysConfig,
  scope: "global" | "terminal" | "tasks" | "diff" | "leader" | `view:${string}`,
  os: HostOS,
): Record<string, string> {
  const platformId = resolvePlatformId(os === "macos", os);
  const platformScope = keys.platform?.[platformId];
  if (scope.startsWith("view:")) {
    const viewName = scope.slice(5);
    return {
      ...(keys.views?.[viewName] ?? {}),
      ...(platformScope?.views?.[viewName] ?? {}),
    };
  }
  const key = scope as "global" | "terminal" | "tasks" | "diff" | "leader";
  return {
    ...(keys[key] ?? {}),
    ...(platformScope?.[key] ?? {}),
  };
}

/** Resolves the bound chord for `actionId` in a given `KeymapState`, `scope`, and host `os`. */
export function chordForAction(
  state: KeymapState,
  scope: KeyScope,
  actionId: string,
  os: HostOS,
): string | null {
  const canonical = canonicalAction(actionId);
  const scopes: Record<string, string>[] = [];
  if (scope === "terminal") scopes.push(effectiveScopeMap(state.keys, "terminal", os));
  else if (scope === "tasks") scopes.push(effectiveScopeMap(state.keys, "tasks", os));
  else if (scope === "diff") scopes.push(effectiveScopeMap(state.keys, "diff", os));
  else if (scope.startsWith("view:")) {
    scopes.push(effectiveScopeMap(state.keys, scope, os));
  }
  scopes.push(effectiveScopeMap(state.keys, "global", os));

  for (const map of scopes) {
    for (const [chord, rawAction] of Object.entries(map)) {
      if (canonicalAction(rawAction) === canonical) {
        return chord;
      }
    }
  }
  return null;
}

/** Detects normalized chord collisions within each scope of `keys`. */
export function detectKeybindingConflicts(
  keys: UserKeysConfig,
  mac = isMacOS(),
  os?: HostOS,
): KeybindingConflict[] {
  const platformId = resolvePlatformId(mac, os);
  const conflicts: KeybindingConflict[] = [];
  const checkMap = (scope: string, map: Record<string, string> | undefined) => {
    if (!map) return;
    const byNorm = new Map<string, Set<string>>();
    for (const [rawChord, rawAction] of Object.entries(map)) {
      const action = canonicalAction(rawAction);
      if (action === UNBIND_VALUE) continue;
      const norm = normalizeChord(rawChord, mac) ?? rawChord.trim().toLowerCase();
      const set = byNorm.get(norm) ?? new Set<string>();
      set.add(action);
      byNorm.set(norm, set);
    }
    for (const [chord, actions] of byNorm.entries()) {
      if (actions.size > 1) {
        conflicts.push({ scope, chord, actions: [...actions] });
      }
    }
  };
  checkMap("global", effectiveScopeMap(keys, "global", platformId));
  checkMap("diff", effectiveScopeMap(keys, "diff", platformId));
  checkMap("terminal", effectiveScopeMap(keys, "terminal", platformId));
  checkMap("tasks", effectiveScopeMap(keys, "tasks", platformId));
  checkMap("leader", effectiveScopeMap(keys, "leader", platformId));
  const viewNames = new Set([
    ...Object.keys(keys.views ?? {}),
    ...Object.keys(keys.platform?.[platformId]?.views ?? {}),
  ]);
  for (const view of viewNames) {
    checkMap(`view:${view}`, effectiveScopeMap(keys, `view:${view}`, platformId));
  }
  return conflicts;
}

function lookupMap(
  map: Record<string, string> | undefined,
  chord: string,
  mac: boolean,
): KeyMatchResult {
  if (!map) return null;
  for (const [raw, rawAction] of Object.entries(map)) {
    const norm = normalizeChord(raw, mac);
    if (norm !== chord) continue;
    const action = canonicalAction(rawAction);
    if (action === TERMINAL_PASSTHROUGH) return { kind: "terminal" };
    if (action === UNBIND_VALUE) return { kind: "unbound" };
    return { kind: "action", action };
  }
  return null;
}

function lookupSequence(
  map: Record<string, string> | undefined,
  sequence: string,
): KeyMatchResult {
  if (!map || sequence.length < 2) return null;
  const lowerSeq = sequence.toLowerCase();
  for (const [raw, rawAction] of Object.entries(map)) {
    if (raw.includes("+") || raw.length !== sequence.length) continue;
    if (raw.toLowerCase() !== lowerSeq) continue;
    const action = canonicalAction(rawAction);
    if (action === TERMINAL_PASSTHROUGH) return { kind: "terminal" };
    if (action === UNBIND_VALUE) return { kind: "unbound" };
    return { kind: "action", action };
  }
  return null;
}

function mapHasSequencePrefix(
  map: Record<string, string> | undefined,
  prefix: string,
): boolean {
  if (!map || prefix.length !== 1) return false;
  const lowerPrefix = prefix.toLowerCase();
  for (const [raw, rawAction] of Object.entries(map)) {
    if (raw.includes("+") || raw.length < 2) continue;
    if (!raw.toLowerCase().startsWith(lowerPrefix)) continue;
    if (canonicalAction(rawAction) !== UNBIND_VALUE) return true;
  }
  return false;
}

function sanitizeRecord(value: unknown): Record<string, string> {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {};
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
    if (typeof k === "string" && typeof v === "string") {
      out[k] = v;
    }
  }
  return out;
}

function sanitizeScopedOverrides(value: unknown): ScopedKeyOverrides | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const obj = value as Record<string, unknown>;
  const out: ScopedKeyOverrides = {};
  if (obj.global && typeof obj.global === "object" && !Array.isArray(obj.global)) {
    out.global = sanitizeRecord(obj.global);
  }
  if (obj.terminal && typeof obj.terminal === "object" && !Array.isArray(obj.terminal)) {
    out.terminal = sanitizeRecord(obj.terminal);
  }
  if (obj.tasks && typeof obj.tasks === "object" && !Array.isArray(obj.tasks)) {
    out.tasks = sanitizeRecord(obj.tasks);
  }
  if (obj.diff && typeof obj.diff === "object" && !Array.isArray(obj.diff)) {
    out.diff = sanitizeRecord(obj.diff);
  }
  if (obj.leader && typeof obj.leader === "object" && !Array.isArray(obj.leader)) {
    out.leader = sanitizeRecord(obj.leader);
  }
  if (obj.views && typeof obj.views === "object" && !Array.isArray(obj.views)) {
    const views: Record<string, Record<string, string>> = {};
    for (const [k, v] of Object.entries(obj.views as Record<string, unknown>)) {
      views[k] = sanitizeRecord(v);
    }
    out.views = views;
  }
  return Object.keys(out).length > 0 ? out : undefined;
}

function sanitizePlatformOverrides(value: unknown): PlatformKeyOverrides | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const obj = value as Record<string, unknown>;
  const out: PlatformKeyOverrides = {};
  const macos = sanitizeScopedOverrides(obj.macos);
  const windows = sanitizeScopedOverrides(obj.windows);
  const linux = sanitizeScopedOverrides(obj.linux);
  if (macos) out.macos = macos;
  if (windows) out.windows = windows;
  if (linux) out.linux = linux;
  return Object.keys(out).length > 0 ? out : undefined;
}

export function sanitizeUserKeysConfig(raw: unknown): UserKeysConfig {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return cloneDefaultKeys();
  }
  const obj = raw as Record<string, unknown>;
  const viewsRaw = obj.views && typeof obj.views === "object" && !Array.isArray(obj.views)
    ? (obj.views as Record<string, unknown>)
    : {};
  const views: Record<string, Record<string, string>> = {};
  for (const [k, v] of Object.entries(viewsRaw)) {
    views[k] = sanitizeRecord(v);
  }
  const preset: KeymapPresetId | undefined =
    obj.preset === "vim-triage" ? "vim-triage" : obj.preset === "default" ? "default" : undefined;
  const leaderKey =
    typeof obj.leader_key === "string"
      ? obj.leader_key.trim()
      : typeof obj.leaderKey === "string"
        ? obj.leaderKey.trim()
        : undefined;
  const platform = sanitizePlatformOverrides(obj.platform);
  return retireMovedDefaults({
    version: typeof obj.version === "number" && Number.isFinite(obj.version) ? obj.version : 2,
    ...(preset ? { preset } : {}),
    ...(leaderKey !== undefined ? { leader_key: leaderKey } : {}),
    global: sanitizeRecord(obj.global),
    terminal: sanitizeRecord(obj.terminal),
    tasks: sanitizeRecord(obj.tasks),
    diff: sanitizeRecord(obj.diff),
    views,
    leader: sanitizeRecord(obj.leader),
    ...(platform ? { platform } : {}),
  });
}

/** Produces a canonical `keybindings.json` document from a `KeymapState`. */
export function serializeKeymapStateToFile(state: Pick<KeymapState, "keys" | "preset" | "leaderKey">): UserKeysConfig {
  const cloned = cloneKeysConfig(state.keys);
  cloned.version = 2;
  cloned.preset = state.preset;
  cloned.leader_key = state.leaderKey;
  return cloned;
}

/**
 * Merges legacy `interfaceStore.keymapOverrides` (actionId -> chord) into a
 * `UserKeysConfig`, normalizing action aliases (`dock.toggle` -> `terminal.dock`).
 * Returns `{ keys, migratedCount }`.
 */
export function migrateLegacyKeymapOverrides(
  legacyOverrides: Readonly<Record<string, string>>,
  baseKeys: UserKeysConfig,
): { keys: UserKeysConfig; migratedCount: number } {
  const next = cloneKeysConfig(baseKeys);
  let migratedCount = 0;
  for (const [rawAction, rawChord] of Object.entries(legacyOverrides)) {
    const chord = typeof rawChord === "string" ? rawChord.trim() : "";
    if (!chord) continue;
    const action = canonicalAction(rawAction);
    if (action === UNBIND_VALUE) continue;
    for (const [existingChord, existingAct] of Object.entries(next.global)) {
      if (canonicalAction(existingAct) === action) {
        delete next.global[existingChord];
      }
    }
    if (next.platform) {
      for (const osKey of ["macos", "windows", "linux"] as const) {
        const osGlobal = next.platform[osKey]?.global;
        if (!osGlobal) continue;
        for (const [existingChord, existingAct] of Object.entries(osGlobal)) {
          if (canonicalAction(existingAct) === action) {
            delete osGlobal[existingChord];
          }
        }
      }
    }
    next.global[chord] = action;
    migratedCount += 1;
  }
  return { keys: next, migratedCount };
}

function loadPersistedState(): {
  keys: UserKeysConfig;
  preset: KeymapPresetId;
  leaderKey: string;
  migratedLegacyOverrides: boolean;
} {
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_KEY);
    if (!raw) {
      return {
        keys: cloneDefaultKeys(),
        preset: "default",
        leaderKey: "Ctrl+Space",
        migratedLegacyOverrides: false,
      };
    }
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const preset: KeymapPresetId =
      parsed.preset === "vim-triage"
        ? "vim-triage"
        : parsed.preset === "git-keyboard"
          ? "git-keyboard"
          : "default";
    const leaderKey = typeof parsed.leaderKey === "string" ? parsed.leaderKey.trim() : "Ctrl+Space";
    const keys = parsed.keys
      ? mergeMissingDefaults(sanitizeUserKeysConfig(parsed.keys), preset)
      : cloneDefaultKeys(preset);
    const migratedLegacyOverrides = parsed.migratedLegacyOverrides === true;
    return { keys, preset, leaderKey, migratedLegacyOverrides };
  } catch {
    return {
      keys: cloneDefaultKeys(),
      preset: "default",
      leaderKey: "Ctrl+Space",
      migratedLegacyOverrides: false,
    };
  }
}

function persistState(state: KeymapState, migratedLegacyOverrides = false): void {
  try {
    globalThis.localStorage?.setItem(
      STORAGE_KEY,
      JSON.stringify({
        keys: state.keys,
        preset: state.preset,
        leaderKey: state.leaderKey,
        migratedLegacyOverrides,
      }),
    );
  } catch {
    // Ignore storage quota / restricted context errors.
  }
}

const LEADER_TIMEOUT_MS = 2500;

function createKeymapStore() {
  const initial = loadPersistedState();
  let migratedLegacyOverrides = initial.migratedLegacyOverrides;
  let state: KeymapState = {
    keys: initial.keys,
    preset: initial.preset,
    leaderActive: false,
    leaderKey: initial.leaderKey,
    errors: [],
    revision: 0,
  };
  let leaderTimer: ReturnType<typeof setTimeout> | null = null;
  let persistenceHandler: KeymapPersistenceHandler | null = null;
  /** The newest save to the shortcuts file, and whether it has failed. */
  let lastSave: Promise<boolean> = Promise.resolve(true);
  let lastSaveFailed = false;
  const { subscribe, set } = writable<KeymapState>(state);

  function publish(
    next: KeymapState,
    save = false,
    options?: { force?: boolean; migrated?: boolean; skipFilePersist?: boolean },
  ) {
    state = next;
    if (save) {
      persistState(next, migratedLegacyOverrides);
      if (
        persistenceHandler &&
        !options?.skipFilePersist &&
        (next.errors.length === 0 || options?.force)
      ) {
        const answer = persistenceHandler(serializeKeymapStateToFile(next), {
          force: options?.force,
          migrated: options?.migrated,
        });
        const save: Promise<boolean> = Promise.resolve(answer)
          .then((written) => written !== false, () => false)
          .then((written) => {
            if (save === lastSave) lastSaveFailed = !written;
            return written;
          });
        lastSave = save;
        lastSaveFailed = false;
      }
    }
    set(next);
  }

  function clearLeaderTimer() {
    if (leaderTimer !== null) {
      clearTimeout(leaderTimer);
      leaderTimer = null;
    }
  }

  function exitLeader() {
    clearLeaderTimer();
    if (!state.leaderActive) return;
    publish({ ...state, leaderActive: false });
  }

  function enterLeader() {
    clearLeaderTimer();
    publish({ ...state, leaderActive: true });
    leaderTimer = setTimeout(() => {
      leaderTimer = null;
      if (state.leaderActive) publish({ ...state, leaderActive: false });
    }, LEADER_TIMEOUT_MS);
  }

  function resolve(e: KeyEventLike, scope: KeyScope, mac = isMacOS(), os?: HostOS): KeyMatchResult {
    if (isEscapeHatchEvent(e)) return null;
    const chord = eventToChord(e);
    const platformId = resolvePlatformId(mac, os);
    if (scope === "terminal") {
      const hit = lookupMap(effectiveScopeMap(state.keys, "terminal", platformId), chord, mac);
      if (hit) return hit;
    } else if (scope === "tasks") {
      const hit = lookupMap(effectiveScopeMap(state.keys, "tasks", platformId), chord, mac);
      if (hit) return hit;
    } else if (scope === "diff") {
      const hit = lookupMap(effectiveScopeMap(state.keys, "diff", platformId), chord, mac);
      if (hit) return hit;
    } else if (scope.startsWith("view:")) {
      const hit = lookupMap(effectiveScopeMap(state.keys, scope, platformId), chord, mac);
      if (hit) return hit;
    }
    return lookupMap(effectiveScopeMap(state.keys, "global", platformId), chord, mac);
  }

  function resolveLeaderStroke(e: KeyEventLike, os?: HostOS): string | null {
    if (e.key === "Escape") {
      exitLeader();
      return null;
    }
    const key = e.key.length === 1 ? e.key : normKey(e.key);
    const leaderMap = effectiveScopeMap(state.keys, "leader", resolvePlatformId(isMacOS(), os));
    const direct = leaderMap[key] ?? leaderMap[key.toLowerCase()];
    exitLeader();
    if (!direct) return null;
    const action = canonicalAction(direct);
    return action === UNBIND_VALUE ? null : action;
  }

  function isLeaderTrigger(e: KeyEventLike, mac = isMacOS()): boolean {
    if (!state.leaderKey) return false;
    const target = normalizeChord(state.leaderKey, mac);
    return target !== null && eventToChord(e) === target;
  }

  function chordForAction(
    actionId: string,
    scope?: KeyScope,
  ): string | null {
    const canonical = canonicalAction(actionId);
    const spec = findActionSpec(canonical);
    const effectiveScope: KeyScope = scope ?? (spec?.scope === "leader" ? "global" : spec?.scope) ?? "global";
    const scopes: Record<string, string>[] = [];
    if (effectiveScope === "terminal") scopes.push(state.keys.terminal);
    else if (effectiveScope === "tasks") scopes.push(state.keys.tasks);
    else if (effectiveScope === "diff") scopes.push(state.keys.diff);
    else if (effectiveScope.startsWith("view:")) {
      const v = state.keys.views[effectiveScope.slice(5)];
      if (v) scopes.push(v);
    }
    if (effectiveScope === "global" || scopes.length === 0) {
      scopes.push(state.keys.global);
    }

    for (const map of scopes) {
      for (const [chord, rawAction] of Object.entries(map)) {
        if (canonicalAction(rawAction) === canonical) {
          return chord;
        }
      }
    }
    return null;
  }

  function chordTokensForAction(
    actionId: string,
    os: HostOS,
    scope?: KeyScope,
  ): string[] | null {
    const chord = chordForAction(actionId, scope);
    if (!chord) return null;
    if (!chord.includes("+") && chord.length === 2 && (chord.startsWith("[") || chord.startsWith("]") || chord.startsWith("g"))) {
      return [chord[0], chord[1]];
    }
    const tokens = chordToKeyTokens(chord, os);
    return tokens.length > 0 ? tokens : [chord];
  }

  function formattedChordForAction(
    actionId: string,
    os: HostOS,
    scope?: KeyScope,
  ): string | null {
    const tokens = chordTokensForAction(actionId, os, scope);
    if (!tokens || tokens.length === 0) return null;
    if (os === "macos") {
      const symbolOnly = tokens.every((t) => ["⌘", "⌥", "⇧", "⌃"].includes(t) || t.length === 1 || t === "Enter" || t === "⌫" || /^F\d+$/.test(t));
      return symbolOnly ? tokens.join("") : tokens.join("+");
    }
    return tokens.join("+");
  }

  function isActionOverridden(actionId: string, os: HostOS = isMacOS() ? "macos" : "linux"): boolean {
    const canonical = canonicalAction(actionId);
    const spec = findActionSpec(canonical);
    if (!spec) return false;
    const current = chordForAction(canonical, spec.scope === "leader" ? "global" : spec.scope);
    if (!current) return true;
    const mac = os === "macos";
    return normalizeChord(current, mac) !== normalizeChord(spec.defaultConfig, mac);
  }

  function resetActionToDefault(actionId: string): void {
    const canonical = canonicalAction(actionId);
    const spec = findActionSpec(canonical);
    if (!spec) return;
    rebindAction(spec.scope === "leader" ? "global" : spec.scope, canonical, spec.defaultConfig);
  }

  function resolveGlobal(
    e: KeyEventLike,
    opts: { isInput: boolean; mac?: boolean; disabledFeatures?: readonly string[] },
  ): KeyMatchResult {
    if (isEscapeHatchEvent(e)) return null;
    const mac = opts.mac ?? isMacOS();
    const disabled = opts.disabledFeatures ?? [];
    const hit = lookupMap(state.keys.global, eventToChord(e), mac);
    if (hit?.kind === "unbound") {
      return opts.isInput ? null : hit;
    }
    if (hit?.kind === "action") {
      const spec = findActionSpec(hit.action);
      if (opts.isInput && !spec?.allowInInput) return null;
      if (spec?.feature && featureReason(spec.feature, disabled) !== undefined) return null;
      return hit;
    }
    // Historical lenient defaults for un-overridden built-ins (e.g. Ctrl+K on macOS,
    // Cmd+= with Shift/Alt for zoom, Ctrl+Shift+` for dock).
    for (const spec of UNIFIED_ACTION_CATALOG) {
      if (spec.scope !== "global") continue;
      if (opts.isInput && !spec.allowInInput) continue;
      if (spec.feature && featureReason(spec.feature, disabled) !== undefined) continue;
      const bound = chordForAction(spec.id, "global");
      if (!bound) continue; // explicitly unbound
      if (normalizeChord(bound, mac) !== normalizeChord(spec.defaultConfig, mac)) continue; // overridden
      if (eventMatchesLenientDefault(spec.id, e)) {
        return { kind: "action", action: spec.id };
      }
    }
    return null;
  }

  function migrateLegacyOverrides(
    overrides: Readonly<Record<string, string>>,
    os: HostOS = isMacOS() ? "macos" : "linux",
    options?: { force?: boolean },
  ): number {
    if (migratedLegacyOverrides && !options?.force) return 0;
    const entries = Object.entries(overrides);
    migratedLegacyOverrides = true;
    if (entries.length === 0) {
      persistState(state, true);
      return 0;
    }
    const { accepted } = acceptedKeymapOverrides(overrides, os);
    const next = cloneKeysConfig(state.keys);
    let count = 0;
    for (const [rawId, rawChord] of Object.entries(accepted)) {
      const canonical = canonicalAction(rawId);
      const spec = findActionSpec(canonical);
      if (!spec) continue;
      const configChord = chordToConfigChord(rawChord, os);
      if (!configChord) continue;
      const bucket = ensureScopeBucket(next, spec.scope);
      for (const [chord, act] of Object.entries(bucket)) {
        if (canonicalAction(act) === canonical) {
          delete bucket[chord];
        }
      }
      bucket[configChord] = canonical;
      count += 1;
    }
    publish({ ...state, keys: next, revision: state.revision + 1 }, true);
    return count;
  }

  function isManagedCatalogScope(scope: KeyActionScope): scope is ManagedCatalogScope {
    return (MANAGED_CATALOG_SCOPES as readonly string[]).includes(scope);
  }

  function rebindAction(
    scope: KeyActionScope,
    actionId: string,
    newChord: string,
  ): void {
    const next = cloneKeysConfig(state.keys);
    const canonical = canonicalAction(actionId);
    const bucket = ensureScopeBucket(next, scope);
    const mac = isMacOS();
    const target = normalizeChord(newChord, mac);
    const released: string[] = [];
    for (const [chord, act] of Object.entries(bucket)) {
      const held = canonicalAction(act);
      if (held === canonical) {
        delete bucket[chord];
        released.push(chord);
      } else if (scope !== "leader" && held === UNBIND_VALUE && normalizeChord(chord, mac) === target) {
        // The same chord turned off under another spelling would still win the lookup.
        delete bucket[chord];
      }
    }
    if (next.platform) {
      for (const osKey of ["macos", "windows", "linux"] as const) {
        const osScope = next.platform[osKey];
        const osBucket = scope.startsWith("view:")
          ? osScope?.views?.[scope.slice(5)]
          : osScope?.[scope as "global" | "diff" | "terminal" | "tasks" | "leader"];
        if (!osBucket) continue;
        for (const [chord, act] of Object.entries(osBucket)) {
          if (canonicalAction(act) === canonical) {
            delete osBucket[chord];
          }
        }
      }
    }
    if (newChord.trim()) {
      bucket[newChord.trim()] = canonical;
    }
    if (isManagedCatalogScope(scope)) keepTurnedOff(bucket, scope, state.preset, canonical, released);
    publish({ ...state, keys: next, revision: state.revision + 1 }, true);
  }

  function unbindAction(
    scope: KeyActionScope,
    actionId: string,
  ): void {
    const next = cloneKeysConfig(state.keys);
    const canonical = canonicalAction(actionId);
    const bucket = ensureScopeBucket(next, scope);
    for (const [chord, act] of Object.entries(bucket)) {
      if (canonicalAction(act) === canonical) {
        bucket[chord] = UNBIND_VALUE;
      }
    }
    if (isManagedCatalogScope(scope)) keepTurnedOff(bucket, scope, state.preset, canonical);
    if (next.platform) {
      for (const osKey of ["macos", "windows", "linux"] as const) {
        const osScope = next.platform[osKey];
        const osBucket = scope.startsWith("view:")
          ? osScope?.views?.[scope.slice(5)]
          : osScope?.[scope as "global" | "diff" | "terminal" | "tasks" | "leader"];
        if (!osBucket) continue;
        for (const [chord, act] of Object.entries(osBucket)) {
          if (canonicalAction(act) === canonical) {
            osBucket[chord] = UNBIND_VALUE;
          }
        }
      }
    }
    publish({ ...state, keys: next, revision: state.revision + 1 }, true);
  }

  function applyPreset(preset: KeymapPresetId): KeymapUndoSnapshot {
    const snapshot = captureKeymapSnapshot(state);
    clearLeaderTimer();
    const keys = cloneDefaultKeys(preset);
    const leaderKey = preset === "vim-triage" && !state.leaderKey ? "Space" : state.leaderKey || "Ctrl+Space";
    publish(
      {
        ...state,
        preset,
        keys,
        leaderKey,
        leaderActive: false,
        revision: state.revision + 1,
      },
      true,
    );
    return snapshot;
  }

  return {
    subscribe,
    getState: () => state,
    setPersistenceHandler: (handler: KeymapPersistenceHandler | null) => {
      persistenceHandler = handler;
    },
    /** Waits for the shortcuts file. False when what is here could not be saved to it. */
    saved: async (): Promise<boolean> => {
      for (;;) {
        const save = lastSave;
        const written = await save;
        if (save === lastSave) return written;
      }
    },
    /**
     * Shows the shortcuts of `earlier` again, after newer ones could not be
     * saved. Nothing is written, so this says nothing about what the file holds.
     */
    putBack: ({ keys, preset, leaderKey }: KeymapState) => {
      publish({ ...state, keys, preset, leaderKey, revision: state.revision + 1 }, true, { skipFilePersist: true });
    },
    setLeaderKey: (leaderKey: string) => {
      const trimmed = leaderKey.trim();
      if (state.leaderKey === trimmed) return;
      publish(
        { ...state, leaderKey: trimmed, leaderActive: trimmed ? state.leaderActive : false },
        true,
      );
    },
    applySnapshot: (snap: UserConfigSnapshot) => {
      const hasErrors = Array.isArray(snap.errors) && snap.errors.length > 0;
      if (hasErrors) {
        publish(
          {
            ...state,
            errors: snap.errors,
            revision: snap.revision ?? state.revision + 1,
            configDir: snap.config_dir ?? state.configDir,
            fileExists: snap.file_exists ?? state.fileExists,
          },
          true,
          { skipFilePersist: true },
        );
        return;
      }
      if (lastSaveFailed) {
        // What is here now is what the file holds.
        lastSave = Promise.resolve(true);
        lastSaveFailed = false;
      }
      const snapPreset: KeymapPresetId =
        snap.keys?.preset === "vim-triage"
          ? "vim-triage"
          : snap.keys?.preset === "git-keyboard"
            ? "git-keyboard"
            : snap.keys?.preset === "default"
              ? "default"
              : state.preset;
      const leaderRaw = snap.ui?.leader_key ?? snap.keys?.leader_key ?? state.leaderKey;
      publish(
        {
          ...state,
          preset: snapPreset,
          keys: snap.keys ? keysAsLoaded(snap.keys, snapPreset) : cloneDefaultKeys(snapPreset),
          leaderKey: leaderRaw.trim(),
          errors: snap.errors ?? [],
          revision: snap.revision ?? state.revision + 1,
          configDir: snap.config_dir ?? state.configDir,
          fileExists: snap.file_exists ?? state.fileExists,
        },
        true,
        { skipFilePersist: true },
      );
    },
    applyKeys: (keys: UserKeysConfig, options?: { force?: boolean; migrated?: boolean }) => {
      const nextPreset: KeymapPresetId =
        keys.preset === "vim-triage"
          ? "vim-triage"
          : keys.preset === "git-keyboard"
            ? "git-keyboard"
            : keys.preset === "default"
              ? "default"
              : state.preset;
      const nextLeader =
        typeof keys.leader_key === "string" ? keys.leader_key.trim() : state.leaderKey;
      publish(
        {
          ...state,
          preset: nextPreset,
          leaderKey: nextLeader,
          keys: cloneKeysConfig(keys),
          revision: state.revision + 1,
        },
        true,
        options,
      );
    },
    rebindAction,
    unbindAction,
    applyPreset,
    resetToDefaults: (options?: { force?: boolean }): KeymapUndoSnapshot => {
      const snapshot = captureKeymapSnapshot(state);
      clearLeaderTimer();
      const defaults = cloneDefaultKeys("default");
      publish(
        {
          ...state,
          preset: "default",
          keys: defaults,
          leaderKey: defaults.leader_key ?? "Ctrl+Space",
          leaderActive: false,
          errors: [],
          revision: state.revision + 1,
        },
        true,
        { force: options?.force ?? true },
      );
      return snapshot;
    },
    enterLeader,
    exitLeader,
    isLeaderTrigger,
    resolve,
    resolveGlobal,
    migrateLegacyOverrides,
    chordForAction,
    formattedChordForAction,
    isActionOverridden,
    resetActionToDefault,
    resolveSequence: (
      prefix: string,
      e: KeyEventLike,
      scope: KeyScope,
      os?: HostOS,
    ): KeyMatchResult => {
      if (isEscapeHatchEvent(e)) return null;
      if (e.metaKey || e.ctrlKey || e.altKey || e.key.length !== 1) return null;
      const sequence = `${prefix}${e.key}`;
      const platformId = resolvePlatformId(isMacOS(), os);
      if (scope === "terminal") {
        const hit = lookupSequence(effectiveScopeMap(state.keys, "terminal", platformId), sequence);
        if (hit) return hit;
      } else if (scope === "tasks") {
        const hit = lookupSequence(effectiveScopeMap(state.keys, "tasks", platformId), sequence);
        if (hit) return hit;
      } else if (scope === "diff") {
        const hit = lookupSequence(effectiveScopeMap(state.keys, "diff", platformId), sequence);
        if (hit) return hit;
      } else if (scope.startsWith("view:")) {
        const hit = lookupSequence(effectiveScopeMap(state.keys, scope, platformId), sequence);
        if (hit) return hit;
      }
      return lookupSequence(effectiveScopeMap(state.keys, "global", platformId), sequence);
    },
    hasSequencePrefix: (prefix: string, scope: KeyScope, os?: HostOS): boolean => {
      const platformId = resolvePlatformId(isMacOS(), os);
      if (scope === "terminal" && mapHasSequencePrefix(effectiveScopeMap(state.keys, "terminal", platformId), prefix)) return true;
      if (scope === "tasks" && mapHasSequencePrefix(effectiveScopeMap(state.keys, "tasks", platformId), prefix)) return true;
      if (scope === "diff" && mapHasSequencePrefix(effectiveScopeMap(state.keys, "diff", platformId), prefix)) return true;
      if (scope.startsWith("view:") && mapHasSequencePrefix(effectiveScopeMap(state.keys, scope, platformId), prefix)) {
        return true;
      }
      return mapHasSequencePrefix(effectiveScopeMap(state.keys, "global", platformId), prefix);
    },
    resolveLeaderStroke,
    isTerminalPassthrough: (e: KeyEventLike, mac = isMacOS(), os?: HostOS): boolean => {
      if (isEscapeHatchEvent(e)) return false;
      const platformId = resolvePlatformId(mac, os);
      const hit = lookupMap(effectiveScopeMap(state.keys, "terminal", platformId), eventToChord(e), mac);
      return hit?.kind === "terminal";
    },
    chordTokensForAction,
    conflicts: (mac = isMacOS(), os?: HostOS) => detectKeybindingConflicts(state.keys, mac, os),
  };
}

export const keymapStore = createKeymapStore();

export const KEYMAP_ACTION_EVENT = "waylode:keymap-action";

/** Dispatches a cancelable surface keymap action event; returns true if consumed. */
export function dispatchKeymapSurfaceAction(
  action: string,
  target: Pick<EventTarget, "dispatchEvent"> | null | undefined =
    typeof window !== "undefined" ? window : null,
): boolean {
  if (!target || typeof CustomEvent === "undefined") return false;
  const event = new CustomEvent<{ action: string }>(KEYMAP_ACTION_EVENT, {
    detail: { action },
    cancelable: true,
  });
  return !target.dispatchEvent(event);
}

/** Steps cyclically across open agent threads (`agent.next` / `agent.prev`). */
export function stepMaviThreadKey(
  records: readonly { key: string }[],
  openKey: string | null,
  delta: 1 | -1,
): string | null {
  if (records.length === 0) return null;
  const idx = openKey ? records.findIndex((r) => r.key === openKey) : -1;
  if (idx === -1) {
    return delta === 1 ? records[0].key : records[records.length - 1].key;
  }
  const nextIdx = (idx + delta + records.length) % records.length;
  return records[nextIdx]?.key ?? null;
}

export function getActiveKeymapSnapshot(): UserKeysConfig {
  return get(keymapStore).keys;
}
