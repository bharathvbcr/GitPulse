<script lang="ts">
  import { fade, fly } from "svelte/transition";
  import {
    AlertTriangle,
    ArrowLeftRight,
    ArrowRight,
    Check,
    ExternalLink,
    LoaderCircle,
    Lock,
    RefreshCw,
    Send,
    ShieldCheck,
    X,
  } from "@lucide/svelte";
  import {
    acceptGitHubProposal,
    cancelOutboxEntry,
    deliverOutboxEntry,
    dismissGitHubProposal,
    enqueueOutboxWrite,
    getGitHubIssueSync,
    getOutboxEntry,
    linkGitHubIssue,
    listGitHubIssueSync,
    listOutboxEntries,
    pollGitHubIssue,
    previewOutboxWrite,
    type IssueSyncLink,
    type OutboxEntry,
    type OutboxPreview,
    type SyncField,
    type SyncTrackerKind,
  } from "../../workbench/githubSync";
  import { newID } from "../../workbench/client";
  import { currentRepoPath } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { BACKDROP_IN_MS, BACKDROP_OUT_MS, backdropFade, backdropFadeOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import { openExternal } from "../../desktop/openExternal";
  import Checkbox from "../Checkbox.svelte";

  type SyncTab = "inbound" | "outbound";
  type TrackerFilter = "all" | SyncTrackerKind;

  let {
    isOpen = false,
    initialTab = "inbound",
    initialTracker = "all",
    focusTaskId = null,
    initialLinks = null,
    initialOutbox = null,
    onClose,
    onMutated,
  }: {
    isOpen?: boolean;
    initialTab?: SyncTab;
    initialTracker?: TrackerFilter;
    focusTaskId?: string | null;
    initialLinks?: IssueSyncLink[] | null;
    initialOutbox?: OutboxEntry[] | null;
    onClose?: () => void;
    onMutated?: () => void;
  } = $props();

  let tabOverride = $state<SyncTab | null>(null);
  let trackerOverride = $state<TrackerFilter | null>(null);
  const activeTab = $derived<SyncTab>(tabOverride ?? initialTab);
  const trackerFilter = $derived<TrackerFilter>(trackerOverride ?? initialTracker);

  let linksOverride = $state<IssueSyncLink[] | null>(null);
  let outboxOverride = $state<OutboxEntry[] | null>(null);
  const links = $derived(linksOverride ?? initialLinks ?? []);
  const outbox = $derived(outboxOverride ?? initialOutbox ?? []);
  let loading = $state(false);
  let pollingAll = $state(false);
  let batchBusy = $state(false);
  let busyIds = $state<Set<string>>(new Set());
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Inline outbound preview + explicit confirmation state
  let activePreviewLinkId = $state<string | null>(null);
  let activePreview = $state<OutboxPreview | null>(null);
  let previewConfirmed = $state(false);
  let previewBusy = $state(false);

  const TRACKER_LABELS: Record<SyncTrackerKind, string> = {
    github: "GitHub",
    linear: "Linear",
    jira: "Jira",
  };

  const FIELD_LABELS: Record<SyncField, string> = {
    title: "Title",
    body: "Body",
    state: "State",
    labels: "Labels",
  };

  function resolveTrackerKind(item: { tracker_kind?: SyncTrackerKind; repo_slug: string }): SyncTrackerKind {
    if (item.tracker_kind === "linear" || item.tracker_kind === "jira" || item.tracker_kind === "github") {
      return item.tracker_kind;
    }
    if (item.repo_slug.startsWith("linear/")) return "linear";
    if (item.repo_slug.startsWith("jira/")) return "jira";
    return "github";
  }

  function formatIssueRef(item: {
    tracker_kind?: SyncTrackerKind;
    external_key?: string | null;
    repo_slug: string;
    issue_number: number | null;
  }): string {
    const kind = resolveTrackerKind(item);
    if (item.external_key && item.external_key.trim()) {
      return item.external_key.trim();
    }
    if (kind === "github" && item.issue_number !== null) {
      return `${item.repo_slug} #${item.issue_number}`;
    }
    return item.issue_number !== null ? `${item.repo_slug} #${item.issue_number}` : item.repo_slug;
  }

  function linkTitle(link: IssueSyncLink): string {
    return (
      link.pending_proposal?.remote.title ||
      link.last_seen?.title ||
      formatIssueRef(link)
    );
  }

  function setBusy(id: string, busy: boolean) {
    const next = new Set(busyIds);
    if (busy) next.add(id);
    else next.delete(id);
    busyIds = next;
  }

  function matchesTracker(item: { tracker_kind?: SyncTrackerKind; repo_slug: string }): boolean {
    if (trackerFilter === "all") return true;
    return resolveTrackerKind(item) === trackerFilter;
  }

  const activeTrackerCount = $derived.by(() => {
    const seen = new Set<SyncTrackerKind>();
    for (const item of links) seen.add(resolveTrackerKind(item));
    for (const entry of outbox) seen.add(resolveTrackerKind(entry));
    return Math.max(seen.size, 3);
  });

  const filteredLinks = $derived(links.filter(matchesTracker));
  const pendingProposalLinks = $derived(filteredLinks.filter((link) => link.pending_proposal !== null));
  const safeProposalLinks = $derived(
    pendingProposalLinks.filter(
      (link) =>
        (link.pending_proposal?.applicable_fields.length ?? 0) > 0 &&
        (link.pending_proposal?.conflicting_fields.length ?? 0) === 0,
    ),
  );
  const idleLinkedIssues = $derived(filteredLinks.filter((link) => link.pending_proposal === null));

  const filteredOutbox = $derived(outbox.filter(matchesTracker));
  const attentionOutbox = $derived(
    filteredOutbox.filter((entry) => entry.state === "conflict" || entry.state === "outcome_unknown"),
  );
  const deliverableOutbox = $derived(
    filteredOutbox.filter((entry) => entry.state === "pending" && entry.confirmed && entry.outbound_opt_in),
  );

  const totalPendingProposals = $derived(links.filter((link) => link.pending_proposal !== null).length);
  const totalActiveOutbox = $derived(
    outbox.filter((entry) => entry.state !== "delivered" && entry.state !== "cancelled").length,
  );

  $effect(() => {
    if (isOpen) {
      tabOverride = null;
      trackerOverride = null;
      if (initialLinks !== null || initialOutbox !== null) {
        linksOverride = initialLinks ? [...initialLinks] : [];
        outboxOverride = initialOutbox ? [...initialOutbox] : [];
      } else {
        void loadAll();
      }
    }
  });

  async function loadAll() {
    loading = true;
    error = null;
    try {
      const [syncPage, outboxPage] = await Promise.all([
        listGitHubIssueSync({ limit: 100 }),
        listOutboxEntries({ limit: 100 }),
      ]);
      linksOverride = syncPage.items;
      outboxOverride = outboxPage.items;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  function replaceLink(updated: IssueSyncLink) {
    const current = links;
    const idx = current.findIndex((item) => item.id === updated.id);
    if (idx >= 0) {
      linksOverride = [...current.slice(0, idx), updated, ...current.slice(idx + 1)];
    } else {
      linksOverride = [updated, ...current];
    }
  }

  function replaceOutbox(updated: OutboxEntry) {
    const current = outbox;
    const idx = current.findIndex((item) => item.id === updated.id);
    if (idx >= 0) {
      outboxOverride = [...current.slice(0, idx), updated, ...current.slice(idx + 1)];
    } else {
      outboxOverride = [updated, ...current];
    }
  }

  async function handlePollAll() {
    const targets = filteredLinks;
    if (targets.length === 0) {
      await loadAll();
      return;
    }
    pollingAll = true;
    error = null;
    notice = null;
    let polled = 0;
    let failed = 0;
    try {
      for (const link of targets) {
        try {
          const updated = await pollGitHubIssue({
            id: link.id,
            repo_path: $currentRepoPath ?? undefined,
          });
          replaceLink(updated);
          polled += 1;
        } catch {
          failed += 1;
        }
      }
      notice = failed > 0
        ? `Polled ${polled} linked ${polled === 1 ? "issue" : "issues"} (${failed} failed).`
        : `Polled ${polled} linked ${polled === 1 ? "issue" : "issues"}.`;
      onMutated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      pollingAll = false;
    }
  }

  async function handlePollSingle(link: IssueSyncLink) {
    setBusy(link.id, true);
    error = null;
    notice = null;
    try {
      const updated = await pollGitHubIssue({
        id: link.id,
        repo_path: $currentRepoPath ?? undefined,
      });
      replaceLink(updated);
      notice = updated.pending_proposal
        ? `Found remote changes on ${formatIssueRef(updated)}.`
        : `${formatIssueRef(updated)} is up to date.`;
      onMutated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      setBusy(link.id, false);
    }
  }

  async function handleRefreshLink(link: IssueSyncLink) {
    setBusy(link.id, true);
    error = null;
    try {
      const fresh = await getGitHubIssueSync({ id: link.id });
      replaceLink(fresh);
    } catch (err) {
      error = formatError(err);
    } finally {
      setBusy(link.id, false);
    }
  }

  async function handleAcceptProposal(link: IssueSyncLink) {
    const proposal = link.pending_proposal;
    if (!proposal) return;
    setBusy(link.id, true);
    error = null;
    notice = null;
    try {
      const updated = await acceptGitHubProposal({
        id: link.id,
        expected_revision: link.revision,
        fields: proposal.applicable_fields.length > 0 ? proposal.applicable_fields : undefined,
      });
      replaceLink(updated);
      notice = `Accepted remote changes for ${formatIssueRef(updated)}.`;
      onMutated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      setBusy(link.id, false);
    }
  }

  async function handleDismissProposal(link: IssueSyncLink) {
    setBusy(link.id, true);
    error = null;
    notice = null;
    try {
      const updated = await dismissGitHubProposal({
        id: link.id,
        expected_revision: link.revision,
      });
      replaceLink(updated);
      notice = `Dismissed proposal for ${formatIssueRef(updated)}.`;
      onMutated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      setBusy(link.id, false);
    }
  }

  async function handleAcceptAllSafe() {
    if (safeProposalLinks.length === 0) return;
    batchBusy = true;
    error = null;
    notice = null;
    let accepted = 0;
    try {
      for (const link of safeProposalLinks) {
        const proposal = link.pending_proposal;
        if (!proposal) continue;
        const updated = await acceptGitHubProposal({
          id: link.id,
          expected_revision: link.revision,
          fields: proposal.applicable_fields,
        });
        replaceLink(updated);
        accepted += 1;
      }
      notice = `Accepted ${accepted} safe ${accepted === 1 ? "proposal" : "proposals"}.`;
      onMutated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      batchBusy = false;
    }
  }

  async function handleToggleOutboundOptIn(link: IssueSyncLink) {
    setBusy(link.id, true);
    error = null;
    notice = null;
    try {
      const nextOptIn = !link.outbound_opt_in;
      const updated = await linkGitHubIssue({
        id: link.id,
        expected_revision: link.revision,
        task_id: link.task_id,
        tracker_kind: resolveTrackerKind(link),
        external_key: link.external_key ?? undefined,
        external_id: link.external_id ?? undefined,
        site_base_url: link.site_base_url ?? undefined,
        outbox_seed: link.outbox_seed ?? undefined,
        repo_slug: link.repo_slug,
        issue_number: link.issue_number,
        issue_url: link.issue_url ?? undefined,
        outbound_opt_in: nextOptIn,
        last_seen: link.last_seen ?? undefined,
      });
      replaceLink(updated);
      notice = nextOptIn
        ? `Enabled outbound opt-in for ${formatIssueRef(updated)}. Writes still require confirmation.`
        : `Disabled outbound opt-in for ${formatIssueRef(updated)}.`;
      onMutated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      setBusy(link.id, false);
    }
  }

  async function handlePreviewOutbound(link: IssueSyncLink) {
    previewBusy = true;
    activePreviewLinkId = link.id;
    activePreview = null;
    previewConfirmed = false;
    error = null;
    try {
      activePreview = await previewOutboxWrite({
        task_id: link.task_id,
        op: "update_issue",
        repo_slug: link.repo_slug,
      });
    } catch (err) {
      error = formatError(err);
      activePreviewLinkId = null;
    } finally {
      previewBusy = false;
    }
  }

  async function handleEnqueuePreview(link: IssueSyncLink) {
    if (!activePreview || !previewConfirmed) return;
    previewBusy = true;
    error = null;
    notice = null;
    try {
      const entry = await enqueueOutboxWrite({
        task_id: link.task_id,
        op: activePreview.op,
        repo_slug: activePreview.repo_slug,
        fields: activePreview.payload.fields,
        outbound_opt_in: true,
        confirmed: true,
        confirm_payload_digest: activePreview.payload_digest,
        idempotency_key: `${link.task_id}:${activePreview.payload_digest.slice(0, 12)}:${newID().slice(0, 8)}`,
      });
      replaceOutbox(entry);
      activePreview = null;
      activePreviewLinkId = null;
      previewConfirmed = false;
      tabOverride = "outbound";
      notice = `Queued outbound update for ${formatIssueRef(link)}.`;
      onMutated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      previewBusy = false;
    }
  }

  async function handleDeliverEntry(entry: OutboxEntry) {
    setBusy(entry.id, true);
    error = null;
    notice = null;
    try {
      const updated = await deliverOutboxEntry({
        id: entry.id,
        repo_path: $currentRepoPath ?? undefined,
      });
      replaceOutbox(updated);
      notice =
        updated.state === "delivered"
          ? `Delivered outbound update to ${formatIssueRef(updated)}.`
          : `Delivery state for ${formatIssueRef(updated)}: ${outboxStateLabel(updated.state)}.`;
      onMutated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      setBusy(entry.id, false);
    }
  }

  async function handleDeliverAllConfirmed() {
    if (deliverableOutbox.length === 0) return;
    batchBusy = true;
    error = null;
    notice = null;
    let delivered = 0;
    try {
      for (const entry of deliverableOutbox) {
        const updated = await deliverOutboxEntry({
          id: entry.id,
          repo_path: $currentRepoPath ?? undefined,
        });
        replaceOutbox(updated);
        if (updated.state === "delivered") delivered += 1;
      }
      notice = `Delivered ${delivered} confirmed outbound ${delivered === 1 ? "write" : "writes"}.`;
      onMutated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      batchBusy = false;
    }
  }

  async function handleCancelEntry(entry: OutboxEntry) {
    setBusy(entry.id, true);
    error = null;
    notice = null;
    try {
      const updated = await cancelOutboxEntry({
        id: entry.id,
        expected_revision: entry.revision,
        reason: "Cancelled by user in Issue Sync drawer",
      });
      replaceOutbox(updated);
      notice = `Cancelled outbound write for ${formatIssueRef(updated)}.`;
      onMutated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      setBusy(entry.id, false);
    }
  }

  async function handleRefreshOutboxEntry(entry: OutboxEntry) {
    setBusy(entry.id, true);
    error = null;
    try {
      const fresh = await getOutboxEntry(entry.id);
      replaceOutbox(fresh);
    } catch (err) {
      error = formatError(err);
    } finally {
      setBusy(entry.id, false);
    }
  }

  function outboxStateLabel(state: OutboxEntry["state"]): string {
    switch (state) {
      case "pending":
        return "Pending";
      case "delivering":
        return "Delivering";
      case "delivered":
        return "Delivered";
      case "outcome_unknown":
        return "Outcome unknown";
      case "conflict":
        return "Conflict";
      case "failed":
        return "Failed";
      case "cancelled":
        return "Cancelled";
    }
  }

  function outboxStateClass(state: OutboxEntry["state"]): string {
    switch (state) {
      case "delivered":
        return "text-success bg-success/10";
      case "conflict":
      case "outcome_unknown":
        return "text-warning bg-warning/15";
      case "failed":
        return "text-danger bg-danger/10";
      case "delivering":
        return "text-accent bg-accent/10";
      default:
        return "text-muted bg-surface-alt";
    }
  }

  function formatConflictSummary(details: Record<string, unknown>, side: "local" | "remote"): string {
    const parts: string[] = [];
    for (const [field, value] of Object.entries(details)) {
      if (value && typeof value === "object" && !Array.isArray(value)) {
        const record = value as Record<string, unknown>;
        const picked = record[side] ?? record[side === "local" ? "ours" : "theirs"] ?? record[side === "local" ? "current" : "remote"];
        if (picked !== undefined && picked !== null && String(picked).trim()) {
          parts.push(`${field}: ${Array.isArray(picked) ? picked.join(", ") : String(picked)}`);
          continue;
        }
      }
      if (side === "remote" && value !== undefined && value !== null && typeof value !== "object") {
        parts.push(`${field}: ${String(value)}`);
      }
    }
    return parts.join(" · ");
  }

  function localSummaryForEntry(entry: OutboxEntry): string {
    if (entry.conflict) {
      const fromDetails = formatConflictSummary(entry.conflict.details, "local");
      if (fromDetails) return fromDetails;
    }
    const parts: string[] = [];
    if (entry.payload.state) parts.push(`State: ${entry.payload.state}`);
    if (entry.payload.labels.length > 0) parts.push(`Labels: ${entry.payload.labels.join(", ")}`);
    if (parts.length === 0) parts.push(`Title: ${entry.payload.title}`);
    return parts.join(" · ");
  }

  function remoteSummaryForEntry(entry: OutboxEntry): string {
    if (entry.conflict) {
      const fromDetails = formatConflictSummary(entry.conflict.details, "remote");
      if (fromDetails) return fromDetails;
      const remote = entry.conflict.remote;
      const parts: string[] = [];
      if (remote.state) parts.push(`State: ${remote.state}`);
      if (remote.labels.length > 0) parts.push(`Labels: ${remote.labels.join(", ")}`);
      if (parts.length === 0) parts.push(`Title: ${remote.title}`);
      return parts.join(" · ");
    }
    return "Remote snapshot changed before delivery.";
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose?.();
    }
  }
</script>

{#if isOpen}
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="gp-scrim fixed inset-0 flex justify-end bg-black/50"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    onclick={(event) => {
      if (event.target === event.currentTarget) onClose?.();
    }}
    onkeydown={handleKeydown}
    role="dialog"
    aria-modal="true"
    aria-label="Issue Sync"
    data-testid="tracker-sync-drawer"
    tabindex="-1"
  >
    <aside
      class="sync-drawer bg-surface flex h-full w-full max-w-2xl flex-col overflow-hidden shadow-2xl"
      use:trapFocus
      in:fly={{ x: 28, duration: BACKDROP_IN_MS }}
      out:fly={{ x: 28, duration: BACKDROP_OUT_MS }}
    >
      <!-- Header -->
      <header class="sync-header flex items-center justify-between gap-3 px-5 py-3.5">
        <div class="flex min-w-0 items-center gap-2.5">
          <ArrowLeftRight size={16} class="text-accent shrink-0" />
          <h2 class="text-sm font-semibold text-text">Issue Sync</h2>
          <span class="gp-chip text-xs text-muted" data-testid="sync-tracker-count">
            {activeTrackerCount} {activeTrackerCount === 1 ? "tracker" : "trackers"}
          </span>
        </div>
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="gp-btn text-xs"
            data-testid="sync-poll-all-btn"
            disabled={pollingAll || loading}
            onclick={handlePollAll}
          >
            {#if pollingAll}
              <LoaderCircle size={13} class="animate-spin" />
              Polling…
            {:else}
              <RefreshCw size={13} />
              Poll all
            {/if}
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Close Issue Sync drawer"
            data-testid="sync-drawer-close"
            onclick={() => onClose?.()}
          >
            <X size={16} />
          </button>
        </div>
      </header>

      <div class="gp-separator" aria-hidden="true"></div>

      <!-- Tabs & Tracker Filter Bar -->
      <div class="sync-subbar flex flex-wrap items-center justify-between gap-3 px-5 py-2.5">
        <div class="flex items-center gap-4" role="tablist" aria-label="Sync views">
          <button
            type="button"
            role="tab"
            class="sync-view-switch text-xs font-medium"
            class:is-active={activeTab === "inbound"}
            aria-selected={activeTab === "inbound"}
            data-testid="sync-tab-inbound"
            onclick={() => (tabOverride = "inbound")}
          >
            Inbound proposals ({totalPendingProposals})
          </button>
          <button
            type="button"
            role="tab"
            class="sync-view-switch text-xs font-medium"
            class:is-active={activeTab === "outbound"}
            aria-selected={activeTab === "outbound"}
            data-testid="sync-tab-outbound"
            onclick={() => (tabOverride = "outbound")}
          >
            Outbound queue ({totalActiveOutbox})
          </button>
        </div>

        <div class="gp-segmented" role="group" aria-label="Filter by tracker">
          {#each [["all", "All"], ["github", "GitHub"], ["linear", "Linear"], ["jira", "Jira"]] as [value, label]}
            <button
              type="button"
              class="gp-seg-btn text-xs"
              data-active={trackerFilter === value}
              aria-pressed={trackerFilter === value}
              data-testid="sync-filter-{value}"
              onclick={() => (trackerOverride = value as TrackerFilter)}
            >
              {label}
            </button>
          {/each}
        </div>
      </div>

      <div class="gp-separator" aria-hidden="true"></div>

      <!-- Body -->
      <div class="sync-body flex-1 space-y-3 overflow-y-auto px-5 py-4">
        {#if error}
          <div class="gp-card bg-danger/10 text-danger flex items-center justify-between gap-2 px-3 py-2 text-xs" role="alert">
            <span>{error}</span>
            <button type="button" class="gp-icon-btn" aria-label="Dismiss error" onclick={() => (error = null)}>
              <X size={13} />
            </button>
          </div>
        {/if}

        {#if notice}
          <div class="gp-card bg-accent/10 text-accent flex items-center justify-between gap-2 px-3 py-2 text-xs" role="status">
            <span>{notice}</span>
            <button type="button" class="gp-icon-btn" aria-label="Dismiss notice" onclick={() => (notice = null)}>
              <X size={13} />
            </button>
          </div>
        {/if}

        {#if loading && links.length === 0 && outbox.length === 0}
          <div class="flex items-center justify-center gap-2 py-12 text-xs text-muted">
            <LoaderCircle size={15} class="animate-spin" />
            Loading tracker sync state…
          </div>
        {:else if activeTab === "inbound"}
          {#if pendingProposalLinks.length === 0 && attentionOutbox.length === 0 && idleLinkedIssues.length === 0}
            <div class="gp-card bg-surface-alt flex flex-col items-center justify-center gap-2 px-6 py-10 text-center">
              <ArrowLeftRight size={20} class="text-muted" />
              <p class="text-sm font-medium text-text">No synced issues yet</p>
              <p class="max-w-sm text-xs text-muted">
                Import issues from GitHub, Linear, or Jira to track inbound remote changes and review opt-in outbound updates here.
              </p>
            </div>
          {:else}
            <!-- Pending inbound proposals -->
            {#each pendingProposalLinks as link (link.id)}
              {@const kind = resolveTrackerKind(link)}
              {@const proposal = link.pending_proposal}
              {@const isBusy = busyIds.has(link.id)}
              {@const hasConflict = (proposal?.conflicting_fields.length ?? 0) > 0}
              <article
                class="gp-card sync-card bg-surface-alt space-y-2.5 p-3.5"
                class:is-focused={focusTaskId !== null && link.task_id === focusTaskId}
                class:is-conflict={hasConflict}
                data-testid="sync-proposal-card"
              >
                <div class="flex items-start justify-between gap-3">
                  <div class="min-w-0 flex-1 space-y-1">
                    <div class="flex flex-wrap items-center gap-2">
                      <span class="gp-chip sync-tracker-badge text-xs" data-tracker={kind}>
                        <span class="sync-dot" data-tracker={kind} aria-hidden="true"></span>
                        {TRACKER_LABELS[kind]}
                      </span>
                      <span class="font-mono text-xs text-muted">{formatIssueRef(link)}</span>
                      <span class="text-xs text-muted" aria-hidden="true">·</span>
                      <span class="truncate text-xs font-medium text-text">{linkTitle(link)}</span>
                      {#if hasConflict}
                        <span class="gp-chip bg-warning/15 text-warning text-xs">Conflict</span>
                      {/if}
                    </div>

                    {#if proposal}
                      <div class="flex flex-wrap items-center gap-1.5 pt-0.5">
                        {#each proposal.applicable_fields as field}
                          <span class="gp-chip bg-accent/10 text-accent text-xs">{FIELD_LABELS[field]}</span>
                        {/each}

                        {#if proposal.changed_fields.includes("state") && link.last_seen && link.last_seen.state !== proposal.remote.state}
                          <span class="inline-flex items-center gap-1.5 text-xs">
                            <span class="gp-chip bg-surface text-muted text-xs">{link.last_seen.state}</span>
                            <ArrowRight size={11} class="text-muted" />
                            <span class="gp-chip bg-success/10 text-success text-xs">{proposal.remote.state}</span>
                          </span>
                        {/if}

                        {#each proposal.locked_skipped as lockedField}
                          <span class="inline-flex items-center gap-1 text-xs text-muted">
                            <Lock size={11} />
                            {FIELD_LABELS[lockedField]} locked
                          </span>
                        {/each}
                      </div>
                    {/if}
                  </div>

                  <div class="flex shrink-0 items-center gap-1.5">
                    <button
                      type="button"
                      class="gp-btn gp-btn-primary text-xs"
                      data-testid="sync-accept-btn"
                      disabled={isBusy || !proposal || proposal.applicable_fields.length === 0}
                      onclick={() => handleAcceptProposal(link)}
                    >
                      {#if isBusy}
                        <LoaderCircle size={12} class="animate-spin" />
                      {/if}
                      Accept
                    </button>
                    <button
                      type="button"
                      class="gp-btn text-xs"
                      data-testid="sync-dismiss-btn"
                      disabled={isBusy}
                      onclick={() => handleDismissProposal(link)}
                    >
                      Dismiss
                    </button>
                    <button
                      type="button"
                      class="gp-icon-btn"
                      title="Refresh link details"
                      aria-label="Refresh link details"
                      disabled={isBusy}
                      onclick={() => handleRefreshLink(link)}
                    >
                      <RefreshCw size={12} />
                    </button>
                  </div>
                </div>

                {#if hasConflict && proposal}
                  <div class="sync-diff-grid grid grid-cols-1 gap-2 sm:grid-cols-2">
                    <div class="gp-card bg-bg space-y-1 p-2.5 text-xs">
                      <div class="font-medium text-muted">Local</div>
                      <div class="font-mono text-text">
                        {formatConflictSummary(proposal.conflicts, "local") || (link.last_seen ? `State: ${link.last_seen.state} · ${link.last_seen.title}` : "Local edits diverged")}
                      </div>
                    </div>
                    <div class="gp-card bg-bg sync-remote-pane space-y-1 p-2.5 text-xs">
                      <div class="font-medium text-warning">Remote</div>
                      <div class="font-mono text-text">
                        {formatConflictSummary(proposal.conflicts, "remote") || `State: ${proposal.remote.state} · ${proposal.remote.title}`}
                      </div>
                    </div>
                  </div>
                {/if}
              </article>
            {/each}

            <!-- Unresolved outbound conflicts surfaced inline for triage -->
            {#each attentionOutbox as entry (entry.id)}
              {@const kind = resolveTrackerKind(entry)}
              {@const isBusy = busyIds.has(entry.id)}
              <article
                class="gp-card sync-card is-conflict bg-surface-alt space-y-2.5 p-3.5"
                data-testid="sync-conflict-card"
              >
                <div class="flex items-start justify-between gap-3">
                  <div class="flex min-w-0 flex-wrap items-center gap-2">
                    <span class="gp-chip sync-tracker-badge text-xs" data-tracker={kind}>
                      <span class="sync-dot" data-tracker={kind} aria-hidden="true"></span>
                      {TRACKER_LABELS[kind]}
                    </span>
                    <span class="font-mono text-xs text-muted">{formatIssueRef(entry)}</span>
                    <span class="text-xs text-muted" aria-hidden="true">·</span>
                    <span class="truncate text-xs font-medium text-text">{entry.payload.title}</span>
                    <span class="gp-chip text-xs {outboxStateClass(entry.state)}">
                      {outboxStateLabel(entry.state)}
                    </span>
                  </div>
                  <div class="flex shrink-0 items-center gap-1.5">
                    <button
                      type="button"
                      class="gp-btn text-xs"
                      data-testid="sync-conflict-retry-btn"
                      disabled={isBusy}
                      onclick={() => handleDeliverEntry(entry)}
                    >
                      Try again
                    </button>
                    <button
                      type="button"
                      class="gp-btn text-xs"
                      data-testid="sync-conflict-cancel-btn"
                      disabled={isBusy}
                      onclick={() => handleCancelEntry(entry)}
                    >
                      Cancel
                    </button>
                  </div>
                </div>

                <div class="sync-diff-grid grid grid-cols-1 gap-2 sm:grid-cols-2">
                  <div class="gp-card bg-bg space-y-1 p-2.5 text-xs">
                    <div class="font-medium text-muted">Local</div>
                    <div class="font-mono text-text">{localSummaryForEntry(entry)}</div>
                  </div>
                  <div class="gp-card bg-bg sync-remote-pane space-y-1 p-2.5 text-xs">
                    <div class="font-medium text-warning">Remote</div>
                    <div class="font-mono text-text">{remoteSummaryForEntry(entry)}</div>
                  </div>
                </div>
              </article>
            {/each}

            <!-- Linked issues without pending proposals (poll, opt-in, preview outbound write) -->
            {#if idleLinkedIssues.length > 0}
              <section class="space-y-2 pt-1" aria-label="Linked issues">
                <div class="flex items-center justify-between">
                  <h3 class="text-xs font-medium text-muted">
                    Linked issues ({idleLinkedIssues.length})
                  </h3>
                </div>
                {#each idleLinkedIssues as link (link.id)}
                  {@const kind = resolveTrackerKind(link)}
                  {@const isBusy = busyIds.has(link.id)}
                  <div
                    class="gp-card bg-surface-alt space-y-2.5 p-3"
                    class:is-focused={focusTaskId !== null && link.task_id === focusTaskId}
                    data-testid="sync-linked-card"
                  >
                    <div class="flex items-center justify-between gap-2">
                      <div class="flex min-w-0 flex-wrap items-center gap-2">
                        <span class="gp-chip sync-tracker-badge text-xs" data-tracker={kind}>
                          <span class="sync-dot" data-tracker={kind} aria-hidden="true"></span>
                          {TRACKER_LABELS[kind]}
                        </span>
                        <span class="font-mono text-xs text-muted">{formatIssueRef(link)}</span>
                        <span class="truncate text-xs text-text">{linkTitle(link)}</span>
                        {#if link.issue_url}
                          <button
                            type="button"
                            class="gp-icon-btn"
                            title="Open in tracker"
                            aria-label="Open in tracker"
                            onclick={() => void openExternal(link.issue_url!)}
                          >
                            <ExternalLink size={11} />
                          </button>
                        {/if}
                      </div>

                      <div class="flex shrink-0 items-center gap-1.5">
                        <button
                          type="button"
                          class="gp-btn text-xs"
                          disabled={isBusy}
                          onclick={() => handlePollSingle(link)}
                        >
                          <RefreshCw size={11} />
                          Poll
                        </button>
                        <button
                          type="button"
                          class="gp-btn text-xs"
                          data-testid="sync-optin-btn"
                          aria-pressed={link.outbound_opt_in}
                          disabled={isBusy}
                          onclick={() => handleToggleOutboundOptIn(link)}
                        >
                          {link.outbound_opt_in ? "Outbound on" : "Enable outbound"}
                        </button>
                        <button
                          type="button"
                          class="gp-btn text-xs"
                          data-testid="sync-preview-write-btn"
                          disabled={isBusy || !link.outbound_opt_in}
                          title={link.outbound_opt_in ? "Preview outbound update before queuing" : "Enable outbound opt-in first"}
                          onclick={() => handlePreviewOutbound(link)}
                        >
                          <Send size={11} />
                          Preview write
                        </button>
                      </div>
                    </div>

                    {#if activePreviewLinkId === link.id}
                      <div class="gp-card bg-bg space-y-2.5 p-3 text-xs" data-testid="sync-outbox-preview">
                        {#if previewBusy && !activePreview}
                          <div class="flex items-center gap-2 text-muted">
                            <LoaderCircle size={13} class="animate-spin" />
                            Computing outbound payload digest…
                          </div>
                        {:else if activePreview}
                          <div class="flex items-center justify-between gap-2">
                            <span class="font-medium text-text">Outbound preview ({activePreview.op})</span>
                            <span class="font-mono text-muted">
                              Digest: {activePreview.payload_digest.slice(0, 16)}
                            </span>
                          </div>
                          <div class="flex flex-wrap items-center gap-1.5">
                            {#each activePreview.payload.fields as field}
                              <span class="gp-chip bg-accent/10 text-accent text-xs">{FIELD_LABELS[field]}</span>
                            {/each}
                            <span class="text-muted">Target: {formatIssueRef(activePreview)}</span>
                          </div>
                          {#if Object.keys(activePreview.conflicts).length > 0}
                            <div class="flex items-center gap-1.5 text-warning">
                              <AlertTriangle size={13} />
                              Remote changes conflict with local fields; review before queuing.
                            </div>
                          {/if}
                          <label class="flex items-center gap-2 text-text">
                            <Checkbox bind:checked={previewConfirmed} />
                            <span>Confirm pushing these fields to {TRACKER_LABELS[kind]}</span>
                          </label>
                          <div class="flex items-center justify-end gap-2">
                            <button
                              type="button"
                              class="gp-btn text-xs"
                              onclick={() => {
                                activePreviewLinkId = null;
                                activePreview = null;
                                previewConfirmed = false;
                              }}
                            >
                              Cancel
                            </button>
                            <button
                              type="button"
                              class="gp-btn gp-btn-primary text-xs"
                              data-testid="sync-enqueue-btn"
                              disabled={!previewConfirmed || previewBusy || !activePreview.can_enqueue}
                              onclick={() => handleEnqueuePreview(link)}
                            >
                              <Check size={12} />
                              Queue outbound write
                            </button>
                          </div>
                        {/if}
                      </div>
                    {/if}
                  </div>
                {/each}
              </section>
            {/if}
          {/if}
        {:else}
          <!-- Outbound queue tab -->
          {#if filteredOutbox.length === 0}
            <div class="gp-card bg-surface-alt flex flex-col items-center justify-center gap-2 px-6 py-10 text-center">
              <Send size={20} class="text-muted" />
              <p class="text-sm font-medium text-text">Outbound queue is empty</p>
              <p class="max-w-sm text-xs text-muted">
                Outbound writes default to opt-out. Enable outbound sync on a linked issue and confirm a payload preview to queue a write.
              </p>
            </div>
          {:else}
            {#each filteredOutbox as entry (entry.id)}
              {@const kind = resolveTrackerKind(entry)}
              {@const isBusy = busyIds.has(entry.id)}
              {@const canDeliver = entry.state === "pending" || entry.state === "failed" || entry.state === "conflict" || entry.state === "outcome_unknown"}
              {@const canCancel = entry.state !== "delivered" && entry.state !== "cancelled"}
              <article
                class="gp-card sync-card bg-surface-alt space-y-2.5 p-3.5"
                class:is-conflict={entry.state === "conflict" || entry.state === "outcome_unknown"}
                data-testid="sync-outbox-card"
              >
                <div class="flex items-start justify-between gap-3">
                  <div class="min-w-0 flex-1 space-y-1">
                    <div class="flex flex-wrap items-center gap-2">
                      <span class="gp-chip sync-tracker-badge text-xs" data-tracker={kind}>
                        <span class="sync-dot" data-tracker={kind} aria-hidden="true"></span>
                        {TRACKER_LABELS[kind]}
                      </span>
                      <span class="font-mono text-xs text-muted">{formatIssueRef(entry)}</span>
                      <span class="text-xs text-muted" aria-hidden="true">·</span>
                      <span class="truncate text-xs font-medium text-text">{entry.payload.title}</span>
                      <span class="gp-chip text-xs {outboxStateClass(entry.state)}">
                        {outboxStateLabel(entry.state)}
                      </span>
                    </div>

                    <div class="flex flex-wrap items-center gap-2 text-xs text-muted">
                      {#each entry.payload.fields as field}
                        <span class="gp-chip bg-surface text-muted text-xs">{FIELD_LABELS[field]}</span>
                      {/each}
                      <span class="font-mono">Digest {entry.payload_digest.slice(0, 10)}</span>
                      <span>Runs {entry.attempts}/{entry.max_attempts}</span>
                    </div>
                  </div>

                  <div class="flex shrink-0 items-center gap-1.5">
                    {#if canDeliver}
                      <button
                        type="button"
                        class="gp-btn gp-btn-primary text-xs"
                        data-testid="sync-deliver-btn"
                        disabled={isBusy}
                        onclick={() => handleDeliverEntry(entry)}
                      >
                        {#if isBusy}
                          <LoaderCircle size={12} class="animate-spin" />
                        {/if}
                        {entry.state === "pending" ? "Deliver" : "Try again"}
                      </button>
                    {/if}
                    {#if canCancel}
                      <button
                        type="button"
                        class="gp-btn text-xs"
                        data-testid="sync-cancel-outbox-btn"
                        disabled={isBusy}
                        onclick={() => handleCancelEntry(entry)}
                      >
                        Cancel
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="gp-icon-btn"
                      title="Refresh outbox entry"
                      aria-label="Refresh outbox entry"
                      disabled={isBusy}
                      onclick={() => handleRefreshOutboxEntry(entry)}
                    >
                      <RefreshCw size={12} />
                    </button>
                  </div>
                </div>

                {#if entry.state === "conflict" || entry.conflict}
                  <div class="sync-diff-grid grid grid-cols-1 gap-2 sm:grid-cols-2">
                    <div class="gp-card bg-bg space-y-1 p-2.5 text-xs">
                      <div class="font-medium text-muted">Local</div>
                      <div class="font-mono text-text">{localSummaryForEntry(entry)}</div>
                    </div>
                    <div class="gp-card bg-bg sync-remote-pane space-y-1 p-2.5 text-xs">
                      <div class="font-medium text-warning">Remote</div>
                      <div class="font-mono text-text">{remoteSummaryForEntry(entry)}</div>
                    </div>
                  </div>
                {/if}

                {#if entry.state === "outcome_unknown"}
                  <div class="gp-card bg-warning/10 text-warning flex items-center gap-2 px-3 py-2 text-xs">
                    <AlertTriangle size={13} class="shrink-0" />
                    <span>
                      Delivery was interrupted before confirmation. Use Try again to reconcile with the remote tracker using the idempotency marker.
                    </span>
                  </div>
                {/if}

                {#if entry.last_error}
                  <p class="text-xs text-danger">{entry.last_error}</p>
                {/if}
              </article>
            {/each}
          {/if}
        {/if}
      </div>

      <div class="gp-separator" aria-hidden="true"></div>

      <!-- Footer -->
      <footer class="sync-footer flex items-center justify-between gap-3 px-5 py-3">
        <div class="flex items-center gap-2 text-xs text-muted">
          <ShieldCheck size={14} class="shrink-0 text-muted" />
          <span>Outbound writes require explicit confirmation</span>
        </div>

        {#if activeTab === "inbound"}
          <button
            type="button"
            class="gp-btn gp-btn-primary text-xs"
            data-testid="sync-accept-all-safe-btn"
            disabled={batchBusy || safeProposalLinks.length === 0}
            onclick={handleAcceptAllSafe}
          >
            {#if batchBusy}
              <LoaderCircle size={12} class="animate-spin" />
              Accepting…
            {:else}
              Accept all safe proposals
            {/if}
          </button>
        {:else}
          <button
            type="button"
            class="gp-btn gp-btn-primary text-xs"
            data-testid="sync-deliver-confirmed-btn"
            disabled={batchBusy || deliverableOutbox.length === 0}
            onclick={handleDeliverAllConfirmed}
          >
            {#if batchBusy}
              <LoaderCircle size={12} class="animate-spin" />
              Delivering…
            {:else}
              Deliver confirmed ({deliverableOutbox.length})
            {/if}
          </button>
        {/if}
      </footer>
    </aside>
  </div>
{/if}

<style>
  .sync-view-switch {
    position: relative;
    padding: 4px 0 8px;
    color: rgb(var(--c-muted));
    background: transparent;
    border: 0;
    cursor: pointer;
  }

  .sync-view-switch:hover {
    color: rgb(var(--c-text));
  }

  .sync-view-switch.is-active {
    color: rgb(var(--c-accent));
  }

  .sync-view-switch.is-active::after {
    content: "";
    position: absolute;
    right: 0;
    bottom: 0;
    left: 0;
    height: 2px;
    background: rgb(var(--c-accent));
  }

  .sync-dot {
    display: inline-block;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: rgb(var(--c-text));
  }

  .sync-dot[data-tracker="linear"] {
    background: rgb(var(--c-accent));
  }

  .sync-dot[data-tracker="jira"] {
    background: rgb(var(--c-info, var(--c-accent)));
  }

  .sync-card.is-conflict {
    box-shadow: inset 0 0 0 1px rgb(var(--c-warning) / 0.35);
  }

  .sync-card.is-focused {
    box-shadow: inset 0 0 0 1px rgb(var(--c-accent) / 0.65);
  }

  .sync-remote-pane {
    box-shadow: inset 0 0 0 1px rgb(var(--c-warning) / 0.35);
  }
</style>
