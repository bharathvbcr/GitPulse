import { get, writable } from "svelte/store";
import { isMacOS, type HostOS } from "../platform";
import {
  CANONICAL_KEY_ACTIONS,
  CANONICAL_TO_LEGACY_PROFILE_ACTION,
  LEGACY_TO_CANONICAL_ACTION,
  LENIENT_DEFAULTS,
  canonicalChordKey,
  eventMatchesChord,
  findCanonicalAction,
  overrideProblem,
  parseChord,
  reservedDefaultOwners,
  scopedOverrideProblem,
  toLegacyProfileActionId,
  type KeyActionDescriptor,
  type RejectedKeybinding,
} from "../keyboard/keymap";

export {
  CANONICAL_KEY_ACTIONS,
  CANONICAL_TO_LEGACY_PROFILE_ACTION,
  LEGACY_TO_CANONICAL_ACTION,
  toLegacyProfileActionId,
  findCanonicalAction,
  type KeyActionDescriptor,
  type RejectedKeybinding,
};

export type OptionAsAlt = "auto" | "left" | "right";
export type KeyScope = "global" | "terminal" | "tasks" | "diff" | `view:${string}`;
export type KeymapPresetId = "default" | "vim-triage";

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

export const ESCAPE_HATCH_LABEL = "ctrl-alt-shift-escape";
export const TERMINAL_PASSTHROUGH = "terminal";
export const UNBIND_VALUE = "unbind";

const STORAGE_KEY = "waylode.keymap.v1";
const LEGACY_MIGRATION_KEY = "waylode.keymap.legacy-migrated.v1";

/** Canonical action catalog shown in Settings Keybindings Editor & LeaderHud. */
export const KEY_ACTION_CATALOG: readonly KeyActionDescriptor[] = CANONICAL_KEY_ACTIONS;

export const DEFAULT_KEYS: UserKeysConfig = {
  version: 2,
  global: {
    "CmdOrCtrl+K": "palette.open",
    "CmdOrCtrl+P": "palette.quick_open",
    "CmdOrCtrl+Shift+S": "palette.symbols",
    "CmdOrCtrl+/": "shortcuts.open",
    "CmdOrCtrl+,": "settings.open",
    "Ctrl+`": "terminal.dock",
    "CmdOrCtrl+F": "search.find",
    "CmdOrCtrl+]": "agent.next",
    "CmdOrCtrl+[": "agent.prev",
    "CmdOrCtrl+Shift+U": "agent.next_urgent",
    "CmdOrCtrl+Shift+A": "agents.open",
    "CmdOrCtrl+Shift+F": "fleet.open",
    "CmdOrCtrl+Shift+Z": "focus.toggle",
    "Alt+Shift+Z": "zen.toggle",
    "CmdOrCtrl+Enter": "mavi.approve",
    "CmdOrCtrl+Backspace": "mavi.deny",
    "]w": "mavi.next_waiting",
    "[w": "mavi.prev_waiting",
    "]l": "worktree.next_review",
    "[l": "worktree.prev_review",
    F10: "view.work",
    "AltCmdOrCtrlShift+1": "view.code",
    "AltCmdOrCtrlShift+2": "view.history",
    "AltCmdOrCtrlShift+3": "view.insights",
    "AltCmdOrCtrlShift+4": "view.mavi",
    F12: "code.goto_definition",
    "CmdOrCtrl+=": "zoom.in",
    "CmdOrCtrl+-": "zoom.out",
    "CmdOrCtrl+0": "zoom.reset",
    "CmdOrCtrl+O": "repo.open",
    "CmdOrCtrl+Shift+O": "repo.clone",
    "CmdOrCtrl+Shift+W": "repo.close_tab",
    "CmdOrCtrl+Shift+Y": "repo.reopen_tab",
    "CmdOrCtrl+R": "repo.refresh",
    "CmdOrCtrl+Shift+K": "repo.fetch",
    "CmdOrCtrl+Shift+P": "repo.pull",
    "CmdOrCtrl+Shift+G": "repo.push",
    "CmdOrCtrl+Shift+T": "theme.toggle",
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
};

export function canonicalAction(raw: string): string {
  const t = raw.trim();
  if (t === "" || t === UNBIND_VALUE) return UNBIND_VALUE;
  return ALIAS_MAP[t] ?? t;
}

/** Hardcoded, unbindable escape hatch: Ctrl+Alt+Shift+Escape. */
/**
 * Copies the fields chord matching reads, with `code` always a string.
 *
 * Field by field, never `{ ...e }`: on a real `KeyboardEvent` `key`, `code`
 * and the modifiers are accessors on the prototype, so a spread copies none
 * of them and the matcher then reads `undefined.trim()`.
 */
function withCode(e: KeyEventLike) {
  return {
    key: e.key,
    code: e.code ?? "",
    metaKey: Boolean(e.metaKey),
    ctrlKey: Boolean(e.ctrlKey),
    altKey: Boolean(e.altKey),
    shiftKey: Boolean(e.shiftKey),
  };
}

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

  // Symbolic macOS modifier prefixes (e.g. "⌘K", "⌥⌘1", "⌃`", "⌘⇧F")
  if (/[⌘⌥⌃⇧]/.test(t)) {
    const mods = new Set<string>();
    let rem = t;
    for (;;) {
      if (rem.startsWith("⌘")) { mods.add("cmd"); rem = rem.slice(1); continue; }
      if (rem.startsWith("⌥")) { mods.add("alt"); rem = rem.slice(1); continue; }
      if (rem.startsWith("⌃")) { mods.add("ctrl"); rem = rem.slice(1); continue; }
      if (rem.startsWith("⇧")) { mods.add("shift"); rem = rem.slice(1); continue; }
      break;
    }
    if (!rem) return null;
    const sorted = [...mods].sort();
    const key = normKey(rem);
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
    if (l === "cmdorctrl" || l === "commandorcontrol" || l === "mod" || l === "primary") {
      mods.add(mac ? "cmd" : "ctrl");
    } else if (l === "altcmdorctrlshift") {
      if (mac) {
        mods.add("alt");
        mods.add("cmd");
      } else {
        mods.add("ctrl");
        mods.add("shift");
      }
    } else if (l === "cmd" || l === "command" || l === "meta" || l === "super") {
      mods.add("cmd");
    } else if (l === "ctrl" || l === "control") {
      mods.add("ctrl");
    } else if (l === "alt" || l === "option" || l === "opt") {
      mods.add("alt");
    } else if (l === "shift") {
      mods.add("shift");
    } else {
      return null;
    }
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
  return cloneKeysConfig(preset === "vim-triage" ? VIM_TRIAGE_KEYS : DEFAULT_KEYS);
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

function mergeMissingGlobalDefaults(keys: UserKeysConfig, preset: KeymapPresetId): UserKeysConfig {
  const defaults = preset === "vim-triage" ? VIM_TRIAGE_KEYS.global : DEFAULT_KEYS.global;
  const next = cloneKeysConfig(keys);
  const existingActions = new Set(
    Object.values(next.global).map((a) => canonicalAction(a)),
  );
  const mac = isMacOS();
  const existingChords = new Set(
    Object.keys(next.global).map((c) => normalizeChord(c, mac) ?? c.toLowerCase()),
  );
  for (const [chord, action] of Object.entries(defaults)) {
    const canonical = canonicalAction(action);
    const norm = normalizeChord(chord, mac) ?? chord.toLowerCase();
    if (!existingActions.has(canonical) && !existingChords.has(norm)) {
      next.global[chord] = canonical;
    }
  }
  return next;
}

/**
 * Validates and sanitizes a `UserKeysConfig` (e.g. from `waylode-config.json`),
 * normalizing legacy action aliases and enforcing `overrideProblem` safety rules
 * so unsafe chords (Escape, bare printable keys in global scope, reserved OS
 * chords, unknown keys, or escape hatch overrides) can never be imported.
 */
export function validateAndSanitizeKeysConfig(
  raw: UserKeysConfig,
  os: HostOS = isMacOS() ? "macos" : "linux",
): { keys: UserKeysConfig; rejected: RejectedKeybinding[] } {
  const mac = os === "macos";
  const rejected: RejectedKeybinding[] = [];
  const owners = reservedDefaultOwners();
  const out: UserKeysConfig = {
    version: raw.version ?? 2,
    global: {},
    terminal: {},
    tasks: {},
    diff: {},
    views: {},
    leader: {},
  };

  const isTwoKeySequence = (chord: string): boolean =>
    !chord.includes("+") && !/[⌘⌥⌃⇧]/.test(chord) && chord.length === 2;

  const isEscapeHatchChordString = (chord: string): boolean => {
    const norm = normalizeChord(chord, mac);
    return norm === "alt+ctrl+shift+escape";
  };

  // Validate global bucket
  const takenGlobal = new Map<string, string>();
  for (const [rawChord, rawAction] of Object.entries(raw.global ?? {})) {
    const chord = rawChord.trim();
    if (!chord) continue;
    if (isEscapeHatchChordString(chord)) {
      rejected.push({ actionId: canonicalAction(rawAction), chord, reason: "reserved escape hatch" });
      continue;
    }
    const action = canonicalAction(rawAction);
    if (action === UNBIND_VALUE || action === TERMINAL_PASSTHROUGH) {
      out.global[chord] = action;
      continue;
    }
    if (isTwoKeySequence(chord)) {
      out.global[chord] = action;
      continue;
    }
    const parsed = parseChord(chord, os);
    const spec = findCanonicalAction(action) ?? { id: action, allowInInput: false };
    const reason = overrideProblem(spec, parsed, takenGlobal, owners);
    if (reason) {
      rejected.push({ actionId: action, chord, reason });
      continue;
    }
    if (parsed) takenGlobal.set(canonicalChordKey(parsed), action);
    out.global[chord] = action;
  }

  // Validate scoped buckets (diff, tasks, terminal)
  const validateScopedBucket = (
    bucket: Record<string, string> | undefined,
    target: Record<string, string>,
  ) => {
    const taken = new Map<string, string>();
    for (const [rawChord, rawAction] of Object.entries(bucket ?? {})) {
      const chord = rawChord.trim();
      if (!chord) continue;
      if (isEscapeHatchChordString(chord)) {
        rejected.push({ actionId: canonicalAction(rawAction), chord, reason: "reserved escape hatch" });
        continue;
      }
      const action = canonicalAction(rawAction);
      if (action === UNBIND_VALUE || action === TERMINAL_PASSTHROUGH) {
        target[chord] = action;
        continue;
      }
      if (isTwoKeySequence(chord)) {
        target[chord] = action;
        continue;
      }
      const parsed = parseChord(chord, os);
      const reason = scopedOverrideProblem(parsed, taken);
      if (reason) {
        rejected.push({ actionId: action, chord, reason });
        continue;
      }
      if (parsed) taken.set(canonicalChordKey(parsed), action);
      target[chord] = action;
    }
  };

  validateScopedBucket(raw.diff, out.diff);
  validateScopedBucket(raw.tasks, out.tasks);
  validateScopedBucket(raw.terminal, out.terminal);

  for (const [view, map] of Object.entries(raw.views ?? {})) {
    out.views[view] = {};
    validateScopedBucket(map, out.views[view]);
  }

  // Leader strokes are single keys (or escape-forbidden)
  for (const [rawKey, rawAction] of Object.entries(raw.leader ?? {})) {
    const key = rawKey.trim();
    if (!key) continue;
    const action = canonicalAction(rawAction);
    if (key.toLowerCase() === "escape" || key.toLowerCase() === "esc") {
      rejected.push({ actionId: action, chord: key, reason: "Escape cannot be rebound" });
      continue;
    }
    out.leader[key] = action;
  }

  return { keys: out, rejected };
}

function loadPersistedState(): { keys: UserKeysConfig; preset: KeymapPresetId; leaderKey: string } {
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_KEY);
    if (!raw) return { keys: cloneDefaultKeys(), preset: "default", leaderKey: "Ctrl+Space" };
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const preset: KeymapPresetId = parsed.preset === "vim-triage" ? "vim-triage" : "default";
    const leaderKey = typeof parsed.leaderKey === "string" ? parsed.leaderKey.trim() : "Ctrl+Space";
    const keys = parsed.keys
      ? mergeMissingGlobalDefaults(sanitizeUserKeysConfig(parsed.keys), preset)
      : cloneDefaultKeys(preset);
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
  let legacyMigratedInSession = false;
  const { subscribe, set } = writable<KeymapState>(state);

  function publish(next: KeymapState, save = false) {
    state = next;
    if (save) persistState(next);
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

  function chordTokensForAction(
    actionId: string,
    os: HostOS,
    scope: KeyScope = "global",
  ): string[] | null {
    const canonical = canonicalAction(actionId);
    const scopes: Record<string, string>[] = [];
    if (scope === "terminal") scopes.push(state.keys.terminal);
    else if (scope === "tasks") scopes.push(state.keys.tasks);
    else if (scope === "diff") scopes.push(state.keys.diff);
    else if (scope.startsWith("view:")) {
      const v = state.keys.views[scope.slice(5)];
      if (v) scopes.push(v);
    }
    scopes.push(state.keys.global);

    for (const map of scopes) {
      for (const [chord, rawAction] of Object.entries(map)) {
        if (canonicalAction(rawAction) === canonical) {
          return chordToKeyTokens(chord, os);
        }
      }
    }
    return null;
  }

  function rebindAction(
    scope: "global" | "diff" | "terminal" | "tasks" | "leader",
    actionId: string,
    newChord: string,
  ): void {
    const canonical = canonicalAction(actionId);
    const next = cloneKeysConfig(state.keys);
    const bucket = next[scope];
    for (const [chord, act] of Object.entries(bucket)) {
      if (canonicalAction(act) === canonical) {
        delete bucket[chord];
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
    const canonical = canonicalAction(actionId);
    const next = cloneKeysConfig(state.keys);
    const bucket = next[scope];
    for (const [chord, act] of Object.entries(bucket)) {
      if (canonicalAction(act) === canonical) {
        bucket[chord] = UNBIND_VALUE;
      }
    }
    publish({ ...state, keys: next, revision: state.revision + 1 }, true);
  }

  function defaultChordForAction(
    scope: "global" | "diff" | "terminal" | "tasks" | "leader",
    actionId: string,
    preset: KeymapPresetId = state.preset,
  ): string | null {
    const canonical = canonicalAction(actionId);
    const defaults = (preset === "vim-triage" ? VIM_TRIAGE_KEYS : DEFAULT_KEYS)[scope];
    for (const [chord, act] of Object.entries(defaults)) {
      if (canonicalAction(act) === canonical) return chord;
    }
    return null;
  }

  function resetActionToDefault(
    scope: "global" | "diff" | "terminal" | "tasks" | "leader",
    actionId: string,
  ): void {
    const canonical = canonicalAction(actionId);
    const next = cloneKeysConfig(state.keys);
    const bucket = next[scope];
    for (const [chord, act] of Object.entries(bucket)) {
      if (canonicalAction(act) === canonical) {
        delete bucket[chord];
      }
    }
    const defChord = defaultChordForAction(scope, canonical);
    if (defChord) {
      bucket[defChord] = canonical;
    }
    publish({ ...state, keys: next, revision: state.revision + 1 }, true);
  }

  function boundChordInGlobal(actionId: string): string | null {
    const canonical = canonicalAction(actionId);
    for (const [chord, act] of Object.entries(state.keys.global)) {
      if (canonicalAction(act) === canonical) return chord;
    }
    return null;
  }

  function isActionOverriddenOrUnbound(actionId: string, os: HostOS): boolean {
    const canonical = canonicalAction(actionId);
    const defChord = defaultChordForAction("global", canonical);
    const current = boundChordInGlobal(canonical);
    if (!current) return Boolean(defChord);
    if (!defChord) return true;
    const parsedCur = parseChord(current, os);
    const parsedDef = parseChord(defChord, os);
    if (!parsedCur || !parsedDef) return current !== defChord;
    return canonicalChordKey(parsedCur) !== canonicalChordKey(parsedDef);
  }

  function getOverrides(os: HostOS = isMacOS() ? "macos" : "linux"): Record<string, string> {
    const out: Record<string, string> = {};
    for (const [chord, rawAction] of Object.entries(state.keys.global)) {
      const action = canonicalAction(rawAction);
      if (action === UNBIND_VALUE || action === TERMINAL_PASSTHROUGH) continue;
      const defChord = defaultChordForAction("global", action);
      if (!defChord) {
        out[action] = chord;
        continue;
      }
      const parsedCur = parseChord(chord, os);
      const parsedDef = parseChord(defChord, os);
      if (!parsedCur || !parsedDef) {
        if (chord !== defChord) out[action] = chord;
      } else if (canonicalChordKey(parsedCur) !== canonicalChordKey(parsedDef)) {
        out[action] = chord;
      }
    }
    return out;
  }

  function applyOverrides(
    overrides: Readonly<Record<string, string>>,
    os: HostOS = isMacOS() ? "macos" : "linux",
  ): { applied: string[]; rejected: RejectedKeybinding[] } {
    const next = cloneKeysConfig(state.keys);
    const applied: string[] = [];
    const rejected: RejectedKeybinding[] = [];
    const owners = reservedDefaultOwners();

    const buildTaken = (excludeAction: string): Map<string, string> => {
      const taken = new Map<string, string>();
      for (const [c, rawAct] of Object.entries(next.global)) {
        const act = canonicalAction(rawAct);
        if (act === UNBIND_VALUE || act === TERMINAL_PASSTHROUGH || act === excludeAction) continue;
        const parsed = parseChord(c, os);
        if (parsed) taken.set(canonicalChordKey(parsed), act);
      }
      return taken;
    };

    for (const [rawActionId, rawChord] of Object.entries(overrides)) {
      if (typeof rawChord !== "string" || !rawChord.trim()) continue;
      const actionId = canonicalAction(rawActionId);
      const spec = findCanonicalAction(actionId);
      if (!spec) {
        rejected.push({ actionId: rawActionId, chord: rawChord, reason: "unknown action" });
        continue;
      }
      const parsed = parseChord(rawChord, os);
      const taken = buildTaken(actionId);
      const reason = overrideProblem(spec, parsed, taken, owners);
      if (reason) {
        rejected.push({ actionId: rawActionId, chord: rawChord, reason });
        continue;
      }
      for (const [existingChord, act] of Object.entries(next.global)) {
        if (canonicalAction(act) === actionId) {
          delete next.global[existingChord];
        }
      }
      next.global[rawChord.trim()] = actionId;
      applied.push(actionId);
    }

    if (applied.length > 0) {
      publish({ ...state, keys: next, revision: state.revision + 1 }, true);
    }
    return { applied, rejected };
  }

  function migrateLegacyOverrides(
    legacyOverrides: Readonly<Record<string, string>> | null | undefined,
    os: HostOS = isMacOS() ? "macos" : "linux",
    options?: { force?: boolean },
  ): { migrated: string[]; skipped: string[] } {
    if (!options?.force) {
      if (legacyMigratedInSession) {
        return { migrated: [], skipped: [] };
      }
      try {
        if (globalThis.localStorage?.getItem(LEGACY_MIGRATION_KEY) === "1") {
          legacyMigratedInSession = true;
          return { migrated: [], skipped: [] };
        }
      } catch {
        // Ignore restricted storage errors.
      }
    }
    const entries = Object.entries(legacyOverrides ?? {});
    if (entries.length === 0) {
      legacyMigratedInSession = true;
      try {
        globalThis.localStorage?.setItem(LEGACY_MIGRATION_KEY, "1");
      } catch {
        // Ignore restricted storage errors.
      }
      return { migrated: [], skipped: [] };
    }

    const toApply: Record<string, string> = {};
    const skipped: string[] = [];
    for (const [rawId, chord] of entries) {
      const canonical = canonicalAction(rawId);
      // Do not overwrite newer explicit user overrides or explicit unbinds in keymapStore.
      if (isActionOverriddenOrUnbound(canonical, os)) {
        skipped.push(canonical);
        continue;
      }
      toApply[canonical] = chord;
    }

    const { applied, rejected } = applyOverrides(toApply, os);
    for (const r of rejected) skipped.push(r.actionId);

    legacyMigratedInSession = true;
    try {
      globalThis.localStorage?.setItem(LEGACY_MIGRATION_KEY, "1");
    } catch {
      // Ignore restricted storage errors.
    }
    return { migrated: applied, skipped };
  }

  function matchesAction(e: KeyEventLike, actionId: string, os: HostOS): boolean {
    if (isEscapeHatchEvent(e)) return false;
    const canonical = canonicalAction(actionId);
    const bound = boundChordInGlobal(canonical);
    if (!bound) return false;
    const eventWithCode = withCode(e);
    if (eventMatchesChord(eventWithCode, bound, os)) return true;
    if (!isActionOverriddenOrUnbound(canonical, os)) {
      return LENIENT_DEFAULTS[canonical]?.(eventWithCode) ?? false;
    }
    return false;
  }

  function resolveGlobalEvent(
    e: KeyEventLike,
    os: HostOS,
    options?: {
      isInput?: boolean;
      isFeatureDisabled?: (feature: string) => boolean;
    },
  ): KeyMatchResult {
    if (isEscapeHatchEvent(e)) return null;
    const isInput = Boolean(options?.isInput);
    const isFeatureDisabled = options?.isFeatureDisabled;
    const eventWithCode = withCode(e);

    // 1. Exact chord match against state.keys.global
    for (const [rawChord, rawAction] of Object.entries(state.keys.global)) {
      // Skip 2-key sequences (e.g. "]w", "[l") — handled by resolveSequence
      if (!rawChord.includes("+") && !/[⌘⌥⌃⇧]/.test(rawChord) && rawChord.length === 2) {
        continue;
      }
      if (!eventMatchesChord(eventWithCode, rawChord, os)) continue;
      const action = canonicalAction(rawAction);
      if (action === TERMINAL_PASSTHROUGH) return { kind: "terminal" };
      if (action === UNBIND_VALUE) {
        if (!isInput) return { kind: "unbound" };
        // If an allowInInput default chord was explicitly unbound, keep it unbound.
        const parsedUnbound = parseChord(rawChord, os);
        const unboundKey = parsedUnbound ? canonicalChordKey(parsedUnbound) : null;
        if (unboundKey) {
          const matchedAllowInInput = CANONICAL_KEY_ACTIONS.some((spec) => {
            if (!spec.allowInInput || !spec.defaultConfigChord) return false;
            const defParsed = parseChord(spec.defaultConfigChord, os);
            return defParsed && canonicalChordKey(defParsed) === unboundKey;
          });
          if (matchedAllowInInput) return { kind: "unbound" };
        }
        return null;
      }
      const spec = findCanonicalAction(action);
      if (isInput && !spec?.allowInInput) continue;
      if (spec?.feature && isFeatureDisabled?.(spec.feature)) continue;
      return { kind: "action", action };
    }

    // 2. Lenient built-in defaults for un-overridden, non-unbound actions
    for (const [actionId, predicate] of Object.entries(LENIENT_DEFAULTS)) {
      const canonical = canonicalAction(actionId);
      if (canonical !== actionId) continue;
      if (isActionOverriddenOrUnbound(canonical, os)) continue;
      const spec = findCanonicalAction(canonical);
      if (isInput && !spec?.allowInInput) continue;
      if (spec?.feature && isFeatureDisabled?.(spec.feature)) continue;
      if (predicate(eventWithCode)) {
        return { kind: "action", action: canonical };
      }
    }

    return null;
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
    resetActionToDefault,
    getOverrides,
    applyOverrides,
    migrateLegacyOverrides,
    isActionOverriddenOrUnbound,
    matchesAction,
    resolveGlobalEvent,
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
