import type { HostOS } from "../platform";

export type KeybindingCategory = "Navigation" | "Workspace" | "Views" | "Appearance" | "Git";

export type KeybindingActionId =
  | "palette.open"
  | "shortcuts.open"
  | "settings.open"
  | "dock.toggle"
  | "search.find"
  | "zoom.in"
  | "zoom.out"
  | "zoom.reset"
  | "zen.toggle"
  | "surface.fleet"
  | "surface.agents"
  | "view.work"
  | "view.code"
  | "view.history"
  | "view.insights"
  | "view.mavi"
  | "git.refresh"
  | "git.fetch"
  | "git.pull"
  | "git.push"
  | "git.quick_commit"
  | "git.amend_commit"
  | "git.stage_all"
  | "git.unstage_all"
  | "git.stash"
  | "git.stash_pop"
  | "git.create_branch"
  | "git.switch_branch"
  | "git.rebase"
  | "git.undo";

export interface KeybindingSpec {
  readonly id: KeybindingActionId;
  readonly label: string;
  readonly category: KeybindingCategory;
  /** macOS-first canonical chord string (e.g. `"⌘K"`, `"⌃`"`, `"⌥⌘1"`, `"F10"`). */
  readonly defaultMac: string;
  /** Windows/Linux canonical chord string. */
  readonly defaultOther: string;
  /** Whether the chord still fires when focus is inside an input/textarea. */
  readonly allowInInput?: boolean;
  /** Optional feature id (spec 005) that must not be off for this binding to run. */
  readonly feature?: string;
  /** Native menu item id, if mirrored into the desktop menu bar. */
  readonly nativeMenuId?: string;
}

export const KEYBINDING_SPECS: readonly KeybindingSpec[] = [
  { id: "palette.open", label: "Open Command Palette", category: "Navigation", defaultMac: "⌘K", defaultOther: "Ctrl+K", allowInInput: true },
  { id: "shortcuts.open", label: "Keyboard Shortcuts", category: "Navigation", defaultMac: "⌘/", defaultOther: "Ctrl+/", allowInInput: true },
  { id: "settings.open", label: "Open Settings", category: "Workspace", defaultMac: "⌘,", defaultOther: "Ctrl+,", allowInInput: true },
  { id: "dock.toggle", label: "Toggle Terminal Dock", category: "Workspace", defaultMac: "⌃`", defaultOther: "Ctrl+`", allowInInput: true, feature: "hide:terminal" },
  { id: "search.find", label: "Find in Page / Commit Search", category: "Navigation", defaultMac: "⌘F", defaultOther: "Ctrl+F", allowInInput: true },
  { id: "zoom.in", label: "Zoom In", category: "Appearance", defaultMac: "⌘+", defaultOther: "Ctrl+=", allowInInput: true },
  { id: "zoom.out", label: "Zoom Out", category: "Appearance", defaultMac: "⌘-", defaultOther: "Ctrl+-", allowInInput: true },
  { id: "zoom.reset", label: "Actual Size (Reset Zoom)", category: "Appearance", defaultMac: "⌘0", defaultOther: "Ctrl+0", allowInInput: true },
  { id: "zen.toggle", label: "Toggle Zen Mode", category: "Appearance", defaultMac: "⌥⇧Z", defaultOther: "Alt+Shift+Z" },
  { id: "surface.fleet", label: "Open Fleet", category: "Views", defaultMac: "⌘⇧F", defaultOther: "Ctrl+Shift+F", feature: "surface:fleet" },
  { id: "surface.agents", label: "Open Agents", category: "Views", defaultMac: "⌘⇧A", defaultOther: "Ctrl+Shift+A", feature: "surface:agents" },
  { id: "view.work", label: "Open Work", category: "Views", defaultMac: "F10", defaultOther: "F10", feature: "view:work", nativeMenuId: "tab-work" },
  { id: "view.code", label: "Open Code", category: "Views", defaultMac: "⌥⌘1", defaultOther: "Ctrl+Shift+1", feature: "view:code", nativeMenuId: "tab-code" },
  { id: "view.history", label: "Open History", category: "Views", defaultMac: "⌥⌘2", defaultOther: "Ctrl+Shift+2", feature: "view:history", nativeMenuId: "tab-history" },
  { id: "view.insights", label: "Open Insights", category: "Views", defaultMac: "⌥⌘3", defaultOther: "Ctrl+Shift+3", feature: "view:insights", nativeMenuId: "tab-insights" },
  { id: "view.mavi", label: "Open Mavi", category: "Views", defaultMac: "⌥⌘4", defaultOther: "Ctrl+Shift+4", feature: "view:mavi", nativeMenuId: "tab-mavi" },
  // Core Git operations. Non-macOS Push avoids Ctrl+Shift+U (Linux IBus Unicode
  // entry), Ctrl+Alt (AltGr layouts), and terminal control characters.
  { id: "git.refresh", label: "Refresh repository status", category: "Git", defaultMac: "⌘R", defaultOther: "Ctrl+R", nativeMenuId: "refresh" },
  { id: "git.fetch", label: "Fetch remotes", category: "Git", defaultMac: "⌘⇧K", defaultOther: "Ctrl+Shift+K", nativeMenuId: "fetch" },
  { id: "git.pull", label: "Pull from remote", category: "Git", defaultMac: "⌘⇧P", defaultOther: "Ctrl+Shift+P", nativeMenuId: "pull" },
  { id: "git.push", label: "Push to remote", category: "Git", defaultMac: "⌘⇧U", defaultOther: "Alt+Shift+P", nativeMenuId: "push" },
  { id: "git.quick_commit", label: "Quick commit", category: "Git", defaultMac: "⌥⌘C", defaultOther: "Alt+Shift+C", nativeMenuId: "quick-commit" },
  { id: "git.amend_commit", label: "Amend last commit", category: "Git", defaultMac: "⌥⌘M", defaultOther: "Alt+Shift+M" },
  { id: "git.stage_all", label: "Stage all changes", category: "Git", defaultMac: "⌥⌘S", defaultOther: "Alt+Shift+S", nativeMenuId: "stage-all" },
  { id: "git.unstage_all", label: "Unstage all changes", category: "Git", defaultMac: "⌥⌘U", defaultOther: "Alt+Shift+U", nativeMenuId: "unstage-all" },
  { id: "git.stash", label: "Stash working tree", category: "Git", defaultMac: "⌥⌘H", defaultOther: "Alt+Shift+H", nativeMenuId: "stash" },
  { id: "git.stash_pop", label: "Pop latest stash", category: "Git", defaultMac: "⌥⇧H", defaultOther: "Alt+Shift+O", nativeMenuId: "stash-pop" },
  { id: "git.create_branch", label: "Create branch", category: "Git", defaultMac: "⌘⇧B", defaultOther: "Ctrl+Shift+B", nativeMenuId: "create-branch" },
  { id: "git.switch_branch", label: "Switch branch", category: "Git", defaultMac: "⌥⌘B", defaultOther: "Alt+Shift+B" },
  { id: "git.rebase", label: "Interactive rebase", category: "Git", defaultMac: "⌥⌘R", defaultOther: "Alt+Shift+R", nativeMenuId: "rebase" },
  { id: "git.undo", label: "Undo last Git action", category: "Git", defaultMac: "⌥⌘Z", defaultOther: "Alt+Shift+Backspace" },
];

export type BuiltinKeymapPresetId = "default" | "desktop-git" | "modal-git";

export interface KeymapPresetSpec {
  readonly id: BuiltinKeymapPresetId;
  readonly name: string;
  readonly summary: string;
  readonly mac: Readonly<Partial<Record<KeybindingActionId, string>>>;
  readonly other: Readonly<Partial<Record<KeybindingActionId, string>>>;
}

/**
 * Curated, neutrally named built-in keymap presets layered beneath personal
 * `keymapOverrides`. Every chord is conflict-free on macOS, Windows, and Linux
 * and avoids IBus Unicode (`Ctrl+Shift+U`), AltGr (`Ctrl+Alt`), and reserved
 * system/recovery chords.
 */
export const KEYMAP_PRESETS: readonly KeymapPresetSpec[] = [
  {
    id: "default",
    name: "Waylode Default",
    summary: "Built-in cross-platform shortcuts with safe non-macOS Push.",
    mac: {},
    other: {},
  },
  {
    id: "desktop-git",
    name: "Desktop Git",
    summary: "Familiar desktop Git chords for syncing, branching, stashing, and amending.",
    mac: {
      "git.fetch": "⌘⇧G",
      "git.pull": "⌘⇧L",
      "git.push": "⌘⇧P",
      "git.amend_commit": "⌘⇧Enter",
      "git.stage_all": "⌥⌘A",
      "git.unstage_all": "⌥⌘X",
      "git.stash": "⌘⇧S",
      "git.stash_pop": "⌥⇧S",
      "git.create_branch": "⌘⇧N",
      "git.switch_branch": "⌘B",
      "git.rebase": "⌘⇧R",
      "git.undo": "⌘⇧Backspace",
    },
    other: {
      "git.fetch": "Ctrl+Shift+G",
      "git.pull": "Ctrl+Shift+L",
      "git.push": "Ctrl+Shift+P",
      "git.amend_commit": "Ctrl+Shift+Enter",
      "git.stage_all": "Alt+Shift+A",
      "git.unstage_all": "Alt+Shift+X",
      "git.stash": "Ctrl+Shift+S",
      "git.stash_pop": "Alt+Shift+P",
      "git.create_branch": "Ctrl+Shift+N",
      "git.switch_branch": "Ctrl+B",
      "git.rebase": "Ctrl+Shift+R",
      "git.undo": "Ctrl+Shift+Backspace",
    },
  },
  {
    id: "modal-git",
    name: "Modal Git",
    summary: "Mnemonic Alt-chorded Git workflow tuned for modal-editor switchers.",
    mac: {
      "git.refresh": "⌥G",
      "git.fetch": "⌥F",
      "git.pull": "⌥P",
      "git.push": "⌥⇧P",
      "git.quick_commit": "⌥C",
      "git.amend_commit": "⌥⇧C",
      "git.stage_all": "⌥A",
      "git.unstage_all": "⌥U",
      "git.stash": "⌥S",
      "git.stash_pop": "⌥⇧S",
      "git.create_branch": "⌥N",
      "git.switch_branch": "⌥B",
      "git.rebase": "⌥R",
      "git.undo": "⌥Z",
    },
    other: {
      "git.refresh": "Alt+G",
      "git.fetch": "Alt+F",
      "git.pull": "Alt+P",
      "git.push": "Alt+Shift+P",
      "git.quick_commit": "Alt+C",
      "git.amend_commit": "Alt+Shift+C",
      "git.stage_all": "Alt+A",
      "git.unstage_all": "Alt+U",
      "git.stash": "Alt+S",
      "git.stash_pop": "Alt+Shift+S",
      "git.create_branch": "Alt+N",
      "git.switch_branch": "Alt+B",
      "git.rebase": "Alt+R",
      "git.undo": "Alt+Z",
    },
  },
];

export function isKeymapPresetId(value: unknown): value is BuiltinKeymapPresetId {
  return value === "default" || value === "desktop-git" || value === "modal-git";
}

export function getKeymapPreset(id: BuiltinKeymapPresetId): KeymapPresetSpec {
  return KEYMAP_PRESETS.find((preset) => preset.id === id) ?? KEYMAP_PRESETS[0];
}

export function presetBindingsForHost(
  presetId: BuiltinKeymapPresetId,
  os: HostOS,
): Record<string, string> {
  const preset = getKeymapPreset(presetId);
  const table = os === "macos" ? preset.mac : preset.other;
  const out: Record<string, string> = {};
  for (const [id, chord] of Object.entries(table)) {
    if (typeof chord === "string" && chord.length > 0) out[id] = chord;
  }
  return out;
}

export interface PresetChordDiffRow {
  readonly id: KeybindingActionId;
  readonly label: string;
  readonly fromChord: string;
  readonly toChord: string;
}

export function presetChordDiff(
  presetId: BuiltinKeymapPresetId,
  os: HostOS,
): PresetChordDiffRow[] {
  if (presetId === "default") return [];
  const defaults = resolveKeymap({}, os, {}, "default");
  const next = resolveKeymap({}, os, {}, presetId);
  const byId = new Map(defaults.map((b) => [b.id, b.chord]));
  const rows: PresetChordDiffRow[] = [];
  for (const binding of next) {
    const fromChord = byId.get(binding.id) ?? binding.chord;
    if (fromChord !== binding.chord) {
      rows.push({ id: binding.id, label: binding.label, fromChord, toChord: binding.chord });
    }
  }
  return rows;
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
  " ": "space",
};

export function normalizeKeyName(raw: string): string {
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

  const parts = input.split("+").map((p) => p.trim()).filter(Boolean);
  if (parts.length === 0) return null;
  const rawKey = parts.pop()!;
  for (const mod of parts) {
    const m = mod.toLowerCase();
    if (m === "cmdorctrl" || m === "primary") {
      if (os === "macos") meta = true;
      else ctrl = true;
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

const DISPLAY_KEY_LABELS: Readonly<Record<string, string>> = {
  enter: "Enter",
  backspace: "Backspace",
  delete: "Delete",
  space: "Space",
  tab: "Tab",
  esc: "Esc",
  home: "Home",
  end: "End",
  pageup: "PageUp",
  pagedown: "PageDown",
  arrowup: "↑",
  arrowdown: "↓",
  arrowleft: "←",
  arrowright: "→",
};

function formatDisplayKeyLabel(key: string): string {
  return DISPLAY_KEY_LABELS[key] ?? key.toUpperCase();
}

export function formatParsedChord(parsed: ParsedChord, os: HostOS): string {
  const keyLabel = formatDisplayKeyLabel(parsed.key);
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

/** Splits a resolved chord into individual keycap tokens for display. */
export function chordToDisplayTokens(chord: string, os: HostOS): string[] {
  const parsed = parseChord(chord, os);
  if (!parsed) return chord ? [chord] : [];
  const keyLabel = formatDisplayKeyLabel(parsed.key);
  if (os === "macos") {
    const tokens: string[] = [];
    if (parsed.ctrl) tokens.push("⌃");
    if (parsed.alt) tokens.push("⌥");
    if (parsed.shift) tokens.push("⇧");
    if (parsed.meta) tokens.push("⌘");
    tokens.push(keyLabel);
    return tokens;
  }
  const tokens: string[] = [];
  if (parsed.ctrl) tokens.push("Ctrl");
  if (parsed.alt) tokens.push("Alt");
  if (parsed.shift) tokens.push("Shift");
  if (parsed.meta) tokens.push("Meta");
  tokens.push(keyLabel);
  return tokens;
}

export function eventMatchesChord(
  event: Pick<KeyboardEvent, "metaKey" | "ctrlKey" | "altKey" | "shiftKey" | "key" | "code">,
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

type KeyEventLike = Pick<KeyboardEvent, "metaKey" | "ctrlKey" | "altKey" | "shiftKey" | "key" | "code">;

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
};

/** Whether a keydown triggers a resolved binding: exactly, or, for an un-overridden built-in, as it always has. */
export function eventMatchesBinding(event: KeyEventLike, binding: ResolvedKeybinding, os: HostOS): boolean {
  if (eventMatchesChord(event, binding.chord, os)) return true;
  return !binding.overridden && !binding.fromPreset && (LENIENT_DEFAULTS[binding.id]?.(event) ?? false);
}

const TAURI_KEY_LABELS: Readonly<Record<string, string>> = {
  "+": "Plus",
  "-": "Minus",
  "=": "Equal",
  enter: "Enter",
  backspace: "Backspace",
  delete: "Delete",
  space: "Space",
  tab: "Tab",
  home: "Home",
  end: "End",
  pageup: "PageUp",
  pagedown: "PageDown",
  arrowup: "Up",
  arrowdown: "Down",
  arrowleft: "Left",
  arrowright: "Right",
};

export function chordToTauriAccelerator(chord: string, os: HostOS = "macos"): string | null {
  const parsed = parseChord(chord, os);
  if (!parsed) return null;
  const parts: string[] = [];
  if (parsed.ctrl) parts.push("Ctrl");
  if (parsed.alt) parts.push("Alt");
  if (parsed.shift) parts.push("Shift");
  if (parsed.meta) parts.push(os === "macos" ? "Super" : "CmdOrCtrl");
  const key = TAURI_KEY_LABELS[parsed.key] ?? parsed.key.toUpperCase();
  parts.push(key);
  return parts.join("+");
}

export interface ResolvedKeybinding extends KeybindingSpec {
  readonly chord: string;
  readonly overridden: boolean;
  readonly fromPreset: boolean;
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
  if (!modified && !BARE_FUNCTION_KEY.test(key)) {
    return "needs Cmd, Ctrl or Alt (a bare key would take over typing)";
  }
  if (spec.allowInInput && !meta && !ctrl && !BARE_FUNCTION_KEY.test(key)) {
    return "this shortcut works while typing, so it needs Cmd or Ctrl";
  }
  const onlyPrimary = (meta !== ctrl) && !alt && !shift;
  if (onlyPrimary && RESERVED_PRIMARY_LETTERS.has(key)) {
    return "reserved for quit, close window and text editing";
  }
  const canonical = canonicalChordKey(parsed);
  const owner = owners.get(canonical);
  if (owner && owner !== spec.id) return "reserved for Settings, the palette or the shortcut list";
  const holder = taken.get(canonical);
  if (holder) return "already used by " + holder;
  return null;
}

export function effectiveChordKeys(
  accepted: Readonly<Record<string, string>>,
  os: HostOS,
): Map<string, string> {
  // action id -> canonical chord currently bound
  const bound = new Map<string, string>();
  for (const spec of KEYBINDING_SPECS) {
    const override = accepted[spec.id];
    const parsed = override ? parseChord(override, os) : null;
    const key = parsed ? canonicalChordKey(parsed) : defaultChordKey(spec, os);
    if (key) bound.set(spec.id, key);
  }
  return bound;
}

export function takenByOthers(bound: ReadonlyMap<string, string>, actionId: string): Map<string, string> {
  const taken = new Map<string, string>();
  for (const [id, key] of bound) if (id !== actionId) taken.set(key, id);
  return taken;
}

/**
 * The overrides that may be used, judged in action order against what is
 * already bound (including any active preset chords beneath them); the rest
 * are returned with the reason. Settings, import and the key handler all go
 * through here, so none can bind what another refuses.
 */
export function acceptedKeymapOverrides(
  overrides: Readonly<Record<string, string>>,
  os: HostOS,
  presetId: BuiltinKeymapPresetId = "default",
): { accepted: Record<string, string>; rejected: RejectedKeybinding[] } {
  const baseAccepted: Record<string, string> = {};
  const owners = reservedDefaultOwners();
  if (presetId !== "default") {
    const presetBindings = presetBindingsForHost(presetId, os);
    for (const spec of KEYBINDING_SPECS) {
      const chord = presetBindings[spec.id];
      if (typeof chord !== "string" || chord === "") continue;
      const taken = takenByOthers(effectiveChordKeys(baseAccepted, os), spec.id);
      const reason = overrideProblem(spec, parseChord(chord, os), taken, owners);
      if (!reason) baseAccepted[spec.id] = chord;
    }
  }
  const accepted: Record<string, string> = {};
  const rejected: RejectedKeybinding[] = [];
  for (const spec of KEYBINDING_SPECS) {
    const chord = overrides[spec.id];
    if (typeof chord !== "string" || chord === "") continue;
    const taken = takenByOthers(effectiveChordKeys({ ...baseAccepted, ...accepted }, os), spec.id);
    const reason = overrideProblem(spec, parseChord(chord, os), taken, owners);
    if (reason) rejected.push({ actionId: spec.id, chord, reason });
    else accepted[spec.id] = chord;
  }
  for (const [actionId, chord] of Object.entries(overrides)) {
    if (!KEYBINDING_SPECS.some((spec) => spec.id === actionId)) {
      rejected.push({ actionId, chord: String(chord), reason: "unknown action" });
    }
  }
  return { accepted, rejected };
}

export function resolveKeymap(
  overrides: Readonly<Record<string, string>>,
  os: HostOS,
  modBindings: Readonly<Record<string, string>> = {},
  presetId: BuiltinKeymapPresetId = "default",
): ResolvedKeybinding[] {
  const presetBindings = presetBindingsForHost(presetId, os);
  const { accepted: presetAccepted } =
    presetId === "default"
      ? { accepted: {} as Record<string, string> }
      : acceptedKeymapOverrides(presetBindings, os, "default");
  const { accepted: userAndModAccepted } = acceptedKeymapOverrides(
    { ...modBindings, ...overrides },
    os,
    presetId,
  );
  return KEYBINDING_SPECS.map((spec) => {
    const defaultChord = os === "macos" ? spec.defaultMac : spec.defaultOther;
    const rawUserOrMod = userAndModAccepted[spec.id];
    const parsedUserOrMod = rawUserOrMod ? parseChord(rawUserOrMod, os) : null;
    if (parsedUserOrMod) {
      return {
        ...spec,
        chord: formatParsedChord(parsedUserOrMod, os),
        overridden: true,
        fromPreset: false,
      };
    }
    const rawPreset = presetAccepted[spec.id];
    const parsedPreset = rawPreset ? parseChord(rawPreset, os) : null;
    if (parsedPreset) {
      return {
        ...spec,
        chord: formatParsedChord(parsedPreset, os),
        overridden: false,
        fromPreset: true,
      };
    }
    return {
      ...spec,
      chord: defaultChord,
      overridden: false,
      fromPreset: false,
    };
  });
}
