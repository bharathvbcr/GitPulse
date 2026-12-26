<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import PullRequestDetail from "../src/lib/components/github/PullRequestDetail.svelte";
  import PullRequestCreate from "../src/lib/components/github/PullRequestCreate.svelte";

  import PullRequestChip from "../src/lib/components/github/PullRequestChip.svelte";
  import PullRequestText from "../src/lib/components/github/PullRequestText.svelte";
  import Tooltip from "../src/lib/components/Tooltip.svelte";
  import type { PullRequestInfo } from "../src/lib/github/types";

  let {
    listed,
    onChanged,
    onCreated,
    onCheckedOut,
    onBusyChange,
  }: {
    /** The pull request the last list read holds: what a chip and `#7` in text show. */
    listed: PullRequestInfo;
    onChanged: (message: string) => void;
    onCreated: (message: string) => void;
    onCheckedOut: (message: string) => void;
    /** The pinned instance's lock, as the list would hear it. */
    onBusyChange: (busy: boolean) => void;
  } = $props();

  /** #7 open, #8 draft, #9 closed, #10 fails its first read — each detail loads its own fixture. */
  const NUMBERS = [7, 8, 9, 10];
  /** The pinned slot: one instance whose number changes, opened on its conversation, with the list's head beside it. */
  let pinned = $state<{ number: number; listHeadOid?: string } | null>(null);
  export function pin(next: { number: number; listHeadOid?: string } | null) {
    pinned = next;
  }
</script>

<Tooltip />
<main class="flex flex-col gap-3 p-3 bg-background text-textPrimary max-w-3xl">
  <section data-references class="flex items-center gap-3 text-xs">
    <PullRequestChip pr={listed} repoPath="/fixture/GitPulse" />
    <span><PullRequestText text="Continues #7, not #99." repoPath="/fixture/GitPulse" /></span>
  </section>
  <section data-create="branch">
    <PullRequestCreate repoPath="/fixture/GitPulse" repository="acme/gitpulse" headBranch="feat/search" defaultBase="main" {onCreated} onCancel={() => {}} />
  </section>
  <section data-create="detached">
    <PullRequestCreate repoPath="/fixture/GitPulse" repository="acme/gitpulse" headBranch={null} defaultBase="main" {onCreated} onCancel={() => {}} />
  </section>
  {#each NUMBERS as number (number)}
    <PullRequestDetail repoPath="/fixture/GitPulse" {number} slug="acme/gitpulse" {onChanged} {onCheckedOut} />
  {/each}
  {#if pinned}
    <section data-pinned>
      <PullRequestDetail
        repoPath="/fixture/GitPulse"
        number={pinned.number}
        listHeadOid={pinned.listHeadOid}
        slug="acme/gitpulse"
        initialTab="conversation"
        showTitle
        {onChanged}
        {onCheckedOut}
        {onBusyChange}
      />
    </section>
  {/if}
</main>
