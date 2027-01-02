<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The pull-request card the global Tooltip shows for a `data-tip-pr` anchor.
   *
   * Everything on it is from the last pull-request read, so it says when that
   * was. It holds no control: the bubble takes no pointer events, and the
   * anchor's own click opens the pull request.
   *
   * No Markdown here: Tooltip is in the entry chunk, and the renderer's
   * stylesheet would come with it.
   */
  import type { PullRequestInfo } from "../../github/types";
  import { authorName, checksFact, ciFact, reviewFact, stateFact } from "../../github/prPresentation";
  import { formatAge as formatOpenAge, openHours } from "../../github/prVelocity";
  import { formatAge } from "../../storage/format";

  let { pr, readAt }: { pr: PullRequestInfo; readAt: number } = $props();

  // One clock for the card's life: it shows for as long as a pointer rests.
  const now = Date.now();
  const facts = $derived(
    [
      stateFact(pr.state, pr.is_draft),
      ciFact(pr.ci_status),
      (pr.checks_total ?? 0) > 0 ? checksFact(pr) : null,
      reviewFact(pr),
    ].filter((fact) => fact !== null),
  );
  const opened = $derived(openHours(pr, now));

  // The bubble cannot scroll, so a long list is cut and says how many it left out.
  const LABEL_LIMIT = 8;
  const ASSIGNEE_LIMIT = 5;
  const labels = $derived(pr.labels ?? []);
  const assignees = $derived(pr.assignees ?? []);
</script>

<div class="space-y-1.5 px-3 py-2.5 text-left" data-pr-hover-card={pr.number}>
  <div class="text-xs font-medium leading-snug text-textPrimary [overflow-wrap:anywhere]">
    <span class="line-clamp-3">{pr.title} <span class="font-mono font-normal text-textMuted">#{pr.number}</span></span>
  </div>
  <div class="flex flex-wrap gap-1">
    {#each facts as fact (fact.label)}
      <span class="gp-chip" data-size="inline" data-tone={fact.tone}>{fact.label}</span>
    {/each}
  </div>
  {#if labels.length > 0}
    <div class="flex flex-wrap gap-1" data-pr-card-labels>
      {#each labels.slice(0, LABEL_LIMIT) as label (label)}
        <span class="gp-chip [overflow-wrap:anywhere]" data-size="inline" data-tone="neutral">{label}</span>
      {/each}
      {#if labels.length > LABEL_LIMIT}<span class="text-micro text-textMuted">+{labels.length - LABEL_LIMIT} more</span>{/if}
    </div>
  {/if}
  {#if assignees.length > 0}
    <div class="text-micro text-textMuted [overflow-wrap:anywhere]">
      Assignees: {assignees.slice(0, ASSIGNEE_LIMIT).map(authorName).join(", ")}{assignees.length > ASSIGNEE_LIMIT
        ? ` +${assignees.length - ASSIGNEE_LIMIT} more`
        : ""}
    </div>
  {/if}
  <div class="font-mono text-micro text-textMuted [overflow-wrap:anywhere]">
    {#if pr.is_cross_repository && pr.head_owner}{pr.head_owner}:{/if}{pr.head_ref} → {pr.base_ref}
  </div>
  <div class="flex flex-wrap gap-x-2 text-micro text-textMuted">
    {#if pr.author}<span>by {authorName(pr.author)}</span>{/if}
    {#if opened !== null}<span>open {formatOpenAge(opened)}</span>{/if}
    {#if pr.changed_files}
      <span class="tabular-nums">
        <span class="text-ok">+{pr.additions ?? 0}</span>
        <span class="text-danger">−{pr.deletions ?? 0}</span>
        in {pr.changed_files} file{pr.changed_files === 1 ? "" : "s"}
      </span>
    {/if}
    <span>as of {formatAge(readAt, now)}</span>
  </div>
</div>
