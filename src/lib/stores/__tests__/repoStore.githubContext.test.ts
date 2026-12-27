// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { invalidateGitHubContext, sharedGitHubContext } from "../../ipc/githubContext";
import { memoryStorage } from "../../repos/persist";

const REPO = "/work/app";
const OTHER = "/work/other";

async function openStore(failing: ReadonlySet<string> = new Set()) {
  const invoke: InvokeFn = async (cmd, args) => {
    if (failing.has(cmd)) throw new Error("rejected by the remote");
    const path = String(args?.repoPath ?? REPO);
    switch (cmd) {
      case "cmd_resolve_repo":
        return { path, name: "app", is_bare: false, common_dir: `${path}/.git` } as never;
      case "cmd_get_status":
      case "cmd_list_branches":
        return [] as never;
      case "cmd_branch_stats":
        return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 } as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      default:
        return null as never;
    }
  };
  const store = createRepoStore({ invoke, storage: memoryStorage() });
  await store.openRepo(REPO);
  return store;
}

/** Holds a clean answer for `path`, then says whether the next read asks again. */
async function hold(path: string) {
  const read = vi.fn(async () => ({ pull_requests: [] }));
  await sharedGitHubContext(path, read);
  await sharedGitHubContext(path, read);
  expect(read).toHaveBeenCalledTimes(1);
  return async () => {
    await sharedGitHubContext(path, read);
    return read.mock.calls.length > 1;
  };
}

describe("the held GitHub answer after a remote action", () => {
  afterEach(() => invalidateGitHubContext());

  it("is dropped for that repository by a fetch, a pull and a push", async () => {
    const store = await openStore();
    for (const act of [() => store.fetch(), () => store.pull(), () => store.push()]) {
      const asksAgain = await hold(REPO);
      const otherAsksAgain = await hold(OTHER);
      expect((await act()).ok).toBe(true);
      expect(await asksAgain()).toBe(true);
      expect(await otherAsksAgain()).toBe(false);
      invalidateGitHubContext();
    }
  });

  it("is kept when the action failed", async () => {
    const store = await openStore(new Set(["cmd_push"]));
    const asksAgain = await hold(REPO);
    expect((await store.push()).ok).toBe(false);
    expect(await asksAgain()).toBe(false);
  });
});
