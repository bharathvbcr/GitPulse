import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PrGateTab from "./PrGateTab.svelte";
import type { PrGateLocalReport } from "../../github/types";

const BASE_SHA = "1111111111111111111111111111111111111111";
const HEAD_SHA = "2222222222222222222222222222222222222222";

function makeReport(overrides: Partial<PrGateLocalReport> = {}): PrGateLocalReport {
  return {
    schema: "devcouncil.pr_gate/v1",
    outcome: "success",
    exit_code: 0,
    should_post: true,
    status_context: "devcouncil/pr-gate",
    status_state: "success",
    status_description: "All deterministic gates passed",
    mode: "enforce",
    base_sha: BASE_SHA,
    head_sha: HEAD_SHA,
    merge_base_sha: BASE_SHA,
    error_code: "",
    summary: {
      changed_files: 2,
      blocking_findings: 0,
      advisory_findings: 0,
      hard_safety: 0,
      stub_allowed: 0,
      degraded: 0,
      notices: 0,
      sensitive_paths: 0,
      dependency_paths: 0,
      affected_tests: 1,
    },
    gates_run: ["secrets", "stubs", "blast"],
    coverage: { measured: false, status: "not_provided" },
    blast: {
      available: true,
      complete: true,
      head_sha: HEAD_SHA,
      error: false,
      error_code: "",
      changed_files_count: 2,
      seeds_count: 3,
      impacted_count: 5,
      affected_tests: ["src/auth.test.ts"],
      unattributed_count: 0,
      degraded: [],
      notices: [],
    },
    findings: [],
    stub_allowed: [],
    degraded: [],
    notices: [],
    sensitive_paths: [],
    dependency_paths: [],
    binary_available: true,
    ...overrides,
  };
}

describe("PrGateTab & PullRequestDetail Gate wiring", () => {
  it("renders blocked state, gates_run, blast qualification, sensitive/dependency paths, and findings", () => {
    const report = makeReport({
      outcome: "failure",
      exit_code: 1,
      summary: {
        changed_files: 2,
        blocking_findings: 1,
        advisory_findings: 0,
        hard_safety: 0,
        stub_allowed: 0,
        degraded: 0,
        notices: 0,
        sensitive_paths: 1,
        dependency_paths: 1,
        affected_tests: 1,
      },
      sensitive_paths: ["src/auth/token.ts"],
      dependency_paths: ["package.json"],
      findings: [
        {
          id: "f-1",
          gap_type: "stub",
          severity: "error",
          blocking: true,
          hard_safety: false,
          path: "src/auth/token.ts",
          line: 42,
          message: "Unfinished stub detected",
          evidence_redacted: "todo!()",
        },
      ],
    });

    const { body } = render(PrGateTab, {
      props: {
        baseOid: BASE_SHA,
        headOid: HEAD_SHA,
        remoteChecks: [
          {
            context: "devcouncil/pr-gate",
            state: "failure",
            raw_state: "FAILURE",
            description: "1 blocking finding",
            target_url: "https://github.com/acme/repo/checks/1",
          },
        ],
        report,
        changedFileCount: 2,
        onRunGate: () => {},
        onOpenWorktree: () => {},
        onCheckoutInPlace: () => {},
        onAddComment: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-gate-remote-checks"');
    expect(body).toContain("devcouncil/pr-gate: failure");
    expect(body).toContain("blocked · exit 1");
    expect(body).toContain("secrets");
    expect(body).toContain("src/auth/token.ts");
    expect(body).toContain("package.json");
    expect(body).toContain("Unfinished stub detected");
    expect(body).toContain('data-testid="pr-gate-add-finding-comment"');
    expect(body).toContain('data-testid="pr-gate-add-all-blocking"');
    expect(body).not.toContain('data-testid="pr-gate-degraded-banner"');
  });

  it("maps exit code 2 or missing binary to an amber degraded banner that never reads as passed", () => {
    const degradedReport = makeReport({
      outcome: "error",
      exit_code: 2,
      binary_available: false,
      degraded: [
        {
          code: "devcouncil_unavailable",
          path: "",
          message: "devcouncil binary is not installed",
        },
      ],
    });

    const { body } = render(PrGateTab, {
      props: {
        baseOid: BASE_SHA,
        headOid: HEAD_SHA,
        report: degradedReport,
        onRunGate: () => {},
        onOpenWorktree: () => {},
        onCheckoutInPlace: () => {},
        onAddComment: () => {},
      },
    });

    expect(body).toContain('data-testid="pr-gate-degraded-banner"');
    expect(body).toContain('data-tone="warn"');
    expect(body).toContain("degraded · exit 2");
    expect(body).toContain("devcouncil_unavailable");
    expect(body).toContain('data-testid="pr-gate-open-worktree-btn"');
    expect(body).toContain('data-testid="pr-gate-checkout-btn"');
    expect(body).not.toContain("passed · exit 0");
    expect(body).not.toContain('data-tone="ok"');
  });

  it("preserves explicit human confirmation on Merge pinned with head_oid in PullRequestDetail", () => {
    const prSource = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    expect(prSource).toContain('data-testid="pr-tab-gate"');
    expect(prSource).toContain('data-testid="pr-header-gate-chip"');
    expect(prSource).toContain("getImpactLayeredMany");
    expect(prSource).toContain("composeLayeredImpacts");
    expect(prSource).toContain("confirmAndRunPrAction");
    expect(prSource).toContain("head_oid: detail.head_oid");
    expect(prSource).toContain("Merge…");
  });

  it("enforces Primary edition boundary with zero relay or capability-gate references", () => {
    const prGateRs = readFileSync(new URL("../../../../src-tauri/src/github/pr_gate.rs", import.meta.url), "utf8");
    const preReviewRs = readFileSync(
      new URL("../../../../src-tauri/src/workbench/pre_review.rs", import.meta.url),
      "utf8",
    );
    for (const forbidden of [
      "RelayCapability",
      "evaluate_capability_gate",
      "RemoteControlConfig",
      "gitpulse-relay",
    ]) {
      expect(prGateRs).not.toContain(forbidden);
      expect(preReviewRs).not.toContain(forbidden);
    }
  });
});
