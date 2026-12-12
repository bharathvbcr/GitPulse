import { describe, expect, it, vi } from "vitest";
import {
  executeCloneAndTrust,
  findCoveringTrustedFolder,
  joinClonePath,
  loadLastCloneDir,
  pickDefaultCloneDir,
  previewClonePath,
  repoNameFromUrl,
  saveLastCloneDir,
  type CloneStorageLike,
} from "./cloneDestination";
import type { FolderListing } from "./trustedFolders";

function fakeStorage(): CloneStorageLike {
  const data = new Map<string, string>();
  return {
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => {
      data.set(key, value);
    },
  };
}

function folder(path: string, live = true): FolderListing {
  return { folder: path, granted_by: "desktop", live };
}

describe("repoNameFromUrl", () => {
  it("extracts repository names matching backend repo_name_from_url", () => {
    expect(repoNameFromUrl("https://github.com/waylode/starter-kit.git")).toBe("starter-kit");
    expect(repoNameFromUrl("https://github.com/waylode/starter-kit/")).toBe("starter-kit");
    expect(repoNameFromUrl("git@github.com:waylode/starter-kit.git")).toBe("starter-kit");
    expect(repoNameFromUrl("C:\\src\\my-app")).toBe("my-app");
    expect(repoNameFromUrl("C:\\src\\my-app\\")).toBe("my-app");
    expect(repoNameFromUrl("")).toBe("repo");
    expect(repoNameFromUrl("   ")).toBe("repo");
  });
});

describe("joinClonePath & previewClonePath", () => {
  it("joins Unix and Windows parent paths cleanly", () => {
    expect(joinClonePath("/Users/alex/Projects/", "starter-kit")).toBe(
      "/Users/alex/Projects/starter-kit",
    );
    expect(joinClonePath("C:\\Users\\alex\\Projects\\", "starter-kit")).toBe(
      "C:\\Users\\alex\\Projects\\starter-kit",
    );
  });

  it("previews appended checkout path when target is a parent directory", () => {
    expect(
      previewClonePath("https://github.com/waylode/starter-kit.git", "/Users/alex/Projects", true),
    ).toBe("/Users/alex/Projects/starter-kit");
    expect(previewClonePath("", "/Users/alex/Projects", true)).toBe("/Users/alex/Projects");
    expect(
      previewClonePath("https://github.com/waylode/starter-kit.git", "/Users/alex/custom", false),
    ).toBe("/Users/alex/custom");
  });
});

describe("findCoveringTrustedFolder", () => {
  it("picks the most specific live trusted folder and ignores non-live or sibling prefixes", () => {
    const folders = [
      folder("/Users/alex/Projects", true),
      folder("/Users/alex/Projects/work", true),
      folder("/Users/alex/Projects/dead", false),
    ];
    expect(findCoveringTrustedFolder("/Users/alex/Projects/work/app", folders)?.folder).toBe(
      "/Users/alex/Projects/work",
    );
    expect(findCoveringTrustedFolder("/Users/alex/Projects/starter-kit", folders)?.folder).toBe(
      "/Users/alex/Projects",
    );
    expect(findCoveringTrustedFolder("/Users/alex/Projects/dead/app", folders)?.folder).toBe(
      "/Users/alex/Projects",
    );
    expect(findCoveringTrustedFolder("/Users/alex/Projects2/app", folders)).toBeNull();
  });
});

describe("pickDefaultCloneDir & storage", () => {
  it("prefers last-used dir, then first live trusted folder, then home default", () => {
    expect(
      pickDefaultCloneDir({
        lastUsed: "/Users/alex/Last",
        trustedFolders: [folder("/Users/alex/Trusted", true)],
        homeDefault: "/Users/alex/Projects",
      }),
    ).toBe("/Users/alex/Last");

    expect(
      pickDefaultCloneDir({
        lastUsed: null,
        trustedFolders: [
          folder("/Users/alex/Missing", false),
          folder("/Users/alex/Trusted", true),
        ],
        homeDefault: "/Users/alex/Projects",
      }),
    ).toBe("/Users/alex/Trusted");

    expect(
      pickDefaultCloneDir({
        lastUsed: null,
        trustedFolders: [],
        homeDefault: "/Users/alex/Projects",
      }),
    ).toBe("/Users/alex/Projects");
  });

  it("persists and reloads the last-used clone directory", () => {
    const storage = fakeStorage();
    expect(loadLastCloneDir(storage)).toBeNull();
    saveLastCloneDir("  /Users/alex/Projects  ", storage);
    expect(loadLastCloneDir(storage)).toBe("/Users/alex/Projects");
  });
});

describe("executeCloneAndTrust", () => {
  it("runs cmd_grant_repository_trust after clone and before openRepo when opted in", async () => {
    const order: string[] = [];
    const storage = fakeStorage();
    const invokeFn = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      order.push(cmd);
      if (cmd === "cmd_clone_repo") return "/Users/alex/Projects/starter-kit";
      if (cmd === "cmd_repository_trust") {
        expect(args).toEqual({ repoPath: "/Users/alex/Projects/starter-kit" });
        return {
          path: "/Users/alex/Projects/starter-kit",
          git_dir: "/Users/alex/Projects/starter-kit/.git",
          common_dir: "/Users/alex/Projects/starter-kit/.git",
          identity: "id-123",
          scope: "inert",
          worktrees: 1,
        };
      }
      if (cmd === "cmd_grant_repository_trust") {
        expect(args).toEqual({
          repoPath: "/Users/alex/Projects/starter-kit",
          expectedIdentity: "id-123",
        });
        return undefined;
      }
      throw new Error(`unexpected command ${cmd}`);
    });
    const onTrustConfirming = vi.fn(() => order.push("onTrustConfirming"));
    const openRepo = vi.fn(async (path: string) => {
      order.push(`openRepo:${path}`);
      return true;
    });

    const cloned = await executeCloneAndTrust({
      url: "https://github.com/waylode/starter-kit.git",
      targetDir: "/Users/alex/Projects",
      branch: null,
      depth: null,
      recurseSubmodules: false,
      progressId: "clone-1",
      trustAfterClone: true,
      coveredByTrustedFolder: false,
      onTrustConfirming,
      openRepo,
      invokeFn: invokeFn as never,
      storage,
    });

    expect(cloned).toBe("/Users/alex/Projects/starter-kit");
    expect(loadLastCloneDir(storage)).toBe("/Users/alex/Projects");
    expect(order).toEqual([
      "cmd_clone_repo",
      "onTrustConfirming",
      "cmd_repository_trust",
      "cmd_grant_repository_trust",
      "openRepo:/Users/alex/Projects/starter-kit",
    ]);
  });

  it("skips cmd_grant_repository_trust when destination is already covered by a trusted folder", async () => {
    const order: string[] = [];
    const invokeFn = vi.fn(async (cmd: string) => {
      order.push(cmd);
      if (cmd === "cmd_clone_repo") return "/Users/alex/Projects/starter-kit";
      throw new Error(`unexpected command ${cmd}`);
    });
    const openRepo = vi.fn(async (path: string) => {
      order.push(`openRepo:${path}`);
      return true;
    });

    await executeCloneAndTrust({
      url: "https://github.com/waylode/starter-kit.git",
      targetDir: "/Users/alex/Projects",
      branch: null,
      depth: null,
      recurseSubmodules: false,
      progressId: "clone-2",
      trustAfterClone: true,
      coveredByTrustedFolder: true,
      openRepo,
      invokeFn: invokeFn as never,
      storage: fakeStorage(),
    });

    expect(order).toEqual([
      "cmd_clone_repo",
      "openRepo:/Users/alex/Projects/starter-kit",
    ]);
  });

  it("skips cmd_grant_repository_trust when user disables trust opt-in", async () => {
    const order: string[] = [];
    const invokeFn = vi.fn(async (cmd: string) => {
      order.push(cmd);
      if (cmd === "cmd_clone_repo") return "/Users/alex/Projects/starter-kit";
      throw new Error(`unexpected command ${cmd}`);
    });
    const openRepo = vi.fn(async (path: string) => {
      order.push(`openRepo:${path}`);
      return true;
    });

    await executeCloneAndTrust({
      url: "https://github.com/waylode/starter-kit.git",
      targetDir: "/Users/alex/Projects",
      branch: null,
      depth: null,
      recurseSubmodules: false,
      progressId: "clone-3",
      trustAfterClone: false,
      coveredByTrustedFolder: false,
      openRepo,
      invokeFn: invokeFn as never,
      storage: fakeStorage(),
    });

    expect(order).toEqual([
      "cmd_clone_repo",
      "openRepo:/Users/alex/Projects/starter-kit",
    ]);
  });

  it("does not open repository when native trust confirmation is declined", async () => {
    const storage = fakeStorage();
    const invokeFn = vi.fn(async (cmd: string) => {
      if (cmd === "cmd_clone_repo") return "/Users/alex/Projects/starter-kit";
      if (cmd === "cmd_repository_trust") {
        return {
          path: "/Users/alex/Projects/starter-kit",
          git_dir: "/Users/alex/Projects/starter-kit/.git",
          common_dir: "/Users/alex/Projects/starter-kit/.git",
          identity: "id-123",
          scope: "none",
          worktrees: 1,
        };
      }
      if (cmd === "cmd_grant_repository_trust") {
        throw new Error("Repository was not trusted: the approval was not confirmed");
      }
      throw new Error(`unexpected command ${cmd}`);
    });
    const openRepo = vi.fn(async () => true);

    await expect(
      executeCloneAndTrust({
        url: "https://github.com/waylode/starter-kit.git",
        targetDir: "/Users/alex/Projects",
        branch: null,
        depth: null,
        recurseSubmodules: false,
        progressId: "clone-4",
        trustAfterClone: true,
        coveredByTrustedFolder: false,
        openRepo,
        invokeFn: invokeFn as never,
        storage,
      }),
    ).rejects.toThrow("approval was not confirmed");

    expect(openRepo).not.toHaveBeenCalled();
    expect(loadLastCloneDir(storage)).toBe("/Users/alex/Projects");
  });
});
