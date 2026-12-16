import { afterEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { toastStore } from "../toastStore";
import { IpcError } from "../../ipc/invoke";
import { memoryStorage } from "../../repos/persist";

function makeHarness(overrides: Record<string, (args?: Record<string, unknown>) => unknown | Promise<unknown>> = {}) {
  const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
  const invoke: InvokeFn = async (cmd, args) => {
    calls.push({ cmd, args: args ? { ...args } : undefined });
    if (cmd in overrides) {
      return (await overrides[cmd](args)) as never;
    }
    switch (cmd) {
      case "cmd_resolve_repo": {
        const path = String(args?.repoPath ?? "/repo");
        return { path, name: path.split("/").pop() ?? "repo", is_bare: false, common_dir: `${path}/.git` } as never;
      }
      case "cmd_get_status":
      case "cmd_list_branches":
      case "cmd_list_commits":
        return [] as never;
      case "cmd_list_tags":
        return { tags: [], truncated: false } as never;
      case "cmd_stash_list":
        return { entries: [], truncated: false } as never;
      case "cmd_repo_operation":
      case "cmd_last_fetch_at":
      case "cmd_watch_repo":
      case "cmd_unwatch_repo":
      default:
        return null as never;
    }
  };
  const store = createRepoStore({ invoke, storage: memoryStorage() });
  return { store, calls };
}

describe("repoStore remote branch, upstream, and remote tag lifecycle", () => {
  afterEach(() => toastStore.clear());

  it("deleteRemoteBranch invokes cmd_delete_remote_branch and refreshes branches", async () => {
    const { store, calls } = makeHarness();
    await store.openRepo("/r/a");
    calls.length = 0;

    const res = await store.deleteRemoteBranch("origin", "feat/old");
    expect(res.ok).toBe(true);
    expect(calls.find((c) => c.cmd === "cmd_delete_remote_branch")?.args).toEqual({
      repoPath: "/r/a",
      remote: "origin",
      branchName: "feat/old",
    });
    expect(calls.some((c) => c.cmd === "cmd_list_branches")).toBe(true);
  });

  it("setUpstream and unsetUpstream invoke their IPC commands and refresh branches", async () => {
    const { store, calls } = makeHarness();
    await store.openRepo("/r/a");
    calls.length = 0;

    const setRes = await store.setUpstream("feat/work", "origin/feat/work");
    expect(setRes.ok).toBe(true);
    expect(calls.find((c) => c.cmd === "cmd_set_upstream")?.args).toEqual({
      repoPath: "/r/a",
      branchName: "feat/work",
      upstream: "origin/feat/work",
    });
    expect(calls.some((c) => c.cmd === "cmd_list_branches")).toBe(true);

    calls.length = 0;
    const unsetRes = await store.unsetUpstream("feat/work");
    expect(unsetRes.ok).toBe(true);
    expect(calls.find((c) => c.cmd === "cmd_unset_upstream")?.args).toEqual({
      repoPath: "/r/a",
      branchName: "feat/work",
    });
    expect(calls.some((c) => c.cmd === "cmd_list_branches")).toBe(true);
  });

  it("pushTag offers Push anyway on secret_scan_blocked and retries with allowSecrets: true on the original repo", async () => {
    const tagPushes: Record<string, unknown>[] = [];
    const { store } = makeHarness({
      cmd_push_tag: async (args) => {
        tagPushes.push({ ...(args ?? {}) });
        if (!args?.allowSecrets) {
          throw new IpcError(
            "secret_scan_blocked",
            "Push blocked by the secret scan. Nothing was pushed.\n1 added line looks like a credential:\n  token at deadbeef:secret.env:1",
            { gate: "push" },
          );
        }
        return { policy: null, output: "pushed tag" };
      },
    });
    await store.openRepo("/r/a");

    const outcome = await store.pushTag("origin", "v1.0.0");
    expect(outcome.ok).toBe(false);
    expect(outcome.surfaced).toBe(true);
    expect(tagPushes).toEqual([
      { repoPath: "/r/a", remote: "origin", tagName: "v1.0.0" },
    ]);

    const toast = get(toastStore).find((t) => t.action?.label === "Push anyway");
    expect(toast?.kind).toBe("error");
    expect(toast?.duration).toBe(0);
    expect(toast?.message).toContain("deadbeef:secret.env:1");

    // Switching repos before clicking Push anyway still targets /r/a.
    await store.openRepo("/r/b");
    expect(await toast!.action!.onClick()).toBe(true);
    expect(tagPushes).toHaveLength(2);
    expect(tagPushes[1]).toEqual({
      repoPath: "/r/a",
      remote: "origin",
      tagName: "v1.0.0",
      allowSecrets: true,
    });
  });

  it("deleteRemoteTag invokes cmd_delete_remote_tag and refreshes tags", async () => {
    const { store, calls } = makeHarness();
    await store.openRepo("/r/a");
    calls.length = 0;

    const res = await store.deleteRemoteTag("origin", "v1.0.0");
    expect(res.ok).toBe(true);
    expect(calls.find((c) => c.cmd === "cmd_delete_remote_tag")?.args).toEqual({
      repoPath: "/r/a",
      remote: "origin",
      tagName: "v1.0.0",
    });
    expect(calls.some((c) => c.cmd === "cmd_list_tags")).toBe(true);
  });
});
