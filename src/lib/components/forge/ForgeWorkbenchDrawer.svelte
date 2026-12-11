<script lang="ts">
  import { fade, fly } from "svelte/transition";
  import {
    Check,
    ExternalLink,
    FileDiff,
    GitMerge,
    GitPullRequest,
    LoaderCircle,
    MessageSquarePlus,
    RefreshCw,
    X,
  } from "@lucide/svelte";
  import {
    approveBitbucketPr,
    fetchBitbucketPrDiff,
    fetchBitbucketPrDiffstat,
    loadForgeContext,
    mergeBitbucketPr,
    postForgeNote,
    type BitbucketApprovalReceipt,
    type BitbucketDiffStatEntry,
    type BitbucketMergeReceipt,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
  } from "../../forge/client";
  import type { GitHubContext, PullRequestDiff } from "../../github/types";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut } from "../../ui/transitions";
  import { DURATION_MS, EXIT_MS } from "../../motion/tokens";
  import { formatError } from "../../ui/formatError";
  import { openExternal } from "../../desktop/openExternal";
  import { askConfirm } from "../../stores/modalStore";
  import { isMacOS } from "../../platform";
  import Checkbox from "../Checkbox.svelte";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";

  const macos = isMacOS();

  let {
    isOpen = false,
    repo,
    onClose,
  }: {
    isOpen?: boolean;
    repo: ForgeRepoRef | null;
    onClose?: () => void;
  } = $props();

  let loading = $state(false);
  let detailLoading = $state(false);
  let diffLoading = $state(false);
  let actionBusy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  let context = $state<GitHubContext | null>(null);
  let selectedPrNumber = $state<number | null>(null);
  let activeTab = $state<"diffstat" | "diff">("diffstat");

  let diffstat = $state<BitbucketDiffStatEntry[]>([]);
  let diff = $state<PullRequestDiff | null>(null);
  let noteBody = $state("");
  let lastReceipt = $state<ForgeNoteReceipt | null>(null);
  let approvalReceipt = $state<BitbucketApprovalReceipt | null>(null);
  let mergeReceipt = $state<BitbucketMergeReceipt | null>(null);

  let mergeStrategy = $state<"merge_commit" | "squash" | "fast_forward">("squash");
  let closeSourceBranch = $state(false);
  let mergeMessage = $state("");

  const selectedPr = $derived(
    context?.pull_requests.find((p) => p.number === selectedPrNumber) ?? null,
  );

  $effect(() => {
    if (isOpen && repo) {
      void loadPullRequests(repo);
    }
  });

  $effect(() => {
    const currentRepo = repo;
    const prNum = selectedPrNumber;
    if (!isOpen || !currentRepo || prNum === null) {
      diffstat = [];
      diff = null;
      return;
    }
    approvalReceipt = null;
    mergeReceipt = null;
    diff = null;
    void loadDiffstat(currentRepo, prNum);
    if (activeTab === "diff") {
      void loadDiff(currentRepo, prNum);
    }
  });

  async function loadPullRequests(target: ForgeRepoRef) {
    loading = true;
    error = null;
    try {
      const next = await loadForgeContext(target);
      context = next;
      if (next.prs_error && next.pull_requests.length === 0) {
        error = next.prs_error;
      }
      if (
        selectedPrNumber === null ||
        !next.pull_requests.some((p) => p.number === selectedPrNumber)
      ) {
        selectedPrNumber = next.pull_requests[0]?.number ?? null;
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  async function loadDiffstat(target: ForgeRepoRef, prNum: number) {
    detailLoading = true;
    error = null;
    try {
      diffstat = await fetchBitbucketPrDiffstat(target, prNum);
    } catch (err) {
      diffstat = [];
      error = formatError(err);
    } finally {
      detailLoading = false;
    }
  }

  async function loadDiff(target: ForgeRepoRef, prNum: number) {
    diffLoading = true;
    error = null;
    try {
      diff = await fetchBitbucketPrDiff(target, prNum);
    } catch (err) {
      diff = null;
      error = formatError(err);
    } finally {
      diffLoading = false;
    }
  }

  function selectTab(tab: "diffstat" | "diff") {
    activeTab = tab;
    if (tab === "diff" && repo && selectedPrNumber !== null && !diff && !diffLoading) {
      void loadDiff(repo, selectedPrNumber);
    }
  }

  async function handlePostNote(event: SubmitEvent) {
    event.preventDefault();
    if (!repo || selectedPrNumber === null || !noteBody.trim() || actionBusy) return;
    actionBusy = true;
    error = null;
    notice = null;
    try {
      const receipt = await postForgeNote(repo, selectedPrNumber, noteBody.trim());
      lastReceipt = receipt;
      noteBody = "";
      notice = `Posted comment #${receipt.id} on PR #${selectedPrNumber}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      actionBusy = false;
    }
  }

  async function handleApprove() {
    if (!repo || selectedPrNumber === null || actionBusy) return;
    const confirmed = await askConfirm({
      title: "Approve Bitbucket Pull Request",
      message: `Approve PR #${selectedPrNumber}${selectedPr ? ` (${selectedPr.title})` : ""} on Bitbucket (${repo.full_path})?`,
      confirmLabel: "Approve",
      destructive: false,
    });
    if (!confirmed) return;
    actionBusy = true;
    error = null;
    notice = null;
    try {
      const receipt = await approveBitbucketPr(repo, selectedPrNumber);
      approvalReceipt = receipt;
      notice = `Approved PR #${selectedPrNumber}${receipt.user ? ` as ${receipt.user}` : ""}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      actionBusy = false;
    }
  }

  async function handleMerge() {
    if (!repo || selectedPrNumber === null || actionBusy) return;
    const confirmed = await askConfirm({
      title: "Merge Bitbucket Pull Request",
      message: `Merge PR #${selectedPrNumber}${selectedPr ? ` (${selectedPr.title})` : ""} using ${mergeStrategy}${closeSourceBranch ? " and close the source branch" : ""} on Bitbucket (${repo.full_path})? This cannot be undone from here.`,
      confirmLabel: "Merge",
      destructive: true,
    });
    if (!confirmed) return;
    actionBusy = true;
    error = null;
    notice = null;
    try {
      const receipt = await mergeBitbucketPr(repo, selectedPrNumber, {
        mergeStrategy,
        closeSourceBranch,
        message: mergeMessage.trim() || null,
      });
      mergeReceipt = receipt;
      mergeMessage = "";
      notice = `Merged PR #${receipt.id}${receipt.merge_commit_hash ? ` (${receipt.merge_commit_hash.slice(0, 8)})` : ""}.`;
      await loadPullRequests(repo);
    } catch (err) {
      error = formatError(err);
    } finally {
      actionBusy = false;
    }
  }

  function statusTone(status: string): "ok" | "danger" | "warn" | "neutral" {
    const s = status.toLowerCase();
    if (s === "added") return "ok";
    if (s === "removed") return "danger";
    if (s === "modified" || s === "renamed") return "warn";
    return "neutral";
  }
</script>

{#if isOpen}
  <div
    class="gp-scrim bg-black/45 flex justify-end gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="bitbucket-drawer-title"
      class="w-full max-w-2xl h-full bg-surface shadow-float flex flex-col overflow-hidden"
      in:fly={{ x: 320, duration: DURATION_MS.base }}
      out:fly={{ x: 320, duration: EXIT_MS.base }}
      data-testid="bitbucket-workbench-drawer"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <div class="flex items-center gap-2 min-w-0">
          <GitPullRequest size={15} class="text-accent shrink-0" />
          <div class="min-w-0">
            <h2 id="bitbucket-drawer-title" class="text-sm font-semibold text-textPrimary truncate">
              Bitbucket Workbench
            </h2>
            {#if repo}
              <div class="text-micro font-mono text-textMuted truncate">{repo.full_path}</div>
            {/if}
          </div>
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          {#if repo}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={loading}
              onclick={() => repo && void loadPullRequests(repo)}
              data-testid="bitbucket-drawer-refresh-btn"
            >
              <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
              <span>Refresh</span>
            </button>
          {/if}
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Close Bitbucket drawer"
            onclick={onClose}
            data-testid="bitbucket-drawer-close-btn"
          >
            <X size={14} />
          </button>
        </div>
      </header>

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {/if}
        {#if notice}
          <div class="gp-notice text-meta" data-tone="ok" role="status">{notice}</div>
        {/if}

        {#if !repo}
          <div class="gp-notice text-meta" data-tone="unknown" role="status">
            No Bitbucket remote detected for this repository.
          </div>
        {:else if loading && !context}
          <div class="flex items-center gap-2 text-meta text-textMuted py-6 justify-center">
            <LoaderCircle size={14} class="animate-spin" />
            <span>Loading Bitbucket pull requests…</span>
          </div>
        {:else if context}
          <section class="flex flex-col gap-2">
            <div class="flex items-center justify-between gap-2">
              <span class="gp-label">Open pull requests ({context.pull_requests.length})</span>
              <span class="text-micro font-mono text-textMuted">
                {context.issues.length} issue(s) · {context.workflow_runs.length} pipeline(s)
              </span>
            </div>

            {#if context.pull_requests.length === 0}
              <div class="gp-card p-3 text-meta text-textMuted bg-background/40">
                No open pull requests found for {repo.full_path}.
              </div>
            {:else}
              <ul class="flex flex-col gap-1.5 max-h-48 overflow-y-auto" data-testid="bitbucket-pr-list">
                {#each context.pull_requests as pr (pr.number)}
                  <li
                    class="gp-card p-2.5 flex items-center justify-between gap-2 transition-colors {selectedPrNumber === pr.number ? 'border-accent/65 bg-background/80' : 'bg-background/40 hover:border-accent/35'}"
                  >
                    <button
                      type="button"
                      class="text-left min-w-0 flex-1"
                      onclick={() => (selectedPrNumber = pr.number)}
                      data-testid={`bitbucket-pr-row-${pr.number}`}
                    >
                      <div class="text-xs font-medium text-textPrimary truncate">
                        #{pr.number} {pr.title}
                      </div>
                      <div class="text-micro text-textMuted font-mono truncate">
                        {pr.head_ref} → {pr.base_ref} · {pr.state}{pr.head_owner ? ` · ${pr.head_owner}` : ""}
                      </div>
                    </button>
                    {#if pr.url}
                      <button
                        type="button"
                        class="gp-icon-btn shrink-0"
                        data-size="sm"
                        aria-label={`Open PR #${pr.number} on Bitbucket`}
                        onclick={() => void openExternal(pr.url)}
                      >
                        <ExternalLink size={12} />
                      </button>
                    {/if}
                  </li>
                {/each}
              </ul>
            {/if}
          </section>

          {#if selectedPr}
            <section class="gp-card p-3 bg-background/50 flex flex-col gap-3" data-testid="bitbucket-pr-detail">
              <div class="flex items-start justify-between gap-2 flex-wrap">
                <div class="min-w-0 flex-1">
                  <div class="text-xs font-semibold text-textPrimary">
                    #{selectedPr.number} {selectedPr.title}
                  </div>
                  <div class="text-micro font-mono text-textMuted mt-0.5">
                    {selectedPr.head_ref} → {selectedPr.base_ref}
                  </div>
                </div>
                <div class="flex items-center gap-1.5 shrink-0">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={actionBusy}
                    onclick={() => void handleApprove()}
                    data-testid="bitbucket-approve-btn"
                  >
                    <Check size={11} />
                    <span>{approvalReceipt?.approved ? "Approved" : "Approve"}</span>
                  </button>
                </div>
              </div>

              <div class="flex items-center justify-between gap-2 flex-wrap">
                <div class="gp-segmented" class:gp-liquid-tabs={macos} role="tablist" aria-label="Pull request diff views">
                  <button
                    type="button"
                    role="tab"
                    class="gp-seg-btn"
                    aria-selected={activeTab === "diffstat"}
                    data-active={activeTab === "diffstat"}
                    onclick={() => selectTab("diffstat")}
                    data-testid="bitbucket-tab-diffstat"
                  >
                    <FileDiff size={11} class="inline mr-1" />
                    Diffstat ({diffstat.length})
                  </button>
                  <button
                    type="button"
                    role="tab"
                    class="gp-seg-btn"
                    aria-selected={activeTab === "diff"}
                    data-active={activeTab === "diff"}
                    onclick={() => selectTab("diff")}
                    data-testid="bitbucket-tab-diff"
                  >
                    Unified Diff
                  </button>
                </div>
              </div>

              {#if activeTab === "diffstat"}
                {#if detailLoading}
                  <div class="flex items-center gap-2 text-meta text-textMuted py-3">
                    <LoaderCircle size={12} class="animate-spin" />
                    <span>Loading diffstat…</span>
                  </div>
                {:else if diffstat.length === 0}
                  <div class="text-meta text-textMuted py-2">No changed files reported.</div>
                {:else}
                  <ul class="flex flex-col gap-1 max-h-56 overflow-y-auto" data-testid="bitbucket-diffstat-list">
                    {#each diffstat as entry (entry.path)}
                      <li class="flex items-center justify-between gap-2 px-2 py-1.5 rounded-lg bg-surface border border-edge text-micro font-mono">
                        <div class="flex items-center gap-2 min-w-0">
                          <span class="gp-chip shrink-0" data-tone={statusTone(entry.status)}>{entry.status}</span>
                          <span class="truncate text-textPrimary" title={entry.path}>{entry.path}</span>
                        </div>
                        <div class="shrink-0 flex items-center gap-1.5">
                          <span class="text-ok">+{entry.lines_added}</span>
                          <span class="text-danger">-{entry.lines_removed}</span>
                        </div>
                      </li>
                    {/each}
                  </ul>
                {/if}
              {:else}
                {#if diffLoading}
                  <div class="flex items-center gap-2 text-meta text-textMuted py-3">
                    <LoaderCircle size={12} class="animate-spin" />
                    <span>Loading unified diff…</span>
                  </div>
                {:else if diff}
                  <div class="max-h-72 overflow-y-auto rounded-lg border border-edge bg-background" data-testid="bitbucket-unified-diff">
                    {#if diff.truncated}
                      <div class="px-2.5 py-1.5 text-micro text-warn bg-surface/60">
                        Diff truncated at 512 KiB ({diff.total_bytes.toLocaleString()} bytes total).
                      </div>
                    {/if}
                    <UnifiedPatchView patch={diff.patch} />
                  </div>
                {:else}
                  <div class="text-meta text-textMuted py-2">No diff loaded.</div>
                {/if}
              {/if}

              <form class="gp-card p-3 bg-surface/60 flex flex-col gap-2" onsubmit={handlePostNote}>
                <div class="gp-label">Post comment on #{selectedPr.number}</div>
                <textarea
                  class="gp-field-multi min-h-16"
                  placeholder="Write a review comment…"
                  bind:value={noteBody}
                  disabled={actionBusy}
                  aria-label="Bitbucket comment body"
                ></textarea>
                <div class="flex items-center justify-between gap-2">
                  {#if lastReceipt}
                    <span class="text-micro text-textMuted">Last comment #{lastReceipt.id} posted.</span>
                  {:else}
                    <span></span>
                  {/if}
                  <button
                    type="submit"
                    class="gp-btn"
                    data-size="sm"
                    disabled={actionBusy || !noteBody.trim()}
                    data-testid="bitbucket-post-comment-btn"
                  >
                    <MessageSquarePlus size={11} />
                    <span>Post comment</span>
                  </button>
                </div>
              </form>

              <div class="gp-card p-3 bg-surface/60 flex flex-col gap-2">
                <div class="gp-label">Merge pull request</div>
                <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
                  <select
                    class="gp-select"
                    bind:value={mergeStrategy}
                    disabled={actionBusy}
                    aria-label="Bitbucket merge strategy"
                    data-testid="bitbucket-merge-strategy"
                  >
                    <option value="squash">Squash</option>
                    <option value="merge_commit">Merge commit</option>
                    <option value="fast_forward">Fast-forward</option>
                  </select>
                  <input
                    type="text"
                    class="gp-field"
                    placeholder="Optional merge commit message"
                    bind:value={mergeMessage}
                    disabled={actionBusy}
                    aria-label="Bitbucket merge commit message"
                  />
                </div>
                <div class="flex items-center justify-between gap-2 flex-wrap">
                  <label class="flex items-center gap-1.5 text-meta text-textMuted">
                    <Checkbox
                      ariaLabel="Close source branch"
                      checked={closeSourceBranch}
                      disabled={actionBusy}
                      onchange={(next) => (closeSourceBranch = next)}
                    />
                    <span>Close source branch</span>
                  </label>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={actionBusy}
                    onclick={() => void handleMerge()}
                    data-testid="bitbucket-merge-btn"
                  >
                    <GitMerge size={11} />
                    <span>Merge PR #{selectedPr.number}…</span>
                  </button>
                </div>
                {#if mergeReceipt}
                  <div class="text-micro font-mono text-ok">
                    Merged #{mergeReceipt.id} ({mergeReceipt.state})
                  </div>
                {/if}
              </div>
            </section>
          {/if}
        {/if}
      </div>
    </div>
  </div>
{/if}
