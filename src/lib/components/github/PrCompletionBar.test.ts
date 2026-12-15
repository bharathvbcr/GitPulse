import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PrCompletionBar from "./PrCompletionBar.svelte";
import type { PullRequestDetail } from "../../github/types";

const baseDetail: PullRequestDetail = {
  number: 42,
  title: "Add completion workflow",
  state: "OPEN",
  url: "https://github.com/acme/gitpulse/pull/42",
  is_draft: false,
  author: "ada",
  head_ref: "feat/completion",
  base_ref: "main",
  head_oid: "c".repeat(40),
  body: "",
  body_truncated: false,
  additions: 10,
  deletions: 2,
  changed_files: 3,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  review_decision: "APPROVED",
  ci_status: "success",
  auto_merge: false,
};

function renderBar(overrides: Partial<PullRequestDetail> = {}) {
  return render(PrCompletionBar, {
    props: {
      detail: { ...baseDetail, ...overrides },
      onMerge: () => {},
      onLifecycle: () => {},
    },
  }).body;
}

describe("PrCompletionBar", () => {
  it("renders Ready for review as primary action for draft PRs and keeps Merge disabled", () => {
    const html = renderBar({ is_draft: true });
    expect(html).toContain('data-completion-stage="draft"');
    expect(html).toContain('data-action="ready"');
    expect(html).toContain("Ready for review…");
    expect(html).toContain("A draft cannot be merged");
    expect(html).toContain("Close PR…");
  });

  it("renders Update branch as primary action when behind base", () => {
    const html = renderBar({ merge_state: "BEHIND" });
    expect(html).toContain('data-completion-stage="behind"');
    expect(html).toContain('data-action="update_branch"');
    expect(html).toContain("Update branch…");
    expect(html).toContain("Enable auto-merge…");
    expect(html).toContain("Convert to draft…");
    expect(html).toContain("Close PR…");
  });

  it("renders Enable auto-merge as primary action when blocked or pending", () => {
    const html = renderBar({ merge_state: "BLOCKED", ci_status: "pending" });
    expect(html).toContain('data-completion-stage="blocked"');
    expect(html).toContain('data-action="enable_auto_merge"');
    expect(html).toContain("Enable auto-merge…");
  });

  it("renders Disable auto-merge as primary action when auto-merge is enabled", () => {
    const html = renderBar({ merge_state: "BLOCKED", auto_merge: true });
    expect(html).toContain('data-completion-stage="auto_merge"');
    expect(html).toContain('data-action="disable_auto_merge"');
    expect(html).toContain("Disable auto-merge…");
  });

  it("renders Merge as the sole primary action when clean", () => {
    const html = renderBar({ merge_state: "CLEAN", ci_status: "success" });
    expect(html).toContain('data-completion-stage="clean"');
    expect(html).toContain('data-action="merge"');
    expect(html.match(/Merge…/g)).toHaveLength(1);
    expect(html).toContain("Convert to draft…");
  });

  it("renders Reopen PR as primary action for closed PRs without merge controls", () => {
    const html = renderBar({ state: "CLOSED" });
    expect(html).toContain('data-completion-stage="closed"');
    expect(html).toContain('data-action="reopen"');
    expect(html).toContain("Reopen PR…");
    expect(html).not.toContain("Merge…");
    expect(html).not.toContain("Merge as");
  });
});
