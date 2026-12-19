import { get, writable } from "svelte/store";
import { isMacOS, type HostOS } from "../platform";

export type OptionAsAlt = "auto" | "left" | "right";
export type KeyScope = "global" | "terminal" | "tasks" | "diff" | `view:${string}`;
export type KeymapPresetId = "default" | "vim-triage";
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
  version: number;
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
  scope: "global" | "diff" | "terminal" | "tasks" | "leader";
  description: string;
  category?: "Navigation" | "Workspace" | "Views" | "Appearance" | "Git" | "Diff" | "Agents";
  allowInInput?: boolean;
  feature?: string;
  nativeMenuId?: string;
}

export const ESCAPE_HATCH_LABEL = "ctrl-alt-shift-escape";
export const TERMINAL_PASSTHROUGH = "terminal";
export const UNBIND_VALUE = "unbind";

const STORAGE_KEY = "waylode.keymap.v1";

/** Canonical unified action catalog shown in Settings Keybindings Editor, ShortcutsModal & LeaderHud. */
export const KEY_ACTION_CATALOG: readonly KeyActionDescriptor[] = [
  // Navigation & Workspace
  { id: "palette.open", label: "Command palette", scope: "global", category: "Navigation", description: "Open command palette", allowInInput: true },
  { id: "shortcuts.open", label: "Keyboard shortcuts", scope: "global", category: "Navigation", description: "Open shortcuts sheet", allowInInput: true },
  { id: "settings.open", label: "Settings", scope: "global", category: "Workspace", description: "Open Settings modal", allowInInput: true },
  { id: "terminal.dock", label: "Toggle Terminal dock", scope: "global", category: "Workspace", description: "Show or hide terminal dock", allowInInput: true, feature: "hide:terminal" },
  { id: "search.find", label: "Find in Page / Commit Search", scope: "global", category: "Navigation", description: "Search commits, open file, or diff", allowInInput: true },
  { id: "zen.toggle", label: "Toggle Zen Mode", scope: "global", category: "Appearance", description: "Toggle distraction-free Zen mode" },
  { id: "focus.toggle", label: "Toggle Agent Focus", scope: "global", category: "Workspace", description: "Hide secondary views and focus Work + Mavi + Dock" },
  // Views & Surfaces
  { id: "agents.open", label: "Open Agents", scope: "global", category: "Views", description: "Open Agents surface", feature: "surface:agents" },
  { id: "fleet.open", label: "Open Fleet", scope: "global", category: "Views", description: "Open Fleet surface", feature: "surface:fleet" },
  { id: "view.work", label: "Open Work", scope: "global", category: "Views", description: "Switch to Work view", feature: "view:work", nativeMenuId: "tab-work" },
  { id: "view.code", label: "Open Code", scope: "global", category: "Views", description: "Switch to Code view", feature: "view:code", nativeMenuId: "tab-code" },
  { id: "view.history", label: "Open History", scope: "global", category: "Views", description: "Switch to History view", feature: "view:history", nativeMenuId: "tab-history" },
  { id: "view.insights", label: "Open Insights", scope: "global", category: "Views", description: "Switch to Insights view", feature: "view:insights", nativeMenuId: "tab-insights" },
  { id: "view.mavi", label: "Open Mavi", scope: "global", category: "Views", description: "Switch to Mavi view", feature: "view:mavi", nativeMenuId: "tab-mavi" },
  // Git Workflow
  { id: "git.refresh", label: "Refresh repository status", scope: "global", category: "Git", description: "Refresh working tree status and branches" },
  { id: "git.stage_all", label: "Stage all changes", scope: "global", category: "Git", description: "Stage every modified and untracked file" },
  { id: "git.unstage_all", label: "Unstage all changes", scope: "global", category: "Git", description: "Unstage every staged file" },
  { id: "git.commit", label: "Commit changes", scope: "global", category: "Git", description: "Open quick commit or submit staged changes" },
  { id: "git.amend", label: "Amend last commit", scope: "global", category: "Git", description: "Amend the previous commit with staged changes" },
  { id: "git.discard", label: "Discard changes", scope: "global", category: "Git", description: "Discard unstaged changes for the selected file" },
  { id: "git.fetch", label: "Fetch remotes", scope: "global", category: "Git", description: "Fetch updates from all configured remotes" },
  { id: "git.pull", label: "Pull from remote", scope: "global", category: "Git", description: "Pull fast-forward updates from upstream" },
  { id: "git.push", label: "Push to remote", scope: "global", category: "Git", description: "Push current branch commits to upstream" },
  { id: "git.stash_save", label: "Stash working tree", scope: "global", category: "Git", description: "Save uncommitted changes to a new stash" },
  { id: "git.stash_pop", label: "Pop latest stash", scope: "global", category: "Git", description: "Apply and remove the latest stash entry" },
  { id: "git.branch_create", label: "Create branch", scope: "global", category: "Git", description: "Create a new Git branch" },
  { id: "git.branch_checkout", label: "Checkout branch", scope: "global", category: "Git", description: "Switch to another Git branch" },
  { id: "git.graph_next", label: "Next commit in graph", scope: "global", category: "Git", description: "Select the next commit in the history graph" },
  { id: "git.graph_prev", label: "Previous commit in graph", scope: "global", category: "Git", description: "Select the previous commit in the history graph" },
  // Agents & Triage
  { id: "agent.next", label: "Next agent", scope: "global", category: "Agents", description: "Cycle to next agent session" },
  { id: "agent.prev", label: "Previous agent", scope: "global", category: "Agents", description: "Cycle to previous agent session" },
  { id: "agent.next_urgent", label: "Next urgent agent", scope: "global", category: "Agents", description: "Jump to next agent needing input" },
  { id: "mavi.approve", label: "Approve Mavi request", scope: "global", category: "Agents", description: "Approve active Mavi permission prompt" },
  { id: "mavi.deny", label: "Deny Mavi request", scope: "global", category: "Agents", description: "Deny active Mavi permission prompt" },
  { id: "mavi.next_waiting", label: "Next waiting Mavi thread", scope: "global", category: "Agents", description: "Jump to next Mavi thread awaiting input (]w)" },
  { id: "mavi.prev_waiting", label: "Previous waiting Mavi thread", scope: "global", category: "Agents", description: "Jump to previous Mavi thread awaiting input ([w)" },
  { id: "worktree.next_review", label: "Next worktree review", scope: "global", category: "Agents", description: "Step to next worktree in review stepper (]l)" },
  { id: "worktree.prev_review", label: "Previous worktree review", scope: "global", category: "Agents", description: "Step to previous worktree in review stepper ([l)" },
  // Diff
  { id: "diff.next_file", label: "Next diff file", scope: "diff", category: "Diff", description: "Jump to next file in diff rail (]f)" },
  { id: "diff.prev_file", label: "Previous diff file", scope: "diff", category: "Diff", description: "Jump to previous file in diff rail ([f)" },
  { id: "diff.stage_line", label: "Stage diff line", scope: "diff", category: "Diff", description: "Stage selected line or hunk (s)" },
  { id: "diff.unstage_line", label: "Unstage diff line", scope: "diff", category: "Diff", description: "Unstage selected line or hunk (u)" },
  // Code & Appearance
  { id: "code.goto_definition", label: "Go to definition", scope: "global", category: "Navigation", description: "Jump to symbol definition (F12 / gd)" },
  { id: "zoom.in", label: "Zoom in", scope: "global", category: "Appearance", description: "Increase interface zoom", allowInInput: true },
  { id: "zoom.out", label: "Zoom out", scope: "global", category: "Appearance", description: "Decrease interface zoom", allowInInput: true },
  { id: "zoom.reset", label: "Actual size", scope: "global", category: "Appearance", description: "Reset interface zoom", allowInInput: true },
];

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
  global: {
    "CmdOrCtrl+K": "palette.open",
    "CmdOrCtrl+/": "shortcuts.open",
    "CmdOrCtrl+,": "settings.open",
    "Ctrl+`": "terminal.dock",
    "CmdOrCtrl+F": "search.find",
    "Alt+Shift+Z": "zen.toggle",
    "CmdOrCtrl+]": "agent.next",
    "CmdOrCtrl+[": "agent.prev",
    "CmdOrCtrl+Shift+U": "agent.next_urgent",
    "CmdOrCtrl+Shift+A": "agents.open",
    "CmdOrCtrl+Shift+F": "fleet.open",
    "CmdOrCtrl+Shift+Z": "focus.toggle",
    "CmdOrCtrl+Enter": "mavi.approve",
    "CmdOrCtrl+Backspace": "mavi.deny",
    "]w": "mavi.next_waiting",
    "[w": "mavi.prev_waiting",
    "]l": "worktree.next_review",
    "[l": "worktree.prev_review",
    F10: "view.work",
    F12: "code.goto_definition",
    "CmdOrCtrl+=": "zoom.in",
    "CmdOrCtrl+-": "zoom.out",
    "CmdOrCtrl+0": "zoom.reset",
    "CmdOrCtrl+R": "git.refresh",
    "CmdOrCtrl+Shift+S": "git.stage_all",
    "CmdOrCtrl+Alt+U": "git.unstage_all",
    "CmdOrCtrl+Shift+Enter": "git.commit",
    "CmdOrCtrl+Shift+M": "git.amend",
    "CmdOrCtrl+Shift+Backspace": "git.discard",
    "CmdOrCtrl+Shift+K": "git.fetch",
    "CmdOrCtrl+Shift+P": "git.pull",
    "CmdOrCtrl+Shift+L": "git.push",
    "CmdOrCtrl+Alt+S": "git.stash_save",
    "CmdOrCtrl+Alt+P": "git.stash_pop",
    "CmdOrCtrl+Shift+B": "git.branch_create",
    "CmdOrCtrl+Alt+B": "git.branch_checkout",
    "Alt+ArrowDown": "git.graph_next",
    "Alt+ArrowUp": "git.graph_prev",
  },
  terminal: {},
  tasks: {},
  diff: {
    s: "diff.stage_line",
    u: "diff.unstage_line",
    "]f": "diff.next_file",
    "[f": "diff.prev_file",
  },
  views: {
    code: {
      gd: "code.goto_definition",
    },
    history: {},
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
  "agents.next": "agent.next",
  "agent-next": "agent.next",
  "agents.prev": "agent.prev",
  "agent-prev": "agent.prev",
  "agents.urgent": "agent.next_urgent",
  "agent-next-urgent": "agent.next_urgent",
  "agent.urgent": "agent.next_urgent",
  "surface.agents": "agents.open",
  agents: "agents.open",
  "surface.fleet": "fleet.open",
  fleet: "fleet.open",
  "focus.mode": "focus.toggle",
  "agent.focus": "focus.toggle",
  "zoom-in": "zoom.in",
  "zoom-out": "zoom.out",
  "reset-zoom": "zoom.reset",
  refresh: "git.refresh",
  quick_commit: "git.commit",
  fetch: "git.fetch",
  pull: "git.pull",
  push: "git.push",
  stash: "git.stash_save",
  stash_pop: "git.stash_pop",
  new_branch: "git.branch_create",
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
  const l = raw.trim().toLowerCase();
  if (l === "esc") return "escape";
  if (l === "return") return "enter";
  if (l === " ") return "space";
  if (l === "bracketleft") return "[";
  if (l === "bracketright") return "]";
  if (l === "backquote" || l === "grave") return "`";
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
    else if (l === "cmd" || l === "command" || l === "meta" || l === "super") mods.add("cmd");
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
  const key = normKey(e.key);
  if (["control", "meta", "shift", "alt", "os"].includes(key)) return null;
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

export type KeymapPersistenceHandler = (
  keys: UserKeysConfig,
  options?: { force?: boolean; migrated?: boolean },
) => void;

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
  return cloneKeysConfig(preset === "vim-triage" ? VIM_TRIAGE_KEYS : DEFAULT_KEYS);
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
  return {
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
  };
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
    // Remove any existing chord for this action in global & platform overrides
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

function loadPersistedState(): { keys: UserKeysConfig; preset: KeymapPresetId; leaderKey: string } {
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_KEY);
    if (!raw) return { keys: cloneDefaultKeys(), preset: "default", leaderKey: "Ctrl+Space" };
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const preset: KeymapPresetId = parsed.preset === "vim-triage" ? "vim-triage" : "default";
    const leaderKey = typeof parsed.leaderKey === "string" ? parsed.leaderKey.trim() : "Ctrl+Space";
    const keys = parsed.keys ? sanitizeUserKeysConfig(parsed.keys) : cloneDefaultKeys(preset);
    return { keys, preset, leaderKey };
  } catch {
    return { keys: cloneDefaultKeys(), preset: "default", leaderKey: "Ctrl+Space" };
  }
}

function persistState(state: KeymapState): void {
  try {
    globalThis.localStorage?.setItem(
      STORAGE_KEY,
      JSON.stringify({
        keys: state.keys,
        preset: state.preset,
        leaderKey: state.leaderKey,
      }),
    );
  } catch {
    // Ignore storage quota / restricted context errors.
  }
}

const LEADER_TIMEOUT_MS = 2500;

function createKeymapStore() {
  const initial = loadPersistedState();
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
  const { subscribe, set } = writable<KeymapState>(state);

  function publish(
    next: KeymapState,
    save = false,
    options?: { force?: boolean; migrated?: boolean; skipFilePersist?: boolean },
  ) {
    state = next;
    if (save) {
      persistState(next);
      if (
        persistenceHandler &&
        !options?.skipFilePersist &&
        (next.errors.length === 0 || options?.force)
      ) {
        persistenceHandler(serializeKeymapStateToFile(next), {
          force: options?.force,
          migrated: options?.migrated,
        });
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

  function lookupChordForAction(
    actionId: string,
    os: HostOS,
    scope: KeyScope = "global",
  ): string | null {
    return chordForAction(state, scope, actionId, os);
  }

  function chordTokensForAction(
    actionId: string,
    os: HostOS,
    scope: KeyScope = "global",
  ): string[] | null {
    const chord = lookupChordForAction(actionId, os, scope);
    return chord ? chordToKeyTokens(chord, os) : null;
  }

  function rebindAction(
    scope: "global" | "diff" | "terminal" | "tasks" | "leader",
    actionId: string,
    newChord: string,
  ): void {
    const next = cloneKeysConfig(state.keys);
    const canonical = canonicalAction(actionId);
    const bucket = next[scope];
    for (const [chord, act] of Object.entries(bucket)) {
      if (canonicalAction(act) === canonical) {
        delete bucket[chord];
      }
    }
    if (next.platform) {
      for (const osKey of ["macos", "windows", "linux"] as const) {
        const osBucket = next.platform[osKey]?.[scope];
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
    publish({ ...state, keys: next, revision: state.revision + 1 }, true);
  }

  function unbindAction(
    scope: "global" | "diff" | "terminal" | "tasks" | "leader",
    actionId: string,
  ): void {
    const next = cloneKeysConfig(state.keys);
    const canonical = canonicalAction(actionId);
    const bucket = next[scope];
    for (const [chord, act] of Object.entries(bucket)) {
      if (canonicalAction(act) === canonical) {
        bucket[chord] = UNBIND_VALUE;
      }
    }
    if (next.platform) {
      for (const osKey of ["macos", "windows", "linux"] as const) {
        const osBucket = next.platform[osKey]?.[scope];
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

  function applyPreset(preset: KeymapPresetId): void {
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
  }

  return {
    subscribe,
    getState: () => state,
    setPersistenceHandler: (handler: KeymapPersistenceHandler | null) => {
      persistenceHandler = handler;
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
      const snapPreset: KeymapPresetId =
        snap.keys?.preset === "vim-triage"
          ? "vim-triage"
          : snap.keys?.preset === "default"
            ? "default"
            : state.preset;
      const leaderRaw = snap.ui?.leader_key ?? snap.keys?.leader_key ?? state.leaderKey;
      publish(
        {
          ...state,
          preset: snapPreset,
          keys: snap.keys ?? cloneDefaultKeys(snapPreset),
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
    resetToDefaults: (options?: { force?: boolean }) => {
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
    },
    enterLeader,
    exitLeader,
    isLeaderTrigger,
    resolve,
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
    chordForAction: lookupChordForAction,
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
