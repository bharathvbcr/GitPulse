import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  ACTIVE_LAYOUT_STORAGE_KEY,
  LAYOUT_CHANGED_EVENT,
  createLayoutEngineStore,
} from "./layoutEngineStore";
import type { LayoutDocument, RepoLayoutPreview } from "./types";

function memoryStorage() {
  const map = new Map<string, string>();
  return {
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => {
      map.set(k, v);
    },
    removeItem: (k: string) => {
      map.delete(k);
    },
  };
}

const STRUCTURAL_DOC: LayoutDocument = {
  schema: "waylode-layout/1",
  name: "Dual Review",
  description: "Diff and Agents side by side",
  root: {
    type: "split",
    direction: "horizontal",
    ratio: 0.6,
    first: { type: "pane", id: "diff-1", kind: "diff", title: "Diff" },
    second: { type: "pane", id: "agents-1", kind: "agents", title: "Agents" },
  },
};

const EXEC_DOC: LayoutDocument = {
  schema: "waylode-layout/1",
  name: "Agent Dev Split",
  root: {
    type: "split",
    direction: "vertical",
    ratio: 0.5,
    first: { type: "pane", id: "agent-1", kind: "terminal", agent: "claude" },
    second: { type: "pane", id: "tests", kind: "terminal", command: ["cargo", "test"] },
  },
};

describe("layoutEngineStore IPC and consent pipeline", () => {
  it("lists user and repo layouts via cmd_list_layouts and applies structural layouts directly", async () => {
    const storage = memoryStorage();
    const invoke = vi.fn(async (cmd: string) => {
      if (cmd === "cmd_list_layouts") {
        return {
          user_layouts: [{ file: "dual.json", layout: STRUCTURAL_DOC, has_executable: false }],
          repo_preview: null,
        };
      }
      if (cmd === "cmd_apply_layout") {
        return { layout: STRUCTURAL_DOC, verdict: { status: "allowed_structural" } };
      }
      throw new Error(`unexpected cmd ${cmd}`);
    });

    const store = createLayoutEngineStore({
      invoke: invoke as unknown as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>,
      storage,
      isDesktop: () => false,
    });
    await store.refresh("/repo/demo");
    expect(invoke).toHaveBeenCalledWith("cmd_list_layouts", { repoPath: "/repo/demo" });
    expect(get(store).userLayouts).toHaveLength(1);

    await store.applyLayout("user", "Dual Review", "/repo/demo");
    expect(invoke).toHaveBeenCalledWith("cmd_apply_layout", {
      source: "user",
      layoutName: "Dual Review",
      repoPath: "/repo/demo",
    });
    expect(get(store).activeLayout?.name).toBe("Dual Review");
    expect(get(store).activeLayoutRef).toEqual({ source: "user", name: "Dual Review" });
    expect(storage.getItem(ACTIVE_LAYOUT_STORAGE_KEY)).toContain("Dual Review");
  });

  it("opens consent dialog on RequiresConsent and approves byte-for-byte before applying", async () => {
    const storage = memoryStorage();
    const raw = JSON.stringify(EXEC_DOC);
    const preview: RepoLayoutPreview = {
      file: ".gitpulse/layouts.json",
      sha256: "abc123",
      content: raw,
      layouts: [EXEC_DOC],
      has_executable: true,
      approved: false,
    };

    let approved = false;
    const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_apply_layout") {
        if (!approved) {
          return {
            layout: EXEC_DOC,
            verdict: {
              status: "requires_consent",
              sha256: "abc123",
              reason: "Human consent required",
              actions: [{ pane_id: "tests", argv: ["cargo", "test"], agent: null }],
            },
          };
        }
        return {
          layout: EXEC_DOC,
          verdict: {
            status: "allowed_approved",
            sha256: "abc123",
            actions: [{ pane_id: "tests", argv: ["cargo", "test"], agent: null }],
          },
        };
      }
      if (cmd === "cmd_preview_repo_layouts") {
        return { ...preview, approved };
      }
      if (cmd === "cmd_approve_repo_layout") {
        expect(args).toEqual({ repoPath: "/repo/demo", content: raw });
        approved = true;
        return "abc123";
      }
      if (cmd === "cmd_list_layouts") {
        return { user_layouts: [], repo_preview: { ...preview, approved } };
      }
      throw new Error(`unexpected cmd ${cmd}`);
    });

    const store = createLayoutEngineStore({
      invoke: invoke as unknown as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>,
      storage,
      isDesktop: () => false,
    });
    await store.applyLayout("repo", "Agent Dev Split", "/repo/demo");
    expect(get(store).activeLayout).toBeNull();
    expect(get(store).pendingConsent?.sha256).toBe("abc123");
    expect(get(store).pendingConsent?.content).toBe(raw);

    await store.approveAndApplyPending();
    expect(get(store).pendingConsent).toBeNull();
    expect(get(store).activeLayout?.name).toBe("Agent Dev Split");
  });

  it("refreshes when waylode:layout-changed Tauri event fires", async () => {
    const handlers = new Map<string, (e: { payload: unknown }) => void>();
    const invoke = vi.fn(async () => ({ user_layouts: [], repo_preview: null }));
    const listenFn = vi.fn(async (event: string, cb: (e: { payload: unknown }) => void) => {
      handlers.set(event, cb);
      return () => handlers.delete(event);
    });

    createLayoutEngineStore({
      invoke: invoke as unknown as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>,
      storage: memoryStorage(),
      isDesktop: () => true,
      listenFn,
    });

    expect(listenFn).toHaveBeenCalledWith(LAYOUT_CHANGED_EVENT, expect.any(Function));
    handlers.get(LAYOUT_CHANGED_EVENT)?.({ payload: { kind: "applied" } });
    await Promise.resolve();
    expect(invoke).toHaveBeenCalledWith("cmd_list_layouts", { repoPath: null });
  });
});
