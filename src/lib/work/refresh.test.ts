// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { createWorkRefresh, type WorkRefreshObserver } from "./refresh";
import { loadWork, type WorkLoadDeps } from "./load";
import { projectWork, type WorkInputs } from "./projection";
import type { CollisionRisk } from "../insights/types";
import { WORK_TIMEOUT_MS } from "./request";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}
const ok = { ok: true, present: true, detail: "" };
const input: WorkInputs = { leases: [], titles: {}, worktrees: [], bindings: {}, pullRequests: [], runs: [], events: [], grants: [], operations: {}, sources: { tasks: ok, worktrees: ok, github: ok, ledger: ok, grants: ok } };
const projection = projectWork(input);
const risk: CollisionRisk = { ok: true, error: "", overlapping_files: 0, worktrees_involved: 0, scanned_worktrees: 1, unscanned_worktrees: 0, failed_worktrees: 0, truncated: false, shared_worktree_files: 0, shared_worktrees: [], sessions_ok: true, sessions_error: "", items: [] };
function observer(): WorkRefreshObserver { return { projection: vi.fn(), collisions: vi.fn(), finished: vi.fn() }; }
const tick = async () => { for (let i = 0; i < 20; i++) await Promise.resolve(); };
afterEach(() => vi.useRealTimers());

describe("Overview refresh lifecycle", () => {
  it("invokes cmd_work_snapshot without calling cmd_collision_risk and delivers embedded collisions", async () => {
    const called: string[] = [];
    const fakeInvoke = vi.fn(async (cmd: string) => {
      called.push(cmd);
      if (cmd === "cmd_work_snapshot") {
        return {
          tasks: { ok: true, value: { available: false, store_path: "", error: "", leases: [] }, error: null },
          worktrees: { ok: true, value: [], error: null },
          operations: { ok: true, value: { by_path: {}, failed: 0, first_error: null, total_candidates: 0, probed: 0, truncated: false }, error: null },
          bindings: { ok: true, value: { by_path: {}, failed: 0, first_error: null, total_worktrees: 0, looked_up: 0, truncated: false }, error: null },
          scopes: { ok: true, value: { items: [], total_task_ids: 0, requested: 0, truncated: false }, error: null },
          ledger: { ok: true, value: [], error: null },
          grants: { ok: true, value: { available: false, path: "", grants: [], error: "" }, error: null },
          collisions: { ok: true, value: risk, error: null },
          truncation: {
            operations_truncated: false, operations_probed: 0, operations_total: 0,
            bindings_truncated: false, bindings_looked_up: 0, bindings_total: 0,
            titles_truncated: false, titles_loaded: 0, titles_total: 0, ledger_limit: 500,
          },
        };
      }
      if (cmd === "cmd_github_context") {
        return {
          available: false, cli_present: false, host: "", owner: "", repo: "", html_url: "",
          pull_requests: [], prs_truncated: false, issues: [], issues_truncated: false, issues_error: null,
          workflow_runs: [], runs_error: null, runs_truncated: false, releases: [], releases_truncated: false,
          releases_error: null, error: null, warnings: [],
        };
      }
      throw new Error(`unexpected command: ${cmd}`);
    });

    const view = observer();
    const worker = createWorkRefresh({
      load: (repo, deps) => loadWork(repo, { ...deps, invoke: fakeInvoke as never }),
    });
    worker.request("/a", view);
    await tick();

    expect(called).toContain("cmd_work_snapshot");
    expect(called).not.toContain("cmd_collision_risk");
    expect(view.collisions).toHaveBeenCalledWith(risk, null);
    expect(view.finished).toHaveBeenCalledWith(null);
  });

  it("coalesces 10000 updates into one queued refresh", async () => {
    const first = deferred<typeof projection>();
    const load = vi.fn((_repo: string, deps?: WorkLoadDeps) => {
      deps?.onCollisions?.(risk, null);
      return load.mock.calls.length === 1 ? first.promise : Promise.resolve(projection);
    });
    const worker = createWorkRefresh({ load });
    worker.request("/a", observer());
    await tick();
    let last = observer();
    for (let i = 0; i < 10_000; i++) { last = observer(); worker.request("/a", last); }
    expect(load).toHaveBeenCalledTimes(1);
    first.resolve(projection);
    await tick(); await tick();
    expect(load).toHaveBeenCalledTimes(2);
    expect(last.collisions).toHaveBeenCalledWith(risk, null);
    expect(last.finished).toHaveBeenCalledWith(null);
  });

  it("suppresses stale results on switch and retains only the latest requested repository", async () => {
    const first = deferred<typeof projection>();
    const load = vi.fn((_repo: string, deps?: WorkLoadDeps) => {
      if (load.mock.calls.length === 1) return first.promise;
      deps?.onCollisions?.(risk, null);
      return Promise.resolve(projection);
    });
    const worker = createWorkRefresh({ load });
    const old = observer(); const skipped = observer(); const next = observer();
    worker.request("/a", old); await tick();
    worker.request("/b", skipped); worker.request("/c", next);
    first.resolve(projection); await tick(); await tick();
    expect(load.mock.calls.map(call => call[0])).toEqual(["/a", "/c"]);
    expect(old.projection).not.toHaveBeenCalled();
    expect(skipped.projection).not.toHaveBeenCalled();
    expect(next.collisions).toHaveBeenCalledTimes(1);
    expect(next.finished).toHaveBeenCalledWith(null);
  });

  it("cancels publication on close or unmount", async () => {
    const first = deferred<typeof projection>();
    const view = observer();
    const worker = createWorkRefresh({ load: () => first.promise });
    worker.request("/a", view); await tick(); worker.cancel(); first.resolve(projection); await tick();
    expect(view.projection).not.toHaveBeenCalled();
    expect(view.collisions).not.toHaveBeenCalled();
    expect(view.finished).not.toHaveBeenCalled();
  });

  it("settles a hung load and ignores its late answer", async () => {
    vi.useFakeTimers();
    const pending = deferred<typeof projection>(); const view = observer();
    createWorkRefresh({ load: () => pending.promise }).request("/a", view);
    await tick(); await vi.advanceTimersByTimeAsync(WORK_TIMEOUT_MS);
    expect(view.finished).toHaveBeenCalledWith(expect.stringContaining("deadline"));
    pending.resolve(projection); await tick();
    expect(view.projection).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("a switched-away repository's hung load does not hold up the new repository (ft-3b404cb4)", async () => {
    vi.useFakeTimers();
    // A native call that ignores its signal and never answers.
    const load = vi.fn((repo: string) => repo === "/old" ? new Promise<typeof projection>(() => undefined) : Promise.resolve(projection));
    const worker = createWorkRefresh({ load });
    const stale = observer(); const next = observer();
    worker.request("/old", stale); await tick();
    worker.request("/new", next); await tick();
    // No timer advanced: the 20 s deadline of the old call is irrelevant.
    expect(load.mock.calls.map(call => call[0])).toEqual(["/old", "/new"]);
    expect(next.projection).toHaveBeenCalledOnce();
    expect(next.finished).toHaveBeenCalledWith(null);
    expect(stale.projection).not.toHaveBeenCalled();
    expect(stale.finished).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(WORK_TIMEOUT_MS);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("publishes local rows and embedded collisions via onLocal/onCollisions while GitHub overlay is still pending", async () => {
    const full = deferred<typeof projection>();
    const load = vi.fn((_repo: string, deps?: WorkLoadDeps) => {
      deps?.onCollisions?.(risk, null);
      deps?.onLocal?.(projection);
      return full.promise;
    });
    const view = observer();
    createWorkRefresh({ load }).request("/a", view);
    await tick();
    expect(view.projection).toHaveBeenCalledTimes(1);
    expect(view.collisions).toHaveBeenCalledWith(risk, null);
    expect(view.finished).not.toHaveBeenCalled();
    full.resolve(projection);
    await tick();
    expect(view.projection).toHaveBeenCalledTimes(2);
    expect(view.finished).toHaveBeenCalledWith(null);
  });
});
