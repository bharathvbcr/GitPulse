import {
  WaylodeCrypto,
  type TerminalColor,
  type TerminalCursor,
  type TerminalGridSnapshot,
  type TerminalRow,
  type TerminalSpan,
} from "@waylode/crypto";

export const DEFAULT_TERMINAL_ROWS = 24;
export const DEFAULT_TERMINAL_COLS = 80;
/** 33ms (~30 Hz) default snapshot cadence — within the 30–60 Hz target without flooding JS bridge. */
export const DEFAULT_SNAPSHOT_THROTTLE_MS = 33;
export const MAX_SCROLLBACK_WINDOW = 2000;

export const TERMINAL_DEFAULT_BG = "#040e1f";
export const TERMINAL_DEFAULT_FG = "#d9e3fd";
export const TERMINAL_CURSOR_BG = "#8ed5ff";
export const TERMINAL_CURSOR_FG = "#003549";

/**
 * Standard 16-color ANSI palette tuned for the Waylode dark terminal surface (`#040e1f`).
 */
const ANSI_16_PALETTE: readonly string[] = [
  "#0f172a", // 0 black
  "#f87171", // 1 red
  "#4ade80", // 2 green
  "#ffb95f", // 3 yellow / amber
  "#60a5fa", // 4 blue
  "#c084fc", // 5 magenta
  "#8ed5ff", // 6 cyan
  "#d9e3fd", // 7 white
  "#475569", // 8 bright black
  "#fca5a5", // 9 bright red
  "#86efac", // 10 bright green
  "#fcd34d", // 11 bright yellow
  "#93c5fd", // 12 bright blue
  "#d8b4fe", // 13 bright magenta
  "#bae6fd", // 14 bright cyan
  "#f8fafc", // 15 bright white
];

function toHexByte(n: number): string {
  return Math.max(0, Math.min(255, Math.round(n)))
    .toString(16)
    .padStart(2, "0");
}

/**
 * Resolves a Rust `TerminalColor` to a CSS hex color string.
 */
export function resolveTerminalColor(color: TerminalColor, fallbackHex: string): string {
  if (color.kind === "default") {
    return fallbackHex;
  }
  if (color.kind === "rgb") {
    return `#${toHexByte(color.r)}${toHexByte(color.g)}${toHexByte(color.b)}`;
  }
  const idx = color.idx;
  if (idx >= 0 && idx < 16) {
    return ANSI_16_PALETTE[idx] ?? fallbackHex;
  }
  if (idx >= 16 && idx <= 231) {
    const n = idx - 16;
    const r = Math.floor(n / 36);
    const g = Math.floor((n % 36) / 6);
    const b = n % 6;
    const mapLevel = (v: number) => (v === 0 ? 0 : 55 + v * 40);
    return `#${toHexByte(mapLevel(r))}${toHexByte(mapLevel(g))}${toHexByte(mapLevel(b))}`;
  }
  if (idx >= 232 && idx <= 255) {
    const gray = 8 + (idx - 232) * 10;
    return `#${toHexByte(gray)}${toHexByte(gray)}${toHexByte(gray)}`;
  }
  return fallbackHex;
}

function sameTerminalColor(a: TerminalColor, b: TerminalColor): boolean {
  if (a.kind !== b.kind) return false;
  if (a.kind === "default") return true;
  if (a.kind === "idx" && b.kind === "idx") return a.idx === b.idx;
  if (a.kind === "rgb" && b.kind === "rgb") return a.r === b.r && a.g === b.g && a.b === b.b;
  return false;
}

export interface Vt100CombinedSnapshot {
  readonly rows: number;
  readonly cols: number;
  readonly scrollbackLen: number;
  readonly alternateScreen: boolean;
  readonly cursor: TerminalCursor;
  readonly scrollbackRows: readonly TerminalRow[];
  readonly visibleRows: readonly TerminalRow[];
}

export interface Vt100NativeEngine {
  createSession(rows: number, cols: number): Promise<string>;
  feedBytes(handle: string, dataB64: string): Promise<void>;
  resize(handle: string, rows: number, cols: number): Promise<void>;
  snapshotVisibleRows(handle: string): Promise<TerminalGridSnapshot>;
  snapshotScrollback(handle: string, offset: number, limit: number): Promise<readonly TerminalRow[]>;
  closeSession(handle: string): Promise<void>;
}

function decodeBase64ToUtf8(b64: string): string {
  const g = globalThis as unknown as {
    atob?: (s: string) => string;
    Buffer?: { from(s: string, enc: string): { toString(enc: string): string } };
  };
  if (g.Buffer) {
    return g.Buffer.from(b64, "base64").toString("utf8");
  }
  if (g.atob) {
    return g.atob(b64);
  }
  return b64;
}

/**
 * Lightweight pure-TS ANSI/SGR fallback used ONLY when the native UniFFI `vt100_*`
 * module is unavailable (e.g. non-dev-client preview or JS-only unit tests).
 * Production iOS/Android builds execute the Rust `vt100` crate over UniFFI.
 */
class FallbackAnsiEngine implements Vt100NativeEngine {
  private nextHandle = 1;
  private sessions = new Map<
    string,
    {
      rows: number;
      cols: number;
      lines: TerminalSpan[][];
      cursorRow: number;
      cursorCol: number;
      fg: TerminalColor;
      bg: TerminalColor;
      bold: boolean;
      italic: boolean;
      underline: boolean;
      dim: boolean;
      inverse: boolean;
    }
  >();

  async createSession(rows: number, cols: number): Promise<string> {
    const handle = `fallback-${this.nextHandle++}`;
    this.sessions.set(handle, {
      rows: Math.max(1, rows),
      cols: Math.max(1, cols),
      lines: [[]],
      cursorRow: 0,
      cursorCol: 0,
      fg: { kind: "default" },
      bg: { kind: "default" },
      bold: false,
      italic: false,
      underline: false,
      dim: false,
      inverse: false,
    });
    return handle;
  }

  async feedBytes(handle: string, dataB64: string): Promise<void> {
    const s = this.sessions.get(handle);
    if (!s) return;
    const text = decodeBase64ToUtf8(dataB64);
    let i = 0;
    let buf = "";

    const flush = () => {
      if (!buf) return;
      const line = s.lines[s.lines.length - 1]!;
      const last = line[line.length - 1];
      if (
        last &&
        sameTerminalColor(last.fg, s.fg) &&
        sameTerminalColor(last.bg, s.bg) &&
        last.bold === s.bold &&
        last.italic === s.italic &&
        last.underline === s.underline &&
        last.dim === s.dim &&
        last.inverse === s.inverse
      ) {
        line[line.length - 1] = { ...last, text: last.text + buf };
      } else {
        line.push({
          text: buf,
          fg: { ...s.fg },
          bg: { ...s.bg },
          bold: s.bold,
          italic: s.italic,
          underline: s.underline,
          dim: s.dim,
          inverse: s.inverse,
        });
      }
      s.cursorCol += buf.length;
      buf = "";
    };

    while (i < text.length) {
      const ch = text[i]!;
      if (ch === "\x1b" && text[i + 1] === "[") {
        flush();
        let end = i + 2;
        while (end < text.length && !/[A-Za-z]/.test(text[end]!)) {
          end += 1;
        }
        const cmd = text[end] ?? "";
        const params = text.slice(i + 2, end).split(";").map((p) => Number.parseInt(p || "0", 10));
        if (cmd === "m") {
          for (const code of params) {
            if (code === 0) {
              s.fg = { kind: "default" };
              s.bg = { kind: "default" };
              s.bold = false;
              s.italic = false;
              s.underline = false;
              s.dim = false;
              s.inverse = false;
            } else if (code === 1) s.bold = true;
            else if (code === 2) s.dim = true;
            else if (code === 3) s.italic = true;
            else if (code === 4) s.underline = true;
            else if (code === 7) s.inverse = true;
            else if (code >= 30 && code <= 37) s.fg = { kind: "idx", idx: code - 30 };
            else if (code === 39) s.fg = { kind: "default" };
            else if (code >= 40 && code <= 47) s.bg = { kind: "idx", idx: code - 40 };
            else if (code === 49) s.bg = { kind: "default" };
            else if (code >= 90 && code <= 97) s.fg = { kind: "idx", idx: code - 90 + 8 };
          }
        } else if (cmd === "J" && params[0] === 2) {
          s.lines = [[]];
          s.cursorRow = 0;
          s.cursorCol = 0;
        }
        i = end + 1;
        continue;
      }
      if (ch === "\r") {
        flush();
        if (text[i + 1] === "\n") {
          s.lines.push([]);
          s.cursorCol = 0;
          i += 2;
        } else {
          s.lines[s.lines.length - 1] = [];
          s.cursorCol = 0;
          i += 1;
        }
        if (s.lines.length > MAX_SCROLLBACK_WINDOW + s.rows) {
          s.lines.splice(0, s.lines.length - (MAX_SCROLLBACK_WINDOW + s.rows));
        }
        continue;
      }
      if (ch === "\n") {
        flush();
        s.lines.push([]);
        s.cursorCol = 0;
        if (s.lines.length > MAX_SCROLLBACK_WINDOW + s.rows) {
          s.lines.splice(0, s.lines.length - (MAX_SCROLLBACK_WINDOW + s.rows));
        }
        i += 1;
        continue;
      }
      buf += ch;
      i += 1;
    }
    flush();
    s.cursorRow = Math.min(s.rows - 1, Math.max(0, s.lines.length - 1));
  }

  async resize(handle: string, rows: number, cols: number): Promise<void> {
    const s = this.sessions.get(handle);
    if (!s) return;
    s.rows = Math.max(1, rows);
    s.cols = Math.max(1, cols);
  }

  async snapshotVisibleRows(handle: string): Promise<TerminalGridSnapshot> {
    const s = this.sessions.get(handle);
    if (!s) {
      return {
        rows: DEFAULT_TERMINAL_ROWS,
        cols: DEFAULT_TERMINAL_COLS,
        scrollback_len: 0,
        alternate_screen: false,
        cursor: { row: 0, col: 0, visible: true },
        visible_rows: [],
      };
    }
    const scrollbackLen = Math.max(0, s.lines.length - s.rows);
    const visibleSlice = s.lines.slice(scrollbackLen);
    const visibleRows: TerminalRow[] = visibleSlice.map((spans, idx) => ({
      index: idx,
      wrapped: false,
      spans,
    }));
    return {
      rows: s.rows,
      cols: s.cols,
      scrollback_len: scrollbackLen,
      alternate_screen: false,
      cursor: {
        row: Math.max(0, visibleRows.length - 1),
        col: Math.min(s.cols - 1, s.cursorCol),
        visible: true,
      },
      visible_rows: visibleRows,
    };
  }

  async snapshotScrollback(
    handle: string,
    offset: number,
    limit: number,
  ): Promise<readonly TerminalRow[]> {
    const s = this.sessions.get(handle);
    if (!s) return [];
    const scrollbackLen = Math.max(0, s.lines.length - s.rows);
    const start = Math.min(offset, scrollbackLen);
    const end = Math.min(start + limit, scrollbackLen);
    return s.lines.slice(start, end).map((spans, idx) => ({
      index: start + idx,
      wrapped: false,
      spans,
    }));
  }

  async closeSession(handle: string): Promise<void> {
    this.sessions.delete(handle);
  }
}

function createDefaultEngine(): Vt100NativeEngine {
  const fallback = new FallbackAnsiEngine();
  let useFallback = false;

  const isNativeAvailable = () =>
    !useFallback &&
    typeof WaylodeCrypto.vt100CreateSession === "function" &&
    typeof WaylodeCrypto.vt100FeedBytes === "function";

  return {
    async createSession(rows, cols) {
      if (isNativeAvailable()) {
        try {
          return await WaylodeCrypto.vt100CreateSession(rows, cols);
        } catch {
          useFallback = true;
        }
      }
      return fallback.createSession(rows, cols);
    },
    async feedBytes(handle, dataB64) {
      if (isNativeAvailable()) {
        return WaylodeCrypto.vt100FeedBytes(handle, dataB64);
      }
      return fallback.feedBytes(handle, dataB64);
    },
    async resize(handle, rows, cols) {
      if (isNativeAvailable()) {
        return WaylodeCrypto.vt100Resize(handle, rows, cols);
      }
      return fallback.resize(handle, rows, cols);
    },
    async snapshotVisibleRows(handle) {
      if (isNativeAvailable()) {
        return WaylodeCrypto.vt100SnapshotVisibleRows(handle);
      }
      return fallback.snapshotVisibleRows(handle);
    },
    async snapshotScrollback(handle, offset, limit) {
      if (isNativeAvailable()) {
        return WaylodeCrypto.vt100SnapshotScrollback(handle, offset, limit);
      }
      return fallback.snapshotScrollback(handle, offset, limit);
    },
    async closeSession(handle) {
      if (isNativeAvailable()) {
        return WaylodeCrypto.vt100CloseSession(handle);
      }
      return fallback.closeSession(handle);
    },
  };
}

export interface Vt100SessionControllerOptions {
  readonly rows?: number;
  readonly cols?: number;
  readonly throttleMs?: number;
  readonly engine?: Vt100NativeEngine;
  readonly now?: () => number;
  readonly scheduleTimer?: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  readonly clearTimer?: (id: ReturnType<typeof setTimeout>) => void;
}

/**
 * Throttled (30–60 Hz) controller wrapping a Rust UniFFI VT100 session handle.
 *
 * - Buffers any PTY chunks arriving before the async handle is initialized so zero initial
 *   replay bytes are dropped.
 * - Coalesces bursts of `feedBase64` calls and pulls snapshots at most once per `throttleMs`
 *   (default 33ms / ~30 Hz).
 */
export class Vt100SessionController {
  private readonly engine: Vt100NativeEngine;
  private readonly throttleMs: number;
  private readonly now: () => number;
  private readonly scheduleTimer: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  private readonly clearTimer: (id: ReturnType<typeof setTimeout>) => void;

  private handle: string | null = null;
  private disposed = false;
  private rows: number;
  private cols: number;
  private pendingPreInitChunks: string[] = [];
  private listeners = new Set<(snapshot: Vt100CombinedSnapshot) => void>();
  private snapshot: Vt100CombinedSnapshot;

  private flushTimer: ReturnType<typeof setTimeout> | null = null;
  private dirty = false;
  private lastFlushAtMs = 0;
  private feedChain: Promise<void> = Promise.resolve();

  constructor(options: Vt100SessionControllerOptions = {}) {
    this.engine = options.engine ?? createDefaultEngine();
    this.rows = Math.max(1, Math.floor(options.rows ?? DEFAULT_TERMINAL_ROWS));
    this.cols = Math.max(1, Math.floor(options.cols ?? DEFAULT_TERMINAL_COLS));
    this.throttleMs = Math.max(16, Math.floor(options.throttleMs ?? DEFAULT_SNAPSHOT_THROTTLE_MS));
    this.now = options.now ?? (() => Date.now());
    this.scheduleTimer = options.scheduleTimer ?? ((fn, ms) => setTimeout(fn, ms));
    this.clearTimer = options.clearTimer ?? ((id) => clearTimeout(id));
    this.snapshot = {
      rows: this.rows,
      cols: this.cols,
      scrollbackLen: 0,
      alternateScreen: false,
      cursor: { row: 0, col: 0, visible: true },
      scrollbackRows: [],
      visibleRows: [],
    };
  }

  getSnapshot(): Vt100CombinedSnapshot {
    return this.snapshot;
  }

  subscribe(listener: (snapshot: Vt100CombinedSnapshot) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  async start(): Promise<void> {
    if (this.disposed || this.handle !== null) return;
    const handle = await this.engine.createSession(this.rows, this.cols);
    if (this.disposed) {
      await this.engine.closeSession(handle);
      return;
    }
    this.handle = handle;
    if (this.pendingPreInitChunks.length > 0) {
      const queued = this.pendingPreInitChunks;
      this.pendingPreInitChunks = [];
      for (const chunk of queued) {
        this.enqueueFeed(chunk);
      }
    } else {
      await this.flushSnapshotNow();
    }
  }

  feedBase64(dataB64: string): void {
    if (this.disposed || !dataB64) return;
    if (this.handle === null) {
      this.pendingPreInitChunks.push(dataB64);
      return;
    }
    this.enqueueFeed(dataB64);
  }

  async resize(rows: number, cols: number): Promise<void> {
    if (this.disposed) return;
    const nextRows = Math.max(1, Math.floor(rows));
    const nextCols = Math.max(1, Math.floor(cols));
    if (nextRows === this.rows && nextCols === this.cols) return;
    this.rows = nextRows;
    this.cols = nextCols;
    if (this.handle === null) return;
    const handle = this.handle;
    this.feedChain = this.feedChain.then(async () => {
      if (this.disposed) return;
      await this.engine.resize(handle, nextRows, nextCols);
      this.dirty = true;
      this.scheduleSnapshotFlush();
    });
    await this.feedChain;
  }

  async flushNow(): Promise<Vt100CombinedSnapshot> {
    await this.feedChain;
    await this.flushSnapshotNow();
    return this.snapshot;
  }

  async dispose(): Promise<void> {
    this.disposed = true;
    if (this.flushTimer !== null) {
      this.clearTimer(this.flushTimer);
      this.flushTimer = null;
    }
    this.listeners.clear();
    this.pendingPreInitChunks = [];
    const handle = this.handle;
    this.handle = null;
    if (handle !== null) {
      await this.engine.closeSession(handle);
    }
  }

  private enqueueFeed(dataB64: string): void {
    const handle = this.handle;
    if (handle === null) return;
    this.feedChain = this.feedChain.then(async () => {
      if (this.disposed || this.handle !== handle) return;
      await this.engine.feedBytes(handle, dataB64);
      this.dirty = true;
      this.scheduleSnapshotFlush();
    });
  }

  private scheduleSnapshotFlush(): void {
    if (this.disposed || this.flushTimer !== null) return;
    const elapsed = this.now() - this.lastFlushAtMs;
    const delay = elapsed >= this.throttleMs ? 0 : this.throttleMs - elapsed;
    this.flushTimer = this.scheduleTimer(() => {
      this.flushTimer = null;
      void this.flushSnapshotNow();
    }, delay);
  }

  private async flushSnapshotNow(): Promise<void> {
    if (this.disposed || this.handle === null) return;
    const handle = this.handle;
    this.dirty = false;
    this.lastFlushAtMs = this.now();

    const visibleSnap = await this.engine.snapshotVisibleRows(handle);
    if (this.disposed || this.handle !== handle) return;

    const scrollbackRows =
      visibleSnap.scrollback_len > 0
        ? await this.engine.snapshotScrollback(
            handle,
            Math.max(0, visibleSnap.scrollback_len - MAX_SCROLLBACK_WINDOW),
            MAX_SCROLLBACK_WINDOW,
          )
        : [];
    if (this.disposed || this.handle !== handle) return;

    this.snapshot = {
      rows: visibleSnap.rows,
      cols: visibleSnap.cols,
      scrollbackLen: visibleSnap.scrollback_len,
      alternateScreen: visibleSnap.alternate_screen,
      cursor: visibleSnap.cursor,
      scrollbackRows,
      visibleRows: visibleSnap.visible_rows,
    };

    for (const listener of this.listeners) {
      listener(this.snapshot);
    }

    if (this.dirty) {
      this.scheduleSnapshotFlush();
    }
  }
}
