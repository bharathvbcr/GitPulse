import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CiInspectorSheet from "./CiInspectorSheet.svelte";

const sheetSource = readFileSync(new URL("./CiInspectorSheet.svelte", import.meta.url), "utf8");
const prDetailSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
const panelSource = readFileSync(new URL("../GitHubPanel.svelte", import.meta.url), "utf8");

describe("CiInspectorSheet", () => {
  it("renders split-pane dialog with rerun and agent handoff controls", () => {
    const { body } = render(CiInspectorSheet, {
      props: {
        repoPath: "/tmp/repo",
        target: {
          kind: "run",
          runId: 4242,
          title: "CI / Rust Tests",
          workflowName: "CI",
          branch: "feat/ci-inspector",
          headSha: "deadbeef1234",
          url: "https://github.com/acme/gitpulse/actions/runs/4242",
          outcome: "failed",
        },
        onClose: () => {},
      },
    });

    expect(body).toContain('data-testid="ci-inspector-sheet"');
    expect(body).toContain('data-testid="ci-inspector-left-pane"');
    expect(body).toContain('data-testid="ci-inspector-right-pane"');
    expect(body).toContain('data-testid="ci-rerun-failed-btn"');
    expect(body).toContain('data-testid="ci-rerun-all-btn"');
    expect(body).toContain('data-testid="ci-preview-fix-lane-btn"');
    expect(body).toContain('data-testid="ci-send-to-agent-btn"');
    expect(body).toContain("Run #4242");
    expect(body).toContain("Re-run failed");
    expect(body).toContain("Re-run all");
    expect(body).toContain("Send failure to agent");
  });

  it("wires on-demand IPC commands with zero background timers", () => {
    expect(sheetSource).toContain('"cmd_github_pr_checks"');
    expect(sheetSource).toContain('"cmd_github_run_jobs"');
    expect(sheetSource).toContain('"cmd_github_run_failed_log"');
    expect(sheetSource).toContain('"cmd_github_check_annotations"');
    expect(sheetSource).toContain('"cmd_github_ci_autofix_preview"');
    expect(sheetSource).toContain('"cmd_github_rerun_run"');
    expect(sheetSource).toContain("failedOnly");
    expect(sheetSource).not.toContain("setInterval");
    expect(sheetSource).not.toContain("createAdaptiveTimer");
  });

  it("is accessible from both PullRequestDetail and GitHubPanel", () => {
    expect(prDetailSource).toContain('data-testid="pr-ci-status-btn"');
    expect(prDetailSource).toContain('data-testid="pr-load-ci-annotations-btn"');
    expect(prDetailSource).toContain("<CiInspectorSheet");
    expect(panelSource).toContain('data-testid="github-run-inspect-btn"');
    expect(panelSource).toContain("<CiInspectorSheet");
  });
});
