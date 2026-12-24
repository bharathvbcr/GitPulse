// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { HostOS } from "../platform";

export type KeyActionScope = "global" | "diff" | "terminal" | "tasks" | "leader";
export type KeyActionCategory =
  | "Navigation"
  | "Workspace"
  | "Views"
  | "Appearance"
  | "Agents & Triage"
  | "Git"
  | "Diff";

export type KeybindingActionId =
  | "palette.open"
  | "shortcuts.open"
  | "settings.open"
  | "dock.toggle"
  | "terminal.dock"
  | "search.find"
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
  | "diff.stage_line"
  | "diff.unstage_line"
  | "code.goto_definition"
  | "git.stage_file"
  | "git.unstage_file"
  | "git.stage_hunk"
  | "git.unstage_hunk"
  | "git.quick_commit"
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
  | "git.graph_prev";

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
  { id: "search.find", label: "Find in Page / Commit Search", description: "Focus page find or commit search", category: "Navigation", scope: "global", defaultMac: "⌘F", defaultOther: "Ctrl+F", defaultConfig: "CmdOrCtrl+F", allowInInput: true },
  { id: "code.goto_definition", label: "Go to definition", description: "Jump to DevMap symbol definition (F12 / gd)", category: "Navigation", scope: "global", defaultMac: "F12", defaultOther: "F12", defaultConfig: "F12" },

  // Appearance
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
  { id: "view.mavi", label: "Open Mavi", description: "Switch to Mavi view", category: "Views", scope: "global", defaultMac: "⌥⌘4", defaultOther: "Ctrl+Shift+4", defaultConfig: "ViewMod+4", feature: "view:mavi", nativeMenuId: "tab-mavi" },

  // Agents & Triage
  { id: "agent.next", label: "Next agent", description: "Cycle to next agent session", category: "Agents & Triage", scope: "global", defaultMac: "⌘]", defaultOther: "Ctrl+]", defaultConfig: "CmdOrCtrl+]" },
  { id: "agent.prev", label: "Previous agent", description: "Cycle to previous agent session", category: "Agents & Triage", scope: "global", defaultMac: "⌘[", defaultOther: "Ctrl+[", defaultConfig: "CmdOrCtrl+[" },
  // Not ⌘⇧U: on macOS that is the Repository menu's Push (the owner's assignment, 2026-12-07).
  { id: "agent.next_urgent", label: "Next urgent agent", description: "Jump to next agent needing input", category: "Agents & Triage", scope: "global", defaultMac: "⌘⇧J", defaultOther: "Ctrl+Shift+J", defaultConfig: "CmdOrCtrl+Shift+J" },
  { id: "focus.toggle", label: "Toggle Agent Focus", description: "Hide secondary views and focus Work + Mavi + Dock", category: "Agents & Triage", scope: "global", defaultMac: "⌘⇧Z", defaultOther: "Ctrl+Shift+Z", defaultConfig: "CmdOrCtrl+Shift+Z" },
  { id: "mavi.approve", label: "Approve Mavi request", description: "Approve active Mavi permission prompt", category: "Agents & Triage", scope: "global", defaultMac: "⌘Enter", defaultOther: "Ctrl+Enter", defaultConfig: "CmdOrCtrl+Enter" },
  { id: "mavi.deny", label: "Deny Mavi request", description: "Deny active Mavi permission prompt", category: "Agents & Triage", scope: "global", defaultMac: "⌘⌫", defaultOther: "Ctrl+Backspace", defaultConfig: "CmdOrCtrl+Backspace" },
  { id: "mavi.next_waiting", label: "Next waiting Mavi thread", description: "Jump to next Mavi thread awaiting input (]w)", category: "Agents & Triage", scope: "global", defaultMac: "]w", defaultOther: "]w", defaultConfig: "]w" },
  { id: "mavi.prev_waiting", label: "Previous waiting Mavi thread", description: "Jump to previous Mavi thread awaiting input ([w)", category: "Agents & Triage", scope: "global", defaultMac: "[w", defaultOther: "[w", defaultConfig: "[w" },
  { id: "worktree.next_review", label: "Next worktree review", description: "Step to next worktree in review stepper (]l)", category: "Agents & Triage", scope: "global", defaultMac: "]l", defaultOther: "]l", defaultConfig: "]l" },
  { id: "worktree.prev_review", label: "Previous worktree review", description: "Step to previous worktree in review stepper ([l)", category: "Agents & Triage", scope: "global", defaultMac: "[l", defaultOther: "[l", defaultConfig: "[l" },

  // Git workflow actions
  { id: "git.quick_commit", label: "Quick commit", description: "Stage all changes and commit with a message", category: "Git", scope: "global", defaultMac: "⌘⇧Enter", defaultOther: "Ctrl+Shift+Enter", defaultConfig: "CmdOrCtrl+Shift+Enter", nativeMenuId: "quick-commit" },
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

  // Diff & file staging actions
  { id: "diff.next_file", label: "Next diff file", description: "Jump to next file in diff rail (]f)", category: "Diff", scope: "diff", defaultMac: "]f", defaultOther: "]f", defaultConfig: "]f" },
  { id: "diff.prev_file", label: "Previous diff file", description: "Jump to previous file in diff rail ([f)", category: "Diff", scope: "diff", defaultMac: "[f", defaultOther: "[f", defaultConfig: "[f" },
  { id: "diff.stage_line", label: "Stage diff line", description: "Stage selected line or hunk (s)", category: "Diff", scope: "diff", defaultMac: "s", defaultOther: "s", defaultConfig: "s" },
  { id: "diff.unstage_line", label: "Unstage diff line", description: "Unstage selected line or hunk (u)", category: "Diff", scope: "diff", defaultMac: "u", defaultOther: "u", defaultConfig: "u" },
  { id: "git.stage_file", label: "Stage file", description: "Stage the currently selected file", category: "Git", scope: "diff", defaultMac: "⇧S", defaultOther: "Shift+S", defaultConfig: "Shift+S" },
  { id: "git.unstage_file", label: "Unstage file", description: "Unstage the currently selected file", category: "Git", scope: "diff", defaultMac: "⇧U", defaultOther: "Shift+U", defaultConfig: "Shift+U" },
  { id: "git.stage_hunk", label: "Stage hunk", description: "Stage the active diff hunk", category: "Git", scope: "diff", defaultMac: "a", defaultOther: "a", defaultConfig: "a" },
  { id: "git.unstage_hunk", label: "Unstage hunk", description: "Unstage the active diff hunk", category: "Git", scope: "diff", defaultMac: "⇧A", defaultOther: "Shift+A", defaultConfig: "Shift+A" },
  { id: "git.discard_changes", label: "Discard changes", description: "Discard uncommitted changes to the selected file (with confirmation)", category: "Git", scope: "diff", defaultMac: "⇧D", defaultOther: "Shift+D", defaultConfig: "Shift+D" },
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
  if (spec.scope === "global" && !modified && !BARE_FUNCTION_KEY.test(key)) {
    return "needs Cmd, Ctrl or Alt (a bare key would take over typing)";
  }
  if (spec.allowInInput && !meta && !ctrl && !BARE_FUNCTION_KEY.test(key)) {
    return "this shortcut works while typing, so it needs Cmd or Ctrl";
  }
  const onlyPrimary = (meta !== ctrl) && !alt && !shift;
  if (onlyPrimary && RESERVED_PRIMARY_LETTERS.has(key)) {
    return "reserved for quit, close window and text editing";
  }
  // The menu fires as well as the webview, so any action here would push too.
  if ((meta !== ctrl) && shift && !alt && key === "u") {
    return "reserved: Cmd+Shift+U is Push in the macOS menu, Ctrl+Shift+U starts Unicode entry on Linux";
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

export function effectiveChordKeys(
  accepted: Readonly<Record<string, string>>,
  os: HostOS,
  scope: KeyActionScope = "global",
): Map<string, string> {
  // action id -> canonical chord currently bound in `scope`
  const bound = new Map<string, string>();
  for (const spec of KEYBINDING_SPECS) {
    if (spec.scope !== scope) continue;
    const override = accepted[spec.id] ?? (spec.legacyId ? accepted[spec.legacyId] : undefined);
    const parsed = override ? parseChord(override, os) : null;
    const key = parsed ? canonicalChordKey(parsed) : defaultChordKey(spec, os);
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
    const taken = takenByOthers(effectiveChordKeys(accepted, os, spec.scope), spec.id);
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
): ResolvedKeybinding[] {
  const { accepted } = acceptedKeymapOverrides({ ...modBindings, ...overrides }, os);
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
