<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import type { RunnerProbe } from "../../runners/client";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { checkedAgo, reachLabel, triedAgo, type ReachFailure } from "./reach";

  /** A check that failed after the last good probe replaces "Ready", which only says how that probe went. */
  let { failure: failed, probe }: { failure: ReachFailure | null; probe: RunnerProbe | null } = $props();

  let now = $state(Date.now());
  $effect(() => createAdaptiveTimer(() => { now = Date.now(); }, 30_000));
  // A result that just arrived is newer than the last tick.
  const clock = $derived(Math.max(now, failed?.at ?? 0, (probe && Date.parse(probe.at)) || 0));

  /** A later good probe (another window's, read by a refresh) outranks the failure. */
  const failure = $derived(failed && probe && Date.parse(probe.at) > failed.at ? null : failed);
</script>

{#if failure || probe}
  <div class="flex flex-wrap items-center gap-1.5 text-micro" data-testid="runner-reach">
    {#if failure}
      <span class="gp-chip" data-tone="danger">{reachLabel(failure.code)}</span>
      <span class="text-textMuted">{triedAgo(failure.at, clock)}</span>
    {:else if probe}
      <span class="gp-chip" data-tone={probe.ready ? "ok" : "warn"}>{probe.ready ? "Ready" : "Check failed"}</span>
    {/if}
    {#if probe}
      <span class="text-textMuted" title={probe.at}>{failure ? "last " : ""}{checkedAgo(probe.at, clock)}</span>
    {/if}
  </div>
  {#if failure}
    <p class="text-micro text-danger [overflow-wrap:anywhere]" role="alert">{failure.message}</p>
  {/if}
{/if}
