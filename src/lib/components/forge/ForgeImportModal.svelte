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
    postForgeNote,
    type ForgeKind,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
    type WorkbenchImportedTask,
  } from "../../forge/client";
  import type { GitHubContext } from "../../github/types";
  import { newID, putTask, type Task } from "../../workbench/client";
  import {
    enqueueOutboxWrite,
    previewOutboxWrite,
    type OutboxPreview,
  } from "../../workbench/githubSync";
  import { parseGitHubRepoSlug } from "../../workbench/githubSyncPoller";
  import { githubSyncStore } from "../../stores/githubSyncStore";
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
    repoSlug = null,
    onClose,
    onImported,
    onOpenSyncHub,
  }: {
    isOpen?: boolean;
    initialTab?: "forge" | "trackers";
    repositoryId?: string | null;
    repoSlug?: string | null;
    onClose?: () => void;
    onImported?: (tasks: Task[]) => void;
    onOpenSyncHub?: () => void;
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
  let queueOutboundOptIn = $state(false);
  let outboundRepoSlug = $state("");
  let importedSeeds = $state<
    Array<{
      task: Task;
      source: WorkbenchImportedTask;
      preview: OutboxPreview | null;
      confirmed: boolean;
      enqueued: boolean;
    }>
  >([]);

  const resolvedGitHubSlug = $derived(
    parseGitHubRepoSlug(outboundRepoSlug) ??
      parseGitHubRepoSlug(repoSlug) ??
      (discovered?.kind === "git_hub" ? parseGitHubRepoSlug(discovered.full_path) : null) ??
      null,
  );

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
        const byId = new Map(chosen.map((item) => [item.id, item]));
        const pairs = imported
          .map((task) => {
            const source = byId.get(task.id);
            return source
              ? { task, source, preview: null as OutboxPreview | null, confirmed: false, enqueued: false }
              : null;
          })
          .filter((entry): entry is NonNullable<typeof entry> => entry !== null);

        if (queueOutboundOptIn && resolvedGitHubSlug) {
          for (const pair of pairs) {
            try {
              pair.preview = await previewOutboxWrite({
                task_id: pair.task.id,
                op: "create_issue",
                repo_slug: resolvedGitHubSlug,
              });
            } catch {
              // User can still preview individually after import.
            }
          }
        }
        importedSeeds = pairs;
      }
      if (failed.length > 0) {
        error = `Imported ${imported.length} issue(s); ${failed.length} failed (${failed[0]?.error}).`;
      } else {
        notice = queueOutboundOptIn
          ? `Imported ${imported.length} issue(s). Confirm each payload digest below to enqueue outbound GitHub writes.`
          : `Imported ${imported.length} issue(s) onto the Task Board.`;
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handlePreviewSeed(index: number) {
    const entry = importedSeeds[index];
    const slug = resolvedGitHubSlug;
    if (!entry || !slug || busy) return;
    busy = true;
    error = null;
    try {
      const preview = await previewOutboxWrite({
        task_id: entry.task.id,
        op: "create_issue",
        repo_slug: slug,
      });
      importedSeeds = importedSeeds.map((item, idx) =>
        idx === index ? { ...item, preview, confirmed: false } : item,
      );
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  function toggleSeedConfirmation(index: number) {
    importedSeeds = importedSeeds.map((item, idx) =>
      idx === index ? { ...item, confirmed: !item.confirmed } : item,
    );
  }

  async function handleEnqueueConfirmedSeeds() {
    const slug = resolvedGitHubSlug;
    if (!slug || busy) return;
    const ready = importedSeeds.filter((item) => !item.enqueued && item.confirmed && item.preview);
    if (ready.length === 0) return;
    busy = true;
    error = null;
    notice = null;
    let queued = 0;
    try {
      for (const item of ready) {
        if (!item.preview) continue;
        await enqueueOutboxWrite({
          task_id: item.task.id,
          op: "create_issue",
          repo_slug: slug,
          fields: item.preview.payload.fields,
          outbound_opt_in: true,
          confirmed: true,
          confirm_payload_digest: item.preview.payload_digest,
          idempotency_key: item.source.outbox_seed.idempotency_key || `forge-${item.task.id}`,
        });
        item.enqueued = true;
        queued += 1;
      }
      importedSeeds = [...importedSeeds];
      await githubSyncStore.refresh();
      notice = `Queued ${queued} confirmed outbound write${queued === 1 ? "" : "s"} in GitHub Sync Hub.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  function openOutboundSyncHub() {
    githubSyncStore.openHub({
      tab: "outbound",
      repoSlug: resolvedGitHubSlug,
      repoPath: $currentRepoPath ?? null,
    });
    onOpenSyncHub?.();
    onClose?.();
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
              <div class="gp-card p-2.5 bg-background/40 flex items-center justify-between gap-2 flex-wrap">
                <label class="flex items-center gap-2 cursor-pointer text-meta text-textPrimary">
                  <Checkbox
                    checked={queueOutboundOptIn}
                    onchange={() => (queueOutboundOptIn = !queueOutboundOptIn)}
                    ariaLabel="Opt in to queue imported issues to GitHub Outbound"
                  />
                  <span>Opt in to queue imported issues to GitHub Outbound</span>
                </label>
                {#if queueOutboundOptIn}
                  <input
                    type="text"
                    class="gp-field w-48"
                    placeholder={resolvedGitHubSlug ?? "owner/repo"}
                    bind:value={outboundRepoSlug}
                    aria-label="Target GitHub repository slug"
                    data-testid="tracker-outbound-repo-input"
                  />
                {/if}
              </div>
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
                        <span class="gp-chip" data-tone={queueOutboundOptIn ? "accent" : "neutral"} data-testid="tracker-outbox-seed-status">
                          {queueOutboundOptIn ? "Outbound opt-in · confirmation required after import" : "Local import only"}
                        </span>
                      </div>
                    </div>
                  </li>
                {/each}
              </ul>
            </div>
          {/if}

          {#if importedSeeds.length > 0}
            <div class="gp-card p-3 bg-background/60 flex flex-col gap-2.5" data-testid="tracker-outbox-confirm-panel">
              <div class="flex items-center justify-between gap-2 flex-wrap">
                <div class="text-xs font-medium text-textPrimary">
                  Confirm GitHub Outbound writes ({importedSeeds.filter((s) => s.enqueued).length}/{importedSeeds.length} queued)
                </div>
                <div class="flex items-center gap-2">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy || !resolvedGitHubSlug || !importedSeeds.some((s) => !s.enqueued && s.confirmed && s.preview)}
                    onclick={() => void handleEnqueueConfirmedSeeds()}
                    data-testid="tracker-enqueue-confirmed-btn"
                  >
                    <Check size={11} />
                    <span>Queue confirmed</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    onclick={openOutboundSyncHub}
                    data-testid="tracker-open-sync-hub-btn"
                  >
                    <span>Open Sync Hub</span>
                  </button>
                </div>
              </div>
              {#if !resolvedGitHubSlug}
                <div class="flex items-center gap-2">
                  <input
                    type="text"
                    class="gp-field flex-1"
                    placeholder="Target GitHub repository (owner/name)"
                    bind:value={outboundRepoSlug}
                    aria-label="Target GitHub repository slug"
                  />
                </div>
              {/if}
              <ul class="flex flex-col gap-1.5 max-h-56 overflow-y-auto">
                {#each importedSeeds as seedItem, idx (seedItem.task.id)}
                  <li class="gp-card p-2.5 bg-surface/80 flex flex-col gap-1.5">
                    <div class="flex items-center justify-between gap-2">
                      <span class="text-xs font-medium text-textPrimary truncate">{seedItem.task.title}</span>
                      {#if seedItem.enqueued}
                        <span class="gp-chip" data-tone="ok">Queued</span>
                      {:else if !seedItem.preview}
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          disabled={busy || !resolvedGitHubSlug}
                          onclick={() => void handlePreviewSeed(idx)}
                          data-testid="tracker-preview-seed-btn"
                        >
                          Preview payload
                        </button>
                      {/if}
                    </div>
                    {#if seedItem.preview && !seedItem.enqueued}
                      <div class="text-micro text-textMuted font-mono">
                        {seedItem.preview.repo_slug} · digest {seedItem.preview.payload_digest.slice(0, 12)}…
                      </div>
                      <label class="flex items-center gap-2 cursor-pointer text-micro text-textPrimary">
                        <Checkbox
                          checked={seedItem.confirmed}
                          onchange={() => toggleSeedConfirmation(idx)}
                          ariaLabel={`Confirm outbound write for ${seedItem.task.title}`}
                        />
                        <span>Confirm outbound GitHub issue creation for this payload digest</span>
                      </label>
                    {/if}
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
