<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Check, ExternalLink, GitPullRequest, Import, KeyRound, LoaderCircle, MessageSquarePlus, RefreshCw, X } from "@lucide/svelte";
  import {
    buildSyncTaskPreviews,
    discoverForgeRemote,
    forgeKindLabel,
    forgePrNoun,
    getTaskSourceStatus,
    importNormalizedTasksToWorkbench,
    loadForgeContext,
    loadTaskSourceConfig,
    postForgeNote,
    saveTaskSourceConfig,
    saveTaskSourceToken,
    syncTaskSource,
    type ExternalSourcesConfigFile,
    type ForgeKind,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
    type InboundTrackerProvider,
    type SyncedTaskPreview,
    type TaskSourceStatus,
  } from "../../forge/client";
  import type { GitHubContext } from "../../github/types";
  import { getTask, listTasks, newID, putTask, type Task, type TaskCard } from "../../workbench/client";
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
  let selectedPrNumber = $state<number | null>(null);
  let noteBody = $state("");
  let lastReceipt = $state<ForgeNoteReceipt | null>(null);

  // Unified four-provider inbound tracker state (persisted via external-sources.json)
  let trackerKind = $state<InboundTrackerProvider>("linear");
  let savedConfig = $state<ExternalSourcesConfigFile>({});
  let providerStatuses = $state<Record<string, TaskSourceStatus>>({});
  let configLoaded = $state(false);

  // GitHub settings
  let githubState = $state<"open" | "closed" | "all">("open");
  let githubLabels = $state("");
  let githubAssignee = $state("");

  // Jira settings (no hardcoded acme.atlassian.net default)
  let jiraBaseUrl = $state("");
  let jiraProjectKey = $state("");
  let jiraEmail = $state("");
  let jiraTokenInput = $state("");

  // Linear settings
  let linearTeamKey = $state("");
  let linearTokenInput = $state("");

  // Trello settings
  let trelloBoardId = $state("");
  let trelloListFilter = $state("");
  let trelloTokenInput = $state("");

  let fetchLimit = $state(25);
  let syncedPreviews = $state<SyncedTaskPreview[]>([]);
  let existingBoardTasks = $state<TaskCard[]>([]);
  let selectedIds = $state<Set<string>>(new Set());

  const activeProviderStatus = $derived(providerStatuses[trackerKind] ?? null);
  const activeCursor = $derived(activeProviderStatus?.cursor ?? savedConfig.cursors?.[trackerKind] ?? null);

  function providerLabel(kind: InboundTrackerProvider): string {
    switch (kind) {
      case "github":
        return "GitHub";
      case "jira":
        return "Jira";
      case "linear":
        return "Linear";
      case "trello":
        return "Trello";
    }
  }

  $effect(() => {
    if (isOpen) {
      tabOverride = null;
      if ($currentRepoPath && !discovered) {
        void handleDiscover();
      }
      if (!configLoaded) {
        void loadPersistedTrackerState();
      }
    }
  });

  async function loadPersistedTrackerState() {
    try {
      const [cfg, statuses] = await Promise.all([
        loadTaskSourceConfig(),
        getTaskSourceStatus(),
      ]);
      savedConfig = cfg;
      if (cfg.github) {
        const st = cfg.github.state?.toLowerCase();
        githubState = st === "closed" || st === "all" ? st : "open";
        githubLabels = cfg.github.labels.join(", ");
        githubAssignee = cfg.github.assignee ?? "";
      }
      if (cfg.jira) {
        jiraBaseUrl = cfg.jira.base_url;
        jiraProjectKey = cfg.jira.project_key;
        jiraEmail = cfg.jira.email ?? "";
      }
      if (cfg.linear) {
        linearTeamKey = cfg.linear.team_key ?? "";
      }
      if (cfg.trello) {
        trelloBoardId = cfg.trello.board_id;
        trelloListFilter = cfg.trello.list_filter ?? "";
      }
      const statusMap: Record<string, TaskSourceStatus> = {};
      for (const s of statuses) {
        statusMap[s.source_kind] = s;
      }
      providerStatuses = statusMap;
      configLoaded = true;
    } catch {
      // Non-fatal in browser/test previews outside Tauri host.
    }
  }

  async function refreshStatuses() {
    try {
      const statuses = await getTaskSourceStatus();
      const statusMap: Record<string, TaskSourceStatus> = {};
      for (const s of statuses) {
        statusMap[s.source_kind] = s;
      }
      providerStatuses = statusMap;
    } catch {
      // Ignore outside Tauri host.
    }
  }

  async function loadExistingBoardTasks(): Promise<TaskCard[]> {
    if (!repositoryId) return [];
    try {
      const page = await listTasks({ kind: "repository", id: repositoryId });
      existingBoardTasks = page.items;
      return page.items;
    } catch {
      return [];
    }
  }

  function buildUpdatedConfigForActiveProvider(): ExternalSourcesConfigFile {
    const nowSecs = Math.floor(Date.now() / 1000);
    const next: ExternalSourcesConfigFile = {
      ...savedConfig,
    };
    if (trackerKind === "github") {
      const parsedLabels = githubLabels
        .split(",")
        .map((l) => l.trim())
        .filter(Boolean);
      next.github = {
        state: githubState,
        labels: parsedLabels,
        assignee: githubAssignee.trim() || null,
        enabled: true,
        configured: true,
        consent_at: savedConfig.github?.consent_at ?? nowSecs,
      };
    } else if (trackerKind === "jira") {
      const cleanUrl = jiraBaseUrl.trim();
      const cleanProject = jiraProjectKey.trim();
      next.jira = {
        base_url: cleanUrl,
        project_key: cleanProject,
        email: jiraEmail.trim() || null,
        account_id: savedConfig.jira?.account_id || cleanProject.toLowerCase() || "jira-default",
        enabled: true,
        configured: true,
        consent_at: savedConfig.jira?.consent_at ?? nowSecs,
      };
    } else if (trackerKind === "linear") {
      const cleanTeam = linearTeamKey.trim();
      next.linear = {
        team_key: cleanTeam || null,
        account_id: savedConfig.linear?.account_id || cleanTeam.toLowerCase() || "linear-default",
        enabled: true,
        configured: true,
        consent_at: savedConfig.linear?.consent_at ?? nowSecs,
      };
    } else if (trackerKind === "trello") {
      const cleanBoard = trelloBoardId.trim();
      next.trello = {
        api_base_url: savedConfig.trello?.api_base_url ?? null,
        board_id: cleanBoard,
        list_filter: trelloListFilter.trim() || null,
        account_id: savedConfig.trello?.account_id || cleanBoard || "trello-default",
        enabled: true,
        configured: true,
        consent_at: savedConfig.trello?.consent_at ?? nowSecs,
      };
    }
    return next;
  }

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
          forgeContext = await loadForgeContext(found);
          selectedPrNumber = forgeContext.pull_requests[0]?.number ?? null;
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
      forgeContext = await loadForgeContext(ref);
      selectedPrNumber = forgeContext.pull_requests[0]?.number ?? null;
      notice = `Loaded ${forgeContext.pull_requests.length} ${forgePrNoun(ref.kind)}(s) and ${forgeContext.workflow_runs.length} pipeline(s) from ${forgeKindLabel(ref.kind)}.`;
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
      notice = `Posted note #${receipt.id} on ${forgePrNoun(ref.kind)} !${selectedPrNumber}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function persistSettingsAndOptionalToken(): Promise<void> {
    const nextConfig = buildUpdatedConfigForActiveProvider();
    savedConfig = await saveTaskSourceConfig(nextConfig);

    if (trackerKind === "jira" && jiraTokenInput.trim()) {
      await saveTaskSourceToken("jira", jiraBaseUrl.trim(), jiraTokenInput.trim());
      jiraTokenInput = "";
    } else if (trackerKind === "linear" && linearTokenInput.trim()) {
      await saveTaskSourceToken("linear", "linear", linearTokenInput.trim());
      linearTokenInput = "";
    } else if (trackerKind === "trello" && trelloTokenInput.trim()) {
      await saveTaskSourceToken("trello", "trello", trelloTokenInput.trim());
      trelloTokenInput = "";
    }
  }

  async function handleSyncProvider(incremental: boolean) {
    busy = true;
    error = null;
    notice = null;
    try {
      await persistSettingsAndOptionalToken();
      const filter =
        trackerKind === "github"
          ? {
              state: githubState,
              labels: githubLabels
                .split(",")
                .map((l) => l.trim())
                .filter(Boolean),
              assignee: githubAssignee.trim() || null,
              limit: fetchLimit,
            }
          : { limit: fetchLimit };

      const report = await syncTaskSource({
        sourceKind: trackerKind,
        repoPath: $currentRepoPath,
        filter,
        incremental,
      });

      const boardTasks = await loadExistingBoardTasks();
      const previews = await buildSyncTaskPreviews(
        report.tasks,
        boardTasks,
        repositoryId ? getTask : undefined,
      );
      syncedPreviews = previews;
      selectedIds = new Set(previews.map((p) => p.targetId));
      await refreshStatuses();

      const newCount = previews.filter((p) => p.action === "new").length;
      const updateCount = previews.length - newCount;
      const modeLabel = incremental ? "incremental sync" : "sync";
      notice = `Completed ${providerLabel(trackerKind)} ${modeLabel}: ${previews.length} issue(s) (${newCount} new, ${updateCount} update).`;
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
    const chosen = syncedPreviews
      .filter((p) => selectedIds.has(p.targetId))
      .map((p) => p.task);
    if (chosen.length === 0) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const { imported, created, updated, failed } = await importNormalizedTasksToWorkbench(
        chosen,
        repositoryId,
        putTask,
        newID,
        { existingTasks: existingBoardTasks, getTaskFn: getTask },
      );
      if (imported.length > 0) {
        onImported?.(imported);
        const refreshed = await loadExistingBoardTasks();
        syncedPreviews = await buildSyncTaskPreviews(
          syncedPreviews.map((p) => p.task),
          refreshed,
          getTask,
        );
      }
      if (failed.length > 0) {
        error = `Synced ${imported.length} issue(s); ${failed.length} failed (${failed[0]?.error}).`;
      } else {
        notice = `Synced ${imported.length} issue(s) onto the Task Board (${created} new, ${updated} updated).`;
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
              Issue Trackers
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
                {forgeContext.owner}/{forgeContext.repo} · {forgeContext.pull_requests.length} open · {forgeContext.issues.length} issue(s) · {forgeContext.workflow_runs.length} pipeline(s)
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
          <div class="gp-card p-3 bg-background/60 flex flex-col gap-2.5">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="gp-segmented" role="group" aria-label="Issue tracker">
                <button
                  type="button"
                  class="gp-seg-btn"
                  aria-pressed={trackerKind === "github"}
                  data-active={trackerKind === "github"}
                  onclick={() => (trackerKind = "github")}
                  data-testid="tracker-provider-github"
                >
                  GitHub
                </button>
                <button
                  type="button"
                  class="gp-seg-btn"
                  aria-pressed={trackerKind === "jira"}
                  data-active={trackerKind === "jira"}
                  onclick={() => (trackerKind = "jira")}
                  data-testid="tracker-provider-jira"
                >
                  Jira
                </button>
                <button
                  type="button"
                  class="gp-seg-btn"
                  aria-pressed={trackerKind === "linear"}
                  data-active={trackerKind === "linear"}
                  onclick={() => (trackerKind = "linear")}
                  data-testid="tracker-provider-linear"
                >
                  Linear
                </button>
                <button
                  type="button"
                  class="gp-seg-btn"
                  aria-pressed={trackerKind === "trello"}
                  data-active={trackerKind === "trello"}
                  onclick={() => (trackerKind = "trello")}
                  data-testid="tracker-provider-trello"
                >
                  Trello
                </button>
              </div>
              <label class="text-micro text-textMuted flex items-center gap-1.5">
                <span>Limit</span>
                <input type="number" min="1" max="50" class="gp-field w-16" bind:value={fetchLimit} />
              </label>
            </div>

            {#if activeProviderStatus || activeCursor}
              <div class="flex items-center justify-between gap-2 flex-wrap text-micro text-textMuted">
                <div class="flex items-center gap-1.5 flex-wrap">
                  {#if activeProviderStatus}
                    <span
                      class="gp-chip"
                      data-tone={activeProviderStatus.has_credentials ? "ok" : "warn"}
                    >
                      <KeyRound size={10} />
                      <span>
                        {#if trackerKind === "github"}
                          {activeProviderStatus.has_credentials ? "gh CLI ready" : "gh CLI setup needed"}
                        {:else}
                          {activeProviderStatus.has_credentials ? "Token stored" : "Token needed"}
                        {/if}
                      </span>
                    </span>
                  {/if}
                  {#if activeCursor}
                    <span class="font-mono" data-testid="tracker-cursor-label">
                      Cursor: {activeCursor.cursor}
                    </span>
                  {/if}
                </div>
              </div>
            {/if}

            {#if trackerKind === "github"}
              <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
                <select class="gp-select" bind:value={githubState} aria-label="GitHub issue state" data-testid="github-state-select">
                  <option value="open">Open issues</option>
                  <option value="closed">Closed issues</option>
                  <option value="all">All issues</option>
                </select>
                <input
                  type="text"
                  class="gp-field"
                  placeholder="Labels (comma-separated, optional)"
                  bind:value={githubLabels}
                  aria-label="GitHub labels"
                  data-testid="github-labels-input"
                />
                <input
                  type="text"
                  class="gp-field"
                  placeholder="Assignee (optional)"
                  bind:value={githubAssignee}
                  aria-label="GitHub assignee"
                  data-testid="github-assignee-input"
                />
              </div>
            {:else if trackerKind === "jira"}
              <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
                <input
                  type="url"
                  class="gp-field"
                  placeholder="https://your-org.atlassian.net"
                  bind:value={jiraBaseUrl}
                  aria-label="Jira site URL"
                  data-testid="jira-base-url-input"
                />
                <input
                  type="text"
                  class="gp-field"
                  placeholder="Project key (e.g. ENG)"
                  bind:value={jiraProjectKey}
                  aria-label="Jira project key"
                  data-testid="jira-project-input"
                />
                <input
                  type="email"
                  class="gp-field"
                  placeholder="Atlassian email (optional)"
                  bind:value={jiraEmail}
                  aria-label="Jira email"
                  data-testid="jira-email-input"
                />
                <input
                  type="password"
                  class="gp-field"
                  placeholder="Jira API token (saved to OS Keychain)"
                  bind:value={jiraTokenInput}
                  aria-label="Jira API token"
                  autocomplete="off"
                  data-testid="jira-token-input"
                />
              </div>
            {:else if trackerKind === "linear"}
              <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
                <input
                  type="text"
                  class="gp-field"
                  placeholder="Linear team key (optional, e.g. ENG)"
                  bind:value={linearTeamKey}
                  aria-label="Linear team key"
                  data-testid="linear-team-input"
                />
                <input
                  type="password"
                  class="gp-field"
                  placeholder="Linear API key (saved to OS Keychain)"
                  bind:value={linearTokenInput}
                  aria-label="Linear API token"
                  autocomplete="off"
                  data-testid="linear-token-input"
                />
              </div>
            {:else}
              <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
                <input
                  type="text"
                  class="gp-field"
                  placeholder="Trello board ID (e.g. abc123XY)"
                  bind:value={trelloBoardId}
                  aria-label="Trello board ID"
                  data-testid="trello-board-input"
                />
                <input
                  type="text"
                  class="gp-field"
                  placeholder="List ID filter (optional)"
                  bind:value={trelloListFilter}
                  aria-label="Trello list filter"
                  data-testid="trello-list-input"
                />
                <input
                  type="password"
                  class="gp-field"
                  placeholder="api_key:token (saved to OS Keychain)"
                  bind:value={trelloTokenInput}
                  aria-label="Trello API credentials"
                  autocomplete="off"
                  data-testid="trello-token-input"
                />
              </div>
            {/if}

            <div class="flex items-center justify-end gap-2 flex-wrap">
              {#if activeCursor}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy}
                  onclick={() => void handleSyncProvider(true)}
                  data-testid="tracker-sync-updates-btn"
                >
                  <RefreshCw size={11} class={busy ? "animate-spin" : ""} />
                  <span>Sync updates</span>
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={busy}
                onclick={() => void handleSyncProvider(false)}
                data-testid="tracker-fetch-btn"
              >
                {#if busy}<LoaderCircle size={11} class="animate-spin" />{:else}<Import size={11} />{/if}
                <span>Save and sync {providerLabel(trackerKind)}</span>
              </button>
            </div>
          </div>

          {#if syncedPreviews.length > 0}
            <div class="flex flex-col gap-2" data-testid="tracker-results">
              <div class="flex items-center justify-between gap-2">
                <span class="text-meta text-textMuted">{selectedIds.size} of {syncedPreviews.length} selected</span>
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
                {#each syncedPreviews as preview (preview.targetId)}
                  <li class="gp-card p-2.5 flex items-start gap-2 bg-background/40">
                    <Checkbox
                      checked={selectedIds.has(preview.targetId)}
                      onchange={() => toggleTaskSelection(preview.targetId)}
                      ariaLabel={`Select ${preview.task.title_clean}`}
                    />
                    <div class="min-w-0 flex-1">
                      <div class="flex items-center gap-1.5 min-w-0">
                        <span class="text-xs font-medium text-textPrimary truncate">
                          [{preview.task.external_id}] {preview.task.title_clean}
                        </span>
                        {#if preview.task.external_url}
                          <button
                            type="button"
                            class="gp-icon-btn shrink-0"
                            data-size="sm"
                            aria-label="Open issue in browser"
                            onclick={() => preview.task.external_url && void openExternal(preview.task.external_url)}
                          >
                            <ExternalLink size={11} />
                          </button>
                        {/if}
                      </div>
                      <div class="text-micro text-textMuted flex flex-wrap items-center gap-1.5 mt-0.5">
                        <span
                          class="gp-chip"
                          data-tone={preview.action === "new" ? "ok" : "warn"}
                          data-testid="sync-action-badge"
                        >
                          {preview.action === "new" ? "New" : "Update"}
                        </span>
                        <span class="gp-chip" data-tone="neutral">{preview.task.state || "open"}</span>
                        {#each preview.task.labels.slice(0, 3) as label (label)}
                          <span class="gp-chip" data-tone="neutral">{label}</span>
                        {/each}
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
