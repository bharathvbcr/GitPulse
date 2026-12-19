// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createDiagnostics } from "./diagnostics";
import {
  createLogForwarder,
  FORWARD_FLUSH_AT,
  FORWARD_FLUSH_MS,
  FORWARD_QUEUE_MAX,
  FORWARD_SUMMARY_SOURCE,
  installLogForwarding,
  MAX_SOURCE_CHARS,
  toLogEntry,
} from "./forward";
import { MAX_FORWARD_BATCH, type FrontendLogEntry } from "./logFiles";

function entry(n: number, level: FrontendLogEntry["level"] = "error"): FrontendLogEntry {
  return { level, source: "ui", message: `m${n}`, at_ms: n };
}

function memoryStorage() {
  const data = new Map<string, string>();
  return {
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => void data.set(k, v),
    removeItem: (k: string) => void data.delete(k),
  };
}

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

describe("createLogForwarder batching", () => {
  it("holds a partial batch until the flush interval", async () => {
    const send = vi.fn(async (_batch: FrontendLogEntry[]) => ({ accepted: 1, dropped: 0 }));
    const forwarder = createLogForwarder({ send });
    forwarder.enqueue(entry(1));
    forwarder.enqueue(entry(2));
    expect(send).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS - 1);
    expect(send).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(send).toHaveBeenCalledTimes(1);
    expect(send.mock.calls[0][0].map((e: FrontendLogEntry) => e.message)).toEqual(["m1", "m2"]);
    forwarder.stop();
  });

  it("sends at once when the queue reaches the flush threshold", async () => {
    const send = vi.fn(async (_batch: FrontendLogEntry[]) => ({ accepted: 0, dropped: 0 }));
    const forwarder = createLogForwarder({ send });
    for (let i = 0; i < FORWARD_FLUSH_AT; i += 1) forwarder.enqueue(entry(i));
    await vi.advanceTimersByTimeAsync(0);
    expect(send).toHaveBeenCalledTimes(1);
    expect(send.mock.calls[0][0]).toHaveLength(FORWARD_FLUSH_AT);
    forwarder.stop();
  });

  it("never sends more than the backend cap in one call and keeps one call in flight", async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => (release = resolve));
    const send = vi.fn(async (_batch: FrontendLogEntry[]) => {
      await gate;
      return { accepted: 0, dropped: 0 };
    });
    const forwarder = createLogForwarder({ send, queueMax: 500, flushAt: 1000, maxBatch: 1000 });
    for (let i = 0; i < MAX_FORWARD_BATCH + 20; i += 1) forwarder.enqueue(entry(i));
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS * 3);
    expect(send).toHaveBeenCalledTimes(1);
    expect(send.mock.calls[0][0]).toHaveLength(MAX_FORWARD_BATCH);
    release();
    await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS);
    expect(send).toHaveBeenCalledTimes(2);
    expect(send.mock.calls[1][0]).toHaveLength(20);
    forwarder.stop();
  });
});

describe("createLogForwarder bounds and failure", () => {
  it("bounds the queue and reports what it dropped as one info entry in the next batch", async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => (release = resolve));
    const batches: FrontendLogEntry[][] = [];
    const send = vi.fn(async (batch: FrontendLogEntry[]) => {
      batches.push(batch);
      if (batches.length === 1) await gate;
      return { accepted: batch.length, dropped: 0 };
    });
    const forwarder = createLogForwarder({ send, flushAt: 1 });
    forwarder.enqueue(entry(0)); // goes in flight and blocks
    await vi.advanceTimersByTimeAsync(0);
    for (let i = 1; i <= FORWARD_QUEUE_MAX + 7; i += 1) forwarder.enqueue(entry(i));
    expect(forwarder.pendingDropped()).toBe(7);
    release();
    await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS);
    const second = batches[1];
    const summaries = second.filter((e) => e.source === FORWARD_SUMMARY_SOURCE);
    expect(summaries).toHaveLength(1);
    expect(summaries[0].level).toBe("info");
    expect(summaries[0].message).toContain("7 frontend log entries");
    expect(second).toHaveLength(MAX_FORWARD_BATCH);
    expect(forwarder.pendingDropped()).toBe(0);
    forwarder.stop();
  });

  it("swallows a failed send, counts the loss and reports it once later", async () => {
    const send = vi
      .fn<(batch: FrontendLogEntry[]) => Promise<{ accepted: number; dropped: number }>>()
      .mockRejectedValueOnce(new Error("backend gone"))
      .mockResolvedValue({ accepted: 1, dropped: 0 });
    const forwarder = createLogForwarder({ send });
    forwarder.enqueue(entry(1));
    forwarder.enqueue(entry(2));
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS);
    expect(send).toHaveBeenCalledTimes(1);
    expect(forwarder.pendingDropped()).toBe(2);
    forwarder.enqueue(entry(3));
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS);
    const batch = send.mock.calls[1][0];
    expect(batch.map((e) => e.source)).toEqual([FORWARD_SUMMARY_SOURCE, "ui"]);
    expect(batch[0].message).toContain("2 frontend log entries");
    forwarder.stop();
  });

  it("counts what the backend itself dropped", async () => {
    const send = vi.fn(async (_batch: FrontendLogEntry[]) => ({ accepted: 1, dropped: 4 }));
    const forwarder = createLogForwarder({ send });
    forwarder.enqueue(entry(1));
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS);
    expect(forwarder.pendingDropped()).toBe(4);
    forwarder.stop();
  });

  it("stops sending after stop", async () => {
    const send = vi.fn(async (_batch: FrontendLogEntry[]) => ({ accepted: 0, dropped: 0 }));
    const forwarder = createLogForwarder({ send });
    forwarder.enqueue(entry(1));
    forwarder.stop();
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS * 2);
    expect(send).not.toHaveBeenCalled();
  });
});

describe("installLogForwarding", () => {
  it("forwards warnings and errors with the backend's levels", async () => {
    const send = vi.fn(async (_batch: FrontendLogEntry[]) => ({ accepted: 2, dropped: 0 }));
    const store = createDiagnostics({ storage: null });
    const stop = installLogForwarding(store, { enabled: true, send });
    store.error("ipc", "boom");
    store.warn("ui", "careful");
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS);
    const sent = send.mock.calls[0][0] as FrontendLogEntry[];
    expect(sent.map((e) => [e.level, e.source, e.message])).toEqual([
      ["error", "ipc", "boom"],
      ["warn", "ui", "careful"],
    ]);
    stop();
  });

  it("forwards each occurrence of a repeat even though the ring coalesces them", async () => {
    const send = vi.fn(async (_batch: FrontendLogEntry[]) => ({ accepted: 3, dropped: 0 }));
    const store = createDiagnostics({ storage: null });
    const stop = installLogForwarding(store, { enabled: true, send });
    store.error("ipc", "same");
    store.error("ipc", "same");
    store.error("ipc", "same");
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS);
    expect(send.mock.calls[0][0]).toHaveLength(3);
    stop();
  });

  it("does not re-forward entries restored from the previous session", async () => {
    const storage = memoryStorage();
    const first = createDiagnostics({ storage });
    first.error("ipc", "old failure");
    first.flush();

    const send = vi.fn(async (_batch: FrontendLogEntry[]) => ({ accepted: 1, dropped: 0 }));
    const second = createDiagnostics({ storage });
    const stop = installLogForwarding(second, { enabled: true, send });
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS * 3);
    expect(send).not.toHaveBeenCalled();
    second.error("ipc", "new failure");
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS);
    expect(send).toHaveBeenCalledTimes(1);
    expect((send.mock.calls[0][0] as FrontendLogEntry[]).map((e) => e.message)).toEqual(["new failure"]);
    stop();
  });

  it("never records its own failure as a diagnostic", async () => {
    const send = vi.fn(async (_batch: FrontendLogEntry[]) => {
      throw new Error("log command refused");
    });
    const store = createDiagnostics({ storage: null });
    const seen: number[] = [];
    store.subscribe((entries) => seen.push(entries.length));
    const stop = installLogForwarding(store, { enabled: true, send });
    store.error("ipc", "boom");
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS * 5);
    expect(send).toHaveBeenCalledTimes(1);
    let finalEntries = 0;
    store.subscribe((entries) => (finalEntries = entries.length))();
    expect(finalEntries).toBe(1);
    stop();
  });

  it("is inert outside the Tauri runtime", async () => {
    const send = vi.fn(async (_batch: FrontendLogEntry[]) => ({ accepted: 0, dropped: 0 }));
    const store = createDiagnostics({ storage: null });
    // No `enabled` override: the vitest node environment has no Tauri window.
    const stop = installLogForwarding(store, { send });
    store.error("ipc", "boom");
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS * 3);
    expect(send).not.toHaveBeenCalled();
    stop();
  });

  it("stops listening when uninstalled", async () => {
    const send = vi.fn(async (_batch: FrontendLogEntry[]) => ({ accepted: 0, dropped: 0 }));
    const store = createDiagnostics({ storage: null });
    const stop = installLogForwarding(store, { enabled: true, send });
    stop();
    store.error("ipc", "after");
    await vi.advanceTimersByTimeAsync(FORWARD_FLUSH_MS * 2);
    expect(send).not.toHaveBeenCalled();
  });
});

describe("toLogEntry", () => {
  it("redacts the message and bounds the source", () => {
    const out = toLogEntry({
      severity: "warning",
      source: "x".repeat(200),
      message: "token=ghp_abcdefghijklmnopqrstuvwxyz0123456789 failed",
      at: 5,
    });
    expect(out.level).toBe("warn");
    expect(out.source).toHaveLength(MAX_SOURCE_CHARS);
    expect(out.message).not.toContain("ghp_abcdefghijklmnopqrstuvwxyz0123456789");
    expect(out.at_ms).toBe(5);
  });
});

describe("DiagnosticsStore.onRecord", () => {
  it("survives a throwing listener and keeps recording", () => {
    const store = createDiagnostics({ storage: null });
    store.onRecord(() => {
      throw new Error("listener bug");
    });
    const heard = vi.fn();
    store.onRecord(heard);
    store.error("ipc", "boom");
    expect(heard).toHaveBeenCalledTimes(1);
    let count = 0;
    store.subscribe((entries) => (count = entries.length))();
    expect(count).toBe(1);
  });
});
