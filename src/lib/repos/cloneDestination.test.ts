// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import type { InvokeFn } from "../stores/graphStore";
import { defaultCloneDir, LAST_CLONE_DIR_KEY, parentFolder, rememberCloneParent, trustClone } from "./cloneDestination";

function fakeStorage(initial: Record<string, string> = {}) {
  const data = new Map(Object.entries(initial));
  return {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => void data.set(key, value),
  };
}

const refusing = {
  getItem: () => {
    throw new Error("denied");
  },
  setItem: () => {
    throw new Error("denied");
  },
};

describe("parentFolder", () => {
  it.each([
    ["/home/a/code/app", "/home/a/code"],
    ["/home/a/code/app/", "/home/a/code"],
    ["/app", "/"],
    ["C:\\src\\app", "C:\\src"],
    ["C:\\app", "C:\\"],
    ["app", null],
    ["/", null],
    ["", null],
  ])("%s sits in %s", (path, parent) => {
    expect(parentFolder(path)).toBe(parent);
  });
});

describe("the folder a clone starts in", () => {
  it("offers the last clone's folder to the backend, which decides", async () => {
    const storage = fakeStorage();
    rememberCloneParent("/home/a/code/app", storage);
    const invokeFn = vi.fn(async () => "/home/a/code");
    expect(await defaultCloneDir(invokeFn as unknown as InvokeFn, storage)).toBe("/home/a/code");
    expect(invokeFn).toHaveBeenCalledWith("cmd_default_clone_dir", { lastUsed: "/home/a/code" });
  });

  it("asks for the default when nothing is stored or storage refuses", async () => {
    const invokeFn = vi.fn(async () => null);
    expect(await defaultCloneDir(invokeFn as unknown as InvokeFn, fakeStorage())).toBe("");
    expect(await defaultCloneDir(invokeFn as unknown as InvokeFn, refusing)).toBe("");
    expect(invokeFn.mock.calls).toEqual([
      ["cmd_default_clone_dir", { lastUsed: null }],
      ["cmd_default_clone_dir", { lastUsed: null }],
    ]);
    expect(() => rememberCloneParent("/home/a/code/app", refusing)).not.toThrow();
  });

  it("keeps the stored folder when a clone has none above it", () => {
    const storage = fakeStorage({ [LAST_CLONE_DIR_KEY]: "/kept" });
    rememberCloneParent("app", storage);
    expect(storage.getItem(LAST_CLONE_DIR_KEY)).toBe("/kept");
  });
});

describe("trustClone", () => {
  function backend(scope: string, grant: () => unknown = () => undefined) {
    const calls: Array<[string, unknown]> = [];
    const invokeFn = (async (cmd: string, args?: unknown) => {
      calls.push([cmd, args]);
      if (cmd === "cmd_repository_trust") return { path: "/code/app", identity: "id-1", scope, worktrees: 1 };
      return grant();
    }) as unknown as InvokeFn;
    return { calls, invokeFn };
  }

  it("grants exactly the repository it inspected", async () => {
    const { calls, invokeFn } = backend("inert");
    await trustClone("/code/app", invokeFn);
    expect(calls).toEqual([
      ["cmd_repository_trust", { repoPath: "/code/app" }],
      ["cmd_grant_repository_trust", { repoPath: "/code/app", expectedIdentity: "id-1" }],
    ]);
  });

  it("asks nothing when a trusted folder covers the clone", async () => {
    const { calls, invokeFn } = backend("folder");
    await trustClone("/code/app", invokeFn);
    expect(calls.map(([cmd]) => cmd)).toEqual(["cmd_repository_trust"]);
  });

  it("rejects when the confirmation is declined", async () => {
    const { invokeFn } = backend("none", () => {
      throw new Error("the approval was not confirmed");
    });
    await expect(trustClone("/code/app", invokeFn)).rejects.toThrow("not confirmed");
  });
});
