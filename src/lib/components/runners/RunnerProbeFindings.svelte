<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { probeFindings, type RunnerProbe } from "../../runners/client";

  let { probe }: { probe: Pick<RunnerProbe, "checks" | "ready"> } = $props();

  const findings = $derived(probeFindings(probe));
  const KIND_LABEL = {
    blocking: "Blocking",
    advisory: "Advisory",
    not_run: "Not checked",
  } as const;
  const KIND_TONE = { blocking: "danger", advisory: "warn", not_run: "neutral" } as const;
</script>

{#if findings.length > 0}
  <ul class="flex flex-col gap-1 text-micro" data-testid="runner-probe-findings" aria-label="Checks that did not pass">
    {#each findings as finding (finding.id)}
      <li class="flex flex-wrap items-baseline gap-1.5" data-kind={finding.kind}>
        <span class="gp-chip" data-tone={KIND_TONE[finding.kind]}>{KIND_LABEL[finding.kind]}</span>
        <code class="font-mono text-textMuted">{finding.id}</code>
        <span class="text-textMuted">{finding.detail}</span>
      </li>
    {/each}
  </ul>
{/if}
