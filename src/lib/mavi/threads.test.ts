// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { MAX_THREAD_RECORDS, readThreadRecords, statusTone, targetLabel, THREADS_STORAGE_KEY, titleFrom, writeThreadRecords, type ThreadRecord } from "./threads";

class MemoryStorage {
  map = new Map<string, string>();
  getItem(key: string) {
    return this.map.get(key) ?? null;
  }
  setItem(key: string, value: string) {
    this.map.set(key, value);
  }
}

const UUID = "0d235a3d-03cf-44a9-ad04-effb59321456";

const record = (key: string, extra: Partial<ThreadRecord> = {}): ThreadRecord => ({
  key,
  sessionId: "mavi-1",
  title: "Fix it",
  target: { kind: "local", root: "/r" },
  mode: "ask",
  model: null,
  conversationId: UUID,
  createdAt: 1,
  lastActivityAt: 1,
  seenAt: 1,
  movedToTerminalAt: null,
  ...extra,
});

describe("thread records in storage", () => {
  it("round-trip, newest first", () => {
    const storage = new MemoryStorage();
    writeThreadRecords(storage, [record("old", { lastActivityAt: 1 }), record("new", { lastActivityAt: 9 })]);
    expect(readThreadRecords(storage).map((r) => r.key)).toEqual(["new", "old"]);
  });

  it("drops unusable records and fields rather than repairing them", () => {
    const storage = new MemoryStorage();
    storage.setItem(
      THREADS_STORAGE_KEY,
      JSON.stringify([
        null,
        { key: 1, target: { kind: "local", root: "/r" } },
        { key: "no-target" },
        { key: "bad-target", target: { kind: "ftp" } },
        // A session id the host never issues, a conversation id that is not a
        // uuid, and missing fields: kept as a record, with those fields cleared.
        { key: "loose", target: { kind: "ssh", host: "gpu", dir: "~/x" }, sessionId: "s1", conversationId: "nope", title: 7 },
      ]),
    );
    expect(readThreadRecords(storage)).toEqual([
      {
        key: "loose",
        sessionId: null,
        title: "Untitled thread",
        target: { kind: "ssh", host: "gpu", dir: "~/x" },
        mode: "ask",
        model: null,
        conversationId: null,
        createdAt: 0,
        lastActivityAt: 0,
        seenAt: 0,
        movedToTerminalAt: null,
      },
    ]);
  });

  it("keeps a known effort level and drops any other", () => {
    const storage = new MemoryStorage();
    writeThreadRecords(storage, [
      record("known", { effort: "xhigh", lastActivityAt: 2 }),
      record("other", { effort: "turbo" as never, lastActivityAt: 1 }),
    ]);
    const [known, other] = readThreadRecords(storage);
    expect(known).toMatchObject({ key: "known", effort: "xhigh" });
    expect(other).not.toHaveProperty("effort");
  });

  it("keeps a Codex or ACP thread's backend, and a launcher only on an ACP thread", () => {
    const storage = new MemoryStorage();
    writeThreadRecords(storage, [
      record("codex", { backend: "codex", launcherId: "stray", lastActivityAt: 4 }),
      record("acp", { backend: "acp", launcherId: "opencode", lastActivityAt: 3 }),
      record("manvi", { backend: "manvi", lastActivityAt: 2.5 }),
      record("claude", { backend: "claude", lastActivityAt: 2 }),
      record("odd", { backend: "other" as never, lastActivityAt: 1 }),
    ]);
    const [codex, acp, manvi, claude, odd] = readThreadRecords(storage);
    expect(codex).toMatchObject({ key: "codex", backend: "codex" });
    expect(codex).not.toHaveProperty("launcherId");
    expect(acp).toMatchObject({ key: "acp", backend: "acp", launcherId: "opencode" });
    // Readable whether or not Manvi threads are turned on.
    expect(manvi).toMatchObject({ key: "manvi", backend: "manvi" });
    expect(claude).not.toHaveProperty("backend");
    // Not kept as Claude Code: resuming it would start a different agent.
    expect(odd).toBeUndefined();
  });

  it("reads nothing from no storage, an empty key, or text that is not a list", () => {
    const storage = new MemoryStorage();
    expect(readThreadRecords(null)).toEqual([]);
    expect(readThreadRecords(storage)).toEqual([]);
    storage.setItem(THREADS_STORAGE_KEY, "{not json");
    expect(readThreadRecords(storage)).toEqual([]);
    storage.setItem(THREADS_STORAGE_KEY, JSON.stringify({ key: "x" }));
    expect(readThreadRecords(storage)).toEqual([]);
    // Writing without storage, or into storage that refuses, does not throw.
    writeThreadRecords(null, [record("a")]);
    writeThreadRecords({ getItem: () => null, setItem: () => { throw new Error("full"); } }, [record("a")]);
  });

  it("retains archived threads beyond 60 stored records", () => {
    const storage = new MemoryStorage();
    const many = Array.from({ length: 75 }, (_, i) =>
      record(`t-${i}`, { lastActivityAt: i + 1, title: `Thread ${i}` }),
    );
    writeThreadRecords(storage, many);
    const loaded = readThreadRecords(storage);
    expect(loaded).toHaveLength(75);
    expect(loaded[0]!.key).toBe("t-74");
    expect(loaded[74]!.key).toBe("t-0");
  });

  it("stays far below what a page may store at its bound, by keeping only the newest work summaries", () => {
    const storage = new MemoryStorage();
    const workSummary = { text: "x".repeat(8000), model: "m", engine: "claude", createdAt: 1 } as const;
    writeThreadRecords(
      storage,
      Array.from({ length: MAX_THREAD_RECORDS }, (_, i) =>
        record(`t-${i}`, { lastActivityAt: i + 1, title: "t".repeat(200), workSummary }),
      ),
    );
    expect(storage.getItem(THREADS_STORAGE_KEY)!.length).toBeLessThan(1_000_000);
    const loaded = readThreadRecords(storage);
    expect(loaded).toHaveLength(MAX_THREAD_RECORDS);
    expect(loaded[0]!.workSummary?.text).toHaveLength(8000);
    expect(loaded.at(-1)!.workSummary).toBeUndefined();
  });

  it("preserves non-UUID external session ids for Codex and Manvi (ACP) threads", () => {
    const storage = new MemoryStorage();
    writeThreadRecords(storage, [
      record("manvi-ext", {
        backend: "acp",
        launcherId: "manvi",
        conversationId: "manvi-sess-20261222-01",
        lastActivityAt: 20,
      }),
      record("codex-ext", {
        backend: "codex",
        conversationId: "rollout_2026_abc123",
        lastActivityAt: 10,
      }),
    ]);
    const loaded = readThreadRecords(storage);
    expect(loaded).toHaveLength(2);
    expect(loaded[0]).toMatchObject({
      key: "manvi-ext",
      backend: "acp",
      launcherId: "manvi",
      conversationId: "manvi-sess-20261222-01",
    });
    expect(loaded[1]).toMatchObject({
      key: "codex-ext",
      backend: "codex",
      conversationId: "rollout_2026_abc123",
    });
  });
});

describe("labels", () => {
  it("titles a thread by its first non-empty line, bounded", () => {
    expect(titleFrom("\n  Fix   the build  \nmore")).toBe("Fix the build");
    expect(titleFrom("   ")).toBe("Untitled thread");
    expect(titleFrom("x".repeat(100))).toHaveLength(64);
  });

  it("names a target by its folder or host and directory", () => {
    expect(targetLabel({ kind: "local", root: "/code/payments/" })).toBe("payments");
    expect(targetLabel({ kind: "local", root: "C:\\code\\app" })).toBe("app");
    expect(targetLabel({ kind: "ssh", host: "gpu", dir: "~/ingest" })).toBe("gpu:~/ingest");
  });

  it("gives every status a tone", () => {
    expect(["needs_you", "working", "background", "failed", "review", "done", "idle", "not_running"].map((s) => statusTone(s as never))).toEqual([
      "warn",
      "accent",
      "accent",
      "danger",
      "ok",
      "ok",
      "muted",
      "muted",
    ]);
  });
});
