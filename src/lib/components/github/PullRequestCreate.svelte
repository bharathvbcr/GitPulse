<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * Opens a pull request from the current branch with `gh pr create`.
   *
   * The backend always passes `--head`, so gh never pushes or forks. A branch
   * that tracks no existing remote branch is pushed here first (unless the
   * reader turns that off), through the store's own secret-scanned push and
   * only after the confirmation has said so. Sending goes through
   * `confirmAndRunPrAction`.
   */
  import { untrack } from "svelte";
  import { invoke } from "../../ipc/invoke";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { verdictLabel } from "../../stores/harnessStore";
  import { repoStore } from "../../stores/repoStore";
  import { confirmAndRunPrAction } from "../../github/prActions";
  import type { PrPreflightReport } from "../../github/types";
  import {
    runPrTriage,
    triageRiskTone,
    type PrTriageReport,
  } from "../../stores/lappiStore";
  import ManviPrReviewPanel from "./ManviPrReviewPanel.svelte";
  import {
    composerDraftStore,
    confirmDiscardDraft,
    prCreateDraftKey,
    type PullRequestCreateDraft,
  } from "../../stores/composerDraftStore";

  let {
    repoPath,
    repository,
    headBranch,
    unpublished = false,
    defaultBase,
    onCreated,
    onCancel,
  }: {
    repoPath: string;
    /** The repository on screen, as `repositoryRef` names it. */
    repository: string;
    /** Null when HEAD is detached: there is nothing to open a PR from. */
    headBranch: string | null;
    /** The head branch tracks no existing remote branch, so pushing it first is offered. */
    unpublished?: boolean;
    defaultBase: string;
    onCreated: (message: string) => void;
    onCancel: () => void;
  } = $props();

  const initialDraftKey = untrack(() => prCreateDraftKey(repoPath, headBranch));
  const initialDraft = composerDraftStore.get<PullRequestCreateDraft>(initialDraftKey);

  let title = $state(initialDraft?.title ?? "");
  let body = $state(initialDraft?.body ?? "");
  // Seeded once from the saved draft or repository's default branch; the reader owns it after.
  let base = $state(untrack(() => initialDraft?.base ?? defaultBase));
  let draft = $state(initialDraft?.draft ?? false);
  // Off for a branch that is on GitHub already, only not tracked here.
  let pushFirst = $state(true);
  const publishing = $derived(unpublished && pushFirst);
  let busy = $state(false);
  let error = $state<string | null>(null);

  // Local branch preflight before opening a PR
  let preflight = $state<PrPreflightReport | null>(null);
  let preflightLoading = $state(false);
  let preflightError = $state<string | null>(null);
  let preflightGuard: AsyncGuard | null = null;
  let overridePreflight = $state(false);
  let overrideReason = $state("");

  function preflightTone(verdict: string): string {
    if (verdict === "ready") return "ok";
    if (verdict === "blocked") return "danger";
    if (verdict === "warn") return "warn";
    return "neutral";
  }

  async function loadPreflight(): Promise<PrPreflightReport | null> {
    if (!headBranch || !base.trim()) {
      preflight = null;
      preflightError = null;
      return null;
    }
    preflightGuard?.cancel();
    const guard = createAsyncGuard();
    preflightGuard = guard;
    preflightLoading = true;
    preflightError = null;
    try {
      const next = await invoke<PrPreflightReport>("cmd_github_pr_preflight", {
        repoPath,
        number: null,
        baseRef: base.trim(),
      });
      if (guard.isLive()) {
        preflight = next;
        return next;
      }
      return null;
    } catch (err) {
      if (guard.isLive()) {
        const copy = describeFailure({ verb: "run preflight for", object: headBranch }, err);
        preflightError = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
      }
      return null;
    } finally {
      if (guard.isLive()) preflightLoading = false;
    }
  }

  $effect(() => {
    void repoPath;
    void headBranch;
    const targetBase = base.trim();
    overridePreflight = false;
    overrideReason = "";
    if (!headBranch || !targetBase) {
      preflight = null;
      return;
    }
    void loadPreflight();
    return () => {
      preflightGuard?.cancel();
    };
  });

  const preflightBlocked = $derived(
    preflight !== null &&
      (preflight.verdict === "blocked" ||
        preflight.mergeability.state === "conflict" ||
        preflight.ci_note.status === "failed"),
  );

  const draftKey = $derived(prCreateDraftKey(repoPath, headBranch));
  let hydratedDraftKey = initialDraftKey;

  $effect(() => {
    const key = draftKey;
    if (key === hydratedDraftKey) return;
    hydratedDraftKey = key;
    const saved = composerDraftStore.get<PullRequestCreateDraft>(key);
    if (saved && saved.kind === "pr-create") {
      title = saved.title;
      body = saved.body;
      base = saved.base;
      draft = saved.draft;
    } else {
      title = "";
      body = "";
      base = untrack(() => defaultBase);
      draft = false;
    }
  });

  $effect(() => {
    const key = draftKey;
    if (hydratedDraftKey !== key) return;
    if (title !== "" || body !== "" || base !== defaultBase || draft) {
      composerDraftStore.set(key, { kind: "pr-create", title, body, base, draft });
    } else if (composerDraftStore.has(key)) {
      composerDraftStore.delete(key);
    }
  });

  const ready = $derived(!!headBranch && title.trim().length > 0 && base.trim().length > 0 && base.trim() !== headBranch);

  let triage = $state<PrTriageReport | null>(null);
  let triageLoading = $state(false);
  let triageError = $state<string | null>(null);
  let triageGuard: AsyncGuard | null = null;

  async function refreshBranchTriage(targetRepo: string, targetBase: string, targetHead: string) {
    triageGuard?.cancel();
    const guard = createAsyncGuard();
    triageGuard = guard;
    triageLoading = true;
    triageError = null;
    try {
      const report = await runPrTriage({
        repoPath: targetRepo,
        baseRef: targetBase,
        headRef: targetHead,
      });
      if (guard.isLive()) triage = report;
    } catch (err) {
      if (guard.isLive()) {
        const copy = describeFailure({ verb: "triage", object: `${targetHead} → ${targetBase}` }, err);
        triageError = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
      }
    } finally {
      if (guard.isLive()) triageLoading = false;
    }
  }

  $effect(() => {
    const targetRepo = repoPath;
    const targetHead = headBranch?.trim() ?? "";
    const targetBase = base.trim();
    if (!targetRepo || !targetHead || !targetBase || targetBase === targetHead) {
      triageGuard?.cancel();
      triage = null;
      triageLoading = false;
      triageError = null;
      return;
    }
    const timer = setTimeout(() => {
      void refreshBranchTriage(targetRepo, targetBase, targetHead);
    }, 200);
    return () => {
      clearTimeout(timer);
      triageGuard?.cancel();
    };
  });

  async function handleCancel() {
    const ok = await confirmDiscardDraft({
      dirty: title.trim().length > 0 || body.trim().length > 0,
      title: "Discard pull request draft?",
      message: "Your unsaved pull request title and description will be discarded.",
      confirmLabel: "Discard draft",
    });
    if (!ok) return;
    composerDraftStore.delete(draftKey);
    title = "";
    body = "";
    base = defaultBase;
    draft = false;
    onCancel();
  }

  /** Pushes the checked-out branch and sets its upstream. False says why in `error`. */
  async function publish(branch: string, target: ReturnType<typeof repoStore.captureTarget>): Promise<boolean> {
    // The push and gh both act on what is checked out now, not when the form was sent.
    if (headBranch !== branch) {
      error = `Couldn't push ${branch}: it is no longer the branch checked out here.`;
      return false;
    }
    const pushed = await repoStore.push(undefined, undefined, false, target);
    if (pushed.ok) return true;
    const copy = describeFailure({ verb: "push", object: branch }, pushed.error ?? pushed.cause);
    error = `${copy.headline} No pull request was opened.${copy.detail ? ` ${copy.detail}` : ""}`;
    return false;
  }

  async function submit() {
    if (!ready || busy || !headBranch) return;
    // Fixed before the first wait: a tab switch while the preflight loads must not
    // push in one repository and open the pull request in another.
    const branch = headBranch;
    const repo = repoPath;
    const shownRepository = repository;
    const target = repoStore.captureTarget();
    busy = true;
    error = null;
    try {
      let latestPreflight = preflight;
      if (!latestPreflight) {
        latestPreflight = await loadPreflight();
      }
      const isBlocked =
        latestPreflight?.verdict === "blocked" ||
        latestPreflight?.mergeability.state === "conflict" ||
        latestPreflight?.ci_note.status === "failed";
      if (isBlocked && !overridePreflight) {
        const details = latestPreflight?.blockers.length
          ? latestPreflight.blockers.join("; ")
          : "local preflight policy gate refused PR creation";
        error = `Preflight blocked PR creation: ${details}. Resolve blockers or check "Override preflight".`;
        return;
      }
      const trimmedReason = overrideReason.trim();
      const result = await confirmAndRunPrAction(
        repo,
        {
          kind: "create",
          title,
          body,
          base: base.trim(),
          draft,
          override_preflight: overridePreflight,
          ...(overridePreflight && trimmedReason ? { override_reason: trimmedReason } : {}),
        },
        shownRepository,
        { headBranch: branch, ...(publishing ? { publish: () => publish(branch, target) } : {}) },
      );
      if (!result) return;
      composerDraftStore.delete(draftKey);
      title = "";
      body = "";
      draft = false;
      overridePreflight = false;
      overrideReason = "";
      onCreated(`${result.output || "Pull request opened."}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
    } catch (err) {
      const copy = describeFailure({ verb: "open", object: "the pull request" }, err);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      busy = false;
    }
  }
</script>

<form
  data-pr-create
  class="mb-3 p-3 rounded-xl border border-edge bg-background/60 text-xs space-y-2"
  onsubmit={(event) => { event.preventDefault(); void submit(); }}
>
  {#if !headBranch}
    <div class="text-warn">HEAD is detached. Check out a branch to open a pull request from it.</div>
  {:else}
    <div class="text-meta text-textMuted font-mono">{headBranch} → <input class="gp-field inline-block w-40 text-meta!" data-size="sm" aria-label="Base branch" bind:value={base} disabled={busy} /></div>
    {#if unpublished}
      <div class="gp-notice flex flex-col gap-1" data-tone="info" role="status" data-testid="pr-create-unpublished">
        <span><span class="font-mono">{headBranch}</span> does not track an existing remote branch.</span>
        <Checkbox label="Push it before opening the pull request" checked={pushFirst} disabled={busy} onchange={(next) => (pushFirst = next)} />
      </div>
    {/if}
    <input class="gp-field w-full" placeholder="Title" aria-label="Pull request title" bind:value={title} disabled={busy} />
    <textarea class="gp-field-multi w-full min-h-20 font-sans" placeholder="Description" aria-label="Pull request description" bind:value={body} disabled={busy}></textarea>
    <div class="rounded-lg border border-edge bg-surface/40 p-2 space-y-1.5" data-testid="pr-create-preflight">
      <div class="flex items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <span class="text-meta font-medium text-textPrimary">Local Preflight</span>
          {#if preflight}
            <span class="gp-chip" data-tone={preflightTone(preflight.verdict)}>{preflight.verdict}</span>
          {/if}
        </div>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={preflightLoading || busy}
          onclick={() => void loadPreflight()}
        >{preflightLoading ? "Checking…" : "Re-run"}</button>
      </div>
      {#if preflightError}
        <div role="alert" class="text-danger text-meta">{preflightError}</div>
      {:else if preflight}
        <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta font-mono text-textMuted">
          <span>tree: {preflight.working_tree_clean ? "clean" : `${preflight.dirty_files_count} dirty`}</span>
          <span>local CI note: {preflight.ci_note.status}</span>
          <span>merge-tree: {preflight.mergeability.state}</span>
        </div>
        {#each preflight.blockers as blocker, bIdx (bIdx)}
          <div class="text-danger text-meta">• {blocker}</div>
        {/each}
        {#each preflight.warnings as warning, wIdx (wIdx)}
          <div class="text-warn text-meta">• {warning}</div>
        {/each}
      {:else if preflightLoading}
        <div class="text-meta text-textMuted">Running local preflight…</div>
      {/if}
    </div>
    {#if base.trim() && base.trim() !== headBranch}
      <div class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-1.5" data-testid="pr-create-local-triage">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <span class="gp-label">Local branch triage</span>
            {#if triage}
              <span class="gp-chip" data-tone={triageRiskTone(triage.deterministic_risk)} data-testid="pr-create-triage-risk">
                {triage.deterministic_risk} risk
              </span>
              {#if triage.advisor.advisory_label}
                <span class="gp-chip" data-tone="accent">Lappi: {triage.advisor.advisory_label}</span>
              {/if}
            {:else if triageLoading}
              <span class="text-micro text-textMuted">Checking local diff and collisions…</span>
            {/if}
          </div>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={triageLoading || busy}
            data-testid="pr-create-triage-refresh"
            onclick={() => { if (headBranch && base.trim()) void refreshBranchTriage(repoPath, base.trim(), headBranch); }}
          >
            {triageLoading ? "Checking…" : "Rescan"}
          </button>
        </div>
        {#if triageError}
          <div class="gp-notice" data-tone="unknown" role="status">{triageError}</div>
        {:else if triage}
          <div class="flex flex-wrap gap-x-3 gap-y-1 text-micro text-textMuted font-mono">
            <span>
              Diff: {triage.diff.file_count} file{triage.diff.file_count === 1 ? "" : "s"}
              (+{triage.diff.additions} −{triage.diff.deletions})
            </span>
            <span>Worktree collisions: {triage.collisions.overlapping_pr_files}</span>
            {#if triage.stack_conflicts}
              <span>Stack overlap: {triage.stack_conflicts.conflicting_prs} PR{triage.stack_conflicts.conflicting_prs === 1 ? "" : "s"}</span>
            {/if}
            <span>
              {#if triage.impact.available}
                Impact: {triage.impact.total_impacted_files} file{triage.impact.total_impacted_files === 1 ? "" : "s"}
              {:else}
                Impact: unavailable locally
              {/if}
            </span>
          </div>
          {#if triage.reasons.length > 0}
            <ul class="text-micro text-textMuted space-y-0.5">
              {#each triage.reasons as reason}
                <li>{reason}</li>
              {/each}
            </ul>
          {/if}
        {/if}
      </div>
      <ManviPrReviewPanel
        repoPath={repoPath}
        baseRef={base.trim()}
        headRef={headBranch}
        repository={repository}
        title={title}
        description={body}
        disabled={busy}
      />
    {/if}
    <div class="flex flex-wrap items-center gap-3">
      <label class="flex items-center gap-1.5 text-meta text-textMuted"><Checkbox ariaLabel="Draft" checked={draft} disabled={busy} onchange={(next) => (draft = next)} /> draft</label>
      {#if preflightBlocked}
        <label class="flex items-center gap-1.5 text-meta text-warn">
          <Checkbox ariaLabel="Override preflight" checked={overridePreflight} disabled={busy} onchange={(next) => (overridePreflight = next)} />
          override preflight
        </label>
        {#if overridePreflight}
          <input
            class="gp-field w-52 text-meta!"
            data-size="sm"
            placeholder="Override reason (optional)"
            aria-label="Preflight override reason"
            bind:value={overrideReason}
            disabled={busy}
          />
        {/if}
      {/if}
      <span class="flex-1"></span>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleCancel()} disabled={busy}>Cancel</button>
      <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={!ready || busy}>{publishing ? "Push and open pull request…" : "Open pull request…"}</button>
    </div>
  {/if}
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
</form>
