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
  createEndedHydrator,
  formatSessionClosedBanner,
  type HydrationTerminal,
} from "./endedHydration";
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
    write(data: string, callback?: () => void): void;
    writeln(data: string, callback?: () => void): void;
    dispose(): void;
    onData(listener: (data: string) => void): unknown;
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
});
