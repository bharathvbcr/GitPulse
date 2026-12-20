// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { IpcError } from "../ipc/invoke";
import { createMutationRunner, MUTATION_NOT_TRUSTED, type MutationRunnerDeps } from "./mutationRunner";
import type { RepoSession } from "./storeTypes";

const session = { id: "tab-1", path: "/repo", generation: 1, hasHydrated: true, operation: { operation: null, probeFailed: false } } as unknown as RepoSession;

function runner(requestTrust?: MutationRunnerDeps["requestTrust"]) {
  const applied: Array<Partial<RepoSession>> = [];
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
    markEchoSuccess: () => {},
    replayDroppedEchoes: () => {},
    ...(requestTrust ? { requestTrust } : {}),
  };
  return { run: createMutationRunner(deps).runMutating, applied, refresh };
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
