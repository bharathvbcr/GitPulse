<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { untrack } from "svelte";
  import { formatError } from "../../ui/formatError";
  import {
    acceptRunnerQuarantine,
    discardRunnerQuarantine,
    reviewBranchName,
    truncationNotice,
    type SnapshotReview,
  } from "../../runners/client";

  let {
    review,
    repoPath,
    onSettled,
    onClose,
  }: {
    review: SnapshotReview;
    /** The repository the work was brought back into. */
    repoPath: string;
    /** Called with what happened once the work was accepted or discarded. */
    onSettled: (message: string) => void;
    onClose: () => void;
  } = $props();

  let branch = $state(untrack(() => reviewBranchName(review)));
  let busy = $state(false);
  let error = $state<string | null>(null);

  const partial = $derived(truncationNotice(review));
  const diffLines = $derived(review.diff ? review.diff.trimEnd().split("\n") : []);

  function lineClass(line: string): string {
    if (line.startsWith("+++") || line.startsWith("---")) return "text-textMuted";
    if (line.startsWith("@@")) return "text-accent";
    if (line.startsWith("+")) return "text-ok";
    if (line.startsWith("-")) return "text-danger";
    return "text-textPrimary";
  }

  // Both ask in a system dialog before anything changes.
  async function settle(run: () => Promise<string>) {
    busy = true;
    error = null;
    try {
      onSettled(await run());
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  const accept = () =>
    settle(async () => {
      const done = await acceptRunnerQuarantine(repoPath, review.id, branch.trim());
      return `${done.created ? "Created" : "Updated"} branch ${done.branch} at ${done.after_oid.slice(0, 8)}.`;
    });
  const discard = () =>
    settle(async () => {
      await discardRunnerQuarantine(repoPath, review.id);
      return `Discarded the work brought back from ${review.lane}.`;
    });
</script>

<div class="gp-card p-3 bg-background/60 flex flex-col gap-1.5" data-testid="runner-bringback-review">
  <div class="flex items-start justify-between gap-2">
    <div class="text-xs font-medium text-textPrimary min-w-0 break-all">
      Quarantine review: <code class="font-mono">{review.quarantine_ref}</code> ({review.files_total} file(s))
    </div>
    <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={onClose}>Close</button>
  </div>
  {#if review.diverged}
    <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="runner-bringback-diverged">
      <div class="min-w-0 flex-1">
        The agent rewrote the commit this session started from, by an amend or a rebase. The changes shown are against
        <code class="font-mono">{review.merge_base.slice(0, 12)}</code>, the last commit both histories have.
      </div>
    </div>
  {/if}
  {#if review.secrets.length > 0 || review.secrets_scan_incomplete}
    <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="runner-bringback-secrets">
      <div class="min-w-0 flex-1">
        {#if review.secrets.length > 0}
          <div>This work may hold secrets:</div>
          <ul class="text-micro font-mono max-h-28 overflow-y-auto">
            {#each review.secrets as finding, i (i)}
              <li class="break-all">{finding.path}{finding.line === null ? "" : `:${finding.line}`} ({finding.reason})</li>
            {/each}
          </ul>
        {/if}
        {#if review.secrets_scan_incomplete}
          <div>Not everything was checked for secrets: {review.secrets_scan_incomplete}.</div>
        {/if}
      </div>
    </div>
  {/if}
  {#if partial}
    <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="runner-bringback-partial">{partial}</div>
  {/if}
  <ul class="text-micro font-mono text-textMuted max-h-28 overflow-y-auto space-y-0.5">
    {#each review.files as f (f.path)}
      <li>[{f.status}] {f.path}</li>
    {/each}
  </ul>
  {#if review.diff_truncated}
    <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="runner-bringback-diff-partial">
      Only the start of the diff is shown. See all of it with git diff {review.merge_base}..{review.quarantine_ref}
    </div>
  {/if}
  {#if diffLines.length > 0}
    <pre class="text-micro font-mono max-h-72 overflow-auto" data-testid="runner-bringback-diff">{#each diffLines as line, i (i)}<span class="block {lineClass(line)}">{line || " "}</span>{/each}</pre>
  {/if}
  {#if error}
    <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="runner-bringback-error">{error}</div>
  {/if}
  <div class="flex flex-wrap items-center gap-2">
    <input
      type="text"
      class="gp-field flex-1 font-mono text-micro"
      bind:value={branch}
      disabled={busy}
      aria-label="Branch for the accepted work"
      data-testid="runner-bringback-branch"
    />
    <button
      type="button"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      disabled={busy || !branch.trim()}
      onclick={() => void accept()}
      data-testid="runner-bringback-accept"
    >
      Accept onto branch
    </button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={busy}
      onclick={() => void discard()}
      data-testid="runner-bringback-discard"
    >
      Discard
    </button>
  </div>
</div>
