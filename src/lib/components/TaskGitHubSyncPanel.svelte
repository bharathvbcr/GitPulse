<script lang="ts">
  import { Check, ExternalLink, GitCommitHorizontal, Link2, RefreshCw, Send, X } from "@lucide/svelte";
  import {
    acceptGitHubProposal,
    cancelOutboxEntry,
    deliverOutboxEntry,
    dismissGitHubProposal,
    enqueueOutboxWrite,
    getGitHubIssueSync,
    linkGitHubIssue,
    listOutboxEntries,
    pollGitHubIssue,
    previewOutboxWrite,
    type IssueSyncLink,
    type OutboxEntry,
    type OutboxPreview,
  } from "../workbench/githubSync";
  import { openExternal } from "../desktop/openExternal";
  import { formatError } from "../ui/formatError";
  import Checkbox from "./Checkbox.svelte";

  let {
    taskId,
    taskRevision,
    repositoryPath = "",
    onTaskUpdated,
  }: {
    taskId: string;
    taskRevision: number;
    repositoryPath?: string;
    onTaskUpdated?: () => void;
  } = $props();

  let link = $state<IssueSyncLink | null>(null);
  let outboxItems = $state<OutboxEntry[]>([]);
  let preview = $state<OutboxPreview | null>(null);
  let loading = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Link form
  let repoSlugInput = $state("");
  let issueNumberInput = $state("");
  let outboundOptIn = $state(false);
  let expandedOutboxId = $state<string | null>(null);

  async function refresh() {
    if (!taskId) return;
    loading = true;
    error = null;
    try {
      const [foundLink, outboxPage] = await Promise.all([
        getGitHubIssueSync({ task_id: taskId }).catch(() => null),
        listOutboxEntries({ task_id: taskId, limit: 20 }).catch(() => ({
          items: [] as OutboxEntry[],
          total: 0,
          has_more: false,
          next_cursor: null,
        })),
      ]);
      link = foundLink;
      if (foundLink) {
        repoSlugInput = foundLink.repo_slug;
        issueNumberInput = String(foundLink.issue_number);
        outboundOptIn = foundLink.outbound_opt_in;
      }
      outboxItems = outboxPage.items;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    const id = taskId;
    if (id) {
      preview = null;
      void refresh();
    }
  });

  async function handleLink() {
    const slug = repoSlugInput.trim();
    const issueNum = Number(issueNumberInput.trim());
    if (!slug.includes("/") || !Number.isInteger(issueNum) || issueNum <= 0) {
      error = "Enter a valid owner/repo slug and positive issue number.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      link = await linkGitHubIssue({
        id: link?.id,
        expected_revision: link?.revision ?? 0,
        task_id: taskId,
        repo_slug: slug,
        issue_number: issueNum,
        outbound_opt_in: outboundOptIn,
      });
      notice = `Linked to ${link.repo_slug} #${link.issue_number}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handlePoll() {
    if (!link) return;
    if (!repositoryPath) {
      error = "Open a repository checkout before polling GitHub.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      link = await pollGitHubIssue({ id: link.id, repo_path: repositoryPath });
      notice = link.pending_proposal
        ? `Remote changes detected (${link.pending_proposal.changed_fields.join(", ")}).`
        : "Remote issue is up to date.";
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleAcceptProposal() {
    if (!link || !link.pending_proposal) return;
    busy = true;
    error = null;
    notice = null;
    try {
      link = await acceptGitHubProposal({
        id: link.id,
        expected_revision: link.revision,
        expected_task_revision: taskRevision,
      });
      notice = "Applied inbound GitHub changes to task.";
      onTaskUpdated?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleDismissProposal() {
    if (!link || !link.pending_proposal) return;
    busy = true;
    error = null;
    notice = null;
    try {
      link = await dismissGitHubProposal({
        id: link.id,
        expected_revision: link.revision,
      });
      notice = "Dismissed inbound proposal.";
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handlePreviewOutbox() {
    if (!link) return;
    busy = true;
    error = null;
    notice = null;
    try {
      preview = await previewOutboxWrite({
        task_id: taskId,
        op: "update_issue",
        repo_slug: link.repo_slug,
      });
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleConfirmAndSendPreview() {
    if (!link || !preview) return;
    if (!link.outbound_opt_in) {
      error = "Enable outbound sync opt-in and save the link before pushing updates.";
      return;
    }
    if (!repositoryPath) {
      error = "Open a repository checkout before delivering outbox writes.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      const entry = await enqueueOutboxWrite({
        task_id: taskId,
        op: preview.op,
        repo_slug: preview.repo_slug,
        fields: preview.payload.fields,
        confirmed: true,
      });
      const delivered = await deliverOutboxEntry({
        id: entry.id,
        repo_path: repositoryPath,
      });
      preview = null;
      await refresh();
      notice =
        delivered.state === "delivered"
          ? `Sent update to ${delivered.repo_slug} #${delivered.issue_number ?? ""}.`
          : `Outbox item state: ${delivered.state}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleDeliverExisting(entry: OutboxEntry) {
    if (!repositoryPath) {
      error = "Open a repository checkout before delivering outbox writes.";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      const updated = await deliverOutboxEntry({
        id: entry.id,
        repo_path: repositoryPath,
      });
      await refresh();
      notice = `Outbox item ${updated.repo_slug} #${updated.issue_number ?? ""} is now ${updated.state}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleCancelEntry(entry: OutboxEntry) {
    busy = true;
    error = null;
    try {
      await cancelOutboxEntry({
        id: entry.id,
        expected_revision: entry.revision,
      });
      await refresh();
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  const pendingOutbox = $derived(
    outboxItems.filter((item) => item.state === "pending" || item.state === "failed" || item.state === "conflict"),
  );
</script>

<section class="gp-card p-3 bg-background/40 flex flex-col gap-2.5" data-testid="task-github-sync-panel">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-1.5">
      <Link2 size={13} class="text-accent" />
      <h4 class="gp-label">GitHub Issue Sync &amp; Outbox</h4>
    </div>
    <div class="flex items-center gap-1.5">
      {#if link}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy || loading}
          onclick={() => void handlePoll()}
          data-testid="github-sync-poll-btn"
        >
          <RefreshCw size={11} class={busy ? "animate-spin" : ""} />
          <span>Check remote</span>
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy}
          onclick={() => void handlePreviewOutbox()}
          data-testid="github-sync-preview-btn"
        >
          <span>Preview diff</span>
        </button>
      {/if}
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {:else if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
  {/if}

  <div class="grid grid-cols-1 sm:grid-cols-12 gap-2 items-end">
    <label class="sm:col-span-6 flex flex-col gap-1">
      <span class="text-micro text-textMuted">Repository (owner/name)</span>
      <input
        type="text"
        class="gp-field font-mono"
        placeholder="owner/name"
        bind:value={repoSlugInput}
        data-testid="github-sync-repo-input"
      />
    </label>
    <label class="sm:col-span-3 flex flex-col gap-1">
      <span class="text-micro text-textMuted">Issue #</span>
      <input
        type="number"
        min="1"
        class="gp-field font-mono tabular-nums"
        placeholder="412"
        bind:value={issueNumberInput}
        data-testid="github-sync-issue-input"
      />
    </label>
    <div class="sm:col-span-3 flex justify-end">
      <button
        type="button"
        class="gp-btn w-full"
        data-variant="primary"
        data-size="sm"
        disabled={busy}
        onclick={() => void handleLink()}
        data-testid="github-sync-link-btn"
      >
        <span>{link ? "Update link" : "Link issue"}</span>
      </button>
    </div>
  </div>

  <div class="flex items-center justify-between gap-2 flex-wrap">
    <label class="flex items-center gap-2 text-micro text-textPrimary cursor-pointer">
      <Checkbox
        checked={outboundOptIn}
        ariaLabel="Allow confirmed outbound updates to GitHub"
        onchange={(next) => (outboundOptIn = next)}
      />
      <span>Opt in to confirmed outbound GitHub writes</span>
    </label>
    {#if link?.issue_url}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => void openExternal(link!.issue_url!)}
      >
        <ExternalLink size={11} />
        <span>#{link.issue_number}</span>
      </button>
    {/if}
  </div>

  {#if link?.pending_proposal}
    <div class="gp-card p-2.5 bg-surface flex flex-col gap-2" data-testid="github-sync-inbound-proposal">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <span class="text-xs font-medium text-textPrimary">
          Inbound changes: {link.pending_proposal.changed_fields.join(", ")}
        </span>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy}
            onclick={() => void handleDismissProposal()}
          >
            Dismiss
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={busy}
            onclick={() => void handleAcceptProposal()}
            data-testid="github-sync-accept-proposal-btn"
          >
            <Check size={11} />
            <span>Accept changes</span>
          </button>
        </div>
      </div>
      <div class="text-micro font-mono text-textMuted">
        Remote title: {link.pending_proposal.remote.title} ({link.pending_proposal.remote.state})
      </div>
    </div>
  {/if}

  {#if preview}
    <div class="gp-card p-2.5 bg-surface flex flex-col gap-2" data-testid="github-sync-outbox-preview">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <div class="flex items-center gap-1.5 text-xs font-mono text-textPrimary">
          <GitCommitHorizontal size={13} class="text-accent" />
          <span>{preview.repo_slug} #{preview.issue_number ?? "new"}</span>
        </div>
        <span class="text-micro text-textMuted">
          Changed: <span class="font-mono text-textPrimary">{preview.payload.fields.join(", ") || "none"}</span>
        </span>
      </div>
      <div class="gp-card p-2 bg-background/40 font-mono text-micro text-textMuted flex flex-col gap-0.5">
        <div>+ title: {preview.payload.title}</div>
        <div>+ state: {preview.payload.state}</div>
        {#if preview.payload.labels.length > 0}
          <div>+ labels: {JSON.stringify(preview.payload.labels)}</div>
        {/if}
      </div>
      <div class="flex items-center justify-end gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => (preview = null)}
        >
          Close preview
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={busy || !preview.can_enqueue || !link?.outbound_opt_in}
          onclick={() => void handleConfirmAndSendPreview()}
          data-testid="github-sync-confirm-send-btn"
        >
          <Send size={11} />
          <span>Confirm &amp; Send</span>
        </button>
      </div>
    </div>
  {/if}

  {#if pendingOutbox.length > 0}
    <div class="flex flex-col gap-1.5">
      <div class="text-micro text-textMuted tabular-nums">
        Outbox queue ({pendingOutbox.length} pending)
      </div>
      {#each pendingOutbox as entry (entry.id)}
        <div class="gp-card p-2.5 bg-surface flex flex-col gap-2" data-testid="github-sync-outbox-row">
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <div class="flex items-center gap-1.5 text-xs font-mono text-textPrimary min-w-0">
              <GitCommitHorizontal size={12} class="text-accent shrink-0" />
              <span class="truncate">{entry.repo_slug} #{entry.issue_number ?? "new"}</span>
              <span class="gp-chip" data-tone={entry.state === "conflict" || entry.state === "failed" ? "warn" : "neutral"}>
                {entry.state}
              </span>
            </div>
            <div class="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() =>
                  (expandedOutboxId = expandedOutboxId === entry.id ? null : entry.id)}
              >
                {expandedOutboxId === entry.id ? "Hide diff" : "Preview diff"}
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                aria-label="Cancel outbox item"
                disabled={busy}
                onclick={() => void handleCancelEntry(entry)}
              >
                <X size={12} />
              </button>
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={busy || !entry.outbound_opt_in}
                onclick={() => void handleDeliverExisting(entry)}
              >
                <span>Confirm &amp; Send</span>
              </button>
            </div>
          </div>
          {#if expandedOutboxId === entry.id}
            <div class="gp-card p-2 bg-background/40 font-mono text-micro text-textMuted flex flex-col gap-0.5">
              <div>+ title: {entry.payload.title}</div>
              <div>+ fields: {entry.payload.fields.join(", ")}</div>
              {#if entry.last_error}
                <div class="text-danger">{entry.last_error}</div>
              {/if}
            </div>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</section>
