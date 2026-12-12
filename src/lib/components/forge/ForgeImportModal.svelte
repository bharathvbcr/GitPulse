<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import {
    Check,
    ExternalLink,
    GitPullRequest,
    Import,
    LoaderCircle,
    MessageSquarePlus,
    RefreshCw,
    RotateCw,
    X,
  } from "@lucide/svelte";
  import {
    discoverForgeRemote,
    forgeKindLabel,
    forgePrNoun,
    importJiraIssues,
    importLinearIssues,
    importTasksToWorkbench,
    postForgeNote,
    type ForgeKind,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
    type WorkbenchImportedTask,
  } from "../../forge/client";
  import {
    createForgeRemoteListStore,
    DEFAULT_PAGE_SIZES,
    formatLoadMoreLabel,
    formatRemoteSectionStatus,
    formatRemoteTabCount,
    type ForgeRemoteListStore,
    type ForgeResourceKind,
  } from "../../forge/remoteListStore.svelte";
  import { newID, putTask, type Task } from "../../workbench/client";
  import { currentRepoPath } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import { LIST_PREVIEW_ROWS, overflowsPreview } from "../../ui/previewList";
  import { openExternal } from "../../desktop/openExternal";
  import Checkbox from "../Checkbox.svelte";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";

  let {
    isOpen = false,
    initialTab = "forge",
    repositoryId = null,
    remoteListStore,
    onClose,
    onImported,
  }: {
    isOpen?: boolean;
    initialTab?: "forge" | "trackers";
    repositoryId?: string | null;
    remoteListStore?: ForgeRemoteListStore;
    onClose?: () => void;
    onImported?: (tasks: Task[]) => void;
  } = $props();

  const ownedStore = createForgeRemoteListStore();
  const forgeStore = $derived(remoteListStore ?? ownedStore);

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
  let selectedPrNumber = $state<number | null>(null);
  let noteBody = $state("");
  let lastReceipt = $state<ForgeNoteReceipt | null>(null);

  // Trackers state
  let trackerKind = $state<"linear" | "jira">("linear");
  let linearTeamKey = $state("");
  let jiraBaseUrl = $state("https://acme.atlassian.net");
  let jiraJql = $state("ORDER BY updated DESC");
  let jiraEmail = $state("");
  let fetchLimit = $state(20);
  let fetchedTasks = $state<WorkbenchImportedTask[]>([]);
  let selectedIds = $state<Set<string>>(new Set());

  const activeForgeRepo = $derived(forgeStore.repo);
  const activeResourceTab = $derived(forgeStore.activeTab);
  const activeSection = $derived(forgeStore.getSection(activeResourceTab));
  const visiblePullRequests = $derived(forgeStore.visibleItems("pull_requests", LIST_PREVIEW_ROWS));
  const visibleIssues = $derived(forgeStore.visibleItems("issues", LIST_PREVIEW_ROWS));
  const visiblePipelines = $derived(forgeStore.visibleItems("pipelines", LIST_PREVIEW_ROWS));
  const prPrefix = $derived((activeForgeRepo?.kind ?? manualKind) === "git_lab" ? "!" : "#");
  const prTabTitle = $derived(
    (activeForgeRepo?.kind ?? manualKind) === "git_lab" ? "Merge Requests" : "Pull Requests",
  );
  const showPaginationFooter = $derived(
    overflowsPreview(activeSection.items.length, LIST_PREVIEW_ROWS) ||
      (activeSection.hasMore && activeSection.nextCursor !== null),
  );

  $effect(() => {
    const prs = forgeStore.pullRequests.items;
    if (prs.length === 0) {
      selectedPrNumber = null;
      return;
    }
    if (selectedPrNumber === null || !prs.some((pr) => pr.number === selectedPrNumber)) {
      selectedPrNumber = prs[0]?.number ?? null;
    }
  });

  $effect(() => {
    if (isOpen) {
      tabOverride = null;
      if ($currentRepoPath && !discovered && !forgeStore.repo) {
        void handleDiscover();
      }
    }
  });

  $effect(() => {
    return () => {
      if (!remoteListStore) {
        ownedStore.dispose();
      }
    };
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
    return discovered ?? forgeStore.repo;
  }

  function tabLabel(kind: ForgeResourceKind): string {
    const base =
      kind === "pull_requests" ? prTabTitle : kind === "issues" ? "Issues" : "Pipelines";
    const count = formatRemoteTabCount(forgeStore.getSection(kind));
    return count !== null ? `${base} (${count})` : base;
  }

  function pipelineTone(status: string, conclusion: string): "ok" | "danger" | "warn" | "neutral" {
    if (conclusion === "success") return "ok";
    if (conclusion === "failure") return "danger";
    if (status === "in_progress" || status === "queued") return "warn";
    return "neutral";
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
          await forgeStore.selectRepo(found, "pull_requests");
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
    error = null;
    notice = null;
    lastReceipt = null;
    await forgeStore.selectRepo(ref, activeResourceTab);
    const section = forgeStore.getSection(activeResourceTab);
    if (!section.error) {
      const totalSuffix =
        section.totalCount !== null ? ` (${section.totalCount.toLocaleString()} total)` : "";
      notice = `Loaded ${section.items.length} ${activeResourceTab === "pull_requests" ? `${forgePrNoun(ref.kind)}(s)` : activeResourceTab} from ${forgeKindLabel(ref.kind)}${totalSuffix}.`;
    }
  }

  async function handleSelectResourceTab(kind: ForgeResourceKind) {
    await forgeStore.setActiveTab(kind);
  }

  async function handleLoadMore() {
    await forgeStore.loadMore(activeResourceTab);
  }

  async function handleRetrySection() {
    await forgeStore.retry(activeResourceTab);
  }

  async function handlePostNote(event: SubmitEvent) {
    event.preventDefault();
    const ref = activeForgeRepo ?? currentForgeRef();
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
                disabled={!$currentRepoPath || busy || forgeStore.isBusy}
                onclick={() => void handleDiscover()}
                data-testid="forge-discover-btn"
              >
                <RefreshCw size={11} class={busy ? "animate-spin" : ""} />
                <span>Detect from repository</span>
              </button>
            </div>
            <div class="grid grid-cols-1 sm:grid-cols-[9rem_11rem_1fr_auto] gap-2 items-center">
              <select class="gp-select" bind:value={manualKind} aria-label="Forge kind">
                <option value="git_lab">GitLab</option>
                <option value="bitbucket">Bitbucket</option>
                <option value="git_hub">GitHub</option>
              </select>
              <input
                type="text"
                class="gp-field font-mono"
                placeholder="Host (gitlab.com)"
                bind:value={manualHost}
                aria-label="Forge host"
              />
              <input
                type="text"
                class="gp-field font-mono"
                placeholder="owner/repo"
                bind:value={manualFullPath}
                aria-label="Forge repository path"
              />
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={busy || forgeStore.isBusy}
                onclick={() => void handleLoadForge()}
                data-testid="forge-load-btn"
              >
                {#if forgeStore.isBusy}
                  <LoaderCircle size={11} class="animate-spin" />
                {/if}
                <span>Load repository</span>
              </button>
            </div>
          </div>

          {#if activeForgeRepo}
            <div class="flex flex-col gap-3" data-testid="forge-context-view">
              <div class="gp-card bg-background/60 overflow-hidden flex flex-col gap-2 p-3">
                <div class="flex items-center justify-between gap-2 flex-wrap">
                  <div class="gp-segmented" role="tablist" aria-label="Forge resources">
                    <button
                      type="button"
                      role="tab"
                      class="gp-seg-btn"
                      aria-selected={activeResourceTab === "pull_requests"}
                      data-active={activeResourceTab === "pull_requests"}
                      onclick={() => void handleSelectResourceTab("pull_requests")}
                      data-testid="forge-tab-pull-requests"
                    >
                      {tabLabel("pull_requests")}
                    </button>
                    <button
                      type="button"
                      role="tab"
                      class="gp-seg-btn"
                      aria-selected={activeResourceTab === "issues"}
                      data-active={activeResourceTab === "issues"}
                      onclick={() => void handleSelectResourceTab("issues")}
                      data-testid="forge-tab-issues"
                    >
                      {tabLabel("issues")}
                    </button>
                    <button
                      type="button"
                      role="tab"
                      class="gp-seg-btn"
                      aria-selected={activeResourceTab === "pipelines"}
                      data-active={activeResourceTab === "pipelines"}
                      onclick={() => void handleSelectResourceTab("pipelines")}
                      data-testid="forge-tab-pipelines"
                    >
                      {tabLabel("pipelines")}
                    </button>
                  </div>
                  <span class="text-micro font-mono text-textMuted truncate">{activeForgeRepo.full_path}</span>
                </div>

                <div
                  class="flex items-center justify-between gap-2 px-2.5 py-1.5 rounded bg-background/40 text-meta text-textMuted"
                  data-testid="forge-section-status"
                >
                  <span>{formatRemoteSectionStatus(activeSection, LIST_PREVIEW_ROWS)}</span>
                  {#if activeSection.pagesLoaded > 0}
                    <span class="gp-chip" data-tone="neutral" data-testid="forge-page-badge">
                      Page {activeSection.pagesLoaded} loaded
                    </span>
                  {/if}
                </div>

                {#if activeSection.error}
                  <div data-testid="forge-section-error">
                    <div class="gp-notice text-meta flex items-center justify-between gap-2" data-tone="danger" role="alert">
                      <span class="min-w-0 flex-1">{activeSection.error}</span>
                      <button
                        type="button"
                        class="gp-btn shrink-0"
                        data-size="sm"
                        disabled={activeSection.loading || activeSection.loadingMore}
                        onclick={() => void handleRetrySection()}
                        data-testid="forge-section-retry-btn"
                      >
                        <RotateCw size={11} />
                        <span>Retry</span>
                      </button>
                    </div>
                  </div>
                {/if}

                {#if activeSection.loading && activeSection.items.length === 0}
                  <div class="px-3 py-6 flex items-center justify-center gap-2 text-meta text-textMuted">
                    <LoaderCircle size={13} class="animate-spin" />
                    <span>Loading {activeResourceTab === "pull_requests" ? prTabTitle.toLowerCase() : activeResourceTab}…</span>
                  </div>
                {:else if activeResourceTab === "pull_requests"}
                  {#if visiblePullRequests.length > 0}
                    <ul class="flex flex-col gap-1.5" data-testid="forge-pr-list">
                      {#each visiblePullRequests as pr (pr.number)}
                        <li
                          class="gp-card px-3 py-2 flex items-center justify-between gap-2 hover:bg-surface/60 transition-colors {selectedPrNumber === pr.number ? 'bg-surface/80' : 'bg-background/40'}"
                        >
                          <button
                            type="button"
                            class="text-left min-w-0 flex-1"
                            aria-pressed={selectedPrNumber === pr.number}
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
                              aria-label={`Open ${prPrefix}${pr.number} in browser`}
                              onclick={() => void openExternal(pr.url)}
                            >
                              <ExternalLink size={12} />
                            </button>
                          {/if}
                        </li>
                      {/each}
                    </ul>
                  {:else if activeSection.loaded && !activeSection.error}
                    <div class="px-3 py-6 text-center text-meta text-textMuted">
                      No open {prTabTitle.toLowerCase()} found.
                    </div>
                  {/if}
                {:else if activeResourceTab === "issues"}
                  {#if visibleIssues.length > 0}
                    <ul class="flex flex-col gap-1.5" data-testid="forge-issue-list">
                      {#each visibleIssues as issue (issue.number)}
                        <li class="gp-card px-3 py-2 flex items-center justify-between gap-2 bg-background/40 hover:bg-surface/60 transition-colors">
                          <div class="min-w-0 flex-1">
                            <div class="text-xs font-medium text-textPrimary truncate">
                              #{issue.number} {issue.title}
                            </div>
                            <div class="text-micro text-textMuted flex flex-wrap items-center gap-1.5 mt-0.5">
                              <span class="font-mono">{issue.state}</span>
                              {#if issue.author}
                                <span>· {issue.author}</span>
                              {/if}
                              {#each issue.labels as label (label)}
                                <span class="gp-chip" data-tone="neutral">{label}</span>
                              {/each}
                            </div>
                          </div>
                          {#if issue.url}
                            <button
                              type="button"
                              class="gp-icon-btn shrink-0"
                              data-size="sm"
                              aria-label={`Open issue #${issue.number} in browser`}
                              onclick={() => void openExternal(issue.url)}
                            >
                              <ExternalLink size={12} />
                            </button>
                          {/if}
                        </li>
                      {/each}
                    </ul>
                  {:else if activeSection.loaded && !activeSection.error}
                    <div class="px-3 py-6 text-center text-meta text-textMuted">
                      No open issues found.
                    </div>
                  {/if}
                {:else if activeResourceTab === "pipelines"}
                  {#if visiblePipelines.length > 0}
                    <ul class="flex flex-col gap-1.5" data-testid="forge-pipeline-list">
                      {#each visiblePipelines as run (run.id)}
                        <li class="gp-card px-3 py-2 flex items-center justify-between gap-2 bg-background/40 hover:bg-surface/60 transition-colors">
                          <div class="min-w-0 flex-1">
                            <div class="text-xs font-medium text-textPrimary truncate">{run.name}</div>
                            <div class="text-micro text-textMuted font-mono flex flex-wrap items-center gap-1.5 mt-0.5">
                              <span>{run.branch || "default"}</span>
                              {#if run.sha}
                                <span>· {run.sha.slice(0, 7)}</span>
                              {/if}
                              <span class="gp-chip" data-tone={pipelineTone(run.status, run.conclusion)}>
                                {run.conclusion || run.status}
                              </span>
                            </div>
                          </div>
                          {#if run.url}
                            <button
                              type="button"
                              class="gp-icon-btn shrink-0"
                              data-size="sm"
                              aria-label={`Open ${run.name} in browser`}
                              onclick={() => void openExternal(run.url)}
                            >
                              <ExternalLink size={12} />
                            </button>
                          {/if}
                        </li>
                      {/each}
                    </ul>
                  {:else if activeSection.loaded && !activeSection.error}
                    <div class="px-3 py-6 text-center text-meta text-textMuted">
                      No pipeline runs found.
                    </div>
                  {/if}
                {/if}

                {#if showPaginationFooter}
                  <div
                    class="flex items-center justify-between gap-2 pt-1 flex-wrap"
                    data-testid="forge-pagination-footer"
                  >
                    <div class="flex items-center">
                      <ListPreviewToggle
                        total={activeSection.items.length}
                        noun="loaded"
                        previewRows={LIST_PREVIEW_ROWS}
                        class="!w-auto"
                        bind:expanded={
                          () => activeSection.expanded,
                          (value) => forgeStore.setExpanded(activeResourceTab, value)
                        }
                      />
                    </div>
                    {#if activeSection.hasMore && activeSection.nextCursor}
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="primary"
                        data-size="sm"
                        disabled={activeSection.loadingMore || activeSection.loading}
                        onclick={() => void handleLoadMore()}
                        data-testid="forge-load-more-btn"
                      >
                        {#if activeSection.loadingMore}
                          <LoaderCircle size={11} class="animate-spin" />
                        {/if}
                        <span>{formatLoadMoreLabel(activeSection, DEFAULT_PAGE_SIZES[activeResourceTab])}</span>
                      </button>
                    {/if}
                  </div>
                {/if}
              </div>

              {#if activeResourceTab === "pull_requests"}
                <form class="gp-card p-3 bg-background/60 flex flex-col gap-2" onsubmit={handlePostNote}>
                  <div class="gp-label">
                    Post review note on {forgePrNoun(activeForgeRepo.kind)} {selectedPrNumber !== null ? `${prPrefix}${selectedPrNumber}` : "(select one above)"}
                  </div>
                  <textarea
                    class="gp-field-multi min-h-20"
                    placeholder="Write a review comment or approval note…"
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
              {/if}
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
