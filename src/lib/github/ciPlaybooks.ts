/**
 * Pure formatting and default-rule helpers for CI auto-fix playbooks.
 *
 * All newly created playbooks default to human-approved suggest mode
 * (`auto_launch: false`). Guardrail stop reasons are rendered verbatim with
 * exact remaining retries or cooldown seconds so developers see why a run
 * was held.
 */

import type { CiAutoFixPlaybook, PlaybookEvaluation, PlaybookSkipReason } from "./types";

/** Creates a default CI playbook in human-approved suggest mode (`auto_launch: false`). */
export function createDefaultPlaybook(index = 1): CiAutoFixPlaybook {
  return {
    id: `ci-fix-${index}`,
    name: `CI Fix Rule ${index}`,
    enabled: true,
    workflow_pattern: "*",
    check_pattern: "*",
    branch_prefix: "",
    launcher: "claude",
    instruction_template: "Diagnose the failing CI check from the log and apply the minimal fix.",
    max_retries: 3,
    cooldown_secs: 300,
    labels: ["ci-autofix"],
    auto_launch: false,
  };
}

/** Formats a cooldown duration in seconds into a compact human-readable span. */
export function formatCooldownSecs(secs: number): string {
  const clamped = Math.max(0, Math.ceil(secs));
  if (clamped < 60) return `${clamped}s`;
  const mins = Math.floor(clamped / 60);
  const rem = clamped % 60;
  return rem === 0 ? `${mins}m` : `${mins}m ${rem}s`;
}

/** Human-readable explanation for a `PlaybookSkipReason` guardrail stop. */
export function describePlaybookSkipReason(reason: PlaybookSkipReason): string {
  switch (reason.kind) {
    case "retry_budget_exhausted":
      return `Retry limit reached (${reason.attempts}/${reason.max_retries})`;
    case "cooldown_active":
      return `Cooldown active (${formatCooldownSecs(reason.retry_after_secs)} remaining)`;
    case "duplicate_head_sha":
      return `Already evaluated for commit ${reason.head_sha.slice(0, 7)}`;
    case "no_matching_playbook":
      return "No enabled playbook matches this workflow and branch";
    case "invalid_or_empty_branch":
      return "Run has no valid branch name";
    case "not_a_failure":
      return "Run did not finish as a failure";
  }
}

/** Returns true when a skip reason is a safety guardrail that supports manual override. */
export function isOverridableGuardrail(reason: PlaybookSkipReason): boolean {
  return (
    reason.kind === "retry_budget_exhausted" ||
    reason.kind === "cooldown_active" ||
    reason.kind === "duplicate_head_sha"
  );
}

/** Returns a compact summary badge for an evaluation trigger. */
export function formatTriggerBudget(evaluation: Extract<PlaybookEvaluation, { decision: "trigger" }>): string {
  const total = evaluation.attempt_number + evaluation.remaining_retries;
  return `run ${evaluation.attempt_number}/${total} · ${evaluation.remaining_retries} left`;
}
