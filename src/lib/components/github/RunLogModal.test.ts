import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import RunLogModal from "./RunLogModal.svelte";

describe("RunLogModal", () => {
  it("renders the dialog shell with title, run id, and close action when open", () => {
    const { body } = render(RunLogModal, {
      props: {
        open: true,
        repoPath: "/fixture/repo",
        runId: 4242,
        title: "CI / rust-tests",
        url: "https://github.com/acme/gitpulse/actions/runs/4242",
      },
    });
    expect(body).toContain('role="dialog"');
    expect(body).toContain("Failed log: CI / rust-tests");
    expect(body).toContain("Actions run #4242");
    expect(body).toContain("Open on GitHub");
    expect(body).toContain("Close");
  });

  it("omits dialog content when closed", () => {
    const { body } = render(RunLogModal, {
      props: {
        open: false,
        repoPath: "/fixture/repo",
        runId: 4242,
        title: "CI / rust-tests",
      },
    });
    expect(body).not.toContain('role="dialog"');
  });

  it("invokes cmd_github_run_failed_log and exposes loading, error, and truncation states", () => {
    const source = readFileSync(new URL("./RunLogModal.svelte", import.meta.url), "utf8");
    expect(source).toContain('invoke<WorkflowRunLog>("cmd_github_run_failed_log"');
    expect(source).toContain('data-testid="run-log-loading"');
    expect(source).toContain('data-testid="run-log-error"');
    expect(source).toContain('data-testid="run-log-truncated"');
    expect(source).toContain('data-testid="run-log-content"');
  });
});
