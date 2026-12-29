<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import PromptModal from "../src/lib/components/PromptModal.svelte";
  import PullRequestCreate from "../src/lib/components/github/PullRequestCreate.svelte";
  import PullRequestDetail from "../src/lib/components/github/PullRequestDetail.svelte";
  import Tooltip from "../src/lib/components/Tooltip.svelte";

  let {
    repoPath = "/fixture/GitPulse",
    repository = "acme/gitpulse",
    headBranch = "feat/search",
    defaultBase = "main",
    pullNumber = 42,
  }: {
    repoPath?: string;
    repository?: string;
    headBranch?: string;
    defaultBase?: string;
    pullNumber?: number;
  } = $props();

  let phase = $state<"create" | "detail" | "merged">("create");
  let lastNotice = $state("");
  let detailRevision = $state(0);

  function handleCreated(message: string) {
    lastNotice = message;
    phase = "detail";
  }

  function handleChanged(message: string) {
    lastNotice = message;
    detailRevision += 1;
    if (/merged/i.test(message)) {
      phase = "merged";
    }
  }
</script>

<Tooltip />
<PromptModal />

<main
  class="min-h-screen bg-background text-textPrimary p-4 max-w-4xl mx-auto space-y-3"
  data-testid="pr-workflow-bench-host"
  data-phase={phase}
>
  <header class="flex items-center justify-between gap-2 pb-2">
    <div class="flex items-center gap-2">
      <span class="text-sm font-semibold text-textPrimary">Waylode · {repository}</span>
      <span class="gp-chip" data-tone="neutral">{headBranch} → {defaultBase}</span>
    </div>
    {#if lastNotice}
      <div class="gp-notice text-xs" data-tone="info" role="status" data-testid="bench-pr-status">
        {lastNotice}
      </div>
    {/if}
  </header>

  {#if phase === "create"}
    <section data-testid="bench-stage-create">
      <PullRequestCreate
        {repoPath}
        {repository}
        {headBranch}
        {defaultBase}
        onCreated={handleCreated}
        onCancel={() => {}}
      />
    </section>
  {:else if phase === "detail"}
    <section data-testid="bench-stage-detail">
      <PullRequestDetail
        {repoPath}
        number={pullNumber}
        slug={repository}
        showTitle
        revision={String(detailRevision)}
        onChanged={handleChanged}
        onCheckedOut={(message) => { lastNotice = message; }}
      />
    </section>
  {:else}
    <section
      class="rounded-xl border border-edge bg-surface/60 p-4 space-y-2"
      data-testid="bench-stage-merged"
    >
      <div class="flex items-center gap-2">
        <span class="gp-chip" data-tone="accent">Merged</span>
        <span class="text-sm font-medium text-textPrimary">Pull request #{pullNumber} merged into {defaultBase}</span>
      </div>
      <p class="text-xs text-textMuted">{lastNotice}</p>
    </section>
  {/if}
</main>
