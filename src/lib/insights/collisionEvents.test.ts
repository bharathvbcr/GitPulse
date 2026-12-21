// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  COLLISION_RISK_UPDATED_EVENT,
  createCollisionEventBus,
} from "./collisionEvents";
import type { CollisionRisk } from "./types";

const SAMPLE_RISK: CollisionRisk = {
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
      path: "src/shared.ts",
      worktrees: [
        { path: "/repo", branch: "main", agent_kind: "" },
        { path: "/repo-wt-1", branch: "feat/a", agent_kind: "claude" },
      ],
    },
  ],
};

describe("collision-risk-updated event bus", () => {
  it("routes backend-pushed collision updates to matching repository subscribers with a single listener", async () => {
    let handler: ((event: { payload: unknown }) => void) | null = null;
    const unlisten = vi.fn();
    const listenFn = vi.fn(async (eventName: string, cb: (event: { payload: unknown }) => void) => {
      expect(eventName).toBe(COLLISION_RISK_UPDATED_EVENT);
      handler = cb;
      return unlisten;
    });

    const bus = createCollisionEventBus(listenFn as never, () => true);
    const onRepoA = vi.fn();
    const onRepoB = vi.fn();

    const stopA = bus.subscribe("/tmp/repo-a", onRepoA);
    const stopB = bus.subscribe("/tmp/repo-b", onRepoB);
    await Promise.resolve();

    expect(listenFn).toHaveBeenCalledTimes(1);
    expect(handler).not.toBeNull();

    handler!({ payload: { repo_path: "/tmp/repo-a", risk: SAMPLE_RISK } });
    expect(onRepoA).toHaveBeenCalledTimes(1);
    expect(onRepoA).toHaveBeenCalledWith(SAMPLE_RISK);
    expect(onRepoB).not.toHaveBeenCalled();

    // Malformed payloads are ignored instead of poisoning dock state.
    handler!({ payload: { repo_path: "/tmp/repo-a", risk: { ...SAMPLE_RISK, scanned_worktrees: NaN } } });
    expect(onRepoA).toHaveBeenCalledTimes(1);

    stopA();
    expect(unlisten).not.toHaveBeenCalled();
    stopB();
    expect(unlisten).toHaveBeenCalledTimes(1);
  });
});
