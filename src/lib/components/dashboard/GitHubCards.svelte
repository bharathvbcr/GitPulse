<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import GitPullRequest from "@lucide/svelte/icons/git-pull-request";
  import CircleDot from "@lucide/svelte/icons/circle-dot";
  import DashboardCard from "./DashboardCard.svelte";
  import DashboardRow from "./DashboardRow.svelte";
  import SegmentBar from "./SegmentBar.svelte";
  import { githubGlances } from "../../github/githubGlance";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { openExternal } from "../../desktop/openExternal";
  import { formatError } from "../../ui/formatError";
  import { toOneLine } from "../../ui/copy/describeFailure";
  import { timestampFormat } from "../../ui/timestampFormat";
  import {
    ageSegments, assignedTo, assigneeText, epochSeconds, prBucket, prBucketInfo, prDetail, prSegments, rankPullRequests, recentIssues, SEGMENT_CLASS,
  } from "../../work/dashboard";

  /** Pull requests by what they need, and issues by how recently they moved: two cards from one GitHub read. */
  let { loading, now }: { loading: boolean; now: number } = $props();

  const nowSec = $derived(Math.floor(now / 1000));
  const glance = $derived($currentRepoPath ? $githubGlances.get($currentRepoPath) : undefined);
  const noRemote = $derived(glance?.noRemote === true);
  const viewer = $derived(glance?.viewer ?? null);
  const yours = (items: readonly { assignees?: string[] }[] | null, more: string) => {
    const count = (items ?? []).filter((item) => assignedTo(item, viewer)).length;
    return count > 0 ? `${count}${more} assigned to you` : "";
  };
  const prs = $derived(glance?.pullRequests.items ? rankPullRequests(glance.pullRequests.items, viewer) : noRemote ? [] : null);
  const issues = $derived(glance?.issues.items ? recentIssues(glance.issues.items, viewer) : noRemote ? [] : null);
  const urgent = $derived((prs ?? []).filter((pr) => ["failing", "changes"].includes(prBucket(pr))).length);
  const ready = $derived((prs ?? []).filter((pr) => prBucket(pr) === "ready").length);
  // The list is cut by creation date, so anything counted from a cut one is a floor.
  const prMore = $derived(glance?.pullRequests.truncated ? "+" : "");
  const issueMore = $derived(glance?.issues.truncated ? "+" : "");
  const prCaption = $derived(
    ["open", yours(prs, prMore), urgent > 0 ? `${urgent}${prMore} to fix` : "", ready > 0 ? `${ready}${prMore} ready to merge` : ""].filter(Boolean).join(" · "),
  );
  const weekAgo = $derived(nowSec - 7 * 86_400);
  const movedThisWeek = $derived((issues ?? []).filter((issue) => epochSeconds(issue.updated_at) >= weekAgo).length);

  const issueCaption = $derived(
    ["open", yours(issues, issueMore), movedThisWeek > 0 ? `${movedThisWeek}${issueMore} updated this week` : ""].filter(Boolean).join(" · "),
  );

  const NO_REMOTE = "This repository has no GitHub remote.";
  function failure(what: string, list: { error: string | null; at: number | null } | undefined): string | null {
    if (!list?.error) return null;
    const shown = list.at === null ? "" : ` Showing the list from ${$timestampFormat.text(Math.floor(list.at / 1000), nowSec)}.`;
    return `Couldn't read ${what}. ${toOneLine(list.error, 160)}${shown}`;
  }

  async function open(url: string): Promise<void> {
    try { await openExternal(url); } catch (error) { toastStore.error(formatError(error)); }
  }
  const remote = { label: "Remote", onClick: () => repoStore.setActiveTab("work", "remote") };
</script>

<DashboardCard
  id="pull-requests" title="Pull requests" icon={GitPullRequest}
  items={prs} count={noRemote ? null : prs?.length ?? null} atLeast={glance?.pullRequests.truncated}
  caption={noRemote ? "no GitHub remote" : prCaption}
  itemKey={(pr) => pr.number} noun="pull requests"
  empty={noRemote ? NO_REMOTE : "No open pull requests."}
  {loading} notice={failure("pull requests", glance?.pullRequests)}
  action={remote}
>
  {#snippet visual()}{#if prs?.length}<SegmentBar label="Pull requests" segments={prSegments(prs)} />{/if}{/snippet}
  {#snippet row(pr)}
    {@const state = prBucketInfo(pr)}
    <DashboardRow
      title="{state.label}. Open #{pr.number} {pr.title} on GitHub" primary={pr.title}
      secondary={[`#${pr.number}`, prDetail(pr), assigneeText(pr, viewer)].filter(Boolean).join(" · ")} onclick={() => void open(pr.url)}
    >
      {#snippet lead()}<span class="h-2 w-2 rounded-full {SEGMENT_CLASS[state.fill]}"></span><span class="sr-only">{state.label}</span>{/snippet}
      {#snippet trailing()}{$timestampFormat.text(epochSeconds(pr.updated_at), nowSec)}{/snippet}
    </DashboardRow>
  {/snippet}
</DashboardCard>

<DashboardCard
  id="issues" title="Issues" icon={CircleDot}
  items={issues} count={noRemote ? null : issues?.length ?? null} atLeast={glance?.issues.truncated}
  caption={noRemote ? "no GitHub remote" : issueCaption}
  itemKey={(issue) => issue.number} noun="issues"
  empty={noRemote ? NO_REMOTE : "No open issues."}
  {loading} notice={failure("issues", glance?.issues)}
  action={remote}
>
  {#snippet visual()}
    {#if issues?.length}<SegmentBar label="Issues by last update" segments={ageSegments(issues.map((issue) => epochSeconds(issue.updated_at)), nowSec)} />{/if}
  {/snippet}
  {#snippet row(issue)}
    <DashboardRow
      title="Open #{issue.number} {issue.title} on GitHub" primary={issue.title}
      secondary={[`#${issue.number}`, issue.author, assigneeText(issue, viewer), issue.labels.slice(0, 2).join(", ")].filter(Boolean).join(" · ")}
      onclick={() => void open(issue.url)}
    >
      {#snippet lead()}<CircleDot size={12} class="text-ok" />{/snippet}
      {#snippet trailing()}{$timestampFormat.text(epochSeconds(issue.updated_at), nowSec)}{/snippet}
    </DashboardRow>
  {/snippet}
</DashboardCard>
