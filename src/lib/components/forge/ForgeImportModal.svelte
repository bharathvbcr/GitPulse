<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { AlertTriangle, Check, ExternalLink, GitPullRequest, Import, LoaderCircle, MessageSquarePlus, RefreshCw, X } from "@lucide/svelte";
  import {
    collectForgeWarnings,
    discoverForgeRemote,
    forgeKindLabel,
    forgePrNoun,
    formatForgeCount,
    formatForgeTruncationNotice,
    importJiraIssues,
    importLinearIssues,
    importTasksToWorkbench,
    loadForgeContext,
    loadForgePage,
    mergeForgePageIntoContext,
    postForgeNote,
    type ForgeKind,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
    type WorkbenchImportedTask,
  } from "../../forge/client";
  import type { GitHubContext } from "../../github/types";
  import { newID, putTask, type Task } from "../../workbench/client";
  import { currentRepoPath } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import { openExternal } from "../../desktop/openExternal";
  import Checkbox from "../Checkbox.svelte";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";

  let {
    isOpen = false,
    initialTab = "forge",
    repositoryId = null,
    initialForgeContext = null,
    onClose,
    onImported,
  }: {
    isOpen?: boolean;
    initialTab?: "forge" | "trackers";
    repositoryId?: string | null;
    initialForgeContext?: GitHubContext | null;
    onClose?: () => void;
    onImported?: (tasks: Task[]) => void;
  } = $props();

  let tabOverride = $state<"forge" | "trackers" | null>(null);
  const activeTab = $derived(tabOverride ?? initialTab);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Forge state
  let discovered = $state<ForgeRepoRef | null>(null);
  let manualKind = $state<ForgeKind>("git_lab");
  let manualHost = $state("gitlab.com");
  let manualFullPath = $state("");
  let loadedForgeContext = $state<GitHubContext | null>(null);
  const forgeContext = $derived(loadedForgeContext ?? initialForgeContext);
  let selectedPrNumber = $state<number | null>(null);
  const activeSelectedPrNumber = $derived(selectedPrNumber ?? forgeContext?.pull_requests[0]?.number ?? null);
  let prsExpanded = $state(false);
  let loadingMorePrs = $state(false);
  let noteBody = $state("");
  let lastReceipt = $state<ForgeNoteReceipt | null>(null);

  const visiblePrs = $derived(
    forgeContext ? previewSlice(forgeContext.pull_requests, prsExpanded, LIST_PREVIEW_ROWS) : [],
  );
  const truncationNotice = $derived(
    forgeContext ? formatForgeTruncationNotice(forgeContext, manualKind) : null,
  );
  const forgeWarnings = $derived(forgeContext ? collectForgeWarnings(forgeContext) : []);
  const remainingPrCount = $derived(
    forgeContext &&
      typeof forgeContext.prs_total === "number" &&
      forgeContext.prs_total > forgeContext.pull_requests.length
      ? forgeContext.prs_total - forgeContext.pull_requests.length
      : null,
  );
  const prSummaryShortNoun = $derived(manualKind === "git_lab" ? "MRs" : "PRs");
  const prToggleNoun = $derived(manualKind === "git_lab" ? "merge requests" : "pull requests");
  const prShowingLabel = $derived.by(() => {
    if (!forgeContext || forgeContext.pull_requests.length === 0) return null;
    const loaded = forgeContext.pull_requests.length;
    const total = forgeContext.prs_total;
    if (loaded <= visiblePrs.length && !forgeContext.prs_truncated && typeof total !== "number") {
      return null;
    }
    const loadedSuffix = forgeContext.prs_truncated && typeof total !== "number" ? "+" : "";
    const totalPart = typeof total === "number" ? ` (${total.toLocaleString()} total)` : "";
    return `Showing ${visiblePrs.length} of ${loaded.toLocaleString()}${loadedSuffix} loaded${totalPart}`;
  });

  // Trackers state
  let trackerKind = $state<"linear" | "jira">("linear");
  let linearTeamKey = $state("");
  let jiraBaseUrl = $state("https://acme.atlassian.net");
  let jiraJql = $state("ORDER BY updated DESC");
  let jiraEmail = $state("");
  let fetchLimit = $state(20);
  let fetchedTasks = $state<WorkbenchImportedTask[]>([]);
  let selectedIds = $state<Set<string>>(new Set());

  $effect(() => {
    if (isOpen) {
      tabOverride = null;
      if ($currentRepoPath && !discovered) {
        void handleDiscover();
      }
    }
  });

  function currentForgeRef(): ForgeRepoRef | null {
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
          const ctx = await loadForgeContext(found);
          loadedForgeContext = ctx;
          prsExpanded = false;
          selectedPrNumber = ctx.pull_requests[0]?.number ?? null;
        }
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleLoadForge() {
    const ref = currentForgeRef();
    if (!ref) {
      error = "Enter a GitLab or Bitbucket repository path (e.g. group/repo).";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      const ctx = await loadForgeContext(ref);
      loadedForgeContext = ctx;
      prsExpanded = false;
      selectedPrNumber = ctx.pull_requests[0]?.number ?? null;
      const prCountText = formatForgeCount(ctx.pull_requests.length, ctx.prs_total, ctx.prs_truncated);
      const runCountText = formatForgeCount(ctx.workflow_runs.length, ctx.runs_total, ctx.runs_truncated);
      notice = `Loaded ${prCountText} ${forgePrNoun(ref.kind)}(s) and ${runCountText} pipeline(s) from ${forgeKindLabel(ref.kind)}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleLoadMorePrs() {
    const ctx = forgeContext;
    const cursor = ctx?.prs_next_cursor;
    if (!ctx || !cursor || loadingMorePrs) return;
    const ref: ForgeRepoRef = currentForgeRef() ?? {
      kind: manualKind,
      host: ctx.host || manualHost,
      owner: ctx.owner,
      name: ctx.repo,
      full_path: `${ctx.owner}/${ctx.repo}`,
    };
    loadingMorePrs = true;
    error = null;
    try {
      const page = await loadForgePage(ref, "pull_requests", cursor);
      loadedForgeContext = mergeForgePageIntoContext(ctx, page);
    } catch (err) {
      error = formatError(err);
    } finally {
      loadingMorePrs = false;
    }
  }

  async function handlePostNote(event: SubmitEvent) {
    event.preventDefault();
    const ref = currentForgeRef();
    const targetPr = activeSelectedPrNumber;
    if (!ref || targetPr === null || !noteBody.trim()) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const receipt = await postForgeNote(ref, targetPr, noteBody.trim());
      lastReceipt = receipt;
      noteBody = "";
      notice = `Posted note #${receipt.id} on ${forgePrNoun(ref.kind)} !${targetPr}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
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
</script>

{#if isOpen}
  <div
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="forge-import-modal-title"
      class="gp-card w-full max-w-3xl max-h-[85vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="forge-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <div class="flex items-center gap-2">
          <GitPullRequest size={15} class="text-accent" />
          <h2 id="forge-import-modal-title" class="text-sm font-semibold text-textPrimary">
            Multi-Forge &amp; Issue Trackers
          </h2>
        </div>
        <div class="flex items-center gap-2">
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

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {/if}
        {#if notice}
          <div class="gp-notice text-meta" data-tone="ok" role="status">{notice}</div>
        {/if}

        {#if activeTab === "forge"}
          <div class="gp-card p-3 bg-background/60 flex flex-col gap-2">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <span class="gp-label">Forge target</span>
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
            <div class="flex justify-end">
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

          {#if forgeContext}
            <div class="flex flex-col gap-3" data-testid="forge-context-view">
              {#if truncationNotice}
                <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="forge-truncation-notice">
                  <AlertTriangle size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
                  <span>{truncationNotice}</span>
                </div>
              {/if}

              {#if forgeWarnings.length > 0}
                <div class="gp-notice text-meta flex-col! gap-1!" data-tone="warn" role="status" data-testid="forge-warnings-notice">
                  {#each forgeWarnings as warning (warning)}
                    <div class="flex items-start gap-2">
                      <AlertTriangle size={13} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
                      <span>{warning}</span>
                    </div>
                  {/each}
                </div>
              {/if}

              <div class="flex items-center justify-between gap-2 flex-wrap text-meta text-textMuted tabular-nums" data-testid="forge-summary-row">
                <div>
                  <span class="font-mono text-textPrimary">{forgeContext.owner}/{forgeContext.repo}</span>
                  <span> · {formatForgeCount(forgeContext.pull_requests.length, forgeContext.prs_total, forgeContext.prs_truncated)} {prSummaryShortNoun}</span>
                  <span> · {formatForgeCount(forgeContext.issues.length, forgeContext.issues_total, forgeContext.issues_truncated)} issues</span>
                  <span> · {formatForgeCount(forgeContext.workflow_runs.length, forgeContext.runs_total, forgeContext.runs_truncated)} pipelines</span>
                </div>
                {#if prShowingLabel}
                  <span class="text-micro text-textMuted" data-testid="forge-pr-showing-count">
                    {prShowingLabel}
                  </span>
                {/if}
              </div>

              {#if visiblePrs.length > 0}
                <ul class="flex flex-col gap-1.5" data-testid="forge-pr-list">
                  {#each visiblePrs as pr (pr.number)}
                    {@const isSelected = activeSelectedPrNumber === pr.number}
                    <li
                      class="gp-card p-2.5 flex items-center justify-between gap-2 transition-colors {isSelected ? 'bg-surfaceElevated/60 border-accent/65' : 'bg-background/40'}"
                      data-selected={isSelected ? "true" : undefined}
                    >
                      <button
                        type="button"
                        class="text-left min-w-0 flex-1"
                        onclick={() => (selectedPrNumber = pr.number)}
                      >
                        <div class="text-xs font-medium text-textPrimary truncate">
                          !{pr.number} {pr.title}
                        </div>
                        <div class="text-micro text-textMuted font-mono truncate">
                          {pr.head_ref} → {pr.base_ref} · {pr.state} · CI: {pr.ci_status || "unknown"}
                        </div>
                      </button>
                      {#if pr.url}
                        <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Open MR in browser" onclick={() => void openExternal(pr.url)}>
                          <ExternalLink size={12} />
                        </button>
                      {/if}
                    </li>
                  {/each}
                </ul>
              {/if}

              {#if forgeContext.pull_requests.length > LIST_PREVIEW_ROWS || forgeContext.prs_next_cursor}
                <div class="flex items-center gap-2" data-testid="forge-pr-pagination-bar">
                  {#if forgeContext.pull_requests.length > LIST_PREVIEW_ROWS}
                    <div class="flex-1 min-w-0">
                      <ListPreviewToggle
                        total={forgeContext.pull_requests.length}
                        noun={prToggleNoun}
                        bind:expanded={prsExpanded}
                      />
                    </div>
                  {/if}
                  {#if forgeContext.prs_next_cursor}
                    <button
                      type="button"
                      class="gp-btn shrink-0 tabular-nums"
                      data-size="sm"
                      disabled={busy || loadingMorePrs}
                      onclick={() => void handleLoadMorePrs()}
                      data-testid="forge-load-more-prs-btn"
                    >
                      {#if loadingMorePrs}
                        <LoaderCircle size={11} class="animate-spin" />
                        <span>Loading…</span>
                      {:else if remainingPrCount !== null}
                        <span>Load more ({remainingPrCount.toLocaleString()} remaining)</span>
                      {:else}
                        <span>Load more</span>
                      {/if}
                    </button>
                  {/if}
                </div>
              {/if}

              <form class="gp-card p-3 bg-background/60 flex flex-col gap-2" onsubmit={handlePostNote}>
                <div class="gp-label">Post review note on {forgePrNoun(manualKind)} {activeSelectedPrNumber !== null ? `!${activeSelectedPrNumber}` : "(select one above)"}</div>
                <textarea
                  class="gp-field-multi min-h-20"
                  placeholder="Write a review note…"
                  bind:value={noteBody}
                  aria-label="Review note body"
                ></textarea>
                <div class="flex items-center justify-between gap-2">
                  {#if lastReceipt}
                    <span class="text-micro text-textMuted">Last note #{lastReceipt.id} posted.</span>
                  {:else}
                    <span></span>
                  {/if}
                  <button
                    type="submit"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={busy || activeSelectedPrNumber === null || !noteBody.trim()}
                    data-testid="forge-post-note-btn"
                  >
                    <MessageSquarePlus size={11} />
                    <span>Post note</span>
                  </button>
                </div>
              </form>
            </div>
          {/if}
        {:else}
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
              <ul class="flex flex-col gap-1.5 max-h-72 overflow-y-auto">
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
        {/if}
      </div>
    </div>
  </div>
{/if}
