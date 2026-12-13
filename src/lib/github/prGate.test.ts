import { describe, expect, it } from "vitest";
import { DEVCOUNCIL_ACTION_DOCS_URL, resolvePrGateView } from "./prGate";
import type { PullRequestDetail } from "./types";

function makeDetail(overrides: Partial<PullRequestDetail> = {}): PullRequestDetail {
  return {
    number: 12,
    title: "Example PR",
    state: "OPEN",
    url: "https://github.com/acme/repo/pull/12",
    is_draft: false,
    author: "ada",
    head_ref: "feat/gate",
    base_ref: "main",
    head_oid: "a".repeat(40),
    body: "PR body",
    body_truncated: false,
    additions: 10,
    deletions: 2,
    changed_files: 3,
    mergeable: "MERGEABLE",
    merge_state: "CLEAN",
    review_decision: "",
    ci_status: "success",
    status_checks: [],
    pr_gate_check: null,
    pr_gate_summary: null,
    ...overrides,
  };
}

describe("resolvePrGateView", () => {
  it("returns explicit not_configured state with setup link when pr_gate_check is absent", () => {
    const view = resolvePrGateView(makeDetail({ pr_gate_check: null }));
    expect(view.tone).toBe("not_configured");
    expect(view.chipTone).toBe("neutral");
    expect(view.label).toBe("Not configured on GitHub");
    expect(view.linkUrl).toBe(DEVCOUNCIL_ACTION_DOCS_URL);
    expect(view.linkLabel).toBe("Setup guide");
  });

  it("maps success, failure, pending, and error check states accurately", () => {
    const pass = resolvePrGateView(
      makeDetail({
        pr_gate_check: {
          context: "devcouncil/pr-gate",
          state: "success",
          conclusion: "SUCCESS",
          description: "0 blocking, 1 advisory",
          target_url: "https://github.com/acme/repo/actions/runs/1",
        },
      }),
    );
    expect(pass.tone).toBe("success");
    expect(pass.chipTone).toBe("ok");
    expect(pass.label).toBe("Passed");
    expect(pass.description).toBe("0 blocking, 1 advisory");
    expect(pass.linkUrl).toBe("https://github.com/acme/repo/actions/runs/1");

    const fail = resolvePrGateView(
      makeDetail({
        pr_gate_check: {
          context: "devcouncil/pr-gate",
          state: "failure",
          conclusion: "FAILURE",
          description: "2 blocking findings",
          target_url: "https://github.com/acme/repo/actions/runs/2",
        },
      }),
    );
    expect(fail.tone).toBe("failure");
    expect(fail.chipTone).toBe("danger");
    expect(fail.label).toBe("Failed");

    const pending = resolvePrGateView(
      makeDetail({
        pr_gate_check: {
          context: "devcouncil/pr-gate",
          state: "pending",
          conclusion: "PENDING",
          description: "Running gate",
          target_url: "",
        },
      }),
    );
    expect(pending.tone).toBe("pending");
    expect(pending.chipTone).toBe("warn");
    expect(pending.label).toBe("Pending");
    expect(pending.linkUrl).toBeNull();

    const err = resolvePrGateView(
      makeDetail({
        pr_gate_check: {
          context: "devcouncil/pr-gate",
          state: "error",
          conclusion: "ERROR",
          description: "Degraded run",
          target_url: "javascript:alert(1)",
        },
      }),
    );
    expect(err.tone).toBe("error");
    expect(err.chipTone).toBe("danger");
    expect(err.linkUrl).toBeNull();
  });

  it("never infers a passing gate from unknown state values", () => {
    const unknown = resolvePrGateView(
      makeDetail({
        pr_gate_check: {
          context: "devcouncil/pr-gate",
          state: "unexpected",
          conclusion: "",
          description: "",
          target_url: "",
        },
      }),
    );
    expect(unknown.tone).toBe("error");
    expect(unknown.chipTone).toBe("danger");
  });

  it("carries parsed sticky summary metrics and falls back to comment_url when target_url is empty", () => {
    const view = resolvePrGateView(
      makeDetail({
        pr_gate_check: {
          context: "devcouncil/pr-gate",
          state: "failure",
          conclusion: "FAILURE",
          description: "Blocked",
          target_url: "",
        },
        pr_gate_summary: {
          outcome: "failure",
          blocking_count: 2,
          advisory_count: 1,
          changed_files: 4,
          affected_tests: 3,
          degraded_count: 0,
          sensitive_paths: 1,
          blast_radius_summary: "4 changed files · 3 affected tests · 1 sensitive path",
          comment_url: "https://github.com/acme/repo/pull/12#issuecomment-55",
        },
      }),
    );
    expect(view.summary?.blocking_count).toBe(2);
    expect(view.summary?.advisory_count).toBe(1);
    expect(view.linkUrl).toBe("https://github.com/acme/repo/pull/12#issuecomment-55");
  });
});
