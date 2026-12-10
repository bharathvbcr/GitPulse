<script lang="ts">
  /**
   * Host load in Health: operational controls, headline readings, unified
   * agent sessions, active exceptions, and folded system diagnostics
   * (`docs/LOAD_GOVERNOR.md`).
   *
   * Machine-wide, not per repository, which the section's summary says. It
   * reads the status while it is on screen, every few seconds; the sampler
   * itself runs whether or not anyone is looking.
   *
   * Operational controls (Governor, Memory protection, Manvi steward) sit at
   * the top above raw telemetry. Overlapping session tables (`procs.sessions`,
   * `procs.trees`, `idle.sessions`) merge into one `Agent sessions` table with
   * inline `Park`, and low-level kernel diagnostics fold into a collapsed
   * `System diagnostics` disclosure at the bottom while all active warnings
   * remain visible above the fold.
   */
  import { onDestroy, onMount, type Snippet } from "svelte";
  import { RefreshCw } from "@lucide/svelte";
  import { keyedList } from "../../ui/eachKeys";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";
  import BrandMark from "../BrandMark.svelte";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";
  import HealthTable from "./HealthTable.svelte";
  import HostLoadLeases from "./HostLoadLeases.svelte";
  import {
    admitAnyway,
    cancelQueuedLaunch,
    hostLoadStatus,
    parkSession,
    refreshHostLoad,
    terminateOrphan,
    type IdleReport,
    type LeaseStatus,
    type Orphan,
    type QueuedLaunch,
  } from "../../stores/hostLoadStore";
  import {
    isMasterStewardEnabled,
    manviSteward,
    refreshManviSteward,
    runManviStewardNow,
  } from "../../stores/stewardStore";
  import { redactDiagnosticText } from "../../diagnostics/diagnostics";
  import { manviFocusHint } from "../../ui/manviFocus";
  import { openManviFocus } from "../../ui/openManviFocus";
  import {
    admissionLine,
    execLatencyLine,
    fillRateLine,
    governorLine,
    bytes,
    bytesPerSecond,
    describeReading,
    fastestWriter,
    formatAge,
    formatOrdinal,
    formatQueueWait,
    levelLabel,
    memguardLine,
    previousBootLines,
    queuedBindingDescription,
    sensorStateLabel,
    traceRow,
  } from "../../health/hostLoad";
  import {
    capacityLine,
    missesLine,
    overflowLine,
    unleasedLine,
  } from "../../health/leases";
  import {
    agentSessionsSummary,
    mergeHostLoadSessions,
  } from "../../health/hostLoadSessions";
  import { describeFailure, describeFailureText, type FailureCopy } from "../../ui/copy/describeFailure";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { hostPlatform } from "../../stores/platformStore";
  import { fileManagerName } from "../../ui/platformCopy";

  const REFRESH_MS = 4_000;
  const SESSION_COLUMNS = Object.freeze([
    { label: "Agent" },
    { label: "Directory" },
    { label: "Started by" },
    { label: "Memory & Disk" },
    { label: "State" },
    { label: "Action", hideLabel: true, width: "w-24" },
  ]);
  const TRACE_COLUMNS = Object.freeze([
    { label: "Time" },
    { label: "Memory pressure" },
    { label: "Governor" },
    { label: "Swap used" },
    { label: "Load" },
    { label: "Free disk" },
    { label: "Started here" },
  ]);
  const FOREIGN_COLUMNS = Object.freeze([
    { label: "Process" },
    { label: "PID" },
    { label: "Memory" },
  ]);
  const ORPHAN_COLUMNS = Object.freeze([
    { label: "Process" },
    { label: "Worktree" },
    { label: "Running" },
    { label: "CPU" },
    { label: "Memory" },
    { label: "Action", hideLabel: true, width: "w-32" },
  ]);
  const LAUNCH_QUEUE_COLUMNS = Object.freeze([
    { label: "Place" },
    { label: "Launch" },
    { label: "Priority" },
    { label: "Waiting for" },
    { label: "Elapsed" },
    { label: "Action", hideLabel: true, width: "w-24" },
  ]);

  let {
    relief,
    initialLeases = null,
    initialIdle = null,
  }: {
    /** Memory protection controls rendered inside the top operational summary. */
    relief?: Snippet;
    /** Optional SSR/test seed for build leases before the 10 s poller runs. */
    initialLeases?: LeaseStatus | null;
    /** Optional SSR/test seed for idle classification before the 10 s poller runs. */
    initialIdle?: IdleReport | null;
  } = $props();

  let error = $state<FailureCopy | null>(null);
  /** Which process tables the reader expanded; each opens on LIST_PREVIEW_ROWS rows. */
  let expanded = $state({ sessions: false, foreign: false, orphans: false });
  let confirming = $state<number | null>(null);
  let terminating = $state(false);
  let outcome = $state("");
  let stopRefresh: (() => void) | null = null;

  let polledLeases = $state<LeaseStatus | null>(null);
  let polledIdle = $state<IdleReport | null>(null);
  let leasesError = $state<FailureCopy | null>(null);
  let leasesView = $state<{ refresh: () => Promise<void>; refreshAfterChange: () => Promise<void> } | null>(null);
  let parking = $state<string | null>(null);
  let parkOutcome = $state("");

  const status = $derived($hostLoadStatus);
  const snap = $derived(status?.snapshot ?? null);
  const host = $derived(snap?.host ?? null);
  const fillLine = $derived(status ? fillRateLine(snap, status.governor.disk_fill) : null);
  const procs = $derived(status?.procs ?? null);
  const launchQueue = $derived(status?.launch_queue ?? []);
  const leases = $derived(polledLeases ?? initialLeases);
  const idle = $derived(polledIdle ?? initialIdle);
  const leaseOverflow = $derived(leases ? overflowLine(leases) : null);
  const mergedSessions = $derived(mergeHostLoadSessions(procs, idle));
  const fastest = $derived(procs ? fastestWriter(procs.sessions, procs.sessions_truncated) : null);
  const steward = $derived($manviSteward);
  const latestStewardTick = $derived(steward.history.length > 0 ? steward.history[0] : null);
  const stewardAnyEnabled = $derived(
    isMasterStewardEnabled(steward.settings, steward.env_forced),
  );

  let stewardRunning = $state(false);
  let stewardError = $state<FailureCopy | null>(null);

  function humanizeStewardToken(value: string): string {
    return value.replaceAll("_", " ").trim();
  }

  function formatStewardTime(ms: number | null): string {
    if (ms === null || ms <= 0) return "Not checked yet";
    return new Date(ms).toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
  }

  function stewardSummaryLine(): string {
    const mins = Math.max(1, Math.round(steward.settings.interval_secs / 60));
    if (!stewardAnyEnabled) {
      return "Switched off in Settings";
    }
    if (steward.manvi_state === "ready") {
      const mode = steward.manvi_mode === "cloud" ? "cloud" : "local";
      return `Active (${mode} · ${steward.manvi_model}) · checks every ${mins} min`;
    }
    if (steward.manvi_state === "rejected") {
      return "Anthropic rejected the API key";
    }
    if (steward.manvi_state === "deferred" || steward.manvi_state === "failed" || steward.manvi_state === "unchecked") {
      return steward.manvi_state === "unchecked"
        ? "Manvi model not checked yet"
        : "Couldn't check Manvi model right now";
    }
    if (steward.manvi_state === "not_installed" || steward.manvi_state === "needs_update") {
      return "Manvi unavailable on this computer";
    }
    return "Manvi model not configured yet";
  }

  async function refreshSteward() {
    try {
      await refreshManviSteward(null);
      stewardError = null;
    } catch (cause) {
      stewardError = describeFailure({ verb: "read", object: "Manvi steward status" }, cause);
    }
  }

  async function runStewardCheck() {
    if (stewardRunning || steward.running) return;
    stewardRunning = true;
    stewardError = null;
    try {
      await runManviStewardNow(null);
    } catch (cause) {
      stewardError = describeFailure({ verb: "run", object: "Manvi steward check" }, cause);
    } finally {
      stewardRunning = false;
    }
  }

  async function refresh() {
    try {
      await refreshHostLoad();
      error = null;
    } catch (cause) {
      error = describeFailure({ verb: "read", object: "host load" }, cause);
    }
  }

  onMount(() => {
    void refresh();
    void refreshSteward();
    // Stops while the window is hidden and refreshes once when it returns.
    stopRefresh = createAdaptiveTimer(() => void refresh(), REFRESH_MS);
  });
  onDestroy(() => {
    stopRefresh?.();
  });

  let admitting = $state(false);
  let admitOutcome = $state("");
  let cancellingTicket = $state<string | null>(null);
  let queueOutcome = $state("");

  async function cancelQueued(entry: QueuedLaunch) {
    cancellingTicket = entry.ticket_id;
    queueOutcome = "";
    try {
      const removed = await cancelQueuedLaunch(entry.ticket_id);
      queueOutcome = removed
        ? `Cancelled queued launch (${entry.label}).`
        : "That launch was already admitted or removed.";
    } catch (cause) {
      queueOutcome = describeFailureText({ verb: "cancel", object: "queued launch" }, cause);
    } finally {
      cancellingTicket = null;
    }
  }

  /** A person's "Admit anyway": the backend asks in a native dialog, then admits for two minutes. */
  async function admit() {
    admitting = true;
    admitOutcome = "";
    try {
      admitOutcome = await admitAnyway();
    } catch (cause) {
      admitOutcome = describeFailureText({ verb: "admit", object: "new runs" }, cause);
    } finally {
      admitting = false;
    }
  }

  async function terminate(orphan: Orphan) {
    if (confirming !== orphan.pid) {
      confirming = orphan.pid;
      return;
    }
    terminating = true;
    outcome = "";
    try {
      outcome = await terminateOrphan(orphan.pid, orphan.start_us);
    } catch (cause) {
      outcome = describeFailureText({ verb: "terminate", object: "that process" }, cause);
    } finally {
      terminating = false;
      confirming = null;
    }
  }

  async function park(terminalSession: string) {
    parking = terminalSession;
    parkOutcome = "";
    try {
      parkOutcome = await parkSession(terminalSession);
    } catch (cause) {
      parkOutcome = cause instanceof Error ? cause.message : String(cause);
    } finally {
      parking = null;
      void leasesView?.refreshAfterChange();
    }
  }

  const PLATFORM_LABEL = {
    governed: "Measured and governed on this computer",
    advise:
      "Measured through pressure-stall information and advised on, never governed (not yet verified on a real host of this kind)",
    unavailable: "This computer has no host-load sensor",
  } as const;

  function roleLine(): string {
    if (!status) return "";
    const writer = status.writer;
    switch (status.role) {
      case "writer":
        return `This Waylode samples (pid ${writer?.pid ?? "?"}, ${writer?.path ?? "unknown path"})`;
      case "reader":
        return writer
          ? `Another Waylode samples: pid ${writer.pid}, ${writer.path} (version ${writer.version})`
          : "Another Waylode holds the sampler; it has not written yet";
      case "not_sampling":
        return "No sampler runs in this process";
      case "unsupported":
        return "No sampler on this platform";
    }
  }
</script>

<div class="space-y-3 text-meta" data-testid="host-load">
  {#if error}
    <div role="alert" class="gp-notice" data-tone="warn">
      <div class="min-w-0 flex-1">
        <span class="font-medium">{error.headline}</span>
        {#if error.detail}{error.detail}{/if}
      </div>
    </div>
  {/if}
  {#if !status}
    <p class="text-textMuted">Reading host load…</p>
    {@render relief?.()}
  {:else}
    <!-- Operational summary: status, governor, memory protection, and Manvi steward above telemetry -->
    <div class="space-y-2.5" data-testid="host-load-summary">
      <div class="rounded-2xl border border-edge bg-surface p-3 shadow-card space-y-1" data-testid="host-load-governor">
        <p class="text-textPrimary font-medium" data-testid="host-load-sensor">
          Memory pressure {levelLabel(status.sensor.level)} · sensor {sensorStateLabel(status.sensor.state, status.sensor.age_ms)}
          {#if status.sensor.enabled === false}
            · switched off in Settings
          {/if}
        </p>
        {#if status.sensor.reason}
          <p class="text-warn">{status.sensor.reason}</p>
        {/if}
        <p class="text-textPrimary font-medium" data-testid="host-load-governor-shedding">{governorLine(status.governor)}</p>
        <p class="{status.governor.verdict.admit ? 'text-textMuted' : 'text-warn'}" data-testid="host-load-governor-admission">{admissionLine(status.governor, launchQueue.length)}</p>
        <p class="text-textMuted" data-testid="host-load-exec-latency">{execLatencyLine(status.governor)}</p>
        {#if fillLine}
          <p class="{status.governor.disk_fill?.tier === 'severe' ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-disk-fill">{fillLine}</p>
        {/if}
        {#if status.governor.verdict.reason === "sensor_unavailable"}
          <p class="text-warn">New runs are admitted and nothing extra is shed while the sensor cannot be read.</p>
        {/if}
        {#if !status.governor.verdict.admit && status.governor.override_remaining_s === null}
          <div class="flex flex-wrap items-center gap-2 pt-1">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={admitting}
              onclick={() => void admit()}
              data-testid="host-load-admit-anyway"
            >Admit anyway</button>
            <span class="text-textMuted">Asks in a system dialog; admits new runs for two minutes.</span>
          </div>
        {/if}
        {#if admitOutcome}
          <p class="text-textMuted" data-testid="host-load-admit-outcome">{admitOutcome}</p>
        {/if}
      </div>

      {@render relief?.()}

      <div class="rounded-2xl border border-edge bg-surface p-3 shadow-card space-y-2" data-testid="host-load-steward">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2 min-w-0">
            <BrandMark mark="manvi" size={15} class="shrink-0" />
            <h4 class="gp-label">Manvi system steward</h4>
          </div>
          <div class="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1.5"
              data-size="sm"
              data-testid="host-load-steward-run"
              disabled={stewardRunning || steward.running}
              onclick={() => void runStewardCheck()}
              title="Run one Manvi steward check immediately"
            >
              <RefreshCw size={12} class={stewardRunning || steward.running ? "animate-spin" : ""} />
              <span>Run check</span>
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="host-load-steward-configure"
              onclick={() => openManviFocus("steward")}
              title={manviFocusHint("steward")}
            >
              Open Settings
            </button>
          </div>
        </div>

        <p class="text-textMuted" data-testid="host-load-steward-summary">
          {stewardSummaryLine()}
        </p>

        {#if steward.critical_throttle_active}
          <div class="gp-notice" data-tone="warn" data-testid="host-load-steward-throttle">
            <div class="min-w-0 flex-1">
              <div class="font-medium">
                Critical slowdown active · {steward.throttled_count} agent worker {steward.throttled_count === 1 ? "process" : "processes"} throttled
              </div>
              <p class="text-textMuted text-micro">
                Heavy build commands are queued or refused and rapid shell calls are paced until severe pressure clears.
              </p>
            </div>
          </div>
        {/if}

        {#if latestStewardTick}
          <div class="space-y-1 text-micro" data-testid="host-load-steward-last-tick">
            <p class="text-textPrimary font-medium">
              Last check: {formatStewardTime(latestStewardTick.ran_at_ms)} · {humanizeStewardToken(latestStewardTick.outcome)}
              {#if latestStewardTick.tier && latestStewardTick.tier !== "clear"}
                ({humanizeStewardToken(latestStewardTick.tier)}{latestStewardTick.binding && latestStewardTick.binding !== "none" ? ` · ${humanizeStewardToken(latestStewardTick.binding)}` : ""})
              {/if}
              {#if latestStewardTick.reclaimed_bytes > 0}
                · Reclaimed {bytes(latestStewardTick.reclaimed_bytes)}
              {/if}
            </p>
            <p class="text-textMuted">{redactDiagnosticText(latestStewardTick.summary)}</p>
            {#if latestStewardTick.directive}
              <p class="text-textPrimary leading-relaxed" data-testid="host-load-steward-directive">
                {redactDiagnosticText(latestStewardTick.directive)}
              </p>
            {/if}
          </div>
        {/if}

        {#if stewardError}
          <div role="status" class="gp-notice" data-tone="unknown" data-testid="host-load-steward-error">
            <div class="min-w-0 flex-1">
              <span class="font-medium">{stewardError.headline}</span>
              {#if stewardError.detail} {stewardError.detail}{/if}
            </div>
          </div>
        {/if}
      </div>
    </div>

    {#if launchQueue.length > 0}
      <div class="rounded-2xl border border-warn/35 bg-warn/5 p-3 shadow-card space-y-2" data-testid="host-load-launch-queue">
        <div class="flex items-center justify-between gap-2">
          <h4 class="gp-label">Queued launches ({launchQueue.length})</h4>
          <span class="text-textMuted">Admitted one at a time when host load clears</span>
        </div>
        <HealthTable caption="Agent launches waiting for host load" columns={LAUNCH_QUEUE_COLUMNS}>
          {#each keyedList(launchQueue, (entry) => entry.ticket_id) as { item: entry, key } (key)}
            <tr>
              <td class="px-3 py-1.5 font-mono text-warn">{formatOrdinal(entry.position)}</td>
              <td class="px-3 py-1.5 text-textPrimary">{entry.label}</td>
              <td class="px-3 py-1.5 text-textMuted">{entry.priority === "interactive" ? "Interactive" : "Subagent"}</td>
              <td class="px-3 py-1.5 text-textMuted">{queuedBindingDescription(entry)}</td>
              <td class="px-3 py-1.5 font-mono text-textMuted">{formatQueueWait(entry.waited_s)}</td>
              <td class="px-3 py-1.5">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={cancellingTicket === entry.ticket_id}
                  onclick={() => void cancelQueued(entry)}
                  data-testid="host-load-cancel-queued"
                >Cancel</button>
              </td>
            </tr>
          {/each}
        </HealthTable>
        {#if queueOutcome}
          <p class="text-textMuted" data-testid="host-load-queue-outcome">{queueOutcome}</p>
        {/if}
      </div>
    {:else if queueOutcome}
      <p class="text-textMuted" data-testid="host-load-queue-outcome">{queueOutcome}</p>
    {/if}

    <!-- Active warnings: always surfaced above the collapsed diagnostics block -->
    {#if status.problems.length > 0 || (procs && (!procs.ok || procs.memguard.warn || procs.memguard.warnings.length > 0)) || leasesError || leases?.error || (leases && leases.unreadable.length > 0) || leases?.links_missing || leaseOverflow || idle?.error}
      <div class="space-y-1.5" data-testid="host-load-warnings">
        {#each status.problems as problem (problem)}
          <p class="text-warn">{problem}</p>
        {/each}
        {#if procs && !procs.ok}
          <div role="status" class="gp-notice" data-tone="unknown">
            <div class="min-w-0 flex-1">
              <span class="font-medium">Couldn't read the process table.</span>
              {#if procs.error} {procs.error}.{/if}
              Sessions and memory use below are unknown, not zero.
            </div>
          </div>
        {/if}
        {#if procs && procs.memguard.warn}
          <p class="text-warn" data-testid="host-load-memguard-warn">{memguardLine(procs.memguard)}</p>
        {/if}
        {#if procs}
          {#each procs.memguard.warnings as warning (warning)}
            <p class="text-warn">{warning}</p>
          {/each}
        {/if}
        {#if leasesError}
          <p class="text-warn">{leasesError.headline}{#if leasesError.detail} {leasesError.detail}{/if}</p>
        {/if}
        {#if leases?.error}
          <p class="text-warn" data-testid="host-load-lease-error">
            The slot directory couldn't be read: {leases.error}. Builds are not being counted.
          </p>
        {/if}
        {#if leases}
          {#each leases.unreadable as why (why)}
            <p class="text-warn">{why}</p>
          {/each}
        {/if}
        {#if leases?.links_missing}
          <p class="text-warn" data-testid="host-load-lease-links">
            The cargo and go wrappers are not in place: {leases.links_missing}
          </p>
        {/if}
        {#if leaseOverflow}
          <p class="text-warn" data-testid="host-load-lease-overflow">{leaseOverflow}</p>
        {/if}
        {#if idle?.error}
          <p class="text-warn" data-testid="host-load-idle-error">Sessions couldn't be classified: {idle.error}.</p>
        {/if}
      </div>
    {/if}

    <!-- 6-item headline strip -->
    {#if host && snap}
      <dl class="grid grid-cols-2 @2xl:grid-cols-3 gap-2 rounded-2xl border border-edge bg-surface p-3 shadow-card" data-testid="host-load-readings">
        <div><dt class="text-textMuted">Memory used</dt><dd class="text-textPrimary">{describeReading(host.memory, (m) => `${bytes(m.used_bytes)} of ${describeReading(host.memsize, bytes)}`)}</dd></div>
        <div><dt class="text-textMuted">Swap used</dt><dd class="text-textPrimary">{describeReading(host.swap_used, bytes)} of {describeReading(host.swap_total, bytes)}</dd></div>
        <div title={`Measures immediate unallocated space available to Waylode; ${fileManagerName($hostPlatform.os)} may report more by counting purgeable caches.`}><dt class="text-textMuted">Free disk</dt><dd class="text-textPrimary" data-testid="host-load-free-disk">{host.free_disk.status === "value" && host.total_disk?.status === "value" ? `${bytes(host.free_disk.value)} of ${bytes(host.total_disk.value)}` : describeReading(host.free_disk, bytes)}</dd></div>
        <div><dt class="text-textMuted">CPU usage</dt><dd class="text-textPrimary">{describeReading(host.cpu_usage, (c) => `${c.total_pct.toFixed(1)}% (user ${c.user_pct.toFixed(1)}% · sys ${c.system_pct.toFixed(1)}%)`)}</dd></div>
        <div><dt class="text-textMuted">Agent sessions</dt><dd class="text-textPrimary" data-testid="host-load-agent-sessions">{agentSessionsSummary(status)}</dd></div>
        <div>
          <dt class="text-textMuted">Build slots</dt>
          {#if leases}
            <dd class="{leases.capacity.refuses ? 'text-warn' : 'text-textPrimary'}" data-testid="host-load-lease-capacity">{capacityLine(leases)}</dd>
          {:else}
            <dd class="text-textMuted">Reading…</dd>
          {/if}
        </div>
      </dl>
    {/if}

    <!-- Unified Agent sessions table -->
    {#if mergedSessions.sessions.length > 0 || mergedSessions.unmatchedTrees.length > 0 || (idle && !idle.error) || parkOutcome}
      <div class="space-y-2" data-testid="host-load-sessions">
        <h4 class="gp-label">Agent sessions</h4>
        {#if fastest}
          <p class="text-textPrimary" data-testid="host-load-fastest-writer">{fastest.line}</p>
          <p class="text-textMuted">
            This is the session whose processes wrote the most over the last tick, not the folder that grew. A
            process that started and ended between two ticks is not counted, so the rate is a floor.
          </p>
        {/if}
        {#if idle && !idle.error}
          <p class="text-textMuted" data-testid="host-load-idle-summary">
            {idle.idle} idle for {Math.round(idle.idle_after_s / 60)} min or more, {idle.unknown} not known either way.
            A session is idle only when it reported that it is waiting, its processes are nearly still and its terminal
            is quiet; anything Waylode couldn't read counts as not known.
          </p>
        {/if}
        {#if mergedSessions.sessions.length > 0}
          <HealthTable caption="Agent sessions running on this machine" columns={SESSION_COLUMNS}>
            {#each keyedList(previewSlice(mergedSessions.sessions, expanded.sessions, LIST_PREVIEW_ROWS), (s) => s.key) as { item: session, key } (key)}
              <tr>
                <td class="px-3 py-1.5 text-textPrimary">
                  {session.kind} <span class="font-mono text-textMuted">{session.pid}</span>
                </td>
                <td class="px-3 py-1.5 font-mono text-textMuted break-all">{session.cwd ?? "unknown"}</td>
                <td class="px-3 py-1.5 text-textMuted">
                  {session.startedBy}
                  {#if session.tree}
                    <span class="block text-micro">{session.tree.members} {session.tree.members === 1 ? "process" : "processes"}</span>
                  {/if}
                </td>
                <td class="px-3 py-1.5 text-textMuted">
                  {describeReading(session.footprint, bytes)}{session.unreadableMembers > 0 ? ` (+${session.unreadableMembers} unreadable)` : ""}
                  {#if session.writeRate}
                    <span class="block text-micro">{describeReading(session.writeRate, (rate) => `at least ${bytesPerSecond(rate)}`)}</span>
                  {/if}
                </td>
                <td class="px-3 py-1.5 text-textMuted">
                  {session.stateText}
                  {#if session.parkBlocked}
                    <span class="block">Cannot be parked: {session.parkBlocked}.</span>
                  {/if}
                </td>
                <td class="px-3 py-1.5">
                  {#if session.canPark && session.terminalSession}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={parking !== null}
                      onclick={() => session.terminalSession && void park(session.terminalSession)}
                      data-testid="host-load-park"
                    >
                      {parking === session.terminalSession ? "Parking" : "Park"}
                    </button>
                  {:else if session.parkBlocked}
                    <span
                      class="gp-chip"
                      data-tone="neutral"
                      data-testid="host-load-park-blocked"
                      title={session.parkBlocked}
                    >
                      not parkable
                    </span>
                  {/if}
                </td>
              </tr>
            {/each}
          </HealthTable>
          <ListPreviewToggle total={mergedSessions.sessions.length} noun="sessions" bind:expanded={expanded.sessions} />
          {#if procs?.sessions_truncated}
            <p class="text-warn">More sessions are running than one scan describes; the counts above are a floor.</p>
          {/if}
          {#if idle && !idle.error}
            <p class="text-textMuted">
              Park is offered once a session has been idle for {Math.round(idle.park_after_s / 60)} min. It closes the
              terminal after you confirm in a system dialog, and keeps the conversation so Resume can reopen it. Nothing
              is parked on its own.
            </p>
          {/if}
        {/if}
        {#if parkOutcome}
          <p class="text-textMuted" data-testid="host-load-park-outcome">{parkOutcome}</p>
        {/if}
        {#if mergedSessions.unmatchedTrees.length > 0}
          <div class="space-y-1 pt-1" data-testid="host-load-unmatched-trees">
            <h5 class="gp-label">Other process trees Waylode started</h5>
            <ul class="space-y-1 text-textMuted">
              {#each keyedList(mergedSessions.unmatchedTrees, (t) => t.tree) as { item: tree, key } (key)}
                <li class="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 rounded-xl border border-edge bg-surface px-3 py-1.5">
                  <span class="font-mono text-textPrimary">{tree.run_id ? `task ${tree.run_id}` : (tree.session_id ?? tree.tree)}</span>
                  <span>{tree.members} {tree.members === 1 ? "process" : "processes"}</span>
                  <span>· {describeReading(tree.footprint, bytes)}{tree.unreadable_members > 0 ? ` (+${tree.unreadable_members} unreadable)` : ""}</span>
                  <span>· {describeReading(tree.write_rate, bytesPerSecond)}</span>
                </li>
              {/each}
            </ul>
          </div>
        {/if}
      </div>
    {/if}

    <!-- Actionable exception tables: only visible above the disclosure when non-empty -->
    {#if procs && procs.orphans.length > 0}
      <div class="space-y-2" data-testid="host-load-orphans">
        <HealthTable caption="Processes that look orphaned" columns={ORPHAN_COLUMNS}>
          {#each keyedList(previewSlice(procs.orphans, expanded.orphans, LIST_PREVIEW_ROWS), (o) => `${o.pid}:${o.start_us}`) as { item: orphan, key } (key)}
            <tr>
              <td class="px-3 py-1.5 text-textPrimary" title={orphan.exec ?? ""}>{orphan.name} <span class="font-mono text-textMuted">{orphan.pid}</span></td>
              <td class="px-3 py-1.5 font-mono text-textMuted break-all">{orphan.checkout}</td>
              <td class="px-3 py-1.5 text-textMuted">{formatAge(orphan.age_s * 1000)}</td>
              <td class="px-3 py-1.5 text-textMuted">{Math.round(orphan.cpu_ratio * 100)}%</td>
              <td class="px-3 py-1.5 text-textMuted">{describeReading(orphan.footprint, bytes)}</td>
              <td class="px-3 py-1.5">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant={confirming === orphan.pid ? "danger" : undefined}
                  disabled={terminating}
                  onclick={() => void terminate(orphan)}
                  data-testid="host-load-terminate"
                >
                  {confirming === orphan.pid ? "Confirm terminate" : "Terminate"}
                </button>
              </td>
            </tr>
          {/each}
        </HealthTable>
        <ListPreviewToggle total={procs.orphans.length} noun="processes" bind:expanded={expanded.orphans} />
        <p class="text-textMuted">
          Each has no parent left, works in a git worktree, belongs to no agent session or Waylode run, and has
          kept a CPU busy for most of its life. Waylode only lists them; Terminate asks you to confirm in a system
          dialog, then sends SIGTERM after checking again that it is still the same process.
        </p>
      </div>
    {/if}
    {#if outcome}
      <p class="text-textMuted" data-testid="host-load-terminate-outcome">{outcome}</p>
    {/if}

    <HostLoadLeases
      bind:this={leasesView}
      bind:leases={polledLeases}
      bind:idle={polledIdle}
      bind:error={leasesError}
      fallbackLeases={initialLeases}
    />

    <!-- Collapsed System diagnostics disclosure -->
    <details class="rounded-2xl border border-edge bg-surface p-3 shadow-card" data-testid="host-load-diagnostics">
      <summary class="cursor-pointer select-none font-medium text-textPrimary">System diagnostics</summary>
      <div class="mt-3 space-y-3">
        {#if host && snap}
          <dl class="grid grid-cols-2 @2xl:grid-cols-4 gap-2" data-testid="host-load-diagnostics-readings">
            <div><dt class="text-textMuted">GPU</dt><dd class="text-textPrimary">{describeReading(host.gpu, (g) => `${g.utilization_pct.toFixed(1)}%${g.memory_in_use !== null ? ` · ${bytes(g.memory_in_use)} in use` : ""}`)}</dd></div>
            <div><dt class="text-textMuted">Compressor</dt><dd class="text-textPrimary">{describeReading(host.compressed_bytes, bytes)}{snap.compressor_thrash ? " · thrashing" : ""}</dd></div>
            <div><dt class="text-textMuted">Compressor segments</dt><dd class="text-textPrimary" data-testid="host-load-segments">{describeReading(host.compressor_segments, (s) => `${s.total.toLocaleString()} of ${s.limit.toLocaleString()}`)}</dd></div>
            <div><dt class="text-textMuted">Load (1 / 5 / 15 min)</dt><dd class="text-textPrimary font-mono">{describeReading(host.load, (l) => l.map((v) => v.toFixed(2)).join(" / "))}</dd></div>
            <div><dt class="text-textMuted">CPUs</dt><dd class="text-textPrimary">{describeReading(host.cores, (c) => c.levels > 0 ? `${c.logical} (${c.perf0} + ${c.perf1} by level)` : `${c.logical}`)}</dd></div>
            <div><dt class="text-textMuted">Open files</dt><dd class="text-textPrimary">{describeReading(host.open_files, String)} of {describeReading(host.max_files, String)}</dd></div>
            <div><dt class="text-textMuted">Thermal · power</dt><dd class="text-textPrimary">{describeReading(host.thermal, String)}{host.thermal_temp_c?.status === "value" ? ` (${host.thermal_temp_c.value.toFixed(1)} °C)` : ""} · {describeReading(host.power, (p) => p === "ac" ? "on power" : "on battery")}</dd></div>
            <div><dt class="text-textMuted">Processes</dt><dd class="text-textPrimary">{describeReading(snap.processes, String)}{snap.unreadable_processes > 0 ? ` (${snap.unreadable_processes} unreadable)` : ""}</dd></div>
            <div><dt class="text-textMuted">Started by Waylode</dt><dd class="text-textPrimary">{describeReading(snap.launched_footprint, bytes)} · writing {describeReading(snap.launched_write_rate, bytesPerSecond)}</dd></div>
            <div><dt class="text-textMuted">Other agent sessions</dt><dd class="text-textPrimary">{describeReading(snap.observed_footprint, bytes)}</dd></div>
            <div><dt class="text-textMuted">Claude sessions</dt><dd class="text-textPrimary">{describeReading(snap.claude, (c) => `${c.launched} started here · ${c.observed} other`)}</dd></div>
            <div><dt class="text-textMuted">Codex sessions</dt><dd class="text-textPrimary">{describeReading(snap.codex, (c) => `${c.launched} started here · ${c.observed} other`)}</dd></div>
          </dl>
        {/if}

        <div class="space-y-1">
          <p class="text-textMuted">{PLATFORM_LABEL[status.platform]}</p>
          <p class="text-textMuted font-mono" data-testid="host-load-writer">{roleLine()}</p>
          {#if status.snapshot_path}
            <p class="text-textMuted font-mono break-all" data-testid="host-load-snapshot-path">{status.snapshot_path}</p>
          {/if}
          <p class="text-textMuted">
            Replay-verified; no real memory-pressure event has been observed by this sensor yet.
          </p>
        </div>

        {#if procs}
          <p class="{procs.memguard.warn ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-memguard">
            {memguardLine(procs.memguard)}
          </p>

          {#if procs.foreign_top.length > 0}
            <HealthTable caption="The heaviest processes Waylode did not start" columns={FOREIGN_COLUMNS}>
              {#each keyedList(previewSlice(procs.foreign_top, expanded.foreign, LIST_PREVIEW_ROWS), (p) => String(p.pid)) as { item: proc, key } (key)}
                <tr>
                  <td class="px-3 py-1.5 text-textPrimary">{proc.name}{proc.session ? ` (${proc.session} session)` : ""}</td>
                  <td class="px-3 py-1.5 font-mono text-textMuted">{proc.pid}</td>
                  <td class="px-3 py-1.5 text-textMuted">{bytes(proc.footprint)}</td>
                </tr>
              {/each}
            </HealthTable>
            <ListPreviewToggle total={procs.foreign_top.length} noun="processes" bind:expanded={expanded.foreign} />
            <p class="text-textMuted">
              Memory a virtual machine or a browser takes shows up in the pressure level about 6 s after it is
              allocated, so a sudden jump can appear here before the level moves. Other users' processes cannot be
              measured and are not listed ({procs.other_users} of them).
            </p>
          {/if}
        {/if}

        {#if leases}
          <div class="space-y-1">
            <p class="{leases.misses === null || leases.misses > 0 ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-lease-misses">
              {missesLine(leases)}
            </p>
            <p class="{leases.unleased_running === null || leases.unleased_running > 0 ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-lease-unleased">
              {unleasedLine(leases)}
            </p>
          </div>
        {/if}

        {#if status.previous_boot}
          <div class="space-y-1" data-testid="host-load-previous-boot">
            <h4 class="gp-label">Before the last restart</h4>
            {#each previousBootLines(status.previous_boot) as line (line)}
              <p class="{status.previous_boot.error ? 'text-warn' : 'text-textMuted'}">{line}</p>
            {/each}
            {#if status.previous_boot.records.length > 0}
              <HealthTable caption="The last readings before the previous boot ended" columns={TRACE_COLUMNS}>
                {#each status.previous_boot.records as record, at (`${record.mono_ms}:${at}`)}
                  <tr>
                    {#each traceRow(record) as cell, at (at)}
                      <td class="px-3 py-1.5 {at === 0 ? 'text-textPrimary' : 'text-textMuted'}">{cell}</td>
                    {/each}
                  </tr>
                {/each}
              </HealthTable>
            {/if}
          </div>
        {/if}

        <p class="text-textMuted" data-testid="host-load-sampler">
          Sampler: {status.tick.ticks} ticks · {status.tick.overruns} over 2 s · {status.tick.missed} missed ·
          last {(status.tick.last_us / 1000).toFixed(1)} ms · slowest {(status.tick.max_us / 1000).toFixed(1)} ms ·
          CPU {(status.tick.cpu_ns / 1e9).toFixed(1)} s
        </p>
      </div>
    </details>
  {/if}
</div>
