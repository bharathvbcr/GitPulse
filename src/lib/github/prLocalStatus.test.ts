import { describe, expect, it } from "vitest";
import {
  FORK_CHIP_TOOLTIP,
  formatPrHeadRef,
  prWorktreeBranch,
  resolvePrLocalState,
  type RepoLocalSlice,
} from "./prLocalStatus";

function emptyRepo(overrides: Partial<RepoLocalSlice> = {}): RepoLocalSlice {
  return {
    currentBranch: "main",
    activeTabId: "tab-main",
    currentPath: "/work/gitpulse",
    branches: [{ name: "main", is_remote: false }],
    openTabs: [
      {
        id: "tab-main",
        path: "/work/gitpulse",
        label: "gitpulse",
        family: "fam:/work/gitpulse/.git",
        isActive: true,
        currentBranch: "main",
      },
    ],
    ...overrides,
  };
}

describe("formatPrHeadRef", () => {
  it("prefixes owner: for cross-repository pull requests with a known owner", () => {
    expect(
      formatPrHeadRef({ head_ref: "main", is_cross_repository: true, head_owner: "contributor" }),
    ).toBe("contributor:main");
  });

  it("falls back to head_ref when a fork owner is missing or whitespace (e.g. deleted fork)", () => {
    expect(formatPrHeadRef({ head_ref: "patch-1", is_cross_repository: true, head_owner: "" })).toBe(
      "patch-1",
    );
    expect(
      formatPrHeadRef({ head_ref: "patch-1", is_cross_repository: true, head_owner: "   " }),
    ).toBe("patch-1");
    expect(formatPrHeadRef({ head_ref: "patch-1", is_cross_repository: true })).toBe("patch-1");
  });

  it("never prefixes same-repository pull requests even when head_owner is populated", () => {
    expect(
      formatPrHeadRef({ head_ref: "feat/search", is_cross_repository: false, head_owner: "acme" }),
    ).toBe("feat/search");
    expect(formatPrHeadRef({ head_ref: "feat/search", head_owner: "acme" })).toBe("feat/search");
  });
});

describe("resolvePrLocalState", () => {
  it("never matches a fork PR whose head_ref is main against local main or active main checkout", () => {
    const forkPr = {
      number: 42,
      head_ref: "main",
      is_cross_repository: true,
      head_owner: "alice",
    };
    const repo = emptyRepo({
      currentBranch: "main",
      branches: [
        { name: "main", is_remote: false },
        { name: "origin/main", is_remote: true },
      ],
      openTabs: [
        {
          id: "tab-main",
          path: "/work/gitpulse",
          label: "gitpulse",
          family: "fam:/work/gitpulse/.git",
          isActive: true,
          currentBranch: "main",
        },
        {
          id: "tab-sibling",
          path: "/work/gitpulse-wt",
          label: "gitpulse-wt",
          family: "fam:/work/gitpulse/.git",
          isActive: false,
          currentBranch: "main",
        },
      ],
    });
    expect(resolvePrLocalState(forkPr, repo)).toBeNull();
  });

  it("matches a fork PR when pr/N is checked out in the active tab", () => {
    const forkPr = {
      number: 42,
      head_ref: "main",
      is_cross_repository: true,
      head_owner: "alice",
    };
    const state = resolvePrLocalState(
      forkPr,
      emptyRepo({
        currentBranch: prWorktreeBranch(42),
        branches: [
          { name: "main", is_remote: false },
          { name: "pr/42", is_remote: false },
        ],
      }),
    );
    expect(state).toMatchObject({
      kind: "checked_out",
      branch: "pr/42",
      label: "checked out",
      tone: "ok",
    });
  });

  it("matches a fork PR open in a sibling worktree tab in the same repository family", () => {
    const forkPr = {
      number: 42,
      head_ref: "main",
      is_cross_repository: true,
      head_owner: "alice",
    };
    const state = resolvePrLocalState(
      forkPr,
      emptyRepo({
        branches: [
          { name: "main", is_remote: false },
          { name: "pr/42", is_remote: false },
        ],
        openTabs: [
          {
            id: "tab-main",
            path: "/work/gitpulse",
            label: "gitpulse",
            family: "fam:/work/gitpulse/.git",
            isActive: true,
            currentBranch: "main",
          },
          {
            id: "tab-pr-42",
            path: "/work/gitpulse.pr-42",
            label: "gitpulse.pr-42",
            family: "fam:/work/gitpulse/.git",
            isActive: false,
            currentBranch: "pr/42",
          },
        ],
      }),
    );
    expect(state).toMatchObject({
      kind: "worktree_open",
      branch: "pr/42",
      tabId: "tab-pr-42",
      tabLabel: "gitpulse.pr-42",
      label: "worktree open",
      tone: "info",
    });
  });

  it("shows local pr/N when a worktree branch exists without an open sibling tab", () => {
    const forkPr = {
      number: 42,
      head_ref: "main",
      is_cross_repository: true,
      head_owner: "alice",
    };
    const state = resolvePrLocalState(
      forkPr,
      emptyRepo({
        branches: [
          { name: "main", is_remote: false },
          { name: "pr/42", is_remote: false },
        ],
      }),
    );
    expect(state).toMatchObject({
      kind: "local_branch",
      branch: "pr/42",
      isPrWorktreeBranch: true,
      label: "local pr/42",
      tone: "neutral",
    });
  });

  it("does not match a sibling tab belonging to a different repository family or with no family", () => {
    const pr = { number: 12, head_ref: "feat/ui", is_cross_repository: false };
    const differentFamily = resolvePrLocalState(
      pr,
      emptyRepo({
        openTabs: [
          {
            id: "tab-main",
            path: "/work/gitpulse",
            label: "gitpulse",
            family: "fam:/work/gitpulse/.git",
            isActive: true,
            currentBranch: "main",
          },
          {
            id: "tab-other-repo",
            path: "/work/other",
            label: "other",
            family: "fam:/work/other/.git",
            isActive: false,
            currentBranch: "feat/ui",
          },
        ],
      }),
    );
    expect(differentFamily).toBeNull();

    const unknownFamily = resolvePrLocalState(
      pr,
      emptyRepo({
        openTabs: [
          {
            id: "tab-main",
            path: "/work/gitpulse",
            label: "gitpulse",
            family: null,
            isActive: true,
            currentBranch: "main",
          },
          {
            id: "tab-other-repo",
            path: "/work/other",
            label: "other",
            family: null,
            isActive: false,
            currentBranch: "feat/ui",
          },
        ],
      }),
    );
    expect(unknownFamily).toBeNull();
  });

  it("matches same-repo PRs on head_ref across active checkout, sibling worktree, and local branches only", () => {
    const pr = { number: 9, head_ref: "feat/search", is_cross_repository: false };

    expect(
      resolvePrLocalState(pr, emptyRepo({ currentBranch: "feat/search" })),
    ).toMatchObject({
      kind: "checked_out",
      branch: "feat/search",
      label: "checked out",
    });

    expect(
      resolvePrLocalState(
        pr,
        emptyRepo({
          branches: [
            { name: "main", is_remote: false },
            { name: "feat/search", is_remote: false },
          ],
        }),
      ),
    ).toMatchObject({
      kind: "local_branch",
      branch: "feat/search",
      isPrWorktreeBranch: false,
      label: "local branch",
    });

    // Remote-tracking branches are not local checkouts.
    expect(
      resolvePrLocalState(
        pr,
        emptyRepo({
          branches: [
            { name: "main", is_remote: false },
            { name: "origin/feat/search", is_remote: true },
            { name: "feat/search", is_remote: true },
          ],
        }),
      ),
    ).toBeNull();
  });

  it("explains provenance and branch matching skips in FORK_CHIP_TOOLTIP", () => {
    expect(FORK_CHIP_TOOLTIP.toLowerCase()).toContain("provenance");
    expect(FORK_CHIP_TOOLTIP.toLowerCase()).toContain("fork");
  });
});
