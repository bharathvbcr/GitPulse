// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import type { TrustPreview } from "./repositoryTrust";
import { INERT_BANNER_TEXT, trustInertRepository, trustNoticeKind } from "./trustNotice";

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
