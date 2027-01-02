import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { PrAction } from "../../github/types";

describe("PullRequestDetail preflight, checks, annotations, logs, and cross-PR ordering", () => {
  const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
  const createSource = readFileSync(new URL("./PullRequestCreate.svelte", import.meta.url), "utf8");
  const panelSource = readFileSync(new URL("../GitHubPanel.svelte", import.meta.url), "utf8");

  it("wires structured checks, expandable failure annotations, cached job logs, local preflight, and merge order IPCs", () => {
    expect(source).toContain('invoke<CheckRunAnnotationsReport>("cmd_github_pr_check_annotations"');
    expect(source).toContain('invoke<CheckRunLogsReport>("cmd_github_pr_check_logs"');
    expect(source).toContain('invoke<PrPreflightReport>("cmd_github_pr_preflight"');
    expect(source).toContain('invoke<PrOrderReport>("cmd_github_pr_order"');
    expect(source).toContain("Local Preflight");
    expect(source).toContain("Cross-PR Merge Order");
    expect(source).toContain('data-testid="pr-order-panel"');
    expect(source).toContain('data-testid="pr-check-logs"');
    expect(source).toContain('data-testid="pr-check-failed-steps"');
    expect(source).toContain('data-testid="pr-check-log-tail"');
    expect(source).toContain("Override preflight");
    expect(source).toContain("sharedPrOrder");
  });

  it("unlocks diagnostics for all check buckets, wires rerun/cancel IPCs, log search/steps, and diff annotation jumps", () => {
    expect(source).not.toContain('{#if check.bucket === "fail"}');
    // The one way these are sent confirms first: see checkActions.test.ts.
    expect(source).toContain("confirmAndRunCheckAction(repoPath, action, detail.repository)");
    expect(source).not.toContain("cmd_github_rerun_run");
    expect(source).not.toContain("cmd_github_cancel_run");
    expect(source).toContain('data-testid="pr-check-rerun-failed"');
    expect(source).toContain('data-testid="pr-check-rerun-job"');
    expect(source).toContain('data-testid="pr-check-cancel-run"');
    expect(source).toContain('data-testid="pr-check-log-steps"');
    expect(source).toContain('data-testid="pr-check-log-search"');
    expect(source).toContain('data-testid="pr-check-log-prev-error"');
    expect(source).toContain('data-testid="pr-check-log-next-error"');
    expect(source).toContain('data-testid="pr-check-annotation-jump"');
    expect(source).toContain("annotations={loadedAnnotations}");
    expect(source).toContain("jumpTarget={annotationJumpTarget}");
    expect(source).toContain("checkIsActionsJob(check)");
  });

  it("passes override_preflight and override_reason on create and merge actions", () => {
    expect(source).toContain("override_preflight: overridePreflight");
    expect(source).toContain("override_reason: trimmedReason");
    const mergeAction: PrAction = {
      kind: "merge",
      number: 42,
      method: "squash",
      delete_branch: false,
      head_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      override_preflight: true,
      override_reason: "Maintainer emergency override",
    };
    expect(mergeAction.override_preflight).toBe(true);
    expect(mergeAction.override_reason).toBe("Maintainer emergency override");

    const createAction: PrAction = {
      kind: "create",
      title: "Fix cache",
      body: "",
      base: "main",
      draft: false,
      override_preflight: true,
      override_reason: "Draft review requested",
    };
    expect(createAction.override_preflight).toBe(true);
    expect(createAction.override_reason).toBe("Draft review requested");
  });

  it("runs local preflight before opening a PR in PullRequestCreate.svelte", () => {
    expect(createSource).toContain('invoke<PrPreflightReport>("cmd_github_pr_preflight"');
    expect(createSource).toContain('data-testid="pr-create-preflight"');
    expect(createSource).toContain("override_preflight: overridePreflight");
    expect(createSource).toContain("override_reason: trimmedReason");
  });

  it("renders shared cached merge-order rank, dependency, and conflict badges on visiblePrs in GitHubPanel.svelte", () => {
    expect(panelSource).toContain('invoke<PrOrderReport>("cmd_github_pr_order"');
    expect(panelSource).toContain('data-testid="pr-order-rank"');
    expect(panelSource).toContain('data-testid="pr-order-deps"');
    expect(panelSource).toContain('data-testid="pr-order-conflicts"');
    expect(panelSource).toContain("sharedPrOrder={prOrder}");
  });

  it("mounts PrOrchestrationPanel at repo level in GitHubPanel.svelte wired to all four PR orchestration IPC commands", () => {
    expect(source).not.toContain("<PrOrchestrationPanel");
    expect(panelSource).toContain("<PrOrchestrationPanel");
    expect(panelSource).toContain('data-testid="repo-merge-queue-orchestration"');
    const orchSource = readFileSync(
      new URL("./PrOrchestrationPanel.svelte", import.meta.url),
      "utf8",
    );
    expect(orchSource).toContain('invoke<PrSyncResult>("cmd_github_pr_sync_refs"');
    expect(orchSource).toContain('invoke<PrClusterResult>("cmd_github_pr_cluster"');
    expect(orchSource).toContain('invoke<PrDryRunPlan>("cmd_github_pr_plan_dry_run"');
    expect(orchSource).toContain('invoke<PrExecuteResult>("cmd_github_pr_execute_plan"');
    expect(orchSource).toContain("sharedPrOrder");
    expect(orchSource).toContain("Stage-1 Patch-ID");
    expect(orchSource).toContain("Stage-2 AST Type-1 Exact");
    expect(orchSource).toContain("Advisory AST Overlaps");
    expect(orchSource).toContain("Explicit Approval Gate");
    expect(orchSource).toContain("skip_dependency");
    expect(orchSource).toContain("skip_cycle");
    expect(orchSource).toContain("skip dependency");
    expect(orchSource).toContain("skip cycle");
    expect(orchSource).toContain("dependencyPolicy");
    expect(orchSource).toContain('data-testid="pr-dependency-policy"');
    expect(orchSource).toContain('data-testid="pr-plan-blocked-by"');
  });
});

describe("PullRequestDetail reload keys", () => {
  const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");

  it("reloads and resets only when the repository or number changes, not per parent store publish", () => {
    // Props are getters; a parent passing `repoPath={$store.field}` hands down
    // a whole-store read. The effects key on a strictly-equal derived and the
    // load (which reads both props before its first await) runs untracked.
    expect(source).toContain("const detailKey = $derived(`${repoPath}:${number}`);");
    const reload = source.slice(source.indexOf("    void detailKey;\n    overridePreflight = false;"));
    expect(reload.slice(0, reload.indexOf("\n  });\n"))).toContain("untrack(() => void load());");
    const reset = source.slice(source.indexOf("    void detailKey;\n    diffGuard?.cancel();"));
    expect(reset.slice(0, reset.indexOf("\n  });\n"))).toContain('untrack(() => selectTab(initialTab ?? "overview"));');
  });
});

describe("PullRequestDetail review threads", () => {
  it("asks once for a head even when the answer holds nothing, so the effect cannot loop", () => {
    const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
    const at = source.indexOf("untrack(() => void loadThreads());");
    const effect = source.slice(source.lastIndexOf("$effect(", at), at);
    expect(effect).toContain("if (loadedThreadsKey === `${repoPath}:${number}:${head}`) return;");
    expect(effect).not.toContain("threads !== null");
  });
});

describe("PullRequestDetail background freshness", () => {
  const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
  const panel = readFileSync(new URL("../GitHubPanel.svelte", import.meta.url), "utf8");

  it("reloads in place when the listing row's version moves, without a reset", () => {
    // It used to reload on every repoStore publish by accident, which is what
    // kept its CI status fresh. The listing's own refresh now says when.
    expect(panel).toContain("revision={pr ? `${pr.updated_at}\\u0000${pr.ci_status}` : String(pinnedRevision)}");
    const start = source.indexOf("let loadedRevision = untrack(() => revision);");
    expect(start).toBeGreaterThan(-1);
    const effect = source.slice(start, source.indexOf("\n  });\n", start));
    expect(effect).toContain("if (next === loadedRevision) return;");
    expect(effect).toContain("untrack(() => void load());");
    // A push is announced rather than swapped in under the reader.
    expect(effect).toContain("if (untrack(() => newCommits)) return;");
    for (const reset of ['selectTab(', 'activeTab = "overview"', "overrideReason = \"\"", "expandedCheckKey = null"]) {
      expect(effect).not.toContain(reset);
    }
  });
});

describe("PullRequestDetail merge consent across an in-place reload", () => {
  const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");

  it("drops a ticked override when the reviewed head moves", () => {
    expect(source).toContain('const detailHead = $derived(detail?.head_oid ?? "");');
    const start = source.indexOf("void detailHead;");
    const effect = source.slice(start, source.indexOf("\n  });\n", start));
    expect(effect).toContain("overridePreflight = false;");
    expect(effect).toContain('overrideReason = "";');
  });

  it("records a diff under the head it was requested for, so a reload in between reads it again", () => {
    expect(source).toContain('let loadedDiffKey = $state("");');
    const load = source.slice(source.indexOf("async function loadDiff("), source.indexOf("function selectTab("));
    expect(load).toContain("loadedDiffKey = key;");
    // Only the key is built from the live detail, and only before the request.
    expect(load.match(/loadedDiffKey = /g)).toHaveLength(1);
    // The live head is only compared afterwards, to read the detail again.
    expect(load.slice(load.indexOf("await invoke")).match(/detail\?\.head_oid/g)).toHaveLength(1);
    expect(load).toContain('if (next && patchHeadState(next.head_oid, detail?.head_oid ?? "") === "other") void load();');
  });
});

describe("PullRequestDetail branch-protection checklist, fail-closed merge button, and lifecycle controls", () => {
  const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");

  it("renders the structured branch-protection checklist and fallback notice inside Local Preflight", () => {
    expect(source).toContain("buildBranchProtectionChecklist(detail, preflight)");
    expect(source).toContain('data-testid="pr-branch-protection-checklist"');
    expect(source).toContain('data-testid="pr-bp-item-{item.id}"');
    expect(source).toContain('data-testid="pr-branch-protection-fallback"');
  });

  it("disables Merge whenever preflight or branch protection blocks unless overridePreflight is toggled", () => {
    expect(source).toContain("const mergeBlocked = $derived(preflightBlocked || (detail !== null && detailBlocksMerge(detail, preflight)));");
    expect(source).toContain("const overrideOffered = $derived(mergeBlocked || (preflight === null && !preflightLoading));");
    expect(source).toContain("const mergeDisabled = $derived(");
    expect(source).toContain("busy || locked || Boolean(detail?.is_draft) || (mergeBlocked && !overridePreflight)");
    expect(source).toContain('data-testid="pr-merge-btn"');
    expect(source).toContain("disabled={mergeDisabled}");
    expect(source).toContain("preflightUnknownMergeabilityReason");
    expect(source).toContain('data-testid="pr-preflight-unknown-block"');
  });

  // Both run in harness/pull-requests.html, which this suite does not load.
  it("reads the detail again on Re-run and after a thread is resolved, not the preflight alone", () => {
    const from = source.indexOf("async function readMergeState()");
    expect(source.slice(from, source.indexOf("\n  }", from))).toContain("if (!newCommits) await load();");
    expect(source).toContain("onclick={() => void readMergeState()}");
    expect(source).not.toContain("onclick={() => void loadPreflight()}");
    expect(source).toContain('action.kind === "resolve_thread" ? readMergeState() : null');
  });

  it("keeps an unsaved title, base or description while the row is closed, until it is saved", () => {
    expect(source).toContain("if (composerDraftStore.has(editDraftKey)) editing = true;");
    expect(source).toContain("draftKey={editDraftKey}");
    expect(source).toContain("composerDraftStore.delete(editKeyAtSubmit);");
    // Text typed in a row opened again while the save ran is not what was saved.
    expect(source).toContain("if (kept && editAtSubmit && samePrEditText(kept, editAtSubmit)) composerDraftStore.delete(editKeyAtSubmit);");
  });

  it("exposes all 7 lifecycle controls including auto-merge in PullRequestDetail.svelte", () => {
    expect(source).toContain('data-testid="pr-lifecycle"');
    expect(source).toContain("PullRequestEditForm");
    expect(source).toContain("Mark ready for review…");
    expect(source).toContain("Convert to draft…");
    expect(source).toContain("Update branch…");
    expect(source).toContain("Rebase branch…");
    expect(source).toContain("Enable auto-merge…");
    expect(source).toContain("Disable auto-merge…");
    expect(source).toContain("Close…");
    expect(source).toContain("Reopen…");
    expect(source).toContain('kind: "enable_auto_merge"');
    expect(source).toContain('kind: "disable_auto_merge"');
    const autoMergeAction: PrAction = {
      kind: "enable_auto_merge",
      number: 42,
      method: "squash",
      head_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      override_preflight: false,
    };
    expect(autoMergeAction.kind).toBe("enable_auto_merge");
  });

  it("offers auto-merge only where the policy allows it, behind its own auto-merge gate", () => {
    expect(source).toContain("{:else if preflight?.auto_merge_allowed}");
    expect(source).toContain('onclick={() => void merge("auto")}');
    expect(source).toContain('onclick={() => void merge("now")}');
    expect(source).toContain("preflightBlocksAutoMerge");
    expect(source).toContain("detailBlocksAutoMerge");
    expect(source).toContain("const autoMergeDisabled = $derived(");
    expect(source.match(/disabled=\{mergeDisabled\}/g)).toHaveLength(1);
    expect(source.match(/disabled=\{autoMergeDisabled\}/g)).toHaveLength(1);
  });
});
