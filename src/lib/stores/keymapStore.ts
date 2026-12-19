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
  type KeybindingSpec,
} from "../keyboard/keymap";

export type OptionAsAlt = "auto" | "left" | "right";
export type KeyScope = "global" | "terminal" | "tasks" | "diff" | `view:${string}`;
export type KeymapPresetId = "default" | "vim-triage" | "git-keyboard";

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
  global: Record<string, string>;
  terminal: Record<string, string>;
  tasks: Record<string, string>;
  diff: Record<string, string>;
  views: Record<string, Record<string, string>>;
  leader: Record<string, string>;
}

export interface ConfigFileError {
  file: string;
  message: string;
  sidecar_path: string;
}

export interface UserConfigSnapshot {
  config_dir: string;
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

function buildDefaultScopeMap(scope: "global" | "diff"): Record<string, string> {
  const map: Record<string, string> = {};
  for (const spec of UNIFIED_ACTION_CATALOG) {
    if (spec.scope === scope && spec.defaultConfig) {
      map[spec.defaultConfig] = spec.id;
    }
  }
  return map;
}

export const DEFAULT_KEYS: UserKeysConfig = {
  version: 2,
  global: buildDefaultScopeMap("global"),
  terminal: {},
  tasks: {},
  diff: buildDefaultScopeMap("diff"),
  views: {
    code: {
      gd: "code.goto_definition",
    },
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
    "?": "shortcuts.open",
  },
};

/**
 * Opt-in Vim triage preset: preserves all standard chords while defaulting
 * leader to `Space` and expanding diff/triage single-key & bracket bindings.
 */
export const VIM_TRIAGE_KEYS: UserKeysConfig = {
  version: 2,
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
  },
  leader: {
    ...DEFAULT_KEYS.leader,
    w: "mavi.next_waiting",
    l: "worktree.next_review",
    s: "diff.stage_line",
    d: "code.goto_definition",
  },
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
  tasks: {},
  diff: {
    ...DEFAULT_KEYS.diff,
    j: "diff.next_hunk",
    k: "diff.prev_hunk",
  },
  views: {
    ...DEFAULT_KEYS.views,
    history: {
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
}

export function cloneKeysConfig(source: UserKeysConfig): UserKeysConfig {
  const views: Record<string, Record<string, string>> = {};
  for (const [k, v] of Object.entries(source.views ?? {})) {
    views[k] = { ...v };
  }
  return {
    version: source.version ?? 2,
    global: { ...(source.global ?? {}) },
    terminal: { ...(source.terminal ?? {}) },
    tasks: { ...(source.tasks ?? {}) },
    diff: { ...(source.diff ?? {}) },
    views,
    leader: { ...(source.leader ?? {}) },
  };
}

function cloneDefaultKeys(preset: KeymapPresetId = "default"): UserKeysConfig {
  if (preset === "vim-triage") return cloneKeysConfig(VIM_TRIAGE_KEYS);
  if (preset === "git-keyboard") return cloneKeysConfig(GIT_KEYBOARD_KEYS);
  return cloneKeysConfig(DEFAULT_KEYS);
}

/** Merge newly-introduced catalog defaults into a persisted keymap without overwriting user customizations or unbinds. */
function mergeMissingDefaults(keys: UserKeysConfig, preset: KeymapPresetId): UserKeysConfig {
  const defaults = cloneDefaultKeys(preset);
  const next = cloneKeysConfig(keys);
  for (const scope of ["global", "diff"] as const) {
    const bucket = next[scope];
    const existingActions = new Set(Object.values(bucket).map((act) => canonicalAction(act)));
    for (const [chord, action] of Object.entries(defaults[scope])) {
      if (chord in bucket || existingActions.has(canonicalAction(action))) continue;
      bucket[chord] = action;
    }
  }
  return next;
}

/** Detects normalized chord collisions within each scope of `keys`. */
export function detectKeybindingConflicts(
  keys: UserKeysConfig,
  mac = isMacOS(),
): KeybindingConflict[] {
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
  checkMap("global", keys.global);
  checkMap("diff", keys.diff);
  checkMap("terminal", keys.terminal);
  checkMap("tasks", keys.tasks);
  checkMap("leader", keys.leader);
  for (const [view, map] of Object.entries(keys.views ?? {})) {
    checkMap(`view:${view}`, map);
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
  return {
    version: typeof obj.version === "number" && Number.isFinite(obj.version) ? obj.version : 2,
    global: sanitizeRecord(obj.global),
    terminal: sanitizeRecord(obj.terminal),
    tasks: sanitizeRecord(obj.tasks),
    diff: sanitizeRecord(obj.diff),
    views,
    leader: sanitizeRecord(obj.leader),
  };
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
  const { subscribe, set } = writable<KeymapState>(state);

  function publish(next: KeymapState, save = false) {
    state = next;
    if (save) persistState(next, migratedLegacyOverrides);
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

  function resolve(e: KeyEventLike, scope: KeyScope, mac = isMacOS()): KeyMatchResult {
    if (isEscapeHatchEvent(e)) return null;
    const chord = eventToChord(e);
    if (scope === "terminal") {
      const hit = lookupMap(state.keys.terminal, chord, mac);
      if (hit) return hit;
    } else if (scope === "tasks") {
      const hit = lookupMap(state.keys.tasks, chord, mac);
      if (hit) return hit;
    } else if (scope === "diff") {
      const hit = lookupMap(state.keys.diff, chord, mac);
      if (hit) return hit;
    } else if (scope.startsWith("view:")) {
      const hit = lookupMap(state.keys.views[scope.slice(5)], chord, mac);
      if (hit) return hit;
    }
    return lookupMap(state.keys.global, chord, mac);
  }

  function resolveLeaderStroke(e: KeyEventLike): string | null {
    if (e.key === "Escape") {
      exitLeader();
      return null;
    }
    const key = e.key.length === 1 ? e.key : normKey(e.key);
    const direct = state.keys.leader[key] ?? state.keys.leader[key.toLowerCase()];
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
      const bucket = next[spec.scope];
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

  function rebindAction(
    scope: "global" | "diff" | "terminal" | "tasks" | "leader",
    actionId: string,
    newChord: string,
  ): void {
    const next = cloneKeysConfig(state.keys);
    const bucket = next[scope];
    for (const [chord, act] of Object.entries(bucket)) {
      if (canonicalAction(act) === canonicalAction(actionId)) {
        delete bucket[chord];
      }
    }
    if (newChord.trim()) {
      bucket[newChord.trim()] = canonicalAction(actionId);
    }
    publish({ ...state, keys: next, revision: state.revision + 1 }, true);
  }

  function unbindAction(
    scope: "global" | "diff" | "terminal" | "tasks" | "leader",
    actionId: string,
  ): void {
    const next = cloneKeysConfig(state.keys);
    const bucket = next[scope];
    for (const [chord, act] of Object.entries(bucket)) {
      if (canonicalAction(act) === canonicalAction(actionId)) {
        bucket[chord] = UNBIND_VALUE;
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
    setLeaderKey: (leaderKey: string) => {
      const trimmed = leaderKey.trim();
      if (state.leaderKey === trimmed) return;
      publish(
        { ...state, leaderKey: trimmed, leaderActive: trimmed ? state.leaderActive : false },
        true,
      );
    },
    applySnapshot: (snap: UserConfigSnapshot) => {
      publish(
        {
          ...state,
          keys: snap.keys ?? cloneDefaultKeys(state.preset),
          leaderKey: (snap.ui?.leader_key ?? state.leaderKey).trim(),
          errors: snap.errors ?? [],
          revision: snap.revision ?? state.revision + 1,
        },
        true,
      );
    },
    applyKeys: (keys: UserKeysConfig) => {
      publish({ ...state, keys: cloneKeysConfig(keys), revision: state.revision + 1 }, true);
    },
    rebindAction,
    unbindAction,
    applyPreset,
    resetToDefaults: () => {
      clearLeaderTimer();
      const defaults = cloneDefaultKeys("default");
      publish(
        {
          ...state,
          preset: "default",
          keys: defaults,
          leaderActive: false,
          errors: [],
          revision: state.revision + 1,
        },
        true,
      );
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
    ): KeyMatchResult => {
      if (isEscapeHatchEvent(e)) return null;
      if (e.metaKey || e.ctrlKey || e.altKey || e.key.length !== 1) return null;
      const sequence = `${prefix}${e.key}`;
      if (scope === "terminal") {
        const hit = lookupSequence(state.keys.terminal, sequence);
        if (hit) return hit;
      } else if (scope === "tasks") {
        const hit = lookupSequence(state.keys.tasks, sequence);
        if (hit) return hit;
      } else if (scope === "diff") {
        const hit = lookupSequence(state.keys.diff, sequence);
        if (hit) return hit;
      } else if (scope.startsWith("view:")) {
        const hit = lookupSequence(state.keys.views[scope.slice(5)], sequence);
        if (hit) return hit;
      }
      return lookupSequence(state.keys.global, sequence);
    },
    hasSequencePrefix: (prefix: string, scope: KeyScope): boolean => {
      if (scope === "terminal" && mapHasSequencePrefix(state.keys.terminal, prefix)) return true;
      if (scope === "tasks" && mapHasSequencePrefix(state.keys.tasks, prefix)) return true;
      if (scope === "diff" && mapHasSequencePrefix(state.keys.diff, prefix)) return true;
      if (scope.startsWith("view:") && mapHasSequencePrefix(state.keys.views[scope.slice(5)], prefix)) {
        return true;
      }
      return mapHasSequencePrefix(state.keys.global, prefix);
    },
    resolveLeaderStroke,
    isTerminalPassthrough: (e: KeyEventLike, mac = isMacOS()): boolean => {
      if (isEscapeHatchEvent(e)) return false;
      const hit = lookupMap(state.keys.terminal, eventToChord(e), mac);
      return hit?.kind === "terminal";
    },
    chordTokensForAction,
    conflicts: (mac = isMacOS()) => detectKeybindingConflicts(state.keys, mac),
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
