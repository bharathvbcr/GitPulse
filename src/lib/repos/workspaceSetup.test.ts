import { describe, expect, it, vi } from "vitest";
import {
  canSubmitWorkspaceSetup,
  completeWorkspaceTrustAdmission,
  describeFolderCheck,
  describePreflightBadge,
  isAlreadyTrusted,
  shouldTransitionOpenToInit,
  type WorkspaceTargetInspection,
} from "./workspaceSetup";
import type { InvokeFn } from "../stores/graphStore";

function baseInspection(overrides: Partial<WorkspaceTargetInspection> = {}): WorkspaceTargetInspection {
  return {
    mode: "clone",
    default_parent_dir: "/Users/alex/Projects",
    resolved_path: "/Users/alex/Projects/starter-kit",
    repo_status: "not_found",
    collision: null,
    error: null,
    trust: {
      state: "untrusted",
      covered_by_folder: null,
      can_trust_parent_folder: true,
      parent_folder: {
        path: "/Users/alex/Projects",
        identity: "folder-id-1",
        refused: null,
        trusted: false,
      },
      repo_trust: null,
      requires_confirmation: true,
      summary: "Will prompt once for native trust confirmation",
    },
    ...overrides,
  };
}

describe("workspaceSetup preflight helpers", () => {
  it("transitions Open local inline to Initialize new on a non-Git directory", () => {
    const nonGit = baseInspection({
      mode: "open",
      resolved_path: "/Users/alex/Projects/scratch",
      repo_status: "non_git_dir",
    });
    expect(shouldTransitionOpenToInit("open", nonGit)).toBe(true);
    expect(shouldTransitionOpenToInit("init", nonGit)).toBe(false);
    expect(shouldTransitionOpenToInit("open", baseInspection({ mode: "open", repo_status: "git_repo" }))).toBe(false);
  });

  it("blocks submit on clone collision or invalid depth", () => {
    const ready = baseInspection();
    expect(
      canSubmitWorkspaceSetup({
        mode: "clone",
        path: "/Users/alex/Projects",
        url: "https://github.com/waylode/starter-kit.git",
        depthInvalid: false,
        isBusy: false,
        inspecting: false,
        inspection: ready,
      }),
    ).toBe(true);

    const collided = baseInspection({
      repo_status: "non_empty_dir",
      collision: "Directory already exists at /Users/alex/Projects/starter-kit",
    });
    expect(
      canSubmitWorkspaceSetup({
        mode: "clone",
        path: "/Users/alex/Projects",
        url: "https://github.com/waylode/starter-kit.git",
        depthInvalid: false,
        isBusy: false,
        inspecting: false,
        inspection: collided,
      }),
    ).toBe(false);

    expect(describePreflightBadge(collided, false)).toEqual({ tone: "danger", label: "Collision" });
    expect(describeFolderCheck("clone", collided).tone).toBe("danger");
  });

  it("recognizes trusted folder and trusted repo coverage", () => {
    expect(
      isAlreadyTrusted({
        state: "trusted_folder",
        covered_by_folder: "/Users/alex/Projects",
        can_trust_parent_folder: false,
        parent_folder: null,
        repo_trust: null,
        requires_confirmation: false,
        summary: "Covered by trusted folder /Users/alex/Projects",
      }),
    ).toBe(true);

    expect(
      isAlreadyTrusted({
        state: "inert",
        covered_by_folder: null,
        can_trust_parent_folder: true,
        parent_folder: null,
        repo_trust: null,
        requires_confirmation: true,
        summary: "Git reads allowed automatically",
      }),
    ).toBe(false);
  });
});

describe("completeWorkspaceTrustAdmission", () => {
  it("skips trust confirmation when user opts out", async () => {
    const invokeFn = vi.fn() as unknown as InvokeFn;
    const result = await completeWorkspaceTrustAdmission({
      repoPath: "/Users/alex/Projects/starter-kit",
      trustOnComplete: false,
      trustParentFolder: false,
      parentFolder: null,
      invokeFn,
    });
    expect(result).toEqual({ trusted: false, declined: false });
    expect(invokeFn).not.toHaveBeenCalled();
  });

  it("returns immediately when already covered by a trusted folder", async () => {
    const invokeFn = vi.fn(async (cmd: string) => {
      if (cmd === "cmd_repository_trust") {
        return {
          path: "/Users/alex/Projects/starter-kit",
          git_dir: "/Users/alex/Projects/starter-kit/.git",
          common_dir: "/Users/alex/Projects/starter-kit/.git",
          identity: "repo-id",
          scope: "folder",
          worktrees: 1,
        };
      }
      throw new Error(`Unexpected command ${cmd}`);
    }) as unknown as InvokeFn;

    const result = await completeWorkspaceTrustAdmission({
      repoPath: "/Users/alex/Projects/starter-kit",
      trustOnComplete: true,
      trustParentFolder: false,
      parentFolder: null,
      invokeFn,
    });
    expect(result).toEqual({ trusted: true, declined: false });
    expect(invokeFn).toHaveBeenCalledTimes(1);
  });

  it("grants repository trust through native confirmation when opted in", async () => {
    const calls: Array<{ cmd: string; args: unknown }> = [];
    const invokeFn = vi.fn(async (cmd: string, args?: unknown) => {
      calls.push({ cmd, args });
      if (cmd === "cmd_repository_trust") {
        return {
          path: "/Users/alex/Projects/starter-kit",
          git_dir: "/Users/alex/Projects/starter-kit/.git",
          common_dir: "/Users/alex/Projects/starter-kit/.git",
          identity: "repo-id-123",
          scope: "inert",
          worktrees: 1,
        };
      }
      if (cmd === "cmd_grant_repository_trust") {
        return undefined;
      }
      throw new Error(`Unexpected command ${cmd}`);
    }) as unknown as InvokeFn;

    const result = await completeWorkspaceTrustAdmission({
      repoPath: "/Users/alex/Projects/starter-kit",
      trustOnComplete: true,
      trustParentFolder: false,
      parentFolder: null,
      invokeFn,
    });
    expect(result).toEqual({ trusted: true, declined: false });
    expect(calls[1]).toEqual({
      cmd: "cmd_grant_repository_trust",
      args: {
        repoPath: "/Users/alex/Projects/starter-kit",
        expectedIdentity: "repo-id-123",
      },
    });
  });

  it("grants trusted folder when parent folder trust is selected", async () => {
    let trustCalls = 0;
    const calls: Array<{ cmd: string; args: unknown }> = [];
    const invokeFn = vi.fn(async (cmd: string, args?: unknown) => {
      calls.push({ cmd, args });
      if (cmd === "cmd_repository_trust") {
        trustCalls += 1;
        return {
          path: "/Users/alex/Projects/starter-kit",
          git_dir: "/Users/alex/Projects/starter-kit/.git",
          common_dir: "/Users/alex/Projects/starter-kit/.git",
          identity: "repo-id-123",
          scope: trustCalls === 1 ? "none" : "folder",
          worktrees: 1,
        };
      }
      if (cmd === "cmd_grant_trusted_folder") {
        return true;
      }
      throw new Error(`Unexpected command ${cmd}`);
    }) as unknown as InvokeFn;

    const result = await completeWorkspaceTrustAdmission({
      repoPath: "/Users/alex/Projects/starter-kit",
      trustOnComplete: true,
      trustParentFolder: true,
      parentFolder: {
        path: "/Users/alex/Projects",
        identity: "folder-id-1",
        refused: null,
        trusted: false,
      },
      invokeFn,
    });
    expect(result).toEqual({ trusted: true, declined: false });
    expect(calls.map((c) => c.cmd)).toEqual([
      "cmd_repository_trust",
      "cmd_grant_trusted_folder",
      "cmd_repository_trust",
    ]);
  });
});
