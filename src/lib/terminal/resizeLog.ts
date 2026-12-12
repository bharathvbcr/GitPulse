/**
 * A bounded, cause-tagged record of every PTY resize the frontend asks for,
 * plus the renderer swaps and WebGL context losses that explain them.
 *
 * Every resize is a SIGWINCH, and a full-screen program answers one by
 * repainting its whole screen, which is what a "flicker" in an agent pane
 * usually is. Seeing the flicker is not enough to fix it: the question is
 * which of the many layout, font, renderer and window paths asked for the
 * resize. This ring answers that, and the palette action "Mark terminal
 * flicker" stamps the moment and copies the last minute of it.
 */

/** Why a fit (and so a PTY resize) happened. `unknown` means a path that has not named itself. */
export type ResizeCause =
  | "reveal"
  | "observer"
  | "font"
  | "dpr"
  | "swap"
  | "drag-settle"
  | "window-resize"
  | "spawn"
  | "zoom"
  | "unzoom"
  | "notice"
  | "unknown";

export const RESIZE_CAUSES: readonly ResizeCause[] = [
  "reveal",
  "observer",
  "font",
  "dpr",
  "swap",
  "drag-settle",
  "window-resize",
  "spawn",
  "zoom",
  "unzoom",
  "notice",
  "unknown",
];

/** Entries kept; the oldest is dropped first and counted. */
export const RESIZE_LOG_CAPACITY = 512;
/** The span a flicker report covers. */
export const FLICKER_REPORT_WINDOW_MS = 60_000;

export interface GridSize {
  cols: number;
  rows: number;
}

export type ResizeLogEntry =
  | {
      kind: "resize";
      at: number;
      sessionId: string;
      cause: ResizeCause;
      from: GridSize | null;
      to: GridSize;
      renderer: string;
    }
  | { kind: "renderer"; at: number; sessionId: string; from: string; to: string; reason: string }
  | { kind: "context-loss"; at: number; sessionId: string; renderer: string }
  | { kind: "flicker"; at: number; note: string };

export interface ResizeLogDeps {
  now?: () => number;
  capacity?: number;
  /** Receives a one-line summary of each resize, renderer change and loss (the app log). */
  sink?: (line: string) => void;
}

export interface ResizeLog {
  resize(entry: {
    sessionId: string;
    cause: ResizeCause;
    from: GridSize | null;
    to: GridSize;
    renderer: string;
  }): void;
  renderer(entry: { sessionId: string; from: string; to: string; reason: string }): void;
  contextLoss(entry: { sessionId: string; renderer: string }): void;
  /** Stamps the moment the owner saw a flicker. Returns the report for the last minute. */
  markFlicker(note?: string): string;
  entries(): readonly ResizeLogEntry[];
  /** Entries dropped to stay within the capacity. */
  dropped(): number;
  report(windowMs?: number): string;
  clear(): void;
}

function size(value: GridSize | null): string {
  return value ? `${value.cols}x${value.rows}` : "-";
}

export function formatEntry(entry: ResizeLogEntry, origin: number | null): string {
  // The app log stamps whole seconds, so a sink line carries its own wall-clock millisecond:
  // the gap between two resizes (width, then height) is read from the difference.
  const t =
    origin === null
      ? `term@${Math.round(entry.at)}`
      : `+${((entry.at - origin) / 1000).toFixed(3)}s`;
  switch (entry.kind) {
    case "resize":
      return `${t} resize ${entry.sessionId} cause=${entry.cause} ${size(entry.from)} -> ${size(entry.to)} renderer=${entry.renderer}`;
    case "renderer":
      return `${t} renderer ${entry.sessionId} ${entry.from} -> ${entry.to} (${entry.reason})`;
    case "context-loss":
      return `${t} context-loss ${entry.sessionId} renderer=${entry.renderer}`;
    case "flicker":
      return `${t} FLICKER${entry.note ? ` ${entry.note}` : ""}`;
  }
}

export function createResizeLog(deps: ResizeLogDeps = {}): ResizeLog {
  const now = deps.now ?? (() => Date.now());
  const capacity = Math.max(1, deps.capacity ?? RESIZE_LOG_CAPACITY);
  let ring: ResizeLogEntry[] = [];
  let dropped = 0;

  function push(entry: ResizeLogEntry) {
    ring.push(entry);
    if (ring.length > capacity) {
      ring.splice(0, ring.length - capacity);
      dropped += 1;
    }
    if (entry.kind !== "flicker") {
      try {
        deps.sink?.(formatEntry(entry, null));
      } catch {
        /* the log never fails its caller */
      }
    }
  }

  function report(windowMs = FLICKER_REPORT_WINDOW_MS): string {
    const end = now();
    const from = end - windowMs;
    const window = ring.filter((entry) => entry.at >= from);
    const lines = window.map((entry) => formatEntry(entry, end));
    const resizes = window.filter((entry) => entry.kind === "resize").length;
    const head =
      `Terminal resize log: ${resizes} resize(s), ${window.length} event(s) in the last ${Math.round(windowMs / 1000)} s (times relative to now)` +
      (dropped > 0
        ? `; ${dropped} older entr${dropped === 1 ? "y" : "ies"} dropped from a ${capacity}-entry ring`
        : "");
    return [head, ...lines].join("\n");
  }

  return {
    resize: (entry) => push({ kind: "resize", at: now(), ...entry }),
    renderer: (entry) => push({ kind: "renderer", at: now(), ...entry }),
    contextLoss: (entry) => push({ kind: "context-loss", at: now(), ...entry }),
    markFlicker(note = "") {
      push({ kind: "flicker", at: now(), note });
      return report();
    },
    entries: () => ring,
    dropped: () => dropped,
    report,
    clear() {
      ring = [];
      dropped = 0;
    },
  };
}

/** The app-wide log. The sink is attached by `attachResizeLogSink` where the app has a backend. */
let sink: ((line: string) => void) | undefined;
export const terminalResizeLog: ResizeLog = createResizeLog({ sink: (line) => sink?.(line) });

export function attachResizeLogSink(next: ((line: string) => void) | undefined): void {
  sink = next;
}
