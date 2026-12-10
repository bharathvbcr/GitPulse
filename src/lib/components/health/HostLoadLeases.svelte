<script lang="ts">
  /**
   * Build slots polling and active exception tables in Health
   * (`docs/LOAD_GOVERNOR.md`, card 1d).
   *
   * Polls `cmd_host_load_leases` and `cmd_host_load_idle` on the 10 s adaptive
   * cadence and binds the results up to `HostLoadSection` so the headline
   * strip, unified Agent sessions table, warnings, and System diagnostics share
   * one poll. Only active Build slots holders and queue tables render here,
   * and only when non-empty.
   */
  import { onDestroy, onMount } from "svelte";
  import { keyedList } from "../../ui/eachKeys";
  import HealthTable from "./HealthTable.svelte";
  import {
    loadIdleReport,
    loadLeaseStatus,
    type IdleReport,
    type LeaseStatus,
  } from "../../stores/hostLoadStore";
  import {
    holderCells,
    waiterCells,
  } from "../../health/leases";
  import { describeFailure, type FailureCopy } from "../../ui/copy/describeFailure";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  // Slower than the card above it: this reads the process table and the lease
  // folder, and a build slot changes hands over minutes. The timer stops while
  // the window is hidden and reads once when it returns.
  const REFRESH_MS = 10_000;
  const HOLDER_COLUMNS = Object.freeze([
    { label: "Slot" },
    { label: "Build" },
    { label: "Session" },
    { label: "Held for" },
  ]);
  const WAITER_COLUMNS = Object.freeze([
    { label: "Place" },
    { label: "Build" },
    { label: "Session" },
    { label: "Waiting" },
  ]);

  let {
    leases = $bindable<LeaseStatus | null>(null),
    idle = $bindable<IdleReport | null>(null),
    error = $bindable<FailureCopy | null>(null),
    fallbackLeases = null,
  }: {
    leases?: LeaseStatus | null;
    idle?: IdleReport | null;
    error?: FailureCopy | null;
    fallbackLeases?: LeaseStatus | null;
  } = $props();

  let stopRefresh: (() => void) | null = null;

  export async function refresh() {
    try {
      [leases, idle] = await Promise.all([loadLeaseStatus(), loadIdleReport()]);
      error = null;
    } catch (cause) {
      error = describeFailure({ verb: "read", object: "build slots" }, cause);
    }
  }

  onMount(() => {
    void refresh();
    stopRefresh = createAdaptiveTimer(() => void refresh(), REFRESH_MS);
  });
  onDestroy(() => {
    stopRefresh?.();
  });

  const activeLeases = $derived(leases ?? fallbackLeases);
  const hasActiveBuildSlots = $derived(
    Boolean(activeLeases && (activeLeases.holders.length > 0 || activeLeases.queue.length > 0)),
  );
</script>

{#if activeLeases && hasActiveBuildSlots}
  <div class="space-y-2" data-testid="host-load-leases">
    <h4 class="gp-label">Build slots</h4>
    {#if activeLeases.holders.length > 0}
      <HealthTable caption="Builds holding a slot" columns={HOLDER_COLUMNS}>
        {#each activeLeases.holders as holder (holder.slot)}
          <tr>
            {#each holderCells(holder, activeLeases.now_mono_ns) as cell, at (at)}
              <td class="px-3 py-1.5 break-all {at === 0 ? 'text-textPrimary' : 'text-textMuted'}">{cell}</td>
            {/each}
          </tr>
        {/each}
      </HealthTable>
    {/if}
    {#if activeLeases.queue.length > 0}
      <HealthTable caption="Builds waiting for a slot" columns={WAITER_COLUMNS}>
        {#each keyedList(activeLeases.queue, (w) => w.name) as { item: waiter, key }, place (key)}
          <tr>
            {#each waiterCells(waiter, place, activeLeases.now_mono_ns) as cell, at (at)}
              <td class="px-3 py-1.5 break-all {at === 0 ? 'text-textPrimary' : 'text-textMuted'}">{cell}</td>
            {/each}
          </tr>
        {/each}
      </HealthTable>
    {/if}
  </div>
{/if}
