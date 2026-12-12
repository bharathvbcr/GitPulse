import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { COMMAND_DEADLINES_MS } from "../../ipc/invoke";

describe("PR Checks tab, expandable Actions runs, and failed log wiring", () => {
  it("registers network deadlines for cmd_github_run_jobs and cmd_github_run_failed_log", () => {
    expect(COMMAND_DEADLINES_MS.cmd_github_run_jobs).toBeGreaterThan(0);
    expect(COMMAND_DEADLINES_MS.cmd_github_run_failed_log).toBeGreaterThan(0);
  });

  it("wires Checks tab with failed count and on-demand RunFailureDetail in PullRequestDetail.svelte", () => {
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(source).toContain('data-testid="pr-checks-tab"');
    expect(source).toContain('data-testid="pr-checks-failed-count"');
    expect(source).toContain('data-testid="pr-checks-panel"');
    expect(source).toContain("<RunFailureDetail");
    expect(source).toContain('agentButtonLabel="Send to agent"');
  });

  it("wires expandable run rows with Fix with agent while keeping Cancel, Re-run, and Open actions in GitHubPanel.svelte", () => {
    const source = readFileSync(new URL("../GitHubPanel.svelte", import.meta.url), "utf8");
    expect(source).toContain('data-testid="actions-run-row"');
    expect(source).toContain("toggleRunExpanded(run.id)");
    expect(source).toContain("<RunFailureDetail");
    expect(source).toContain('agentButtonLabel="Fix with agent"');
    expect(source).toContain("cancelRun(run)");
    expect(source).toContain("rerunRun(run)");
    expect(source).toContain("openExternal(run.url)");
  });

  it("fetches jobs and failed logs on mount inside RunFailureDetail with retry and browser fallback", () => {
    const source = readFileSync(new URL("./RunFailureDetail.svelte", import.meta.url), "utf8");
    expect(source).toContain('"cmd_github_run_jobs"');
    expect(source).toContain('"cmd_github_run_failed_log"');
    expect(source).toContain('data-testid="ci-send-to-agent"');
    expect(source).toContain('data-testid="ci-send-to-mavi"');
    expect(source).toContain("Try again");
    expect(source).toContain("Open workflow run");
  });
});
