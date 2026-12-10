import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cancelPrompt, completePrompt, promptState } from "../stores/modalStore";
import { repoStore } from "../stores/repoStore";
import type { BranchInfo } from "./types";
import {
  buildBatchForcePushConfirmOptions,
  buildForcePushConfirmOptions,
  confirmAndForcePush,
  confirmForcePushBranches,
} from "./forcePush";

function makeBranch(partial: Partial<BranchInfo> & Pick<BranchInfo, "name">): BranchInfo {
  return {
    is_current: false,
    is_remote: false,
    tip_commit_id: "abc1234",
    ahead_count: 0,
    behind_count: 0,
    is_default: false,
    is_gone: false,
    last_commit_timestamp: 1,
    last_author: "Ada",
    last_summary: "feat: work",
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    additions: 0,
    deletions: 0,
    files_changed: 0,
    ...partial,
  };
}

afterEach(() => {
  cancelPrompt();
  vi.restoreAllMocks();
});

describe("buildForcePushConfirmOptions", () => {
  it("builds a destructive prompt naming the target branch and upstream", () => {
    const opts = buildForcePushConfirmOptions({
      branchName: "feat/rebase-ui",
      upstream: "origin/feat/rebase-ui",
      isDefault: false,
    });
    expect(opts.destructive).toBe(true);
    expect(opts.title).toContain("feat/rebase-ui");
    expect(opts.message).toContain("feat/rebase-ui");
    expect(opts.message).toContain("origin/feat/rebase-ui");
    expect(opts.message).toContain("--force-with-lease --force-if-includes");
    expect(opts.message).not.toContain("default branch");
    expect(opts.confirmLabel).toBe("Force push with lease");
  });

  it("warns explicitly when the target branch is the repository default branch", () => {
    const opts = buildForcePushConfirmOptions({
      branchName: "main",
      upstream: "origin/main",
      isDefault: true,
    });
    expect(opts.destructive).toBe(true);
    expect(opts.title).toContain("default branch");
    expect(opts.title).toContain("main");
    expect(opts.message).toContain("repository default branch");
    expect(opts.confirmLabel).toBe("Force push default branch");
  });
});

describe("buildBatchForcePushConfirmOptions", () => {
  it("delegates single-branch batches to the single-branch prompt", () => {
    const opts = buildBatchForcePushConfirmOptions(
      ["feat/one"],
      [makeBranch({ name: "feat/one", upstream: "origin/feat/one" })],
    );
    expect(opts.destructive).toBe(true);
    expect(opts.title).toBe('Force push "feat/one"?');
    expect(opts.message).toContain("origin/feat/one");
  });

  it("lists every target branch and warns when any branch is the default branch", () => {
    const opts = buildBatchForcePushConfirmOptions(
      ["main", "feat/two"],
      [
        makeBranch({ name: "main", is_default: true }),
        makeBranch({ name: "feat/two", is_default: false }),
      ],
    );
    expect(opts.destructive).toBe(true);
    expect(opts.title).toContain("default branch");
    expect(opts.message).toContain("main");
    expect(opts.message).toContain("feat/two");
    expect(opts.message).toContain("repository default branch");
  });
});

describe("confirmAndForcePush", () => {
  it("opens PromptModal with destructive: true and calls repoStore.push with force = true on confirm", async () => {
    const target = { tabId: "tab-1", path: "/repo" };
    vi.spyOn(repoStore, "captureTarget").mockReturnValue(target);
    const push = vi.spyOn(repoStore, "push").mockResolvedValue({ ok: true });

    const pending = confirmAndForcePush({
      branch: "feat/amended",
      upstream: "origin/feat/amended",
      isDefault: false,
    });

    const prompt = get(promptState);
    expect(prompt?.options.mode).toBe("confirm");
    if (prompt?.options.mode === "confirm") {
      expect(prompt.options.destructive).toBe(true);
      expect(prompt.options.title).toContain("feat/amended");
      expect(prompt.options.message).toContain("origin/feat/amended");
    }

    completePrompt(true);
    const outcome = await pending;
    expect(outcome).toEqual({ ok: true });
    expect(push).toHaveBeenCalledTimes(1);
    expect(push).toHaveBeenCalledWith(undefined, "feat/amended", true, target);
  });

  it("aborts without invoking repoStore.push when cancelled", async () => {
    const push = vi.spyOn(repoStore, "push").mockResolvedValue({ ok: true });

    const pending = confirmAndForcePush({
      branchLabel: "feat/cancelled",
      isDefault: false,
    });

    expect(get(promptState)).not.toBeNull();
    cancelPrompt();
    const outcome = await pending;
    expect(outcome).toBeNull();
    expect(push).not.toHaveBeenCalled();
  });

  it("includes the default-branch warning and pushes current branch when branch is omitted", async () => {
    const target = { tabId: "tab-2", path: "/repo-default" };
    const push = vi.spyOn(repoStore, "push").mockResolvedValue({ ok: true });

    const pending = confirmAndForcePush({
      branchLabel: "main",
      isDefault: true,
      upstream: "origin/main",
      target,
    });

    const prompt = get(promptState);
    expect(prompt?.options.mode).toBe("confirm");
    if (prompt?.options.mode === "confirm") {
      expect(prompt.options.destructive).toBe(true);
      expect(prompt.options.message).toContain("repository default branch");
    }

    completePrompt(true);
    await pending;
    expect(push).toHaveBeenCalledWith(undefined, undefined, true, target);
  });
});

describe("confirmForcePushBranches", () => {
  it("returns true immediately without prompting when no branches need force push", async () => {
    const confirmed = await confirmForcePushBranches([]);
    expect(confirmed).toBe(true);
    expect(get(promptState)).toBeNull();
  });

  it("resolves true on confirm and false on cancel", async () => {
    const p1 = confirmForcePushBranches(["feat/a", "feat/b"]);
    expect(get(promptState)?.options.mode).toBe("confirm");
    completePrompt(true);
    expect(await p1).toBe(true);

    const p2 = confirmForcePushBranches(["feat/a", "feat/b"]);
    cancelPrompt();
    expect(await p2).toBe(false);
  });
});
