// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { PrDependencyPolicy, PrDryRunPlan } from "./types";

/** What each choice waits for and what it ignores, said beside the select. */
export const DEPENDENCY_POLICY_HELP: Record<PrDependencyPolicy, string> = {
  strict:
    "Nothing is ignored. A pull request waits for the one it is stacked on and for those its code depends on, which DevMap guesses.",
  stacked_only:
    "Ignored: code dependencies, which DevMap guesses. Still applied: stacked branches, conflicts, drafts, checks and branch protection.",
};

/**
 * One line for each pull request the plan merges although its code may need
 * another one that is skipped or comes later.
 */
export function ignoredDependencyLines(plan: Pick<PrDryRunPlan, "actions">): string[] {
  return plan.actions
    .filter((step) => step.ignored_dependencies.length > 0)
    .map((step) => `PR #${step.pr_number} does not wait for ${step.ignored_dependencies.map((n) => `#${n}`).join(", ")}`);
}

/**
 * Whether an approval receipt contains the whole hash of the plan it approves,
 * ignoring case. The backend refuses one that does not (`receipt_names_plan` in
 * src-tauri/src/github/orchestrate.rs); this only decides when Execute is offered.
 */
export function receiptNamesPlan(receipt: string, planHash: string): boolean {
  return planHash.length > 0 && receipt.toLowerCase().includes(planHash.toLowerCase());
}
