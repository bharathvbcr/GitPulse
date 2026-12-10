<script lang="ts">
  /**
   * Anchored, portaled sync popover for a single GitHub issue row in the
   * Remote pane's Open issues list.
   *
   * Exposes on-demand inbound polling (`pollGitHubIssue`), proposal review
   * (`acceptGitHubProposal` / `dismissGitHubProposal`), legacy task linking
   * (`linkGitHubIssue`), and explicitly opted-in + payload-confirmed outbound
   * delivery (`previewOutboxWrite` -> `enqueueOutboxWrite` -> `deliverOutboxEntry`)
   * with conflict / `outcome_unknown` recovery.
   */
  import {
    AlertTriangle,
    ArrowUpRight,
    Check,
    Link2,
    LoaderCircle,
    RefreshCw,
    Send,
    X,
  } from "@lucide/svelte";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popupEnter } from "../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../ui/popover";
  import { describeFailure } from "../ui/copy/describeFailure";
  import type { IssueInfo } from "../ops/model";
  import type { TaskCard } from "../workbench/client";
  import {
    acceptGitHubProposal,
    cancelOutboxEntry,
    deliverOutboxEntry,
    dismissGitHubProposal,
    enqueueOutboxWrite,
    linkGitHubIssue,
    pollGitHubIssue,
    previewOutboxWrite,
    type IssueSyncLink,
    type OutboxEntry,
    type OutboxPreview,
    type SyncField,
  } from "../workbench/githubSync";
  import { extractGitHubRepoSlug, linkTaskToGitHubIssue } from "../workbench/issueTask";
  import Toggle from "./Toggle.svelte";

  let {
    issue,
    task,
    link,
    outboxEntry = null,
    repoPath,
    repoRemoteUrl = null,
    anchorEl = null,
    onClose,
    onLinkUpdated,
    onOutboxUpdated,
    onTaskMutated,
    onOpenTask,
  }: {
    issue: IssueInfo;
    task: TaskCard;
    link: IssueSyncLink | null;
    outboxEntry?: OutboxEntry | null;
    repoPath: string;
    repoRemoteUrl?: string | null;
    anchorEl?: HTMLElement | null;
    onClose: () => void;
    onLinkUpdated: (next: IssueSyncLink) => void;
    onOutboxUpdated: (next: OutboxEntry) => void;
    onTaskMutated?: () => void;
    onOpenTask: () => void;
  } = $props();

  const uid = $props.id();

  let busyAction = $state<
    | null
    | "link"
    | "poll"
    | "accept"
    | "dismiss"
    | "opt_in"
    | "preview"
    | "deliver"
    | "cancel"
  >(null);
  let preview = $state<OutboxPreview | null>(null);
  let errorMessage = $state<string | null>(null);
  let statusMessage = $state<string | null>(null);

  const busy = $derived(busyAction !== null);
  const proposal = $derived(link?.pending_proposal ?? null);
  const proposalCount = $derived(proposal?.changed_fields.length ?? 0);
  const resolvedSlug = $derived(link?.repo_slug ?? extractGitHubRepoSlug(issue.url, repoRemoteUrl));
  const activeOutbox = $derived(
    outboxEntry && outboxEntry.state !== "delivered" && outboxEntry.state !== "cancelled"
      ? outboxEntry
      : null,
  );
  const hasBlockingOutbox = $derived(
    activeOutbox !== null &&
      (activeOutbox.state === "conflict" ||
        activeOutbox.state === "outcome_unknown" ||
        activeOutbox.state === "delivering" ||
        activeOutbox.state === "pending"),
  );

  // Reset transient preview/messages when switching to a different issue or task.
  let lastKey = $state("");
  $effect(() => {
    const key = `${issue.number}:${task.id}:${link?.id ?? ""}`;
    if (key !== lastKey) {
      lastKey = key;
      preview = null;
      errorMessage = null;
      statusMessage = null;
    }
  });

  const popoverConfig: PopoverOptions = $derived({
    anchor: anchorEl
      ? { kind: "element", element: anchorEl, gap: 6, align: "end" }
      : undefined,
    estimate: { width: 368, height: 320 },
    inset: 8,
    revision: `${link?.revision ?? 0}:${proposalCount}:${preview?.payload_digest ?? ""}:${activeOutbox?.state ?? ""}:${errorMessage ?? ""}`,
    dismiss: {
      inside: `[data-issue-sync-popover="${uid}"], [data-issue-sync-trigger="${issue.number}"]`,
      escape: "capture",
      resize: true,
      scroll: true,
    },
    onDismiss: (reason) => {
      onClose();
      if (reason === "escape") restoreFocusTo(anchorEl);
    },
  });

  function formatFailure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function previewHasConflicts(p: OutboxPreview): boolean {
    if (!p.conflicts) return false;
    if (Array.isArray(p.conflicts)) return p.conflicts.length > 0;
    return Object.keys(p.conflicts).length > 0;
  }

  function labelDiff(
    baseLabels: readonly string[] | undefined,
    remoteLabels: readonly string[],
  ): Array<{ text: string; kind: "added" | "removed" | "same" }> {
    const baseSet = new Set((baseLabels ?? []).map((l) => l.trim()).filter(Boolean));
    const remoteSet = new Set(remoteLabels.map((l) => l.trim()).filter(Boolean));
    const diffs: Array<{ text: string; kind: "added" | "removed" | "same" }> = [];
    for (const label of remoteSet) {
      if (!baseSet.has(label)) diffs.push({ text: `+${label}`, kind: "added" });
    }
    for (const label of baseSet) {
      if (!remoteSet.has(label)) diffs.push({ text: `-${label}`, kind: "removed" });
    }
    if (diffs.length === 0) {
      for (const label of remoteSet) diffs.push({ text: label, kind: "same" });
    }
    return diffs.slice(0, 6);
  }

  function fieldLabel(field: SyncField): string {
    switch (field) {
      case "title":
        return "Title";
      case "body":
        return "Description";
      case "state":
        return "State";
      case "labels":
        return "Labels";
    }
  }

  function truncate(text: string, max = 96): string {
    const clean = text.replace(/\s+/g, " ").trim();
    if (clean.length <= max) return clean;
    return `${clean.slice(0, max - 1)}…`;
  }

  function buildIdempotencyKey(syncLink: IssueSyncLink, digest: string): string {
    const cleanId = syncLink.id.replace(/[^A-Za-z0-9-_:.]/g, "").slice(0, 24) || "sync";
    const cleanDigest = digest.replace(/[^A-Za-z0-9]/g, "").slice(0, 16) || "payload";
    const stamp = Date.now().toString(36);
    return `push-${cleanId}-${cleanDigest}-${stamp}`;
  }

  async function handleLinkExisting() {
    if (busy) return;
    busyAction = "link";
    errorMessage = null;
    statusMessage = null;
    try {
      const created = await linkTaskToGitHubIssue(task.id, issue, repoRemoteUrl);
      if (!created) {
        errorMessage = "Couldn't determine the GitHub repository slug for this issue.";
        return;
      }
      onLinkUpdated(created);
      statusMessage = `Linked to issue #${issue.number}.`;
    } catch (err) {
      errorMessage = formatFailure("link", `issue #${issue.number}`, err);
    } finally {
      busyAction = null;
    }
  }

  async function handlePoll() {
    if (!link || busy) return;
    if (!repoPath) {
      errorMessage = "No active repository path is available.";
      return;
    }
    busyAction = "poll";
    errorMessage = null;
    statusMessage = null;
    preview = null;
    try {
      const updated = await pollGitHubIssue({ id: link.id, repo_path: repoPath });
      onLinkUpdated(updated);
      const count = updated.pending_proposal?.changed_fields.length ?? 0;
      statusMessage =
        count > 0
          ? `Found ${count} remote update${count === 1 ? "" : "s"}.`
          : "Up to date with GitHub.";
    } catch (err) {
      errorMessage = formatFailure("check", `issue #${issue.number} on GitHub`, err);
    } finally {
      busyAction = null;
    }
  }

  async function handleAccept() {
    if (!link || !proposal || busy) return;
    busyAction = "accept";
    errorMessage = null;
    statusMessage = null;
    preview = null;
    try {
      const updated = await acceptGitHubProposal({
        id: link.id,
        expected_revision: link.revision,
        fields: proposal.applicable_fields.length > 0 ? proposal.applicable_fields : undefined,
        expected_task_revision: task.revision,
      });
      onLinkUpdated(updated);
      onTaskMutated?.();
      statusMessage = "Applied remote changes to local task.";
    } catch (err) {
      errorMessage = formatFailure("accept", "remote changes", err);
    } finally {
      busyAction = null;
    }
  }

  async function handleDismiss() {
    if (!link || !proposal || busy) return;
    busyAction = "dismiss";
    errorMessage = null;
    statusMessage = null;
    preview = null;
    try {
      const updated = await dismissGitHubProposal({
        id: link.id,
        expected_revision: link.revision,
      });
      onLinkUpdated(updated);
      statusMessage = "Dismissed remote proposal.";
    } catch (err) {
      errorMessage = formatFailure("dismiss", "remote changes", err);
    } finally {
      busyAction = null;
    }
  }

  async function handleToggleOutbound(nextOptIn: boolean) {
    if (!link || busy) return;
    busyAction = "opt_in";
    errorMessage = null;
    statusMessage = null;
    if (!nextOptIn) preview = null;
    try {
      const updated = await linkGitHubIssue({
        id: link.id,
        expected_revision: link.revision,
        task_id: link.task_id,
        repo_slug: link.repo_slug,
        issue_number: link.issue_number,
        issue_url: link.issue_url ?? undefined,
        outbound_opt_in: nextOptIn,
      });
      onLinkUpdated(updated);
    } catch (err) {
      errorMessage = formatFailure("update", "push permission", err);
    } finally {
      busyAction = null;
    }
  }

  async function handlePreviewPush() {
    if (!link || !link.outbound_opt_in || busy) return;
    busyAction = "preview";
    errorMessage = null;
    statusMessage = null;
    try {
      preview = await previewOutboxWrite({
        task_id: link.task_id,
        op: "update_issue",
        repo_slug: link.repo_slug,
      });
    } catch (err) {
      errorMessage = formatFailure("preview", "the GitHub push", err);
    } finally {
      busyAction = null;
    }
  }

  async function handleConfirmAndDeliver() {
    if (!link || !preview || !link.outbound_opt_in || !preview.can_enqueue || busy) return;
    if (!repoPath) {
      errorMessage = "No active repository path is available.";
      return;
    }
    const digest = preview.payload_digest.trim();
    if (!digest) {
      errorMessage = "Preview payload digest is missing. Preview again before pushing.";
      return;
    }
    busyAction = "deliver";
    errorMessage = null;
    statusMessage = null;
    try {
      const enqueued = await enqueueOutboxWrite({
        task_id: link.task_id,
        op: "update_issue",
        repo_slug: link.repo_slug,
        outbound_opt_in: true,
        confirmed: true,
        confirm_payload_digest: digest,
        idempotency_key: buildIdempotencyKey(link, digest),
      });
      onOutboxUpdated(enqueued);
      const delivered = await deliverOutboxEntry({
        id: enqueued.id,
        repo_path: repoPath,
      });
      onOutboxUpdated(delivered);
      preview = null;
      if (delivered.state === "delivered") {
        statusMessage = `Pushed local changes to GitHub issue #${link.issue_number}.`;
        onTaskMutated?.();
      } else if (delivered.state === "conflict") {
        errorMessage = "Remote issue changed on GitHub. Check GitHub to review conflicts before pushing.";
      } else if (delivered.state === "outcome_unknown") {
        errorMessage = "Push outcome is unknown. Use Reconcile & deliver to check GitHub safely.";
      } else if (delivered.state === "failed") {
        errorMessage = delivered.last_error || "GitHub push failed.";
      }
    } catch (err) {
      errorMessage = formatFailure("push", `issue #${link.issue_number} to GitHub`, err);
    } finally {
      busyAction = null;
    }
  }

  async function handleRedeliverOutbox() {
    if (!activeOutbox || busy) return;
    if (!repoPath) {
      errorMessage = "No active repository path is available.";
      return;
    }
    busyAction = "deliver";
    errorMessage = null;
    statusMessage = null;
    try {
      const updated = await deliverOutboxEntry({
        id: activeOutbox.id,
        repo_path: repoPath,
      });
      onOutboxUpdated(updated);
      if (updated.state === "delivered") {
        statusMessage = `Delivered push to GitHub issue #${issue.number}.`;
        onTaskMutated?.();
      } else if (updated.state === "conflict") {
        errorMessage = "Remote issue changed on GitHub. Check GitHub to resolve the conflict.";
      } else if (updated.state === "outcome_unknown") {
        errorMessage = "Delivery outcome is still unknown. Try reconciling again.";
      } else if (updated.state === "failed") {
        errorMessage = updated.last_error || "Delivery failed.";
      }
    } catch (err) {
      errorMessage = formatFailure("deliver", `queued push for issue #${issue.number}`, err);
    } finally {
      busyAction = null;
    }
  }

  async function handleCancelOutbox() {
    if (!activeOutbox || busy) return;
    busyAction = "cancel";
    errorMessage = null;
    statusMessage = null;
    try {
      const cancelled = await cancelOutboxEntry({
        id: activeOutbox.id,
        expected_revision: activeOutbox.revision,
        reason: "Cancelled from Remote issue sync popover",
      });
      onOutboxUpdated(cancelled);
      statusMessage = "Cancelled queued push.";
    } catch (err) {
      errorMessage = formatFailure("cancel", "the queued push", err);
    } finally {
      busyAction = null;
    }
  }
</script>

<div
  use:portal={"body"}
  use:popover={popoverConfig}
  in:popupEnter
  out:popoverExit
  data-issue-sync-popover={uid}
  data-testid="issue-sync-popover"
  class="fixed gp-menu w-[368px] max-w-[calc(100vw-16px)] p-3.5 space-y-3"
  style:z-index={LAYERS.MENU}
  role="dialog"
  aria-label={`Sync controls for issue #${issue.number}`}
>
  <div class="flex items-center justify-between gap-2">
    <div class="min-w-0">
      <div class="text-meta font-semibold text-textPrimary truncate">
        Issue #{issue.number} · {link ? "Linked to task" : "In tasks"}
      </div>
      {#if resolvedSlug}
        <div class="text-micro text-textMuted font-mono truncate">{resolvedSlug}</div>
      {/if}
    </div>
    {#if link}
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        disabled={busy}
        onclick={handlePoll}
        title="Fetch the latest issue state from GitHub"
        data-testid="issue-sync-check-btn"
      >
        {#if busyAction === "poll"}
          <LoaderCircle size={12} class="animate-spin text-accent" />
          <span>Checking…</span>
        {:else}
          <RefreshCw size={12} />
          <span>Check GitHub</span>
        {/if}
      </button>
    {/if}
  </div>

  {#if !link}
    <div class="gp-card p-3 space-y-2.5">
      <p class="text-meta text-textMuted">
        This legacy task matches issue #{issue.number} without a sync link yet. Link it to pull updates or push changes without creating a duplicate task.
      </p>
      <button
        type="button"
        class="gp-btn w-full justify-center"
        data-variant="primary"
        data-size="sm"
        disabled={busy || !resolvedSlug}
        onclick={handleLinkExisting}
        data-testid="issue-sync-link-existing-btn"
      >
        {#if busyAction === "link"}
          <LoaderCircle size={12} class="animate-spin" />
          <span>Linking…</span>
        {:else}
          <Link2 size={12} />
          <span>Link existing task</span>
        {/if}
      </button>
    </div>
  {:else}
    {#if proposal && proposalCount > 0}
      <div class="space-y-2" data-testid="issue-sync-proposal">
        <div class="flex items-center gap-2 text-meta font-medium text-warn">
          <span class="h-1.5 w-1.5 rounded-full bg-warn shrink-0" aria-hidden="true"></span>
          <span>{proposalCount} remote update{proposalCount === 1 ? "" : "s"} ready</span>
        </div>

        <div class="gp-card p-2.5 space-y-2">
          {#each proposal.changed_fields as field (field)}
            <div class="flex items-start justify-between gap-2 text-meta">
              <span class="text-textMuted shrink-0">{fieldLabel(field)}</span>
              <div class="min-w-0 text-right">
                {#if field === "labels"}
                  <div class="flex flex-wrap justify-end gap-1">
                    {#each labelDiff(link.last_seen?.labels, proposal.remote.labels) as diff (diff.text)}
                      <span
                        class="gp-chip font-mono"
                        data-tone={diff.kind === "added" ? "warn" : diff.kind === "removed" ? "danger" : "neutral"}
                      >
                        {diff.text}
                      </span>
                    {/each}
                  </div>
                {:else if field === "state"}
                  <span class="gp-chip font-mono" data-tone={proposal.remote.state === "closed" ? "ok" : "warn"}>
                    {proposal.remote.state}
                  </span>
                {:else if field === "title"}
                  <span class="text-textPrimary break-words">{truncate(proposal.remote.title, 72)}</span>
                {:else}
                  <span class="text-textPrimary break-words">
                    {proposal.remote.body.trim() ? truncate(proposal.remote.body, 88) : "Cleared description"}
                  </span>
                {/if}
              </div>
            </div>
          {/each}

          {#if proposal.locked_skipped.length > 0}
            <div class="text-micro text-textMuted">
              Locked locally (skipped): {proposal.locked_skipped.join(", ")}
            </div>
          {/if}

          {#if proposal.conflicting_fields.length > 0}
            <div class="text-micro text-warn">
              Edited locally and on GitHub: {proposal.conflicting_fields.join(", ")}
            </div>
          {/if}

          <div class="flex items-center gap-2 pt-1">
            <button
              type="button"
              class="gp-btn flex-1 justify-center"
              data-variant="primary"
              data-size="sm"
              disabled={busy || proposal.applicable_fields.length === 0}
              onclick={handleAccept}
              data-testid="issue-sync-accept-btn"
            >
              {#if busyAction === "accept"}
                <LoaderCircle size={12} class="animate-spin" />
              {:else}
                <Check size={12} />
              {/if}
              <span>Accept</span>
            </button>
            <button
              type="button"
              class="gp-btn flex-1 justify-center"
              data-size="sm"
              disabled={busy}
              onclick={handleDismiss}
              data-testid="issue-sync-dismiss-btn"
            >
              {#if busyAction === "dismiss"}
                <LoaderCircle size={12} class="animate-spin" />
              {:else}
                <X size={12} />
              {/if}
              <span>Dismiss</span>
            </button>
          </div>
        </div>
      </div>
    {/if}

    {#if activeOutbox}
      <div
        class="gp-notice flex-col items-stretch gap-2"
        data-tone={activeOutbox.state === "conflict" || activeOutbox.state === "failed"
          ? "danger"
          : activeOutbox.state === "outcome_unknown"
            ? "warn"
            : "info"}
        role="status"
        data-testid="issue-sync-outbox-recovery"
      >
        <div class="flex items-start gap-2">
          <AlertTriangle size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
          <div class="min-w-0 flex-1 text-meta">
            {#if activeOutbox.state === "conflict"}
              <div class="font-medium">Push blocked by remote conflict</div>
              {#if activeOutbox.conflict?.fields.length}
                <div class="text-micro opacity-90">
                  Conflicting fields: {activeOutbox.conflict.fields.join(", ")}
                </div>
              {/if}
            {:else if activeOutbox.state === "outcome_unknown"}
              <div class="font-medium">Previous push outcome unknown</div>
              <div class="text-micro opacity-90">
                Reconcile with GitHub before retrying so edits are not duplicated.
              </div>
            {:else if activeOutbox.state === "pending" || activeOutbox.state === "delivering"}
              <div class="font-medium">Queued push awaiting delivery</div>
            {:else}
              <div class="font-medium">Last push failed</div>
              {#if activeOutbox.last_error}
                <div class="text-micro opacity-90 break-words">{activeOutbox.last_error}</div>
              {/if}
            {/if}
          </div>
        </div>

        <div class="flex items-center gap-2">
          {#if activeOutbox.state === "outcome_unknown" || activeOutbox.state === "pending"}
            <button
              type="button"
              class="gp-btn flex-1 justify-center"
              data-variant="primary"
              data-size="sm"
              disabled={busy}
              onclick={handleRedeliverOutbox}
              data-testid="issue-sync-reconcile-btn"
            >
              {#if busyAction === "deliver"}
                <LoaderCircle size={12} class="animate-spin" />
              {:else}
                <RefreshCw size={12} />
              {/if}
              <span>{activeOutbox.state === "outcome_unknown" ? "Reconcile & deliver" : "Deliver now"}</span>
            </button>
          {:else if activeOutbox.state === "conflict"}
            <button
              type="button"
              class="gp-btn flex-1 justify-center"
              data-size="sm"
              disabled={busy}
              onclick={handlePoll}
            >
              <RefreshCw size={12} />
              <span>Check GitHub</span>
            </button>
          {/if}
          {#if activeOutbox.state !== "delivering"}
            <button
              type="button"
              class="gp-btn flex-1 justify-center"
              data-size="sm"
              disabled={busy}
              onclick={handleCancelOutbox}
              data-testid="issue-sync-cancel-outbox-btn"
            >
              <span>Cancel push</span>
            </button>
          {/if}
        </div>
      </div>
    {/if}

    <div class="pt-1 space-y-2.5">
      <Toggle
        label="Allow push to GitHub"
        checked={link.outbound_opt_in}
        disabled={busy}
        onchange={handleToggleOutbound}
      />

      {#if !preview}
        <button
          type="button"
          class="gp-btn w-full justify-center"
          data-variant={link.outbound_opt_in ? "primary" : "secondary"}
          data-size="sm"
          disabled={!link.outbound_opt_in || busy || hasBlockingOutbox}
          onclick={handlePreviewPush}
          title={link.outbound_opt_in
            ? "Preview local task changes before pushing to GitHub"
            : "Enable Allow push to GitHub first"}
          data-testid="issue-sync-preview-btn"
        >
          {#if busyAction === "preview"}
            <LoaderCircle size={12} class="animate-spin" />
            <span>Loading preview…</span>
          {:else}
            <Send size={12} />
            <span>Preview and push</span>
          {/if}
        </button>
      {:else}
        <div class="gp-card p-2.5 space-y-2" data-testid="issue-sync-push-preview">
          <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
            <span class="font-medium text-textPrimary">Confirm GitHub push</span>
            <span class="font-mono">digest {preview.payload_digest.slice(0, 10)}</span>
          </div>

          <div class="space-y-1 text-meta">
            <div class="flex items-baseline justify-between gap-2">
              <span class="text-textMuted shrink-0">Title</span>
              <span class="text-textPrimary truncate">{truncate(preview.payload.title, 64)}</span>
            </div>
            <div class="flex items-center justify-between gap-2">
              <span class="text-textMuted shrink-0">State</span>
              <span class="gp-chip font-mono" data-tone="neutral">{preview.payload.state}</span>
            </div>
            {#if preview.payload.labels.length > 0}
              <div class="flex items-start justify-between gap-2">
                <span class="text-textMuted shrink-0">Labels</span>
                <span class="text-textPrimary font-mono text-micro text-right truncate">
                  {preview.payload.labels.slice(0, 5).join(", ")}
                </span>
              </div>
            {/if}
            {#if preview.payload.body.trim()}
              <div class="text-micro text-textMuted line-clamp-2">
                {truncate(preview.payload.body, 110)}
              </div>
            {/if}
          </div>

          {#if !preview.can_enqueue || previewHasConflicts(preview)}
            <div class="gp-notice" data-tone="danger" role="status">
              <span class="text-micro">
                Push blocked: remote conflicts detected. Run Check GitHub first.
              </span>
            </div>
          {/if}

          <div class="flex items-center gap-2 pt-1">
            <button
              type="button"
              class="gp-btn flex-1 justify-center"
              data-variant="primary"
              data-size="sm"
              disabled={busy || !preview.can_enqueue || !link.outbound_opt_in}
              onclick={handleConfirmAndDeliver}
              data-testid="issue-sync-deliver-btn"
            >
              {#if busyAction === "deliver"}
                <LoaderCircle size={12} class="animate-spin" />
                <span>Delivering…</span>
              {:else}
                <Send size={12} />
                <span>Deliver now</span>
              {/if}
            </button>
            <button
              type="button"
              class="gp-btn justify-center"
              data-size="sm"
              disabled={busy}
              onclick={() => (preview = null)}
            >
              Cancel
            </button>
          </div>
        </div>
      {/if}
    </div>
  {/if}

  {#if errorMessage}
    <div class="gp-notice" data-tone="danger" role="alert">
      <span class="text-micro break-words">{errorMessage}</span>
    </div>
  {:else if statusMessage}
    <div class="gp-notice" data-tone="info" role="status">
      <span class="text-micro">{statusMessage}</span>
    </div>
  {/if}

  <div class="pt-0.5 text-center">
    <button
      type="button"
      class="gp-btn w-full justify-center"
      data-variant="ghost"
      data-size="sm"
      onclick={() => {
        onClose();
        onOpenTask();
      }}
      data-testid="issue-sync-open-board-btn"
    >
      <span>Open task on board</span>
      <ArrowUpRight size={12} />
    </button>
  </div>
</div>
