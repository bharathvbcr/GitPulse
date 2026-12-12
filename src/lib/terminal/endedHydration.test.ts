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
    parser: {
      registerOscHandler(ident: number, callback: (data: string) => boolean): { dispose(): void };
    };
    loadAddon(addon: unknown): void;
    reset(): void;
    write(data: string, callback?: () => void): void;
    writeln(data: string, callback?: () => void): void;
    dispose(): void;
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

function foundTranscript(text: string, overrides: Partial<FoundTranscript> = {}): FoundTranscript {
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
    ...overrides,
  };
}

function createSpyTerm() {
  return {
    reset: vi.fn(),
    write: vi.fn((_data: string, cb?: () => void) => cb?.()),
    writeln: vi.fn((_data: string, cb?: () => void) => cb?.()),
  } satisfies HydrationTerminal;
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
      onWarning: vi.fn(),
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
      const spyTerm = createSpyTerm();
      const withoutTail = await hydrator.restore({
        tabId: "tab-fallback",
        term: spyTerm,
        sessionId: "term-fallback",
        runId: null,
        exitBanner: formatSessionClosedBanner("exit 0"),
        isActive: () => true,
      });
      expect(withoutTail).toEqual({ kind: "kept" });
      expect(hydrator.hasCompleteScrollback()).toBe(false);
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

    const spyTerm = createSpyTerm();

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
    const spyTerm = createSpyTerm();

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
    expect(spyTerm.write).toHaveBeenCalledWith("fresh-second\r\n", expect.any(Function));
  });

  it("suppresses side-effecting OSC 52 and OSC 7501 handlers during historical replay while preserving visual formatting", async () => {
    const term = new Terminal({ cols: 80, rows: 10, scrollback: 200, allowProposedApi: true });
    const osc52Payloads: string[] = [];
    const osc7501Payloads: string[] = [];
    const hydrator = createEndedHydrator({
      snapshots: createScrollbackSnapshots(),
      readTranscript: async () =>
        foundTranscript("\u001b[32mhello\u001b[0m\u001b]52;c;WA==\u0007\u001b]7501;working\u0007\r\n"),
    });

    term.parser.registerOscHandler(52, (payload) => {
      if (hydrator.isReplaying()) return true;
      osc52Payloads.push(payload);
      return true;
    });
    term.parser.registerOscHandler(7501, (payload) => {
      if (hydrator.isReplaying()) return true;
      osc7501Payloads.push(payload);
      return true;
    });

    try {
      const result = await hydrator.restore({
        tabId: "tab-osc",
        term,
        sessionId: "term-osc",
        runId: null,
        exitBanner: null,
        isActive: () => true,
      });
      expect(result).toEqual({ kind: "transcript" });
      expect(hydrator.isReplaying()).toBe(false);
      expect(osc52Payloads).toEqual([]);
      expect(osc7501Payloads).toEqual([]);
      expect(retainedOutput(term)).toContain("hello");

      // Outside historical replay, live OSC handlers still run normally.
      term.write("\u001b]52;c;WA==\u0007\u001b]7501;idle\u0007");
      await flushTerm(term);
      expect(osc52Payloads).toEqual(["c;WA=="]);
      expect(osc7501Payloads).toEqual(["idle"]);
    } finally {
      term.dispose();
    }
  });

  it("keeps isHydrating and isReplaying active until queued xterm writes finish parsing", async () => {
    const snapshots = createScrollbackSnapshots();
    snapshots.capture("tab-write", () => "line-1\r\nline-2\r\n");
    const hydrator = createEndedHydrator({ snapshots });

    let finishWrite: (() => void) | undefined;
    const delayedTerm: HydrationTerminal = {
      reset: vi.fn(),
      write: vi.fn((_data: string, cb?: () => void) => {
        finishWrite = cb;
      }),
      writeln: vi.fn((_data: string, cb?: () => void) => cb?.()),
    };

    const pending = hydrator.restore({
      tabId: "tab-write",
      term: delayedTerm,
      sessionId: "term-write",
      runId: null,
      exitBanner: null,
      isActive: () => true,
    });

    expect(hydrator.isHydrating()).toBe(true);
    expect(hydrator.isReplaying()).toBe(true);
    expect(hydrator.hasCompleteScrollback()).toBe(false);

    // If the tab hides mid-parse, invalidate clears isHydrating but keeps
    // isReplaying true until xterm finishes draining the queued historical bytes.
    hydrator.invalidate();
    expect(hydrator.isHydrating()).toBe(false);
    expect(hydrator.isReplaying()).toBe(true);
    expect(hydrator.hasCompleteScrollback()).toBe(false);

    finishWrite?.();
    expect(await pending).toEqual({ kind: "snapshot" });
    expect(hydrator.isReplaying()).toBe(false);
    expect(hydrator.hasCompleteScrollback()).toBe(false);
  });

  it("preserves kept viewport when transcript is unsettled, has recordingError, is live, or belongs to another run", async () => {
    const warnings: string[] = [];
    const cases: Array<{ label: string; found: FoundTranscript; runId: string | null; expectsWarning: boolean }> = [
      { label: "unsettled", found: foundTranscript("partial\r\n", { settled: false }), runId: null, expectsWarning: false },
      { label: "recordingError", found: foundTranscript("partial\r\n", { recordingError: "disk full" }), runId: null, expectsWarning: true },
      { label: "live", found: foundTranscript("reused-live\r\n", { live: true }), runId: null, expectsWarning: false },
      { label: "runId mismatch", found: foundTranscript("other-run\r\n", { runId: "run-other" }), runId: null, expectsWarning: false },
      { label: "empty text", found: foundTranscript(""), runId: null, expectsWarning: false },
    ];

    for (const testCase of cases) {
      warnings.length = 0;
      const spyTerm = createSpyTerm();
      const hydrator = createEndedHydrator({
        snapshots: createScrollbackSnapshots(),
        readTranscript: async () => testCase.found,
        onWarning: (msg) => warnings.push(msg),
      });

      const result = await hydrator.restore({
        tabId: `tab-${testCase.label}`,
        term: spyTerm,
        sessionId: "term-1",
        runId: testCase.runId,
        exitBanner: formatSessionClosedBanner("exit 0"),
        isActive: () => true,
      });

      expect(result).toEqual({ kind: "kept" });
      expect(hydrator.hasCompleteScrollback()).toBe(false);
      expect(spyTerm.reset).not.toHaveBeenCalled();
      expect(warnings.length > 0).toBe(testCase.expectsWarning);
    }
  });

  it("writes truncation notices above restored scrollback when transcript was clipped or rotated", async () => {
    const term = new Terminal({ cols: 120, rows: 10, scrollback: 200, allowProposedApi: true });
    const hydrator = createEndedHydrator({
      snapshots: createScrollbackSnapshots(),
      readTranscript: async () =>
        foundTranscript("tail-output\r\n", {
          truncated: true,
          rotated: true,
          clipped: true,
          bytes: 1024,
          retained: 4096,
        }),
    });

    try {
      const result = await hydrator.restore({
        tabId: "tab-trunc",
        term,
        sessionId: "term-trunc",
        runId: null,
        exitBanner: formatSessionClosedBanner("exit 0"),
        isActive: () => true,
      });
      expect(result).toEqual({ kind: "transcript" });
      expect(hydrator.hasCompleteScrollback()).toBe(true);

      const output = retainedOutput(term);
      expect(output).toContain("Earlier output was rotated away");
      expect(output).toContain("Showing the last 1,024 of 4,096 saved bytes");
      expect(output).toContain("tail-output");
    } finally {
      term.dispose();
    }
  });

  it("marks fallback restores incomplete so transient failures do not permanently overwrite snapshots, and logs unexpected failures", async () => {
    const warnings: string[] = [];
    const responses: SavedTranscript[] = [
      { kind: "failed", reason: "host busy" },
      foundTranscript("full-host-history\r\n"),
    ];
    const hydrator = createEndedHydrator({
      snapshots: createScrollbackSnapshots(),
      readTranscript: async () => responses.shift()!,
      onWarning: (msg) => warnings.push(msg),
    });

    // Initial ended session before first hide has complete scrollback.
    expect(hydrator.hasCompleteScrollback()).toBe(true);

    // First return hits a transient failure -> falls back and stays incomplete.
    const spyTerm = createSpyTerm();
    const first = await hydrator.restore({
      tabId: "tab-retry",
      term: spyTerm,
      sessionId: "term-retry",
      runId: null,
      exitBanner: null,
      isActive: () => true,
    });
    expect(first).toEqual({ kind: "kept" });
    expect(hydrator.hasCompleteScrollback()).toBe(false);
    expect(warnings).toHaveLength(1);
    expect(warnings[0]).toContain("host busy");

    // Next return retries host hydration and succeeds -> marks complete again.
    const second = await hydrator.restore({
      tabId: "tab-retry",
      term: spyTerm,
      sessionId: "term-retry",
      runId: null,
      exitBanner: null,
      isActive: () => true,
    });
    expect(second).toEqual({ kind: "transcript" });
    expect(hydrator.hasCompleteScrollback()).toBe(true);
  });
});
