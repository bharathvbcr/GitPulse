// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

/**
 * "Restore file" through the real repository store. The mocked store beside
 * this file once carried a field the real one does not have, so the action
 * passed its tests and threw in the app.
 */
const loss = (content: string) => ({
  path: ".env",
  saved: false,
  tracked: false,
  ignored: true,
  token: `file ${content} .env`,
});
/** What stands at the path, as the backend finds it; `null` is nothing to lose. */
let there: ReturnType<typeof loss> | null = null;
const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
  calls.push({ cmd, args });
  switch (cmd) {
    case "cmd_resolve_repo": return { path: String(args?.repoPath), name: "r", is_bare: false };
    case "cmd_list_branches": return [];
    case "cmd_get_status": return [];
    case "cmd_list_tags": return { tags: [], truncated: false };
    case "cmd_stash_list": return { entries: [], truncated: false };
    case "cmd_watch_repo": return String(args?.repoPath);
    case "cmd_restore_file_from_commit":
      if (there && args?.confirmed !== there.token) return { policy: null, output: there };
      return { policy: null, output: null };
    default: return null;
  }
});
let answer: () => boolean = () => true;
const askConfirm = vi.fn(async (_opts: { message: string }) => answer());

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
const confirmations = () =>
  calls
    .filter((call) => call.cmd === "cmd_restore_file_from_commit")
    .map((call) => call.args?.confirmed);

beforeEach(async () => {
  there = null;
  answer = () => true;
  await repoStore.openRepo("/r/restore");
  calls.length = 0;
  askConfirm.mockClear();
});

describe("restoring a file from a commit", () => {
  it("restores a file with nothing to lose without asking", async () => {
    expect(await restoreFileFromCommitAction(OID, "src/app.ts")).toBe(true);
    expect(askConfirm).not.toHaveBeenCalled();
    expect(calls.find((call) => call.cmd === "cmd_restore_file_from_commit")?.args).toEqual({
      repoPath: "/r/restore",
      commitId: OID,
      filePath: "src/app.ts",
      parent: false,
      confirmed: null,
    });
  });

  it("asks about what the backend found, and a no leaves it", async () => {
    there = loss("1");
    answer = () => false;
    expect(await restoreFileFromCommitAction(OID, ".env")).toBe(false);
    expect(askConfirm.mock.calls[0]![0].message).toContain("Git ignores .env");
    expect(confirmations()).toEqual([null]);
    // Waiting for an answer is not an error of the repository.
    expect(get(repoStore).error).toBeFalsy();
  });

  it("asks again when the file changed while the question was open", async () => {
    there = loss("1");
    answer = () => {
      if (askConfirm.mock.calls.length === 1) there = loss("2");
      return true;
    };
    expect(await restoreFileFromCommitAction(OID, ".env")).toBe(true);
    expect(askConfirm).toHaveBeenCalledTimes(2);
    expect(confirmations()).toEqual([null, "file 1 .env", "file 2 .env"]);
  });
});
