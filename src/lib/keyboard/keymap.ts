import type { HostOS } from "../platform";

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
  | "view.mavi";

export interface KeybindingSpec {
  readonly id: KeybindingActionId;
  readonly label: string;
  readonly category: "Navigation" | "Workspace" | "Views" | "Appearance";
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
];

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

/** Splits a resolved app keybinding chord into individual keycap tokens for `os`. */
export function chordToDisplayTokens(chord: string, os: HostOS): string[] {
  const parsed = parseChord(chord, os);
  if (!parsed) return chord ? [chord] : [];
  const tokens: string[] = [];
  if (os === "macos") {
    if (parsed.ctrl) tokens.push("⌃");
    if (parsed.alt) tokens.push("⌥");
    if (parsed.shift) tokens.push("⇧");
    if (parsed.meta) tokens.push("⌘");
  } else {
    if (parsed.ctrl) tokens.push("Ctrl");
    if (parsed.alt) tokens.push("Alt");
    if (parsed.shift) tokens.push("Shift");
    if (parsed.meta) tokens.push("Meta");
  }
  const keyLabel =
    parsed.key === "esc"
      ? "Esc"
      : parsed.key === "enter"
        ? "Enter"
        : parsed.key === "backspace"
          ? "⌫"
          : parsed.key === "tab"
            ? "Tab"
            : parsed.key === "space"
              ? "Space"
              : parsed.key.toUpperCase();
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
  const key = parsed.key === "+" ? "Plus" : parsed.key === "-" ? "Minus" : parsed.key === "=" ? "Equal" : parsed.key.toUpperCase();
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
 * already bound; the rest are returned with the reason. Settings, import and
 * the key handler all go through here, so none can bind what another refuses.
 */
export function acceptedKeymapOverrides(
  overrides: Readonly<Record<string, string>>,
  os: HostOS,
): { accepted: Record<string, string>; rejected: RejectedKeybinding[] } {
  const accepted: Record<string, string> = {};
  const rejected: RejectedKeybinding[] = [];
  const owners = reservedDefaultOwners();
  for (const spec of KEYBINDING_SPECS) {
    const chord = overrides[spec.id];
    if (typeof chord !== "string" || chord === "") continue;
    const taken = takenByOthers(effectiveChordKeys(accepted, os), spec.id);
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
): ResolvedKeybinding[] {
  const { accepted } = acceptedKeymapOverrides({ ...modBindings, ...overrides }, os);
  return KEYBINDING_SPECS.map((spec) => {
    const defaultChord = os === "macos" ? spec.defaultMac : spec.defaultOther;
    const rawOverride = accepted[spec.id];
    const parsed = rawOverride ? parseChord(rawOverride, os) : null;
    return {
      ...spec,
      chord: parsed ? formatParsedChord(parsed, os) : defaultChord,
      overridden: Boolean(parsed),
    };
  });
}
