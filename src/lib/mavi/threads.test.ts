import { describe, expect, it } from "vitest";
import {
  canonicalLocalRoot,
  ownedMaviWorktreeOf,
  disambiguatedTargetLabels,
  readThreadRecords,
  STATUS_LABEL,
  statusTone,
  targetGroupKey,
  targetLabel,
  THREADS_STORAGE_KEY,
  threadStatus,
  titleFrom,
  writeThreadRecords,
  type ThreadRecord,
} from "./threads";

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

  it("persists positive costUsd and drops invalid or non-positive spend", () => {
    const storage = new MemoryStorage();
    writeThreadRecords(storage, [
      record("kept", { costUsd: 0.0042 }),
      record("zero", { costUsd: 0 }),
      record("neg", { costUsd: -1 }),
    ]);
    const loaded = readThreadRecords(storage);
    expect(loaded.find((r) => r.key === "kept")?.costUsd).toBeCloseTo(0.0042, 6);
    expect(loaded.find((r) => r.key === "zero")?.costUsd).toBeUndefined();
    expect(loaded.find((r) => r.key === "neg")?.costUsd).toBeUndefined();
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
        // A session id the host never issues, a blank conversation id, and
        // missing fields: kept as a record, with those fields cleared.
        { key: "loose", target: { kind: "ssh", host: "gpu", dir: "~/x" }, sessionId: "s1", conversationId: "   ", title: 7 },
      ]),
    );
    expect(readThreadRecords(storage)).toEqual([
      {
        key: "loose",
        sessionId: null,
        title: "Untitled thread",
        backend: "claude",
        target: { kind: "ssh", host: "gpu", dir: "~/x" },
        mode: "ask",
        model: null,
        harnessId: "claude",
        conversationId: null,
        createdAt: 0,
        lastActivityAt: 0,
        seenAt: 0,
        movedToTerminalAt: null,
      },
    ]);
  });

  it("persists Codex and ACP backends with non-UUID conversation ids", () => {
    const storage = new MemoryStorage();
    storage.setItem(
      THREADS_STORAGE_KEY,
      JSON.stringify([
        {
          key: "codex-1",
          backend: "codex",
          target: { kind: "ssh", host: "gpu", dir: "~/repo" },
          conversationId: "thr-codex-42",
          title: "Codex SSH",
        },
        {
          key: "acp-1",
          backend: "acp",
          launcherId: "opencode",
          launcherLabel: "OpenCode",
          target: { kind: "local", root: "/code/app" },
          conversationId: "sess:acp-99",
          title: "OpenCode local",
        },
      ]),
    );
    const records = readThreadRecords(storage);
    expect(records).toHaveLength(2);
    expect(records[0]).toMatchObject({
      key: "codex-1",
      backend: "codex",
      conversationId: "thr-codex-42",
    });
    expect(records[1]).toMatchObject({
      key: "acp-1",
      backend: "acp",
      launcherId: "opencode",
      launcherLabel: "OpenCode",
      conversationId: "sess:acp-99",
    });
  });

  it("preserves opaque non-UUID conversation IDs and backend/launcherId metadata", () => {
    const storage = new MemoryStorage();
    writeThreadRecords(storage, [
      record("codex-thread", {
        backend: "codex",
        conversationId: "thr_codex_01abc",
        lastActivityAt: 20,
      }),
      record("acp-thread", {
        backend: "acp",
        launcherId: "opencode",
        conversationId: "acp-session-99",
        lastActivityAt: 10,
      }),
    ]);
    const read = readThreadRecords(storage);
    expect(read.map((r) => ({ key: r.key, backend: r.backend, launcherId: r.launcherId, conversationId: r.conversationId }))).toEqual([
      { key: "codex-thread", backend: "codex", launcherId: undefined, conversationId: "thr_codex_01abc" },
      { key: "acp-thread", backend: "acp", launcherId: "opencode", conversationId: "acp-session-99" },
    ]);
  });

  it("preserves harnessId, backend, and launcherId for Codex and custom ACP threads", () => {
    const storage = new MemoryStorage();
    writeThreadRecords(storage, [
      record("codex-1", { harnessId: "codex", backend: "codex", launcherId: null, lastActivityAt: 5 }),
      record("acp-1", { harnessId: "acp:cursor", backend: "acp", launcherId: "cursor", lastActivityAt: 9 }),
    ]);
    const loaded = readThreadRecords(storage);
    expect(loaded[0]).toMatchObject({
      key: "acp-1",
      harnessId: "acp:cursor",
      backend: "acp",
      launcherId: "cursor",
    });
    expect(loaded[1]).toMatchObject({
      key: "codex-1",
      harnessId: "codex",
      backend: "codex",
    });
    // Non-ACP threads carry no launcher id.
    expect(loaded[1].launcherId ?? null).toBeNull();
  });

  it("persists valid effort levels and drops unrecognized ones", () => {
    const storage = new MemoryStorage();
    writeThreadRecords(storage, [record("valid", { effort: "high" })]);
    expect(readThreadRecords(storage)[0]?.effort).toBe("high");

    storage.setItem(
      THREADS_STORAGE_KEY,
      JSON.stringify([
        { key: "bad-effort", target: { kind: "local", root: "/r" }, effort: "turbo" },
      ]),
    );
    expect(readThreadRecords(storage)[0]?.effort).toBeUndefined();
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

  it("persists worktree ownership metadata and rejects incomplete ownedByMavi records", () => {
    const storage = new MemoryStorage();
    writeThreadRecords(storage, [
      record("owned", {
        target: { kind: "local", root: "/code/app.wt-fix" },
        parentRepo: "/code/app",
        worktreePath: "/code/app.wt-fix",
        branch: "mavi/fix-1234",
        ownedByMavi: true,
      }),
      record("incomplete", {
        target: { kind: "local", root: "/code/app" },
        ownedByMavi: true,
      }),
      record("ssh-owned", {
        target: { kind: "ssh", host: "gpu", dir: "~/app" },
        parentRepo: "/code/app",
        worktreePath: "/code/app.wt-ssh",
        branch: "mavi/ssh-1234",
        ownedByMavi: true,
      }),
    ]);

    const loaded = readThreadRecords(storage);
    const owned = loaded.find((r) => r.key === "owned")!;
    const incomplete = loaded.find((r) => r.key === "incomplete")!;
    const sshOwned = loaded.find((r) => r.key === "ssh-owned")!;

    expect(owned.ownedByMavi).toBe(true);
    expect(owned.parentRepo).toBe("/code/app");
    expect(owned.worktreePath).toBe("/code/app.wt-fix");
    expect(owned.branch).toBe("mavi/fix-1234");
    expect(ownedMaviWorktreeOf(owned)).toEqual({
      parentRepo: "/code/app",
      worktreePath: "/code/app.wt-fix",
      branch: "mavi/fix-1234",
    });

    expect(incomplete.ownedByMavi).toBeUndefined();
    expect(ownedMaviWorktreeOf(incomplete)).toBeNull();
    expect(sshOwned.ownedByMavi).toBeUndefined();
    expect(ownedMaviWorktreeOf(sshOwned)).toBeNull();
  });

  it("persists valid effort levels and drops unknown ones", () => {
    const storage = new MemoryStorage();
    writeThreadRecords(storage, [
      record("with-effort", { effort: "xhigh", lastActivityAt: 10 }),
      record("bad-effort", { effort: "turbo" as never, lastActivityAt: 5 }),
    ]);
    const read = readThreadRecords(storage);
    expect(read[0]!.effort).toBe("xhigh");
    expect(read[1]!.effort).toBeUndefined();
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
    expect(
      ["needs_you", "rate_limited", "working", "background", "failed", "review", "done", "idle", "not_running"].map((s) =>
        statusTone(s as never),
      ),
    ).toEqual([
      "warn",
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

  it("canonicalizes local roots and disambiguates colliding target basenames", () => {
    expect(canonicalLocalRoot("/work/alpha/app///")).toBe("/work/alpha/app");
    expect(canonicalLocalRoot("C:\\work\\alpha\\app\\")).toBe("C:\\work\\alpha\\app");

    const t1 = { kind: "local" as const, root: "/work/alpha/app/" };
    const t2 = { kind: "local" as const, root: "/work/alpha/app" };
    const t3 = { kind: "local" as const, root: "/work/beta/app" };
    const t4 = { kind: "local" as const, root: "/work/beta/api" };
    expect(targetGroupKey(t1)).toBe(targetGroupKey(t2));
    expect(targetGroupKey(t1)).not.toBe(targetGroupKey(t3));

    const labels = disambiguatedTargetLabels([t1, t2, t3, t4]);
    expect(labels.get(targetGroupKey(t1))).toBe("alpha/app");
    expect(labels.get(targetGroupKey(t3))).toBe("beta/app");
    expect(labels.get(targetGroupKey(t4))).toBe("api");
  });

  it("marks a thread needs_you when child tabs are waiting", () => {
    const rec = record("t1", { sessionId: "mavi-1" });
    const idleSummary = {
      id: "mavi-1",
      backend: "claude" as const,
      target: rec.target,
      mode: "ask" as const,
      model: null,
      phase: "idle" as const,
      conversation_id: null,
      pending: 0,
      turns: 1,
      cost_usd: 0,
      touched: [],
      background_tasks: 0,
      started_at_ms: 1,
      last_activity_ms: 1,
      exit: null,
      exit_ok: true,
      last_turn: null,
    };
    expect(threadStatus(rec, idleSummary, null, true, 0)).toBe("idle");
    expect(threadStatus(rec, idleSummary, null, true, 2)).toBe("needs_you");
    expect(threadStatus(rec, { ...idleSummary, phase: "working" }, null, true, 1)).toBe("needs_you");
  });

  it("maps reconnecting phase to reconnecting status with warn tone", () => {
    const status = threadStatus(
      { seenAt: 0 },
      { phase: "reconnecting", last_activity_ms: 10, background_tasks: 0, exit_ok: false },
      null,
      false,
    );
    expect(status).toBe("reconnecting");
    expect(STATUS_LABEL[status]).toBe("Reconnecting");
    expect(statusTone(status)).toBe("warn");
  });
});
