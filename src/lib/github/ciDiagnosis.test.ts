import { describe, expect, it } from "vitest";
import {
  buildCiAttentionSignal,
  buildCiDiagnosisPrompt,
  classifyCheckTone,
  findMatchingLineIndices,
  findWorkbenchRunForBranch,
  formatStepDuration,
  normalizeBranchRef,
  splitSearchSegments,
} from "./ciDiagnosis";
import { AGENT_MESSAGE_MAX_BYTES, messageProblem } from "../workbench/sendToAgent";
import type { TaskRun } from "../workbench/client";
import type { CiLogLine } from "./types";

function makeRun(overrides: Partial<TaskRun> = {}): TaskRun {
  return {
    id: "run-1",
    revision: 1,
    updated_at: 1000,
    kind: "external_terminal",
    task_id: "task-1",
    source_revision: 1,
    task_title: "Fix CI failure",
    repository_id: "repo-1",
    provider: "claude",
    permission_mode: "default",
    state: "running",
    cwd: "/tmp/repo",
    created_at: 900,
    expires_at: 2000,
    session_id: "sess-1",
    exit_code: null,
    reason: "",
    outcome_uncertain: false,
    head_ref: "refs/heads/feat/ci-log-viewer",
    ...overrides,
  };
}

describe("ciDiagnosis helpers", () => {
  it("normalizes branch refs and resolves the most relevant workbench run", () => {
    expect(normalizeBranchRef("refs/heads/feat/ci-log-viewer")).toBe("feat/ci-log-viewer");
    expect(normalizeBranchRef("feat/ci-log-viewer")).toBe("feat/ci-log-viewer");

    const exitedNewer = makeRun({
      id: "run-exited",
      state: "exited",
      updated_at: 5000,
      head_ref: "refs/heads/feat/ci-log-viewer",
    });
    const liveOlder = makeRun({
      id: "run-live",
      state: "running",
      updated_at: 3000,
      head_ref: "refs/heads/feat/ci-log-viewer",
    });
    const otherBranch = makeRun({
      id: "run-other",
      state: "running",
      updated_at: 9000,
      head_ref: "refs/heads/main",
    });

    const found = findWorkbenchRunForBranch("feat/ci-log-viewer", [
      exitedNewer,
      liveOlder,
      otherBranch,
    ]);
    expect(found?.id).toBe("run-live");
    expect(findWorkbenchRunForBranch("no-such-branch", [exitedNewer, liveOlder])).toBeNull();
  });

  it("sanitizes untrusted log excerpts and enforces AGENT_MESSAGE_MAX_BYTES", () => {
    const bigLines: CiLogLine[] = Array.from({ length: 400 }, (_, i) => ({
      line_number: i + 1,
      timestamp: "",
      text: `assertion failed \u001b[31m\u202e line ${i + 1}: ${"x".repeat(40)}`,
      is_error: i === 0,
      is_warning: false,
    }));

    const result = buildCiDiagnosisPrompt({
      workflowOrCheck: "CI / rust-tests",
      jobName: "rust-tests (ubuntu-latest)",
      stepName: "Run cargo test --workspace",
      branch: "feat/ci-log-viewer",
      headSha: "a".repeat(40),
      url: "https://github.com/acme/gitpulse/actions/runs/42",
      selectedLines: bigLines,
      note: "Please fix this panic",
    });

    expect(result.truncated).toBe(true);
    expect(result.byteLength).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(new TextEncoder().encode(result.text).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(messageProblem(result.text)).toBeNull();
    // Control chars / bidi overrides must not survive raw into the agent prompt.
    expect(result.text).not.toContain("\u001b");
    expect(result.text).not.toContain("\u202e");
  });

  it("finds search matches case-insensitively and splits highlight segments", () => {
    const lines: CiLogLine[] = [
      { line_number: 1, timestamp: "", text: "test ok", is_error: false, is_warning: false },
      { line_number: 2, timestamp: "", text: "Assertion failed", is_error: true, is_warning: false },
      { line_number: 3, timestamp: "", text: "1 assertion failed", is_error: false, is_warning: false },
    ];
    expect(findMatchingLineIndices(lines, "assertion")).toEqual([1, 2]);
    expect(splitSearchSegments("1 assertion failed", "assertion")).toEqual([
      { text: "1 ", match: false },
      { text: "assertion", match: true },
      { text: " failed", match: false },
    ]);
  });

  it("formats step durations and classifies check tones", () => {
    expect(formatStepDuration("2026-12-11T08:00:00Z", "2026-12-11T08:00:48Z")).toBe("48s");
    expect(formatStepDuration("2026-12-11T08:00:00Z", "2026-12-11T08:01:12Z")).toBe("1m 12s");
    expect(classifyCheckTone("COMPLETED", "FAILURE")).toBe("failed");
    expect(classifyCheckTone("IN_PROGRESS", "")).toBe("pending");
    expect(classifyCheckTone("COMPLETED", "SUCCESS")).toBe("passed");
  });

  it("builds a valid AttentionSignal only when head_sha is a full hex sha", () => {
    const valid = buildCiAttentionSignal({
      runId: 42,
      workflow: "CI",
      conclusion: "FAILURE",
      branch: "refs/heads/feat/ci-log-viewer",
      url: "https://github.com/acme/gitpulse/actions/runs/42",
      headSha: "a".repeat(40),
    });
    expect(valid).toEqual({
      source: "github",
      external_id: "42",
      kind: "ci_failed",
      conclusion: "failure",
      workflow: "CI",
      branch: "feat/ci-log-viewer",
      url: "https://github.com/acme/gitpulse/actions/runs/42",
      head_sha: "a".repeat(40),
    });

    expect(
      buildCiAttentionSignal({
        runId: 42,
        workflow: "CI",
        conclusion: "FAILURE",
        branch: "feat/ci-log-viewer",
        url: "",
        headSha: "short",
      }),
    ).toBeUndefined();
  });
});
