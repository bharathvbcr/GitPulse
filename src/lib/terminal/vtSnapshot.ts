/**
 * Structured `waylode-vt` screen snapshot types and xterm.js hydration adapter.
 *
 * Mirrors `waylode_vt::VtSnapshot` (Rust). When `cmd_terminal_attach` returns a
 * structured snapshot captured atomically at `VtCore::applied()`, this module
 * hydrates xterm.js before the live output stream (`output.bind(...)`) flushes
 * any subsequent bytes.
 */

export const SNAPSHOT_FLAG_BOLD = 1 << 0;
export const SNAPSHOT_FLAG_DIM = 1 << 1;
export const SNAPSHOT_FLAG_ITALIC = 1 << 2;
export const SNAPSHOT_FLAG_UNDERLINE = 1 << 3;
export const SNAPSHOT_FLAG_DOUBLE_UNDERLINE = 1 << 4;
export const SNAPSHOT_FLAG_UNDERCURL = 1 << 5;
export const SNAPSHOT_FLAG_DOTTED_UNDERLINE = 1 << 6;
export const SNAPSHOT_FLAG_DASHED_UNDERLINE = 1 << 7;
export const SNAPSHOT_FLAG_INVERSE = 1 << 8;
export const SNAPSHOT_FLAG_HIDDEN = 1 << 9;
export const SNAPSHOT_FLAG_STRIKEOUT = 1 << 10;

export type SnapshotColor =
  | { k: "default" }
  | { k: "named"; idx: number }
  | { k: "indexed"; idx: number }
  | { k: "rgb"; r: number; g: number; b: number };

export interface SnapshotRun {
  text: string;
  fg?: SnapshotColor;
  bg?: SnapshotColor;
  ul?: SnapshotColor | null;
  flags?: number;
  link?: string | null;
}

export interface SnapshotRow {
  wrapped?: boolean;
  runs?: SnapshotRun[];
}

export type SnapshotCursorShape = "block" | "underline" | "beam" | "hollow_block" | "hidden";

export interface SnapshotCursor {
  row: number;
  col: number;
  visible: boolean;
  shape?: SnapshotCursorShape;
  blinking?: boolean;
}

export interface SnapshotModes {
  alt_screen?: boolean;
  app_cursor?: boolean;
  app_keypad?: boolean;
  bracketed_paste?: boolean;
  mouse_click?: boolean;
  mouse_drag?: boolean;
  mouse_motion?: boolean;
  sgr_mouse?: boolean;
  utf8_mouse?: boolean;
  focus_in_out?: boolean;
  line_wrap?: boolean;
  insert?: boolean;
  origin?: boolean;
  alternate_scroll?: boolean;
  kitty_keyboard?: number;
}

export interface PaletteOverride {
  index: number;
  r: number;
  g: number;
  b: number;
}

export interface VtSnapshot {
  applied_offset: number;
  rows: number;
  cols: number;
  scrollback_len: number;
  lines: SnapshotRow[];
  cursor: SnapshotCursor;
  modes: SnapshotModes;
  palette?: PaletteOverride[];
  title?: string | null;
}

export interface HydratableTerminal {
  reset(): void;
  write(data: string | Uint8Array): void;
}

function hex2(n: number): string {
  return Math.max(0, Math.min(255, n | 0))
    .toString(16)
    .padStart(2, "0");
}

function sanitizeOscText(value: string): string {
  return value.replace(/[\x00-\x1f\x7f]/g, "");
}

function pushColorSgr(params: string[], color: SnapshotColor | undefined | null, kind: "fg" | "bg" | "ul"): void {
  if (!color || color.k === "default") return;
  if (kind === "fg") {
    if (color.k === "named") {
      params.push(color.idx < 8 ? String(30 + color.idx) : String(90 + (color.idx - 8)));
    } else if (color.k === "indexed") {
      params.push(`38;5;${color.idx}`);
    } else if (color.k === "rgb") {
      params.push(`38;2;${color.r};${color.g};${color.b}`);
    }
  } else if (kind === "bg") {
    if (color.k === "named") {
      params.push(color.idx < 8 ? String(40 + color.idx) : String(100 + (color.idx - 8)));
    } else if (color.k === "indexed") {
      params.push(`48;5;${color.idx}`);
    } else if (color.k === "rgb") {
      params.push(`48;2;${color.r};${color.g};${color.b}`);
    }
  } else {
    if (color.k === "named" || color.k === "indexed") {
      params.push(`58:5:${color.idx}`);
    } else if (color.k === "rgb") {
      params.push(`58:2::${color.r}:${color.g}:${color.b}`);
    }
  }
}

function formatRunSgr(run: SnapshotRun): string {
  const flags = run.flags ?? 0;
  const params: string[] = [];
  if (flags & SNAPSHOT_FLAG_BOLD) params.push("1");
  if (flags & SNAPSHOT_FLAG_DIM) params.push("2");
  if (flags & SNAPSHOT_FLAG_ITALIC) params.push("3");
  if (flags & SNAPSHOT_FLAG_UNDERLINE) params.push("4");
  else if (flags & SNAPSHOT_FLAG_DOUBLE_UNDERLINE) params.push("4:2");
  else if (flags & SNAPSHOT_FLAG_UNDERCURL) params.push("4:3");
  else if (flags & SNAPSHOT_FLAG_DOTTED_UNDERLINE) params.push("4:4");
  else if (flags & SNAPSHOT_FLAG_DASHED_UNDERLINE) params.push("4:5");
  if (flags & SNAPSHOT_FLAG_INVERSE) params.push("7");
  if (flags & SNAPSHOT_FLAG_HIDDEN) params.push("8");
  if (flags & SNAPSHOT_FLAG_STRIKEOUT) params.push("9");
  pushColorSgr(params, run.fg, "fg");
  pushColorSgr(params, run.bg, "bg");
  pushColorSgr(params, run.ul, "ul");
  if (params.length === 0) return "";
  return `\x1b[${params.join(";")}m`;
}

/**
 * Serializes a structured `VtSnapshot` into a deterministic ANSI/OSC byte
 * sequence that reproduces scrollback, visible cells, SGR attributes, OSC 8
 * hyperlinks, palette overrides, title, active modes, and cursor state in
 * xterm.js without re-parsing raw PTY history.
 */
export function serializeSnapshotToAnsi(snapshot: VtSnapshot): string {
  const out: string[] = [];

  // Hide cursor during hydration to avoid flicker.
  out.push("\x1b[?25l");

  // Palette overrides (OSC 4 / 10 / 11 / 12).
  if (snapshot.palette && snapshot.palette.length > 0) {
    for (const p of snapshot.palette) {
      const spec = `rgb:${hex2(p.r)}/${hex2(p.g)}/${hex2(p.b)}`;
      if (p.index < 256) {
        out.push(`\x1b]4;${p.index};${spec}\x1b\\`);
      } else if (p.index === 256) {
        out.push(`\x1b]10;${spec}\x1b\\`);
      } else if (p.index === 257) {
        out.push(`\x1b]11;${spec}\x1b\\`);
      } else if (p.index === 258) {
        out.push(`\x1b]12;${spec}\x1b\\`);
      }
    }
  }

  // Window title (OSC 0).
  if (snapshot.title != null) {
    out.push(`\x1b]0;${sanitizeOscText(snapshot.title)}\x1b\\`);
  }

  // Enter alternate screen before painting if active.
  if (snapshot.modes?.alt_screen) {
    out.push("\x1b[?1049h\x1b[H");
  }

  // Paint scrollback + visible rows.
  const lines = snapshot.lines ?? [];
  for (let i = 0; i < lines.length; i++) {
    const row = lines[i];
    const runs = row.runs ?? [];
    for (let j = 0; j < runs.length; j++) {
      const run = runs[j];
      const sgr = formatRunSgr(run);
      const hasLink = !!run.link;
      if (hasLink) {
        out.push(`\x1b]8;;${sanitizeOscText(run.link!)}\x1b\\`);
      }
      if (sgr) out.push(sgr);
      out.push(run.text);
      if (sgr) out.push("\x1b[0m");
      if (hasLink) out.push("\x1b]8;;\x1b\\");
    }
    if (i < lines.length - 1 && !row.wrapped) {
      out.push("\r\n");
    }
  }

  // Restore active terminal modes.
  const m = snapshot.modes ?? {};
  if (m.app_cursor) out.push("\x1b[?1h");
  if (m.app_keypad) out.push("\x1b=");
  if (m.bracketed_paste) out.push("\x1b[?2004h");
  if (m.mouse_click) out.push("\x1b[?1000h");
  if (m.mouse_drag) out.push("\x1b[?1002h");
  if (m.mouse_motion) out.push("\x1b[?1003h");
  if (m.sgr_mouse) out.push("\x1b[?1006h");
  if (m.utf8_mouse) out.push("\x1b[?1005h");
  if (m.focus_in_out) out.push("\x1b[?1004h");
  if (m.line_wrap === false) out.push("\x1b[?7l");
  if (m.insert) out.push("\x1b[4h");
  if (m.origin) out.push("\x1b[?6h");
  if (m.alternate_scroll) out.push("\x1b[?1007h");
  if (m.kitty_keyboard && m.kitty_keyboard > 0) {
    out.push(`\x1b[>${m.kitty_keyboard}u`);
  }

  // Restore cursor position, shape, and visibility.
  const cur = snapshot.cursor;
  if (cur) {
    const row1 = Math.max(1, (cur.row | 0) + 1);
    const col1 = Math.max(1, (cur.col | 0) + 1);
    out.push(`\x1b[${row1};${col1}H`);
    const blink = !!cur.blinking;
    switch (cur.shape) {
      case "underline":
        out.push(blink ? "\x1b[3 q" : "\x1b[4 q");
        break;
      case "beam":
        out.push(blink ? "\x1b[5 q" : "\x1b[6 q");
        break;
      case "block":
      case "hollow_block":
        out.push(blink ? "\x1b[1 q" : "\x1b[2 q");
        break;
      default:
        break;
    }
    if (cur.visible && cur.shape !== "hidden") {
      out.push("\x1b[?25h");
    } else {
      out.push("\x1b[?25l");
    }
  }

  return out.join("");
}

/**
 * Hydrates an xterm.js terminal instance from a structured `VtSnapshot`.
 *
 * Must be called BEFORE `output.bind(spawned.id)` so the snapshot write is
 * queued strictly ahead of any live PTY delta chunks buffered in `ptyBus`.
 */
export function hydrateTerminalFromSnapshot(
  term: HydratableTerminal | null | undefined,
  snapshot: VtSnapshot | null | undefined,
): boolean {
  if (!term || !snapshot) return false;
  term.reset();
  const payload = serializeSnapshotToAnsi(snapshot);
  if (payload.length > 0) {
    term.write(payload);
  }
  return true;
}
