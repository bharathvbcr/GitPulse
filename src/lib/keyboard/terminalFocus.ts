import type { HostOS } from "../platform";
import { eventMatchesBinding, resolveKeymap } from "./keymap";

/**
 * Which keystrokes belong to the shell rather than to the app.
 *
 * A terminal is a program that reads Control chords: Ctrl+K kills to the end
 * of the line in every readline and zle, Ctrl+R searches history, Ctrl+U
 * kills the line. An app-wide listener that claims one of them in the capture
 * phase takes it from the shell for as long as the app runs — the palette's
 * Ctrl+K did exactly that once it had been opened once.
 *
 * Command (macOS) chords stay the app's; a shell never sees them anyway.
 */

/** Duck-typed: `instanceof Node` throws where tests run without a DOM. */
function closestOf(target: unknown): ((selector: string) => unknown) | null {
  if (!target || typeof target !== "object") return null;
  const closest = (target as { closest?: unknown }).closest;
  return typeof closest === "function" ? (closest as (selector: string) => unknown).bind(target) : null;
}

/** The event is aimed at a live terminal's input (xterm's helper textarea or the grid). */
export function isTerminalKeyTarget(target: unknown): boolean {
  const closest = closestOf(target);
  if (!closest) return false;
  return closest("[data-terminal-session] .xterm") !== null;
}

/** A plain Control chord typed into a terminal: the shell's, not the app's. */
export function shellOwnsKey(event: {
  target?: unknown;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey?: boolean;
}): boolean {
  return event.ctrlKey && !event.metaKey && isTerminalKeyTarget(event.target);
}

const INTERACTIVE_CONTROL_SELECTOR =
  'button, input, textarea, select, a[href], [contenteditable="true"], [contenteditable=""], [role="button"], [role="textbox"], [role="combobox"], [role="searchbox"], [role="menuitem"], [role="tab"], [tabindex]:not([tabindex="-1"])';

function isEditableElement(target: unknown): boolean {
  if (!target || typeof target !== "object") return false;
  const element = target as { tagName?: unknown; isContentEditable?: unknown };
  const tag = typeof element.tagName === "string" ? element.tagName.toUpperCase() : "";
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || element.isContentEditable === true;
}

function isInteractiveControl(target: unknown): boolean {
  if (!target || typeof target !== "object") return false;
  if (isEditableElement(target)) return true;
  const element = target as { tagName?: unknown; hasAttribute?: unknown };
  const tag = typeof element.tagName === "string" ? element.tagName.toUpperCase() : "";
  if (tag === "BUTTON") return true;
  if (tag === "A" && (typeof element.hasAttribute === "function" ? (element.hasAttribute as (name: string) => boolean)("href") : "href" in element)) {
    return true;
  }
  const closest = closestOf(target);
  return closest !== null && closest(INTERACTIVE_CONTROL_SELECTOR) !== null;
}

function containsNode(host: unknown, node: unknown): boolean {
  const contains = host && typeof host === "object" ? (host as { contains?: unknown }).contains : undefined;
  return typeof contains === "function" && (contains as (child: unknown) => boolean).call(host, node);
}

/**
 * Focus is in a text field outside `host`: a rename box, a search field.
 * Pulling it into a terminal there would split the word being typed.
 */
export function isEditingElsewhere(active: unknown, host: unknown): boolean {
  if (!isEditableElement(active)) return false;
  return !containsNode(host, active);
}

/**
 * Whether `TerminalSession.reveal()` should leave focus where it is rather
 * than forcing it onto `findInput` or `term`.
 *
 * Preserves focus when `active` is already an interactive control inside the
 * session root (such as `AgentComposer`, find controls, or this pane's own
 * xterm input) or an external editable field outside `.xterm`. Another pane's
 * `.xterm` helper textarea is excluded from the external-editor check so
 * switching between terminal panes still moves focus.
 */
export function shouldPreserveFocusOnReveal(active: unknown, sessionRoot: unknown): boolean {
  if (!active || typeof active !== "object") return false;
  if (containsNode(sessionRoot, active)) {
    return isInteractiveControl(active);
  }
  if (isTerminalKeyTarget(active)) return false;
  return isEditingElsewhere(active, sessionRoot);
}

/**
 * Whether a split-pane `pointerdown` target is an interactive control or the
 * terminal canvas itself, whose own focus target should survive the next-tick
 * `reveal()` triggered by pane activation.
 */
export function shouldPreserveFocusOnPanePointerDown(target: unknown): boolean {
  return isInteractiveControl(target) || isTerminalKeyTarget(target);
}

export type TerminalFocusEscapeAction = "toggle-tab-focus" | "exit-focus" | "passthrough-tab" | null;

export interface TerminalFocusEscapeEvent {
  type?: string;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  key: string;
  code: string;
  isComposing?: boolean;
}

/**
 * Shared terminal focus-escape resolver used inside xterm.js
 * `attachCustomKeyEventHandler`.
 *
 * - Default mode (`tabMovesFocus === false`): forwards unmodified `Tab`,
 *   `Shift+Tab`, `Escape`, and `Ctrl+C` straight to the PTY.
 * - `terminal.toggleTabFocus` (`Ctrl+M` by default, rebindable): toggles
 *   Tab-moves-focus mode.
 * - `terminal.exitFocus` (`Shift+Escape` by default, rebindable): exits
 *   terminal focus to the dock tab strip without closing the dock.
 * - When `tabMovesFocus === true`, `Tab` and `Shift+Tab` return
 *   `"passthrough-tab"` so xterm ignores them without `preventDefault()` and
 *   browser focus navigation exits the terminal naturally (WCAG G21).
 */
export function resolveTerminalFocusEscapeAction(
  event: TerminalFocusEscapeEvent,
  options: {
    tabMovesFocus: boolean;
    os: HostOS;
    keymapOverrides?: Readonly<Record<string, string>>;
  },
): TerminalFocusEscapeAction {
  if (event.type && event.type !== "keydown") return null;
  if (event.isComposing) return null;

  const resolved = resolveKeymap(options.keymapOverrides ?? {}, options.os);
  const toggleBinding = resolved.find((b) => b.id === "terminal.toggleTabFocus");
  if (toggleBinding && eventMatchesBinding(event, toggleBinding, options.os)) {
    return "toggle-tab-focus";
  }

  const exitBinding = resolved.find((b) => b.id === "terminal.exitFocus");
  if (exitBinding && eventMatchesBinding(event, exitBinding, options.os)) {
    return "exit-focus";
  }

  if (
    options.tabMovesFocus &&
    event.key === "Tab" &&
    !event.ctrlKey &&
    !event.metaKey &&
    !event.altKey
  ) {
    return "passthrough-tab";
  }

  return null;
}

export interface TerminalFocusShortcutLabels {
  readonly exitFocus: string;
  readonly toggleTabFocus: string;
  readonly toggleDock: string;
}

/** Returns user-visible shortcut labels for terminal focus escape hints and aria-describedby. */
export function terminalFocusShortcuts(
  os: HostOS,
  keymapOverrides: Readonly<Record<string, string>> = {},
): TerminalFocusShortcutLabels {
  const resolved = resolveKeymap(keymapOverrides, os);
  const byId = new Map(resolved.map((b) => [b.id, b.chord]));
  return {
    exitFocus: byId.get("terminal.exitFocus") ?? (os === "macos" ? "⇧Esc" : "Shift+Escape"),
    toggleTabFocus: byId.get("terminal.toggleTabFocus") ?? (os === "macos" ? "⌃M" : "Ctrl+M"),
    toggleDock: byId.get("dock.toggle") ?? (os === "macos" ? "⌃`" : "Ctrl+`"),
  };
}

