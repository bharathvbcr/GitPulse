// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import type { BranchInfo, TagInfo } from "./types";

function row(name: string, over: Partial<BranchInfo> = {}): BranchInfo {
  return { name, is_current: false, is_remote: false, is_default: false, upstream: null, ...over } as BranchInfo;
}
const remote = (name: string, remote_name: string | null, over: Partial<BranchInfo> = {}) =>
  row(name, { is_remote: true, remote_name, ...over });

const TARGET = { tabId: "tab-a", path: "/r/a" };
const order: string[] = [];
const toasts: string[] = [];
let state: { branches: BranchInfo[] };
let answer: string | null;
let confirmed: boolean;
let asked: { validate?: (v: string) => string | null; initialValue?: string; message?: string };
let cleaned: unknown;

const setUpstream = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const deadbranchClean = vi.fn(async (..._args: unknown[]) => cleaned);
const pushTagCall = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
const deleteRemoteTagCall = vi.fn(async (..._args: unknown[]) => ({ ok: true, surfaced: false }));
let remotes: { name: string; is_default: boolean }[] | Error;

vi.mock("../stores/repoStore", () => ({
  repoStore: {
    subscribe: (run: (value: unknown) => void) => {
      run(state);
      return () => {};
    },
    captureTarget: () => {
      order.push("capture");
      return TARGET;
    },
    setUpstream: (...args: unknown[]) => setUpstream(...args),
    deadbranchClean: (...args: unknown[]) => deadbranchClean(...args),
    pushTag: (...args: unknown[]) => pushTagCall(...args),
    deleteRemoteTag: (...args: unknown[]) => deleteRemoteTagCall(...args),
    listRemotes: async () => {
      if (remotes instanceof Error) throw remotes;
      return { remotes, truncated: false };
    },
  },
}));
vi.mock("../stores/modalStore", () => ({
  askText: async (opts: typeof asked) => {
    order.push("ask");
    asked = opts;
    return answer;
  },
  askConfirm: async (opts: typeof asked) => {
    order.push("ask");
    asked = opts;
    return confirmed;
  },
}));
vi.mock("../stores/toastStore", () => ({
  toastStore: {
    success: (m: string) => toasts.push(`ok:${m}`),
    info: (m: string) => toasts.push(`info:${m}`),
    error: (m: string) => toasts.push(`err:${m}`),
  },
}));

const {
  canDeleteRemoteBranch,
  chooseUpstream,
  clearUpstream,
  deleteRemoteBranch,
  deleteRemoteTag,
  pushTag,
  trackableBranches,
} = await import("./remoteRefActions");

const feat = remote("team/eu/feat/x", "team/eu");

beforeEach(() => {
  order.length = 0;
  toasts.length = 0;
  state = { branches: [row("feat/x"), row("team/eu/feat/x"), feat, remote("team/eu/HEAD", "team/eu")] };
  answer = "team/eu/feat/x";
  confirmed = true;
  cleaned = { ok: true, output: { deleted: [feat.name], failed: [], backup_path: "/b", message: "" } };
  setUpstream.mockClear();
  deadbranchClean.mockClear();
  pushTagCall.mockClear();
  deleteRemoteTagCall.mockClear();
  remotes = [{ name: "origin", is_default: true }];
});

describe("chooseUpstream", () => {
  it("tracks the chosen remote branch by its full ref, in the repository it was asked in", async () => {
    // A local branch is also named `team/eu/feat/x`: only the full ref is unambiguous.
    expect(await chooseUpstream(row("feat/x"))).toBe(true);
    expect(order).toEqual(["capture", "ask"]);
    expect(asked.initialValue).toBe("team/eu/feat/x");
    expect(setUpstream).toHaveBeenCalledWith("feat/x", "refs/remotes/team/eu/feat/x", TARGET);
  });

  it("refuses a name that is not a fetched remote branch, and does nothing on cancel", async () => {
    answer = null;
    expect(await chooseUpstream(row("feat/x"))).toBe(false);
    expect(asked.validate!("feat/x")).toContain("has been fetched");
    expect(asked.validate!(" ")).toContain("Enter a remote branch");
    expect(asked.validate!("team/eu/HEAD")).not.toBeNull();
    expect(asked.validate!(" team/eu/feat/x ")).toBeNull();
    expect(setUpstream).not.toHaveBeenCalled();
  });

  it("says so when there is nothing to track", async () => {
    state = { branches: [row("feat/x")] };
    expect(trackableBranches(state.branches)).toEqual([]);
    expect(await chooseUpstream(row("feat/x"))).toBe(false);
    expect(order).toEqual(["capture"]);
    expect(toasts[0]).toContain("No remote branches to track");
  });

  it("clears the upstream with null", async () => {
    expect(await clearUpstream(row("feat/x", { upstream: "team/eu/feat/x" }))).toBe(true);
    expect(setUpstream).toHaveBeenCalledWith("feat/x", null, TARGET);
  });
});

describe("deleteRemoteBranch", () => {
  it("confirms naming the branch and remote, then cleans that one full ref with a backup", async () => {
    expect(await deleteRemoteBranch(feat)).toBe(true);
    expect(order).toEqual(["capture", "ask"]);
    expect(asked.message).toContain('Delete "feat/x" from team/eu?');
    expect(deadbranchClean).toHaveBeenCalledWith(["refs/remotes/team/eu/feat/x"], true, true, TARGET);
  });

  it("deletes nothing without a yes", async () => {
    confirmed = false;
    expect(await deleteRemoteBranch(feat)).toBe(false);
    expect(deadbranchClean).not.toHaveBeenCalled();
  });

  it("is not offered for a local, default, HEAD or unowned row, and never asks for one", async () => {
    for (const branch of [
      row("feat/x"),
      remote("origin/main", "origin", { is_default: true }),
      remote("origin/HEAD", "origin"),
      remote("gone/feat", null),
    ]) {
      expect(canDeleteRemoteBranch(branch)).toBe(false);
      expect(await deleteRemoteBranch(branch)).toBe(false);
    }
    expect(order).toEqual([]);
  });

  it("does not report a delete the remote refused, or a branch that was no longer there", async () => {
    cleaned = { ok: true, output: { deleted: [], failed: [[feat.name, "remote rejected"]] } };
    expect(await deleteRemoteBranch(feat)).toBe(false);
    cleaned = { ok: true, output: { deleted: [], failed: [] } };
    expect(await deleteRemoteBranch(feat)).toBe(false);
    expect(toasts[0]).toMatch(/^err:Couldn't delete the remote branch.*remote rejected/i);
    expect(toasts[1]).toContain("no longer listed");
  });
});

describe("tags on a remote", () => {
  const tag = { name: "v1", commit_id: "a".repeat(40) } as TagInfo;
  const both = [
    ["pushTag", pushTag, pushTagCall],
    ["deleteRemoteTag", deleteRemoteTag, deleteRemoteTagCall],
  ] as const;

  it.each(both)("%s confirms with the only remote named, then runs in the captured repository", async (_n, act, call) => {
    expect(await act(tag)).toBe(true);
    expect(order).toEqual(["capture", "ask"]);
    expect(asked.message).toContain('"v1"');
    expect(asked.message).toContain("origin?");
    expect(call).toHaveBeenCalledWith("origin", "v1", TARGET);
  });

  it.each(both)("%s sends nothing without a yes", async (_n, act, call) => {
    confirmed = false;
    expect(await act(tag)).toBe(false);
    expect(call).not.toHaveBeenCalled();
  });

  it.each(both)("%s asks which remote when there are several, and still confirms", async (_n, act, call) => {
    remotes = [{ name: "origin", is_default: true }, { name: "fork", is_default: false }];
    answer = " fork ";
    expect(await act(tag)).toBe(true);
    expect(order).toEqual(["capture", "ask", "ask"]);
    expect(call).toHaveBeenCalledWith("fork", "v1", TARGET);
    answer = null;
    expect(await act(tag)).toBe(false);
    expect(asked.validate!("nowhere")).toContain("origin, fork");
    expect(asked.validate!("fork")).toBeNull();
    expect(call).toHaveBeenCalledTimes(1);
  });

  it.each(both)("%s says so when there is no remote, or the list failed", async (_n, act, call) => {
    remotes = [];
    expect(await act(tag)).toBe(false);
    remotes = new Error("git is busy");
    expect(await act(tag)).toBe(false);
    expect(toasts[0]).toContain("no remotes");
    expect(toasts[1]).toMatch(/^err:Couldn't list the remotes\./);
    expect(call).not.toHaveBeenCalled();
  });
});
