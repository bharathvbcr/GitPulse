<script lang="ts">
  import { fade, fly } from "svelte/transition";
  import {
    Check,
    ExternalLink,
    FolderGit2,
    GitBranch,
    GitMerge,
    GitPullRequest,
    Import,
    LoaderCircle,
    MessageSquarePlus,
    RefreshCw,
    Search,
    X,
  } from "@lucide/svelte";
  import {
    checkoutForgePullRequest,
    discoverForgeRemote,
    forgeKindLabel,
    forgePrNoun,
    getForgePullRequestDetail,
    getForgePullRequestDiff,
    importJiraIssues,
    importLinearIssues,
    importTasksToWorkbench,
    loadForgeContext,
    mergeForgePullRequest,
    submitForgeReview,
    type ForgeKind,
    type ForgeRepoRef,
    type WorkbenchImportedTask,
  } from "../../forge/client";
  import {
    describeForgeMergeConfirmation,
    describeForgeReviewConfirmation,
    filterForgePullRequests,
    forgeTargetMatchesLocalRepo,
    formatForgePrNumber,
  } from "../../forge/drawerState";
  import type {
    GitHubContext,
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestDetail,
    PullRequestDiff,
  } from "../../github/types";
  import { newID, putTask, type Task } from "../../workbench/client";
  import { currentRepoPath } from "../../stores/repoStore";
  import { askConfirm } from "../../stores/modalStore";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import { shortHash } from "../../format";
  import { openExternal } from "../../desktop/openExternal";
  import Checkbox from "../Checkbox.svelte";
  import Skeleton from "../Skeleton.svelte";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";

  let {
    isOpen = false,
    initialTab = "forge",
    repositoryId = null,
    onClose,
    onImported,
  }: {
    isOpen?: boolean;
    initialTab?: "forge" | "trackers";
    repositoryId?: string | null;
    onClose?: () => void;
    onImported?: (tasks: Task[]) => void;
  } = $props();

  let tabOverride = $state<"forge" | "trackers" | null>(null);
  const activeTab = $derived(tabOverride ?? initialTab);
  let busy = $state(false);
  let actionBusy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Forge target & list state
  let discovered = $state<ForgeRepoRef | null>(null);
  let manualKind = $state<ForgeKind>("git_lab");
  let manualHost = $state("gitlab.com");
  let manualFullPath = $state("");
  let forgeContext = $state<GitHubContext | null>(null);
  let loadedRef = $state<ForgeRepoRef | null>(null);
  let prSearch = $state("");
  let selectedPrNumber = $state<number | null>(null);

  // Selected MR/PR detail, diff, review, and merge state
  let detailTab = $state<"overview" | "files">("overview");
  let detail = $state<PullRequestDetail | null>(null);
  let detailLoading = $state(false);
  let detailError = $state<string | null>(null);
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let reviewBody = $state("");
  let mergeMethod = $state<PrMergeMethod>("squash");
  let deleteBranch = $state(false);
  let detailGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";

  // Trackers state
  let trackerKind = $state<"linear" | "jira">("linear");
  let linearTeamKey = $state("");
  let jiraBaseUrl = $state("https://acme.atlassian.net");
  let jiraJql = $state("ORDER BY updated DESC");
  let jiraEmail = $state("");
  let fetchLimit = $state(20);
  let fetchedTasks = $state<WorkbenchImportedTask[]>([]);
  let selectedIds = $state<Set<string>>(new Set());

  const activeForgeRef = $derived.by((): ForgeRepoRef | null => {
    if (manualFullPath.trim()) {
      const parts = manualFullPath.trim().split("/").filter(Boolean);
      const name = parts.at(-1) ?? manualFullPath.trim();
      const owner = parts.slice(0, -1).join("/") || name;
      return {
        kind: manualKind,
        host: manualHost.trim() || (manualKind === "bitbucket" ? "bitbucket.org" : "gitlab.com"),
        owner,
        name,
        full_path: manualFullPath.trim(),
      };
    }
    return discovered;
  });

  const matchesLocalRepo = $derived(
    forgeTargetMatchesLocalRepo($currentRepoPath, discovered, activeForgeRef),
  );

  const visiblePrs = $derived(
    forgeContext ? filterForgePullRequests(forgeContext.pull_requests, prSearch) : [],
  );

  const activeDetailKind = $derived<ForgeKind>(loadedRef?.kind ?? manualKind);
  const prIsOpen = $derived(detail?.state === "OPEN");

  $effect(() => {
    if (isOpen) {
      tabOverride = null;
      if ($currentRepoPath && !discovered) {
        void handleDiscover();
      }
    }
  });

  function clearSelectionDetail() {
    detailGuard?.cancel();
    diffGuard?.cancel();
    detail = null;
    detailLoading = false;
    detailError = null;
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    detailTab = "overview";
    reviewBody = "";
  }

  async function loadPrDetail(ref: ForgeRepoRef, prNumber: number) {
    detailGuard?.cancel();
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    detailGuard = guard;
    detailLoading = true;
    detailError = null;
    detail = null;
    diff = null;
    diffError = null;
    diffLoading = false;
    loadedDiffKey = "";
    try {
      const next = await getForgePullRequestDetail(ref, prNumber);
      if (guard.isLive()) {
        detail = next;
      }
    } catch (err) {
      if (guard.isLive()) {
        detailError = formatError(err);
      }
    } finally {
      if (guard.isLive()) {
        detailLoading = false;
      }
    }
  }

  async function loadPrDiff(force = false) {
    const ref = loadedRef ?? activeForgeRef;
    if (!ref || selectedPrNumber === null) return;
    const key = `${ref.kind}:${ref.host}:${ref.full_path}:${selectedPrNumber}:${detail?.head_oid ?? ""}`;
    if (!force && loadedDiffKey === key && diff !== null) return;
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    try {
      const next = await getForgePullRequestDiff(ref, selectedPrNumber);
      if (guard.isLive()) {
        diff = next;
        loadedDiffKey = key;
      }
    } catch (err) {
      if (guard.isLive()) {
        diffError = formatError(err);
      }
    } finally {
      if (guard.isLive()) {
        diffLoading = false;
      }
    }
  }

  function selectPr(prNumber: number) {
    selectedPrNumber = prNumber;
    detailTab = "overview";
    const ref = loadedRef ?? activeForgeRef;
    if (ref && ref.kind !== "git_hub") {
      void loadPrDetail(ref, prNumber);
    }
  }

  function selectDetailTab(tab: "overview" | "files") {
    detailTab = tab;
    if (tab === "files") {
      void loadPrDiff();
    }
  }

  async function handleDiscover() {
    const repo = $currentRepoPath;
    if (!repo) return;
    busy = true;
    error = null;
    try {
      const found = await discoverForgeRemote(repo);
      discovered = found;
      if (found) {
        manualKind = found.kind;
        manualHost = found.host;
        manualFullPath = found.full_path;
        if (found.kind !== "git_hub") {
          forgeContext = await loadForgeContext(found);
          loadedRef = found;
          const firstPr = forgeContext.pull_requests[0]?.number ?? null;
          selectedPrNumber = firstPr;
          if (firstPr !== null) {
            void loadPrDetail(found, firstPr);
          } else {
            clearSelectionDetail();
          }
        }
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleLoadForge() {
    const ref = activeForgeRef;
    if (!ref) {
      error = "Enter a GitLab or Bitbucket repository path (e.g. group/repo).";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    clearSelectionDetail();
    try {
      forgeContext = await loadForgeContext(ref);
      loadedRef = ref;
      const firstPr = forgeContext.pull_requests[0]?.number ?? null;
      selectedPrNumber = firstPr;
      notice = `Loaded ${forgeContext.pull_requests.length} ${forgePrNoun(ref.kind)}(s) and ${forgeContext.workflow_runs.length} pipeline(s) from ${forgeKindLabel(ref.kind)}.`;
      if (firstPr !== null && ref.kind !== "git_hub") {
        void loadPrDetail(ref, firstPr);
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleCheckout(worktree: boolean) {
    const repoPath = $currentRepoPath;
    const ref = loadedRef ?? activeForgeRef;
    if (!repoPath || !ref || !matchesLocalRepo || !detail || actionBusy) return;
    actionBusy = true;
    error = null;
    notice = null;
    try {
      const res = await checkoutForgePullRequest(repoPath, ref, detail.number, detail.head_ref, worktree);
      notice = res.message;
    } catch (err) {
      error = formatError(err);
    } finally {
      actionBusy = false;
    }
  }

  async function handleReview(verdict: PrReviewVerdict) {
    const ref = loadedRef ?? activeForgeRef;
    if (!ref || selectedPrNumber === null || actionBusy) return;
    if ((verdict === "comment" || verdict === "request_changes") && !reviewBody.trim()) return;
    const confirmed = await askConfirm(
      describeForgeReviewConfirmation(ref, selectedPrNumber, verdict, reviewBody, detail),
    );
    if (!confirmed) return;
    actionBusy = true;
    error = null;
    notice = null;
    try {
      const receipt = await submitForgeReview(ref, selectedPrNumber, verdict, reviewBody.trim());
      reviewBody = "";
      notice = receipt.message;
      await loadPrDetail(ref, selectedPrNumber);
    } catch (err) {
      error = formatError(err);
    } finally {
      actionBusy = false;
    }
  }

  async function handleMerge() {
    const ref = loadedRef ?? activeForgeRef;
    if (!ref || !detail || !detail.head_oid || detail.is_draft || actionBusy) return;
    const confirmed = await askConfirm(
      describeForgeMergeConfirmation(ref, detail, mergeMethod, deleteBranch),
    );
    if (!confirmed) return;
    actionBusy = true;
    error = null;
    notice = null;
    try {
      const receipt = await mergeForgePullRequest(
        ref,
        detail.number,
        mergeMethod,
        deleteBranch,
        detail.head_oid,
      );
      notice = receipt.message;
      forgeContext = await loadForgeContext(ref);
      const nextPr = forgeContext.pull_requests[0]?.number ?? null;
      selectedPrNumber = nextPr;
      if (nextPr !== null) {
        await loadPrDetail(ref, nextPr);
      } else {
        clearSelectionDetail();
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      actionBusy = false;
    }
  }

  async function handleFetchTrackerIssues() {
    busy = true;
    error = null;
    notice = null;
    try {
      const items =
        trackerKind === "linear"
          ? await importLinearIssues(linearTeamKey || null, fetchLimit)
          : await importJiraIssues({
              siteBaseUrl: jiraBaseUrl,
              jql: jiraJql,
              email: jiraEmail || null,
              limit: fetchLimit,
            });
      fetchedTasks = items;
      selectedIds = new Set(items.map((item) => item.id));
      notice = `Fetched ${items.length} issue(s) from ${trackerKind === "linear" ? "Linear" : "Jira"}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  function toggleTaskSelection(id: string) {
    const next = new Set(selectedIds);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    selectedIds = next;
  }

  async function handleImportSelected() {
    if (!repositoryId) {
      error = "Choose a repository board before importing tracker issues.";
      return;
    }
    const chosen = fetchedTasks.filter((t) => selectedIds.has(t.id));
    if (chosen.length === 0) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const { imported, failed } = await importTasksToWorkbench(chosen, repositoryId, putTask, newID);
      if (imported.length > 0) {
        onImported?.(imported);
      }
      if (failed.length > 0) {
        error = `Imported ${imported.length} issue(s); ${failed.length} failed (${failed[0]?.error}).`;
      } else {
        notice = `Imported ${imported.length} issue(s) onto the Task Board.`;
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      onClose?.();
    }
  }
</script>

{#if isOpen}
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="gp-scrim bg-black/50 flex justify-end gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    onkeydown={handleKeydown}
    role="presentation"
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="forge-import-modal-title"
      class="w-full max-w-5xl h-full flex flex-col bg-surface shadow-float overflow-hidden"
      in:fly={{ x: 40, duration: cardScale().duration, easing: cardScale().easing }}
      out:fly={{ x: 40, duration: cardScaleOut().duration, easing: cardScaleOut().easing }}
      data-testid="forge-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/50 shrink-0">
        <div class="flex items-center gap-2 min-w-0">
          <GitPullRequest size={15} class="text-accent shrink-0" />
          <h2 id="forge-import-modal-title" class="text-sm font-semibold text-textPrimary truncate">
            Multi-Forge Review Drawer &amp; Issue Trackers
          </h2>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <div class="gp-segmented" role="group" aria-label="Forge or tracker source">
            <button
              type="button"
              class="gp-seg-btn"
              aria-pressed={activeTab === "forge"}
              data-active={activeTab === "forge"}
              onclick={() => (tabOverride = "forge")}
            >
              GitLab / Bitbucket
            </button>
            <button
              type="button"
              class="gp-seg-btn"
              aria-pressed={activeTab === "trackers"}
              data-active={activeTab === "trackers"}
              onclick={() => (tabOverride = "trackers")}
            >
              Linear / Jira
            </button>
          </div>
          <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
            <X size={14} />
          </button>
        </div>
      </header>

      {#if error || notice}
        <div class="px-4 pt-3 flex flex-col gap-2 shrink-0">
          {#if error}
            <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
          {/if}
          {#if notice}
            <div class="gp-notice text-meta" data-tone="ok" role="status">{notice}</div>
          {/if}
        </div>
      {/if}

      {#if activeTab === "forge"}
        <!-- Target bar -->
        <div class="px-4 py-3 bg-background/40 flex flex-col gap-2 shrink-0" data-testid="forge-target-bar">
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <div class="flex items-center gap-2">
              <span class="gp-label">Forge target</span>
              {#if matchesLocalRepo}
                <span class="gp-chip" data-tone="ok" data-testid="forge-local-match-badge">Local checkout linked</span>
              {:else}
                <span class="gp-chip" data-tone="neutral" data-testid="forge-remote-only-badge">Remote-only target (local checkout disabled)</span>
              {/if}
            </div>
            <div class="flex items-center gap-1.5">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={!$currentRepoPath || busy}
                onclick={() => void handleDiscover()}
                data-testid="forge-discover-btn"
              >
                <RefreshCw size={11} class={busy ? "animate-spin" : ""} />
                <span>Detect from repository</span>
              </button>
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={busy}
                onclick={() => void handleLoadForge()}
                data-testid="forge-load-btn"
              >
                Load MRs &amp; Pipelines
              </button>
            </div>
          </div>
          <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
            <select class="gp-select" bind:value={manualKind} aria-label="Forge kind">
              <option value="git_lab">GitLab</option>
              <option value="bitbucket">Bitbucket</option>
              <option value="git_hub">GitHub</option>
            </select>
            <input type="text" class="gp-field" placeholder="Host (gitlab.com)" bind:value={manualHost} aria-label="Forge host" />
            <input type="text" class="gp-field" placeholder="owner/repo" bind:value={manualFullPath} aria-label="Forge repository path" />
          </div>
        </div>

        <!-- Split-pane review workspace -->
        <div class="flex-1 min-h-0 grid grid-cols-1 md:grid-cols-[310px_1fr] gap-px bg-background/60 overflow-hidden" data-testid="forge-split-pane">
          <!-- Left pane: searchable MR/PR list -->
          <aside class="flex flex-col min-h-0 bg-background/30" data-testid="forge-pr-list-pane">
            <div class="p-3 space-y-2 shrink-0">
              <div class="flex items-center gap-1.5 rounded border border-edge bg-background px-2 py-1">
                <Search size={12} class="text-textMuted shrink-0" />
                <input
                  type="text"
                  class="flex-1 min-w-0 bg-transparent text-xs text-textPrimary outline-none placeholder:text-textMuted"
                  placeholder="Search MRs / PRs, branch, author…"
                  aria-label="Search merge or pull requests"
                  bind:value={prSearch}
                  data-testid="forge-pr-search"
                />
              </div>
              {#if forgeContext}
                <div class="text-micro text-textMuted font-mono truncate" data-testid="forge-context-view">
                  {forgeContext.owner}/{forgeContext.repo} · {visiblePrs.length}/{forgeContext.pull_requests.length} open · {forgeContext.workflow_runs.length} pipeline(s)
                </div>
              {/if}
            </div>

            <div class="flex-1 overflow-y-auto p-2">
              {#if busy && !forgeContext}
                <div class="p-2">
                  <Skeleton variant="text" count={5} />
                </div>
              {:else if !forgeContext}
                <div class="p-4 text-xs text-textMuted">
                  Choose a GitLab or Bitbucket target above and click <strong>Load MRs &amp; Pipelines</strong> to review requests.
                </div>
              {:else if visiblePrs.length === 0}
                <div class="p-4 text-xs text-textMuted">
                  {forgeContext.pull_requests.length === 0
                    ? `No open ${forgePrNoun(activeDetailKind).toLowerCase()}s found.`
                    : "No requests match your search filter."}
                </div>
              {:else}
                <ul class="flex flex-col gap-1.5">
                  {#each visiblePrs as pr (pr.number)}
                    {@const selected = selectedPrNumber === pr.number}
                    <li>
                      <div
                        class="rounded-lg border px-2.5 py-2 flex items-start justify-between gap-2 transition-colors {selected
                          ? 'border-accent bg-accent/10'
                          : 'border-edge/65 bg-surface/60 hover:bg-surfaceHover/60'}"
                      >
                        <button
                          type="button"
                          class="text-left min-w-0 flex-1"
                          onclick={() => selectPr(pr.number)}
                          data-testid={`forge-pr-item-${pr.number}`}
                        >
                          <div class="flex items-center gap-1.5 min-w-0">
                            <span class="font-mono text-micro text-accent shrink-0">
                              {formatForgePrNumber(activeDetailKind, pr.number)}
                            </span>
                            <span class="text-xs font-medium text-textPrimary truncate">{pr.title}</span>
                          </div>
                          <div class="mt-1 text-micro text-textMuted font-mono truncate">
                            {pr.head_ref} → {pr.base_ref}
                          </div>
                          <div class="mt-1 flex flex-wrap items-center gap-1.5 text-micro text-textMuted">
                            {#if pr.is_draft}
                              <span class="gp-chip" data-tone="neutral">draft</span>
                            {/if}
                            {#if pr.ci_status}
                              <span class="gp-chip" data-tone={pr.ci_status === "success" || pr.ci_status === "mergeable" ? "ok" : "neutral"}>
                                {pr.ci_status}
                              </span>
                            {/if}
                            {#if pr.head_owner}
                              <span class="truncate">@{pr.head_owner}</span>
                            {/if}
                          </div>
                        </button>
                        {#if pr.url}
                          <button
                            type="button"
                            class="gp-icon-btn shrink-0"
                            data-size="sm"
                            aria-label="Open in browser"
                            onclick={() => void openExternal(pr.url)}
                          >
                            <ExternalLink size={12} />
                          </button>
                        {/if}
                      </div>
                    </li>
                  {/each}
                </ul>
              {/if}
            </div>
          </aside>

          <!-- Right pane: detail, unified diff, checkout/worktree, review, SHA-pinned merge -->
          <section class="flex-1 min-w-0 flex flex-col min-h-0 overflow-y-auto p-4 gap-3 bg-surface" data-testid="forge-pr-detail-pane">
            {#if selectedPrNumber === null}
              <div class="flex-1 flex items-center justify-center text-xs text-textMuted">
                Select a {forgePrNoun(activeDetailKind).toLowerCase()} on the left to inspect its details, diff, and review controls.
              </div>
            {:else if detailLoading && !detail}
              <Skeleton variant="text" count={6} />
            {:else if detailError}
              <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
                <span class="min-w-0 flex-1">{detailError}</span>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  onclick={() => {
                    const ref = loadedRef ?? activeForgeRef;
                    if (ref && selectedPrNumber !== null) void loadPrDetail(ref, selectedPrNumber);
                  }}
                >
                  Try again
                </button>
              </div>
            {:else if detail}
              <!-- Detail header -->
              <div class="flex items-start justify-between gap-3">
                <div class="min-w-0 space-y-1">
                  <div class="flex items-center gap-2 flex-wrap">
                    <span class="font-mono text-xs text-accent">
                      {formatForgePrNumber(activeDetailKind, detail.number)}
                    </span>
                    <h3 class="text-sm font-semibold text-textPrimary break-words">{detail.title}</h3>
                    <span class="gp-chip" data-tone={prIsOpen ? "ok" : "neutral"}>{detail.state.toLowerCase()}</span>
                    {#if detail.is_draft}
                      <span class="gp-chip" data-tone="neutral">draft</span>
                    {/if}
                  </div>
                  <div class="flex flex-wrap gap-x-3 gap-y-1 text-micro text-textMuted font-mono">
                    <span>by {detail.author || "unknown"}</span>
                    <span>{detail.head_ref} → {detail.base_ref}{detail.head_oid ? ` @ ${shortHash(detail.head_oid)}` : ""}</span>
                    {#if detail.changed_files > 0 || detail.additions > 0 || detail.deletions > 0}
                      <span>
                        <span class="text-ok">+{detail.additions}</span>
                        <span class="text-danger">−{detail.deletions}</span>
                        in {detail.changed_files} file{detail.changed_files === 1 ? "" : "s"}
                      </span>
                    {/if}
                    {#if detail.ci_status}<span>CI: {detail.ci_status}</span>{/if}
                    {#if detail.mergeable}<span>{detail.mergeable.toLowerCase()}</span>{/if}
                    {#if detail.review_decision}<span>{detail.review_decision.toLowerCase().replace("_", " ")}</span>{/if}
                  </div>
                </div>
                <div class="flex items-center gap-1.5 shrink-0">
                  {#if detail.url}
                    <button
                      type="button"
                      class="gp-icon-btn"
                      data-size="sm"
                      aria-label="Open on forge"
                      onclick={() => detail?.url && void openExternal(detail.url)}
                    >
                      <ExternalLink size={13} />
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    aria-label="Refresh request detail"
                    disabled={detailLoading}
                    onclick={() => {
                      const ref = loadedRef ?? activeForgeRef;
                      if (ref && selectedPrNumber !== null) void loadPrDetail(ref, selectedPrNumber);
                    }}
                  >
                    <RefreshCw size={13} class={detailLoading ? "animate-spin" : ""} />
                  </button>
                </div>
              </div>

              <!-- Local checkout & worktree controls -->
              <div class="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={!matchesLocalRepo || actionBusy || !detail.head_ref}
                  title={matchesLocalRepo
                    ? `Fetch and check out ${detail.head_ref} in the active local checkout`
                    : "Disabled because the current target does not match the active local repository"}
                  onclick={() => void handleCheckout(false)}
                  data-testid="forge-checkout-btn"
                >
                  <GitBranch size={12} />
                  <span>Checkout in place</span>
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={!matchesLocalRepo || actionBusy || !detail.head_ref}
                  title={matchesLocalRepo
                    ? `Open ${detail.head_ref} in a new linked worktree`
                    : "Disabled because the current target does not match the active local repository"}
                  onclick={() => void handleCheckout(true)}
                  data-testid="forge-worktree-btn"
                >
                  <FolderGit2 size={12} />
                  <span>Open in new worktree</span>
                </button>
                {#if !matchesLocalRepo}
                  <span class="text-micro text-textMuted">
                    Local checkout is only enabled when the target matches the active local repository.
                  </span>
                {/if}
              </div>

              <!-- Overview / Files tabs -->
              <div class="gp-segmented inline-flex self-start" role="tablist" aria-label="Request detail view">
                <button
                  type="button"
                  role="tab"
                  class="gp-seg-btn"
                  aria-selected={detailTab === "overview"}
                  data-active={detailTab === "overview"}
                  onclick={() => selectDetailTab("overview")}
                  data-testid="forge-tab-overview"
                >
                  Overview
                </button>
                <button
                  type="button"
                  role="tab"
                  class="gp-seg-btn"
                  aria-selected={detailTab === "files"}
                  data-active={detailTab === "files"}
                  onclick={() => selectDetailTab("files")}
                  data-testid="forge-tab-files"
                >
                  Files{detail.changed_files > 0 ? ` (${detail.changed_files})` : ""}
                </button>
              </div>

              {#if detailTab === "files"}
                {#if diffLoading && !diff}
                  <Skeleton variant="text" count={6} />
                {:else if diffError}
                  <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
                    <span class="min-w-0 flex-1">{diffError}</span>
                    <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadPrDiff(true)}>
                      Try again
                    </button>
                  </div>
                {:else if diff}
                  <UnifiedPatchView
                    patch={diff.patch}
                    truncated={diff.truncated}
                    totalBytes={diff.total_bytes}
                    emptyMessage="No textual file changes in this request."
                  />
                {/if}
              {:else}
                <!-- Description -->
                <div class="gp-card p-3 bg-background/50">
                  {#if detail.body.trim()}
                    <div class="max-h-56 overflow-auto whitespace-pre-wrap text-xs text-textPrimary/90 leading-relaxed">
                      {detail.body}
                    </div>
                    {#if detail.body_truncated}
                      <div class="mt-2 text-micro text-warn">
                        Description was truncated for inline display; open on {forgeKindLabel(activeDetailKind)} for the full text.
                      </div>
                    {/if}
                  {:else}
                    <div class="text-xs text-textMuted italic">No description provided.</div>
                  {/if}
                </div>

                {#if prIsOpen}
                  <!-- Review controls -->
                  <div class="gp-card p-3 bg-background/50 space-y-2" data-testid="forge-review-controls">
                    <div class="gp-label">
                      Review {forgePrNoun(activeDetailKind)} {formatForgePrNumber(activeDetailKind, detail.number)}
                    </div>
                    <textarea
                      class="gp-field-multi w-full min-h-20"
                      placeholder="Write a review comment (required to comment or request changes)…"
                      aria-label="Review comment body"
                      bind:value={reviewBody}
                      disabled={actionBusy}
                      data-testid="forge-review-body"
                    ></textarea>
                    <div class="flex flex-wrap items-center gap-1.5">
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="primary"
                        data-size="sm"
                        disabled={actionBusy}
                        onclick={() => void handleReview("approve")}
                        data-testid="forge-approve-btn"
                      >
                        <Check size={11} />
                        <span>Approve…</span>
                      </button>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={actionBusy || !reviewBody.trim()}
                        onclick={() => void handleReview("comment")}
                        data-testid="forge-comment-btn"
                      >
                        <MessageSquarePlus size={11} />
                        <span>Comment…</span>
                      </button>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={actionBusy || !reviewBody.trim()}
                        onclick={() => void handleReview("request_changes")}
                        data-testid="forge-request-changes-btn"
                      >
                        <span>Request changes…</span>
                      </button>
                    </div>
                  </div>

                  <!-- SHA-pinned Merge controls -->
                  <div class="gp-card p-3 bg-background/50 flex flex-wrap items-center gap-3" data-testid="forge-merge-controls">
                    <label class="flex items-center gap-1.5 text-meta text-textMuted">
                      <span>Merge as</span>
                      <select class="gp-select" bind:value={mergeMethod} disabled={actionBusy} aria-label="Merge method">
                        <option value="squash">squash</option>
                        <option value="merge">merge commit</option>
                        <option value="rebase">fast-forward / rebase</option>
                      </select>
                    </label>
                    <label class="flex items-center gap-1.5 text-meta text-textMuted">
                      <Checkbox
                        ariaLabel="Delete source branch"
                        checked={deleteBranch}
                        disabled={actionBusy}
                        onchange={(next) => (deleteBranch = next)}
                      />
                      <span>delete source branch</span>
                    </label>
                    <button
                      type="button"
                      class="gp-btn ml-auto"
                      data-variant="danger"
                      data-size="sm"
                      disabled={actionBusy || detail.is_draft || !detail.head_oid}
                      title={detail.is_draft
                        ? "A draft cannot be merged"
                        : detail.head_oid
                          ? `Merge pinned to ${shortHash(detail.head_oid)}`
                          : "Head SHA unavailable"}
                      onclick={() => void handleMerge()}
                      data-testid="forge-merge-btn"
                    >
                      <GitMerge size={12} />
                      <span>Merge…</span>
                    </button>
                  </div>
                {/if}
              {/if}
            {/if}
          </section>
        </div>
      {:else}
        <!-- Linear / Jira issue import tab (preserved) -->
        <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
          <div class="gp-card p-3 bg-background/60 flex flex-col gap-2">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="gp-segmented" role="group" aria-label="Issue tracker">
                <button
                  type="button"
                  class="gp-seg-btn"
                  aria-pressed={trackerKind === "linear"}
                  data-active={trackerKind === "linear"}
                  onclick={() => (trackerKind = "linear")}
                >
                  Linear
                </button>
                <button
                  type="button"
                  class="gp-seg-btn"
                  aria-pressed={trackerKind === "jira"}
                  data-active={trackerKind === "jira"}
                  onclick={() => (trackerKind = "jira")}
                >
                  Jira
                </button>
              </div>
              <label class="text-micro text-textMuted flex items-center gap-1.5">
                <span>Limit</span>
                <input type="number" min="1" max="50" class="gp-field w-16" bind:value={fetchLimit} />
              </label>
            </div>

            {#if trackerKind === "linear"}
              <input
                type="text"
                class="gp-field"
                placeholder="Linear team key (optional, e.g. ENG)"
                bind:value={linearTeamKey}
                aria-label="Linear team key"
                data-testid="linear-team-input"
              />
            {:else}
              <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
                <input type="url" class="gp-field" placeholder="https://org.atlassian.net" bind:value={jiraBaseUrl} aria-label="Jira site URL" />
                <input type="text" class="gp-field" placeholder="JQL query" bind:value={jiraJql} aria-label="Jira JQL" />
                <input type="email" class="gp-field" placeholder="Atlassian email (optional)" bind:value={jiraEmail} aria-label="Jira email" />
              </div>
            {/if}

            <div class="flex justify-end">
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={busy}
                onclick={() => void handleFetchTrackerIssues()}
                data-testid="tracker-fetch-btn"
              >
                {#if busy}<LoaderCircle size={11} class="animate-spin" />{:else}<Import size={11} />{/if}
                <span>Fetch {trackerKind === "linear" ? "Linear" : "Jira"} issues</span>
              </button>
            </div>
          </div>

          {#if fetchedTasks.length > 0}
            <div class="flex flex-col gap-2" data-testid="tracker-results">
              <div class="flex items-center justify-between gap-2">
                <span class="text-meta text-textMuted">{selectedIds.size} of {fetchedTasks.length} selected</span>
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={busy || selectedIds.size === 0 || !repositoryId}
                  onclick={() => void handleImportSelected()}
                  data-testid="tracker-import-selected-btn"
                >
                  <Check size={11} />
                  <span>Import selected onto Task Board</span>
                </button>
              </div>
              <ul class="flex flex-col gap-1.5 max-h-96 overflow-y-auto">
                {#each fetchedTasks as item (item.id)}
                  <li class="gp-card p-2.5 flex items-start gap-2 bg-background/40">
                    <Checkbox
                      checked={selectedIds.has(item.id)}
                      onchange={() => toggleTaskSelection(item.id)}
                      ariaLabel={`Select ${item.title}`}
                    />
                    <div class="min-w-0 flex-1">
                      <div class="text-xs font-medium text-textPrimary truncate">{item.title}</div>
                      <div class="text-micro text-textMuted flex flex-wrap items-center gap-1.5 mt-0.5">
                        <span class="gp-chip" data-tone="neutral">{item.status}</span>
                        <span class="gp-chip" data-tone="neutral">{item.priority}</span>
                        <span class="font-mono">outbox: {item.outbox_seed.state} (confirmed={String(item.outbox_seed.confirmed)})</span>
                      </div>
                    </div>
                  </li>
                {/each}
              </ul>
            </div>
          {/if}
        </div>
      {/if}
    </div>
  </div>
{/if}
