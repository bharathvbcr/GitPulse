// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import type { CollisionRisk } from "./types";

type Listener = (event: { payload: unknown }) => void;
const listen = vi.hoisted(() => vi.fn<(event: string, handler: Listener) => Promise<() => void>>());
vi.mock("@tauri-apps/api/event", () => ({ listen }));
vi.mock("../platform", async (original) => ({
  ...(await original<typeof import("../platform")>()),
  isTauri: () => true,
}));

const risk: CollisionRisk = {
  ok: true,
  error: "",
  overlapping_files: 0,
  worktrees_involved: 1,
  scanned_worktrees: 1,
  unscanned_worktrees: 0,
  failed_worktrees: 0,
  truncated: false,
  shared_worktree_files: 0,
  shared_worktrees: [],
  sessions_ok: true,
  sessions_error: "",
  items: [],
};

beforeEach(() => {
  vi.resetModules();
  listen.mockReset();
});

describe("subscribeCollisionRisk", () => {
  it("shares one listener in the window and lets go of it with the last subscriber", async () => {
    const { COLLISION_RISK_UPDATED_EVENT, subscribeCollisionRisk } = await import("./collisionEvents");
    const unlisten = vi.fn();
    listen.mockResolvedValue(unlisten);
    const mine = vi.fn();
    const other = vi.fn();
    const stops = [subscribeCollisionRisk("/work/repo", mine), subscribeCollisionRisk("/work/other", other)];
    expect(listen.mock.calls.map(([event]) => event)).toEqual([COLLISION_RISK_UPDATED_EVENT]);
    await listen.mock.results[0].value;
    await Promise.resolve();
    listen.mock.calls[0][1]({ payload: { repo_path: "/work/repo", risk } });
    expect(mine).toHaveBeenCalledExactlyOnceWith(risk);
    expect(other).not.toHaveBeenCalled();
    stops[0]();
    expect(unlisten).not.toHaveBeenCalled();
    stops[1]();
    expect(unlisten).toHaveBeenCalledOnce();
  });

  it("tries again with the next subscriber when the listener could not be registered", async () => {
    const { subscribeCollisionRisk } = await import("./collisionEvents");
    listen.mockRejectedValueOnce(new Error("no event bridge")).mockResolvedValue(() => {});
    const first = vi.fn();
    subscribeCollisionRisk("/work/repo", first);
    await vi.waitFor(() => {
      const stop = subscribeCollisionRisk("/work/other", vi.fn());
      stop();
      expect(listen).toHaveBeenCalledTimes(2);
    });
    // The first subscriber was kept, so it is served now.
    listen.mock.calls[1][1]({ payload: { repo_path: "/work/repo", risk } });
    expect(first).toHaveBeenCalledExactlyOnceWith(risk);
  });
});
