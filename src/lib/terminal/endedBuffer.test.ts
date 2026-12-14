import { createRequire } from "node:module";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ENDED_TAIL_CHARS,
  MAX_ENDED_TAILS,
  clipEndedTail,
  endedTail,
  endedTailCount,
  forgetEndedTail,
  releaseEndedScrollback,
  rememberEndedTail,
  resetEndedTails,
  restoreEndedScrollback,
  shouldReleaseEndedBuffer,
} from "./endedBuffer";
import { createScrollbackSnapshots } from "./scrollbackSnapshot";

const require = createRequire(import.meta.url);
interface TestTerminal {
  options: { scrollback?: number };
  rows: number;
  buffer: {
    active: {
      length: number;
      getLine(i: number): { isWrapped: boolean; translateToString(trimRight?: boolean): string } | undefined;
    };
  };
  loadAddon(addon: unknown): void;
  reset(): void;
  write(data: string, callback?: () => void): void;
  resize(cols: number, rows: number): void;
  dispose(): void;
  _core: { _bufferService: { buffer: { ydisp: number; ybase: number; lines: { length: number; get(i: number): { _data: { byteLength: number } } | undefined } } } };
}
const { Terminal } = require("@xterm/xterm") as {
  Terminal: new (options: { cols: number; rows: number; scrollback: number; allowProposedApi: boolean }) => TestTerminal;
};
const { SerializeAddon } = require("@xterm/addon-serialize") as {
  SerializeAddon: new () => { serialize(): string };
};

function readRetained(term: TestTerminal): string {
  const buffer = term.buffer.active;
  const lines: string[] = [];
  for (let i = 0; i < buffer.length; i += 1) {
    const line = buffer.getLine(i);
    const next = buffer.getLine(i + 1);
    lines.push((line?.translateToString(!next?.isWrapped) ?? "") + (next?.isWrapped ? "" : "\n"));
  }
  return lines.join("").trimEnd();
}

function flushWrites(term: TestTerminal): Promise<void> {
  return new Promise<void>((resolve) => term.write("", resolve));
}

afterEach(() => resetEndedTails());

describe("ended terminal scrollback", () => {
  it("releases only an ended session that is off screen", () => {
    expect(shouldReleaseEndedBuffer("exited", false)).toBe(true);
    expect(shouldReleaseEndedBuffer("exited", true)).toBe(false);
    expect(shouldReleaseEndedBuffer("running", false)).toBe(false);
    expect(shouldReleaseEndedBuffer("starting", false)).toBe(false);
    expect(shouldReleaseEndedBuffer("error", false)).toBe(false);
    expect(shouldReleaseEndedBuffer(undefined, false)).toBe(false);
  });

  it("keeps a bounded tail and forgets the oldest past the global cap", () => {
    expect(clipEndedTail("a".repeat(ENDED_TAIL_CHARS + 10))).toHaveLength(ENDED_TAIL_CHARS);
    expect(clipEndedTail("a".repeat(ENDED_TAIL_CHARS + 10)).startsWith("a")).toBe(true);
    expect(clipEndedTail("short")).toBe("short");
    rememberEndedTail("keep", "hello");
    rememberEndedTail("keep", "");
    expect(endedTail("keep")).toBe("hello");
    for (let i = 0; i < MAX_ENDED_TAILS + 5; i += 1) rememberEndedTail(`tab-${i}`, `tail-${i}`);
    expect(endedTailCount()).toBe(MAX_ENDED_TAILS);
    expect(endedTail("tab-0")).toBeUndefined();
    expect(endedTail(`tab-${MAX_ENDED_TAILS + 4}`)).toBe(`tail-${MAX_ENDED_TAILS + 4}`);
    forgetEndedTail(`tab-${MAX_ENDED_TAILS + 4}`);
    expect(endedTail(`tab-${MAX_ENDED_TAILS + 4}`)).toBeUndefined();
  });

  it("drops a filled scrollback's cells when the session has ended off screen", async () => {
    const term = new Terminal({ cols: 200, rows: 40, scrollback: 5000, allowProposedApi: true });
    try {
      const line = `${"x".repeat(196)}\r\n`;
      await new Promise<void>((resolve) => term.write(line.repeat(5200), () => resolve()));
      const bytes = () => {
        const lines = term._core._bufferService.buffer.lines;
        let total = 0;
        for (let i = 0; i < lines.length; i += 1) total += lines.get(i)?._data.byteLength ?? 0;
        return total;
      };
      const full = bytes();
      expect(full).toBeGreaterThan(8 * 1024 * 1024);
      // What the view used to do: leave the filled buffer in place.
      expect(shouldReleaseEndedBuffer("running", false)).toBe(false);
      expect(bytes()).toBe(full);
      expect(shouldReleaseEndedBuffer("exited", false)).toBe(true);
      releaseEndedScrollback(term, 5000);
      // The limit is back, and putting it back did not allocate the rows
      // again. An ended session receives no further output.
      expect(term.options.scrollback).toBe(5000);
      expect(bytes()).toBeLessThan(200 * 1024);
    } finally {
      term.dispose();
    }
  });

  // A hidden dock is still fitted, to a sliver. The sequence is the one the
  // WKWebView coverage harness recorded: released at 190x7 with the cursor
  // on row 3, fitted to 13x5 while hidden, then back to 180x7. With
  // scrollback left at 0 the narrowing reflow has no room above the viewport
  // and leaves ybase at 1 over a 5-line buffer; growing back then scrolls
  // into that phantom row instead of adding one, so 7 rows sit on 6 lines.
  // The DOM renderer skips a missing row; the WebGL renderer reads it
  // (`loadCell` of undefined).
  it("leaves a released terminal that is refitted with a buffer as tall as its screen", async () => {
    const term = new Terminal({ cols: 190, rows: 7, scrollback: 1000, allowProposedApi: true });
    try {
      const line = "Simulated agent session ready. No commands execute.\r\n";
      await new Promise<void>((resolve) => term.write(line.repeat(3), () => resolve()));
      releaseEndedScrollback(term, 1000);
      const buffer = () => term._core._bufferService.buffer;
      for (const [cols, rows] of [[13, 5], [180, 7], [190, 7], [11, 5], [178, 7]]) {
        term.resize(cols, rows);
        // `lines.get` wraps around instead of failing, so the bounds are
        // asserted on the indices, not on what `get` returns. 13x5 at 0 was
        // already broken (ybase 1 over 5 lines) with as many lines as rows.
        const at = `${cols}x${rows}`;
        expect(buffer().ybase + term.rows, at).toBeLessThanOrEqual(buffer().lines.length);
        expect(buffer().ydisp + term.rows, at).toBeLessThanOrEqual(buffer().lines.length);
      }
    } finally {
      term.dispose();
    }
  });

  it("resets the trimmed viewport and restores the full visual ANSI snapshot without duplicating the last screen", async () => {
    const term = new Terminal({ cols: 80, rows: 6, scrollback: 500, allowProposedApi: true });
    const serialize = new SerializeAddon();
    term.loadAddon(serialize);
    const snapshots = createScrollbackSnapshots();
    try {
      const lines = Array.from(
        { length: 24 },
        (_, i) => `\x1b[32mline-${String(i + 1).padStart(2, "0")}\x1b[0m\r\n`,
      ).join("");
      await new Promise<void>((resolve) => term.write(lines, () => resolve()));

      // Hide: capture visual snapshot and plain-text tail, then release offscreen rows.
      expect(snapshots.capture("tab-1", () => serialize.serialize())).toBe(true);
      rememberEndedTail("tab-1", clipEndedTail(readRetained(term)));
      releaseEndedScrollback(term, 500);

      // Viewport still holds the final screen, but earlier scrollback is gone.
      const trimmed = readRetained(term);
      expect(trimmed).not.toContain("line-01");
      expect(trimmed).toContain("line-24");

      // Return: restore replaces the trimmed viewport with the full ANSI history.
      const visual = snapshots.take("tab-1");
      expect(restoreEndedScrollback(term, visual, endedTail("tab-1"), trimmed)).toBe("visual");
      await flushWrites(term);

      const expectedLines = Array.from(
        { length: 24 },
        (_, i) => `line-${String(i + 1).padStart(2, "0")}`,
      );
      const restored = readRetained(term);
      expect(restored.split("\n")).toEqual(expectedLines);
      // ANSI SGR color sequences survive the round-trip.
      expect(serialize.serialize()).toContain("\x1b[32m");
    } finally {
      term.dispose();
    }
  });

  it("falls back to the plain-text tail when the visual snapshot was evicted", async () => {
    const term = new Terminal({ cols: 80, rows: 6, scrollback: 500, allowProposedApi: true });
    const serialize = new SerializeAddon();
    term.loadAddon(serialize);
    const snapshots = createScrollbackSnapshots({ maxEntries: 1 });
    try {
      const lines = Array.from(
        { length: 20 },
        (_, i) => `entry-${String(i + 1).padStart(2, "0")}\r\n`,
      ).join("");
      await new Promise<void>((resolve) => term.write(lines, () => resolve()));

      snapshots.capture("tab-evicted", () => serialize.serialize());
      rememberEndedTail("tab-evicted", clipEndedTail(readRetained(term)));
      releaseEndedScrollback(term, 500);

      // Evict tab-evicted's visual snapshot by capturing another tab past maxEntries.
      snapshots.capture("tab-other", () => "other output");
      expect(snapshots.take("tab-evicted")).toBeNull();

      const trimmed = readRetained(term);
      expect(trimmed).not.toContain("entry-01");
      expect(trimmed).toContain("entry-20");

      // Tail is longer than trimmed viewport -> resets and writes plain-text tail without duplication.
      expect(restoreEndedScrollback(term, null, endedTail("tab-evicted"), trimmed)).toBe("tail");
      await flushWrites(term);

      const expectedLines = Array.from(
        { length: 20 },
        (_, i) => `entry-${String(i + 1).padStart(2, "0")}`,
      );
      expect(readRetained(term).split("\n")).toEqual(expectedLines);
    } finally {
      term.dispose();
    }
  });

  it("writes plain-text tail directly on an empty viewport and skips when viewport already has all lines", () => {
    const reset = vi.fn();
    const write = vi.fn();
    const fakeTerm = { reset, write };

    // Empty viewport: writes tail directly without resetting.
    expect(restoreEndedScrollback(fakeTerm, null, "line-a\nline-b", "")).toBe("tail");
    expect(reset).not.toHaveBeenCalled();
    expect(write).toHaveBeenCalledWith("line-a\r\nline-b");

    reset.mockClear();
    write.mockClear();

    // Non-empty viewport that already contains the saved tail: no-op.
    expect(restoreEndedScrollback(fakeTerm, null, "line-a\nline-b", "line-a\nline-b")).toBe("none");
    expect(reset).not.toHaveBeenCalled();
    expect(write).not.toHaveBeenCalled();

    // Non-empty viewport of equal length with different content: resets and writes tail.
    expect(restoreEndedScrollback(fakeTerm, null, "line-a\nline-b", "other1\nother2")).toBe("tail");
    expect(reset).toHaveBeenCalledTimes(1);
    expect(write).toHaveBeenCalledWith("line-a\r\nline-b");

    reset.mockClear();
    write.mockClear();

    // Neither visual nor tail: no-op.
    expect(restoreEndedScrollback(fakeTerm, null, undefined, "line-a")).toBe("none");
    expect(reset).not.toHaveBeenCalled();
    expect(write).not.toHaveBeenCalled();
  });

  it("preserves full scrollback across repeated hide-and-show cycles", async () => {
    const term = new Terminal({ cols: 80, rows: 6, scrollback: 500, allowProposedApi: true });
    const serialize = new SerializeAddon();
    term.loadAddon(serialize);
    const snapshots = createScrollbackSnapshots();
    try {
      const lines = Array.from(
        { length: 24 },
        (_, i) => `\x1b[36mcycle-${String(i + 1).padStart(2, "0")}\x1b[0m\r\n`,
      ).join("");
      const expectedLines = Array.from(
        { length: 24 },
        (_, i) => `cycle-${String(i + 1).padStart(2, "0")}`,
      );
      await new Promise<void>((resolve) => term.write(lines, () => resolve()));

      for (let cycle = 0; cycle < 3; cycle += 1) {
        // Hide: re-capture from xterm and release offscreen rows.
        expect(snapshots.capture("tab-repeat", () => serialize.serialize())).toBe(true);
        rememberEndedTail("tab-repeat", clipEndedTail(readRetained(term)));
        releaseEndedScrollback(term, 500);
        expect(readRetained(term)).not.toContain("cycle-01");

        // Show: pop snapshot and restore.
        const visual = snapshots.take("tab-repeat");
        expect(restoreEndedScrollback(term, visual, endedTail("tab-repeat"), readRetained(term))).toBe("visual");
        await flushWrites(term);

        expect(readRetained(term).split("\n"), `cycle ${cycle}`).toEqual(expectedLines);
      }
    } finally {
      term.dispose();
    }
  });
});
