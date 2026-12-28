// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createRequire } from "node:module";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  clipEndedTail,
  endedTail,
  forgetEndedTail,
  releaseEndedScrollback,
  rememberEndedTail,
  resetEndedTails,
} from "./endedBuffer";
import {
  afterPendingWrites,
  createEndedHydrator,
  formatSessionClosedBanner,
  MAX_PARTIAL_LINE_CHARS,
  type HydrationTerminal,
} from "./endedHydration";
import { boundRepeats, repeatLimit } from "./repeatBound";
import type { FoundTranscript, SavedTranscript, TranscriptReadOptions } from "./savedTranscript";
import { createScrollbackSnapshots } from "./scrollbackSnapshot";

const require = createRequire(import.meta.url);
const { Terminal } = require("@xterm/xterm") as {
  Terminal: new (options: { cols: number; rows: number; scrollback: number; allowProposedApi: boolean }) => {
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
    clear(): void;
    write(data: string, callback?: () => void): void;
    writeln(data: string, callback?: () => void): void;
    dispose(): void;
    onData(listener: (data: string) => void): unknown;
    onScroll(listener: () => void): unknown;
    registerMarker(offset?: number): { readonly isDisposed: boolean; readonly line: number } | undefined;
    parser: { registerOscHandler(ident: number, handler: (payload: string) => boolean): unknown };
  };
};
const { SerializeAddon } = require("@xterm/addon-serialize") as {
  SerializeAddon: new () => { serialize(): string };
};

function retainedOutput(term: InstanceType<typeof Terminal>): string {
  const buffer = term.buffer.active;
  const lines: string[] = [];
  for (let i = 0; i < buffer.length; i += 1) {
    const line = buffer.getLine(i);
    const next = buffer.getLine(i + 1);
    lines.push((line?.translateToString(!next?.isWrapped) ?? "") + (next?.isWrapped ? "" : "\n"));
  }
  return lines.join("").trimEnd();
}

function flushTerm(term: InstanceType<typeof Terminal>): Promise<void> {
  return new Promise((resolve) => term.write("", () => resolve()));
}

function foundTranscript(text: string): FoundTranscript {
  const bytes = new TextEncoder().encode(text).byteLength;
  return {
    kind: "found",
    text,
    bytes,
    retained: bytes,
    truncated: false,
    rotated: false,
    clipped: false,
    gapMarkers: 0,
    unrecordedBytes: 0,
    redacted: false,
    live: false,
    settled: true,
    recordingError: null,
    runId: null,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

afterEach(() => resetEndedTails());

describe("endedHydration", () => {
  it("resets xterm and replays a cached visual ANSI snapshot synchronously with no duplicate lines", async () => {
    const term = new Terminal({ cols: 80, rows: 10, scrollback: 500, allowProposedApi: true });
    const serialize = new SerializeAddon();
    term.loadAddon(serialize);
    const snapshots = createScrollbackSnapshots();
    const readTranscript = vi.fn<() => Promise<SavedTranscript>>();
    const hydrator = createEndedHydrator({ snapshots, readTranscript });

    try {
      const lines = Array.from({ length: 40 }, (_, i) => `\u001b[32mline-${i + 1}\u001b[0m`).join("\r\n");
      const banner = formatSessionClosedBanner("exit 0");
      term.write(`${lines}\r\n`);
      term.writeln(`\r\n\u001b[2m${banner}\u001b[0m`);
      await flushTerm(term);

      // Hide ended tab: capture snapshot & tail, then release scrollback.
      expect(snapshots.capture("tab-1", () => serialize.serialize())).toBe(true);
      rememberEndedTail("tab-1", clipEndedTail(retainedOutput(term)));
      releaseEndedScrollback(term, 500);

      // Viewport still holds the final screen + banner, while earlier scrollback is gone.
      const trimmed = retainedOutput(term);
      expect(trimmed).toContain(banner);
      expect(trimmed).not.toContain("line-1\n");

      // Return on screen: restores full scrollback synchronously from visual snapshot.
      const result = await hydrator.restore({
        tabId: "tab-1",
        term,
        sessionId: "term-1",
        runId: null,
        exitBanner: banner,
        isActive: () => true,
      });
      await flushTerm(term);

      expect(result).toEqual({ kind: "snapshot" });
      expect(readTranscript).not.toHaveBeenCalled();

      const restored = retainedOutput(term);
      expect(restored).toContain("line-1");
      expect(restored).toContain("line-40");
      expect(restored.match(/line-40/g)).toHaveLength(1);
      expect(restored.match(/\[session closed — exit 0\]/g)).toHaveLength(1);
    } finally {
      term.dispose();
    }
  });

  it("hydrates scrollback asynchronously from readSavedTranscript after snapshot eviction and appends the exit banner if absent", async () => {
    const term = new Terminal({ cols: 80, rows: 10, scrollback: 500, allowProposedApi: true });
    const snapshots = createScrollbackSnapshots({ maxEntries: 2 });
    const calls: Array<{ sessionId: string; options: TranscriptReadOptions }> = [];
    const hostLines = Array.from({ length: 50 }, (_, i) => `\u001b[36mhost-line-${i + 1}\u001b[0m\r\n`).join("");
    const hydrator = createEndedHydrator({
      snapshots,
      readTranscript: async (sessionId, options) => {
        calls.push({ sessionId, options });
        return foundTranscript(hostLines);
      },
    });

    try {
      const banner = formatSessionClosedBanner("exit 0");
      term.write(hostLines);
      term.writeln(`\r\n\u001b[2m${banner}\u001b[0m`);
      await flushTerm(term);

      // Evict tab-old from the bounded snapshot cache.
      snapshots.capture("tab-old", () => "old");
      snapshots.capture("tab-a", () => "a");
      snapshots.capture("tab-b", () => "b");
      expect(snapshots.peek("tab-old")).toBeNull();
      releaseEndedScrollback(term, 500);
      expect(retainedOutput(term)).not.toContain("host-line-1\n");

      const result = await hydrator.restore({
        tabId: "tab-old",
        term,
        sessionId: "term-42",
        runId: "run-99",
        exitBanner: banner,
        isActive: () => true,
      });
      await flushTerm(term);

      expect(result).toEqual({ kind: "transcript" });
      expect(calls).toEqual([{ sessionId: "term-42", options: { runId: "run-99" } }]);

      const restored = retainedOutput(term);
      expect(restored).toContain("host-line-1");
      expect(restored).toContain("host-line-50");
      expect(restored.match(/host-line-50/g)).toHaveLength(1);
      expect(restored.match(/\[session closed — exit 0\]/g)).toHaveLength(1);
    } finally {
      term.dispose();
    }
  });

  it("does not duplicate the session closed banner when the transcript already contains it", async () => {
    const term = new Terminal({ cols: 80, rows: 10, scrollback: 200, allowProposedApi: true });
    const banner = formatSessionClosedBanner("SIGTERM");
    const hydrator = createEndedHydrator({
      snapshots: createScrollbackSnapshots(),
      readTranscript: async () => foundTranscript(`before\r\n\u001b[2m${banner}\u001b[0m\r\n`),
    });

    try {
      const result = await hydrator.restore({
        tabId: "tab-banner",
        term,
        sessionId: "term-9",
        runId: null,
        exitBanner: banner,
        isActive: () => true,
      });
      await flushTerm(term);

      expect(result).toEqual({ kind: "transcript" });
      expect(retainedOutput(term).match(/\[session closed — SIGTERM\]/g)).toHaveLength(1);
    } finally {
      term.dispose();
    }
  });

  it.each<SavedTranscript>([
    { kind: "missing" },
    { kind: "unreadable", reason: "permission denied" },
    { kind: "reused", reason: "terminal id reused by another run" },
    { kind: "unavailable", reason: "in-process terminals do not record transcripts" },
    { kind: "failed", reason: "Reading saved terminal output timed out" },
  ])("falls back to endedTail when readSavedTranscript returns %o, and keeps viewport when tail is absent", async (outcome) => {
    const term = new Terminal({ cols: 80, rows: 6, scrollback: 200, allowProposedApi: true });
    const hydrator = createEndedHydrator({
      snapshots: createScrollbackSnapshots(),
      readTranscript: async () => outcome,
    });

    try {
      // Case 1: endedTail is present -> resets and replays tail without duplicating viewport.
      const tailText = Array.from({ length: 15 }, (_, i) => `tail-line-${i + 1}`).join("\n");
      rememberEndedTail("tab-fallback", tailText);
      term.write("tail-line-14\r\ntail-line-15\r\n");
      await flushTerm(term);

      const withTail = await hydrator.restore({
        tabId: "tab-fallback",
        term,
        sessionId: "term-fallback",
        runId: null,
        exitBanner: formatSessionClosedBanner("exit 0"),
        isActive: () => true,
      });
      await flushTerm(term);

      expect(withTail).toEqual({ kind: "tail" });
      const output = retainedOutput(term);
      expect(output).toContain("tail-line-1");
      expect(output).toContain("tail-line-15");
      expect(output.match(/tail-line-15/g)).toHaveLength(1);

      // Case 2: endedTail is absent -> leaves kept viewport untouched without reset/write.
      forgetEndedTail("tab-fallback");
      const spyTerm: HydrationTerminal = {
        reset: vi.fn(),
        write: vi.fn(),
        writeln: vi.fn(),
      };
      const withoutTail = await hydrator.restore({
        tabId: "tab-fallback",
        term: spyTerm,
        sessionId: "term-fallback",
        runId: null,
        exitBanner: formatSessionClosedBanner("exit 0"),
        isActive: () => true,
      });
      expect(withoutTail).toEqual({ kind: "kept" });
      expect(spyTerm.reset).not.toHaveBeenCalled();
      expect(spyTerm.write).not.toHaveBeenCalled();
      expect(spyTerm.writeln).not.toHaveBeenCalled();
    } finally {
      term.dispose();
    }
  });

  // The bound stands on the terminal and not on the live output, which a replay does not come through (#2411).
  it.each(["transcript", "snapshot", "tail"] as const)("replays a %s that repeats a character 99999 times within the bound", async (kind) => {
    const term = new Terminal({ cols: 80, rows: 24, scrollback: 5000, allowProposedApi: true });
    const flood = "漢\u001b[99999b".repeat(3), tabId = `tab-flood-${kind}`;
    const snapshots = { take: () => kind === "snapshot" ? flood : null, forget: vi.fn() };
    const hydrator = createEndedHydrator({
      snapshots,
      readTranscript: async () => kind === "transcript" ? foundTranscript(flood) : { kind: "missing" },
      getEndedTail: () => flood,
    });
    try {
      expect(boundRepeats(term as unknown as Parameters<typeof boundRepeats>[0])).toBe(true);
      let scrolls = 0;
      term.onScroll(() => { scrolls += 1; });
      const result = await hydrator.restore({
        tabId, term, sessionId: "term-flood", runId: null, exitBanner: formatSessionClosedBanner("exit 0"), isActive: () => true,
      });
      await flushTerm(term);
      expect(result).toEqual({ kind });
      // Each is a row printed: 7476 without the bound.
      expect(scrolls).toBeLessThanOrEqual((3 * (1 + repeatLimit(80, 24))) / 40);
      expect(retainedOutput(term)).toContain("[session closed — exit 0]");
    } finally {
      term.dispose();
    }
  });

  it("discards late async transcript responses when hidden, disposed, restarted, or superseded", async () => {
    const snapshots = createScrollbackSnapshots();
    const pending1 = deferred<SavedTranscript>();
    const pending2 = deferred<SavedTranscript>();
    const queue = [pending1.promise, pending2.promise];
    const hydrator = createEndedHydrator({
      snapshots,
      readTranscript: () => queue.shift()!,
    });

    const spyTerm: HydrationTerminal = {
      reset: vi.fn(),
      write: vi.fn(),
      writeln: vi.fn(),
    };

    // 1. User switches away (!onscreen) while read is pending.
    let active = true;
    const req1 = hydrator.restore({
      tabId: "tab-race",
      term: spyTerm,
      sessionId: "term-race",
      runId: null,
      exitBanner: formatSessionClosedBanner("exit 0"),
      isActive: () => active,
    });
    expect(hydrator.isHydrating()).toBe(true);
    active = false;
    pending1.resolve(foundTranscript("stale-output\r\n"));
    expect(await req1).toEqual({ kind: "aborted" });
    expect(hydrator.isHydrating()).toBe(false);
    expect(spyTerm.reset).not.toHaveBeenCalled();
    expect(spyTerm.write).not.toHaveBeenCalled();

    // 2. Restarting clears both caches and invalidates any in-flight hydration.
    active = true;
    snapshots.capture("tab-race", () => "cached-snapshot");
    rememberEndedTail("tab-race", "cached-tail");
    // Consume snapshot first so restore enters the async path on a fresh tab.
    snapshots.forget("tab-race");
    const req2 = hydrator.restore({
      tabId: "tab-race",
      term: spyTerm,
      sessionId: "term-race",
      runId: null,
      exitBanner: formatSessionClosedBanner("exit 0"),
      isActive: () => active,
    });
    snapshots.capture("tab-race", () => "cached-snapshot-again");
    expect(hydrator.isHydrating()).toBe(true);

    hydrator.clearForRestart("tab-race");
    expect(hydrator.isHydrating()).toBe(false);
    expect(snapshots.peek("tab-race")).toBeNull();
    expect(endedTail("tab-race")).toBeUndefined();

    pending2.resolve(foundTranscript("late-after-restart\r\n"));
    expect(await req2).toEqual({ kind: "aborted" });
    expect(spyTerm.reset).not.toHaveBeenCalled();
    expect(spyTerm.write).not.toHaveBeenCalled();
  });

  it("a read abandoned by Clear Scrollback does not put the cleared history back when it lands", async () => {
    const term = new Terminal({ cols: 40, rows: 5, scrollback: 500, allowProposedApi: true });
    const pending = deferred<SavedTranscript>();
    const hydrator = createEndedHydrator({ snapshots: createScrollbackSnapshots(), readTranscript: () => pending.promise });
    try {
      term.write("kept screen\r\n");
      await flushTerm(term);
      rememberEndedTail("tab-clear", "old tail history");
      const restoring = hydrator.restore({
        tabId: "tab-clear", term, sessionId: "term-clear", runId: null, exitBanner: null, isActive: () => true,
      });
      expect(hydrator.isHydrating()).toBe(true);

      // What `clearScrollback` does: abandon the read, then clear.
      hydrator.invalidate();
      term.clear();
      expect(hydrator.isHydrating()).toBe(false);

      pending.resolve(foundTranscript("old-1\r\nold-2\r\nold-3\r\n"));
      expect(await restoring).toEqual({ kind: "aborted" });
      await flushTerm(term);
      const shown = retainedOutput(term);
      expect(shown).not.toContain("old-1");
      expect(shown).not.toContain("old tail history");
    } finally {
      term.dispose();
    }
  });

  it("aborts an older pending hydration when a newer restore starts", async () => {
    const first = deferred<SavedTranscript>();
    const second = deferred<SavedTranscript>();
    const calls = [first.promise, second.promise];
    const hydrator = createEndedHydrator({
      snapshots: createScrollbackSnapshots(),
      readTranscript: () => calls.shift()!,
    });
    const spyTerm: HydrationTerminal = {
      reset: vi.fn(),
      write: vi.fn(),
      writeln: vi.fn(),
    };

    const r1 = hydrator.restore({
      tabId: "tab-gen",
      term: spyTerm,
      sessionId: "term-1",
      runId: null,
      exitBanner: null,
      isActive: () => true,
    });
    const r2 = hydrator.restore({
      tabId: "tab-gen",
      term: spyTerm,
      sessionId: "term-1",
      runId: null,
      exitBanner: null,
      isActive: () => true,
    });

    first.resolve(foundTranscript("stale-first\r\n"));
    expect(await r1).toEqual({ kind: "aborted" });
    expect(spyTerm.write).not.toHaveBeenCalled();

    second.resolve(foundTranscript("fresh-second\r\n"));
    expect(await r2).toEqual({ kind: "transcript" });
    expect(spyTerm.reset).toHaveBeenCalledTimes(1);
    expect(spyTerm.write).toHaveBeenCalledWith("fresh-second\r\n");
  });

  it("starts a clipped transcript at its first whole line, and keeps the screen when the transcript is another live session's", async () => {
    const spyTerm = { reset: vi.fn(), write: vi.fn(), writeln: vi.fn() } satisfies HydrationTerminal;
    const request = {
      tabId: "tab-clip",
      term: spyTerm,
      sessionId: "term-clip",
      runId: null,
      exitBanner: null,
      isActive: () => true,
    };

    // The byte bound cut the read inside an SGR sequence.
    const clipped = createEndedHydrator({
      snapshots: createScrollbackSnapshots(),
      readTranscript: async () => ({ ...foundTranscript("2mhalf\r\nwhole-1\r\nwhole-2\r\n"), truncated: true, clipped: true }),
    });
    expect(await clipped.restore(request)).toEqual({ kind: "transcript" });
    expect(spyTerm.write).toHaveBeenCalledWith("whole-1\r\nwhole-2\r\n");

    spyTerm.reset.mockClear();
    spyTerm.write.mockClear();
    const live = createEndedHydrator({
      snapshots: createScrollbackSnapshots(),
      readTranscript: async () => ({ ...foundTranscript("someone-else\r\n"), live: true }),
    });
    expect(await live.restore(request)).toEqual({ kind: "kept" });
    expect(spyTerm.reset).not.toHaveBeenCalled();
    expect(spyTerm.write).not.toHaveBeenCalled();
  });
  it("tells the caller when a host transcript replay begins and ends, so its old side effects are not done again", async () => {
    const term = new Terminal({ cols: 80, rows: 10, scrollback: 500, allowProposedApi: true });
    // The component's handlers, cut down to what they gate on.
    let replaying = false;
    const clipboard: string[] = [];
    const prompts: string[] = [];
    const marks: string[] = [];
    const replies: string[] = [];
    term.parser.registerOscHandler(52, (payload) => {
      if (replaying) return true;
      clipboard.push(payload);
      return true;
    });
    term.parser.registerOscHandler(133, (payload) => {
      marks.push(payload);
      if (!replaying) prompts.push(payload);
      return true;
    });
    term.onData((data) => {
      if (replaying) return;
      replies.push(data);
    });
    const order: string[] = [];
    const transcript =
      "\u001b]133;A\u0007$ copy\r\n\u001b]52;c;c3RhbGU=\u0007\u001b[6n\u001b[cdone\r\n";
    const hydrator = createEndedHydrator({
      snapshots: createScrollbackSnapshots(),
      readTranscript: async () => foundTranscript(transcript),
    });

    try {
      const result = await hydrator.restore({
        tabId: "tab-replay",
        term,
        sessionId: "term-replay",
        runId: null,
        exitBanner: null,
        isActive: () => true,
        onReset: () => order.push("reset"),
        onReplay: (active) => {
          replaying = active;
          order.push(active ? "begin" : "end");
        },
      });
      await flushTerm(term);

      expect(result).toEqual({ kind: "transcript" });
      expect(retainedOutput(term)).toContain("done");
      // The reset is announced before anything is replayed, and the replay is closed again.
      expect(order).toEqual(["reset", "begin", "end"]);
      expect(replaying).toBe(false);
      // The stale clipboard write never reaches the gate, and the cursor and attribute reports go nowhere.
      expect(clipboard).toEqual([]);
      expect(replies).toEqual([]);
      // The marks are still read (they rebuild the command blocks), but not as a new prompt.
      expect(marks).toEqual(["A"]);
      expect(prompts).toEqual([]);

      // Output after the replay is live again.
      term.write("\u001b]52;c;ZnJlc2g=\u0007");
      await flushTerm(term);
      expect(clipboard).toEqual(["c;ZnJlc2g="]);
    } finally {
      term.dispose();
    }
  });

  it("announces the reset on the snapshot and tail paths too: the markers on the kept screen do not survive it", async () => {
    const term = new Terminal({ cols: 80, rows: 10, scrollback: 500, allowProposedApi: true });
    const serialize = new SerializeAddon();
    term.loadAddon(serialize);
    const snapshots = createScrollbackSnapshots();
    const hydrator = createEndedHydrator({ snapshots, readTranscript: vi.fn<() => Promise<SavedTranscript>>() });

    try {
      term.write("one\r\ntwo\r\n");
      await flushTerm(term);
      const marker = term.registerMarker(0);
      expect(marker?.isDisposed).toBe(false);
      expect(snapshots.capture("tab-markers", () => serialize.serialize())).toBe(true);

      // What the caller holds against the markers is dropped before they die.
      let held: typeof marker | null = marker;
      const order: string[] = [];
      const aliveAtReset: boolean[] = [];
      const request = {
        tabId: "tab-markers",
        term,
        sessionId: "",
        runId: null,
        exitBanner: null,
        isActive: () => true,
        onReset: () => {
          aliveAtReset.push(marker?.isDisposed === false);
          held = null;
          order.push("reset");
        },
        onReplay: (active: boolean) => order.push(active ? "begin" : "end"),
      };
      expect(await hydrator.restore(request)).toEqual({ kind: "snapshot" });
      await flushTerm(term);

      // Accepted: a snapshot carries no OSC 133, so the decorations are not rebuilt.
      expect(marker?.isDisposed).toBe(true);
      expect(held).toBeNull();
      expect(aliveAtReset).toEqual([true]);
      expect(order).toEqual(["reset", "begin", "end"]);
      expect(retainedOutput(term)).toContain("two");

      rememberEndedTail("tab-markers", "tail-1\ntail-2");
      order.length = 0;
      expect(await hydrator.restore(request)).toEqual({ kind: "tail" });
      await flushTerm(term);
      expect(order).toEqual(["reset", "begin", "end"]);

      // Nothing to replay: the kept screen stays, and so does everything on it.
      forgetEndedTail("tab-markers");
      order.length = 0;
      const kept = term.registerMarker(0);
      expect(await hydrator.restore(request)).toEqual({ kind: "kept" });
      expect(order).toEqual([]);
      expect(kept?.isDisposed).toBe(false);
    } finally {
      term.dispose();
    }
  });
  it("captures after xterm has read the exit hook's last output and banner, so a return shows the end of the session", async () => {
    const term = new Terminal({ cols: 40, rows: 5, scrollback: 500, allowProposedApi: true });
    const serialize = new SerializeAddon();
    term.loadAddon(serialize);
    const snapshots = createScrollbackSnapshots();
    const hydrator = createEndedHydrator({ snapshots, readTranscript: vi.fn<() => Promise<SavedTranscript>>() });
    const banner = formatSessionClosedBanner("exit 0");

    try {
      term.write(Array.from({ length: 20 }, (_, i) => `line-${i + 1}\r\n`).join(""));
      await flushTerm(term);

      // The exit hook: the batched output is flushed and the banner written,
      // and the session is marked ended in the same task.
      term.write("LAST WORDS\r\n");
      term.writeln(`\r\n\u001b[2m${banner}\u001b[0m`);
      // The effect that sees the ended, hidden tab runs in a microtask, before xterm's timer.
      await Promise.resolve();
      const early = serialize.serialize();
      expect(early).not.toContain("LAST WORDS");
      expect(early).not.toContain(banner);

      await new Promise<void>((resolve) => {
        afterPendingWrites(term, () => {
          expect(snapshots.capture("tab-exit", () => serialize.serialize())).toBe(true);
          rememberEndedTail("tab-exit", clipEndedTail(retainedOutput(term)));
          releaseEndedScrollback(term, 500);
          resolve();
        });
      });
      expect(snapshots.peek("tab-exit")).toContain("LAST WORDS");
      expect(endedTail("tab-exit")).toContain(banner);
      expect(retainedOutput(term)).not.toContain("line-1\n");

      const result = await hydrator.restore({
        tabId: "tab-exit",
        term,
        sessionId: "term-exit",
        runId: null,
        exitBanner: banner,
        isActive: () => true,
      });
      await flushTerm(term);

      expect(result).toEqual({ kind: "snapshot" });
      const restored = retainedOutput(term);
      expect(restored).toContain("line-1\n");
      expect(restored.match(/LAST WORDS/g)).toHaveLength(1);
      expect(restored.match(/\[session closed — exit 0\]/g)).toHaveLength(1);
    } finally {
      term.dispose();
    }
  });

  it("a release made while a replay is still being read captures the whole replay", async () => {
    const term = new Terminal({ cols: 40, rows: 5, scrollback: 500, allowProposedApi: true });
    const serialize = new SerializeAddon();
    term.loadAddon(serialize);
    const snapshots = createScrollbackSnapshots();
    const hydrator = createEndedHydrator({ snapshots, readTranscript: vi.fn<() => Promise<SavedTranscript>>() });

    try {
      term.write(Array.from({ length: 30 }, (_, i) => `\u001b[31mrow-${i + 1}\u001b[0m\r\n`).join(""));
      await flushTerm(term);
      snapshots.capture("tab-fast", () => serialize.serialize());
      releaseEndedScrollback(term, 500);

      // Back on screen, and off again before xterm has read the replay.
      void hydrator.restore({ tabId: "tab-fast", term, sessionId: "term-fast", runId: null, exitBanner: null, isActive: () => true });
      expect(retainedOutput(term)).toBe("");
      await new Promise<void>((resolve) => {
        afterPendingWrites(term, () => {
          snapshots.capture("tab-fast", () => serialize.serialize());
          resolve();
        });
      });

      const again = snapshots.peek("tab-fast") ?? "";
      expect(again).toContain("row-1\r\n");
      expect(again).toContain("row-30");
      expect(again).toContain("\u001b[31m");
    } finally {
      term.dispose();
    }
  });

  it("appends the session closed banner to a snapshot or a tail that does not hold it, once", async () => {
    const banner = formatSessionClosedBanner("exit 3");
    const dim = `\r\n\u001b[2m${banner}\u001b[0m`;
    const request = (term: HydrationTerminal, tabId: string, sessionId = "") => ({
      tabId, term, sessionId, runId: null, exitBanner: banner, isActive: () => true,
    });

    const snapshots = createScrollbackSnapshots();
    const hydrator = createEndedHydrator({ snapshots, readTranscript: async () => ({ kind: "missing" }) });

    const bare = { reset: vi.fn(), write: vi.fn(), writeln: vi.fn() } satisfies HydrationTerminal;
    snapshots.capture("tab-bare", () => "output only\r\n");
    expect(await hydrator.restore(request(bare, "tab-bare"))).toEqual({ kind: "snapshot" });
    expect(bare.writeln).toHaveBeenCalledWith(dim);

    // The serialized banner carries its own styling, and may have wrapped.
    const held = { reset: vi.fn(), write: vi.fn(), writeln: vi.fn() } satisfies HydrationTerminal;
    snapshots.capture("tab-held", () => "output\r\n\u001b[2m[session closed —\r\n exit 3]\u001b[0m");
    expect(await hydrator.restore(request(held, "tab-held"))).toEqual({ kind: "snapshot" });
    expect(held.writeln).not.toHaveBeenCalled();

    const tailOnly = { reset: vi.fn(), write: vi.fn(), writeln: vi.fn() } satisfies HydrationTerminal;
    rememberEndedTail("tab-tail", "plain output");
    expect(await hydrator.restore(request(tailOnly, "tab-tail"))).toEqual({ kind: "tail" });
    expect(tailOnly.writeln).toHaveBeenCalledWith(dim);

    const tailHeld = { reset: vi.fn(), write: vi.fn(), writeln: vi.fn() } satisfies HydrationTerminal;
    rememberEndedTail("tab-tail-held", `plain output\n\n${banner}`);
    expect(await hydrator.restore(request(tailHeld, "tab-tail-held", "term-x"))).toEqual({ kind: "tail" });
    expect(tailHeld.writeln).not.toHaveBeenCalled();
  });

  it("keeps the tail or the screen when the host transcript may be shorter than what is already shown", async () => {
    const request = (term: HydrationTerminal, tabId: string) => ({
      tabId, term, sessionId: "term-short", runId: null, exitBanner: null, isActive: () => true,
    });
    const restoreWith = async (saved: SavedTranscript, tabId: string) => {
      const term = { reset: vi.fn(), write: vi.fn(), writeln: vi.fn() } satisfies HydrationTerminal;
      const hydrator = createEndedHydrator({ snapshots: createScrollbackSnapshots(), readTranscript: async () => saved });
      return { result: await hydrator.restore(request(term, tabId)), term };
    };

    // The host had not written everything it was given.
    const lagging = await restoreWith({ ...foundTranscript("start only\r\n"), settled: false }, "tab-lag");
    expect(lagging.result).toEqual({ kind: "kept" });
    expect(lagging.term.reset).not.toHaveBeenCalled();

    // The recording stopped short; the remembered tail is the better answer.
    rememberEndedTail("tab-stopped", "the whole end");
    const stopped = await restoreWith({ ...foundTranscript("half\r\n"), recordingError: "write failed" }, "tab-stopped");
    expect(stopped.result).toEqual({ kind: "tail" });
    expect(stopped.term.write).toHaveBeenCalledWith("the whole end");
    expect(stopped.term.write).not.toHaveBeenCalledWith("half\r\n");

    // The host dropped output it could not keep up with and carried on: no
    // recording error, and still not the whole session. The gap can be the
    // last screen, which the tab still shows.
    const gapped = await restoreWith({ ...foundTranscript("before\r\n[gitpulse: 512 bytes dropped]\r\n"), gapMarkers: 1 }, "tab-gap");
    expect(gapped.result).toEqual({ kind: "kept" });
    expect(gapped.term.reset).not.toHaveBeenCalled();
    expect(gapped.term.write).not.toHaveBeenCalled();

    rememberEndedTail("tab-gap-tail", "every line of the end");
    const gappedWithTail = await restoreWith({ ...foundTranscript("before\r\nafter\r\n"), gapMarkers: 2 }, "tab-gap-tail");
    expect(gappedWithTail.result).toEqual({ kind: "tail" });
    expect(gappedWithTail.term.write).toHaveBeenCalledWith("every line of the end");
    expect(gappedWithTail.term.write).not.toHaveBeenCalledWith("before\r\nafter\r\n");

    // Dropped with no marker in the text (the host was already stopping).
    const unmarked = await restoreWith({ ...foundTranscript("all but the end\r\n"), unrecordedBytes: 64 }, "tab-unmarked");
    expect(unmarked.result).toEqual({ kind: "kept" });
    expect(unmarked.term.reset).not.toHaveBeenCalled();

    // Cut output with no whole line near its start: starting at the first
    // newline would drop nearly all of it.
    const drawn = `${"\u001b[5;1Hx".repeat(MAX_PARTIAL_LINE_CHARS)}\r\nlast\r\n`;
    const cursorAddressed = await restoreWith({ ...foundTranscript(drawn), truncated: true, clipped: true }, "tab-tui");
    expect(cursorAddressed.result).toEqual({ kind: "kept" });
    expect(cursorAddressed.term.reset).not.toHaveBeenCalled();

    const none = await restoreWith({ ...foundTranscript("no newline at all"), truncated: true, rotated: true }, "tab-none");
    expect(none.result).toEqual({ kind: "kept" });
  });
});
