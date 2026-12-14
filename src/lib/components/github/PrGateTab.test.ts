import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PrGateTab from "./PrGateTab.svelte";
import type { PrGateLocalReport, PreReviewReport } from "../../github/types";

const BASE_OID = "1111111111111111111111111111111111111111";
const HEAD_OID = "2222222222222222222222222222222222222222";

const PASSING_REPORT: PrGateLocalReport = {
  schema: "devcouncil.pr_gate/v1",
  outcome: "success",
  exit_code: 0,
  should_post: true,
  status_context: "devcouncil/pr-gate",
  status_state: "success",
  status_description: "All deterministic checks passed.",
  mode: "local",
  base_sha: BASE_OID,
  head_sha: HEAD_OID,
  merge_base_sha: BASE_OID,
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
  gates_run: ["impact-risk"],
  coverage: { measured: true, status: "ok" },
  blast: {
    available: true,
    complete: true,
    head_sha: HEAD_OID,
    error: false,
    error_code: "",
    changed_files_count: 2,
    seeds_count: 2,
    impacted_count: 3,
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
};

const BLOCKING_REPORT: PrGateLocalReport = {
  ...PASSING_REPORT,
  outcome: "failure",
  exit_code: 1,
  status_state: "failure",
  status_description: "1 blocking finding detected.",
  summary: {
    ...PASSING_REPORT.summary,
    blocking_findings: 1,
  },
  findings: [
    {
      id: "broken-contract",
      gap_type: "architecture",
      severity: "error",
      blocking: true,
      hard_safety: false,
      path: "src/auth.ts",
      line: 19,
      message: "Removed exported symbol still referenced by 3 callers",
      evidence_redacted: "export function verify()",
    },
  ],
};

const DEGRADED_REPORT: PrGateLocalReport = {
  ...PASSING_REPORT,
  outcome: "error",
  exit_code: 2,
  status_state: "error",
  status_description: "PR Gate degraded.",
  error_code: "index_stale",
  summary: {
    ...PASSING_REPORT.summary,
    degraded: 1,
  },
  degraded: [
    {
      code: "index_stale",
      path: "src/auth.ts",
      message: "devmap pr-gate exited 2 (index stale)",
    },
  ],
};

const LAYERED_PRE_REVIEW: PreReviewReport = {
  mode: "inspect",
  read_only: true,
  branch: "feat/auth",
  base_oid: BASE_OID,
  head_oid: HEAD_OID,
  findings: [
    {
      file: "src/auth.ts",
      line: 19,
      severity: "error",
      category: "security",
      message: "Deterministic gate found unguarded auth path",
      redacted: false,
      source: "pr_gate",
    },
    {
      file: "src/session.ts",
      line: 42,
      severity: "warning",
      category: "correctness",
      message: "BYOK inspect spotted unchecked token expiry edge case",
      redacted: false,
      source: "byok_inspect",
    },
  ],
  counts: { error: 1, warning: 1 },
  recommendation: "deny",
  truncated: false,
  redactions_applied: 0,
  degraded: false,
  byok_backend: "manvi",
  byok_degraded: false,
};

const noop = () => {};

describe("PrGateTab", () => {
  it("renders Tier 1 offline pass state and quiet unconfigured BYOK state", () => {
    const { body } = render(PrGateTab, {
      props: {
        baseOid: BASE_OID,
        headOid: HEAD_OID,
        remoteChecks: [],
        report: PASSING_REPORT,
        running: false,
        runError: null,
        byokReport: null,
        byokRunning: false,
        byokError: null,
        byokConfigured: false,
        onRunGate: noop,
        onRunByokPreReview: noop,
        onOpenWorktree: noop,
        onCheckoutInPlace: noop,
        onAddComment: noop,
      },
    });

    expect(body).toContain('data-testid="pr-gate-tab"');
    expect(body).toContain('data-testid="pr-gate-run-btn"');
    expect(body).toContain('data-testid="pr-gate-outcome-chip">passed · exit 0</span>');
    expect(body).toContain('data-testid="pr-gate-byok-unconfigured"');
    expect(body).toContain("No local or BYOK model configured");
  });

  it("renders Tier 1 blocking findings with Add to review action and Tier 2 provenance tags", () => {
    const { body } = render(PrGateTab, {
      props: {
        baseOid: BASE_OID,
        headOid: HEAD_OID,
        remoteChecks: [
          {
            context: "devcouncil/pr-gate",
            state: "failure",
            raw_state: "FAILURE",
            description: "1 blocking finding",
            target_url: "https://github.com/org/repo/actions/runs/1",
          },
        ],
        report: BLOCKING_REPORT,
        running: false,
        runError: null,
        byokReport: LAYERED_PRE_REVIEW,
        byokRunning: false,
        byokError: null,
        byokConfigured: true,
        onRunGate: noop,
        onRunByokPreReview: noop,
        onOpenWorktree: noop,
        onCheckoutInPlace: noop,
        onAddComment: noop,
      },
    });

    expect(body).toContain("devcouncil/pr-gate");
    expect(body).toContain("Removed exported symbol still referenced by 3 callers");
    expect(body).toContain("Add to review");
    expect(body).toContain('data-testid="pr-gate-byok-run-btn"');
    expect(body).toContain("BYOK inspect spotted unchecked token expiry edge case");
    expect(body).toContain("byok_inspect");
    expect(body).toContain("deterministic · pr_gate");
  });

  it("renders degraded exit-2 banner when PR Gate is degraded", () => {
    const { body } = render(PrGateTab, {
      props: {
        baseOid: BASE_OID,
        headOid: HEAD_OID,
        remoteChecks: [],
        report: DEGRADED_REPORT,
        running: false,
        runError: null,
        byokReport: null,
        byokRunning: false,
        byokError: null,
        byokConfigured: false,
        onRunGate: noop,
        onRunByokPreReview: noop,
        onOpenWorktree: noop,
        onCheckoutInPlace: noop,
        onAddComment: noop,
      },
    });

    expect(body).toContain('data-testid="pr-gate-degraded-banner"');
    expect(body).toContain("degraded · exit 2");
    expect(body).toContain("index stale");
  });
});
