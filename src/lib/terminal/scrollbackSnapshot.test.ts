import { afterEach, describe, expect, it, vi } from "vitest";
import {
  createOffsetTracker,
  createScrollbackSnapshots,
  createSnapshotPersister,
  MAX_SCROLLBACK_SNAPSHOT_BYTES,
  MAX_SCROLLBACK_SNAPSHOT_ENTRIES,
  PERIODIC_SNAPSHOT_INTERVAL_MS,
} from "./scrollbackSnapshot";

describe("scrollbackSnapshot", () => {
  it("captures and takes back a visual ANSI snapshot once", () => {
    const store = createScrollbackSnapshots();
    expect(store.capture("tab-1", () => "\u001b[32mPASS\u001b[0m src/app.ts\r\n")).toBe(true);
    expect(store.peek("tab-1")).toBe("\u001b[32mPASS\u001b[0m src/app.ts\r\n");
    expect(store.take("tab-1")).toBe("\u001b[32mPASS\u001b[0m src/app.ts\r\n");
    expect(store.take("tab-1")).toBeNull();
  });

  it("ignores empty or whitespace-only snapshots", () => {
    const store = createScrollbackSnapshots();
    expect(store.capture("tab-1", () => "   \r\n  ")).toBe(false);
    expect(store.peek("tab-1")).toBeNull();
  });

  it("clips oversized serialized buffers on a clean line boundary within MAX_SCROLLBACK_SNAPSHOT_BYTES", () => {
    const store = createScrollbackSnapshots({ maxBytesPerEntry: 64 });
    const huge = [
      "line-1-0123456789",
      "line-2-0123456789",
      "line-3-0123456789",
      "line-4-0123456789",
      "line-5-0123456789",
    ].join("\r\n");
    expect(store.capture("tab-1", () => huge)).toBe(true);
    const saved = store.take("tab-1") ?? "";
    expect(new TextEncoder().encode(saved).byteLength).toBeLessThanOrEqual(64);
    expect(saved.startsWith("\u001b[0m")).toBe(true);
    expect(saved).toContain("line-5-0123456789");
    expect(saved).not.toContain("line-1-0123456789");
  });

  it("evicts oldest entries past MAX_SCROLLBACK_SNAPSHOT_ENTRIES and supports forget", () => {
    const store = createScrollbackSnapshots({ maxEntries: 2 });
    store.capture("a", () => "one");
    store.capture("b", () => "two");
    store.capture("c", () => "three");
    expect(store.peek("a")).toBeNull();
    expect(store.peek("b")).toBe("two");
    expect(store.peek("c")).toBe("three");
    store.forget("b");
    expect(store.peek("b")).toBeNull();
    expect(MAX_SCROLLBACK_SNAPSHOT_BYTES).toBe(256 * 1024);
    expect(MAX_SCROLLBACK_SNAPSHOT_ENTRIES).toBeGreaterThanOrEqual(16);
  });

  it("swallows serializer throws and returns false rather than crashing unmount", () => {
    const store = createScrollbackSnapshots();
    expect(
      store.capture("tab-1", () => {
        throw new Error("disposed buffer");
      }),
    ).toBe(false);
  });
});

describe("createOffsetTracker", () => {
  it("tracks monotonic offset across fresh spawn, delta attach, and shedding", () => {
    const tracker = createOffsetTracker();
    expect(tracker.currentOffset()).toBe(0);
    tracker.notePainted(120);
    tracker.notePainted(80);
    expect(tracker.currentOffset()).toBe(200);

    // Attach replay: written_offset = 1050, replayed_bytes = 40 (e.g. after stripping queries).
    tracker.reset(1050, 40);
    // Mid-replay: not yet aligned.
    tracker.notePainted(20);
    expect(tracker.currentOffset()).toBeNull();
    // Replay complete.
    tracker.notePainted(20);
    expect(tracker.currentOffset()).toBe(1050);
    // Live output after replay.
    tracker.notePainted(15);
    expect(tracker.currentOffset()).toBe(1065);

    // Output shedding desyncs local counter until next reset.
    tracker.noteSkipped();
    tracker.notePainted(50);
    expect(tracker.currentOffset()).toBeNull();
  });
});

describe("createSnapshotPersister", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("defers periodic serialization during bursts and persists once output settles", () => {
    vi.useFakeTimers();
    let clock = 0;
    const saved: Array<{ sessionId: string; data: string; writtenOffset: number; rows: number; cols: number }> = [];
    let offset: number | null = 512;

    const persister = createSnapshotPersister({
      sessionId: () => "term-1-a",
      dimensions: () => ({ rows: 30, cols: 120 }),
      writtenOffset: () => offset,
      serialize: () => "\u001b[32mok\u001b[0m\r\n",
      save: (payload) => { saved.push(payload); },
      intervalMs: PERIODIC_SNAPSHOT_INTERVAL_MS,
      quietMs: 1_500,
      now: () => clock,
      // The periodic timer is the adaptive one (it stops in a background
      // window); this test has no DOM, so it runs on a foreground host built
      // from the fake timers.
      host: {
        setTimeout: (handler, ms) => setTimeout(handler, ms),
        clearTimeout: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
        addEventListener: () => {},
        removeEventListener: () => {},
        isHidden: () => false,
      },
    });

    persister.start();
    // Output burst right before interval fires: should defer.
    clock = PERIODIC_SNAPSHOT_INTERVAL_MS - 200;
    persister.markDirty();
    vi.advanceTimersByTime(PERIODIC_SNAPSHOT_INTERVAL_MS);
    expect(saved).toHaveLength(0);

    // Output settles past quietMs: next interval persists once.
    clock += 2_000;
    vi.advanceTimersByTime(PERIODIC_SNAPSHOT_INTERVAL_MS);
    expect(saved).toHaveLength(1);
    expect(saved[0]).toEqual({
      sessionId: "term-1-a",
      data: "\u001b[32mok\u001b[0m\r\n",
      writtenOffset: 512,
      rows: 30,
      cols: 120,
    });

    // Clean tab does not re-serialize on subsequent ticks.
    vi.advanceTimersByTime(PERIODIC_SNAPSHOT_INTERVAL_MS);
    expect(saved).toHaveLength(1);

    // New output + flush bypasses quietMs immediately (for detach / unload).
    offset = 700;
    clock += 100;
    persister.markDirty();
    expect(persister.flush()).toBe(true);
    expect(saved).toHaveLength(2);
    expect(saved[1]?.writtenOffset).toBe(700);

    persister.dispose();
  });

  it("skips persistence when offset is unsynced or session is not live", () => {
    const save = vi.fn();
    let live: string | null = "term-1-a";
    let offset: number | null = null;
    const persister = createSnapshotPersister({
      sessionId: () => live,
      dimensions: () => ({ rows: 24, cols: 80 }),
      writtenOffset: () => offset,
      serialize: () => "hello",
      save,
    });

    persister.markDirty();
    expect(persister.flush()).toBe(false);
    expect(save).not.toHaveBeenCalled();

    offset = 100;
    live = null;
    expect(persister.flush()).toBe(false);
    expect(save).not.toHaveBeenCalled();
  });
});
