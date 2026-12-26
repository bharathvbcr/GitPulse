<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import ArrowDown from "@lucide/svelte/icons/arrow-down";
  import ArrowUp from "@lucide/svelte/icons/arrow-up";
  import Cloud from "@lucide/svelte/icons/cloud";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import DashboardCard from "./DashboardCard.svelte";
  import DashboardRow from "./DashboardRow.svelte";
  import SegmentBar from "./SegmentBar.svelte";
  import type { BranchInfo } from "../../branches/types";
  import { mergeRef } from "../../branches/mergeSelection";
  import { featureStore } from "../../features/featureStore";
  import { sectionDisabled } from "../../features/clamp";
  import { filterStore } from "../../stores/filterStore";
  import { repoStore } from "../../stores/repoStore";
  import { timestampFormat } from "../../ui/timestampFormat";
  import { ageSegments, recentBranches } from "../../work/dashboard";

  /** One side's branches: how many, how old they run, and the ones that moved last. */
  let { remote, now }: { remote: boolean; now: number } = $props();

  const { branches } = repoStore;
  const nowSec = $derived(Math.floor(now / 1000));
  // An empty list is an answer only once the branches were read. A background
  // tab reads its status alone and counts as hydrated, so that is not enough.
  const branchesRead = $derived($repoStore.branchesRead === true);
  const failure = $derived($repoStore.error);
  const rows = $derived(recentBranches($branches, remote));
  const known = $derived(branchesRead || $branches.length > 0);
  const remotes = $derived([...new Set(rows.map((branch) => branch.remote_name).filter(Boolean))] as string[]);
  const gone = $derived(rows.filter((branch) => branch.is_gone).length);
  const caption = $derived(
    remote
      ? remotes.length === 1 ? `on ${remotes[0]}` : remotes.length > 1 ? `on ${remotes.length} remotes` : "on remotes"
      : gone > 0 ? `in this repository · ${gone} with a deleted upstream` : "in this repository",
  );

  const graphOff = $derived(sectionDisabled("history", "graph", $featureStore.disabled));
  function show(branch: BranchInfo | null): void {
    filterStore.selectBranch(branch?.name ?? null);
    repoStore.setActiveTab("history", "graph");
  }
</script>

<DashboardCard
  id={remote ? "remote-branches" : "local-branches"} title={remote ? "Remote branches" : "Local branches"} icon={remote ? Cloud : GitBranch}
  items={known ? rows : null} {caption} itemKey={mergeRef} noun="branches"
  empty={remote ? "No remote branches. Fetch a remote to see its branches." : "No local branches yet."}
  loading={!failure} notice={!known && failure ? "Couldn't read this repository's branches." : null}
  action={graphOff ? null : { label: "Graph", onClick: () => show(null) }}
>
  {#snippet visual()}
    {#if rows.length > 0}<SegmentBar label="{remote ? 'Remote' : 'Local'} branches by last commit" segments={ageSegments(rows.map((branch) => branch.last_commit_timestamp), nowSec)} />{/if}
  {/snippet}
  {#snippet row(branch)}
    <DashboardRow
      title={graphOff ? branch.name : `Show ${branch.name} in the graph`} primary={branch.name}
      secondary={[branch.last_author, branch.last_summary].filter(Boolean).join(" · ")}
      disabled={graphOff} onclick={() => show(branch)}
    >
      {#snippet trailing()}
        {#if !remote && branch.upstream && !branch.is_gone}
          {#if branch.ahead_count > 0}<span class="inline-flex items-center text-ok" title="{branch.ahead_count} ahead of {branch.upstream}"><ArrowUp size={10} aria-hidden="true" /><span class="sr-only">ahead</span>{branch.ahead_count}</span>{/if}
          {#if branch.behind_count > 0}<span class="inline-flex items-center text-warn" title="{branch.behind_count} behind {branch.upstream}"><ArrowDown size={10} aria-hidden="true" /><span class="sr-only">behind</span>{branch.behind_count}</span>{/if}
        {/if}
        {#if branch.is_current}<span class="gp-chip" data-kind="label" data-tone="accent">Current</span>{/if}
        {#if branch.is_gone}<span class="gp-chip" data-kind="label" data-tone="danger" title="{branch.upstream ?? 'Its upstream'} no longer exists on the remote">Upstream gone</span>{/if}
        <span title={$timestampFormat.title(branch.last_commit_timestamp, nowSec)}>{$timestampFormat.text(branch.last_commit_timestamp, nowSec)}</span>
      {/snippet}
    </DashboardRow>
  {/snippet}
</DashboardCard>
