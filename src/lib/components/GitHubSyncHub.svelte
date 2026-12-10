<script lang="ts">
  import { fade } from "svelte/transition";
  import {
    AlertTriangle,
    ArrowRight,
    Check,
    ChevronDown,
    ChevronRight,
    Eye,
    FolderOpen,
    HelpCircle,
    LoaderCircle,
    Lock,
    RefreshCw,
    Send,
    X,
  } from "@lucide/svelte";
  import {
    githubSyncStore,
    groupActiveOutboxEntries,
    isActiveOutboxState,
    type SyncHubTab,
  } from "../stores/githubSyncStore";
  import {
    newID,
    explainError,
  } from "../workbench/client";
  import type {
    IssueSyncLink,
    OutboxEntry,
    OutboxPreview,
    SyncField,
  } from "../workbench/githubSync";
  import { parseGitHubRepoSlug } from "../workbench/githubSyncPoller";
  import { LAYERS } from "../ui/layers";
  import { trapFocus } from "../ui/focusTrap";
  import { backdropFade, backdropFadeOut } from "../ui/transitions";
  import Checkbox from "./Checkbox.svelte";

  let {
    isOpen = false,
    repoPath = null,
    repoSlug = null,
    resolveRepoPath,
    onClose,
    onApplied,
  }: {
    isOpen?: boolean;
    repoPath?: string | null;
    repoSlug?: string | null;
    resolveRepoPath?: (slug: string) => string | null;
    onClose?: () => void;
    onApplied?: () => void;
  } = $props();

  const normalizedSlug = $derived(
    parseGitHubRepoSlug(repoSlug ?? $githubSyncStore.scopeRepoSlug) ??
      repoSlug ??
      $githubSyncStore.scopeRepoSlug ??
      null,
  );
  const activeRepoPath = $derived(repoPath ?? $githubSyncStore.scopeRepoPath ?? null);
  const activeTab = $derived<SyncHubTab>($githubSyncStore.activeTab);

  const scopedLinks = $derived.by(() => {
    if (!normalizedSlug) return $githubSyncStore.links;
    const key = normalizedSlug.toLowerCase();
    return $githubSyncStore.links.filter((link) => link.repo_slug.toLowerCase() === key);
  });

  const scopedProposals = $derived(
    scopedLinks.filter((link) => link.pending_proposal !== null),
  );

  const scopedOutbox = $derived.by(() => {
    if (!normalizedSlug) return $githubSyncStore.outbox;
    const key = normalizedSlug.toLowerCase();
    return $githubSyncStore.outbox.filter((entry) => entry.repo_slug.toLowerCase() === key);
  });

  const scopedActiveOutbox = $derived(
    scopedOutbox.filter((entry) => isActiveOutboxState(entry.state)),
  );

  const outboxGroups = $derived(groupActiveOutboxEntries(scopedActiveOutbox));

  const conflictByTaskId = $derived.by(() => {
    const map = new Map<string, OutboxEntry>();
    for (const entry of outboxGroups.conflict) {
      map.set(entry.task_id, entry);
    }
    return map;
  });

  const isPolling = $derived.by(() => {
    const repos = $githubSyncStore.pollingRepos;
    if (normalizedSlug && repos[normalizedSlug.toLowerCase()]) return true;
    if (activeRepoPath && repos[activeRepoPath]) return true;
    return Object.values(repos).some(Boolean);
  });

  const rateLimitUntil = $derived.by(() => {
    const map = $githubSyncStore.rateLimitUntilByRepo;
    const until =
      (normalizedSlug ? map[normalizedSlug.toLowerCase()] : undefined) ??
      (activeRepoPath ? map[activeRepoPath] : undefined) ??
      null;
    return until && until > Date.now() ? until : null;
  });

  let selectedLinkIds = $state<Set<string>>(new Set());
  let expandedLinkIds = $state<Set<string>>(new Set());
  let busy = $state(false);
  let busyId = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let error = $state<string | null>(null);

  // Outbound preview & confirmation composer state
  let composerOpen = $state(false);
  let composerTaskId = $state("");
  let composerOp = $state<"update_issue" | "create_issue">("update_issue");
  let composerPreview = $state<OutboxPreview | null>(null);
  let composerOptIn = $state(false);
  let composerConfirmed = $state(false);
  let expandedOutboxIds = $state<Set<string>>(new Set());
  let freshPreviews = $state<Record<string, OutboxPreview>>({});

  // Auto-expand the first proposal or focused task when proposals arrive
  $effect(() => {
    if (!isOpen) return;
    const firstId =
      ($githubSyncStore.focusedTaskId
        ? scopedProposals.find((l) => l.task_id === $githubSyncStore.focusedTaskId)?.id
        : null) ?? scopedProposals[0]?.id;
    if (firstId && expandedLinkIds.size === 0) {
      expandedLinkIds = new Set([firstId]);
    }
  });

  $effect(() => {
    if (!isOpen) return;
    if ($githubSyncStore.focusedOutboxId) {
      expandedOutboxIds = new Set([...expandedOutboxIds, $githubSyncStore.focusedOutboxId]);
    }
  });

  const allSelected = $derived(
    scopedProposals.length > 0 && scopedProposals.every((link) => selectedLinkIds.has(link.id)),
  );

  function toggleSelectAll() {
    if (allSelected) {
      selectedLinkIds = new Set();
    } else {
      selectedLinkIds = new Set(scopedProposals.map((l) => l.id));
    }
  }

  function toggleSelectLink(id: string) {
    const next = new Set(selectedLinkIds);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    selectedLinkIds = next;
  }

  function toggleExpandLink(id: string) {
    const next = new Set(expandedLinkIds);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    expandedLinkIds = next;
  }

  function toggleExpandOutbox(id: string) {
    const next = new Set(expandedOutboxIds);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    expandedOutboxIds = next;
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape" && isOpen) {
      event.stopPropagation();
      close();
    }
  }

  function close() {
    githubSyncStore.closeHub();
    onClose?.();
  }

  function pathForEntry(entry: OutboxEntry): string | null {
    return resolveRepoPath?.(entry.repo_slug) ?? activeRepoPath;
  }

  async function handlePollNow() {
    if (!activeRepoPath || isPolling) return;
    error = null;
    notice = null;
    try {
      const result = await githubSyncStore.pollRepository(activeRepoPath, normalizedSlug, {
        force: true,
      });
      if (result.rateLimited) {
        error = "GitHub API rate limit reached. Polling paused temporarily.";
      } else if (result.skipped === "no_links") {
        notice = "No linked GitHub issues found in this repository yet.";
      } else if (result.errors.length > 0) {
        error = `Polled ${result.polled} issue(s) with ${result.errors.length} error(s): ${result.errors[0].message}`;
      } else {
        notice = `Polled ${result.polled} linked issue${result.polled === 1 ? "" : "s"}${result.updated > 0 ? ` (${result.updated} updated)` : ""}.`;
      }
    } catch (cause) {
      error = explainError(cause);
    }
  }

  async function handleAcceptOne(link: IssueSyncLink) {
    if (busy) return;
    busy = true;
    busyId = link.id;
    error = null;
    notice = null;
    try {
      const fields = link.pending_proposal?.applicable_fields;
      await githubSyncStore.acceptProposal(
        link,
        fields && fields.length > 0 ? fields : undefined,
      );
      const next = new Set(selectedLinkIds);
      next.delete(link.id);
      selectedLinkIds = next;
      notice = `Accepted remote update for #${link.issue_number}.`;
      onApplied?.();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
      busyId = null;
    }
  }

  async function handleDismissOne(link: IssueSyncLink) {
    if (busy) return;
    busy = true;
    busyId = link.id;
    error = null;
    notice = null;
    try {
      await githubSyncStore.dismissProposal(link);
      const next = new Set(selectedLinkIds);
      next.delete(link.id);
      selectedLinkIds = next;
      notice = `Dismissed remote update for #${link.issue_number}.`;
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
      busyId = null;
    }
  }

  async function handleBatchAccept() {
    const chosen = scopedProposals.filter((l) => selectedLinkIds.has(l.id));
    if (chosen.length === 0 || busy) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const outcome = await githubSyncStore.acceptProposalsBatch(chosen);
      selectedLinkIds = new Set();
      if (outcome.succeeded > 0) onApplied?.();
      if (outcome.failed.length > 0) {
        error = `Accepted ${outcome.succeeded}; ${outcome.failed.length} failed (${outcome.failed[0].label}: ${outcome.failed[0].error}).`;
      } else {
        notice = `Accepted ${outcome.succeeded} inbound proposal${outcome.succeeded === 1 ? "" : "s"}.`;
      }
    } finally {
      busy = false;
    }
  }

  async function handleBatchDismiss() {
    const chosen = scopedProposals.filter((l) => selectedLinkIds.has(l.id));
    if (chosen.length === 0 || busy) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const outcome = await githubSyncStore.dismissProposalsBatch(chosen);
      selectedLinkIds = new Set();
      if (outcome.failed.length > 0) {
        error = `Dismissed ${outcome.succeeded}; ${outcome.failed.length} failed (${outcome.failed[0].label}: ${outcome.failed[0].error}).`;
      } else {
        notice = `Dismissed ${outcome.succeeded} inbound proposal${outcome.succeeded === 1 ? "" : "s"}.`;
      }
    } finally {
      busy = false;
    }
  }

  async function handleDeliverOne(entry: OutboxEntry) {
    const targetPath = pathForEntry(entry);
    if (!targetPath) {
      error = `No local checkout path available for ${entry.repo_slug}.`;
      return;
    }
    if (busy) return;
    busy = true;
    busyId = entry.id;
    error = null;
    notice = null;
    try {
      const result = await githubSyncStore.deliverEntry(entry, targetPath);
      if (result.state === "delivered") {
        notice = `Delivered ${entry.op === "create_issue" ? "new issue" : `update to #${result.issue_number ?? entry.issue_number}`}.`;
        onApplied?.();
      } else if (result.state === "conflict") {
        error = `Delivery halted: remote issue #${entry.issue_number} changed since last sync. Review conflict before retrying.`;
      } else if (result.state === "outcome_unknown") {
        error = "Delivery outcome is uncertain. Use Reconcile & deliver to verify remote state before retrying.";
      } else {
        error = result.last_error ?? `Delivery ended in state: ${result.state}`;
      }
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
      busyId = null;
    }
  }

  async function handleDeliverPendingBatch() {
    if (outboxGroups.pending.length === 0 || busy) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const outcome = await githubSyncStore.deliverEntriesSequential(
        outboxGroups.pending,
        pathForEntry,
      );
      if (outcome.succeeded > 0) onApplied?.();
      if (outcome.failed.length > 0) {
        error = `Delivered ${outcome.succeeded}; ${outcome.failed.length} stopped (${outcome.failed[0].label}: ${outcome.failed[0].error}).`;
      } else {
        notice = `Delivered ${outcome.succeeded} outbound write${outcome.succeeded === 1 ? "" : "s"} sequentially.`;
      }
    } finally {
      busy = false;
    }
  }

  async function handleCancelOutbox(entry: OutboxEntry) {
    if (busy) return;
    busy = true;
    busyId = entry.id;
    error = null;
    notice = null;
    try {
      await githubSyncStore.cancelEntry(entry, "Cancelled from GitHub Sync Hub");
      notice = `Cancelled outbound write for ${entry.issue_number ? `#${entry.issue_number}` : entry.payload.title}.`;
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
      busyId = null;
    }
  }

  async function handleFreshPreview(entry: OutboxEntry) {
    error = null;
    try {
      const preview = await githubSyncStore.previewWrite({
        task_id: entry.task_id,
        op: entry.op,
        repo_slug: entry.repo_slug,
        fields: entry.payload.fields,
      });
      freshPreviews = { ...freshPreviews, [entry.id]: preview };
      expandedOutboxIds = new Set([...expandedOutboxIds, entry.id]);
    } catch (cause) {
      error = explainError(cause);
    }
  }

  async function handleComposerPreview() {
    if (!composerTaskId.trim()) return;
    busy = true;
    error = null;
    notice = null;
    composerPreview = null;
    composerConfirmed = false;
    try {
      const preview = await githubSyncStore.previewWrite({
        task_id: composerTaskId.trim(),
        op: composerOp,
        repo_slug: normalizedSlug ?? undefined,
      });
      composerPreview = preview;
      composerOptIn = preview.outbound_opt_in;
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function handleComposerEnqueue() {
    if (!composerPreview || !composerOptIn || !composerConfirmed || busy) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const entry = await githubSyncStore.confirmAndEnqueue({
        task_id: composerPreview.payload.task_id,
        op: composerPreview.op,
        repo_slug: composerPreview.repo_slug,
        fields: composerPreview.payload.fields,
        outbound_opt_in: true,
        confirmed: true,
        confirm_payload_digest: composerPreview.payload_digest,
        idempotency_key: `hub-${composerPreview.payload.task_id}-${composerPreview.op}-${newID().slice(0, 8)}`,
      });
      composerPreview = null;
      composerConfirmed = false;
      composerOpen = false;
      notice = `Confirmed and queued outbound write (${entry.op === "create_issue" ? "create issue" : `#${entry.issue_number}`}).`;
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  function formatFieldName(field: SyncField): string {
    switch (field) {
      case "title":
        return "Title";
      case "body":
        return "Body";
      case "state":
        return "State";
      case "labels":
        return "Labels";
    }
  }

  function formatLockedLabel(locked: readonly SyncField[]): string {
    if (locked.length === 1) return `${formatFieldName(locked[0])} locked`;
    return `${locked.map(formatFieldName).join(", ")} locked`;
  }

  function labelDiff(before: readonly string[], after: readonly string[]): {
    added: string[];
    removed: string[];
  } {
    const beforeSet = new Set(before);
    const afterSet = new Set(after);
    return {
      added: after.filter((l) => !beforeSet.has(l)),
      removed: before.filter((l) => !afterSet.has(l)),
    };
  }

  function clipText(value: string, max = 96): string {
    const flat = value.replace(/\s+/g, " ").trim();
    if (!flat) return "(empty)";
    return flat.length <= max ? flat : `${flat.slice(0, max - 1)}…`;
  }

  function shortDigest(digest: string): string {
    return digest.length > 14 ? `${digest.slice(0, 12)}…` : digest;
  }

  const OUTBOX_GROUP_META: ReadonlyArray<{
    key: keyof ReturnType<typeof groupActiveOutboxEntries>;
    title: string;
    tone: "danger" | "warn" | "accent" | "neutral";
  }> = [
    { key: "conflict", title: "Conflicts", tone: "danger" },
    { key: "outcome_unknown", title: "Uncertain outcome", tone: "warn" },
    { key: "failed", title: "Failed", tone: "danger" },
    { key: "delivering", title: "Delivering", tone: "accent" },
    { key: "pending", title: "Pending delivery", tone: "accent" },
  ];
</script>

<svelte:window onkeydown={handleKeydown} />

{#if isOpen}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="gp-scrim bg-black/50 flex justify-end gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    onclick={(event) => {
      if (event.target === event.currentTarget) close();
    }}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="github-sync-hub-title"
      class="sync-drawer bg-surface shadow-float flex flex-col shrink-0 h-full overflow-hidden"
      data-testid="github-sync-hub"
    >
      <!-- Drawer Top Bar -->
      <header class="sync-header flex items-center justify-between gap-3 px-5 py-4 bg-background/40 shrink-0">
        <div class="flex items-center gap-2.5 min-w-0">
          <h2 id="github-sync-hub-title" class="text-sm font-semibold text-textPrimary truncate">
            GitHub Sync Hub
          </h2>
          <span class="gp-chip font-mono truncate" data-tone="neutral" data-testid="sync-hub-repo-pill">
            <FolderOpen size={11} class="text-accent shrink-0" />
            <span class="truncate">{normalizedSlug ?? "All repositories"}</span>
          </span>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={!activeRepoPath || isPolling}
            onclick={() => void handlePollNow()}
            data-testid="sync-poll-now-btn"
            title={activeRepoPath ? "Poll linked GitHub issues now" : "Open a repository checkout to poll GitHub"}
          >
            <RefreshCw size={12} class={isPolling ? "animate-spin text-accent" : "text-accent"} />
            <span>{isPolling ? "Polling…" : "Poll now"}</span>
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Close"
            onclick={close}
            data-testid="sync-hub-close-btn"
          >
            <X size={15} />
          </button>
        </div>
      </header>

      <!-- Two-Tab Segmented Strip -->
      <div class="px-5 pt-3.5 pb-2 shrink-0">
        <div class="gp-segmented grid grid-cols-2 w-full" role="tablist" aria-label="GitHub Sync Hub sections">
          <button
            type="button"
            role="tab"
            class="gp-seg-btn"
            aria-selected={activeTab === "inbound"}
            data-active={activeTab === "inbound"}
            onclick={() => githubSyncStore.setTab("inbound")}
            data-testid="sync-tab-inbound"
          >
            Inbound proposals ({scopedProposals.length})
          </button>
          <button
            type="button"
            role="tab"
            class="gp-seg-btn"
            aria-selected={activeTab === "outbound"}
            data-active={activeTab === "outbound"}
            onclick={() => githubSyncStore.setTab("outbound")}
            data-testid="sync-tab-outbound"
          >
            Outbound queue ({scopedActiveOutbox.length})
          </button>
        </div>
      </div>

      <!-- Status / Error / Rate-limit Notices -->
      {#if error || notice || rateLimitUntil || $githubSyncStore.error}
        <div class="px-5 pb-2 flex flex-col gap-1.5 shrink-0">
          {#if error || $githubSyncStore.error}
            <div class="gp-notice text-meta" data-tone="danger" role="alert">
              {error ?? $githubSyncStore.error}
            </div>
          {/if}
          {#if notice}
            <div class="gp-notice text-meta" data-tone="ok" role="status">
              {notice}
            </div>
          {/if}
          {#if rateLimitUntil}
            <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="sync-rate-limit-notice">
              GitHub rate limit backoff active until {new Date(rateLimitUntil).toLocaleTimeString()}.
            </div>
          {/if}
        </div>
      {/if}

      <!-- Tab Content -->
      {#if activeTab === "inbound"}
        <!-- Compact Bulk Action Bar -->
        {#if scopedProposals.length > 0}
          <div class="mx-5 my-2 px-3.5 py-2.5 gp-card bg-background/40 flex items-center justify-between gap-3 shrink-0" data-testid="sync-inbound-bulk-bar">
            <span class="text-meta text-textMuted">
              {scopedProposals.length} linked {scopedProposals.length === 1 ? "issue has" : "issues have"} remote updates
            </span>
            <div class="flex items-center gap-2.5 shrink-0">
              <label class="flex items-center gap-1.5 cursor-pointer select-none text-meta text-textPrimary">
                <Checkbox
                  checked={allSelected}
                  onchange={toggleSelectAll}
                  ariaLabel="Select all inbound proposals"
                />
                <span>Select all</span>
              </label>
              {#if selectedLinkIds.size > 0}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy}
                  onclick={() => void handleBatchDismiss()}
                  data-testid="sync-dismiss-selected-btn"
                >
                  Dismiss ({selectedLinkIds.size})
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={busy || selectedLinkIds.size === 0}
                onclick={() => void handleBatchAccept()}
                data-testid="sync-accept-selected-btn"
              >
                Accept selected
              </button>
            </div>
          </div>
        {/if}

        <!-- Stacked Proposal Cards -->
        <div class="flex-1 overflow-y-auto px-5 py-2 flex flex-col gap-3" data-testid="sync-inbound-list">
          {#if scopedProposals.length === 0}
            <div class="gp-card p-6 bg-background/40 flex flex-col items-center text-center gap-2">
              <span class="text-sm font-medium text-textPrimary">No pending inbound proposals</span>
              <p class="text-meta text-textMuted">
                {scopedLinks.length > 0
                  ? `${scopedLinks.length} linked issue${scopedLinks.length === 1 ? "" : "s"} are up to date with GitHub.`
                  : "Import a GitHub issue or file a task to GitHub to start two-way sync."}
              </p>
            </div>
          {:else}
            {#each scopedProposals as link (link.id)}
              {@const proposal = link.pending_proposal!}
              {@const isExpanded = expandedLinkIds.has(link.id)}
              {@const conflictEntry = conflictByTaskId.get(link.task_id)}
              {@const labelsChanged = labelDiff(link.last_seen?.labels ?? [], proposal.remote.labels)}
              <article
                class="gp-card p-4 bg-background/40 flex flex-col gap-3"
                data-testid="sync-proposal-card"
                data-issue-number={link.issue_number}
              >
                <div class="flex items-start justify-between gap-2.5">
                  <div class="flex items-start gap-2.5 min-w-0 flex-1">
                    <div class="pt-0.5 shrink-0">
                      <Checkbox
                        checked={selectedLinkIds.has(link.id)}
                        onchange={() => toggleSelectLink(link.id)}
                        ariaLabel={`Select proposal for issue #${link.issue_number}`}
                      />
                    </div>
                    <div class="min-w-0 flex-1 flex flex-col gap-1.5">
                      <div class="flex items-center gap-2 min-w-0">
                        <button
                          type="button"
                          class="gp-icon-btn shrink-0"
                          data-size="sm"
                          aria-expanded={isExpanded}
                          aria-label={isExpanded ? `Collapse diff for #${link.issue_number}` : `Expand diff for #${link.issue_number}`}
                          onclick={() => toggleExpandLink(link.id)}
                        >
                          {#if isExpanded}<ChevronDown size={12} />{:else}<ChevronRight size={12} />{/if}
                        </button>
                        <span class="font-mono text-meta text-accent shrink-0">#{link.issue_number}</span>
                        <h3 class="text-xs font-medium text-textPrimary truncate">
                          {proposal.remote.title || link.last_seen?.title || `Issue #${link.issue_number}`}
                        </h3>
                      </div>

                      {#if !isExpanded}
                        <div class="flex items-center flex-wrap gap-1.5 pl-7">
                          {#if conflictEntry}
                            <span class="gp-chip" data-tone="danger" data-testid="sync-proposal-conflict-badge">
                              Outbox conflict
                            </span>
                            <button
                              type="button"
                              class="gp-btn"
                              data-variant="ghost"
                              data-size="sm"
                              onclick={() => githubSyncStore.focusOutboxEntry(conflictEntry.id)}
                              data-testid="sync-resolve-conflict-link"
                            >
                              Resolve
                            </button>
                          {:else}
                            {#each proposal.changed_fields as field (field)}
                              <span class="gp-chip" data-tone="neutral">{formatFieldName(field)}</span>
                            {/each}
                          {/if}
                        </div>
                      {/if}
                    </div>
                  </div>

                  {#if proposal.locked_skipped.length > 0}
                    <span
                      class="gp-chip shrink-0"
                      data-tone="neutral"
                      data-testid="sync-locked-badge"
                      title="Locked fields are skipped when accepting inbound updates"
                    >
                      <Lock size={11} />
                      <span>{formatLockedLabel(proposal.locked_skipped)}</span>
                    </span>
                  {/if}
                </div>

                {#if isExpanded}
                  <!-- Side-by-side compact diff rows -->
                  <div class="gp-card bg-surface/80 p-0 overflow-hidden flex flex-col" data-testid="sync-proposal-diff">
                    {#if proposal.changed_fields.includes("state")}
                      <div class="diff-row px-3 py-2 text-meta">
                        <span class="text-textMuted">State</span>
                        <span class="font-mono text-textMuted">{link.last_seen?.state ?? "open"}</span>
                        <ArrowRight size={12} class="text-textMuted shrink-0" />
                        <span class="font-mono text-ok">{proposal.remote.state}</span>
                      </div>
                    {/if}
                    {#if proposal.changed_fields.includes("labels")}
                      <div class="diff-row-wide px-3 py-2 text-meta">
                        <span class="text-textMuted">Labels</span>
                        <div class="flex items-center flex-wrap gap-1.5">
                          {#each labelsChanged.added as label (label)}
                            <span class="gp-chip font-mono" data-tone="warn">+{label}</span>
                          {/each}
                          {#each labelsChanged.removed as label (label)}
                            <span class="gp-chip font-mono" data-tone="danger">-{label}</span>
                          {/each}
                          {#if labelsChanged.added.length === 0 && labelsChanged.removed.length === 0}
                            <span class="font-mono text-textMuted">{proposal.remote.labels.join(", ") || "(none)"}</span>
                          {/if}
                        </div>
                      </div>
                    {/if}
                    {#if proposal.changed_fields.includes("title")}
                      <div class="diff-row px-3 py-2 text-meta">
                        <span class="text-textMuted">Title</span>
                        <span class="text-textMuted truncate">{clipText(link.last_seen?.title ?? "", 64)}</span>
                        <ArrowRight size={12} class="text-textMuted shrink-0" />
                        <span class="text-textPrimary truncate">{clipText(proposal.remote.title, 64)}</span>
                      </div>
                    {/if}
                    {#if proposal.changed_fields.includes("body")}
                      <div class="diff-row px-3 py-2 text-meta">
                        <span class="text-textMuted">Body</span>
                        <span class="text-textMuted truncate">{clipText(link.last_seen?.body ?? "", 72)}</span>
                        <ArrowRight size={12} class="text-textMuted shrink-0" />
                        <span class="text-textPrimary truncate">{clipText(proposal.remote.body, 72)}</span>
                      </div>
                    {/if}
                  </div>

                  {#if conflictEntry}
                    <div class="flex items-center justify-between gap-2 px-3 py-2 gp-notice text-meta" data-tone="danger">
                      <span>An outbound write for this task has a 3-way conflict.</span>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        onclick={() => githubSyncStore.focusOutboxEntry(conflictEntry.id)}
                      >
                        Resolve in Outbound
                      </button>
                    </div>
                  {/if}
                {/if}

                {#if !conflictEntry || isExpanded}
                  <div class="flex items-center justify-end gap-2">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busy}
                      onclick={() => void handleDismissOne(link)}
                      data-testid="sync-dismiss-btn"
                    >
                      Dismiss
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="primary"
                      data-size="sm"
                      disabled={busy}
                      onclick={() => void handleAcceptOne(link)}
                      data-testid="sync-accept-btn"
                    >
                      {#if busy && busyId === link.id}
                        <LoaderCircle size={11} class="animate-spin" />
                      {/if}
                      <span>Accept</span>
                    </button>
                  </div>
                {/if}
              </article>
            {/each}
          {/if}
        </div>
      {:else}
        <!-- Outbound Queue Tab -->
        <div class="mx-5 my-2 px-3.5 py-2.5 gp-card bg-background/40 flex items-center justify-between gap-2 flex-wrap shrink-0" data-testid="sync-outbound-toolbar">
          <div class="text-meta text-textMuted">
            {#if $githubSyncStore.deliveryProgress?.active}
              <span class="inline-flex items-center gap-1.5 text-textPrimary">
                <LoaderCircle size={12} class="animate-spin text-accent" />
                Delivering {$githubSyncStore.deliveryProgress.current} of {$githubSyncStore.deliveryProgress.total}…
              </span>
            {:else}
              <span>{scopedActiveOutbox.length} active outbound {scopedActiveOutbox.length === 1 ? "entry" : "entries"}</span>
            {/if}
          </div>
          <div class="flex items-center gap-2">
            {#if scopedLinks.length > 0}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => {
                  composerOpen = !composerOpen;
                  if (composerOpen && !composerTaskId && scopedLinks[0]) {
                    composerTaskId = scopedLinks[0].task_id;
                  }
                }}
                data-testid="sync-outbound-compose-btn"
              >
                <Eye size={11} />
                <span>Queue update…</span>
              </button>
            {/if}
            {#if outboxGroups.pending.length > 0}
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={busy || !activeRepoPath}
                onclick={() => void handleDeliverPendingBatch()}
                data-testid="sync-deliver-all-btn"
              >
                <Send size={11} />
                <span>Deliver pending ({outboxGroups.pending.length})</span>
              </button>
            {/if}
          </div>
        </div>

        <div class="flex-1 overflow-y-auto px-5 py-2 flex flex-col gap-3" data-testid="sync-outbound-list">
          {#if composerOpen}
            <section class="gp-card p-3.5 bg-background/60 flex flex-col gap-2.5" data-testid="sync-outbound-composer">
              <div class="flex items-center justify-between gap-2">
                <span class="text-xs font-medium text-textPrimary">Preview &amp; confirm outbound write</span>
                <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Close composer" onclick={() => (composerOpen = false)}>
                  <X size={12} />
                </button>
              </div>
              <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
                <select class="gp-select" aria-label="Linked task" bind:value={composerTaskId}>
                  {#each scopedLinks as link (link.id)}
                    <option value={link.task_id}>#{link.issue_number} · {link.last_seen?.title ?? link.task_id}</option>
                  {/each}
                </select>
                <select class="gp-select" aria-label="Outbound operation" bind:value={composerOp}>
                  <option value="update_issue">Update linked issue</option>
                  <option value="create_issue">Create new issue</option>
                </select>
              </div>
              <div class="flex justify-end">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy || !composerTaskId}
                  onclick={() => void handleComposerPreview()}
                  data-testid="sync-composer-preview-btn"
                >
                  Preview payload
                </button>
              </div>

              {#if composerPreview}
                <div class="gp-card p-3 bg-surface/80 flex flex-col gap-2 text-meta" data-testid="sync-composer-preview">
                  <div class="flex items-center justify-between gap-2">
                    <span class="font-medium text-textPrimary truncate">{composerPreview.payload.title}</span>
                    <span class="font-mono text-micro text-textMuted">digest {shortDigest(composerPreview.payload_digest)}</span>
                  </div>
                  <div class="text-micro text-textMuted font-mono">
                    {composerPreview.repo_slug}{composerPreview.issue_number ? ` #${composerPreview.issue_number}` : ""} · fields: {composerPreview.payload.fields.join(", ")}
                  </div>
                  <label class="flex items-center gap-2 cursor-pointer text-meta text-textPrimary">
                    <Checkbox
                      checked={composerOptIn}
                      onchange={() => (composerOptIn = !composerOptIn)}
                      ariaLabel="Opt in to outbound GitHub write"
                    />
                    <span>Enable outbound GitHub write opt-in for this entry</span>
                  </label>
                  <label class="flex items-center gap-2 cursor-pointer text-meta text-textPrimary">
                    <Checkbox
                      checked={composerConfirmed}
                      onchange={() => (composerConfirmed = !composerConfirmed)}
                      ariaLabel="Confirm outbound payload digest"
                    />
                    <span>I reviewed this payload digest ({shortDigest(composerPreview.payload_digest)}) and confirm enqueueing</span>
                  </label>
                  <div class="flex justify-end">
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="primary"
                      data-size="sm"
                      disabled={busy || !composerOptIn || !composerConfirmed}
                      onclick={() => void handleComposerEnqueue()}
                      data-testid="sync-composer-enqueue-btn"
                    >
                      <Check size={11} />
                      <span>Confirm &amp; enqueue</span>
                    </button>
                  </div>
                </div>
              {/if}
            </section>
          {/if}

          {#if scopedActiveOutbox.length === 0}
            <div class="gp-card p-6 bg-background/40 flex flex-col items-center text-center gap-2">
              <span class="text-sm font-medium text-textPrimary">Outbound queue is empty</span>
              <p class="text-meta text-textMuted">
                Preview and confirm local task updates or tracker imports before delivering them to GitHub.
              </p>
            </div>
          {:else}
            {#each OUTBOX_GROUP_META as group (group.key)}
              {@const entries = outboxGroups[group.key]}
              {#if entries.length > 0}
                <section class="flex flex-col gap-2" data-testid={`sync-outbox-group-${group.key}`}>
                  <div class="flex items-center justify-between px-1">
                    <span class="gp-label">{group.title}</span>
                    <span class="gp-chip font-mono" data-tone={group.tone}>{entries.length}</span>
                  </div>
                  {#each entries as entry (entry.id)}
                    {@const isFocused = $githubSyncStore.focusedOutboxId === entry.id}
                    {@const isExpanded = expandedOutboxIds.has(entry.id) || isFocused}
                    {@const preview = freshPreviews[entry.id]}
                    <article
                      class="gp-card p-4 bg-background/40 flex flex-col gap-2.5"
                      class:focused-entry={isFocused}
                      data-testid="sync-outbox-card"
                      data-outbox-state={entry.state}
                    >
                      <div class="flex items-start justify-between gap-2">
                        <div class="min-w-0 flex-1">
                          <div class="flex items-center gap-2 flex-wrap">
                            <span class="font-mono text-meta text-accent">
                              {entry.op === "create_issue" ? "New issue" : `#${entry.issue_number ?? "?"}`}
                            </span>
                            <h3 class="text-xs font-medium text-textPrimary truncate">{entry.payload.title}</h3>
                          </div>
                          <div class="text-micro text-textMuted font-mono mt-0.5">
                            {entry.repo_slug} · digest {shortDigest(entry.payload_digest)} · tries {entry.attempts}/{entry.max_attempts}
                          </div>
                        </div>
                        <span class="gp-chip shrink-0" data-tone={group.tone}>
                          {#if entry.state === "conflict"}
                            <AlertTriangle size={11} />
                          {:else if entry.state === "outcome_unknown"}
                            <HelpCircle size={11} />
                          {/if}
                          <span>{entry.state}</span>
                        </span>
                      </div>

                      {#if entry.state === "conflict" && entry.conflict}
                        <div class="gp-notice text-meta" data-tone="danger" data-testid="sync-outbox-conflict-detail">
                          Remote issue changed in {entry.conflict.fields.map(formatFieldName).join(", ")}. Waylode will not silently overwrite remote changes — poll remote to reconcile or cancel this write.
                        </div>
                      {:else if entry.state === "outcome_unknown"}
                        <div class="gp-notice text-meta" data-tone="warn" data-testid="sync-outbox-unknown-detail">
                          Previous delivery was interrupted before confirmation. Reconcile &amp; deliver runs backend preflight checks on GitHub before retrying.
                        </div>
                      {:else if entry.last_error}
                        <div class="gp-notice text-meta" data-tone="danger">
                          {entry.last_error}
                        </div>
                      {/if}

                      {#if isExpanded}
                        <div class="gp-card p-3 bg-surface/80 flex flex-col gap-1.5 text-meta">
                          <div class="text-micro text-textMuted">
                            Fields: <span class="font-mono text-textPrimary">{(preview?.payload.fields ?? entry.payload.fields).join(", ")}</span>
                          </div>
                          <div class="text-micro text-textMuted">
                            State: <span class="font-mono text-textPrimary">{preview?.payload.state ?? entry.payload.state}</span>
                          </div>
                          {#if (preview?.payload.labels ?? entry.payload.labels).length > 0}
                            <div class="text-micro text-textMuted">
                              Labels: <span class="font-mono text-textPrimary">{(preview?.payload.labels ?? entry.payload.labels).join(", ")}</span>
                            </div>
                          {/if}
                          <div class="text-micro text-textMuted">
                            Body: <span class="text-textPrimary">{clipText(preview?.payload.body ?? entry.payload.body, 140)}</span>
                          </div>
                        </div>
                      {/if}

                      <div class="flex items-center justify-between gap-2 flex-wrap pt-0.5">
                        <div class="flex items-center gap-1.5">
                          <button
                            type="button"
                            class="gp-btn"
                            data-variant="ghost"
                            data-size="sm"
                            onclick={() => toggleExpandOutbox(entry.id)}
                          >
                            {isExpanded ? "Hide payload" : "Inspect payload"}
                          </button>
                          <button
                            type="button"
                            class="gp-btn"
                            data-variant="ghost"
                            data-size="sm"
                            disabled={busy}
                            onclick={() => void handleFreshPreview(entry)}
                            data-testid="sync-outbox-preview-btn"
                          >
                            Preview diff
                          </button>
                        </div>

                        <div class="flex items-center gap-2">
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            disabled={busy || entry.state === "delivering"}
                            onclick={() => void handleCancelOutbox(entry)}
                            data-testid="sync-outbox-cancel-btn"
                          >
                            Cancel
                          </button>
                          {#if entry.state === "conflict"}
                            <button
                              type="button"
                              class="gp-btn"
                              data-variant="primary"
                              data-size="sm"
                              disabled={!activeRepoPath || isPolling}
                              onclick={() => void handlePollNow()}
                              data-testid="sync-outbox-poll-conflict-btn"
                            >
                              Poll remote
                            </button>
                          {:else if entry.state === "outcome_unknown"}
                            <button
                              type="button"
                              class="gp-btn"
                              data-variant="primary"
                              data-size="sm"
                              disabled={busy || !pathForEntry(entry)}
                              onclick={() => void handleDeliverOne(entry)}
                              data-testid="sync-outbox-reconcile-btn"
                            >
                              {#if busy && busyId === entry.id}
                                <LoaderCircle size={11} class="animate-spin" />
                              {/if}
                              <span>Reconcile &amp; deliver</span>
                            </button>
                          {:else if entry.state === "pending"}
                            <button
                              type="button"
                              class="gp-btn"
                              data-variant="primary"
                              data-size="sm"
                              disabled={busy || !pathForEntry(entry)}
                              onclick={() => void handleDeliverOne(entry)}
                              data-testid="sync-outbox-deliver-btn"
                            >
                              {#if busy && busyId === entry.id}
                                <LoaderCircle size={11} class="animate-spin" />
                              {:else}
                                <Send size={11} />
                              {/if}
                              <span>Deliver</span>
                            </button>
                          {/if}
                        </div>
                      </div>
                    </article>
                  {/each}
                </section>
              {/if}
            {/each}
          {/if}
        </div>
      {/if}

      <!-- Footer Strip -->
      <footer class="sync-footer px-5 py-3 bg-background/40 shrink-0">
        <p class="text-micro text-textMuted">
          Foreground polling pauses when window is hidden. Outbound writes always require confirmation.
        </p>
      </footer>
    </div>
  </div>
{/if}

<style>
  .sync-drawer {
    width: min(560px, 100vw);
    border-inline-start: 1px solid rgb(var(--c-border) / 0.65);
  }
  .sync-header {
    border-block-end: 1px solid rgb(var(--c-border) / 0.65);
  }
  .sync-footer {
    border-block-start: 1px solid rgb(var(--c-border) / 0.65);
  }
  .diff-row {
    display: grid;
    grid-template-columns: 64px minmax(0, 1fr) auto minmax(0, 1fr);
    align-items: center;
    gap: 8px;
  }
  .diff-row-wide {
    display: grid;
    grid-template-columns: 64px minmax(0, 1fr);
    align-items: center;
    gap: 8px;
  }
  .diff-row + .diff-row,
  .diff-row + .diff-row-wide,
  .diff-row-wide + .diff-row {
    border-block-start: 1px solid rgb(var(--c-border) / 0.35);
  }
  .focused-entry {
    outline: 1px solid rgb(var(--c-accent) / 0.65);
  }
</style>
