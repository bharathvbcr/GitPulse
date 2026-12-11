/**
 * Pure filtering and bracketed-paste adaptation for split-pane broadcast input.
 *
 * Kept free of DOM and Tauri dependencies so broadcast safety invariants can
 * be unit tested directly.
 */
import { FRAME_PROBE_OSC } from "../diagnostics/frameProbe";
import { PASTE_END, PASTE_START, stripPasteMarkers } from "./pasteGuard";
import { TERMINAL_REPLY } from "./sessionActivity";

/**
 * Automated terminal replies that belong strictly to the originating PTY and
 * must never fan out into sibling panes:
 * - xterm replies (`TERMINAL_REPLY`: focus in/out, CPR, DA, DECRPM, OSC, SGR/X10 mouse)
 * - 7-bit DCS replies (DECRQSS, XTGETTCAP, XTVERSION, etc.: `ESC P ... ESC \`)
 * - Frame probe OSC replies (`ESC ] 7700 ; ... BEL/ST`)
 */
const BROADCAST_AUTOMATED_REPLY = new RegExp(
  [
    TERMINAL_REPLY.source,
    "\\x1bP[^\\x1b]*\\x1b\\\\",
    `\\x1b\\]${FRAME_PROBE_OSC};[^\\x07\\x1b]*(?:\\x07|\\x1b\\\\)`,
  ].join("|"),
  "g",
);

/**
 * Strips automated terminal replies from an `onData` chunk before broadcasting
 * to sibling panes. Returns an empty string when no user payload remains.
 *
 * Normal user navigation keys, Ctrl sequences, Alt keys, interactive TUI
 * keystrokes, and bracketed-paste markers are preserved intact.
 */
export function filterBroadcastInput(data: string): string {
  if (!data) return "";
  return data.replace(BROADCAST_AUTOMATED_REPLY, "");
}

/**
 * Adapts bracketed-paste markers (`PASTE_START` / `PASTE_END`) to match the
 * target terminal's `bracketedPasteMode` state before writing to its PTY.
 *
 * - When the target has bracketed paste disabled, any paste markers are
 *   stripped so raw `ESC[200~` / `ESC[201~` sequences never leak into the shell.
 * - When the target has bracketed paste enabled, existing paste markers are
 *   preserved, and unwrapped paste payloads (`isPaste === true`) are wrapped.
 *   Regular typed input (`isPaste === false` with no markers) passes through
 *   unchanged.
 */
export function adaptBroadcastPaste(
  data: string,
  targetBracketedPasteMode: boolean,
  isPaste = false,
): string {
  if (!data) return "";
  if (!targetBracketedPasteMode) {
    return stripPasteMarkers(data);
  }
  if (data.includes(PASTE_START) || data.includes(PASTE_END)) {
    return data;
  }
  if (isPaste) {
    return `${PASTE_START}${data}${PASTE_END}`;
  }
  return data;
}
