import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
const listeners = new Map<string, Array<(event: { payload: unknown }) => void>>();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (event: string, cb: (event: { payload: unknown }) => void) => {
    const list = listeners.get(event) ?? [];
    list.push(cb);
    listeners.set(event, list);
    return () => {
      const curr = listeners.get(event) ?? [];
      listeners.set(
        event,
        curr.filter((fn) => fn !== cb),
      );
    };
  }),
}));

import { relayReviewDispatchToMain, reviewCommentsStore } from "./reviewComments";
import { hashDiffContent, viewedFilesStore } from "./viewedFiles";

function createMemoryStorage() {
  const map = new Map<string, string>();
  return {
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => {
      map.set(key, value);
    },
    removeItem: (key: string) => {
      map.delete(key);
    },
    clear: () => {
      map.clear();
    },
    key: (i: number) => [...map.keys()][i] ?? null,
    get length() {
      return map.size;
    },
  };
}

describe("Tauri SQLite IPC & event sync for local reviews", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    listeners.clear();
    Object.defineProperty(globalThis, "window", {
      value: { __TAURI_INTERNALS__: {} },
      configurable: true,
    });
    Object.defineProperty(globalThis, "localStorage", {
      value: createMemoryStorage(),
      configurable: true,
    });
    reviewCommentsStore.disposeForTest();
    viewedFilesStore.reloadForTest();
  });

  afterEach(() => {
    reviewCommentsStore.disposeForTest();
    viewedFilesStore.reloadForTest();
    delete (globalThis as Record<string, unknown>).window;
  });

  it("syncs review comments from SQLite and refreshes live on review-comments-changed events", async () => {
    const scope = "diff:/repo/app\u0000\u0000";
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_review_comments_list") {
        return [
          {
            id: "c-1",
            repo_path: "/repo/app",
            scope_key: scope,
            file_path: "src/index.ts",
            start_line: 12,
            end_line: 12,
            side: "new",
            snippet: "+ foo()",
            note: "Initial note",
            resolved: false,
            created_at: 100,
            updated_at: 100,
          },
        ];
      }
      return null;
    });

    const synced = await reviewCommentsStore.syncScope("/repo/app", scope);
    expect(synced).toHaveLength(1);
    expect(synced[0].note).toBe("Initial note");

    // Simulate another window or MCP resolving the comment and broadcasting event.
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_review_comments_list") {
        return [
          {
            id: "c-1",
            repo_path: "/repo/app",
            scope_key: scope,
            file_path: "src/index.ts",
            start_line: 12,
            end_line: 12,
            side: "new",
            snippet: "+ foo()",
            note: "Initial note",
            resolved: true,
            created_at: 100,
            updated_at: 200,
          },
        ];
      }
      return null;
    });

    const handlers = listeners.get("review-comments-changed") ?? [];
    expect(handlers.length).toBeGreaterThan(0);
    for (const h of handlers) {
      h({ payload: { repoPath: null, scopeKey: null, kind: "all", source: "external" } });
    }
    await new Promise((r) => setTimeout(r, 0));

    expect(reviewCommentsStore.forScope(scope)[0].resolved).toBe(true);
  });

  it("migrates legacy localStorage viewed files into SQLite on first syncScope", async () => {
    const scope = "/repo/app\u0000\u0000\u00000";
    globalThis.localStorage.setItem(
      "waylode.diff.viewed-files.v1",
      JSON.stringify({ [scope]: ["src/legacy.ts"] }),
    );
    viewedFilesStore.reloadForTest();

    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_viewed_files_set") return null;
      if (cmd === "cmd_viewed_files_list") {
        return [
          {
            repo_path: "/repo/app",
            scope_key: scope,
            file_path: "src/legacy.ts",
            content_hash: "",
            viewed_at: 123,
          },
        ];
      }
      return null;
    });

    const set = await viewedFilesStore.syncScope("/repo/app", scope);
    expect(set.has("src/legacy.ts")).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith("cmd_viewed_files_set", {
      repoPath: "/repo/app",
      scopeKey: scope,
      filePath: "src/legacy.ts",
      contentHash: "",
      viewed: true,
    });
    // Legacy key for that scope should be cleared from localStorage after migration.
    const remaining = JSON.parse(
      globalThis.localStorage.getItem("waylode.diff.viewed-files.v1") ?? "{}",
    );
    expect(remaining[scope]).toBeUndefined();

    // Backfill hash then invalidate on edit.
    const h1 = hashDiffContent("v1");
    const h2 = hashDiffContent("v2");
    viewedFilesStore.reconcileHashes(scope, new Map([["src/legacy.ts", h1]]), "/repo/app");
    expect(viewedFilesStore.getHash(scope, "src/legacy.ts")).toBe(h1);
    viewedFilesStore.reconcileHashes(scope, new Map([["src/legacy.ts", h2]]), "/repo/app");
    expect(viewedFilesStore.getSet(scope).has("src/legacy.ts")).toBe(false);
  });

  it("relays popout dispatch requests to the main window via cmd_review_dispatch_to_main", async () => {
    invokeMock.mockResolvedValue(true);
    const ok = await relayReviewDispatchToMain("/repo/app", "terminal", "Please fix L12", "/repo/app");
    expect(ok).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith("cmd_review_dispatch_to_main", {
      repoPath: "/repo/app",
      target: "terminal",
      text: "Please fix L12",
      checkout: "/repo/app",
    });
  });
});
