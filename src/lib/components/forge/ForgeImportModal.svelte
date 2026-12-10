<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Check, ExternalLink, GitPullRequest, Import, LoaderCircle, MessageSquarePlus, RefreshCw, X } from "@lucide/svelte";
  import {
    discoverForgeRemote,
    forgeKindLabel,
    forgePrNoun,
    importJiraIssues,
    importLinearIssues,
    importTasksToWorkbench,
    loadForgeContext,
    loadForgeListPage,
    postForgeNote,
    type ForgeKind,
    type ForgeListSection,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
    type WorkbenchImportedTask,
  } from "../../forge/client";
  import { dedupeByKey, formatRemoteCount, formatRemoteSummary } from "../../github/pagination";
  import type { GitHubContext } from "../../github/types";
  import { newID, putTask, type Task } from "../../workbench/client";
  import { currentRepoPath } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import { openExternal } from "../../desktop/openExternal";
  import Checkbox from "../Checkbox.svelte";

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
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Forge state
  let discovered = $state<ForgeRepoRef | null>(null);
  let manualKind = $state<ForgeKind>("git_lab");
  let manualHost = $state("gitlab.com");
  let manualFullPath = $state("");
  let forgeContext = $state<GitHubContext | null>(null);
  let activeForgeRef = $state<ForgeRepoRef | null>(null);
  let forgeContextGen = 0;
  let forgePaging = $state<Record<ForgeListSection, boolean>>({
    prs: false,
    issues: false,
    runs: false,
  });
  let forgePagingError = $state<Record<ForgeListSection, string | null>>({
    prs: null,
    issues: null,
    runs: null,
  });
  let selectedPrNumber = $state<number | null>(null);
  let noteBody = $state("");
  let lastReceipt = $state<ForgeNoteReceipt | null>(null);

  // Trackers state
  type TrackerQuerySnapshot =
    | { kind: "linear"; teamKey: string | null; limit: number }
    | { kind: "jira"; siteBaseUrl: string; jql: string; email: string | null; limit: number };

  let trackerKind = $state<"linear" | "jira">("linear");
  let linearTeamKey = $state("");
  let jiraBaseUrl = $state("https://acme.atlassian.net");
  let jiraJql = $state("ORDER BY updated DESC");
  let jiraEmail = $state("");
  let fetchLimit = $state(20);
  let fetchedTasks = $state<WorkbenchImportedTask[]>([]);
  let trackerHasMore = $state(false);
  let trackerNextCursor = $state<string | null>(null);
  let trackerTotal = $state<number | null>(null);
  let trackerPaging = $state(false);
  let trackerPagingError = $state<string | null>(null);
  let activeTrackerQuery = $state<TrackerQuerySnapshot | null>(null);
  let trackerQueryGen = 0;
  let selectedIds = $state<Set<string>>(new Set());

  function resetForgePaging() {
    forgeContextGen += 1;
    forgePaging = { prs: false, issues: false, runs: false };
    forgePagingError = { prs: null, issues: null, runs: null };
  }

  function resetTrackerResults() {
    trackerQueryGen += 1;
    fetchedTasks = [];
    trackerHasMore = false;
    trackerNextCursor = null;
    trackerTotal = null;
    trackerPaging = false;
    trackerPagingError = null;
    activeTrackerQuery = null;
    selectedIds = new Set();
  }

  function selectTrackerKind(nextKind: "linear" | "jira") {
    if (trackerKind === nextKind) return;
    trackerKind = nextKind;
    resetTrackerResults();
  }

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
          resetForgePaging();
          const gen = forgeContextGen;
          const loaded = await loadForgeContext(found);
          if (gen !== forgeContextGen) return;
          forgeContext = loaded;
          activeForgeRef = found;
          selectedPrNumber = loaded.pull_requests[0]?.number ?? null;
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
    resetForgePaging();
    const gen = forgeContextGen;
    try {
      const loaded = await loadForgeContext(ref);
      if (gen !== forgeContextGen) return;
      forgeContext = loaded;
      activeForgeRef = ref;
      selectedPrNumber = loaded.pull_requests[0]?.number ?? null;
      notice = `Loaded ${loaded.pull_requests.length} ${forgePrNoun(ref.kind)}(s) and ${loaded.workflow_runs.length} pipeline(s) from ${forgeKindLabel(ref.kind)}.`;
    } catch (err) {
      if (gen === forgeContextGen) {
        error = formatError(err);
      }
    } finally {
      if (gen === forgeContextGen) {
        busy = false;
      }
    }
  }

  async function handleLoadMoreForge(section: ForgeListSection) {
    const ref = activeForgeRef ?? currentForgeRef();
    if (!ref || !forgeContext || forgePaging[section]) return;
    const gen = forgeContextGen;
    const cursor =
      section === "prs"
        ? (forgeContext.prs_next_cursor ?? null)
        : section === "issues"
          ? (forgeContext.issues_next_cursor ?? null)
          : (forgeContext.runs_next_cursor ?? null);
    forgePaging = { ...forgePaging, [section]: true };
    forgePagingError = { ...forgePagingError, [section]: null };
    try {
      const page = await loadForgeListPage({
        repo: ref,
        section,
        cursor,
      });
      if (gen !== forgeContextGen || !forgeContext) return;
      if (section === "prs") {
        forgeContext = {
          ...forgeContext,
          pull_requests: dedupeByKey(forgeContext.pull_requests, page.pull_requests, (pr) => pr.number),
          prs_truncated: page.has_more,
          prs_total: page.total_count ?? forgeContext.prs_total ?? null,
          prs_next_cursor: page.next_cursor,
        };
      } else if (section === "issues") {
        forgeContext = {
          ...forgeContext,
          issues: dedupeByKey(forgeContext.issues, page.issues, (issue) => issue.number),
          issues_truncated: page.has_more,
          issues_total: page.total_count ?? forgeContext.issues_total ?? null,
          issues_next_cursor: page.next_cursor,
        };
      } else {
        forgeContext = {
          ...forgeContext,
          workflow_runs: dedupeByKey(forgeContext.workflow_runs, page.workflow_runs, (run) => run.id),
          runs_truncated: page.has_more,
          runs_total: page.total_count ?? forgeContext.runs_total ?? null,
          runs_next_cursor: page.next_cursor,
        };
      }
    } catch (err) {
      if (gen === forgeContextGen) {
        forgePagingError = { ...forgePagingError, [section]: formatError(err) };
      }
    } finally {
      if (gen === forgeContextGen) {
        forgePaging = { ...forgePaging, [section]: false };
      }
    }
  }

  async function handlePostNote(event: SubmitEvent) {
    event.preventDefault();
    const ref = currentForgeRef();
    if (!ref || selectedPrNumber === null || !noteBody.trim()) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const receipt = await postForgeNote(ref, selectedPrNumber, noteBody.trim());
      lastReceipt = receipt;
      noteBody = "";
      notice = `Posted note #${receipt.id} on ${forgePrNoun(ref.kind)} !${selectedPrNumber}.`;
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
    trackerQueryGen += 1;
    const gen = trackerQueryGen;
    trackerPaging = false;
    trackerPagingError = null;
    const snapshot: TrackerQuerySnapshot =
      trackerKind === "linear"
        ? { kind: "linear", teamKey: linearTeamKey || null, limit: fetchLimit }
        : {
            kind: "jira",
            siteBaseUrl: jiraBaseUrl,
            jql: jiraJql,
            email: jiraEmail || null,
            limit: fetchLimit,
          };
    try {
      const page =
        snapshot.kind === "linear"
          ? await importLinearIssues(snapshot.teamKey, snapshot.limit)
          : await importJiraIssues({
              siteBaseUrl: snapshot.siteBaseUrl,
              jql: snapshot.jql,
              email: snapshot.email,
              limit: snapshot.limit,
            });
      if (gen !== trackerQueryGen) return;
      activeTrackerQuery = snapshot;
      fetchedTasks = page.items;
      trackerHasMore = page.has_more;
      trackerNextCursor = page.next_cursor;
      trackerTotal = page.total_count;
      selectedIds = new Set(page.items.map((item) => item.id));
      notice = `Fetched ${page.items.length} issue(s) from ${snapshot.kind === "linear" ? "Linear" : "Jira"}.`;
    } catch (err) {
      if (gen === trackerQueryGen) {
        error = formatError(err);
      }
    } finally {
      if (gen === trackerQueryGen) {
        busy = false;
      }
    }
  }

  async function handleLoadMoreTrackerIssues() {
    if (trackerPaging || !trackerHasMore || !activeTrackerQuery) return;
    const gen = trackerQueryGen;
    const snapshot = activeTrackerQuery;
    const cursor = trackerNextCursor;
    trackerPaging = true;
    trackerPagingError = null;
    try {
      const page =
        snapshot.kind === "linear"
          ? await importLinearIssues(snapshot.teamKey, snapshot.limit, cursor)
          : await importJiraIssues({
              siteBaseUrl: snapshot.siteBaseUrl,
              jql: snapshot.jql,
              email: snapshot.email,
              limit: snapshot.limit,
              cursor,
            });
      if (gen !== trackerQueryGen) return;
      const prevIds = new Set(fetchedTasks.map((t) => t.id));
      fetchedTasks = dedupeByKey(fetchedTasks, page.items, (t) => t.id);
      trackerHasMore = page.has_more;
      trackerNextCursor = page.next_cursor;
      trackerTotal = page.total_count ?? trackerTotal;
      const nextSelected = new Set(selectedIds);
      for (const item of page.items) {
        if (!prevIds.has(item.id)) nextSelected.add(item.id);
      }
      selectedIds = nextSelected;
    } catch (err) {
      if (gen === trackerQueryGen) {
        trackerPagingError = formatError(err);
      }
    } finally {
      if (gen === trackerQueryGen) {
        trackerPaging = false;
      }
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
              <div class="text-meta text-textMuted">
                {forgeContext.owner}/{forgeContext.repo} · {formatRemoteCount(forgeContext.pull_requests.length, forgeContext.prs_total, forgeContext.prs_truncated ?? false)} open · {formatRemoteCount(forgeContext.issues.length, forgeContext.issues_total, forgeContext.issues_truncated)} issue(s) · {formatRemoteCount(forgeContext.workflow_runs.length, forgeContext.runs_total, forgeContext.runs_truncated ?? false)} pipeline(s)
              </div>

              {#if forgeContext.pull_requests.length > 0}
                <ul class="flex flex-col gap-1.5">
                  {#each forgeContext.pull_requests as pr (pr.number)}
                    <li class="gp-card p-2.5 flex items-center justify-between gap-2 bg-background/40">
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
                {#if forgeContext.prs_truncated || forgePagingError.prs}
                  <div class="flex flex-wrap items-center justify-between gap-2 text-meta text-textMuted" data-testid="forge-prs-pagination-footer">
                    <span class="font-mono">
                      {formatRemoteSummary(forgeContext.pull_requests.length, forgeContext.prs_total, forgeContext.prs_truncated ?? false)} {forgePrNoun(activeForgeRef?.kind ?? manualKind).toLowerCase()}s
                    </span>
                    {#if forgePagingError.prs}
                      <div class="flex min-w-0 items-center gap-2 text-danger" role="alert">
                        <span class="min-w-0 truncate">{forgePagingError.prs}</span>
                        <button
                          type="button"
                          class="gp-btn shrink-0"
                          data-size="sm"
                          disabled={forgePaging.prs}
                          onclick={() => void handleLoadMoreForge("prs")}
                          data-testid="forge-retry-more-prs"
                        >
                          Try again
                        </button>
                      </div>
                    {:else}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={forgePaging.prs}
                        onclick={() => void handleLoadMoreForge("prs")}
                        data-testid="forge-load-more-prs"
                      >
                        {#if forgePaging.prs}
                          <span class="inline-flex items-center gap-1.5"><LoaderCircle size={11} class="animate-spin" /> Loading…</span>
                        {:else}
                          Load more
                        {/if}
                      </button>
                    {/if}
                  </div>
                {/if}
              {/if}

              {#if forgeContext.issues.length > 0 || forgeContext.issues_truncated}
                <div class="flex flex-col gap-1.5" data-testid="forge-issues-section">
                  <div class="gp-label">Issues ({formatRemoteCount(forgeContext.issues.length, forgeContext.issues_total, forgeContext.issues_truncated)})</div>
                  <ul class="flex flex-col gap-1 max-h-40 overflow-y-auto">
                    {#each forgeContext.issues as issue (issue.number)}
                      <li class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40">
                        <div class="min-w-0 flex-1">
                          <div class="text-xs font-medium text-textPrimary truncate">
                            #{issue.number} {issue.title}
                          </div>
                          <div class="text-micro text-textMuted font-mono truncate">
                            {issue.state}{issue.labels.length > 0 ? ` · ${issue.labels.join(", ")}` : ""}
                          </div>
                        </div>
                        {#if issue.url}
                          <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Open issue in browser" onclick={() => void openExternal(issue.url)}>
                            <ExternalLink size={12} />
                          </button>
                        {/if}
                      </li>
                    {/each}
                  </ul>
                  {#if forgeContext.issues_truncated || forgePagingError.issues}
                    <div class="flex flex-wrap items-center justify-between gap-2 text-meta text-textMuted" data-testid="forge-issues-pagination-footer">
                      <span class="font-mono">
                        {formatRemoteSummary(forgeContext.issues.length, forgeContext.issues_total, forgeContext.issues_truncated)} issues
                      </span>
                      {#if forgePagingError.issues}
                        <div class="flex min-w-0 items-center gap-2 text-danger" role="alert">
                          <span class="min-w-0 truncate">{forgePagingError.issues}</span>
                          <button
                            type="button"
                            class="gp-btn shrink-0"
                            data-size="sm"
                            disabled={forgePaging.issues}
                            onclick={() => void handleLoadMoreForge("issues")}
                            data-testid="forge-retry-more-issues"
                          >
                            Try again
                          </button>
                        </div>
                      {:else}
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          disabled={forgePaging.issues}
                          onclick={() => void handleLoadMoreForge("issues")}
                          data-testid="forge-load-more-issues"
                        >
                          {#if forgePaging.issues}
                            <span class="inline-flex items-center gap-1.5"><LoaderCircle size={11} class="animate-spin" /> Loading…</span>
                          {:else}
                            Load more
                          {/if}
                        </button>
                      {/if}
                    </div>
                  {/if}
                </div>
              {/if}

              {#if forgeContext.workflow_runs.length > 0 || forgeContext.runs_truncated}
                <div class="flex flex-col gap-1.5" data-testid="forge-runs-section">
                  <div class="gp-label">Pipelines ({formatRemoteCount(forgeContext.workflow_runs.length, forgeContext.runs_total, forgeContext.runs_truncated ?? false)})</div>
                  <ul class="flex flex-col gap-1 max-h-40 overflow-y-auto">
                    {#each forgeContext.workflow_runs as run (run.id)}
                      <li class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40">
                        <div class="min-w-0 flex-1">
                          <div class="text-xs font-medium text-textPrimary truncate">
                            #{run.id} {run.name || run.title || "Pipeline"}
                          </div>
                          <div class="text-micro text-textMuted font-mono truncate">
                            {run.head_branch || "default"} · {run.conclusion || run.status || "unknown"}
                          </div>
                        </div>
                        {#if run.url}
                          <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Open pipeline in browser" onclick={() => void openExternal(run.url)}>
                            <ExternalLink size={12} />
                          </button>
                        {/if}
                      </li>
                    {/each}
                  </ul>
                  {#if forgeContext.runs_truncated || forgePagingError.runs}
                    <div class="flex flex-wrap items-center justify-between gap-2 text-meta text-textMuted" data-testid="forge-runs-pagination-footer">
                      <span class="font-mono">
                        {formatRemoteSummary(forgeContext.workflow_runs.length, forgeContext.runs_total, forgeContext.runs_truncated ?? false)} pipelines
                      </span>
                      {#if forgePagingError.runs}
                        <div class="flex min-w-0 items-center gap-2 text-danger" role="alert">
                          <span class="min-w-0 truncate">{forgePagingError.runs}</span>
                          <button
                            type="button"
                            class="gp-btn shrink-0"
                            data-size="sm"
                            disabled={forgePaging.runs}
                            onclick={() => void handleLoadMoreForge("runs")}
                            data-testid="forge-retry-more-runs"
                          >
                            Try again
                          </button>
                        </div>
                      {:else}
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          disabled={forgePaging.runs}
                          onclick={() => void handleLoadMoreForge("runs")}
                          data-testid="forge-load-more-runs"
                        >
                          {#if forgePaging.runs}
                            <span class="inline-flex items-center gap-1.5"><LoaderCircle size={11} class="animate-spin" /> Loading…</span>
                          {:else}
                            Load more
                          {/if}
                        </button>
                      {/if}
                    </div>
                  {/if}
                </div>
              {/if}

              <form class="gp-card p-3 bg-background/60 flex flex-col gap-2" onsubmit={handlePostNote}>
                <div class="gp-label">Post review note on {forgePrNoun(manualKind)} {selectedPrNumber !== null ? `!${selectedPrNumber}` : "(select one above)"}</div>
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
                    disabled={busy || selectedPrNumber === null || !noteBody.trim()}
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
                  onclick={() => selectTrackerKind("linear")}
                >
                  Linear
                </button>
                <button
                  type="button"
                  class="gp-seg-btn"
                  aria-pressed={trackerKind === "jira"}
                  data-active={trackerKind === "jira"}
                  onclick={() => selectTrackerKind("jira")}
                >
                  Jira
                </button>
              </div>
              <label class="text-micro text-textMuted flex items-center gap-1.5">
                <span>Limit</span>
                <input type="number" min="1" max="100" class="gp-field w-16" bind:value={fetchLimit} />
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
              {#if trackerHasMore || trackerPagingError}
                <div class="flex flex-wrap items-center justify-between gap-2 text-meta text-textMuted" data-testid="tracker-pagination-footer">
                  <span class="font-mono">
                    {formatRemoteSummary(fetchedTasks.length, trackerTotal, trackerHasMore)} issues
                  </span>
                  {#if trackerPagingError}
                    <div class="flex min-w-0 items-center gap-2 text-danger" role="alert">
                      <span class="min-w-0 truncate">{trackerPagingError}</span>
                      <button
                        type="button"
                        class="gp-btn shrink-0"
                        data-size="sm"
                        disabled={trackerPaging}
                        onclick={() => void handleLoadMoreTrackerIssues()}
                        data-testid="tracker-retry-more-btn"
                      >
                        Try again
                      </button>
                    </div>
                  {:else}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={trackerPaging}
                      onclick={() => void handleLoadMoreTrackerIssues()}
                      data-testid="tracker-load-more-btn"
                    >
                      {#if trackerPaging}
                        <span class="inline-flex items-center gap-1.5"><LoaderCircle size={11} class="animate-spin" /> Loading…</span>
                      {:else}
                        Load more
                      {/if}
                    </button>
                  {/if}
                </div>
              {/if}
            </div>
          {/if}
        {/if}
      </div>
    </div>
  </div>
{/if}
