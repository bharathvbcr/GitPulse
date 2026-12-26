// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cancelPrompt, completePrompt, promptState } from "../stores/modalStore";
import { repoStore } from "../stores/repoStore";
import { confirmForcePush, planForcePush, type ForcePushBranch } from "./forcePush";

const branch = (patch: Partial<ForcePushBranch> = {}): ForcePushBranch => ({
  name: "feat/login",
  is_remote: false,
  is_default: false,
  is_gone: false,
  upstream: "origin/feat/login",
  behind_count: 2,
  ...patch,
});
const target = { tabId: "t1", path: "/r/a" };

afterEach(() => {
  cancelPrompt();
  vi.restoreAllMocks();
});

describe("planForcePush", () => {
  it("names the remote and the branch, also when either has a slash", () => {
    expect(planForcePush(branch())).toEqual({ ok: true, remote: "origin", branch: "feat/login" });
    expect(planForcePush(branch({ upstream: "team/fork/feat/login" }))).toEqual({
      ok: true,
      remote: "team/fork",
      branch: "feat/login",
    });
  });

  it.each([
    ["no branch", null, "local branch"],
    ["a remote-tracking ref", branch({ is_remote: true }), "local branch"],
    ["the default branch", branch({ name: "develop", upstream: "origin/develop", is_default: true }), "protected"],
    ["main", branch({ name: "main", upstream: "origin/main" }), "protected"],
    ["master", branch({ name: "master", upstream: "origin/master" }), "protected"],
    ["an unpublished branch", branch({ upstream: null }), "no branch on a remote"],
    ["a branch whose upstream was deleted", branch({ is_gone: true }), "no branch on a remote"],
    ["an upstream of another name", branch({ upstream: "origin/other" }), "another name"],
    ["nothing to replace", branch({ behind_count: 0 }), "plain push"],
  ])("refuses %s", (_what, value, why) => {
    const plan = planForcePush(value);
    expect(plan.ok).toBe(false);
    expect((plan as { reason: string }).reason).toContain(why);
  });
});

describe("confirmForcePush", () => {
  it("asks first, then sends the lease push with an explicit remote, branch and repository", async () => {
    const push = vi.spyOn(repoStore, "push").mockResolvedValue({ ok: true });
    const running = confirmForcePush(branch(), target);
    const asked = get(promptState)!.options;
    expect(asked).toMatchObject({ mode: "confirm", destructive: true, title: "Force push feat/login?" });
    expect(asked.message).toContain("replaces origin/feat/login");
    expect(asked.message).toContain("2 commits");
    expect(push).not.toHaveBeenCalled();
    completePrompt(true);
    expect(await running).toEqual({ ok: true });
    expect(push).toHaveBeenCalledExactlyOnceWith("origin", "feat/login", true, target);
  });

  it("pushes nothing when the person cancels", async () => {
    const push = vi.spyOn(repoStore, "push").mockResolvedValue({ ok: true });
    const running = confirmForcePush(branch(), target);
    cancelPrompt();
    expect(await running).toBeNull();
    expect(push).not.toHaveBeenCalled();
  });

  it("answers a refusal without asking", async () => {
    const push = vi.spyOn(repoStore, "push").mockResolvedValue({ ok: true });
    const outcome = await confirmForcePush(branch({ name: "main", upstream: "origin/main" }), target);
    expect(outcome).toMatchObject({ ok: false, surfaced: false });
    expect(get(promptState)).toBeNull();
    expect(push).not.toHaveBeenCalled();
  });

  it("takes the open repository before the question, not after it", async () => {
    const push = vi.spyOn(repoStore, "push").mockResolvedValue({ ok: true });
    const capture = vi.spyOn(repoStore, "captureTarget").mockReturnValue(target);
    const running = confirmForcePush(branch());
    capture.mockReturnValue({ tabId: "t2", path: "/r/b" });
    completePrompt(true);
    await running;
    expect(push).toHaveBeenCalledWith("origin", "feat/login", true, target);
  });
});
