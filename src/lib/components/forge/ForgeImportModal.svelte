<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { untrack } from "svelte";
  import { fade, scale } from "svelte/transition";
  import Check from "@lucide/svelte/icons/check";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import GitPullRequest from "@lucide/svelte/icons/git-pull-request";
  import Import from "@lucide/svelte/icons/import";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import MessageSquarePlus from "@lucide/svelte/icons/message-square-plus";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import X from "@lucide/svelte/icons/x";
  import {
    discoverForgeRemote,
    forgeCount,
    forgeKindLabel,
    forgePrNoun,
    importJiraIssues,
    importLinearIssues,
    importTasksToWorkbench,
    loadForgeContext,
    postForgeNote,
    trackerImportSummary,
    type ForgeKind,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
    type WorkbenchImportedTask,
  } from "../../forge/client";
  import type { GitHubContext } from "../../github/types";
  import {
    getTask,
    newID,
    putTask,
    type Repository,
    type Task,
  } from "../../workbench/client";
  import { readRegisteredRepositories } from "../../agents/tasks";
  import { toastStore } from "../../stores/toastStore";
  import { isCaseInsensitiveFs } from "../../repos/paths";
  import { currentRepoPath } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { guardedDismiss, modalDismiss } from "../modalGuard";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import { openExternal } from "../../desktop/openExternal";
  import Checkbox from "../Checkbox.svelte";
  import {
    createRequestGuard,
    importDisabledHint,
    resolveEffectiveBoardId,
  } from "./forgeImportHelpers";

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

  // Target Task Board picker state
  let boards = $state<Repository[]>([]);
  let boardsLoading = $state(false);
  let boardsLoaded = $state(false);
  let boardsError = $state<string | null>(null);
  let selectedBoardId = $state<string | null>(null);

  const pathOptions = { caseInsensitive: isCaseInsensitiveFs() };
  const effectiveRepositoryId = $derived(
    resolveEffectiveBoardId(
      selectedBoardId,
      boards,
      boardsLoaded,
      repositoryId,
      $currentRepoPath,
      pathOptions,
    ),
  );
  const disabledImportHint = $derived(
    importDisabledHint(effectiveRepositoryId, boards.length, boardsLoading, boardsError),
  );

  // Monotonic request guards: cleaned up on unmount so late settlements never mutate state.
  const requestGuard = createRequestGuard();
  const boardsGuard = createRequestGuard();

  $effect(() => {
    return () => {
      requestGuard.dispose();
      boardsGuard.dispose();
    };
  });

  async function loadBoards() {
    if (boardsLoading || boardsGuard.disposed) return;
    const token = boardsGuard.nextToken();
    if (token === null) return;
    boardsLoading = true;
    boardsError = null;
    try {
      const read = await readRegisteredRepositories();
      if (!boardsGuard.isCurrent(token)) return;
      boards = read.repositories;
      // Only a whole list can say that the caller's board is not on it.
      boardsLoaded = read.complete;
    } catch (err) {
      if (!boardsGuard.isCurrent(token)) return;
      boardsError = formatError(err);
    } finally {
      if (boardsGuard.isCurrent(token)) {
        boardsLoading = false;
      }
    }
  }

  $effect(() => {
    if (!isOpen) return;
    const repoPath = $currentRepoPath;
    untrack(() => {
      tabOverride = null;
      void loadBoards();
      if (repoPath && !discovered) {
        void handleDiscover();
      }
    });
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
    if (busy) return;
    const repo = $currentRepoPath;
    if (!repo) return;
    const token = requestGuard.nextToken();
    if (token === null) return;
    busy = true;
    error = null;
    try {
      const found = await discoverForgeRemote(repo);
      if (!requestGuard.isCurrent(token)) return;
      discovered = found;
      if (found) {
        manualKind = found.kind;
        manualHost = found.host;
        manualFullPath = found.full_path;
        if (found.kind !== "git_hub") {
          const context = await loadForgeContext(found);
          if (!requestGuard.isCurrent(token)) return;
          forgeContext = context;
          selectedPrNumber = context.pull_requests[0]?.number ?? null;
        }
      }
    } catch (err) {
      if (!requestGuard.isCurrent(token)) return;
      error = formatError(err);
    } finally {
      if (requestGuard.isCurrent(token)) {
        busy = false;
      }
    }
  }

  async function handleLoadForge() {
    if (busy) return;
    const ref = currentForgeRef();
    if (!ref) {
      error = "Enter a GitLab or Bitbucket repository path (e.g. group/repo).";
      return;
    }
    const token = requestGuard.nextToken();
    if (token === null) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const context = await loadForgeContext(ref);
      if (!requestGuard.isCurrent(token)) return;
      forgeContext = context;
      selectedPrNumber = context.pull_requests[0]?.number ?? null;
      notice = `Loaded ${forgeCount(context.pull_requests.length, context.prs_truncated)} ${forgePrNoun(ref.kind)}(s) and ${forgeCount(context.workflow_runs.length, context.runs_truncated)} pipeline(s) from ${forgeKindLabel(ref.kind)}.`;
    } catch (err) {
      if (!requestGuard.isCurrent(token)) return;
      error = formatError(err);
    } finally {
      if (requestGuard.isCurrent(token)) {
        busy = false;
      }
    }
  }

  async function handlePostNote(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    const ref = currentForgeRef();
    const targetPr = selectedPrNumber;
    if (!ref || targetPr === null || !noteBody.trim()) return;
    const repoPath = $currentRepoPath;
    if (!repoPath) {
      error = "Open a repository before posting a note. Its policy decides whether the note may be sent.";
      return;
    }
    const token = requestGuard.nextToken();
    if (token === null) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const receipt = await postForgeNote(repoPath, ref, targetPr, noteBody.trim());
      const posted = `Posted note #${receipt.id} on ${forgePrNoun(ref.kind)} !${targetPr}.`;
      // A write still says how it ended when the dialog has gone.
      if (!requestGuard.isCurrent(token)) {
        toastStore.success(posted);
        return;
      }
      lastReceipt = receipt;
      noteBody = "";
      notice = posted;
    } catch (err) {
      if (!requestGuard.isCurrent(token)) {
        toastStore.error(formatError(err));
        return;
      }
      error = formatError(err);
    } finally {
      if (requestGuard.isCurrent(token)) {
        busy = false;
      }
    }
  }

  async function handleFetchTrackerIssues() {
    if (busy) return;
    const token = requestGuard.nextToken();
    if (token === null) return;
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
      if (!requestGuard.isCurrent(token)) return;
      fetchedTasks = items;
      selectedIds = new Set(items.map((item) => item.id));
      notice = `Fetched ${items.length} issue(s) from ${trackerKind === "linear" ? "Linear" : "Jira"}.`;
    } catch (err) {
      if (!requestGuard.isCurrent(token)) return;
      error = formatError(err);
    } finally {
      if (requestGuard.isCurrent(token)) {
        busy = false;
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
    if (busy) return;
    const targetRepositoryId = effectiveRepositoryId;
    if (!targetRepositoryId) {
      error = "Choose a repository board before importing tracker issues.";
      return;
    }
    const chosen = fetchedTasks.filter((t) => selectedIds.has(t.id));
    if (chosen.length === 0) return;
    const token = requestGuard.nextToken();
    if (token === null) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const result = await importTasksToWorkbench(chosen, targetRepositoryId, putTask, newID, getTask);
      if (result.imported.length > 0) {
        onImported?.(result.imported);
      }
      if (!requestGuard.isCurrent(token)) {
        if (result.failed.length > 0) toastStore.error(trackerImportSummary(result));
        else toastStore.success(trackerImportSummary(result));
        return;
      }
      if (result.failed.length > 0) error = trackerImportSummary(result);
      else notice = trackerImportSummary(result);
    } catch (err) {
      if (!requestGuard.isCurrent(token)) {
        toastStore.error(formatError(err));
        return;
      }
      error = formatError(err);
    } finally {
      if (requestGuard.isCurrent(token)) {
        busy = false;
      }
    }
  }

  const dismiss = modalDismiss(() => guardedDismiss(busy, onClose));
</script>

{#if isOpen}
  <div
    role="presentation"
    onpointerdown={dismiss.onpointerdown}
    onclick={dismiss.onclick}
    onkeydown={dismiss.onkeydown}
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      tabindex="-1"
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
                {forgeContext.owner}/{forgeContext.repo} · {forgeCount(forgeContext.pull_requests.length, forgeContext.prs_truncated)} open · {forgeCount(forgeContext.issues.length, forgeContext.issues_truncated)} issue(s) · {forgeCount(forgeContext.workflow_runs.length, forgeContext.runs_truncated)} pipeline(s)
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

            <div class="flex items-center justify-between gap-2 flex-wrap">
              <label class="text-micro text-textMuted flex items-center gap-1.5 min-w-0 flex-1">
                <span class="shrink-0">Target Task Board</span>
                <select
                  class="gp-select min-w-0 flex-1 max-w-xs"
                  aria-label="Target Task Board"
                  data-testid="tracker-board-select"
                  value={effectiveRepositoryId ?? ""}
                  disabled={boardsLoading || (boardsLoaded && boards.length === 0 && !effectiveRepositoryId)}
                  onchange={(e) => {
                    const val = (e.currentTarget as HTMLSelectElement).value;
                    selectedBoardId = val || null;
                  }}
                >
                  {#if effectiveRepositoryId && !boards.some((board) => board.id === effectiveRepositoryId)}
                    <option value={effectiveRepositoryId}>{effectiveRepositoryId}</option>
                  {:else if boards.length === 0}
                    <option value="">{boardsLoading ? "Loading Task Boards…" : boardsError ? "Task Boards not loaded" : "No registered Task Boards"}</option>
                  {/if}
                  {#each boards as board (board.id)}
                    <option value={board.id}>{board.name}</option>
                  {/each}
                </select>
              </label>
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
              <div class="flex items-center justify-between gap-2 flex-wrap">
                <span class="text-meta text-textMuted">{selectedIds.size} of {fetchedTasks.length} selected</span>
                <div class="flex items-center gap-2 flex-wrap justify-end">
                  {#if disabledImportHint}
                    <span class="text-micro text-textMuted" data-testid="tracker-import-disabled-hint">
                      {disabledImportHint}
                    </span>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={busy || selectedIds.size === 0 || !effectiveRepositoryId}
                    onclick={() => void handleImportSelected()}
                    data-testid="tracker-import-selected-btn"
                  >
                    <Check size={11} />
                    <span>Import selected onto Task Board</span>
                  </button>
                </div>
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
