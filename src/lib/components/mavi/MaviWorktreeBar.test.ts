import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviWorktreeBar from "./MaviWorktreeBar.svelte";
import MaviChanges from "./MaviChanges.svelte";
import { emptyThread } from "../../mavi/reduce";
import {
  buildMaviLandLane,
  commitMaviWorktree,
  createMaviPullRequest,
  deriveMaviWorktreeControls,
  inspectMaviWorktree,
  landMaviWorktree,
  summarizeBranchCi,
  type MaviBranchCiState,
  type MaviWorktreeState,
} from "../../mavi/worktreeActions";
import type { GitHubRunsReport } from "../../github/types";
import { repoStore } from "../../stores/repoStore";

const CLEAN_WT: MaviWorktreeState = {
  root: "/repos/app.wt-fix-retry-ab12",
  mainRoot: "/repos/app",
  branch: "mavi/fix-retry-ab12",
  targetBranch: "main",
  headOid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  dirtyFiles: 0,
  isLocked: false,
};

const DIRTY_WT: MaviWorktreeState = {
  ...CLEAN_WT,
  dirtyFiles: 3,
};

const PASSING_CI: MaviBranchCiState = {
  available: true,
  summary: {
    outcome: "passed",
    label: "CI passed (2/2)",
    url: "https://github.com/acme/app/actions/runs/42",
    workflowName: "CI",
    passedCount: 2,
    totalCount: 2,
  },
};

const NO_GITHUB_CI: MaviBranchCiState = {
  available: false,
  summary: null,
};

describe("Mavi worktree action state helpers", () => {
  it("hides Land and shows commit prompt when uncommitted changes exist", () => {
    const dirty = deriveMaviWorktreeControls(DIRTY_WT, PASSING_CI);
    expect(dirty.hasUncommittedChanges).toBe(true);
    expect(dirty.canLand).toBe(false);
    expect(dirty.showCommitPrompt).toBe(true);
    expect(dirty.showPrAction).toBe(true);
    expect(dirty.showCiPill).toBe(true);

    const clean = deriveMaviWorktreeControls(CLEAN_WT, PASSING_CI);
    expect(clean.hasUncommittedChanges).toBe(false);
    expect(clean.canLand).toBe(true);
    expect(clean.showCommitPrompt).toBe(false);
  });

  it("hides Create PR and CI pill cleanly when GitHub or gh is unavailable", () => {
    const controls = deriveMaviWorktreeControls(CLEAN_WT, NO_GITHUB_CI);
    expect(controls.canLand).toBe(true);
    expect(controls.showPrAction).toBe(false);
    expect(controls.showCiPill).toBe(false);
  });

  it("summarizes latest GitHub Actions runs on the branch", () => {
    const report: GitHubRunsReport = {
      available: true,
      checked: true,
      cli_present: true,
      owner: "acme",
      repo: "app",
      truncated: false,
      error: null,
      went_red: [],
      runs: [
        {
          id: 101,
          name: "Test",
          title: "Test",
          status: "completed",
          conclusion: "success",
          head_branch: "mavi/fix-retry-ab12",
          url: "https://github.com/acme/app/actions/runs/101",
          created_at: "",
          started_at: "",
          updated_at: "",
          head_sha: "abc123",
          event: "push",
          outcome: "passed",
        },
        {
          id: 102,
          name: "Lint",
          title: "Lint",
          status: "completed",
          conclusion: "success",
          head_branch: "mavi/fix-retry-ab12",
          url: "https://github.com/acme/app/actions/runs/102",
          created_at: "",
          started_at: "",
          updated_at: "",
          head_sha: "abc123",
          event: "push",
          outcome: "passed",
        },
        {
          id: 99,
          name: "CI",
          title: "Other branch",
          status: "completed",
          conclusion: "failure",
          head_branch: "main",
          url: "https://github.com/acme/app/actions/runs/99",
          created_at: "",
          started_at: "",
          updated_at: "",
          head_sha: "def456",
          event: "push",
          outcome: "failed",
        },
      ],
    };

    const summarized = summarizeBranchCi(report, "mavi/fix-retry-ab12");
    expect(summarized.available).toBe(true);
    expect(summarized.summary?.outcome).toBe("passed");
    expect(summarized.summary?.label).toBe("CI passed (2/2)");
    expect(summarized.summary?.url).toBe("https://github.com/acme/app/actions/runs/101");

    const unavailable = summarizeBranchCi({ ...report, available: false, cli_present: false }, "mavi/fix-retry-ab12");
    expect(unavailable).toEqual({ available: false, summary: null });
  });

  it("builds squash-by-default merge batch lanes for mavi/ branches", () => {
    const lane = buildMaviLandLane(CLEAN_WT);
    expect(lane.branch).toBe("mavi/fix-retry-ab12");
    expect(lane.worktree_path).toBe(CLEAN_WT.root);
    expect(lane.squash).toBe(true);
  });
});

describe("MaviWorktreeBar rendering", () => {
  it("renders branch chip, CI pill, Commit, Create PR, and Land when clean with GitHub available", () => {
    const { body } = render(MaviWorktreeBar, {
      props: {
        worktree: CLEAN_WT,
        ci: PASSING_CI,
        threadTitle: "Fix retry backoff on timeout",
        onRefresh: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-worktree-bar"');
    expect(body).toContain("mavi/fix-retry-ab12");
    expect(body).toContain("CI passed (2/2)");
    expect(body).toContain('data-testid="mavi-wt-commit-btn"');
    expect(body).toContain('data-testid="mavi-wt-pr-btn"');
    expect(body).toContain('data-testid="mavi-wt-land-btn"');
    expect(body).not.toContain('data-testid="mavi-wt-dirty-prompt"');
  });

  it("hides Land, disables Create PR, and shows a commit prompt when the worktree has uncommitted changes", () => {
    const { body } = render(MaviWorktreeBar, {
      props: {
        worktree: DIRTY_WT,
        ci: PASSING_CI,
        threadTitle: "Fix retry backoff on timeout",
        onRefresh: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-wt-dirty-prompt"');
    expect(body).toContain("3 uncommitted files");
    expect(body).toContain('data-testid="mavi-wt-commit-btn"');
    expect(body).toContain('data-testid="mavi-wt-pr-btn"');
    expect(body).toContain("Commit uncommitted changes before creating a pull request");
    expect(body).not.toContain('data-testid="mavi-wt-land-btn"');
  });

  it("hides Create PR and CI status cleanly when GitHub is unavailable", () => {
    const { body } = render(MaviWorktreeBar, {
      props: {
        worktree: CLEAN_WT,
        ci: NO_GITHUB_CI,
        threadTitle: "Fix retry backoff on timeout",
        onRefresh: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-wt-commit-btn"');
    expect(body).toContain('data-testid="mavi-wt-land-btn"');
    expect(body).not.toContain('data-testid="mavi-wt-pr-btn"');
    expect(body).not.toContain('data-testid="mavi-wt-ci"');
  });

  it("shows two-click confirmation text when landConfirm is armed", () => {
    const { body } = render(MaviWorktreeBar, {
      props: {
        worktree: CLEAN_WT,
        ci: PASSING_CI,
        threadTitle: "Fix retry backoff on timeout",
        landConfirm: true,
        onRefresh: () => {},
      },
    });
    expect(body).toContain("Confirm land into main");
  });
});

describe("MaviChanges footer shortcuts", () => {
  it("renders Commit changes and Land branch for clean worktrees", () => {
    const { body } = render(MaviChanges, {
      props: {
        thread: emptyThread(),
        root: CLEAN_WT.root,
        sessionId: "mavi-1",
        worktree: CLEAN_WT,
        onHide: () => {},
        onCommitChanges: () => {},
        onLandBranch: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-changes-footer"');
    expect(body).toContain("Commit changes");
    expect(body).toContain("Land branch");
  });

  it("hides Land branch and shows commit prompt in footer when dirty", () => {
    const { body } = render(MaviChanges, {
      props: {
        thread: emptyThread(),
        root: DIRTY_WT.root,
        sessionId: "mavi-1",
        worktree: DIRTY_WT,
        onHide: () => {},
        onCommitChanges: () => {},
        onLandBranch: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-changes-commit-btn"');
    expect(body).not.toContain('data-testid="mavi-changes-land-btn"');
    expect(body).toContain('data-testid="mavi-changes-dirty-prompt"');
  });

  it("omits footer shortcuts for non-worktree threads", () => {
    const { body } = render(MaviChanges, {
      props: {
        thread: emptyThread(),
        root: "/repos/app",
        sessionId: "mavi-1",
        worktree: null,
        onHide: () => {},
        onCommitChanges: () => {},
        onLandBranch: () => {},
      },
    });
    expect(body).not.toContain('data-testid="mavi-changes-footer"');
  });
});

describe("Mavi worktree IPC wiring", () => {
  it("inspectMaviWorktree returns null for main checkout and details for linked worktree", async () => {
    const invokeMock = vi.fn(async (cmd: string) => {
      if (cmd === "cmd_resolve_repo") {
        return { common_dir: "/repos/app/.git" };
      }
      if (cmd === "cmd_list_worktrees") {
        return [
          { path: "/repos/app", branch: "main", head: "111", is_main: true, is_bare: false, is_detached: false, is_locked: false, dirty_files: 0 },
          { path: "/repos/app.wt-fix-retry-ab12", branch: "mavi/fix-retry-ab12", head: "222", is_main: false, is_bare: false, is_detached: false, is_locked: false, dirty_files: 0 },
        ];
      }
      throw new Error(`unexpected ${cmd}`);
    });

    expect(await inspectMaviWorktree("/repos/app", invokeMock as never)).toBeNull();
    const wt = await inspectMaviWorktree("/repos/app.wt-fix-retry-ab12", invokeMock as never);
    expect(wt).toEqual({
      root: "/repos/app.wt-fix-retry-ab12",
      mainRoot: "/repos/app",
      branch: "mavi/fix-retry-ab12",
      targetBranch: "main",
      headOid: "222",
      dirtyFiles: 0,
      isLocked: false,
    });
  });

  it("stages unstaged and partially staged files and invokes cmd_commit", async () => {
    const calls: Array<{ cmd: string; args: unknown }> = [];
    const invokeMock = vi.fn(async (cmd: string, args: unknown) => {
      calls.push({ cmd, args });
      if (cmd === "cmd_get_status") {
        return [
          { path: "src/retry.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 10, deletions: 2 },
          { path: "src/partial.ts", status_code: "MM", is_staged: true, is_conflicted: false, additions: 4, deletions: 1 },
          { path: "src/alreadyStaged.ts", status_code: "M ", is_staged: true, is_conflicted: false, additions: 2, deletions: 0 },
        ];
      }
      if (cmd === "cmd_change_index") return { policy: null, output: 2 };
      if (cmd === "cmd_commit") return { policy: null, output: "committed" };
      throw new Error(`unexpected ${cmd}`);
    });

    await commitMaviWorktree(CLEAN_WT.root, "fix: retry backoff", invokeMock as never);
    expect(calls.map((c) => c.cmd)).toEqual(["cmd_get_status", "cmd_change_index", "cmd_commit"]);
    expect(calls[1]?.args).toEqual({
      repoPath: CLEAN_WT.root,
      filePaths: ["src/retry.ts", "src/partial.ts"],
      action: "stage",
    });
    expect(calls[2]?.args).toEqual({
      repoPath: CLEAN_WT.root,
      message: "fix: retry backoff",
      amend: false,
      allowSecrets: null,
    });
  });

  it("pushes via cmd_push and creates PR via cmd_github_pr_action", async () => {
    const calls: Array<{ cmd: string; args: unknown }> = [];
    const invokeMock = vi.fn(async (cmd: string, args: unknown) => {
      calls.push({ cmd, args });
      return { policy: null, output: "https://github.com/acme/app/pull/12" };
    });

    const result = await createMaviPullRequest(
      CLEAN_WT.root,
      CLEAN_WT.branch,
      { title: "Fix retry backoff", body: "", base: "main" },
      invokeMock as never,
    );
    expect(result.output).toContain("/pull/12");
    expect(calls.map((c) => c.cmd)).toEqual(["cmd_push", "cmd_github_pr_action"]);
  });

  it("lands clean Mavi worktree via cmd_worktree_merge_batch with targetBranch and squash: true", async () => {
    const trustSpy = vi.spyOn(repoStore, "trustRepo").mockResolvedValue(true);
    const invokeMock = vi.fn(async (cmd: string, args: unknown) => {
      if (cmd === "cmd_get_status") return [];
      expect(cmd).toBe("cmd_worktree_merge_batch");
      expect(args).toMatchObject({
        repoPath: CLEAN_WT.mainRoot,
        targetBranch: CLEAN_WT.targetBranch,
        removeWorktrees: true,
        lanes: [{ branch: CLEAN_WT.branch, worktree_path: CLEAN_WT.root, squash: true }],
      });
      return {
        target_branch: "main",
        outcomes: [{ branch: CLEAN_WT.branch, worktree_path: CLEAN_WT.root, ok: true, worktree_removed: true }],
      };
    });

    const res = await landMaviWorktree(CLEAN_WT, invokeMock as never);
    expect(res?.outcomes[0]?.ok).toBe(true);
    trustSpy.mockRestore();
  });

  it("refuses to land if worktree became dirty before cmd_worktree_merge_batch", async () => {
    const trustSpy = vi.spyOn(repoStore, "trustRepo").mockResolvedValue(true);
    const invokeMock = vi.fn(async (cmd: string) => {
      if (cmd === "cmd_get_status") {
        return [{ path: "src/dirty.ts", status_code: " M", is_staged: false, is_conflicted: false, additions: 1, deletions: 0 }];
      }
      throw new Error(`unexpected ${cmd}`);
    });

    await expect(landMaviWorktree(CLEAN_WT, invokeMock as never)).rejects.toThrow("uncommitted changes");
    expect(invokeMock).toHaveBeenCalledTimes(1);
    trustSpy.mockRestore();
  });
});
