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

  it("computes parentFolderOfPath for POSIX and Windows paths", () => {
    expect(parentFolderOfPath("/Users/dev/code/app")).toBe("/Users/dev/code");
    expect(parentFolderOfPath("/Users/dev/code/app/")).toBe("/Users/dev/code");
    expect(parentFolderOfPath("C:\\code\\app")).toBe("C:\\code");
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

  it("opens multiple selected repositories in order, activating only the first opened tab", async () => {
    const calls: Array<{ path: string; activate?: boolean; skipHydrate?: boolean }> = [];
    const opened = await openSelectedRepos(
      ["/work/a", "/work/b", "/work/a", "/work/c"],
      async (path, extras) => {
        calls.push({ path, ...extras });
        return path !== "/work/a"; // simulate first failing so second activates
      },
    );

    expect(opened).toBe(2);
    expect(calls).toEqual([
      { path: "/work/a", activate: true, skipHydrate: false },
      { path: "/work/b", activate: true, skipHydrate: false },
      { path: "/work/c", activate: false, skipHydrate: true },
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
  });
});
