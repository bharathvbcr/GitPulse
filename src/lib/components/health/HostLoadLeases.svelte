<script lang="ts">
  /**
   * Build slots polling and active exception tables in Health
   * (`docs/LOAD_GOVERNOR.md`, card 1d).
   *
   * Polls `cmd_host_load_leases` and `cmd_host_load_idle` on the 10 s adaptive
   * cadence and binds the results up to `HostLoadSection` so the headline
   * strip, unified Agent sessions table, warnings, and System diagnostics share
   * one poll. Only active Build slots holders and queue tables render here,
   * and only when non-empty. Agent launches waiting in the cross-process
   * launch lease pool (`waylode-hook lease --pool=launch` callers outside this
   * window) render below them, also only when non-empty, each with Cancel; the
   * Host-Load Governor's in-app launch queue is shown by `HostLoadSection`.
   */
  import { onDestroy, onMount } from "svelte";
  import { keyedList } from "../../ui/eachKeys";
  import HealthTable from "./HealthTable.svelte";
  import {
    cancelLeaseLaunchTicket,
    loadIdleReport,
    loadLeaseStatus,
    type IdleReport,
    type LeaseStatus,
  } from "../../stores/hostLoadStore";
  import {
    holderCells,
    launchCapacityLine,
    launchWaiterCells,
    waiterCells,
  } from "../../health/leases";
  import { describeFailure, type FailureCopy } from "../../ui/copy/describeFailure";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  // Slower than the card above it: this reads the process table and the lease
  // folder, and a build slot changes hands over minutes. The timer stops while
  // the window is hidden and reads once when it returns.
  const REFRESH_MS = 10_000;
  const LAUNCH_WAITER_COLUMNS = Object.freeze([
    { label: "Place", width: "w-20" },
    { label: "Source" },
    { label: "Priority", width: "w-28" },
    { label: "Target" },
    { label: "Waiting", width: "w-24" },
    { label: "Action", hideLabel: true, width: "w-24" },
  ]);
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

  let cancellingTicket = $state<string | null>(null);
  let cancelOutcome = $state("");
  let stopRefresh: (() => void) | null = null;
  let destroyed = false;
  let seq = 0;
  let activeRefresh: Promise<void> | null = null;

  export function refresh(): Promise<void> {
    if (destroyed) return Promise.resolve();
    if (activeRefresh) return activeRefresh;
    const token = ++seq;
    const flight = (async () => {
      try {
        const [nextLeases, nextIdle] = await Promise.all([loadLeaseStatus(), loadIdleReport()]);
        if (destroyed || token !== seq) return;
        leases = nextLeases;
        idle = nextIdle;
        error = null;
      } catch (cause) {
        if (destroyed || token !== seq) return;
        error = describeFailure({ verb: "read", object: "build slots" }, cause);
      }
    })().finally(() => {
      if (activeRefresh === flight) activeRefresh = null;
    });
    activeRefresh = flight;
    return flight;
  }

  onMount(() => {
    void refresh();
    stopRefresh = createAdaptiveTimer(() => void refresh(), REFRESH_MS);
  });
  onDestroy(() => {
    destroyed = true;
    seq += 1;
    stopRefresh?.();
  });

  /**
   * Re-read after a mutation (for example a park): a read already in flight
   * may predate the change, so its result is discarded before a fresh read.
   */
  export async function refreshAfterChange(): Promise<void> {
    seq += 1;
    const pending = activeRefresh;
    if (pending) {
      await pending.catch(() => undefined);
    }
    if (!destroyed) await refresh();
  }

  async function cancelLaunch(ticketName: string) {
    cancellingTicket = ticketName;
    cancelOutcome = "";
    try {
      const removed = await cancelLeaseLaunchTicket(ticketName);
      if (!destroyed) {
        cancelOutcome = removed ? "Queued launch cancelled." : "That queued launch is no longer waiting.";
      }
    } catch (cause) {
      if (!destroyed) cancelOutcome = cause instanceof Error ? cause.message : String(cause);
    } finally {
      if (!destroyed) {
        cancellingTicket = null;
        void refreshAfterChange();
      }
    }
  }

  const activeLeases = $derived(leases ?? fallbackLeases);
  const hasActiveBuildSlots = $derived(
    Boolean(activeLeases && (activeLeases.holders.length > 0 || activeLeases.queue.length > 0)),
  );
  const launchWaiters = $derived(activeLeases?.launch_queue ?? []);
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

{#if activeLeases && (launchWaiters.length > 0 || activeLeases.launch_error || cancelOutcome)}
  <div class="space-y-2" data-testid="host-load-launch-leases">
    <h4 class="gp-label">Agent launches waiting for a launch slot</h4>
    <p
      class="{(activeLeases.launch_capacity ?? activeLeases.capacity).refuses ? 'text-warn' : 'text-textMuted'}"
      data-testid="host-load-launch-capacity"
    >
      {launchCapacityLine(activeLeases)}
    </p>
    {#if activeLeases.launch_error}
      <p class="text-warn" data-testid="host-load-launch-error">
        The launch queue directory couldn't be read: {activeLeases.launch_error}.
      </p>
    {/if}
    {#each activeLeases.launch_unreadable ?? [] as why (why)}
      <p class="text-warn">{why}</p>
    {/each}
    {#if launchWaiters.length > 0}
      <HealthTable caption="Agent launches waiting for a launch slot" columns={LAUNCH_WAITER_COLUMNS}>
        {#each keyedList(launchWaiters, (w) => w.name) as { item: waiter, key }, place (key)}
          {@const row = launchWaiterCells(waiter, place, activeLeases.now_mono_ns)}
          <tr data-testid="host-load-launch-row">
            <td class="px-3 py-1.5 font-mono text-textPrimary">{row.position}</td>
            <td class="px-3 py-1.5 text-textPrimary break-all">{row.source}</td>
            <td class="px-3 py-1.5 text-textMuted">{row.priority}</td>
            <td class="px-3 py-1.5 font-mono text-textMuted break-all">{row.target}</td>
            <td class="px-3 py-1.5 font-mono text-textMuted">{row.waiting}</td>
            <td class="px-3 py-1.5 text-right">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={cancellingTicket !== null}
                onclick={() => void cancelLaunch(waiter.name)}
                data-testid="host-load-cancel-launch"
              >
                {cancellingTicket === waiter.name ? "Cancelling" : "Cancel"}
              </button>
            </td>
          </tr>
        {/each}
      </HealthTable>
    {/if}
    {#if cancelOutcome}
      <p class="text-textMuted" data-testid="host-load-cancel-outcome">{cancelOutcome}</p>
    {/if}
  </div>
{/if}
