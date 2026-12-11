import { describe, expect, it } from "vitest";
import {
  describeGlabSetup,
  glabAuthLoginCommand,
  isGitLabForge,
  isGitLabHost,
} from "./gitlabSetup";
import { rowNeedsAttention, type WorkRow } from "../work/projection";

describe("gitlabSetup helpers", () => {
  it("recognizes gitlab.com and gitlab.* hosts", () => {
    expect(isGitLabHost("gitlab.com")).toBe(true);
    expect(isGitLabHost("gitlab.acme.org")).toBe(true);
    expect(isGitLabHost("sub.gitlab.com")).toBe(true);
    expect(isGitLabHost("github.com")).toBe(false);
    expect(isGitLabHost("")).toBe(false);
  });

  it("detects GitLab forge from discoveredForge including self-hosted domains", () => {
    expect(
      isGitLabForge(
        {
          kind: "git_lab",
          host: "git.corp.example",
          owner: "acme/platform",
          name: "core",
          full_path: "acme/platform/core",
        },
        null,
      ),
    ).toBe(true);

    expect(
      isGitLabForge(
        {
          kind: "git_hub",
          host: "github.com",
          owner: "acme",
          name: "app",
          full_path: "acme/app",
        },
        { host: "gitlab.com" },
      ),
    ).toBe(false);

    expect(isGitLabForge(null, { host: "gitlab.com" })).toBe(true);
  });

  it("builds host-specific glab auth login commands", () => {
    expect(glabAuthLoginCommand("gitlab.com")).toBe("glab auth login --hostname gitlab.com");
    expect(glabAuthLoginCommand("git.corp.example")).toBe("glab auth login --hostname git.corp.example");
    expect(glabAuthLoginCommand("")).toBe("glab auth login");
    expect(glabAuthLoginCommand("bad host; rm -rf")).toBe("glab auth login");
  });

  it("describes missing glab CLI vs unauthenticated host remediation", () => {
    const missing = describeGlabSetup(
      {
        cli_present: false,
        error: "GitLab CLI (`glab`) is not installed or not on PATH",
        host: "git.corp.example",
      },
      null,
    );
    expect(missing.cliMissing).toBe(true);
    expect(missing.title).toContain("glab");
    expect(missing.loginCommand).toBe("glab auth login --hostname git.corp.example");
    expect(missing.installHint).toContain("brew install glab");

    const unauth = describeGlabSetup(
      {
        cli_present: true,
        error: "GitLab CLI (`glab`) is not authenticated for gitlab.com.",
        host: "gitlab.com",
      },
      null,
    );
    expect(unauth.cliMissing).toBe(false);
    expect(unauth.title).toContain("gitlab.com");
    expect(unauth.loginCommand).toBe("glab auth login --hostname gitlab.com");
    expect(unauth.installHint).toBeNull();
  });

  it("triggers WorkRow attention states for normalized GitLab MR ci_status and review_decision", () => {
    const baseRow: WorkRow = {
      key: "task-1",
      title: "GitLab MR task",
      task: null,
      worktrees: [],
      operation: null,
      leases: [],
      grants: [],
      pullRequests: [
        {
          number: 12,
          title: "feat: glab adapter",
          state: "OPEN",
          head_ref: "feat/glab",
          base_ref: "main",
          url: "https://gitlab.com/acme/app/-/merge_requests/12",
          is_draft: false,
          ci_status: "success",
          created_at: "2026-01-01T00:00:00Z",
          updated_at: "2026-01-02T00:00:00Z",
          review_decision: "APPROVED",
          first_review_at: "",
        },
      ],
      runs: [],
      recentActions: [],
      claims: [],
      collisionCount: 0,
    };

    expect(rowNeedsAttention(baseRow)).toBe(false);

    expect(
      rowNeedsAttention({
        ...baseRow,
        pullRequests: [{ ...baseRow.pullRequests[0], ci_status: "failure" }],
      }),
    ).toBe(true);

    expect(
      rowNeedsAttention({
        ...baseRow,
        pullRequests: [{ ...baseRow.pullRequests[0], review_decision: "CHANGES_REQUESTED" }],
      }),
    ).toBe(true);
  });
});
