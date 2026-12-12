import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import RunInspectorDrawer from "./RunInspectorDrawer.svelte";

describe("RunInspectorDrawer & PR Checks/Timeline integration", () => {
  it("renders drawer dialog when open and omits markup when closed", () => {
    const closed = render(RunInspectorDrawer, {
      props: {
        open: false,
        repoPath: "/repo",
        runId: 42,
        title: "CI",
        onClose: () => {},
      },
    });
    expect(closed.body).not.toContain('data-testid="run-inspector-drawer"');

    const opened = render(RunInspectorDrawer, {
      props: {
        open: true,
        repoPath: "/repo",
        runId: 42,
        title: "CI",
        subtitle: "main · pull_request",
        runUrl: "https://github.com/acme/gitpulse/actions/runs/42",
        onClose: () => {},
      },
    });
    expect(opened.body).toContain('data-testid="run-inspector-drawer"');
    expect(opened.body).toContain("CI");
    expect(opened.body).toContain("#42");
    expect(opened.body).toContain("main · pull_request");
  });

  it("wires Checks and Timeline tabs in PullRequestDetail and RunInspectorDrawer in GitHubPanel", () => {
    const prDetail = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    const discussionTab = readFileSync(
      new URL("./PullRequestDiscussionTab.svelte", import.meta.url),
      "utf8",
    );
    expect(prDetail).toContain('data-testid="pr-tab-checks"');
    expect(prDetail).toContain('data-testid="pr-tab-timeline"');
    expect(discussionTab).toContain('data-testid="pr-timeline-load-more"');
    expect(prDetail).toContain('cmd_github_pr_timeline');
    expect(prDetail).toContain("<RunInspectorDrawer");

    const drawer = readFileSync(new URL("./RunInspectorDrawer.svelte", import.meta.url), "utf8");
    expect(drawer).toContain("cmd_github_run_jobs");
    expect(drawer).toContain("cmd_github_job_log");
    expect(drawer).toContain("sendToAgentFromPage");
    expect(drawer).toContain("composeMaviThread");
    expect(drawer).toContain('data-testid="run-inspector-send-agent"');
    expect(drawer).toContain('data-testid="run-inspector-send-mavi"');

    const panel = readFileSync(new URL("../GitHubPanel.svelte", import.meta.url), "utf8");
    expect(panel).toContain("RunInspectorDrawer");
    expect(panel).toContain('data-testid="github-run-inspect-row"');
    expect(panel).toContain('data-testid="github-run-inspect-btn"');
  });
});
