import { describe, expect, it, vi } from "vitest";
import type { TrustPreview } from "./repositoryTrust";
import { INERT_BANNER_TEXT, trustInertParentFolder, trustInertRepository, trustNoticeKind } from "./trustNotice";

const base: TrustPreview = {
  path: "/repo",
  git_dir: "/repo/.git",
  common_dir: "/repo/.git",
  identity: "id",
  scope: "none",
  worktrees: 1,
};

describe("the sidebar's notice about how far a repository's approval reaches", () => {
  it("says an inert repository is open for reading and not approved", () => {
    expect(trustNoticeKind({ ...base, scope: "inert" })).toBe("inert");
    expect(INERT_BANNER_TEXT).toMatch(/Staging, committing, stashing, scripts, agents and terminals need your approval/);
  });

  it("keeps the offer to extend an older approval, and says nothing for an approved repository", () => {
    expect(trustNoticeKind({ ...base, scope: "checkout", worktrees: 3 })).toBe("extend");
    for (const scope of ["checkout", "repository", "folder", "none"] as const) {
      expect(trustNoticeKind({ ...base, scope })).toBe("none");
    }
  });
});

describe("trusting an inert repository from its notice", () => {
  it("asks, then rehydrates so the stash list, operation probe and last fetch come back", async () => {
    const order: string[] = [];
    const trusted = await trustInertRepository("/repo", {
      trustRepo: async (path) => (order.push(`trust ${path}`), path),
      rehydrate: async (path) => void order.push(`rehydrate ${path}`),
      inspect: async () => ({ ...base, scope: "repository" }),
    });
    expect(trusted).toBe(true);
    expect(order).toEqual(["trust /repo", "rehydrate /repo"]);
  });

  it("changes nothing when the person declines", async () => {
    const rehydrate = vi.fn(async () => {});
    const trusted = await trustInertRepository("/repo", {
      trustRepo: async () => null,
      rehydrate,
      inspect: async () => ({ ...base, scope: "inert" }),
    });
    expect(trusted).toBe(false);
    expect(rehydrate).not.toHaveBeenCalled();
  });

  it("reports an approval that did not take, rather than assuming it", async () => {
    const trusted = await trustInertRepository("/repo", {
      trustRepo: async (path) => path,
      rehydrate: async () => {},
      inspect: async () => ({ ...base, scope: "inert" }),
    });
    expect(trusted).toBe(false);
  });
});

describe("trusting the parent folder of an inert repository from its notice", () => {
  const folder = { path: "/code", identity: "folder-id" };

  it("grants with expectedIdentity, verifies trust, rehydrates, and announces", async () => {
    const order: string[] = [];
    const trusted = await trustInertParentFolder("/code/repo", folder, {
      grantFolder: async (path, expectedIdentity) => {
        order.push(`grant ${path}:${expectedIdentity}`);
        return true;
      },
      inspect: async (path) => {
        order.push(`inspect ${path}`);
        return { ...base, path, scope: "folder" };
      },
      rehydrate: async (path) => void order.push(`rehydrate ${path}`),
      announceGranted: (path) => void order.push(`announce ${path}`),
    });
    expect(trusted).toBe(true);
    expect(order).toEqual([
      "grant /code:folder-id",
      "inspect /code/repo",
      "rehydrate /code/repo",
      "announce /code/repo",
    ]);
  });

  it("changes nothing when the native confirmation is declined", async () => {
    const rehydrate = vi.fn(async () => {});
    const inspect = vi.fn(async () => ({ ...base, scope: "inert" as const }));
    const announceGranted = vi.fn();
    const trusted = await trustInertParentFolder("/code/repo", folder, {
      grantFolder: async () => false,
      inspect,
      rehydrate,
      announceGranted,
    });
    expect(trusted).toBe(false);
    expect(inspect).not.toHaveBeenCalled();
    expect(rehydrate).not.toHaveBeenCalled();
    expect(announceGranted).not.toHaveBeenCalled();
  });

  it("does not rehydrate or announce if the repository is still not fully trusted", async () => {
    const rehydrate = vi.fn(async () => {});
    const announceGranted = vi.fn();
    const trusted = await trustInertParentFolder("/code/repo", folder, {
      grantFolder: async () => true,
      inspect: async () => ({ ...base, scope: "inert" }),
      rehydrate,
      announceGranted,
    });
    expect(trusted).toBe(false);
    expect(rehydrate).not.toHaveBeenCalled();
    expect(announceGranted).not.toHaveBeenCalled();
  });
});
