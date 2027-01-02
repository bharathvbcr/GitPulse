// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import RebaseModal from "./RebaseModal.svelte";

const source = readFileSync(new URL("./RebaseModal.svelte", import.meta.url), "utf8");

/**
 * Execute is disabled for the plans the backend refuses ([Drop, Squash],
 * [Drop, Fixup], [Drop, Drop, Squash]). The rule itself is `rebasePlanProblem`
 * (planner.test.ts); this pins that the dialog consumes it for the button, the
 * message and the handler, so the rule cannot be bypassed from the UI.
 */
describe("RebaseModal plan validation", () => {
  it("derives the plan problem from the shared validator", () => {
    expect(source).toContain('import { rebasePlanProblem');
    expect(source).toContain("$derived(rebasePlanProblem(items))");
  });

  it("disables Execute and refuses to run while the plan has a problem", () => {
    expect(source).toMatch(/disabled=\{[^}]*planProblem !== null[^}]*\}/);
    expect(source).toMatch(/async function executeRebase\(\)[\s\S]*?planProblem !== null\) return;/);
  });

  it("says why, in an alert", () => {
    expect(source).toMatch(/\{#if planProblem\}\s*<p role="alert"[^>]*>\{planProblem\}<\/p>/);
  });

  it("renders closed without a plan problem", () => {
    const { body } = render(RebaseModal, { props: { isOpen: false } });
    expect(body).not.toContain("no kept commit");
  });
});

describe("RebaseModal stops", () => {
  it("offers the edit step", () => {
    expect(source).toContain('<option value="Edit">edit</option>');
  });

  it("closes on a paused rebase and passes on what git said about it", () => {
    expect(source).toMatch(
      /result\.output\?\.status === "paused" && result\.output\.detail\) \{\s*toastStore\.warning\([^)]*result\.output\.detail[^)]*\);\s*\}\s*onClose\?\.\(\);/,
    );
  });
});

/**
 * The plan list is the dialog's one scroller (max-h-80). A hard clip slices the
 * row at its edge in half; the shared edge fade softens it and the scroll
 * padding keeps a focused row out from under the fade band. Rendered proof of
 * the fade is the palette harness; this dialog has no harness page.
 */
describe("RebaseModal scroll edge", () => {
  it("fades the plan list's clipped edge and pads its scroll by the fade band", () => {
    expect(source).toContain('import { scrollEdgeFade } from "../ui/scrollEdgeFade";');
    expect(source).toMatch(/<div class="[^"]*overflow-y-auto[^"]*scroll-py-8[^"]*" data-dialog-body use:scrollEdgeFade>/);
    expect(source).toMatch(/overflow-y-auto scroll-py-8" data-dialog-body use:scrollEdgeFade>[\s\S]*?\{#each items as commit\}/);
  });
});

describe("RebaseModal range loading and modal states", () => {
  it("loads onto..HEAD from repoStore.listRebaseCommits and does not read graphStore", () => {
    expect(source).toContain("repoStore.listRebaseCommits");
    expect(source).not.toContain("graphStore");
    expect(source).not.toContain("planSignature");
  });

  it("wires the Onto input to a branch datalist from repoStore.branches with debounced reload and dirty-plan guard", () => {
    expect(source).toContain('id="rebase-onto"');
    expect(source).toContain('list="rebase-onto-branches"');
    expect(source).toContain('<datalist id="rebase-onto-branches">');
    expect(source).toContain("const branchesStore = repoStore.branches;");
    expect(source).toContain("oninput={handleOntoInput}");
    expect(source).toContain("setTimeout(");
    expect(source).toContain('data-testid="rebase-dirty-confirm"');
    expect(source).toContain("reqId !== loadRequestId");
  });

  it("renders explicit loading, empty-range, range-error, and alert execution-error states", () => {
    expect(source).toContain('data-testid="rebase-loading-state"');
    expect(source).toContain('data-testid="rebase-range-error"');
    expect(source).toContain('data-testid="rebase-empty-state"');
    expect(source).toMatch(/\{#if errorMsg\}\s*<div role="alert" class="gp-notice" data-tone="danger">/);
  });

  it("renders an empty-state explanation when opened with zero commits loaded", () => {
    const { body } = render(RebaseModal, { props: { isOpen: true } });
    expect(body).toContain('id="rebase-onto"');
    expect(body).toContain('id="rebase-onto-branches"');
    expect(body).toContain('data-testid="rebase-empty-state"');
    expect(body).toContain("No commits in");
  });
});

describe("RebaseModal autosquash and update-refs controls", () => {
  it("wires the Autosquash button to autosquashRebasePlan and passes updateRefs to repoStore.rebaseInteractive", () => {
    expect(source).toContain("autosquashRebasePlan");
    expect(source).toContain('data-testid="rebase-autosquash-btn"');
    expect(source).toContain("onclick={applyAutosquash}");
    expect(source).toContain("autosquashRebasePlan(items)");
    expect(source).toContain('label="Update stacked branch refs"');
    expect(source).toContain('testId="rebase-update-refs"');
    expect(source).toContain("repoStore.rebaseInteractive(targetOnto, steps, updateRefs)");
  });

  it("renders the Autosquash button and Update stacked branch refs checkbox when open", () => {
    const { body } = render(RebaseModal, { props: { isOpen: true } });
    expect(body).toContain('data-testid="rebase-autosquash-btn"');
    expect(body).toContain("Autosquash");
    expect(body).toContain('data-testid="rebase-update-refs"');
    expect(body).toContain("Update stacked branch refs");
  });
});

describe("RebaseModal initialOnto pre-fill", () => {
  it("accepts an optional initialOnto prop and prefers it over defaultBranch on open", () => {
    expect(source).toContain("initialOnto = null");
    expect(source).toContain("initialOnto?: string | null");
    expect(source).toContain('const resolvedOnto = initialOnto?.trim() || defaultBranch || "main";');
  });
});
