<script lang="ts">
  /**
   * Build slots in Health > Host load (`docs/LOAD_GOVERNOR.md`, card 1d).
   *
   * Presentation-only for the `Controls` tab: `HostLoadSection` owns the
   * adaptive lease/idle timer so tab switches never re-fetch or lose state,
   * and renders diagnostic lease counters (`misses`, `unleased_running`) on
   * the `Diagnostics` tab and idle sessions with `Park` on the `Sessions` tab.
   */
  import { keyedList } from "../../ui/eachKeys";
  import HealthTable from "./HealthTable.svelte";
  import type { LeaseStatus } from "../../stores/hostLoadStore";
  import {
    capacityLine,
    holderCells,
    overflowLine,
    waiterCells,
  } from "../../health/leases";
  import type { FailureCopy } from "../../ui/copy/describeFailure";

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
    leases = null,
    error = null,
  }: {
    leases?: LeaseStatus | null;
    error?: FailureCopy | null;
  } = $props();
</script>

{#if error || leases}
  <div class="rounded-2xl border border-edge bg-surface p-3 shadow-card space-y-2" data-testid="host-load-leases">
    <h4 class="gp-label">Build slots</h4>
    {#if error}
      <p class="text-warn">{error.headline}{#if error.detail} {error.detail}{/if}</p>
    {/if}

    {#if leases}
      <p class="{leases.capacity.refuses ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-lease-capacity">
        {capacityLine(leases)}
      </p>
      {#if leases.error}
        <p class="text-warn" data-testid="host-load-lease-error">
          The slot directory couldn't be read: {leases.error}. Builds are not being counted.
        </p>
      {/if}
      {#each leases.unreadable as why (why)}
        <p class="text-warn">{why}</p>
      {/each}
      {#if leases.links_missing}
        <p class="text-warn" data-testid="host-load-lease-links">
          The cargo and go wrappers are not in place: {leases.links_missing}
        </p>
      {/if}

      {#if leases.holders.length > 0}
        <HealthTable caption="Builds holding a slot" columns={HOLDER_COLUMNS}>
          {#each leases.holders as holder (holder.slot)}
            <tr>
              {#each holderCells(holder, leases.now_mono_ns) as cell, at (at)}
                <td class="px-3 py-1.5 break-all {at === 0 ? 'text-textPrimary' : 'text-textMuted'}">{cell}</td>
              {/each}
            </tr>
          {/each}
        </HealthTable>
      {/if}
      {#if overflowLine(leases)}
        <p class="text-warn" data-testid="host-load-lease-overflow">{overflowLine(leases)}</p>
      {/if}
      {#if leases.queue.length > 0}
        <HealthTable caption="Builds waiting for a slot" columns={WAITER_COLUMNS}>
          {#each keyedList(leases.queue, (w) => w.name) as { item: waiter, key }, place (key)}
            <tr>
              {#each waiterCells(waiter, place, leases.now_mono_ns) as cell, at (at)}
                <td class="px-3 py-1.5 break-all {at === 0 ? 'text-textPrimary' : 'text-textMuted'}">{cell}</td>
              {/each}
            </tr>
          {/each}
        </HealthTable>
      {/if}
    {/if}
  </div>
{/if}
