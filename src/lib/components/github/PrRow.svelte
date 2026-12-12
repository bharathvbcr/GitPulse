<script lang="ts">
  import type { Snippet } from "svelte";
  import {
    ChevronDown,
    ChevronRight,
    ExternalLink,
    FolderGit2,
    GitBranch,
    GitPullRequest,
  } from "@lucide/svelte";
  import FreshnessBadge from "../FreshnessBadge.svelte";
  import PullRequestDetail from "./PullRequestDetail.svelte";
  import { formatAge, hoursToFirstReview, openHours } from "../../github/prVelocity";
  import type { PullRequestInfo } from "../../github/types";
  import type { ProvenanceFreshness } from "../../provenance/types";

  let {
    pr,
    repoPath,
    slug,
    expanded,
    locked,
    openingWorktree,
    checkingOut,
    velocityNow,
    freshness,
    ciClass,
    hoverPreview,
    onToggleExpand,
    onOpenWorktree,
    onCheckout,
    onOpenExternal,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
  }: {
    pr: PullRequestInfo;
    repoPath: string | null;
    slug: string;
    expanded: boolean;
    locked: boolean;
    openingWorktree: boolean;
    checkingOut: boolean;
    velocityNow: number;
    freshness: ProvenanceFreshness | null;
    ciClass: (status: string) => string;
    /** Optional hover-preview extension slot rendered inside the PR row card. */
    hoverPreview?: Snippet<[PullRequestInfo]>;
    onToggleExpand: () => void;
    onOpenWorktree: () => void;
    onCheckout: () => void;
    onOpenExternal: () => void;
    onChanged: (message: string) => void;
    onCheckedOut: (message: string) => void;
    onWorktreeOpened: (message: string) => void;
    onBusyChange: (busy: boolean) => void;
  } = $props();
</script>

<div class="gp-card p-3.5 transition-colors hover:border-accent/35" data-pr-row={pr.number}>
  <div class="flex items-start justify-between gap-3">
    <div class="min-w-0">
      <div class="flex items-center gap-2 text-textPrimary font-medium flex-wrap">
        <GitPullRequest size={14} class="text-accent shrink-0" />
        <span class="truncate">#{pr.number} {pr.title}</span>
        <FreshnessBadge {freshness} />
        {#if pr.is_draft}
          <span class="gp-chip" data-tone="neutral">draft</span>
        {/if}
      </div>
      <div class="mt-1 text-meta text-textMuted font-mono">
        {pr.head_ref} → {pr.base_ref}
        <span class="{ciClass(pr.ci_status)} ml-2">CI {pr.ci_status}</span>
        <span class="ml-2" title="Open for {formatAge(openHours(pr, velocityNow))}">
          open {formatAge(openHours(pr, velocityNow))}
        </span>
        {#if hoursToFirstReview(pr) !== null}
          <span class="ml-2 text-ok" title="First review came {formatAge(hoursToFirstReview(pr))} after opening">
            reviewed +{formatAge(hoursToFirstReview(pr))}
          </span>
        {:else if !pr.is_draft}
          <span class="ml-2 text-warn" title="No review submitted yet">awaiting review</span>
        {/if}
      </div>
    </div>
    <div class="flex items-center gap-1 shrink-0">
      <button
        type="button"
        onclick={onToggleExpand}
        class="gp-icon-btn hover:text-accent"
        aria-expanded={expanded}
        title={expanded ? "Hide details" : "Details, review and merge"}
        aria-label={`${expanded ? "Hide" : "Show"} details for pull request #${pr.number}`}
      >
        {#if expanded}<ChevronDown size={14} />{:else}<ChevronRight size={14} />{/if}
      </button>
      <button
        type="button"
        onclick={onOpenWorktree}
        disabled={locked}
        class="gp-icon-btn hover:text-accent disabled:opacity-40 disabled:cursor-not-allowed"
        title={openingWorktree ? "Opening worktree…" : "Open in new worktree"}
        aria-label={openingWorktree ? `Opening pull request #${pr.number} in a worktree` : `Open pull request #${pr.number} in a new worktree`}
      >
        <FolderGit2 size={14} />
      </button>
      <button
        type="button"
        onclick={onCheckout}
        disabled={locked}
        class="gp-icon-btn hover:text-accent disabled:opacity-40 disabled:cursor-not-allowed"
        title={checkingOut ? "Checking out…" : "Checkout in place"}
        aria-label={checkingOut ? `Checking out PR #${pr.number}` : `Checkout pull request #${pr.number} in place`}
      >
        <GitBranch size={14} />
      </button>
      <button
        type="button"
        onclick={onOpenExternal}
        class="gp-icon-btn"
        title="Open on GitHub"
        aria-label={`Open PR #${pr.number} on GitHub`}
      >
        <ExternalLink size={14} />
      </button>
    </div>
  </div>
  {#if hoverPreview}
    <div data-pr-row-hover-slot={pr.number}>
      {@render hoverPreview(pr)}
    </div>
  {/if}
  {#if expanded && repoPath}
    <PullRequestDetail
      {repoPath}
      number={pr.number}
      {slug}
      {locked}
      {onChanged}
      {onCheckedOut}
      {onWorktreeOpened}
      {onBusyChange}
    />
  {/if}
</div>
