// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

// The app's own launch channel, with the real trust prompt behind it: only the
// backend answer and the dialogs are faked.
const invokeIpc = vi.fn();
vi.mock("../ipc/invoke", async (importOriginal) => ({ ...(await importOriginal<typeof import("../ipc/invoke")>()), invoke: (...args: unknown[]) => invokeIpc(...args) }));
const askConfirm = vi.fn();
const askChoice = vi.fn();
vi.mock("../stores/modalStore", () => ({ askConfirm: (...args: unknown[]) => askConfirm(...args), askChoice: (...args: unknown[]) => askChoice(...args) }));

const { terminalLaunchRequests, TERMINAL_NOT_TRUSTED } = await import("./launchRequests");

const preview = (scope: string, worktrees = 1) => ({
  path: "/repo", git_dir: "/repo/.git", common_dir: "/repo/.git", identity: "id", scope, worktrees,
});

beforeEach(() => {
  invokeIpc.mockReset(); askConfirm.mockReset(); askChoice.mockReset();
  // Drain whatever a previous test left claimable.
  terminalLaunchRequests.take("/repo");
});

describe("the app's launch seam and an older approval", () => {
  it("starts a session in a checkout approved before worktrees were covered, asking nothing", async () => {
    // The shipped state of every older install: "checkout" scope, several worktrees.
    invokeIpc.mockImplementation(async (command: string) => {
      if (command === "cmd_repository_trust") return preview("checkout", 2);
      throw new Error(`unexpected ${command}`);
    });
    const done = terminalLaunchRequests.request("/repo", "claude");
    // The request is enqueued for a panel to claim, with no dialog raised.
    await vi.waitFor(() => expect(terminalLaunchRequests.busy).toBe(true));
    expect(askConfirm).not.toHaveBeenCalled();
    expect(askChoice).not.toHaveBeenCalled();
    terminalLaunchRequests.take("/repo")?.complete();
    await done;
    expect(invokeIpc.mock.calls.map((call) => call[0])).toEqual(["cmd_repository_trust"]);
  });

  it("still refuses a repository nobody approved when the prompt is declined", async () => {
    invokeIpc.mockImplementation(async (command: string) => {
      if (command === "cmd_repository_trust") return preview("inert");
      if (command === "cmd_inspect_trusted_folder") return { path: "/", refused: "no", trusted: false, identity: "x" };
      throw new Error(`unexpected ${command}`);
    });
    askConfirm.mockResolvedValue(false);
    await expect(terminalLaunchRequests.request("/repo", "claude")).rejects.toThrow(TERMINAL_NOT_TRUSTED);
    expect(terminalLaunchRequests.busy).toBe(false);
  });
});
