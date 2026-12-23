// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

/**
 * "Restore file" through the real repository store. The mocked store beside
 * this file once carried a field the real one does not have, so the action
 * passed its tests and threw in the app.
 */
let statuses: Array<{ path: string; status_code: string }> = [];
let statusError: Error | null = null;
const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
  calls.push({ cmd, args });
  switch (cmd) {
    case "cmd_resolve_repo": return { path: String(args?.repoPath), name: "r", is_bare: false };
    case "cmd_list_branches": return [];
    case "cmd_get_status":
      if (statusError) throw statusError;
      return statuses;
    case "cmd_list_tags": return { tags: [], truncated: false };
    case "cmd_stash_list": return { entries: [], truncated: false };
    case "cmd_watch_repo": return String(args?.repoPath);
    case "cmd_restore_file_from_commit": return { policy: null, output: null };
    default: return null;
  }
});
let answer = true;
const askConfirm = vi.fn(async (_opts: { message: string }) => answer);

vi.mock("../ipc/invoke", async (original) => ({
  ...(await original<typeof import("../ipc/invoke")>()),
  invoke: (cmd: string, args?: Record<string, unknown>) => invoke(cmd, args),
}));
vi.mock("../stores/modalStore", async (original) => ({
  ...(await original<typeof import("../stores/modalStore")>()),
  askConfirm: (opts: { message: string }) => askConfirm(opts),
}));

const { repoStore } = await import("../stores/repoStore");
const { restoreFileFromCommitAction } = await import("./commitActions");

const OID = "a".repeat(40);
const restored = () => calls.filter((call) => call.cmd === "cmd_restore_file_from_commit");

beforeEach(async () => {
  statuses = [];
  statusError = null;
  answer = true;
  await repoStore.openRepo("/r/restore");
  calls.length = 0;
  askConfirm.mockClear();
});

describe("restoring a file from a commit", () => {
  it("restores a file with nothing to lose without asking", async () => {
    expect(await restoreFileFromCommitAction(OID, "src/app.ts")).toBe(true);
    expect(askConfirm).not.toHaveBeenCalled();
    expect(restored().map((call) => call.args)).toEqual([
      { repoPath: "/r/restore", commitId: OID, filePath: "src/app.ts", parent: false },
    ]);
  });

  it("asks about an edit the store has not heard of yet, and a no keeps it", async () => {
    statuses = [{ path: "src/app.ts", status_code: "M" }];
    answer = false;
    expect(await restoreFileFromCommitAction(OID, "src/app.ts")).toBe(false);
    expect(askConfirm.mock.calls[0]![0].message).toContain("has uncommitted changes");
    expect(restored()).toEqual([]);
  });

  it("asks when the status can't be read", async () => {
    statusError = new Error("git status failed");
    answer = false;
    expect(await restoreFileFromCommitAction(OID, "src/app.ts")).toBe(false);
    expect(askConfirm.mock.calls[0]![0].message).toContain("couldn't check");
    expect(restored()).toEqual([]);
  });
});
