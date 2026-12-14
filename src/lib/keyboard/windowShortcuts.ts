/**
 * Explicit global shortcut tables for the main window vs detached popout windows.
 *
 * Detached windows do not mount main-window overlays (Command Palette, Settings,
 * Shortcuts modal, Fleet, Agents, Sidebar views, or TerminalDock), so only
 * window-local shortcuts belong in the popout table.
 */

export type WindowShortcutSurface = "main" | "popout";

export const POPOUT_WINDOW_SHORTCUTS: ReadonlySet<string> = new Set([
  "zoom.in",
  "zoom.out",
  "zoom.reset",
  "search.find",
]);

export const MAIN_WINDOW_SHORTCUTS: ReadonlySet<string> = new Set([
  ...POPOUT_WINDOW_SHORTCUTS,
  "palette.open",
  "shortcuts.open",
  "settings.open",
  "dock.toggle",
  "zen.toggle",
  "surface.fleet",
  "surface.agents",
  "view.work",
  "view.code",
  "view.history",
  "view.insights",
  "view.mavi",
]);

export function shortcutTableForWindow(surface: WindowShortcutSurface): ReadonlySet<string> {
  return surface === "popout" ? POPOUT_WINDOW_SHORTCUTS : MAIN_WINDOW_SHORTCUTS;
}

export function isShortcutAllowedInWindow(
  shortcutId: string,
  surface: WindowShortcutSurface,
): boolean {
  return shortcutTableForWindow(surface).has(shortcutId);
}
