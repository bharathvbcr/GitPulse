<script lang="ts">
  import { ciStatusTone } from "../../github/prReview";
  import type { PullRequestCheck } from "../../github/types";

  let {
    ciStatus,
    checks = [],
  }: {
    ciStatus: string;
    checks?: readonly PullRequestCheck[];
  } = $props();

  const rollupTone = $derived(ciStatusTone(ciStatus));
</script>

<div class="flex flex-wrap items-center gap-1.5" data-testid="pr-ci-checks">
  <span
    class="gp-chip font-mono"
    data-tone={rollupTone}
    data-testid="pr-ci-rollup"
  >
    CI {ciStatus || "unknown"}
  </span>
  {#each checks as check, idx (`${check.name}:${idx}`)}
    {@const tone = ciStatusTone(check.status)}
    {#if check.details_url}
      <a
        href={check.details_url}
        target="_blank"
        rel="noopener noreferrer"
        class="gp-chip font-mono hover:underline"
        data-tone={tone}
        data-testid="pr-ci-check-badge"
        title={check.raw_state ? `${check.name}: ${check.raw_state}` : `${check.name}: ${check.status}`}
      >
        {check.name}: {check.status}
      </a>
    {:else}
      <span
        class="gp-chip font-mono"
        data-tone={tone}
        data-testid="pr-ci-check-badge"
        title={check.raw_state ? `${check.name}: ${check.raw_state}` : `${check.name}: ${check.status}`}
      >
        {check.name}: {check.status}
      </span>
    {/if}
  {/each}
</div>
