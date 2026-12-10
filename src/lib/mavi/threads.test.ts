import { describe, expect, it } from "vitest";
import { backendLabel, readThreadRecords, statusTone, targetLabel, THREADS_STORAGE_KEY, titleFrom, writeThreadRecords, type ThreadRecord } from "./threads";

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
        backend: "claude",
        conversationId: null,
        createdAt: 0,
        lastActivityAt: 0,
        seenAt: 0,
        movedToTerminalAt: null,
      },
    ]);
  });

  it("defaults missing backend to claude and round-trips codex and acp records", () => {
    const storage = new MemoryStorage();
    storage.setItem(
      THREADS_STORAGE_KEY,
      JSON.stringify([
        {
          key: "legacy",
          sessionId: null,
          title: "Old thread",
          target: { kind: "local", root: "/r" },
          mode: "ask",
          model: null,
          conversationId: UUID,
          createdAt: 1,
          lastActivityAt: 1,
          seenAt: 1,
          movedToTerminalAt: null,
        },
        {
          key: "codex-1",
          sessionId: null,
          title: "Codex run",
          target: { kind: "local", root: "/r" },
          mode: "edit",
          model: "o3",
          backend: "codex",
          conversationId: "thr-codex-99",
          createdAt: 2,
          lastActivityAt: 2,
          seenAt: 2,
          movedToTerminalAt: null,
        },
        {
          key: "acp-1",
          sessionId: null,
          title: "ACP run",
          target: { kind: "local", root: "/r" },
          mode: "inspect",
          model: null,
          backend: "acp",
          launcherId: "opencode",
          conversationId: "acp_session:42",
          createdAt: 3,
          lastActivityAt: 3,
          seenAt: 3,
          movedToTerminalAt: null,
        },
        {
          key: "acp-bad-id",
          sessionId: null,
          title: "Bad launcher id",
          target: { kind: "local", root: "/r" },
          mode: "ask",
          model: null,
          backend: "acp",
          launcherId: "bad id!",
          conversationId: "has spaces",
          createdAt: 4,
          lastActivityAt: 4,
          seenAt: 4,
          movedToTerminalAt: null,
        },
      ]),
    );
    const records = readThreadRecords(storage);
    const byKey = Object.fromEntries(records.map((r) => [r.key, r]));
    expect(byKey.legacy?.backend).toBe("claude");
    expect(byKey.legacy?.launcherId).toBeUndefined();
    expect(byKey["codex-1"]).toMatchObject({ backend: "codex", conversationId: "thr-codex-99" });
    expect(byKey["codex-1"]?.launcherId).toBeUndefined();
    expect(byKey["acp-1"]).toMatchObject({ backend: "acp", launcherId: "opencode", conversationId: "acp_session:42" });
    expect(byKey["acp-bad-id"]?.backend).toBe("acp");
    expect(byKey["acp-bad-id"]?.launcherId).toBeUndefined();
    expect(byKey["acp-bad-id"]?.conversationId).toBeNull();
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

  it("labels backends concisely or verbosely", () => {
    expect(backendLabel(undefined)).toBe("Claude");
    expect(backendLabel("claude", undefined, true)).toBe("Claude Code");
    expect(backendLabel("codex")).toBe("Codex");
    expect(backendLabel("acp")).toBe("ACP");
    expect(backendLabel("acp", "opencode")).toBe("ACP");
    expect(backendLabel("acp", "opencode", true)).toBe("ACP · opencode");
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
