import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MaviEntry, MaviRewindRequest, MaviSummary } from "./types";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  restoreTurnCheckpoint: vi.fn(),
  restoreTurnCheckpointWithCleanup: vi.fn(),
  restoreTurnCheckpointPaths: vi.fn(),
  rewind: vi.fn(),
  entries: null as null | ((id: string, entries: MaviEntry[]) => void),
  status: null as null | ((summary: MaviSummary) => void),
  nextId: 0,
}));

vi.mock("../ipc/invoke", () => ({ invoke: mocks.invoke }));
vi.mock("../diff/turnCheckpoints", () => ({
  restoreTurnCheckpoint: mocks.restoreTurnCheckpoint,
  restoreTurnCheckpointWithCleanup: mocks.restoreTurnCheckpointWithCleanup,
  restoreTurnCheckpointPaths: mocks.restoreTurnCheckpointPaths,
}));
vi.mock("./childTabs.svelte", () => ({
  childTabs: { forget: () => {} },
  closeThreadChildren: vi.fn(async () => ({ closed: 0, skippedProtected: 0 })),
}));
vi.mock("./client", () => ({
  MAVI_MODES: [],
  onMaviEvents: async (handler: (id: string, entries: MaviEntry[]) => void) => {
    mocks.entries = handler;
    return () => {};
  },
  onMaviStatus: async (handler: (summary: MaviSummary) => void) => {
    mocks.status = handler;
    return () => {};
  },
  maviClient: {
    list: vi.fn(async () => []),
    start: vi.fn(async (req: { repoPath?: string; host?: string; dir?: string; mode: string }) => {
      mocks.nextId += 1;
      const id = `s${mocks.nextId}`;
      return makeSummary(id, {
        target: req.repoPath ? { kind: "local", root: req.repoPath } : { kind: "ssh", host: req.host ?? "h", dir: req.dir ?? "~" },
        mode: req.mode,
      });
    }),
    events: vi.fn(async (id: string) => ({
      entries: [],
      summary: makeSummary(id, { conversation_id: id === "s-replacement" ? null : "conv-1" }),
    })),
    send: vi.fn(async () => 1),
    answer: vi.fn(async () => {}),
    setMode: vi.fn(async (id: string, mode: string) => makeSummary(id, { mode })),
    interrupt: vi.fn(async () => {}),
    stop: vi.fn(async () => {}),
    rewind: mocks.rewind,
  },
}));

function makeSummary(id: string, extra: Record<string, unknown> = {}): MaviSummary {
  return {
    id,
    backend: "claude",
    target: { kind: "local", root: "/repo" },
    mode: "ask",
    model: null,
    phase: "idle",
    conversation_id: "conv-1",
    pending: 0,
    turns: 2,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 1,
    last_activity_ms: 1,
    exit: null,
    exit_ok: true,
    last_turn: null,
    ...extra,
  } as MaviSummary;
}

class MemoryStorage {
  map = new Map<string, string>();
  getItem(k: string) {
    return this.map.get(k) ?? null;
  }
  setItem(k: string, v: string) {
    this.map.set(k, v);
  }
  removeItem(k: string) {
    this.map.delete(k);
  }
}

async function freshStore() {
  vi.resetModules();
  const mod = await import("./store.svelte");
  await mod.maviStore.init();
  return mod;
}

beforeEach(() => {
  vi.stubGlobal("localStorage", new MemoryStorage());
  mocks.nextId = 0;
  mocks.invoke.mockReset();
  mocks.restoreTurnCheckpoint.mockReset();
  mocks.restoreTurnCheckpointWithCleanup.mockReset();
  mocks.restoreTurnCheckpointPaths.mockReset();
  mocks.rewind.mockReset();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("MaviStore rewind & per-file restore", () => {
  it("buildRewindHandoff includes turns up to targetTurn and skips later or rewound turns", async () => {
    const { buildRewindHandoff } = await freshStore();
    const { emptyThread } = await import("./reduce");
    const tl = emptyThread();
    tl.items = [
      { kind: "user", id: "u1", turn: 1, text: "Keep turn 1", at: 1 },
      { kind: "assistant", id: "a1", turn: 1, messageId: "m1", text: "Done turn 1", streaming: false, final: true },
      { kind: "user", id: "u2", turn: 2, text: "Discard turn 2", at: 2 },
    ];
    const handoff = buildRewindHandoff(tl, 1);
    expect(handoff).toContain("rewound to Turn 1");
    expect(handoff).toContain("Keep turn 1");
    expect(handoff).toContain("Done turn 1");
    expect(handoff).not.toContain("Discard turn 2");
  });

  it("revertFile restores a single path from turn_start checkpoint and notifies file listeners", async () => {
    const { maviStore } = await freshStore();
    const key = await maviStore.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "Turn 1" });
    const tl = maviStore.timelines[key]!;
    tl.turn = 1;
    tl.turnCheckpoints[1] = {
      start: { refName: "refs/gitpulse/turns/repo/t1-start", commit: "aaa", omissions: null },
    };
    mocks.restoreTurnCheckpointPaths.mockResolvedValue({
      checkpoint_ref: "refs/gitpulse/turns/repo/t1-start",
      commit: "aaa",
      tree: "ttt",
      restored_paths: ["src/a.ts"],
      removed_paths: [],
      op_snapshot_ref: "refs/gitpulse/ops/10",
      op_snapshot_seq: 10,
      backup_checkpoint_ref: "refs/gitpulse/turns/repo/bak-1",
    });

    const notified: string[] = [];
    maviStore.onFileChanged((_rec, path) => notified.push(path));

    await maviStore.revertFile(key, 1, "src/a.ts");

    expect(mocks.restoreTurnCheckpointPaths).toHaveBeenCalledWith("/repo", "refs/gitpulse/turns/repo/t1-start", ["src/a.ts"]);
    expect(notified).toEqual(["src/a.ts"]);
    expect(tl.items.at(-1)).toMatchObject({
      kind: "rewind",
      mode: "file_revert",
      targetTurn: 1,
      path: "src/a.ts",
      opSnapshotSeq: 10,
      backupCheckpointRef: "refs/gitpulse/turns/repo/bak-1",
    });
  });

  it("rewindTurn in files_only keeps the live session and calls cmd_restore_turn_checkpoint", async () => {
    const { maviStore } = await freshStore();
    const key = await maviStore.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "Turn 1" });
    const origSessionId = maviStore.record(key)!.sessionId;
    const tl = maviStore.timelines[key]!;
    tl.turn = 2;
    tl.turnCheckpoints[1] = {
      end: { refName: "refs/gitpulse/turns/repo/t1-end", commit: "bbb", omissions: null },
    };
    mocks.restoreTurnCheckpoint.mockResolvedValue({
      checkpoint_ref: "refs/gitpulse/turns/repo/t1-end",
      commit: "bbb",
      tree: "ttt",
      branch: "main",
      head_before: "h1",
      head_after: "h1",
      op_snapshot_ref: "refs/gitpulse/ops/11",
      op_snapshot_seq: 11,
      forced: false,
      removed_untracked: [],
      backup_checkpoint_ref: "refs/gitpulse/turns/repo/bak-2",
    });

    await maviStore.rewindTurn(key, { turn: 1, mode: "files_only", removeUntracked: [] });

    expect(mocks.restoreTurnCheckpoint).toHaveBeenCalledWith("/repo", "refs/gitpulse/turns/repo/t1-end");
    expect(mocks.rewind).not.toHaveBeenCalled();
    expect(maviStore.record(key)!.sessionId).toBe(origSessionId);
    expect(tl.items.at(-1)).toMatchObject({ kind: "rewind", mode: "files_only", targetTurn: 1, opSnapshotSeq: 11 });
  });

  it("rewindTurn in files_and_chat replaces session, dims later turns, and supports undoRewind", async () => {
    const { maviStore } = await freshStore();
    const key = await maviStore.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "Turn 1" });
    const tl = maviStore.timelines[key]!;
    tl.turn = 2;
    tl.items.push(
      { kind: "user", id: "u1", turn: 1, text: "Turn 1", at: 1 },
      { kind: "user", id: "u2", turn: 2, text: "Turn 2", at: 2 },
    );
    tl.turnCheckpoints[1] = {
      end: { refName: "refs/gitpulse/turns/repo/t1-end", commit: "bbb", omissions: null },
    };
    mocks.rewind.mockImplementation(async (req: MaviRewindRequest) => {
      expect(req.mode).toBe("files_and_chat");
      expect(req.handoffContext).toContain("Turn 1");
      expect(req.handoffContext).not.toContain("Turn 2");
      return {
        restore: {
          checkpoint_ref: req.checkpointRef,
          commit: "bbb",
          tree: "ttt",
          branch: "main",
          head_before: "h1",
          head_after: "h1",
          op_snapshot_ref: "refs/gitpulse/ops/12",
          op_snapshot_seq: 12,
          forced: false,
          removed_untracked: ["scratch.txt"],
          backup_checkpoint_ref: "refs/gitpulse/turns/repo/bak-3",
        },
        session: makeSummary("s-replacement", { conversation_id: null }),
        mode: "files_and_chat",
      };
    });

    await maviStore.rewindTurn(key, { turn: 1, mode: "files_and_chat", removeUntracked: ["scratch.txt"] });

    expect(maviStore.record(key)!.sessionId).toBe("s-replacement");
    expect(maviStore.record(key)!.conversationId).toBeNull();
    expect(tl.rewoundTurns[2]).toBe(true);
    expect(tl.rewoundTurns[1]).toBeUndefined();
    const rewindItem = tl.items.at(-1)!;
    expect(rewindItem).toMatchObject({ kind: "rewind", mode: "files_and_chat", targetTurn: 1, opSnapshotSeq: 12 });

    // Now undo the rewind.
    mocks.invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_list_op_snapshots") {
        return {
          entries: [{ seq: 12, refs: [{ refname: "refs/heads/main", current_oid: "h1" }] }],
          total: 1,
        };
      }
      if (cmd === "cmd_undo_op_snapshot") {
        return { output: { seq: 12, restored_refs: 1 } };
      }
      return {};
    });
    mocks.restoreTurnCheckpoint.mockResolvedValue({
      checkpoint_ref: "refs/gitpulse/turns/repo/bak-3",
      commit: "ccc",
      tree: "ttt2",
      branch: "main",
      head_before: "h1",
      head_after: "h1",
      op_snapshot_ref: "refs/gitpulse/ops/13",
      op_snapshot_seq: 13,
      forced: false,
    });

    await maviStore.undoRewind(key, rewindItem.id);

    expect(mocks.invoke).toHaveBeenCalledWith("cmd_undo_op_snapshot", expect.objectContaining({ repoPath: "/repo" }));
    expect(mocks.restoreTurnCheckpoint).toHaveBeenCalledWith("/repo", "refs/gitpulse/turns/repo/bak-3");
    expect(rewindItem.kind === "rewind" && rewindItem.undone).toBe(true);
  });

  it("refuses rewind/revert on remote SSH threads and while working or awaiting approval", async () => {
    const { maviStore } = await freshStore();
    const sshKey = await maviStore.create({ target: { kind: "ssh", host: "devbox", dir: "/srv/app" }, mode: "ask", firstMessage: "Hi" });
    await expect(maviStore.rewindTurn(sshKey, { turn: 1, mode: "files_only" })).rejects.toThrow(/local Git threads/i);

    const localKey = await maviStore.create({ target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "Hi" });
    const rec = maviStore.record(localKey)!;
    maviStore.summaries[rec.sessionId!] = makeSummary(rec.sessionId!, { phase: "working" });
    await expect(maviStore.revertFile(localKey, 1, "src/a.ts")).rejects.toThrow(/Wait for the current turn/i);
  });
});
