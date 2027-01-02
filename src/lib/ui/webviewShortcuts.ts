// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { nativeChordOverrides } from "../keyboard/nativeAccelerators";
import { isMacOS, type HostOS } from "../platform";
import { canonicalChordKey, findActionSpec, parseChord } from "../keyboard/keymap";
import { eventToChord, keymapStore } from "../stores/keymapStore";

/**
 * Native shortcut ownership shared by App and RepoTabBar.
 *
 * Under Tauri the native application menu registers accelerators for catalogued
 * actions with `nativeMenuId` (see src-tauri/src/desktop/menu.rs). When both
 * the menu accelerator and a window keydown listener fire, the action would
 * execute twice. `shouldSkipWebviewShortcut` consults `keymapStore` dynamically
 * so webview stand-down tracks user rebinds and unbinds in real time.
 * In plain browser builds no native menu exists, so nothing is skipped.
 *
 * Open, Search Commits and Refresh are macOS-only native accelerators by
 * default: off macOS the menu carries no default accelerator for them, because
 * it would take the key from a focused terminal, and `offMacMenuChord` answers
 * them in the webview. If a user explicitly rebinds one of them, `menuState.ts`
 * syncs the override to `menu.rs` and `shouldSkipWebviewShortcut` stands down
 * for the custom chord under Tauri.
 */

export type ShortcutFamily =
  | "closeActiveTab"
  | "jumpToTab"
  | "cycleTabs"
  | "zoom"
  | "shortcuts"
  | "openRepo";

export interface ShortcutKeyState {
  key: string;
  code: string;
  ctrlKey: boolean;
  altKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}

/** Catalogued native menu items that ship with no default accelerator in menu.rs. */
const NO_DEFAULT_NATIVE_ACTIONS: ReadonlySet<string> = new Set([
  "palette.open",
  "git.stash_save",
  "git.stash_pop",
  "git.quick_commit",
  "git.undo_op",
  "git.redo_op",
  "git.create_branch",
]);

/** Catalogued native menu items whose default accelerator is macOS-only in menu.rs. */
const MACOS_ONLY_NATIVE_ACTIONS: ReadonlySet<string> = new Set([
  "repo.open",
  "search.find",
  "git.refresh",
  "git.push",
]);

const REPO_TAB_ACTION_DIGITS: Readonly<Record<string, number>> = {
  "repo.tab_1": 1,
  "repo.tab_2": 2,
  "repo.tab_3": 3,
  "repo.tab_4": 4,
  "repo.tab_5": 5,
  "repo.tab_6": 6,
  "repo.tab_7": 7,
  "repo.tab_8": 8,
  "repo.tab_9": 9,
};

function hostForMacFlag(macOS: boolean): HostOS {
  return macOS ? "macos" : "linux";
}

function familyForAction(action: string): ShortcutFamily | null {
  if (action === "repo.close_tab") return "closeActiveTab";
  if (action === "repo.next_tab" || action === "repo.prev_tab") return "cycleTabs";
  if (action in REPO_TAB_ACTION_DIGITS) return "jumpToTab";
  if (action === "zoom.in" || action === "zoom.out" || action === "zoom.reset") return "zoom";
  if (action === "shortcuts.open") return "shortcuts";
  if (action === "repo.open_tab") return "openRepo";
  return null;
}

function isActionAtDefault(actionId: string, os: HostOS): boolean {
  return !keymapStore.isActionOverridden(actionId, os);
}

/**
 * Classifies a key event into a `ShortcutFamily` by consulting `keymapStore`
 * (respecting custom overrides and unbinds) with lenient cross-modifier default
 * matching for un-overridden `closeActiveTab` and `openRepo` chords.
 */
export function classifyShortcut(e: ShortcutKeyState, macOS = isMacOS()): ShortcutFamily | null {
  const os = hostForMacFlag(macOS);
  const hit = keymapStore.resolve(e, "global", macOS, os);
  if (hit?.kind === "unbound") return null;
  if (hit?.kind === "action") {
    const family = familyForAction(hit.action);
    if (family) return family;
  }

  // Fallback for digit-row layouts where `event.key` is shifted/non-ASCII while
  // `event.code` is `Digit1..Digit9` and the default repo.tab_* binding is active.
  const command = macOS ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (command && !e.altKey && !e.shiftKey) {
    const digitMatch = /^Digit([1-9])$/.exec(e.code);
    if (digitMatch && isActionAtDefault(`repo.tab_${digitMatch[1]}`, os)) {
      return "jumpToTab";
    }
  }

  // Historical cross-modifier webview aliases for un-overridden defaults
  // (e.g. Ctrl+Shift+W or Ctrl+T on macOS, Cmd+Shift+W on non-macOS).
  const eitherPrimary = e.metaKey || e.ctrlKey;
  if (eitherPrimary && !e.altKey) {
    const lower = e.key.toLowerCase();
    if (e.shiftKey && lower === "w" && isActionAtDefault("repo.close_tab", os)) {
      return "closeActiveTab";
    }
    if (!e.shiftKey && lower === "t" && isActionAtDefault("repo.open_tab", os)) {
      return "openRepo";
    }
    if (!e.shiftKey) {
      if (e.key === "=" && isActionAtDefault("zoom.in", os)) return "zoom";
      if (e.key === "-" && isActionAtDefault("zoom.out", os)) return "zoom";
      if (e.key === "0" && isActionAtDefault("zoom.reset", os)) return "zoom";
      if (e.key === "/" && isActionAtDefault("shortcuts.open", os)) return "shortcuts";
    }
  }
  return null;
}

/**
 * Resolves the 1..9 repository tab digit for a key event from `keymapStore`,
 * supporting both custom rebinds and default `Digit1..Digit9` key positions.
 */
export function resolveRepoTabJumpDigit(e: ShortcutKeyState, macOS = isMacOS()): number | null {
  const os = hostForMacFlag(macOS);
  const hit = keymapStore.resolve(e, "global", macOS, os);
  if (hit?.kind === "action" && hit.action in REPO_TAB_ACTION_DIGITS) {
    return REPO_TAB_ACTION_DIGITS[hit.action];
  }
  if (hit?.kind === "unbound") return null;
  const command = macOS ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (command && !e.altKey && !e.shiftKey) {
    const digitMatch = /^Digit([1-9])$/.exec(e.code);
    if (digitMatch && isActionAtDefault(`repo.tab_${digitMatch[1]}`, os)) {
      return Number(digitMatch[1]);
    }
  }
  return null;
}

/**
 * Resolves tab cycling direction (`1` for next, `-1` for previous) from
 * `keymapStore`, tracking user rebinds of `repo.next_tab` and `repo.prev_tab`.
 */
export function resolveRepoTabCycleDirection(e: ShortcutKeyState, macOS = isMacOS()): 1 | -1 | null {
  const os = hostForMacFlag(macOS);
  const hit = keymapStore.resolve(e, "global", macOS, os);
  if (hit?.kind === "action") {
    if (hit.action === "repo.next_tab") return 1;
    if (hit.action === "repo.prev_tab") return -1;
  }
  return null;
}

const OFF_MAC_DEFAULT_MENU_CHORDS: ReadonlyMap<
  string,
  { menuId: "open" | "focus-filter" | "refresh"; actionId: string }
> = new Map([
  ["o", { menuId: "open", actionId: "repo.open" }],
  ["f", { menuId: "focus-filter", actionId: "search.find" }],
  ["r", { menuId: "refresh", actionId: "git.refresh" }],
]);

function offMacDefaultMenuEntry(e: ShortcutKeyState, macOS: boolean) {
  if (macOS || !e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return undefined;
  const typed = e.key.toLowerCase();
  const letter = typed.length === 1 && typed > "\x7f" ? e.code.replace(/^Key/, "").toLowerCase() : typed;
  return OFF_MAC_DEFAULT_MENU_CHORDS.get(letter);
}

/**
 * The menu item a plain Ctrl+O, Ctrl+F or Ctrl+R stands for by default where the
 * native menu does not bind it (`macos_only_accel` in menu.rs), or null.
 *
 * Whatever the keymap says now: WebView2 acts on these keys itself (Ctrl+R
 * reloads the page), so its default stays suppressed after a rebind or an unbind.
 * Read by letter, or by key position when the layout types no Latin letter there.
 */
export function offMacMenuKey(e: ShortcutKeyState, macOS = isMacOS()): "open" | "focus-filter" | "refresh" | null {
  return offMacDefaultMenuEntry(e, macOS)?.menuId ?? null;
}

/**
 * `offMacMenuKey` while the item still has its default chord. Consults
 * `keymapStore` so rebinding or unbinding `repo.open`, `search.find`, or
 * `git.refresh` retires the old default chord.
 */
export function offMacMenuChord(
  e: ShortcutKeyState,
  macOS = isMacOS(),
): "open" | "focus-filter" | "refresh" | null {
  const entry = offMacDefaultMenuEntry(e, macOS);
  return entry && isActionAtDefault(entry.actionId, "linux") ? entry.menuId : null;
}

/**
 * Runs a shortcut through its native menu item, or directly where there is no
 * native menu. Under Tauri a refusal is final: the item is off, or a prompt is
 * open, and doing the work directly would step around that gate. True when the
 * key is spent.
 */
export function menuItemOrDirect(runMenuItem: () => boolean, nativeMenu: boolean, direct: () => boolean): boolean {
  return runMenuItem() || nativeMenu || direct();
}

/** The chord the native menu holds for a catalogued action now, or null when it holds none. */
function nativeChordForAction(actionId: string, os: HostOS): string | null {
  const spec = findActionSpec(actionId);
  if (!spec) return null;
  const defaultChord = os === "macos" ? spec.defaultMac : spec.defaultOther;
  // Help -> Keyboard Shortcuts keeps its fixed default CmdOrCtrl+/ on the native menu.
  if (actionId === "shortcuts.open") return defaultChord;
  if (!spec.nativeMenuId) return null;
  const override = nativeChordOverrides(keymapStore.getState().keys.global, os).get(spec.nativeMenuId);
  if (override !== undefined) return override;
  if (NO_DEFAULT_NATIVE_ACTIONS.has(actionId)) return null;
  if (MACOS_ONLY_NATIVE_ACTIONS.has(actionId)) {
    // Push's macOS native default is Cmd+Shift+U, not its webview catalog default Cmd+Shift+G.
    return os === "macos" && actionId !== "git.push" ? defaultChord : null;
  }
  return defaultChord;
}

/**
 * True when this key event must NOT be handled by the webview because the
 * native Tauri menu accelerator already performs the action.
 *
 * Tracks live overrides and unbinds in `keymapStore` so custom native bindings
 * stand down in the webview and never double-fire. A menu item holds one chord;
 * any other chord of the same action is the webview's to answer.
 */
export function shouldSkipWebviewShortcut(
  event: ShortcutKeyState,
  tauri: boolean,
  macOS = isMacOS(),
): boolean {
  if (!tauri) return false;
  const os = hostForMacFlag(macOS);
  const hit = keymapStore.resolve(event, "global", macOS, os);
  if (hit?.kind === "unbound") return false;
  if (hit?.kind === "action") {
    const held = parseChord(nativeChordForAction(hit.action, os) ?? "", os);
    const pressed = parseChord(eventToChord(event), os);
    return held !== null && pressed !== null && canonicalChordKey(held) === canonicalChordKey(pressed);
  }

  // Fallback for digit-row layouts where `event.code` is Digit1..9 on default repo.tab_* bindings.
  const nativeModifier = macOS
    ? event.metaKey && !event.ctrlKey
    : event.ctrlKey && !event.metaKey;
  if (nativeModifier && !event.altKey && !event.shiftKey) {
    const digitMatch = /^Digit([1-9])$/.exec(event.code);
    if (digitMatch && isActionAtDefault(`repo.tab_${digitMatch[1]}`, os)) {
      return true;
    }
  }
  return false;
}
