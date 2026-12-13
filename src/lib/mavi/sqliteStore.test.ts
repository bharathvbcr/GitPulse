/**
 * SQLite-backed MaviStore behavior: one-time localStorage migration, pagination,
 * archive/restore, offline history hydration (including SSH threads), sharing
 * context from stopped threads, summarizing by threadKey, and FTS5 search.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  MaviEntry,
  MaviSearchHit,
  MaviSummary,
  MaviThreadHistoryPage,
  MaviThreadRecord,
  MaviThreadUpsert,
  MaviThreadsPage,
  MaviWorkSummary,
  SummarizeRequest,
} from "./types";
import { THREADS_MIGRATED_KEY, THREADS_STORAGE_KEY } from "./threads";

const host = vi.hoisted(() => ({
  threads: [] as MaviThreadRecord[],
  upserted: [] as MaviThreadUpsert[],
  archivedCalls: [] as { key: string; archived: boolean }[],
  deletedKeys: [] as string[],
  historyByKey: new Map<string, MaviThreadHistoryPage>(),
  searchHits: [] as MaviSearchHit[],
  summarizeRequests: [] as SummarizeRequest[],
  live: [] as MaviSummary[],
  listCalls: [] as { archived?: boolean; limit?: number; offset?: number }[],
}));

vi.mock("./client", () => ({
  MAVI_MODES: [],
  onMaviEvents: async () => () => {},
  onMaviStatus: async () => () => {},
  maviClient: {
    list: vi.fn(async () => host.live),
    start: vi.fn(async () => {
      throw new Error("unexpected start");
    }),
    events: vi.fn(async () => ({ entries: [], summary: null })),
    send: vi.fn(async () => 1),
    answer: vi.fn(async () => {}),
    setMode: vi.fn(async () => null),
    interrupt: vi.fn(async () => {}),
    stop: vi.fn(async () => {}),
    threadsList: vi.fn(async (req?: { archived?: boolean; limit?: number; offset?: number }): Promise<MaviThreadsPage> => {
      host.listCalls.push(req ?? {});
      const wantArchived = req?.archived ?? false;
      const active = host.threads.filter((t) => !t.archived);
      const archived = host.threads.filter((t) => t.archived);
      const pool = wantArchived ? archived : active;
      const offset = req?.offset ?? 0;
      const limit = req?.limit ?? 50;
      const slice = pool.slice(offset, offset + limit);
      return {
        records: slice,
        total: pool.length,
        hasMore: offset + slice.length < pool.length,
        activeCount: active.length,
        archivedCount: archived.length,
      };
    }),
    threadsUpsert: vi.fn(async (records: MaviThreadUpsert[]) => {
      host.upserted.push(...records);
      for (const r of records) {
        if (!host.threads.some((t) => t.key === r.key)) {
          host.threads.push({
            key: r.key,
            conversationId: r.conversationId ?? null,
            backend: r.backend ?? "claude",
            target: r.target,
            title: r.title,
            mode: r.mode,
            model: r.model ?? null,
            createdAt: r.createdAt,
            lastActivityAt: r.lastActivityAt,
            seenAt: r.seenAt,
            movedToTerminalAt: r.movedToTerminalAt ?? null,
            archived: r.archived ?? false,
            turns: r.turns ?? 0,
            touched: [...(r.touched ?? [])],
            entriesPruned: false,
            workSummary: r.workSummary ?? null,
          });
        }
      }
      return records.length;
    }),
    threadHistory: vi.fn(async (key: string): Promise<MaviThreadHistoryPage> => {
      return (
        host.historyByKey.get(key) ?? {
          threadKey: key,
          entries: [],
          total: 0,
          nextSeq: 0,
          hasMore: false,
          entriesPruned: false,
          source: "none",
        }
      );
    }),
    threadSearch: vi.fn(async (): Promise<MaviSearchHit[]> => host.searchHits),
    threadArchive: vi.fn(async (key: string, archived: boolean): Promise<MaviThreadRecord> => {
      host.archivedCalls.push({ key, archived });
      const row = host.threads.find((t) => t.key === key)!;
      (row as { archived: boolean }).archived = archived;
      return { ...row };
    }),
    threadDelete: vi.fn(async (key: string) => {
      host.deletedKeys.push(key);
      host.threads = host.threads.filter((t) => t.key !== key);
    }),
    summarize: vi.fn(async (req: SummarizeRequest): Promise<MaviWorkSummary> => {
      host.summarizeRequests.push(req);
      return {
        text: "Persisted summary",
        model: "haiku",
        engine: "claude",
        elapsedMs: 12,
        truncated: false,
        warnings: [],
      };
    }),
  },
}));

vi.mock("./childTabs.svelte", () => ({
  childTabs: { forget: () => {} },
  closeThreadChildren: vi.fn(async () => ({ closed: 0, skippedProtected: 0 })),
}));

class MemoryStorage {
  map = new Map<string, string>();
  getItem(key: string) {
    return this.map.get(key) ?? null;
  }
  setItem(key: string, value: string) {
    this.map.set(key, value);
  }
  removeItem(key: string) {
    this.map.delete(key);
  }
}

const threadRow = (key: string, extra: Partial<MaviThreadRecord> = {}): MaviThreadRecord => ({
  key,
  conversationId: null,
  backend: "claude",
  target: { kind: "local", root: "/work/repo" },
  title: `Thread ${key}`,
  mode: "ask",
  model: null,
  createdAt: 1000,
  lastActivityAt: 2000,
  seenAt: 2000,
  movedToTerminalAt: null,
  archived: false,
  turns: 2,
  touched: ["src/auth.rs"],
  entriesPruned: false,
  ...extra,
});

const entry = (seq: number, value: unknown): MaviEntry => ({
  seq,
  line: JSON.stringify(value),
});

let storage: MemoryStorage;

beforeEach(() => {
  vi.resetModules();
  host.threads = [];
  host.upserted = [];
  host.archivedCalls = [];
  host.deletedKeys = [];
  host.historyByKey.clear();
  host.searchHits = [];
  host.summarizeRequests = [];
  host.live = [];
  host.listCalls = [];
  storage = new MemoryStorage();
  vi.stubGlobal("localStorage", storage);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

async function freshStore() {
  const mod = await import("./store.svelte");
  return mod.maviStore;
}

describe("SQLite-backed MaviStore", () => {
  it("performs one-time localStorage migration into SQLite and sets the migrated flag", async () => {
    storage.setItem(
      THREADS_STORAGE_KEY,
      JSON.stringify([
        {
          key: "legacy-1",
          sessionId: null,
          title: "Legacy thread",
          target: { kind: "local", root: "/work/legacy" },
          mode: "ask",
          model: null,
          conversationId: null,
          createdAt: 10,
          lastActivityAt: 20,
          seenAt: 20,
          movedToTerminalAt: null,
        },
      ]),
    );

    const store = await freshStore();
    await store.init();

    expect(host.upserted.map((u) => u.key)).toEqual(["legacy-1"]);
    expect(storage.getItem(THREADS_MIGRATED_KEY)).toBe("1");
    expect(store.records.map((t) => t.key)).toEqual(["legacy-1"]);
  });

  it("loads archived threads, archives/restores, and deletes from SQLite", async () => {
    host.threads = [
      threadRow("a1", { lastActivityAt: 5000 }),
      threadRow("a2", { lastActivityAt: 4000 }),
      threadRow("arch1", { archived: true, lastActivityAt: 3000 }),
    ];

    const store = await freshStore();
    await store.init();

    expect(store.activeCount).toBe(2);
    expect(store.archivedCount).toBe(1);
    expect(store.records.filter((r) => !r.archived).map((t) => t.key)).toEqual(["a1", "a2"]);

    await store.loadArchived();
    expect(store.records.filter((r) => r.archived).map((t) => t.key)).toEqual(["arch1"]);

    await store.setArchived("a2", true);
    expect(host.archivedCalls).toEqual([{ key: "a2", archived: true }]);
    expect(store.activeCount).toBe(1);
    expect(store.archivedCount).toBe(2);
    expect(store.record("a2")?.archived).toBe(true);

    store.forget("a1");
    expect(host.deletedKeys).toEqual(["a1"]);
    expect(store.records.map((t) => t.key)).not.toContain("a1");
  });

  it("hydrates stopped SSH thread history from SQLite and enables shareContext + summarize by threadKey", async () => {
    host.threads = [
      threadRow("ssh-1", {
        target: { kind: "ssh", host: "gpu", dir: "~/ml" },
        title: "Investigate GPU OOM",
        touched: ["train.py"],
      }),
      threadRow("local-2", {
        target: { kind: "local", root: "/work/repo" },
        title: "Follow-up fix",
      }),
    ];
    host.historyByKey.set("ssh-1", {
      threadKey: "ssh-1",
      entries: [
        entry(1, { type: "user", message: { role: "user", content: "Why did CUDA OOM on batch 64?" } }),
        entry(2, {
          type: "assistant",
          message: { role: "assistant", content: [{ type: "text", text: "Gradient checkpointing was disabled in train.py." }] },
        }),
      ],
      total: 2,
      nextSeq: 2,
      hasMore: false,
      entriesPruned: false,
      source: "sqlite",
    });

    const store = await freshStore();
    await store.init();
    await store.open("ssh-1");

    expect(store.timelines["ssh-1"]?.items.length).toBeGreaterThan(0);
    expect(store.historySources["ssh-1"]).toBe("sqlite");

    // Share context from stopped SSH thread into local-2
    const shareResult = await store.shareContext("ssh-1", "local-2");
    expect(shareResult.ok).toBe(true);
    expect(store.sharedContext["local-2"]).toHaveLength(1);
    expect(store.sharedContext["local-2"]![0]!.fromTitle).toBe("Investigate GPU OOM");

    // Summarize stopped thread passes threadKey
    const summary = await store.summarize("ssh-1");
    expect(summary?.text).toBe("Persisted summary");
    expect(host.summarizeRequests[0]?.threadKey).toBe("ssh-1");
  });

  it("runs FTS5 search and jumps to the matched thread and turn", async () => {
    host.threads = [threadRow("t-hit", { title: "Auth token refresh" })];
    host.historyByKey.set("t-hit", {
      threadKey: "t-hit",
      entries: [
        entry(1, { type: "user", message: { role: "user", content: "Check auth token refresh" } }),
        entry(2, {
          type: "assistant",
          message: { role: "assistant", content: [{ type: "text", text: "Fixed token expiry skew." }] },
        }),
      ],
      total: 2,
      nextSeq: 2,
      hasMore: false,
      entriesPruned: false,
      source: "sqlite",
    });
    host.searchHits = [
      {
        threadKey: "t-hit",
        title: "Auth token refresh",
        target: { kind: "local", root: "/work/repo" },
        backend: "claude",
        archived: false,
        turn: 1,
        snippet: "Fixed «token» expiry skew.",
        lastActivityAt: 2000,
        matchedAtMs: 2000,
        score: -1.5,
      },
    ];

    const store = await freshStore();
    await store.init();
    const hits = await store.searchThreads("token");
    expect(hits).toHaveLength(1);
    expect(hits[0]!.snippet).toContain("«token»");

    await store.openSearchHit(hits[0]!);
    expect(store.openKey).toBe("t-hit");
    expect(store.highlightedTurn["t-hit"]?.turn).toBe(1);
  });
});
