<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import {
    Check,
    CircleDot,
    ExternalLink,
    GitPullRequest,
    Import,
    LoaderCircle,
    MessageSquarePlus,
    Play,
    RefreshCw,
    Tag,
    X,
  } from "@lucide/svelte";
  import {
    discoverForgeRemote,
    forgeKindLabel,
    forgePrNoun,
    importJiraIssues,
    importLinearIssues,
    importTasksToWorkbench,
    listForgeIssues,
    listForgePipelines,
    listForgePullRequests,
    listForgeReleases,
    loadForgeContext,
    postForgeNote,
    type ForgeKind,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
    type WorkbenchImportedTask,
  } from "../../forge/client";
  import type {
    GitHubContext,
    PullRequestInfo,
    ReleaseInfo,
    WorkflowRunInfo,
  } from "../../github/types";
  import type { IssueInfo } from "../../ops/model";
  import {
    createRemoteResource,
    type RemoteResource,
  } from "../../resources/remoteResource";
  import { newID, putTask, type Task } from "../../workbench/client";
  import { currentRepoPath } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import { openExternal } from "../../desktop/openExternal";
  import Checkbox from "../Checkbox.svelte";
  import ResourcePane from "../ResourcePane.svelte";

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

  const FORGE_PAGE_SIZE = 30;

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
  let loadedRef = $state<ForgeRepoRef | null>(null);
  let forgeContext = $state<GitHubContext | null>(null);
  let selectedPrNumber = $state<number | null>(null);
  let noteBody = $state("");
  let lastReceipt = $state<ForgeNoteReceipt | null>(null);

  const prResource: RemoteResource<PullRequestInfo> = createRemoteResource({
    fetchPage: (pageToken) => {
      const ref = loadedRef ?? currentForgeRef();
      if (!ref) throw new Error("No forge repository selected.");
      return listForgePullRequests({
        repo: ref,
        pageToken,
        pageSize: FORGE_PAGE_SIZE,
      });
    },
    keyOf: (pr) => pr.number,
  });

  const pipelineResource: RemoteResource<WorkflowRunInfo> = createRemoteResource({
    fetchPage: (pageToken) => {
      const ref = loadedRef ?? currentForgeRef();
      if (!ref) throw new Error("No forge repository selected.");
      return listForgePipelines({
        repo: ref,
        pageToken,
        pageSize: FORGE_PAGE_SIZE,
      });
    },
    keyOf: (run) => run.id,
  });

  const releaseResource: RemoteResource<ReleaseInfo> = createRemoteResource({
    fetchPage: (pageToken) => {
      const ref = loadedRef ?? currentForgeRef();
      if (!ref) throw new Error("No forge repository selected.");
      return listForgeReleases({
        repo: ref,
        pageToken,
        pageSize: FORGE_PAGE_SIZE,
      });
    },
    keyOf: (release) => `${release.tag_name}:${release.name}`,
  });

  const issueResource: RemoteResource<IssueInfo> = createRemoteResource({
    fetchPage: (pageToken) => {
      const ref = loadedRef ?? currentForgeRef();
      if (!ref) throw new Error("No forge repository selected.");
      return listForgeIssues({
        repo: ref,
        pageToken,
        pageSize: FORGE_PAGE_SIZE,
      });
    },
    keyOf: (issue) => issue.number,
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

  const prPluralTitle = $derived(
    (loadedRef?.kind ?? manualKind) === "git_lab"
      ? "Open merge requests"
      : "Open pull requests",
  );
  const prPrefix = $derived((loadedRef?.kind ?? manualKind) === "git_lab" ? "!" : "#");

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
        host:
          manualHost.trim() ||
          (manualKind === "bitbucket" ? "bitbucket.org" : "gitlab.com"),
        owner,
        name,
        full_path: manualFullPath.trim(),
      };
    }
    return discovered;
  }

  async function loadPagedForgeResources(ref: ForgeRepoRef) {
    loadedRef = ref;
    error = null;
    notice = null;
    if (ref.kind === "git_hub") {
      // GitHub repos use the main GitHub panel; still allow context loading here.
      const ctx = await loadForgeContext(ref);
      forgeContext = ctx;
      prResource.hydrate(
        {
          items: ctx.pull_requests,
          next_cursor: null,
          total_count: ctx.prs_truncated ? null : ctx.pull_requests.length,
          truncated: Boolean(ctx.prs_truncated),
        },
        { error: ctx.prs_error ?? null },
      );
      pipelineResource.hydrate(
        {
          items: ctx.workflow_runs,
          next_cursor: null,
          total_count: ctx.runs_truncated ? null : ctx.workflow_runs.length,
          truncated: Boolean(ctx.runs_truncated),
        },
        { error: ctx.runs_error ?? null },
      );
      releaseResource.hydrate(
        {
          items: ctx.releases ?? [],
          next_cursor: null,
          total_count: ctx.releases_truncated ? null : (ctx.releases?.length ?? 0),
          truncated: Boolean(ctx.releases_truncated),
        },
        { error: ctx.releases_error ?? null },
      );
      issueResource.hydrate(
        {
          items: ctx.issues,
          next_cursor: null,
          total_count: ctx.issues_truncated ? null : ctx.issues.length,
          truncated: Boolean(ctx.issues_truncated),
        },
        { error: ctx.issues_error ?? null },
      );
      selectedPrNumber = ctx.pull_requests[0]?.number ?? null;
      return;
    }

    // Load page 1 of all four resources concurrently so each pane gets
    // accurate next_cursor, total_count, and independent HTTP 401/403/500 error isolation.
    await Promise.all([
      prResource.load(),
      pipelineResource.load(),
      releaseResource.load(),
      issueResource.load(),
    ]);
    forgeContext = {
      available: true,
      cli_present: true,
      host: ref.host,
      owner: ref.owner,
      repo: ref.name,
      html_url: `https://${ref.host}/${ref.full_path}`,
      pull_requests: $prResource.items,
      prs_truncated: $prResource.truncated,
      prs_error: $prResource.error,
      issues: $issueResource.items,
      issues_truncated: $issueResource.truncated,
      issues_error: $issueResource.error,
      workflow_runs: $pipelineResource.items,
      runs_truncated: $pipelineResource.truncated,
      runs_error: $pipelineResource.error,
      releases: $releaseResource.items,
      releases_truncated: $releaseResource.truncated,
      releases_error: $releaseResource.error,
      error: null,
      warnings: [],
    };
    selectedPrNumber = $prResource.items[0]?.number ?? null;

    const allFailed =
      $prResource.status === "error" &&
      $pipelineResource.status === "error" &&
      $releaseResource.status === "error";
    if (allFailed) {
      error =
        $prResource.error ??
        $pipelineResource.error ??
        $releaseResource.error ??
        `Could not load ${forgeKindLabel(ref.kind)} resources.`;
    } else {
      notice = `Loaded ${$prResource.items.length} ${forgePrNoun(ref.kind)}(s), ${$pipelineResource.items.length} pipeline(s), and ${$releaseResource.items.length} release(s) from ${forgeKindLabel(ref.kind)}.`;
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
          await loadPagedForgeResources(found);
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
      await loadPagedForgeResources(ref);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handlePostNote(event: SubmitEvent) {
    event.preventDefault();
    const ref = loadedRef ?? currentForgeRef();
    if (!ref || selectedPrNumber === null || !noteBody.trim()) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const receipt = await postForgeNote(ref, selectedPrNumber, noteBody.trim());
      lastReceipt = receipt;
      noteBody = "";
      notice = `Posted note #${receipt.id} on ${forgePrNoun(ref.kind)} ${prPrefix}${selectedPrNumber}.`;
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
      const { imported, failed } = await importTasksToWorkbench(
        chosen,
        repositoryId,
        putTask,
        newID,
      );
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

  function pipelineTone(status: string, conclusion: string): "ok" | "danger" | "warn" | "neutral" {
    const c = (conclusion || status || "").toLowerCase();
    if (c === "success" || c === "passed" || c === "successful") return "ok";
    if (c === "failure" || c === "failed" || c === "error") return "danger";
    if (c === "in_progress" || c === "running" || c === "pending" || c === "queued") return "warn";
    return "neutral";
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
      class="gp-card w-full max-w-5xl max-h-[88vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="forge-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <div class="flex items-center gap-2 min-w-0">
          <GitPullRequest size={15} class="text-accent shrink-0" />
          <h2 id="forge-import-modal-title" class="text-sm font-semibold text-textPrimary truncate">
            Multi-Forge &amp; Issue Trackers
          </h2>
          {#if loadedRef}
            <span class="gp-chip" data-tone="neutral">
              {forgeKindLabel(loadedRef.kind)} · {loadedRef.full_path}
            </span>
          {/if}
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

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        {#if error}
          <div
            class="gp-notice text-meta"
            data-tone="danger"
            role="alert"
            data-testid="forge-modal-error"
          >
            {error}
          </div>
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
              <input
                type="text"
                class="gp-field"
                placeholder="Host (gitlab.com)"
                bind:value={manualHost}
                aria-label="Forge host"
              />
              <input
                type="text"
                class="gp-field"
                placeholder="owner/repo"
                bind:value={manualFullPath}
                aria-label="Forge repository path"
              />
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
                Load MRs, Pipelines &amp; Releases
              </button>
            </div>
          </div>

          {#if forgeContext || $prResource.status !== "idle" || $pipelineResource.status !== "idle" || $releaseResource.status !== "idle"}
            <div
              class="grid grid-cols-1 lg:grid-cols-12 gap-3 items-start"
              data-testid="forge-context-view"
            >
              <!-- Left column: Merge / Pull Requests + Review Note composer + Issues -->
              <div class="lg:col-span-7 flex flex-col gap-3 min-w-0">
                <ResourcePane
                  title={prPluralTitle}
                  icon={GitPullRequest}
                  status={$prResource.status}
                  loadedCount={$prResource.items.length}
                  totalCount={$prResource.totalCount}
                  truncated={$prResource.truncated}
                  capReached={$prResource.capReached}
                  hasMore={Boolean($prResource.nextCursor)}
                  loadingMore={$prResource.loadingMore}
                  error={$prResource.error}
                  warning={$prResource.warning}
                  emptyTitle="No open requests"
                  emptyHint="No open merge or pull requests were returned by this forge."
                  compact
                  testId="forge-prs-pane"
                  onRetry={() => void prResource.load()}
                  onLoadMore={() => void prResource.loadMore()}
                >
                  <ul class="flex flex-col gap-1.5">
                    {#each $prResource.items as pr (pr.number)}
                      <li
                        class="gp-card p-2.5 flex items-center justify-between gap-2 bg-background/40 transition-colors {selectedPrNumber === pr.number ? 'ring-1 ring-accent' : ''}"
                      >
                        <button
                          type="button"
                          class="text-left min-w-0 flex-1"
                          onclick={() => (selectedPrNumber = pr.number)}
                        >
                          <div class="text-xs font-medium text-textPrimary truncate">
                            {prPrefix}{pr.number} {pr.title}
                          </div>
                          <div class="text-micro text-textMuted font-mono truncate">
                            {pr.head_ref} → {pr.base_ref} · {pr.state} · CI: {pr.ci_status || "unknown"}
                          </div>
                        </button>
                        {#if pr.url}
                          <button
                            type="button"
                            class="gp-icon-btn shrink-0"
                            data-size="sm"
                            aria-label="Open MR in browser"
                            onclick={() => void openExternal(pr.url)}
                          >
                            <ExternalLink size={12} />
                          </button>
                        {/if}
                      </li>
                    {/each}
                  </ul>
                </ResourcePane>

                <form
                  class="gp-card p-3 bg-background/60 flex flex-col gap-2"
                  onsubmit={handlePostNote}
                >
                  <div class="gp-label">
                    Post review note on {forgePrNoun(loadedRef?.kind ?? manualKind)} {selectedPrNumber !== null ? `${prPrefix}${selectedPrNumber}` : "(select one above)"}
                  </div>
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

                {#if $issueResource.items.length > 0 || $issueResource.status === "error"}
                  <ResourcePane
                    title="Open issues"
                    icon={CircleDot}
                    status={$issueResource.status}
                    loadedCount={$issueResource.items.length}
                    totalCount={$issueResource.totalCount}
                    truncated={$issueResource.truncated}
                    capReached={$issueResource.capReached}
                    hasMore={Boolean($issueResource.nextCursor)}
                    loadingMore={$issueResource.loadingMore}
                    error={$issueResource.error}
                    warning={$issueResource.warning}
                    emptyTitle="No open issues"
                    compact
                    testId="forge-issues-pane"
                    onRetry={() => void issueResource.load()}
                    onLoadMore={() => void issueResource.loadMore()}
                  >
                    <ul class="flex flex-col gap-1.5">
                      {#each $issueResource.items as issue (issue.number)}
                        <li class="gp-card p-2.5 flex items-center justify-between gap-2 bg-background/40">
                          <div class="min-w-0 flex-1">
                            <div class="text-xs font-medium text-textPrimary truncate">
                              #{issue.number} {issue.title}
                            </div>
                            <div class="text-micro text-textMuted font-mono truncate">
                              {issue.author || "unknown"}
                              {#if issue.labels.length > 0}
                                · {issue.labels.slice(0, 3).join(", ")}
                              {/if}
                            </div>
                          </div>
                          {#if issue.url}
                            <button
                              type="button"
                              class="gp-icon-btn shrink-0"
                              data-size="sm"
                              aria-label={`Open issue #${issue.number}`}
                              onclick={() => void openExternal(issue.url)}
                            >
                              <ExternalLink size={12} />
                            </button>
                          {/if}
                        </li>
                      {/each}
                    </ul>
                  </ResourcePane>
                {/if}
              </div>

              <!-- Right column: Pipelines & Releases stacked -->
              <div class="lg:col-span-5 flex flex-col gap-3 min-w-0">
                <ResourcePane
                  title="Pipelines"
                  icon={Play}
                  status={$pipelineResource.status}
                  loadedCount={$pipelineResource.items.length}
                  totalCount={$pipelineResource.totalCount}
                  truncated={$pipelineResource.truncated}
                  capReached={$pipelineResource.capReached}
                  hasMore={Boolean($pipelineResource.nextCursor)}
                  loadingMore={$pipelineResource.loadingMore}
                  error={$pipelineResource.error}
                  warning={$pipelineResource.warning}
                  emptyTitle="No pipelines found"
                  emptyHint="No CI pipelines were returned for this repository."
                  compact
                  testId="forge-pipelines-pane"
                  onRetry={() => void pipelineResource.load()}
                  onLoadMore={() => void pipelineResource.loadMore()}
                >
                  <ul class="flex flex-col gap-1.5">
                    {#each $pipelineResource.items as run (run.id)}
                      <li class="gp-card p-2.5 flex items-center justify-between gap-2 bg-background/40">
                        <div class="min-w-0 flex-1">
                          <div class="flex items-center gap-1.5 min-w-0">
                            <span class="text-xs font-medium text-textPrimary truncate">
                              {run.title || run.name}
                            </span>
                            <span
                              class="gp-chip shrink-0"
                              data-tone={pipelineTone(run.status, run.conclusion)}
                            >
                              {run.conclusion || run.status || "unknown"}
                            </span>
                          </div>
                          <div class="text-micro text-textMuted font-mono truncate">
                            {run.head_branch || "default"}
                          </div>
                        </div>
                        {#if run.url}
                          <button
                            type="button"
                            class="gp-icon-btn shrink-0"
                            data-size="sm"
                            aria-label={`Open pipeline ${run.title || run.name}`}
                            onclick={() => void openExternal(run.url)}
                          >
                            <ExternalLink size={12} />
                          </button>
                        {/if}
                      </li>
                    {/each}
                  </ul>
                </ResourcePane>

                <ResourcePane
                  title="Releases"
                  icon={Tag}
                  status={$releaseResource.status}
                  loadedCount={$releaseResource.items.length}
                  totalCount={$releaseResource.totalCount}
                  truncated={$releaseResource.truncated}
                  capReached={$releaseResource.capReached}
                  hasMore={Boolean($releaseResource.nextCursor)}
                  loadingMore={$releaseResource.loadingMore}
                  error={$releaseResource.error}
                  warning={$releaseResource.warning}
                  emptyTitle="No releases found"
                  emptyHint="No releases or tags were returned for this repository."
                  compact
                  testId="forge-releases-pane"
                  onRetry={() => void releaseResource.load()}
                  onLoadMore={() => void releaseResource.loadMore()}
                >
                  <ul class="flex flex-col gap-1.5">
                    {#each $releaseResource.items as release, i (`${release.tag_name || release.name || "rel"}#${i}`)}
                      <li class="gp-card p-2.5 flex items-center justify-between gap-2 bg-background/40">
                        <div class="min-w-0 flex-1">
                          <div class="flex items-center gap-1.5 flex-wrap">
                            {#if release.tag_name}
                              <span class="text-xs font-mono font-medium text-accent">
                                {release.tag_name}
                              </span>
                            {/if}
                            {#if release.name && release.name !== release.tag_name}
                              <span class="text-xs text-textPrimary truncate">{release.name}</span>
                            {/if}
                            {#if release.is_latest}
                              <span class="gp-chip" data-tone="ok">latest</span>
                            {/if}
                            {#if release.is_prerelease}
                              <span class="gp-chip" data-tone="warn">pre-release</span>
                            {/if}
                          </div>
                          {#if release.published_at || release.created_at}
                            <div class="text-micro text-textMuted font-mono truncate">
                              {(release.published_at || release.created_at).slice(0, 10)}
                            </div>
                          {/if}
                        </div>
                        {#if release.url}
                          <button
                            type="button"
                            class="gp-icon-btn shrink-0"
                            data-size="sm"
                            aria-label={`Open release ${release.tag_name || release.name}`}
                            onclick={() => void openExternal(release.url)}
                          >
                            <ExternalLink size={12} />
                          </button>
                        {/if}
                      </li>
                    {/each}
                  </ul>
                </ResourcePane>
              </div>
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
                <input
                  type="number"
                  min="1"
                  max="50"
                  class="gp-field w-16"
                  bind:value={fetchLimit}
                />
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
                <input
                  type="url"
                  class="gp-field"
                  placeholder="https://org.atlassian.net"
                  bind:value={jiraBaseUrl}
                  aria-label="Jira site URL"
                />
                <input
                  type="text"
                  class="gp-field"
                  placeholder="JQL query"
                  bind:value={jiraJql}
                  aria-label="Jira JQL"
                />
                <input
                  type="email"
                  class="gp-field"
                  placeholder="Atlassian email (optional)"
                  bind:value={jiraEmail}
                  aria-label="Jira email"
                />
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
                <span class="text-meta text-textMuted">
                  {selectedIds.size} of {fetchedTasks.length} selected
                </span>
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
                      <div class="text-xs font-medium text-textPrimary truncate">
                        {item.title}
                      </div>
                      <div class="text-micro text-textMuted flex flex-wrap items-center gap-1.5 mt-0.5">
                        <span class="gp-chip" data-tone="neutral">{item.status}</span>
                        <span class="gp-chip" data-tone="neutral">{item.priority}</span>
                        {#if item.external_key}
                          <span class="font-mono text-textMuted">{item.external_key}</span>
                        {/if}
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
