import { describe, expect, it, vi } from "vitest";
import {
  groupImportedRepositories,
  isFolderTrustEligible,
  openSelectedRepositories,
  parentDirOf,
} from "./workspaceImport";
import type { ImportedRepoEntry } from "./platformOps";

function repo(path: string, overrides: Partial<ImportedRepoEntry> = {}): ImportedRepoEntry {
  const name = path.split(/[\\/]/).filter(Boolean).pop() ?? path;
  return {
    path,
    name,
    source: "cursor",
    group: null,
    exists: true,
    ...overrides,
  };
}

describe("parentDirOf", () => {
  it("extracts parent directories across POSIX and Windows paths", () => {
    expect(parentDirOf("/Users/dev/code/waylode")).toBe("/Users/dev/code");
    expect(parentDirOf("/Users/dev/code/waylode/")).toBe("/Users/dev/code");
    expect(parentDirOf("C:\\Users\\dev\\code\\waylode")).toBe("C:\\Users\\dev\\code");
  });

  it("returns null for root, bare drive, or internal .git paths", () => {
    expect(parentDirOf("/repo")).toBeNull();
    expect(parentDirOf("C:\\repo")).toBeNull();
    expect(parentDirOf("/Users/dev/code/super/.git/modules/sub")).toBeNull();
    expect(parentDirOf("")).toBeNull();
  });
});

describe("groupImportedRepositories", () => {
  it("groups repositories by parent directory preserving first-seen order", () => {
    const groups = groupImportedRepositories([
      repo("/Users/dev/code/alpha", { source: "cursor" }),
      repo("/Users/dev/work/gamma", { source: "vscode" }),
      repo("/Users/dev/code/beta", { source: "gitkraken" }),
      repo("/root-repo"),
    ]);

    expect(groups.map((g) => ({ parentPath: g.parentPath, label: g.label, names: g.repositories.map((r) => r.name) }))).toEqual([
      { parentPath: "/Users/dev/code", label: "/Users/dev/code", names: ["alpha", "beta"] },
      { parentPath: "/Users/dev/work", label: "/Users/dev/work", names: ["gamma"] },
      { parentPath: null, label: "Other locations", names: ["root-repo"] },
    ]);
  });
});

describe("isFolderTrustEligible", () => {
  it("allows only non-refused, untrusted folders", () => {
    expect(
      isFolderTrustEligible({
        path: "/Users/dev/code",
        identity: "id-1",
        refused: null,
        trusted: false,
      }),
    ).toBe(true);

    expect(
      isFolderTrustEligible({
        path: "/Users/dev/code",
        identity: "id-1",
        refused: null,
        trusted: true,
      }),
    ).toBe(false);

    expect(
      isFolderTrustEligible({
        path: "/Users/dev",
        identity: "id-home",
        refused: "The home folder cannot be trusted",
        trusted: false,
      }),
    ).toBe(false);

    expect(isFolderTrustEligible(null)).toBe(false);
    expect(isFolderTrustEligible(undefined)).toBe(false);
  });
});

describe("openSelectedRepositories", () => {
  it("opens repositories in order and reports counts even if one fails", async () => {
    const openedOrder: string[] = [];
    const openRepo = vi.fn(async (path: string) => {
      if (path.endsWith("/broken")) throw new Error("boom");
      openedOrder.push(path);
    });

    const result = await openSelectedRepositories(
      ["/code/one", "/code/broken", "/code/two"],
      openRepo,
    );

    expect(openedOrder).toEqual(["/code/one", "/code/two"]);
    expect(result).toEqual({ opened: 2, failed: 1 });
  });

  it("counts repositories where openRepo returns false as failed", async () => {
    const openRepo = vi.fn(async (path: string) => !path.endsWith("/declined"));
    const result = await openSelectedRepositories(["/code/a", "/code/declined", "/code/b"], openRepo);
    expect(result).toEqual({ opened: 2, failed: 1 });
  });
});
