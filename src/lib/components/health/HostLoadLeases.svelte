<script lang="ts">
  /**
   * Build slots and idle-session summary in Health (`docs/LOAD_GOVERNOR.md`, card 1d).
   *
   * Reads the lease directory and the activity classifier while it is on
   * screen. Both reads settle independently so a failure in one never hides
   * the other, and the idle report feeds the unified Agent sessions table in
   * `HostLoadSection.svelte`.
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
    capacityLine,
    holderCells,
    missesLine,
    overflowLine,
    unleasedLine,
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
    leasesError = $bindable<FailureCopy | null>(null),
    idleError = $bindable<FailureCopy | null>(null),
    loaded = $bindable(false),
  }: {
    leases?: LeaseStatus | null;
    idle?: IdleReport | null;
    leasesError?: FailureCopy | null;
    idleError?: FailureCopy | null;
    loaded?: boolean;
  } = $props();

  let stopRefresh: (() => void) | null = null;

  export async function refresh() {
    const [leasesResult, idleResult] = await Promise.allSettled([
      loadLeaseStatus(),
      loadIdleReport(),
    ]);
    if (leasesResult.status === "fulfilled") {
      leases = leasesResult.value;
      leasesError = null;
    } else {
      leasesError = describeFailure({ verb: "read", object: "build slots" }, leasesResult.reason);
    }
    if (idleResult.status === "fulfilled") {
      idle = idleResult.value;
      idleError = null;
    } else {
      idleError = describeFailure({ verb: "read", object: "idle sessions" }, idleResult.reason);
    }
    loaded = true;
  }

  onMount(() => {
    void refresh();
    stopRefresh = createAdaptiveTimer(() => void refresh(), REFRESH_MS);
  });
  onDestroy(() => {
    stopRefresh?.();
  });
</script>

<div class="space-y-2" data-testid="host-load-leases">
  {#if !loaded && !leases && !idle && !leasesError && !idleError}
    <p role="status" class="text-textMuted" data-testid="host-load-leases-loading">
      Reading build slots and session activity…
    </p>
  {/if}

  {#if leasesError}
    <div role="alert" class="gp-notice" data-tone="warn" data-testid="host-load-leases-fetch-error">
      <div class="min-w-0 flex-1">
        <span class="font-medium">{leasesError.headline}</span>
        {#if leasesError.detail} {leasesError.detail}{/if}
      </div>
    </div>
  {/if}

  {#if leases}
    <h4 class="gp-label">Build slots</h4>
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

    <p class="{leases.misses === null || leases.misses > 0 ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-lease-misses">
      {missesLine(leases)}
    </p>
    <p class="{leases.unleased_running === null || leases.unleased_running > 0 ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-lease-unleased">
      {unleasedLine(leases)}
    </p>
  {/if}

  {#if idleError}
    <div role="alert" class="gp-notice" data-tone="warn" data-testid="host-load-idle-fetch-error">
      <div class="min-w-0 flex-1">
        <span class="font-medium">{idleError.headline}</span>
        {#if idleError.detail} {idleError.detail}{/if}
      </div>
    </div>
  {/if}

  {#if idle}
    <h4 class="gp-label">Idle sessions</h4>
    {#if idle.error}
      <p class="text-warn" data-testid="host-load-idle-error">Sessions couldn't be classified: {idle.error}.</p>
    {:else}
      <p class="text-textMuted" data-testid="host-load-idle-summary">
        {idle.idle} idle for {Math.round(idle.idle_after_s / 60)} min or more, {idle.unknown} not known either way.
        A session is idle only when it reported that it is waiting, its processes are nearly still and its terminal
        is quiet; anything Waylode couldn't read counts as not known.
      </p>
    {/if}
    {#if idle.sessions.length > 0}
      <p class="text-textMuted">
        Park is offered once a session has been idle for {Math.round(idle.park_after_s / 60)} min. It closes the
        terminal after you confirm in a system dialog, and keeps the conversation so Resume can reopen it. Nothing
        is parked on its own.
      </p>
    {/if}
  {/if}
</div>
