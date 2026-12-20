<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * Opens a pull request from the current branch with `gh pr create`.
   *
   * The backend always passes `--head`, so gh never pushes or forks: the
   * branch must already be on GitHub, and when it is not, gh's refusal is
   * what the reader sees. Sending goes through `confirmAndRunPrAction`.
   */
  import { untrack } from "svelte";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { verdictLabel } from "../../stores/harnessStore";
  import { confirmAndRunPrAction } from "../../github/prActions";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import {
    runPrTriage,
    triageRiskTone,
    type PrTriageReport,
  } from "../../stores/lappiStore";
  import {
    composerDraftStore,
    confirmDiscardDraft,
    prCreateDraftKey,
    type PullRequestCreateDraft,
  } from "../../stores/composerDraftStore";

  let {
    repoPath,
    slug,
    headBranch,
    defaultBase,
    onCreated,
    onCancel,
  }: {
    repoPath: string;
    slug: string;
    /** Null when HEAD is detached: there is nothing to open a PR from. */
    headBranch: string | null;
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
  let busy = $state(false);
  let error = $state<string | null>(null);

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

  async function submit() {
    if (!ready || busy) return;
    busy = true;
    error = null;
    try {
      const result = await confirmAndRunPrAction(
        repoPath,
        { kind: "create", title, body, base: base.trim(), draft },
        slug,
        { headBranch },
      );
      if (!result) return;
      composerDraftStore.delete(draftKey);
      title = "";
      body = "";
      draft = false;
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
    <input class="gp-field w-full" placeholder="Title" aria-label="Pull request title" bind:value={title} disabled={busy} />
    <textarea class="gp-field-multi w-full min-h-20 font-sans" placeholder="Description" aria-label="Pull request description" bind:value={body} disabled={busy}></textarea>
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
    {/if}
    <div class="flex items-center gap-3">
      <label class="flex items-center gap-1.5 text-meta text-textMuted"><Checkbox ariaLabel="Draft" checked={draft} disabled={busy} onchange={(next) => (draft = next)} /> draft</label>
      <span class="flex-1"></span>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleCancel()} disabled={busy}>Cancel</button>
      <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={!ready || busy}>Open pull request…</button>
    </div>
  {/if}
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
</form>
