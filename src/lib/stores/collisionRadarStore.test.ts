import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  COLLISION_RADAR_UPDATED_EVENT,
  createCollisionRadarStore,
} from "./collisionRadarStore";
import type { CollisionRadarSnapshot } from "../insights/types";

function makeSnapshot(repoPath: string, generation: number, scanning = false): CollisionRadarSnapshot {
  return {
    repo_path: repoPath,
    generation,
    scanning,
    updated_at_ms: 1_700_000_000_000 + generation,
    risk: {
      ok: true,
      error: "",
      overlapping_files: 1,
      worktrees_involved: 2,
      scanned_worktrees: 2,
      unscanned_worktrees: 0,
      failed_worktrees: 0,
      truncated: false,
      shared_worktree_files: 0,
      shared_worktrees: [],
      sessions_ok: true,
      sessions_error: "",
      items: [
        {
          path: "src-tauri/src/insights/entity_collision.rs",
          worktrees: [
            { path: "/repo/wt-a", branch: "feat/radar", agent_kind: "claude-code" },
            { path: "/repo/wt-b", branch: "fix/hunks", agent_kind: "codex" },
          ],
          entity: {
            path: "src-tauri/src/insights/entity_collision.rs",
            kind: "shared_symbol",
            reason: "shared symbol classify_parties",
            shared_symbols: ["classify_parties"],
            merge_base: "0cbecaf1234567890",
            source: "ast",
          },
        },
      ],
      file_claims: [
        {
          source: "declared",
          session_id: "claude-code",
          path: "src-tauri/src/insights/entity_collision.rs",
          worktree: "/repo/wt-a",
          ts_ms: Date.now() - 120_000,
        },
      ],
      local_blast: [
        {
          source_file: "src-tauri/src/insights/entity_collision.rs",
          target_file: "src-tauri/src/commands/intel.rs",
          target_symbol: "classify_parties",
          caller_symbol: "cmd_collision_risk",
          confidence_bps: 9500,
        },
      ],
    },
  };
}

describe("collisionRadarStore", () => {
  it("opens the drawer, pulls state, and applies streaming collision-radar-updated events", async () => {
    const ref: { handler: ((event: { payload: CollisionRadarSnapshot }) => void) | null } = {
      handler: null,
    };
    const fetchState = vi.fn().mockResolvedValue(makeSnapshot("/repo-a", 1, true));
    const listenEvent = vi.fn().mockImplementation(async (event, handler) => {
      expect(event).toBe(COLLISION_RADAR_UPDATED_EVENT);
      ref.handler = handler;
      return () => {};
    });

    const store = createCollisionRadarStore({ fetchState, listenEvent });
    store.openDrawer("/repo-a", "src-tauri/src/insights/entity_collision.rs");

    await vi.waitFor(() => {
      expect(get(store).snapshot?.generation).toBe(1);
    });
    expect(get(store).open).toBe(true);
    expect(get(store).loading).toBe(true);
    expect(get(store).selectedPath).toBe("src-tauri/src/insights/entity_collision.rs");

    ref.handler?.({ payload: makeSnapshot("/repo-a", 2, false) });
    expect(get(store).snapshot?.generation).toBe(2);
    expect(get(store).loading).toBe(false);
  });

  it("clears stale drawer state and ignores stale events when switching repositories", async () => {
    const ref: { handler: ((event: { payload: CollisionRadarSnapshot }) => void) | null } = {
      handler: null,
    };
    const fetchState = vi
      .fn()
      .mockResolvedValueOnce(makeSnapshot("/repo-a", 1, false))
      .mockResolvedValueOnce(makeSnapshot("/repo-b", 2, false));
    const listenEvent = vi.fn().mockImplementation(async (_event, handler) => {
      ref.handler = handler;
      return () => {};
    });

    const store = createCollisionRadarStore({ fetchState, listenEvent });
    store.openDrawer("/repo-a");
    await vi.waitFor(() => expect(get(store).snapshot?.repo_path).toBe("/repo-a"));

    store.syncRepo("/repo-b");
    expect(get(store).repoPath).toBe("/repo-b");
    expect(get(store).snapshot).toBeNull();

    // Late event from repo-a must be ignored cleanly.
    ref.handler?.({ payload: makeSnapshot("/repo-a", 99, false) });
    expect(get(store).snapshot).toBeNull();

    await vi.waitFor(() => expect(get(store).snapshot?.repo_path).toBe("/repo-b"));
  });
});
