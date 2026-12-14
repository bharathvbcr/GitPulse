import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import type { PullRequestInfo } from "../../github/types";

const invokeSpy = vi.fn();
vi.mock("../../ipc/invoke", () => ({
  invoke: invokeSpy,
}));

const { default: PullRequestQuickPopover } = await import("./PullRequestQuickPopover.svelte");
const source = readFileSync(new URL("./PullRequestQuickPopover.svelte", import.meta.url), "utf8");

function samplePr(overrides: Partial<PullRequestInfo> = {}): PullRequestInfo {
  return {
    number: 108,
    title: "Add inline PR quick popover",
    state: "OPEN",
    head_ref: "feat/pr-popover",
    base_ref: "main",
    url: "https://github.com/bharathvbcr/GitPulse/pull/108",
    is_draft: true,
    ci_status: "failure",
    created_at: "2026-12-10T10:00:00Z",
    updated_at: "2026-12-10T11:00:00Z",
    review_decision: "CHANGES_REQUESTED",
    first_review_at: "2026-12-10T10:30:00Z",
    is_cross_repository: false,
    ...overrides,
  };
}

describe("PullRequestQuickPopover", () => {
  it("renders cached PR metadata with zero IPC calls on open", () => {
    invokeSpy.mockClear();
    const { body } = render(PullRequestQuickPopover, {
      props: {
        open: true,
        anchor: null,
        repoPath: "/repo/gitpulse",
        pr: samplePr(),
        readAt: Date.now() - 5 * 60_000,
        onClose: () => {},
      },
    });

    expect(invokeSpy).not.toHaveBeenCalled();
    expect(body).toContain("#108");
    expect(body).toContain("Add inline PR quick popover");
    expect(body).toContain("feat/pr-popover → main");
    expect(body).toContain("draft");
    expect(body).toContain("checks failing");
    expect(body).toContain("changes requested");
    expect(body).toContain("Open in Remote");
    expect(body).toContain("Open on GitHub");
    expect(body).toContain("Load full details");
  });

  it("renders repository PR summary list in Fleet mode without IPC", () => {
    invokeSpy.mockClear();
    const { body } = render(PullRequestQuickPopover, {
      props: {
        open: true,
        anchor: null,
        repoPath: "/repo/gitpulse",
        prs: [samplePr({ number: 12, title: "First PR" }), samplePr({ number: 15, title: "Second PR" })],
        repoLabel: "GitPulse",
        readAt: Date.now() - 60_000,
        onClose: () => {},
      },
    });

    expect(invokeSpy).not.toHaveBeenCalled();
    expect(body).toContain("GitPulse");
    expect(body).toContain("#12");
    expect(body).toContain("First PR");
    expect(body).toContain("#15");
    expect(body).toContain("Second PR");
    expect(body).toContain("Remote");
  });

  it("uses portal, shared popover action with out:popoverExit, and has no a11y warnings", () => {
    expect(source).toContain('use:portal={"body"}');
    expect(source).toContain("use:popover={popoverOptions}");
    expect(source).toContain("out:popoverExit");
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });
});
