<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import {
    Check,
    ChevronDown,
    ChevronUp,
    ExternalLink,
    GitPullRequest,
    Import,
    KeyRound,
    LoaderCircle,
    MessageSquarePlus,
    RefreshCw,
    Trash2,
    X,
  } from "@lucide/svelte";
  import {
    deleteForgeCredential,
    discoverForgeRemote,
    forgeKindLabel,
    forgePrNoun,
    getForgeCredentialStatus,
    importJiraIssues,
    importLinearIssues,
    importTasksToWorkbench,
    isCredentialAuthError,
    loadForgeContext,
    postForgeNote,
    saveForgeCredential,
    type ForgeCredentialProvider,
    type ForgeCredentialStatus,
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

  // Trackers state
  let trackerKind = $state<"linear" | "jira">("linear");
  let linearTeamKey = $state("");
  let jiraBaseUrl = $state("https://acme.atlassian.net");
  let jiraJql = $state("ORDER BY updated DESC");
  let jiraEmail = $state("");
  let fetchLimit = $state(20);
  let fetchedTasks = $state<WorkbenchImportedTask[]>([]);
  let selectedIds = $state<Set<string>>(new Set());

  // Inline credential drawer state (never holds stored secrets — only status metadata + unsaved input)
  let credStatus = $state<ForgeCredentialStatus | null>(null);
  let credLoading = $state(false);
  let credBusy = $state(false);
  let credDrawerOpen = $state(false);
  let tokenInput = $state("");
  let credReqSeq = 0;
  let lastCredKey = "";

  const activeCredTarget = $derived.by(
    (): {
      provider: ForgeCredentialProvider;
      host: string | null;
      label: string;
      placeholder: string;
    } | null => {
      if (activeTab === "forge") {
        if (manualKind === "git_hub") return null;
        const defaultHost = manualKind === "bitbucket" ? "bitbucket.org" : "gitlab.com";
        const host = manualHost.trim() || defaultHost;
        return {
          provider: manualKind,
          host,
          label: `${forgeKindLabel(manualKind)} · ${host}`,
          placeholder:
            manualKind === "bitbucket"
              ? "Paste Bitbucket token or user:app_password"
              : "Paste GitLab personal access token",
        };
      }
      if (trackerKind === "linear") {
        return {
          provider: "linear",
          host: null,
          label: "Linear",
          placeholder: "Paste Linear API key",
        };
      }
      const trimmedUrl = jiraBaseUrl.trim();
      let jiraHost = trimmedUrl;
      try {
        if (trimmedUrl.includes("://")) {
          jiraHost = new URL(trimmedUrl).host || trimmedUrl;
        }
      } catch {
        // Keep raw value for display; backend validates on save/delete.
      }
      return {
        provider: "jira",
        host: trimmedUrl || null,
        label: jiraHost ? `Jira · ${jiraHost}` : "Jira",
        placeholder: "Paste Jira API token",
      };
    },
  );

  $effect(() => {
    if (isOpen) {
      tabOverride = null;
      if ($currentRepoPath && !discovered) {
        void handleDiscover();
      }
    } else {
      lastCredKey = "";
      tokenInput = "";
    }
  });

  $effect(() => {
    if (!isOpen) return;
    const target = activeCredTarget;
    if (!target) {
      credStatus = null;
      lastCredKey = "";
      return;
    }
    const key = `${target.provider}:${target.host ?? ""}`;
    if (key !== lastCredKey) {
      lastCredKey = key;
      tokenInput = "";
      void refreshCredentialStatus(target.provider, target.host);
    }
  });

  async function refreshCredentialStatus(provider: ForgeCredentialProvider, host: string | null) {
    const seq = ++credReqSeq;
    credLoading = true;
    try {
      const status = await getForgeCredentialStatus(provider, host);
      if (seq === credReqSeq) {
        credStatus = status;
      }
    } catch {
      if (seq === credReqSeq) {
        credStatus = null;
      }
    } finally {
      if (seq === credReqSeq) {
        credLoading = false;
      }
    }
  }

  function maybeExpandDrawerForError(message: string | null | undefined) {
    if (isCredentialAuthError(message) && activeCredTarget) {
      credDrawerOpen = true;
      void refreshCredentialStatus(activeCredTarget.provider, activeCredTarget.host);
    }
  }

  function firstForgeContextAuthError(ctx: GitHubContext | null): string | null {
    if (!ctx) return null;
    const candidates = [ctx.error, ctx.prs_error, ctx.issues_error, ctx.runs_error, ...ctx.warnings];
    return candidates.find((msg) => isCredentialAuthError(msg)) ?? null;
  }

  async function handleSaveCredential(event: SubmitEvent) {
    event.preventDefault();
    const target = activeCredTarget;
    if (!target || !tokenInput.trim()) return;
    credBusy = true;
    error = null;
    notice = null;
    try {
      const saved = await saveForgeCredential(target.provider, target.host, tokenInput);
      credStatus = saved;
      tokenInput = "";
      credDrawerOpen = false;
      notice = `Saved token for ${saved.target_label} in OS keychain.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      credBusy = false;
    }
  }

  async function handleDeleteCredential() {
    const target = activeCredTarget;
    if (!target) return;
    credBusy = true;
    error = null;
    notice = null;
    try {
      const next = await deleteForgeCredential(target.provider, target.host);
      credStatus = next;
      tokenInput = "";
      credDrawerOpen = true;
      notice = `Removed saved token for ${next.target_label}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      credBusy = false;
    }
  }

  function handleForgeKindChange() {
    if (manualKind === "bitbucket" && (manualHost.trim() === "" || manualHost.trim() === "gitlab.com")) {
      manualHost = "bitbucket.org";
    } else if (manualKind === "git_lab" && (manualHost.trim() === "" || manualHost.trim() === "bitbucket.org")) {
      manualHost = "gitlab.com";
    }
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
          const authErr = firstForgeContextAuthError(forgeContext);
          if (forgeContext.error) {
            error = forgeContext.error;
          }
          if (authErr) {
            maybeExpandDrawerForError(authErr);
          }
        }
      }
    } catch (err) {
      error = formatError(err);
      maybeExpandDrawerForError(error);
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
      const authErr = firstForgeContextAuthError(forgeContext);
      if (forgeContext.error) {
        error = forgeContext.error;
      } else {
        notice = `Loaded ${forgeContext.pull_requests.length} ${forgePrNoun(ref.kind)}(s) and ${forgeContext.workflow_runs.length} pipeline(s) from ${forgeKindLabel(ref.kind)}.`;
      }
      if (authErr) {
        maybeExpandDrawerForError(authErr);
      }
    } catch (err) {
      error = formatError(err);
      maybeExpandDrawerForError(error);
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
      maybeExpandDrawerForError(error);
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
      maybeExpandDrawerForError(error);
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

{#snippet credentialStrip()}
  {#if activeCredTarget}
    <div
      class="gp-card px-3 py-2 bg-background/60 flex flex-col gap-2"
      data-testid="forge-cred-strip"
    >
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <div class="flex items-center gap-2 min-w-0">
          <KeyRound size={12} class="text-textMuted shrink-0" />
          <span class="text-xs font-medium text-textPrimary shrink-0">Access token</span>
          <span class="text-micro text-textMuted font-mono truncate">{activeCredTarget.label}</span>
          {#if credLoading}
            <span class="gp-chip" data-tone="neutral" data-testid="forge-cred-status">Checking…</span>
          {:else if credStatus?.source === "keychain"}
            <span class="gp-chip" data-tone="ok" data-testid="forge-cred-status">Saved in OS keychain</span>
          {:else if credStatus?.source === "env"}
            <span class="gp-chip" data-tone="warn" data-testid="forge-cred-status">Using env var</span>
          {:else}
            <span class="gp-chip" data-tone="neutral" data-testid="forge-cred-status">No saved token</span>
          {/if}
        </div>
        <div class="flex items-center gap-1.5 shrink-0">
          {#if credStatus?.source === "keychain"}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={credBusy || busy}
              onclick={() => void handleDeleteCredential()}
              data-testid="forge-cred-remove-btn"
            >
              <Trash2 size={11} />
              <span>Remove</span>
            </button>
          {/if}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            aria-expanded={credDrawerOpen}
            onclick={() => (credDrawerOpen = !credDrawerOpen)}
            data-testid="forge-cred-toggle-btn"
          >
            {#if credDrawerOpen}
              <ChevronUp size={11} />
              <span>Hide</span>
            {:else}
              <ChevronDown size={11} />
              <span>{credStatus?.source === "keychain" ? "Replace" : "Configure"}</span>
            {/if}
          </button>
        </div>
      </div>

      {#if credDrawerOpen}
        <form
          class="flex flex-col gap-1.5 pt-1"
          onsubmit={handleSaveCredential}
          data-testid="forge-cred-drawer"
        >
          <div class="flex items-center gap-2">
            <input
              type="password"
              class="gp-field flex-1"
              autocomplete="off"
              spellcheck="false"
              placeholder={activeCredTarget.placeholder}
              bind:value={tokenInput}
              aria-label={`Access token for ${activeCredTarget.label}`}
              data-testid="forge-cred-input"
            />
            <button
              type="submit"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={credBusy || !tokenInput.trim()}
              data-testid="forge-cred-save-btn"
            >
              {#if credBusy}<LoaderCircle size={11} class="animate-spin" />{/if}
              <span>Save</span>
            </button>
          </div>
          <p class="text-micro text-textMuted">
            Stored in your OS keychain for {activeCredTarget.label}. Never returned to the UI after saving.
          </p>
        </form>
      {/if}
    </div>
  {/if}
{/snippet}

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
          {@render credentialStrip()}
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
              <select class="gp-select" bind:value={manualKind} onchange={handleForgeKindChange} aria-label="Forge kind">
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
          {@render credentialStrip()}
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
