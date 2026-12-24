// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { IpcError } from "../ipc/invoke";
import { createMutationRunner, MUTATION_NOT_TRUSTED, type MutationRunnerDeps } from "./mutationRunner";
import type { RepoSession } from "./storeTypes";

const session = { id: "tab-1", path: "/repo", generation: 1, hasHydrated: true, operation: { operation: null, probeFailed: false } } as unknown as RepoSession;

function runner(requestTrust?: MutationRunnerDeps["requestTrust"]) {
  const applied: Array<Partial<RepoSession>> = [];
  const echoes: string[] = [];
  const replayed: string[] = [];
  const refresh = vi.fn(async () => {});
  const deps: MutationRunnerDeps = {
    activeSession: () => session,
    sessionById: () => session,
    activeId: () => session.id,
    resolveTarget: () => session,
    applyToSession: (_id, _generation, patch) => {
      applied.push(patch);
      return true;
    },
    refresh,
    selectFileDiff: async () => {},
    markEchoSuccess: (path) => void echoes.push(path),
    replayDroppedEchoes: (path) => void replayed.push(path),
    ...(requestTrust ? { requestTrust } : {}),
  };
  return { run: createMutationRunner(deps).runMutating, applied, refresh, echoes, replayed };
}

const refusal = () =>
  new IpcError("repository_trust_required", "REPOSITORY_TRUST_REQUIRED: Open /repo in Waylode and trust it", { path: "/repo" });

// A repository that opened as inert reads fine and refuses the writes that run
// its code. The refusal names the app the person is already in, so the way
// forward is the trust prompt, and the action runs again once it is approved.
describe("a mutation the backend refuses because the repository is not trusted", () => {
  it("asks for trust and runs the action once more when it is approved", async () => {
    const requestTrust = vi.fn(async (path: string) => path);
    const { run, refresh } = runner(requestTrust);
    const action = vi.fn().mockRejectedValueOnce(refusal()).mockResolvedValueOnce(undefined);
    await expect(run("stage", "a.txt", action)).resolves.toMatchObject({ ok: true });
    expect(requestTrust).toHaveBeenCalledWith("/repo");
    expect(action).toHaveBeenCalledTimes(2);
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it("runs nothing and says so when the person declines, keeping the refusal's kind", async () => {
    const { run, applied } = runner(vi.fn(async () => null));
    const action = vi.fn().mockRejectedValue(refusal());
    const outcome = await run("commit", "msg", action);
    expect(outcome).toMatchObject({ ok: false, error: MUTATION_NOT_TRUSTED });
    expect(action).toHaveBeenCalledTimes(1);
    expect((outcome as { cause?: IpcError }).cause?.kind).toBe("repository_trust_required");
    // The tab's reads still work, so it is not marked as one that must be trusted to open.
    expect(applied.every((patch) => !("trustRequired" in patch))).toBe(true);
  });

  it("asks once: a refusal that comes back after the approval is reported, not asked about again", async () => {
    const requestTrust = vi.fn(async (path: string) => path);
    const { run } = runner(requestTrust);
    const action = vi.fn().mockRejectedValue(refusal());
    const outcome = await run("stage", "a.txt", action);
    expect(outcome.ok).toBe(false);
    expect(requestTrust).toHaveBeenCalledTimes(1);
    expect(action).toHaveBeenCalledTimes(2);
  });

  it("asks about the checkout the refusal names", async () => {
    const requestTrust = vi.fn(async (path: string) => path);
    const { run } = runner(requestTrust);
    const action = vi
      .fn()
      .mockRejectedValueOnce(new IpcError("repository_trust_required", "refused", { path: "/repo/sub" }))
      .mockResolvedValueOnce(undefined);
    await run("stage", "a.txt", action);
    expect(requestTrust).toHaveBeenCalledWith("/repo/sub");
  });

  it("asks about the acting tab's own checkout when the refusal names another repository", async () => {
    const requestTrust = vi.fn(async (path: string) => path);
    const { run } = runner(requestTrust);
    const action = vi
      .fn()
      .mockRejectedValueOnce(new IpcError("repository_trust_required", "refused", { path: "/other" }))
      .mockResolvedValueOnce(undefined);
    await run("stage", "a.txt", action);
    expect(requestTrust).toHaveBeenCalledTimes(1);
    expect(requestTrust).toHaveBeenCalledWith("/repo");
  });

  it("does not ask for any other failure, including one that only says the same words", async () => {
    const requestTrust = vi.fn(async (path: string) => path);
    const { run } = runner(requestTrust);
    for (const error of [new IpcError("unclassified", "REPOSITORY_TRUST_REQUIRED: Open /repo"), new Error("REPOSITORY_TRUST_REQUIRED")]) {
      const outcome = await run("stage", "a.txt", vi.fn().mockRejectedValue(error));
      expect(outcome.ok).toBe(false);
    }
    expect(requestTrust).not.toHaveBeenCalled();
  });

  it("reports the refusal unchanged when nothing can ask", async () => {
    const { run } = runner();
    const outcome = await run("stage", "a.txt", vi.fn().mockRejectedValue(refusal()));
    expect(outcome).toMatchObject({ ok: false });
    expect((outcome as { error: string }).error).toContain("REPOSITORY_TRUST_REQUIRED");
  });
});

// The explorer over another worktree names the checkout it shows. The tab in
// front is a different repository, and the same relative path there is a
// different file, so nothing about that tab may decide where the write goes.
describe("a mutation given an explicit checkout", () => {
  it("runs there, not in the active tab's repository, and leaves that tab alone", async () => {
    const { run, refresh, applied, echoes, replayed } = runner();
    const action = vi.fn(async (_path: string) => ({ left_behind: false }));
    const outcome = await run("delete", "a.txt", action, { target: null, repoPath: "/repo-wt" });
    expect(outcome).toMatchObject({ ok: true, output: { left_behind: false } });
    expect(action.mock.calls).toEqual([["/repo-wt"]]);
    expect(refresh).not.toHaveBeenCalled();
    expect(applied).toEqual([]);
    // Not refreshed here, so its watcher's events are not muted as an echo.
    expect(echoes).toEqual([]);
    expect(replayed).toEqual(["/repo-wt"]);
  });

  it("wins over a target that names another repository", async () => {
    const { run } = runner();
    const action = vi.fn(async (_path: string) => undefined);
    await run("move", "a → b", action, { target: { tabId: "tab-1", path: "/repo" }, repoPath: "/repo-wt" });
    expect(action.mock.calls).toEqual([["/repo-wt"]]);
  });

  it("returns a failure unsurfaced and files it on no session", async () => {
    const { run, applied } = runner();
    const outcome = await run("delete", "a.txt", async () => { throw new Error("boom"); }, { repoPath: "/repo-wt" });
    expect(outcome).toMatchObject({ ok: false, surfaced: false });
    expect(outcome.error).toContain("boom");
    expect(applied).toEqual([]);
  });

  it("asks for trust of the explicit checkout", async () => {
    const requestTrust = vi.fn(async (path: string) => path);
    const { run } = runner(requestTrust);
    const action = vi
      .fn()
      .mockRejectedValueOnce(new IpcError("repository_trust_required", "refused", { path: "/repo-wt" }))
      .mockResolvedValueOnce(undefined);
    await expect(run("create", "a.txt", action, { repoPath: "/repo-wt" })).resolves.toMatchObject({ ok: true });
    expect(requestTrust).toHaveBeenCalledWith("/repo-wt");
  });

  it("is ignored when blank: a null target is still refused", async () => {
    const { run } = runner();
    const action = vi.fn();
    await expect(run("delete", "a.txt", action, { target: null, repoPath: null })).resolves.toMatchObject({ ok: false, refused: true });
    await expect(run("delete", "a.txt", action, { target: null, repoPath: "  " })).resolves.toMatchObject({ ok: false, refused: true });
    expect(action).not.toHaveBeenCalled();
  });
});
