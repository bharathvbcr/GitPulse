// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
const confirmed = vi.hoisted(() => ({ value: true }));
vi.mock("../ipc/invoke", async (actual) => ({
  ...(await actual<typeof import("../ipc/invoke")>()),
  invoke: (...args: unknown[]) => invoke(...args),
}));
vi.mock("../stores/modalStore", () => ({ askConfirm: async () => confirmed.value }));
vi.mock("../stores/harnessStore", () => ({
  harnessStore: { recordVerdict: () => {}, recordAction: () => {} },
  verdictLabel: () => "",
}));

import { invalidateGitHubContext, invalidateOnReturn, readGitHubContext } from "../ipc/githubContext";
import { confirmAndRunPrAction, repositoryRef } from "./prActions";

const context = { available: true, owner: "o", repo: "r", workflow_runs: [], releases: [] };
const contextReads = () => invoke.mock.calls.filter(([command]) => command === "cmd_github_context").length;
const merge = { kind: "merge", number: 7, method: "squash", delete_branch: false, head_oid: "c".repeat(40) } as const;

beforeEach(() => {
  invoke.mockReset();
  invalidateGitHubContext();
  confirmed.value = true;
  invoke.mockImplementation(async (command: string) => {
    if (command === "cmd_github_context") return context;
    if (command === "cmd_github_pr_create_check") return null;
    if (command === "cmd_github_pr_action") return { output: "merged", policy: null };
    throw new Error(`unexpected ${command}`);
  });
});

describe("a pull-request action invalidates the shared GitHub context", () => {
  it("a read taken before a merge is not served after it, for any consumer", async () => {
    await readGitHubContext("/repo");
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(1);
    await confirmAndRunPrAction("/repo", merge, "o/r", {});
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(2);
  });

  it("a refused or failed action invalidates too, since it may have been applied in part", async () => {
    await readGitHubContext("/repo");
    invoke.mockImplementation(async (command: string) => {
      if (command === "cmd_github_pr_action") throw new Error("merge conflict");
      return context;
    });
    await expect(confirmAndRunPrAction("/repo", merge, "o/r", {})).rejects.toThrow("merge conflict");
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(2);
  });

  it("an action the person cancelled changes nothing", async () => {
    await readGitHubContext("/repo");
    confirmed.value = false;
    await expect(confirmAndRunPrAction("/repo", merge, "o/r", {})).resolves.toBeNull();
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(1);
  });

  it("only that repository's read is dropped", async () => {
    await readGitHubContext("/repo");
    await readGitHubContext("/other");
    await confirmAndRunPrAction("/repo", merge, "o/r", {});
    await readGitHubContext("/other");
    expect(contextReads()).toBe(2);
  });
});

describe("a sign-in, sign-out or token change", () => {
  it("is picked up when the person returns to the window, because that is the only signal", async () => {
    const target = new EventTarget();
    const stop = invalidateOnReturn(target);
    await readGitHubContext("/repo");
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(1);
    target.dispatchEvent(new Event("focus")); // `gh auth login` ran in a terminal; the window is back
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(2);
    stop();
    await readGitHubContext("/repo");
    target.dispatchEvent(new Event("focus"));
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(2);
  });
});

describe("the repository on screen", () => {
  it("goes with the action, and is the one the confirmation names", async () => {
    await confirmAndRunPrAction("/repo", merge, "acme/app", {});
    expect(invoke).toHaveBeenCalledWith("cmd_github_pr_action", {
      repoPath: "/repo",
      action: merge,
      repository: "acme/app",
    });
  });

  it("is named with its host only off github.com, as the host command compares it", () => {
    expect(repositoryRef("github.com", "o", "r")).toBe("o/r");
    expect(repositoryRef("GitHub.com", "o", "r")).toBe("o/r");
    expect(repositoryRef("acme.ghe.com", "o", "r")).toBe("acme.ghe.com/o/r");
  });
});

describe("a create that publishes its branch first", () => {
  const create = { kind: "create", title: "t", body: "", base: "main", draft: false } as const;
  const to = { remote: "origin", url: "https://github.com/me/app.git" };
  const sent = () => invoke.mock.calls.filter(([command]) => command === "cmd_github_pr_action").length;

  it("pushes only after the confirmation, and before the pull request is sent", async () => {
    let sentAtPush = -1;
    const push = vi.fn(async () => {
      sentAtPush = sent();
      return true;
    });
    await confirmAndRunPrAction("/repo", create, "o/r", { headBranch: "feat/x", publish: { to, push } });
    expect(sentAtPush).toBe(0);
    expect(sent()).toBe(1);

    push.mockClear();
    confirmed.value = false;
    await expect(confirmAndRunPrAction("/repo", create, "o/r", { publish: { to, push } })).resolves.toBeNull();
    expect(push).not.toHaveBeenCalled();
  });

  it("asks the host whether it may be opened before the push, and pushes nothing when it may not", async () => {
    const order: string[] = [];
    let refuse = false;
    invoke.mockImplementation(async (command: string) => {
      order.push(command);
      if (command === "cmd_github_pr_create_check" && refuse) throw new Error("policy refuses it");
      return { policy: null, output: "done" };
    });
    const publish = {
      to,
      push: async () => {
        order.push("push");
        return true;
      },
    };
    await confirmAndRunPrAction("/repo", create, "o/r", { publish });
    expect(order).toEqual(["cmd_github_pr_create_check", "push", "cmd_github_pr_action"]);
    expect(invoke).toHaveBeenCalledWith("cmd_github_pr_create_check", {
      repoPath: "/repo",
      action: create,
      repository: "o/r",
      baseRemote: undefined,
      baseInStack: false,
    });

    order.length = 0;
    refuse = true;
    await expect(confirmAndRunPrAction("/repo", create, "o/r", { publish })).rejects.toThrow("policy refuses it");
    expect(order).toEqual(["cmd_github_pr_create_check"]);
  });

  it("opens nothing when the push did not happen", async () => {
    await expect(
      confirmAndRunPrAction("/repo", create, "o/r", { publish: { to, push: async () => false } }),
    ).resolves.toBeNull();
    expect(sent()).toBe(0);
  });
});
