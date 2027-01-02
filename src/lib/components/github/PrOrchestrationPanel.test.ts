// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import { DEPENDENCY_POLICY_HELP } from "../../github/mergePlan";
import PrOrchestrationPanel from "./PrOrchestrationPanel.svelte";

const source = readFileSync(new URL("./PrOrchestrationPanel.svelte", import.meta.url), "utf8");

describe("PrOrchestrationPanel dependency choice", () => {
  const { body } = render(PrOrchestrationPanel, { props: { repoPath: "/r" } });
  const select = /<select\b[\s\S]*?<\/select>/.exec(body)?.[0] ?? "";

  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "PrOrchestrationPanel.svelte" });
    expect(warnings).toEqual([]);
  });

  it("starts at waiting for all dependencies and offers one other choice", () => {
    expect(select).toMatch(/<option value="strict" selected(="")?>Wait for all/);
    expect(select).toMatch(/<option value="stacked_only">Ignore guessed ones/);
    expect(select.match(/<option/g)).toHaveLength(2);
  });

  it("describes the current choice in words the select points at", () => {
    const id = /aria-describedby="([^"]+)"/.exec(select)?.[1];
    expect(id).toBeTruthy();
    const help = new RegExp(`<p id="${id}"[^>]*>([\\s\\S]*?)</p>`).exec(body)?.[1];
    expect(help).toContain(DEPENDENCY_POLICY_HELP.strict);
  });

  // The plan only appears after a backend answer, which a server render cannot
  // give, so what a switch and an approval do is read from the source.
  it("takes the plan and its approval away when the choice changes", () => {
    const choose = source.slice(source.indexOf("function choosePolicy("), source.indexOf("function actionTone("));
    expect(source).toContain("onchange={(event) => choosePolicy(event.currentTarget.value)}");
    expect(source).toContain("disabled={analyzeLoading || executeLoading}");
    for (const reset of ["dryRunPlan = null;", 'approvalReceipt = "";', "executeConfirmed = false;"]) {
      expect(choose).toContain(reset);
    }
  });

  it("executes a plan with the choice it was made with", () => {
    expect(source).toContain("dependencyPolicy: dryRunPlan.dependency_policy,");
  });

  it("names what a plan ignored inside the approval box, before the confirmation", () => {
    const approval = source.slice(source.indexOf('data-testid="pr-orchestrate-approval"'));
    const summary = approval.indexOf('data-testid="pr-plan-ignored-summary"');
    expect(summary).toBeGreaterThan(0);
    expect(summary).toBeLessThan(approval.indexOf('ariaLabel="Confirm batch execution"'));
    expect(source).toContain("ignoredDependencyLines(dryRunPlan)");
    expect(source).toContain('data-testid="pr-plan-ignored-deps"');
  });

  it("offers Execute only for a receipt with the whole hash, which a click fills in", () => {
    expect(source).toContain("receiptNamesPlan(approvalReceipt, dryRunPlan.plan_hash) &&");
    expect(source).toContain("onclick={() => (approvalReceipt = planHash)}");
  });
});

describe("PrOrchestrationPanel repository switch and async guards", () => {
  it("creates async guards for sync, analyze, and execute and cancels them on repo/baseRef switch or unmount", () => {
    expect(source).toContain("let syncGuard: AsyncGuard | null = null;");
    expect(source).toContain("let analyzeGuard: AsyncGuard | null = null;");
    expect(source).toContain("let executeGuard: AsyncGuard | null = null;");
    expect(source).toContain("syncGuard?.cancel();");
    expect(source).toContain("analyzeGuard?.cancel();");
    expect(source).toContain("executeGuard?.cancel();");

    const resetEffect = source.slice(source.indexOf("void repoPath;"));
    expect(resetEffect).toContain("void baseRef;");
    expect(resetEffect).toContain("resetOrchestrationState()");
    expect(resetEffect).toContain("return () => {");
    expect(resetEffect).toContain("cancelPendingRequests();");
  });

  it("clears all local orchestration state on repository or baseRef change", () => {
    const resetFn = source.slice(
      source.indexOf("function resetOrchestrationState()"),
      source.indexOf("$effect(() => {\n    void repoPath;"),
    );
    for (const field of [
      "syncLoading = false;",
      "syncError = null;",
      "syncResult = null;",
      "analyzeLoading = false;",
      "analyzeError = null;",
      "clusterResult = null;",
      "dryRunPlan = null;",
      "planRepoPath = null;",
      'approvalReceipt = "";',
      'approvedBy = "";',
      "executeConfirmed = false;",
      "executeLoading = false;",
      "executeError = null;",
      "executeResult = null;",
    ]) {
      expect(resetFn).toContain(field);
    }
  });

  it("records planRepoPath when storing dryRunPlan and fails closed before executing a stale plan", () => {
    expect(source).toContain("planRepoPath = targetRepo;");
    const execFn = source.slice(source.indexOf("async function runExecutePlan()"));
    expect(execFn).toContain("if (planRepoPath !== targetRepo)");
    expect(execFn).toContain("executeError =");
  });

  it("scopes onExecuted to targetRepo and reports off-repo execution outcomes via toastStore", () => {
    expect(source).toContain("onExecuted?: (message: string, repoPath: string) => void;");
    const execFn = source.slice(source.indexOf("async function runExecutePlan()"));
    expect(execFn).toContain("const targetRepo = repoPath;");
    expect(execFn).toContain("if (!guard.isLive() || repoPath !== targetRepo)");
    expect(execFn).toContain("toastStore.success(");
    expect(execFn).toContain("toastStore.error(");
    expect(execFn).toMatch(/onExecuted\?\.\([\s\S]*?targetRepo,?\s*\);/);
  });
});
