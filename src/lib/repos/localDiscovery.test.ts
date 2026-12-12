import { describe, expect, it, vi } from "vitest";
import {
  canTrustFolder,
  discoverLocalRepos,
  groupReposByParentFolder,
  inspectParentFolders,
  openSelectedRepos,
  parentFolderOfPath,
  truncationSummary,
  trustScopeBadge,
  type DiscoveredLocalRepo,
} from "./localDiscovery";
import type { FolderPreview } from "./trustedFolders";

describe("localDiscovery helpers", () => {
  it("passes rootPath and scanStandardRoots to cmd_discover_local_repos", async () => {
    const mockInvoke = vi.fn().mockResolvedValue({
      scanned_roots: ["/Users/dev/code"],
      repositories: [],
      truncated: false,
      depth_truncated: false,
      repo_limit_reached: false,
      entry_limit_reached: false,
      visited_entries: 0,
      warnings: [],
    });

    await discoverLocalRepos({ rootPath: "  /Users/dev/code  " }, mockInvoke);
    expect(mockInvoke).toHaveBeenCalledWith("cmd_discover_local_repos", {
      rootPath: "/Users/dev/code",
      scanStandardRoots: false,
    });

    await discoverLocalRepos({ scanStandardRoots: true }, mockInvoke);
    expect(mockInvoke).toHaveBeenCalledWith("cmd_discover_local_repos", {
      rootPath: null,
      scanStandardRoots: true,
    });
  });

  it("groups repositories by parent folder deterministically", () => {
    const repos: DiscoveredLocalRepo[] = [
      { path: "/work/b/zeta", name: "zeta", parent_folder: "/work/b", trust_scope: "inert" },
      { path: "/work/a/beta", name: "beta", parent_folder: "/work/a", trust_scope: "folder" },
      { path: "/work/a/alpha", name: "alpha", parent_folder: "/work/a", trust_scope: "none" },
    ];
    const groups = groupReposByParentFolder(repos);
    expect(groups.map((g) => g.parentFolder)).toEqual(["/work/a", "/work/b"]);
    expect(groups[0].repositories.map((r) => r.name)).toEqual(["alpha", "beta"]);
    expect(groups[1].repositories.map((r) => r.name)).toEqual(["zeta"]);
  });

  it("computes parentFolderOfPath for POSIX and Windows paths including drive roots", () => {
    expect(parentFolderOfPath("/Users/dev/code/app")).toBe("/Users/dev/code");
    expect(parentFolderOfPath("/Users/dev/code/app/")).toBe("/Users/dev/code");
    expect(parentFolderOfPath("C:\\code\\app")).toBe("C:\\code");
    expect(parentFolderOfPath("C:\\repo")).toBe("C:\\");
    expect(parentFolderOfPath("C:/repo")).toBe("C:/");
  });

  it("allows trusting only when refused is null and trusted is false", () => {
    const eligible: FolderPreview = {
      path: "/Users/dev/code",
      identity: "id-1",
      refused: null,
      trusted: false,
    };
    const alreadyTrusted: FolderPreview = {
      path: "/Users/dev/code",
      identity: "id-1",
      refused: null,
      trusted: true,
    };
    const refused: FolderPreview = {
      path: "/tmp",
      identity: "id-2",
      refused: "a temporary or shared folder cannot be a trusted folder",
      trusted: false,
    };

    expect(canTrustFolder(eligible)).toBe(true);
    expect(canTrustFolder(alreadyTrusted)).toBe(false);
    expect(canTrustFolder(refused)).toBe(false);
    expect(canTrustFolder(null)).toBe(false);
  });

  it("inspects each unique parent folder once via cmd_inspect_trusted_folder", async () => {
    const mockInvoke = vi.fn().mockImplementation(async (_cmd: string, args: { path: string }) => {
      if (args.path === "/tmp") {
        return {
          path: "/tmp",
          identity: "tmp-id",
          refused: "a temporary or shared folder cannot be a trusted folder",
          trusted: false,
        };
      }
      return {
        path: args.path,
        identity: "code-id",
        refused: null,
        trusted: false,
      };
    });

    const results = await inspectParentFolders(
      ["/Users/dev/code", "/Users/dev/code", "/tmp"],
      mockInvoke,
    );
    expect(mockInvoke).toHaveBeenCalledTimes(2);
    expect(results["/Users/dev/code"]).toEqual({
      status: "ready",
      preview: {
        path: "/Users/dev/code",
        identity: "code-id",
        refused: null,
        trusted: false,
      },
    });
    expect(results["/tmp"]).toEqual({
      status: "ready",
      preview: {
        path: "/tmp",
        identity: "tmp-id",
        refused: "a temporary or shared folder cannot be a trusted folder",
        trusted: false,
      },
    });
  });

  it("bounds concurrency and caps folder count in inspectParentFolders", async () => {
    let active = 0;
    let maxActive = 0;
    const mockInvoke = vi.fn().mockImplementation(async (_cmd: string, args: { path: string }) => {
      active += 1;
      maxActive = Math.max(maxActive, active);
      await new Promise((resolve) => setTimeout(resolve, 5));
      active -= 1;
      return {
        path: args.path,
        identity: `id-${args.path}`,
        refused: null,
        trusted: false,
      };
    });

    const folders = Array.from({ length: 12 }, (_, i) => `/work/dir-${i}`);
    const results = await inspectParentFolders(folders, mockInvoke, {
      concurrency: 3,
      maxFolders: 8,
    });
    expect(mockInvoke).toHaveBeenCalledTimes(8);
    expect(Object.keys(results)).toHaveLength(8);
    expect(maxActive).toBeLessThanOrEqual(3);
  });

  it("opens multiple selected repositories in order, activating only the first opened tab and continuing after rejections", async () => {
    const calls: Array<{ path: string; activate?: boolean; skipHydrate?: boolean }> = [];
    const result = await openSelectedRepos(
      ["/work/a", "/work/b", "/work/a", "/work/c", "/work/d"],
      async (path, extras) => {
        calls.push({ path, ...extras });
        if (path === "/work/a") return false;
        if (path === "/work/c") throw new Error("permission denied");
        return true;
      },
    );

    expect(result.opened).toBe(2);
    expect(result.failed.map((f) => f.path)).toEqual(["/work/a", "/work/c"]);
    expect(calls).toEqual([
      { path: "/work/a", activate: true, skipHydrate: false },
      { path: "/work/b", activate: true, skipHydrate: false },
      { path: "/work/c", activate: false, skipHydrate: true },
      { path: "/work/d", activate: false, skipHydrate: true },
    ]);
  });

  it("formats truncation summary and trust scope badges", () => {
    expect(
      truncationSummary({
        depth_truncated: false,
        repo_limit_reached: false,
        entry_limit_reached: false,
      }),
    ).toBeNull();
    expect(
      truncationSummary({
        depth_truncated: true,
        repo_limit_reached: false,
        entry_limit_reached: true,
      }),
    ).toContain("depth limit (3 levels)");
    expect(trustScopeBadge("folder").tone).toBe("ok");
    expect(trustScopeBadge("inert").tone).toBe("info");
    expect(trustScopeBadge("none").tone).toBe("warn");
    expect(trustScopeBadge("none", "inspection failed")).toEqual({
      label: "Trust unknown",
      tone: "neutral",
    });
  });
});
