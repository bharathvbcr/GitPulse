<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { Check, Import, KeyRound, LoaderCircle, X } from "@lucide/svelte";
  import {
    importJiraIssues,
    importLinearIssues,
    importTasksToWorkbench,
    lookupExistingTaskRevisions,
    saveTrackerToken,
    type TrackerKind,
    type WorkbenchImportedTask,
  } from "../../forge/client";
  import { loadTrackerSettings, saveTrackerSettings } from "../../forge/trackerSettings";
  import { getTask, newID, putTask, type Task } from "../../workbench/client";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import Checkbox from "../Checkbox.svelte";

  let {
    isOpen = false,
    repositoryId = null,
    onClose,
    onImported,
  }: {
    isOpen?: boolean;
    repositoryId?: string | null;
    onClose?: () => void;
    onImported?: (tasks: Task[]) => void;
  } = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // External issue trackers (Linear & Jira). Non-secret fields persist in local
  // workspace settings; tokens are ephemeral and saved only to OS Keychain.
  const initialTrackerSettings = loadTrackerSettings();
  let trackerKind = $state<TrackerKind>(initialTrackerSettings.trackerKind);
  let linearTeamKey = $state(initialTrackerSettings.linearTeamKey);
  let jiraBaseUrl = $state(initialTrackerSettings.jiraBaseUrl);
  let jiraJql = $state(initialTrackerSettings.jiraJql);
  let jiraEmail = $state(initialTrackerSettings.jiraEmail);
  let fetchLimit = $state(initialTrackerSettings.fetchLimit);
  let trackerToken = $state("");
  let savingToken = $state(false);
  let fetchedTasks = $state<WorkbenchImportedTask[]>([]);
  let trackerTotalCount = $state<number | null>(null);
  let trackerHasMore = $state(false);
  let trackerNextCursor = $state<string | null>(null);
  let selectedIds = $state<Set<string>>(new Set());
  let existingRevisions = $state<Record<string, number>>({});
  let wasOpen = false;

  const selectedUpdateCount = $derived(
    fetchedTasks.filter((t) => selectedIds.has(t.id) && existingRevisions[t.id] !== undefined).length,
  );

  $effect(() => {
    if (isOpen && !wasOpen) {
      const restored = loadTrackerSettings();
      trackerKind = restored.trackerKind;
      linearTeamKey = restored.linearTeamKey;
      jiraBaseUrl = restored.jiraBaseUrl;
      jiraJql = restored.jiraJql;
      jiraEmail = restored.jiraEmail;
      fetchLimit = restored.fetchLimit;
      trackerToken = "";
    } else if (!isOpen && wasOpen) {
      trackerToken = "";
    }
    wasOpen = isOpen;
  });

  $effect(() => {
    const snapshot = {
      trackerKind,
      linearTeamKey,
      jiraBaseUrl,
      jiraJql,
      jiraEmail,
      fetchLimit,
    };
    if (isOpen) {
      saveTrackerSettings(snapshot);
    }
  });

  function selectTrackerKind(next: TrackerKind) {
    if (trackerKind !== next) {
      trackerKind = next;
      trackerToken = "";
      error = null;
      notice = null;
    }
  }

  async function handleSaveTrackerToken() {
    const trimmedToken = trackerToken.trim();
    if (!trimmedToken) {
      error = `Enter a ${trackerKind === "linear" ? "Linear" : "Jira"} API token before saving to Keychain.`;
      return;
    }
    if (trackerKind === "jira" && !jiraBaseUrl.trim()) {
      error = "Enter your Jira site URL before saving a Jira API token.";
      return;
    }
    savingToken = true;
    error = null;
    notice = null;
    try {
      await saveTrackerToken({
        tracker: trackerKind,
        token: trimmedToken,
        siteBaseUrl: trackerKind === "jira" ? jiraBaseUrl : null,
      });
      trackerToken = "";
      notice = `Saved ${trackerKind === "linear" ? "Linear" : "Jira"} API token to OS Keychain.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      savingToken = false;
    }
  }

  async function handleFetchTrackerIssues(append = false) {
    if (trackerKind === "jira" && !jiraBaseUrl.trim()) {
      error = "Enter your Jira site URL (e.g. https://your-org.atlassian.net) before fetching issues.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      const cursor = append ? trackerNextCursor : null;
      const page =
        trackerKind === "linear"
          ? await importLinearIssues(linearTeamKey || null, fetchLimit, cursor)
          : await importJiraIssues({
              siteBaseUrl: jiraBaseUrl,
              jql: jiraJql,
              email: jiraEmail || null,
              limit: fetchLimit,
              cursor,
            });
      if (append) {
        const seen = new Set(fetchedTasks.map((item) => item.id));
        const merged = [...fetchedTasks];
        const nextSelected = new Set(selectedIds);
        for (const item of page.items) {
          if (!seen.has(item.id)) {
            seen.add(item.id);
            merged.push(item);
            nextSelected.add(item.id);
          }
        }
        fetchedTasks = merged;
        selectedIds = nextSelected;
      } else {
        fetchedTasks = page.items;
        selectedIds = new Set(page.items.map((item) => item.id));
      }
      const pageRevisions = await lookupExistingTaskRevisions(
        page.items.map((item) => item.id),
        getTask,
      );
      existingRevisions = append ? { ...existingRevisions, ...pageRevisions } : pageRevisions;
      trackerTotalCount = page.total_count ?? trackerTotalCount;
      trackerHasMore = page.has_more;
      trackerNextCursor = page.next_cursor ?? null;
      const totalSuffix =
        typeof trackerTotalCount === "number" ? ` of ${trackerTotalCount}` : "";
      notice = `Loaded ${fetchedTasks.length}${totalSuffix} issue(s) from ${trackerKind === "linear" ? "Linear" : "Jira"}.`;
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
        getTask,
      );
      if (imported.length > 0) {
        const nextRevisions = { ...existingRevisions };
        for (const task of imported) {
          nextRevisions[task.id] = task.revision;
        }
        existingRevisions = nextRevisions;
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
            Issue Trackers (Linear &amp; Jira)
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
              <input
                type="url"
                class="gp-field"
                placeholder="https://your-org.atlassian.net"
                bind:value={jiraBaseUrl}
                aria-label="Jira site URL"
                data-testid="jira-site-input"
              />
              <input
                type="text"
                class="gp-field"
                placeholder="JQL query"
                bind:value={jiraJql}
                aria-label="Jira JQL"
                data-testid="jira-jql-input"
              />
              <input
                type="email"
                class="gp-field"
                placeholder="Atlassian email (optional)"
                bind:value={jiraEmail}
                aria-label="Jira email"
                data-testid="jira-email-input"
              />
            </div>
          {/if}

          <div class="flex flex-col sm:flex-row items-stretch sm:items-center gap-2">
            <input
              type="password"
              autocomplete="off"
              class="gp-field flex-1"
              placeholder={trackerKind === "linear"
                ? "Linear API key (stored in OS Keychain)"
                : "Jira API token (stored in OS Keychain)"}
              bind:value={trackerToken}
              aria-label={trackerKind === "linear" ? "Linear API key" : "Jira API token"}
              data-testid="tracker-token-input"
            />
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={savingToken || !trackerToken.trim()}
              onclick={() => void handleSaveTrackerToken()}
              data-testid="tracker-save-token-btn"
            >
              {#if savingToken}<LoaderCircle size={11} class="animate-spin" />{:else}<KeyRound size={11} />{/if}
              <span>Save to Keychain</span>
            </button>
          </div>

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
                {selectedIds.size} of {fetchedTasks.length}{typeof trackerTotalCount === "number" ? ` (${trackerTotalCount} remote)` : ""} selected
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
                <span>{selectedUpdateCount > 0 ? "Re-import and update" : "Import selected onto Task Board"}</span>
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
                      {#if existingRevisions[item.id] !== undefined}
                        <span class="gp-chip" data-tone="accent" data-testid="tracker-item-status-update">Update</span>
                      {:else}
                        <span class="gp-chip" data-tone="ok" data-testid="tracker-item-status-new">New</span>
                      {/if}
                      {#if item.external_key}
                        <span class="font-mono">{item.external_key}</span>
                      {/if}
                    </div>
                  </div>
                </li>
              {/each}
            </ul>
            {#if trackerHasMore && trackerNextCursor}
              <div class="flex justify-center pt-1">
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="ghost"
                  data-size="sm"
                  disabled={busy}
                  onclick={() => void handleFetchTrackerIssues(true)}
                  data-testid="tracker-load-more-btn"
                >
                  {#if busy}<LoaderCircle size={11} class="animate-spin" />{/if}
                  <span>
                    Load more{typeof trackerTotalCount === "number" && trackerTotalCount > fetchedTasks.length
                      ? ` (${trackerTotalCount - fetchedTasks.length} remaining)`
                      : ""}
                  </span>
                </button>
              </div>
            {/if}
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}
