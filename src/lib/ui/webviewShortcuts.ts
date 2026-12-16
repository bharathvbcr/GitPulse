import { isMacOS } from "../platform";

/**
 * Native shortcut ownership shared by App and RepoTabBar.
 *
 * Under Tauri the native application menu registers accelerators for a
 * subset of these (see src-tauri/src/desktop/menu.rs):
 *   - Cmd/Ctrl+Shift+W  → close active tab   (CLOSE_REPO_TAB_ACCEL)
 *   - Ctrl+Tab          → next tab           (NEXT_REPO_TAB_ACCEL)
 *   - Ctrl+Shift+Tab    → previous tab       (PREV_REPO_TAB_ACCEL)
 *   - Cmd/Ctrl+1–9      → repository tab N   (REPO_TAB_BINDINGS; 9 is the last)
 * When both the menu accelerator and the window keydown listener fire, every
 * action happens twice (the historical double-close bug). `shouldSkipWebviewShortcut`
 * reports when JS must stand down because the native layer owns the chord.
 * In plain browser builds no native menu exists, so nothing is skipped.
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

/** Families whose accelerators are also registered on the native Tauri menu. */
const NATIVE_OWNED_FAMILIES: ReadonlySet<ShortcutFamily> = new Set([
  "closeActiveTab",
  "jumpToTab",
  "cycleTabs",
  "zoom",
  "shortcuts",
]);

export function classifyShortcut(e: ShortcutKeyState, macOS = isMacOS()): ShortcutFamily | null {
  const meta = e.metaKey || e.ctrlKey;
  // Only the exact native accelerators stand down. Shift+= remains a
  // webview alias for zoom in, and plain '?' still opens the shortcuts sheet.
  if (meta && !e.altKey && !e.shiftKey) {
    if (e.key === "=" || e.key === "-" || e.key === "0") return "zoom";
    if (e.key === "/") return "shortcuts";
  }
  if (meta && e.shiftKey && e.key.toLowerCase() === "w") {
    return "closeActiveTab";
  }
  // Repository tab N. The host's own command modifier only, with no alias:
  // Control+digit on macOS belongs to the terminal, and the view chords
  // (⌥⌘ digit on macOS, Ctrl+Shift+digit elsewhere) carry another modifier.
  // Matched on `code` so a layout where the digit row needs Shift still works.
  const command = macOS ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  if (command && !e.altKey && !e.shiftKey && /^Digit([1-9])$/.test(e.code)) {
    return "jumpToTab";
  }
  if (e.key === "Tab" && e.ctrlKey && !e.metaKey && !e.altKey) {
    return "cycleTabs";
  }
  if (meta && !e.shiftKey && e.key.toLowerCase() === "t") {
    return "openRepo";
  }
  return null;
}

/**
 * Native menu item ids that always carry a built-in accelerator in
 * `src-tauri/src/desktop/menu.rs`, even when the user has no preset or override.
 * Under Tauri the native menu handles these chords, so the webview stands down
 * to prevent duplicate firing.
 */
export const NATIVE_DEFAULT_ACCEL_MENU_IDS: ReadonlySet<string> = new Set([
  "tab-work",
  "tab-code",
  "tab-history",
  "tab-insights",
  "tab-mavi",
  "refresh",
  "fetch",
  "pull",
  "push",
]);

/**
 * True when a resolved keymap binding must NOT be executed by the webview
 * keydown listener because the native Tauri menu accelerator owns its chord.
 *
 * - In plain browser builds (`tauri === false`), no native menu exists so the
 *   webview always handles the binding.
 * - Under Tauri, items with a built-in native accelerator (`refresh`, `fetch`,
 *   `pull`, `push`, `tab-*`) are always owned by the native menu, and any other
 *   `nativeMenuId` item becomes native-owned once synced by an active preset or
 *   user override.
 */
export function shouldSkipNativeKeymapBinding(
  binding: { readonly nativeMenuId?: string; readonly overridden: boolean; readonly fromPreset: boolean },
  tauri: boolean,
): boolean {
  if (!tauri || !binding.nativeMenuId) return false;
  return (
    NATIVE_DEFAULT_ACCEL_MENU_IDS.has(binding.nativeMenuId) ||
    binding.overridden ||
    binding.fromPreset
  );
}

/**
 * True when this key event must NOT be handled by the webview because the
 * native Tauri menu accelerator already performs the action.
 */
export function shouldSkipWebviewShortcut(
  event: ShortcutKeyState,
  tauri: boolean,
  macOS = isMacOS(),
): boolean {
  if (!tauri) return false;
  const family = classifyShortcut(event, macOS);
  if (family === null || !NATIVE_OWNED_FAMILIES.has(family)) return false;
  // Ctrl+Tab is Control everywhere. CmdOrCtrl resolves to Command on macOS
  // and Control elsewhere; the other modifier remains a webview alias.
  if (family === "cycleTabs") return true;
  const nativeModifier = macOS
    ? event.metaKey && !event.ctrlKey
    : event.ctrlKey && !event.metaKey;
  return nativeModifier && !event.altKey;
}
