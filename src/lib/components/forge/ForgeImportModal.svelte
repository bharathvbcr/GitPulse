<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { SvelteSet } from "svelte/reactivity";
  import {
    Check,
    CircleDot,
    ExternalLink,
    GitPullRequest,
    Import,
    ListPlus,
    LoaderCircle,
    MessageSquarePlus,
    Play,
    RefreshCw,
    X,
  } from "@lucide/svelte";
  import {
    discoverForgeRemote,
    forgeKindLabel,
    forgePipelineBadgeTone,
    forgePrNoun,
    formatForgePrNumber,
    importJiraIssues,
    importLinearIssues,
    importTasksToWorkbench,
    loadForgeContext,
    postForgeNote,
    type ForgeKind,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
    type ForgeSectionTab,
    type WorkbenchImportedTask,
  } from "../../forge/client";
  import type { GitHubContext } from "../../github/types";
  import { relativeAge } from "../../github/remoteFilter";
  import type { IssueInfo } from "../../ops/model";
  import { newID, putTask, taskWrite, type Task } from "../../workbench/client";
  import { createTaskFromIssue, issueToTaskDraft } from "../../workbench/issueTask";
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
    initialForgeTab = "requests",
    repositoryId = null,
    onClose,
    onImported,
  }: {
    isOpen?: boolean;
    initialTab?: "forge" | "trackers";
    initialForgeTab?: ForgeSectionTab;
    repositoryId?: string | null;
    onClose?: () => void;
    onImported?: (tasks: Task[]) => void;
  } = $props();

  let tabOverride = $state<"forge" | "trackers" | null>(null);
  const activeTab = $derived(tabOverride ?? initialTab);
  let forgeTabOverride = $state<ForgeSectionTab | null>(null);
  const activeForgeTab = $derived<ForgeSectionTab>(forgeTabOverride ?? initialForgeTab);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Forge state
  let discovered = $state<ForgeRepoRef | null>(null);
  let discoveredForPath: string | null = null;
  let manualKind = $state<ForgeKind>("git_lab");
  let loadedForgeKind = $state<ForgeKind | null>(null);
  let manualHost = $state("gitlab.com");
  let manualFullPath = $state("");
  let forgeContext = $state<GitHubContext | null>(null);
  let forgeLoadedAt = $state(Date.now());
  let selectedPrNumber = $state<number | null>(null);
  let noteBody = $state("");
  let lastReceipt = $state<ForgeNoteReceipt | null>(null);
  let creatingIssueNumber = $state<number | null>(null);
  const createdIssueNumbers = new SvelteSet<number>();

  const activeForgeKind = $derived<ForgeKind>(loadedForgeKind ?? manualKind);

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
      forgeTabOverride = null;
      if ($currentRepoPath && discoveredForPath !== $currentRepoPath) {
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
      discoveredForPath = repo;
      discovered = found;
      createdIssueNumbers.clear();
      if (found) {
        manualKind = found.kind;
        manualHost = found.host;
        manualFullPath = found.full_path;
        if (found.kind !== "git_hub") {
          forgeContext = await loadForgeContext(found);
          loadedForgeKind = found.kind;
          forgeLoadedAt = Date.now();
          selectedPrNumber = forgeContext.pull_requests[0]?.number ?? null;
        } else {
          forgeContext = null;
          loadedForgeKind = null;
          selectedPrNumber = null;
        }
      } else {
        forgeContext = null;
        loadedForgeKind = null;
        selectedPrNumber = null;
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
      forgeContext = await loadForgeContext(ref);
      loadedForgeKind = ref.kind;
      forgeLoadedAt = Date.now();
      selectedPrNumber = forgeContext.pull_requests[0]?.number ?? null;
      notice = `Loaded ${forgeContext.pull_requests.length} ${forgePrNoun(ref.kind)}(s), ${forgeContext.issues.length} issue(s), and ${forgeContext.workflow_runs.length} pipeline(s) from ${forgeKindLabel(ref.kind)}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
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
      notice = `Posted note #${receipt.id} on ${forgePrNoun(ref.kind)} ${formatForgePrNumber(ref.kind, selectedPrNumber)}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleCreateIssueTask(issue: IssueInfo) {
    if (creatingIssueNumber !== null) return;
    const repoPath = $currentRepoPath;
    if (!repoPath && !repositoryId) {
      error = "Open a repository or choose a repository board before creating a task.";
      return;
    }
    creatingIssueNumber = issue.number;
    error = null;
    notice = null;
    try {
      const saved = repoPath
        ? await createTaskFromIssue(issue, repoPath)
        : await putTask(taskWrite(newID(), 0, issueToTaskDraft(issue, repositoryId!)));
      createdIssueNumbers.add(issue.number);
      onImported?.([saved]);
      notice = `Created task [#${issue.number}] on the Task Board.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      creatingIssueNumber = null;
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
              <div class="flex items-center justify-between gap-2 flex-wrap">
                <div class="text-meta text-textMuted font-mono truncate">
                  {forgeContext.owner}/{forgeContext.repo} · {forgeKindLabel(activeForgeKind)}
                </div>
                <div class="gp-segmented" role="tablist" aria-label="Forge workspace sections">
                  <button
                    type="button"
                    role="tab"
                    class="gp-seg-btn"
                    aria-selected={activeForgeTab === "requests"}
                    data-active={activeForgeTab === "requests"}
                    onclick={() => (forgeTabOverride = "requests")}
                    data-testid="forge-tab-requests"
                  >
                    Requests
                    <span class="ml-1 font-mono text-micro opacity-70">{forgeContext.pull_requests.length}</span>
                  </button>
                  <button
                    type="button"
                    role="tab"
                    class="gp-seg-btn"
                    aria-selected={activeForgeTab === "issues"}
                    data-active={activeForgeTab === "issues"}
                    onclick={() => (forgeTabOverride = "issues")}
                    data-testid="forge-tab-issues"
                  >
                    Issues
                    <span class="ml-1 font-mono text-micro opacity-70">{forgeContext.issues.length}</span>
                  </button>
                  <button
                    type="button"
                    role="tab"
                    class="gp-seg-btn"
                    aria-selected={activeForgeTab === "pipelines"}
                    data-active={activeForgeTab === "pipelines"}
                    onclick={() => (forgeTabOverride = "pipelines")}
                    data-testid="forge-tab-pipelines"
                  >
                    Pipelines
                    <span class="ml-1 font-mono text-micro opacity-70">{forgeContext.workflow_runs.length}</span>
                  </button>
                </div>
              </div>

              {#if (forgeContext.warnings?.length ?? 0) > 0}
                <div class="gp-notice text-meta flex-col! gap-1!" data-tone="warn" role="status">
                  {#each forgeContext.warnings ?? [] as warning}
                    <div>{warning}</div>
                  {/each}
                </div>
              {/if}

              {#if activeForgeTab === "requests"}
                <div class="flex flex-col gap-3" role="tabpanel" data-testid="forge-panel-requests">
                  {#if forgeContext.prs_error && forgeContext.pull_requests.length === 0}
                    <div class="gp-notice text-meta" data-tone="unknown" role="status">
                      {forgePrNoun(activeForgeKind)} listing unavailable: {forgeContext.prs_error}
                    </div>
                  {:else if forgeContext.pull_requests.length === 0}
                    <div class="gp-card p-3 bg-background/40 text-meta text-textMuted">
                      No open {forgePrNoun(activeForgeKind).toLowerCase()}s found.
                    </div>
                  {:else}
                    <ul class="flex flex-col gap-1.5">
                      {#each forgeContext.pull_requests as pr (pr.number)}
                        {@const prRef = formatForgePrNumber(activeForgeKind, pr.number)}
                        <li
                          class="gp-card p-2.5 flex items-start justify-between gap-2 bg-background/40 transition-colors {selectedPrNumber === pr.number ? 'border-accent/65' : ''}"
                        >
                          <button
                            type="button"
                            class="text-left min-w-0 flex-1"
                            onclick={() => (selectedPrNumber = pr.number)}
                          >
                            <div class="flex items-center gap-1.5 flex-wrap">
                              <span class="text-xs font-medium text-textPrimary truncate">
                                {prRef} {pr.title}
                              </span>
                              {#if pr.is_draft}
                                <span class="gp-chip" data-tone="neutral">draft</span>
                              {/if}
                              {#if pr.state}
                                <span class="gp-chip" data-tone="neutral">{pr.state}</span>
                              {/if}
                              <span class="gp-chip" data-tone={forgePipelineBadgeTone(pr.ci_status)}>
                                CI: {pr.ci_status || "unknown"}
                              </span>
                            </div>
                            <div class="mt-1 text-micro text-textMuted font-mono truncate">
                              {pr.head_ref} → {pr.base_ref}
                              {#if pr.head_owner}
                                · {pr.head_owner}
                              {/if}
                              {#if relativeAge(pr.updated_at || pr.created_at, forgeLoadedAt)}
                                · {relativeAge(pr.updated_at || pr.created_at, forgeLoadedAt)}
                              {/if}
                            </div>
                          </button>
                          {#if pr.url}
                            <button
                              type="button"
                              class="gp-icon-btn shrink-0"
                              data-size="sm"
                              aria-label={`Open ${forgePrNoun(activeForgeKind)} ${prRef} in browser`}
                              onclick={() => void openExternal(pr.url)}
                            >
                              <ExternalLink size={12} />
                            </button>
                          {/if}
                        </li>
                      {/each}
                    </ul>
                  {/if}

                  <form class="gp-card p-3 bg-background/60 flex flex-col gap-2" onsubmit={handlePostNote}>
                    <div class="gp-label">
                      Post review note on {forgePrNoun(activeForgeKind)} {selectedPrNumber !== null ? formatForgePrNumber(activeForgeKind, selectedPrNumber) : "(select one above)"}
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
                </div>
              {:else if activeForgeTab === "issues"}
                <div class="flex flex-col gap-2" role="tabpanel" data-testid="forge-panel-issues">
                  {#if forgeContext.issues_error && forgeContext.issues.length === 0}
                    <div class="gp-notice text-meta" data-tone="unknown" role="status">
                      Issue listing unavailable: {forgeContext.issues_error}
                    </div>
                  {:else if forgeContext.issues.length === 0}
                    <div class="gp-card p-3 bg-background/40 text-meta text-textMuted">
                      No open issues found.
                    </div>
                  {:else}
                    <ul class="flex flex-col gap-1.5">
                      {#each forgeContext.issues as issue (issue.number)}
                        {@const created = createdIssueNumbers.has(issue.number)}
                        <li class="gp-card p-2.5 flex items-start justify-between gap-2 bg-background/40">
                          <div class="min-w-0 flex-1">
                            <div class="flex items-center gap-1.5 text-xs font-medium text-textPrimary flex-wrap">
                              <CircleDot size={12} class="text-accent shrink-0" />
                              <span class="truncate">#{issue.number} {issue.title}</span>
                            </div>
                            <div class="mt-1 text-micro text-textMuted font-mono flex flex-wrap items-center gap-1.5">
                              <span>{issue.author || "unknown author"}</span>
                              {#if relativeAge(issue.updated_at, forgeLoadedAt)}
                                <span>· updated {relativeAge(issue.updated_at, forgeLoadedAt)}</span>
                              {/if}
                              {#each issue.labels as label}
                                <span class="gp-chip" data-tone="neutral">{label}</span>
                              {/each}
                            </div>
                          </div>
                          <div class="flex items-center gap-1.5 shrink-0">
                            {#if created}
                              <span class="gp-chip" data-tone="ok">
                                <Check size={11} />
                                <span>Added</span>
                              </span>
                            {:else}
                              <button
                                type="button"
                                class="gp-btn"
                                data-size="sm"
                                disabled={creatingIssueNumber !== null || (!$currentRepoPath && !repositoryId)}
                                onclick={() => void handleCreateIssueTask(issue)}
                                data-testid={`forge-issue-add-task-${issue.number}`}
                              >
                                {#if creatingIssueNumber === issue.number}
                                  <LoaderCircle size={11} class="animate-spin text-accent" />
                                  <span>Adding…</span>
                                {:else}
                                  <ListPlus size={11} class="text-accent" />
                                  <span>Add to tasks</span>
                                {/if}
                              </button>
                            {/if}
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
                          </div>
                        </li>
                      {/each}
                    </ul>
                  {/if}
                </div>
              {:else}
                <div class="flex flex-col gap-2" role="tabpanel" data-testid="forge-panel-pipelines">
                  <div class="flex items-center justify-between gap-2">
                    <span class="gp-label">Recent pipelines</span>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busy}
                      onclick={() => void handleLoadForge()}
                      data-testid="forge-pipelines-refresh-btn"
                    >
                      <RefreshCw size={11} class={busy ? "animate-spin" : ""} />
                      <span>Refresh</span>
                    </button>
                  </div>
                  {#if forgeContext.runs_error && forgeContext.workflow_runs.length === 0}
                    <div class="gp-notice text-meta" data-tone="unknown" role="status">
                      Pipeline listing unavailable: {forgeContext.runs_error}
                    </div>
                  {:else if forgeContext.workflow_runs.length === 0}
                    <div class="gp-card p-3 bg-background/40 text-meta text-textMuted">
                      No recent pipelines found.
                    </div>
                  {:else}
                    <ul class="flex flex-col gap-1.5">
                      {#each forgeContext.workflow_runs as run (run.id)}
                        {@const statusText = run.conclusion || run.status || "unknown"}
                        <li class="gp-card p-2.5 flex items-start justify-between gap-2 bg-background/40">
                          <div class="min-w-0 flex-1">
                            <div class="flex items-center gap-1.5 text-xs font-medium text-textPrimary flex-wrap">
                              <Play size={12} class="text-accent shrink-0" />
                              <span class="truncate">{run.name || run.title || `Pipeline #${run.id}`}</span>
                              <span
                                class="gp-chip"
                                data-tone={forgePipelineBadgeTone(run.status, run.conclusion, run.outcome)}
                              >
                                {statusText}
                              </span>
                            </div>
                            <div class="mt-1 text-micro text-textMuted font-mono truncate">
                              {#if run.head_branch}
                                {run.head_branch}
                              {:else}
                                unknown branch
                              {/if}
                              {#if relativeAge(run.created_at || run.updated_at, forgeLoadedAt)}
                                · {relativeAge(run.created_at || run.updated_at, forgeLoadedAt)}
                              {/if}
                            </div>
                          </div>
                          {#if run.url}
                            <button
                              type="button"
                              class="gp-icon-btn shrink-0"
                              data-size="sm"
                              aria-label={`Open pipeline ${run.name || run.title || run.id} in browser`}
                              onclick={() => void openExternal(run.url)}
                            >
                              <ExternalLink size={12} />
                            </button>
                          {/if}
                        </li>
                      {/each}
                    </ul>
                  {/if}
                </div>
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
