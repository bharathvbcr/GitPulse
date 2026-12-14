<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Check, Import, LoaderCircle, X } from "@lucide/svelte";
  import {
    importJiraIssues,
    importLinearIssues,
    importTasksToWorkbench,
    type WorkbenchImportedTask,
  } from "../../forge/client";
  import { newID, putTask, type Task } from "../../workbench/client";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import Checkbox from "../Checkbox.svelte";

  let {
    isOpen = false,
    initialTab: _initialTab = "trackers",
    repositoryId = null,
    onClose,
    onImported,
  }: {
    isOpen?: boolean;
    /** Kept optional for callers that previously selected the trackers tab explicitly. */
    initialTab?: "forge" | "trackers";
    repositoryId?: string | null;
    onClose?: () => void;
    onImported?: (tasks: Task[]) => void;
  } = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Trackers state (Linear & Jira)
  let trackerKind = $state<"linear" | "jira">("linear");
  let linearTeamKey = $state("");
  let jiraBaseUrl = $state("https://acme.atlassian.net");
  let jiraJql = $state("ORDER BY updated DESC");
  let jiraEmail = $state("");
  let fetchLimit = $state(20);
  let fetchedTasks = $state<WorkbenchImportedTask[]>([]);
  let selectedIds = $state<Set<string>>(new Set());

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
          <Import size={15} class="text-accent" />
          <h2 id="forge-import-modal-title" class="text-sm font-semibold text-textPrimary">
            Import Issue Tracker Tasks
          </h2>
        </div>
        <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
          <X size={14} />
        </button>
      </header>

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {/if}
        {#if notice}
          <div class="gp-notice text-meta" data-tone="ok" role="status">{notice}</div>
        {/if}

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
      </div>
    </div>
  </div>
{/if}
