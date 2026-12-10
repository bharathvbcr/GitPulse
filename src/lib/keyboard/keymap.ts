import type { HostOS } from "../platform";

export type KeybindingActionId =
  | "palette.open"
  | "palette.quick_open"
  | "palette.symbols"
  | "shortcuts.open"
  | "settings.open"
  | "dock.toggle"
  | "terminal.toggleTabFocus"
  | "terminal.exitFocus"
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

export type KeyActionScope = "global" | "diff" | "terminal" | "tasks" | "leader";

export interface KeyActionDescriptor {
  readonly id: string;
  readonly label: string;
  readonly scope: KeyActionScope;
  readonly description: string;
  /** Optional legacy alias used by `KEYBINDING_SPECS` and `waylode-profile/1` exports. */
  readonly legacyId?: KeybindingActionId;
  readonly category?: "Navigation" | "Workspace" | "Views" | "Appearance" | "Agents" | "Diff" | "Code";
  /** macOS-first canonical chord string (e.g. `"⌘K"`, `"⌃`"`, `"⌥⌘1"`, `"F10"`). */
  readonly defaultMac?: string;
  /** Windows/Linux canonical chord string. */
  readonly defaultOther?: string;
  /** Portable config chord used in `DEFAULT_KEYS` (e.g. `"CmdOrCtrl+K"`, `"AltCmdOrCtrlShift+1"`). */
  readonly defaultConfigChord?: string;
  /** Whether the chord still fires when focus is inside an input/textarea. */
  readonly allowInInput?: boolean;
  /** Optional feature id (spec 005) that must not be off for this binding to run. */
  readonly feature?: string;
  /** Native menu item id, if mirrored into the desktop menu bar. */
  readonly nativeMenuId?: string;
}

export interface KeybindingSpec {
  readonly id: KeybindingActionId;
  readonly canonicalId?: string;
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

/**
 * Legacy-to-canonical action ID aliases for the three actions that had
 * different names between `KEYBINDING_SPECS` and `KEY_ACTION_CATALOG`.
 */
export const LEGACY_TO_CANONICAL_ACTION: Readonly<Record<string, string>> = {
  "dock.toggle": "terminal.dock",
  "surface.fleet": "fleet.open",
  "surface.agents": "agents.open",
};

/** Reverse compatibility map for `waylode-profile/1` exports. */
export const CANONICAL_TO_LEGACY_PROFILE_ACTION: Readonly<Record<string, KeybindingActionId>> = {
  "terminal.dock": "dock.toggle",
  "fleet.open": "surface.fleet",
  "agents.open": "surface.agents",
};

export function toLegacyProfileActionId(actionId: string): string {
  return CANONICAL_TO_LEGACY_PROFILE_ACTION[actionId] ?? actionId;
}

/**
 * Single canonical registry combining the Settings Keybindings catalog actions
 * and the app-level actions (formerly `KEY_ACTION_CATALOG` and `KEYBINDING_SPECS`).
 */
export const CANONICAL_KEY_ACTIONS: readonly KeyActionDescriptor[] = [
  { id: "palette.open", legacyId: "palette.open", label: "Open Command Palette", scope: "global", category: "Navigation", description: "Open command palette", defaultMac: "⌘K", defaultOther: "Ctrl+K", defaultConfigChord: "CmdOrCtrl+K", allowInInput: true },
  { id: "palette.quick_open", legacyId: "palette.quick_open", label: "Quick Open File", scope: "global", category: "Navigation", description: "Open the command palette in file quick-open mode", defaultMac: "⌘P", defaultOther: "Ctrl+P", defaultConfigChord: "CmdOrCtrl+P", allowInInput: true },
  { id: "palette.symbols", legacyId: "palette.symbols", label: "Jump to Symbol", scope: "global", category: "Navigation", description: "Open the command palette in symbol jump mode", defaultMac: "⌘⇧S", defaultOther: "Ctrl+Shift+S", defaultConfigChord: "CmdOrCtrl+Shift+S", allowInInput: true },
  { id: "shortcuts.open", legacyId: "shortcuts.open", label: "Keyboard Shortcuts", scope: "global", category: "Navigation", description: "Open shortcuts sheet", defaultMac: "⌘/", defaultOther: "Ctrl+/", defaultConfigChord: "CmdOrCtrl+/", allowInInput: true },
  { id: "settings.open", legacyId: "settings.open", label: "Open Settings", scope: "global", category: "Workspace", description: "Open Settings modal", defaultMac: "⌘,", defaultOther: "Ctrl+,", defaultConfigChord: "CmdOrCtrl+,", allowInInput: true },
  { id: "terminal.dock", legacyId: "dock.toggle", label: "Toggle Terminal Dock", scope: "global", category: "Workspace", description: "Show or hide terminal dock", defaultMac: "⌃`", defaultOther: "Ctrl+`", defaultConfigChord: "Ctrl+`", allowInInput: true, feature: "hide:terminal" },
  { id: "terminal.toggleTabFocus", legacyId: "terminal.toggleTabFocus", label: "Toggle Terminal Tab Focus Mode", scope: "global", category: "Workspace", description: "Toggle whether Tab moves focus out of the focused terminal", defaultMac: "⌃M", defaultOther: "Ctrl+M", allowInInput: true, feature: "hide:terminal" },
  { id: "terminal.exitFocus", legacyId: "terminal.exitFocus", label: "Exit Terminal Focus", scope: "global", category: "Workspace", description: "Move focus from the terminal to the dock tab strip", defaultMac: "⇧Esc", defaultOther: "Shift+Escape", allowInInput: true, feature: "hide:terminal" },
  { id: "search.find", legacyId: "search.find", label: "Find in Page / Commit Search", scope: "global", category: "Navigation", description: "Search commits or find in active file/diff", defaultMac: "⌘F", defaultOther: "Ctrl+F", defaultConfigChord: "CmdOrCtrl+F", allowInInput: true },
  { id: "zoom.in", legacyId: "zoom.in", label: "Zoom In", scope: "global", category: "Appearance", description: "Increase interface zoom", defaultMac: "⌘+", defaultOther: "Ctrl+=", defaultConfigChord: "CmdOrCtrl+=", allowInInput: true },
  { id: "zoom.out", legacyId: "zoom.out", label: "Zoom Out", scope: "global", category: "Appearance", description: "Decrease interface zoom", defaultMac: "⌘-", defaultOther: "Ctrl+-", defaultConfigChord: "CmdOrCtrl+-", allowInInput: true },
  { id: "zoom.reset", legacyId: "zoom.reset", label: "Actual Size (Reset Zoom)", scope: "global", category: "Appearance", description: "Reset interface zoom", defaultMac: "⌘0", defaultOther: "Ctrl+0", defaultConfigChord: "CmdOrCtrl+0", allowInInput: true },
  { id: "zen.toggle", legacyId: "zen.toggle", label: "Toggle Zen Mode", scope: "global", category: "Appearance", description: "Toggle distraction-free Zen mode", defaultMac: "⌥⇧Z", defaultOther: "Alt+Shift+Z", defaultConfigChord: "Alt+Shift+Z" },
  { id: "fleet.open", legacyId: "surface.fleet", label: "Open Fleet", scope: "global", category: "Views", description: "Open Fleet surface", defaultMac: "⌘⇧F", defaultOther: "Ctrl+Shift+F", defaultConfigChord: "CmdOrCtrl+Shift+F", feature: "surface:fleet" },
  { id: "agents.open", legacyId: "surface.agents", label: "Open Agents", scope: "global", category: "Views", description: "Open Agents surface", defaultMac: "⌘⇧A", defaultOther: "Ctrl+Shift+A", defaultConfigChord: "CmdOrCtrl+Shift+A", feature: "surface:agents" },
  { id: "view.work", legacyId: "view.work", label: "Open Work", scope: "global", category: "Views", description: "Switch to Work view", defaultMac: "F10", defaultOther: "F10", defaultConfigChord: "F10", feature: "view:work", nativeMenuId: "tab-work" },
  { id: "view.code", legacyId: "view.code", label: "Open Code", scope: "global", category: "Views", description: "Switch to Code view", defaultMac: "⌥⌘1", defaultOther: "Ctrl+Shift+1", defaultConfigChord: "AltCmdOrCtrlShift+1", feature: "view:code", nativeMenuId: "tab-code" },
  { id: "view.history", legacyId: "view.history", label: "Open History", scope: "global", category: "Views", description: "Switch to History view", defaultMac: "⌥⌘2", defaultOther: "Ctrl+Shift+2", defaultConfigChord: "AltCmdOrCtrlShift+2", feature: "view:history", nativeMenuId: "tab-history" },
  { id: "view.insights", legacyId: "view.insights", label: "Open Insights", scope: "global", category: "Views", description: "Switch to Insights view", defaultMac: "⌥⌘3", defaultOther: "Ctrl+Shift+3", defaultConfigChord: "AltCmdOrCtrlShift+3", feature: "view:insights", nativeMenuId: "tab-insights" },
  { id: "view.mavi", legacyId: "view.mavi", label: "Open Mavi", scope: "global", category: "Views", description: "Switch to Mavi view", defaultMac: "⌥⌘4", defaultOther: "Ctrl+Shift+4", defaultConfigChord: "AltCmdOrCtrlShift+4", feature: "view:mavi", nativeMenuId: "tab-mavi" },
  { id: "agent.next", label: "Next agent", scope: "global", category: "Agents", description: "Cycle to next agent session", defaultMac: "⌘]", defaultOther: "Ctrl+]", defaultConfigChord: "CmdOrCtrl+]" },
  { id: "agent.prev", label: "Previous agent", scope: "global", category: "Agents", description: "Cycle to previous agent session", defaultMac: "⌘[", defaultOther: "Ctrl+[", defaultConfigChord: "CmdOrCtrl+[" },
  { id: "agent.next_urgent", label: "Next urgent agent", scope: "global", category: "Agents", description: "Jump to next agent needing input", defaultMac: "⌘⇧U", defaultOther: "Ctrl+Shift+U", defaultConfigChord: "CmdOrCtrl+Shift+U" },
  { id: "focus.toggle", label: "Toggle Agent Focus", scope: "global", category: "Workspace", description: "Hide secondary views and focus Work + Mavi + Dock", defaultMac: "⌘⇧Z", defaultOther: "Ctrl+Shift+Z", defaultConfigChord: "CmdOrCtrl+Shift+Z" },
  { id: "mavi.approve", label: "Approve Mavi request", scope: "global", category: "Agents", description: "Approve active Mavi permission prompt (⌘Enter)", defaultMac: "⌘Enter", defaultOther: "Ctrl+Enter", defaultConfigChord: "CmdOrCtrl+Enter" },
  { id: "mavi.deny", label: "Deny Mavi request", scope: "global", category: "Agents", description: "Deny active Mavi permission prompt (⌘⌫)", defaultMac: "⌘Backspace", defaultOther: "Ctrl+Backspace", defaultConfigChord: "CmdOrCtrl+Backspace" },
  { id: "mavi.next_waiting", label: "Next waiting Mavi thread", scope: "global", category: "Agents", description: "Jump to next Mavi thread awaiting input (]w)", defaultConfigChord: "]w" },
  { id: "mavi.prev_waiting", label: "Previous waiting Mavi thread", scope: "global", category: "Agents", description: "Jump to previous Mavi thread awaiting input ([w)", defaultConfigChord: "[w" },
  { id: "worktree.next_review", label: "Next worktree review", scope: "global", category: "Workspace", description: "Step to next worktree in review stepper (]l)", defaultConfigChord: "]l" },
  { id: "worktree.prev_review", label: "Previous worktree review", scope: "global", category: "Workspace", description: "Step to previous worktree in review stepper ([l)", defaultConfigChord: "[l" },
  { id: "diff.next_file", label: "Next diff file", scope: "diff", category: "Diff", description: "Jump to next file in diff rail (]f)", defaultConfigChord: "]f" },
  { id: "diff.prev_file", label: "Previous diff file", scope: "diff", category: "Diff", description: "Jump to previous file in diff rail ([f)", defaultConfigChord: "[f" },
  { id: "diff.stage_line", label: "Stage diff line", scope: "diff", category: "Diff", description: "Stage selected line or hunk (s)", defaultConfigChord: "s" },
  { id: "diff.unstage_line", label: "Unstage diff line", scope: "diff", category: "Diff", description: "Unstage selected line or hunk (u)", defaultConfigChord: "u" },
  { id: "code.goto_definition", label: "Go to definition", scope: "global", category: "Code", description: "Jump to DevMap symbol definition (F12 / gd)", defaultMac: "F12", defaultOther: "F12", defaultConfigChord: "F12" },
  { id: "repo.open", label: "Open repository", scope: "global", category: "Workspace", description: "Open a local Git repository", defaultMac: "⌘O", defaultOther: "Ctrl+O", defaultConfigChord: "CmdOrCtrl+O", allowInInput: true },
  { id: "repo.clone", label: "Clone repository", scope: "global", category: "Workspace", description: "Clone a remote Git repository", defaultMac: "⌘⇧O", defaultOther: "Ctrl+Shift+O", defaultConfigChord: "CmdOrCtrl+Shift+O", allowInInput: true },
  { id: "repo.close_tab", label: "Close repository tab", scope: "global", category: "Workspace", description: "Close the active repository tab", defaultMac: "⌘⇧W", defaultOther: "Ctrl+Shift+W", defaultConfigChord: "CmdOrCtrl+Shift+W", allowInInput: true },
  { id: "repo.reopen_tab", label: "Reopen closed repository", scope: "global", category: "Workspace", description: "Reopen the most recently closed repository tab", defaultMac: "⌘⇧Y", defaultOther: "Ctrl+Shift+Y", defaultConfigChord: "CmdOrCtrl+Shift+Y", allowInInput: true },
  { id: "repo.refresh", label: "Refresh repository", scope: "global", category: "Workspace", description: "Refresh repository status and graph", defaultMac: "⌘R", defaultOther: "Ctrl+R", defaultConfigChord: "CmdOrCtrl+R", allowInInput: true },
  { id: "repo.fetch", label: "Fetch remotes", scope: "global", category: "Workspace", description: "Fetch updates from configured remotes", defaultMac: "⌘⇧K", defaultOther: "Ctrl+Shift+K", defaultConfigChord: "CmdOrCtrl+Shift+K", allowInInput: true },
  { id: "repo.pull", label: "Pull from remote", scope: "global", category: "Workspace", description: "Pull updates from the current upstream branch", defaultMac: "⌘⇧P", defaultOther: "Ctrl+Shift+P", defaultConfigChord: "CmdOrCtrl+Shift+P", allowInInput: true },
  { id: "repo.push", label: "Push to remote", scope: "global", category: "Workspace", description: "Push local commits to the remote branch", defaultMac: "⌘⇧G", defaultOther: "Ctrl+Shift+G", defaultConfigChord: "CmdOrCtrl+Shift+G", allowInInput: true },
  { id: "theme.toggle", label: "Toggle dark / light", scope: "global", category: "Appearance", description: "Switch between dark and light appearance", defaultMac: "⌘⇧T", defaultOther: "Ctrl+Shift+T", defaultConfigChord: "CmdOrCtrl+Shift+T", allowInInput: true },
];

const CANONICAL_BY_ID: ReadonlyMap<string, KeyActionDescriptor> = new Map(
  CANONICAL_KEY_ACTIONS.map((entry) => [entry.id, entry]),
);

export function findCanonicalAction(actionId: string): KeyActionDescriptor | undefined {
  const canonical = LEGACY_TO_CANONICAL_ACTION[actionId] ?? actionId;
  return CANONICAL_BY_ID.get(canonical);
}

/** App-level specs derived from `CANONICAL_KEY_ACTIONS` (retains legacy IDs for compatibility). */
export const KEYBINDING_SPECS: readonly KeybindingSpec[] = CANONICAL_KEY_ACTIONS
  .filter((entry): entry is KeyActionDescriptor & {
    legacyId: KeybindingActionId;
    category: "Navigation" | "Workspace" | "Views" | "Appearance";
    defaultMac: string;
    defaultOther: string;
  } => Boolean(entry.legacyId && entry.defaultMac && entry.defaultOther))
  .map((entry) => ({
    id: entry.legacyId,
    canonicalId: entry.id,
    label: entry.label,
    category: entry.category,
    defaultMac: entry.defaultMac,
    defaultOther: entry.defaultOther,
    ...(entry.allowInInput !== undefined ? { allowInInput: entry.allowInInput } : {}),
    ...(entry.feature !== undefined ? { feature: entry.feature } : {}),
    ...(entry.nativeMenuId !== undefined ? { nativeMenuId: entry.nativeMenuId } : {}),
  }));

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

  const parts = input.endsWith("++")
    ? [...input.slice(0, -2).split("+").map((p) => p.trim()).filter(Boolean), "+"]
    : input.split("+").map((p) => p.trim()).filter(Boolean);
  if (parts.length === 0) return null;
  const rawKey = parts.pop()!;
  for (const mod of parts) {
    const m = mod.toLowerCase();
    if (m === "cmdorctrl" || m === "commandorcontrol" || m === "primary" || m === "mod") {
      if (os === "macos") meta = true;
      else ctrl = true;
    } else if (m === "altcmdorctrlshift") {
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
    } else if (m === "alt" || m === "option" || m === "opt") {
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
export const LENIENT_DEFAULTS: Readonly<Record<string, (event: KeyEventLike) => boolean>> = {
  "zoom.in": (e) => (e.metaKey || e.ctrlKey) && (e.key === "=" || e.key === "+"),
  "zoom.out": (e) => (e.metaKey || e.ctrlKey) && e.key === "-",
  "zoom.reset": (e) => (e.metaKey || e.ctrlKey) && e.key === "0",
  "palette.open": (e) => (e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k",
  "shortcuts.open": (e) => (e.metaKey || e.ctrlKey) && e.key === "/",
  "dock.toggle": (e) => e.ctrlKey && !e.metaKey && !e.altKey && e.key === "`",
  "terminal.dock": (e) => e.ctrlKey && !e.metaKey && !e.altKey && e.key === "`",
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
  spec: Pick<KeyActionDescriptor, "id" | "allowInInput"> & { readonly canonicalId?: string; readonly legacyId?: string },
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
  if (owner && owner !== spec.id && owner !== spec.canonicalId && owner !== spec.legacyId) {
    return "reserved for Settings, the palette or the shortcut list";
  }
  const holder = taken.get(canonical);
  if (holder) return "already used by " + holder;
  return null;
}

/**
 * Safety check for a single non-global scoped binding (diff, tasks, terminal,
 * leader): still forbids Escape, reserved OS editing/quit chords, and unknown
 * keys, while permitting single printable keys in scoped contexts.
 */
export function scopedOverrideProblem(
  parsed: ParsedChord | null,
  taken: ReadonlyMap<string, string>,
): string | null {
  if (!parsed) return "not a key chord";
  const { meta, ctrl, alt, shift, key } = parsed;
  if (key === "esc") return "Escape cannot be rebound";
  if (!VALID_KEY_NAMES.has(key)) return "not a key this app can bind";
  const onlyPrimary = (meta !== ctrl) && !alt && !shift;
  if (onlyPrimary && RESERVED_PRIMARY_LETTERS.has(key)) {
    return "reserved for quit, close window and text editing";
  }
  const holder = taken.get(canonicalChordKey(parsed));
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
    const override = accepted[spec.id] ?? (spec.canonicalId ? accepted[spec.canonicalId] : undefined);
    const parsed = override ? parseChord(override, os) : null;
    const key = parsed ? canonicalChordKey(parsed) : defaultChordKey(spec, os);
    if (key) bound.set(spec.id, key);
  }
  for (const entry of CANONICAL_KEY_ACTIONS) {
    if (entry.scope !== "global" || entry.legacyId) continue;
    const override = accepted[entry.id];
    if (!override) continue;
    const parsed = parseChord(override, os);
    if (parsed) bound.set(entry.id, canonicalChordKey(parsed));
  }
  return bound;
}

export function takenByOthers(bound: ReadonlyMap<string, string>, actionId: string): Map<string, string> {
  const canonicalTarget = LEGACY_TO_CANONICAL_ACTION[actionId] ?? actionId;
  const taken = new Map<string, string>();
  for (const [id, key] of bound) {
    const canonicalId = LEGACY_TO_CANONICAL_ACTION[id] ?? id;
    if (canonicalId !== canonicalTarget) taken.set(key, id);
  }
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
  const seenInputKeys = new Set<string>();

  for (const spec of KEYBINDING_SPECS) {
    const hasLegacy = typeof overrides[spec.id] === "string" && overrides[spec.id] !== "";
    const hasCanonical = Boolean(spec.canonicalId && spec.canonicalId !== spec.id && typeof overrides[spec.canonicalId] === "string" && overrides[spec.canonicalId] !== "");
    if (!hasLegacy && !hasCanonical) continue;
    const inputKey = hasLegacy ? spec.id : spec.canonicalId!;
    seenInputKeys.add(inputKey);
    if (hasLegacy && hasCanonical) seenInputKeys.add(spec.canonicalId!);
    const chord = overrides[inputKey];
    const taken = takenByOthers(effectiveChordKeys(accepted, os), spec.id);
    const reason = overrideProblem(spec, parseChord(chord, os), taken, owners);
    if (reason) rejected.push({ actionId: inputKey, chord, reason });
    else accepted[inputKey] = chord;
  }

  for (const entry of CANONICAL_KEY_ACTIONS) {
    if (entry.scope !== "global" || entry.legacyId) continue;
    const chord = overrides[entry.id];
    if (typeof chord !== "string" || chord === "") continue;
    seenInputKeys.add(entry.id);
    const taken = takenByOthers(effectiveChordKeys(accepted, os), entry.id);
    const reason = overrideProblem(entry, parseChord(chord, os), taken, owners);
    if (reason) rejected.push({ actionId: entry.id, chord, reason });
    else accepted[entry.id] = chord;
  }

  for (const [actionId, chord] of Object.entries(overrides)) {
    if (seenInputKeys.has(actionId)) continue;
    if (typeof chord !== "string" || chord === "") continue;
    if (!findCanonicalAction(actionId)) {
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
    const rawOverride = accepted[spec.id] ?? (spec.canonicalId ? accepted[spec.canonicalId] : undefined);
    const parsed = rawOverride ? parseChord(rawOverride, os) : null;
    return {
      ...spec,
      chord: parsed ? formatParsedChord(parsed, os) : defaultChord,
      overridden: Boolean(parsed),
    };
  });
}

/**
 * Resolves the 16 app-level `KEYBINDING_SPECS` directly from `keymapStore`'s
 * `global` chord map (`Record<chord, actionId>`), honoring canonical and legacy
 * IDs, unbinds, and `overrideProblem` safety validation.
 */
export function resolveKeymapFromKeys(
  globalMap: Readonly<Record<string, string>>,
  os: HostOS,
): ResolvedKeybinding[] {
  const overrides: Record<string, string> = {};
  const unboundCanonical = new Set<string>();
  const owners = reservedDefaultOwners();

  // Build chord -> canonical action map from keymapStore's global bucket
  for (const [rawChord, rawAction] of Object.entries(globalMap)) {
    const trimmedAction = rawAction.trim();
    if (!trimmedAction || trimmedAction === "unbind") {
      // Check if an unbound chord corresponds to any default spec chord
      const parsedUnbound = parseChord(rawChord, os);
      if (parsedUnbound) {
        const key = canonicalChordKey(parsedUnbound);
        for (const spec of KEYBINDING_SPECS) {
          if (defaultChordKey(spec, os) === key) {
            unboundCanonical.add(spec.canonicalId ?? spec.id);
          }
        }
      }
      continue;
    }
    const canonical = LEGACY_TO_CANONICAL_ACTION[trimmedAction] ?? trimmedAction;
    const spec = KEYBINDING_SPECS.find((s) => (s.canonicalId ?? s.id) === canonical);
    if (!spec) continue;
    const parsed = parseChord(rawChord, os);
    if (!parsed) continue;
    const defKey = defaultChordKey(spec, os);
    if (canonicalChordKey(parsed) !== defKey) {
      overrides[spec.id] = rawChord;
    }
  }

  const { accepted } = acceptedKeymapOverrides(overrides, os);
  return KEYBINDING_SPECS.map((spec) => {
    const canonicalId = spec.canonicalId ?? spec.id;
    const defaultChord = os === "macos" ? spec.defaultMac : spec.defaultOther;
    const rawOverride = accepted[spec.id];
    const parsed = rawOverride ? parseChord(rawOverride, os) : null;
    if (parsed) {
      return {
        ...spec,
        chord: formatParsedChord(parsed, os),
        overridden: true,
      };
    }
    if (unboundCanonical.has(canonicalId)) {
      return {
        ...spec,
        chord: "",
        overridden: true,
      };
    }
    // Check if an explicit override in globalMap was rejected by safety rules; fall back to default.
    void owners;
    return {
      ...spec,
      chord: defaultChord,
      overridden: false,
    };
  });
}
