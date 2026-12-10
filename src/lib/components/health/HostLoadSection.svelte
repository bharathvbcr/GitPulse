<script lang="ts">
  /**
   * Host load in Health: a persistent compact status bar above three focused
   * tabs (`Controls`, `Sessions`, `Diagnostics`) so operational actions sit
   * immediately at hand without scrolling past kernel telemetry or overlapping
   * session tables (`docs/LOAD_GOVERNOR.md`).
   *
   * Machine-wide, not per repository, which the section's summary says. It
   * reads the status while it is on screen, every few seconds; the sampler
   * itself runs whether or not anyone is looking. All three tabpanels stay
   * mounted (inactive panels use `hidden`) so switching tabs triggers no extra
   * IPC requests and preserves any in-flight confirmation state.
   */
  import { onDestroy, onMount } from "svelte";
  import { RefreshCw } from "@lucide/svelte";
  import { keyedList } from "../../ui/eachKeys";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";
  import { focusTabAt, handleTablistKeydown, panelId, tabId, tabProps } from "../../dom/tablist";
  import BrandMark from "../BrandMark.svelte";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";
  import HealthTable from "./HealthTable.svelte";
  import HostLoadLeases from "./HostLoadLeases.svelte";
  import HostReliefSection from "./HostReliefSection.svelte";
  import {
    admitAnyway,
    hostLoadStatus,
    loadIdleReport,
    loadLeaseStatus,
    parkSession,
    refreshHostLoad,
    terminateOrphan,
    type IdleReport,
    type LeaseStatus,
    type Orphan,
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
    levelLabel,
    memguardLine,
    previousBootLines,
    sensorStateLabel,
    traceRow,
  } from "../../health/hostLoad";
  import {
    computeHostLoadIndicators,
    governorBadge,
    HOST_LOAD_TABS,
    mergeHostLoadSessions,
    type HostLoadTab,
  } from "../../health/hostLoadSessions";
  import { hostRelief, type ReliefOutcome } from "../../health/hostRelief";
  import { activityLine, missesLine, unleasedLine } from "../../health/leases";
  import { describeFailure, type FailureAction, type FailureCopy } from "../../ui/copy/describeFailure";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { hostPlatform } from "../../stores/platformStore";
  import { fileManagerName } from "../../ui/platformCopy";

  const REFRESH_MS = 4_000;
  const LEASES_REFRESH_MS = 10_000;
  const TAB_GROUP = "host-load";

  const UNIFIED_SESSION_COLUMNS = Object.freeze([
    { label: "Agent", width: "w-28" },
    { label: "Directory" },
    { label: "Started by", width: "w-36" },
    { label: "Memory", width: "w-28" },
    { label: "Disk writes", width: "w-32" },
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
  const TREE_COLUMNS = Object.freeze([
    { label: "Run" },
    { label: "Processes" },
    { label: "Memory" },
    { label: "Disk writes" },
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

  let {
    initialTab = "controls",
    initialLeases = null,
    initialIdle = null,
    initialRelief = null,
  }: {
    initialTab?: HostLoadTab;
    initialLeases?: LeaseStatus | null;
    initialIdle?: IdleReport | null;
    initialRelief?: ReliefOutcome | null;
  } = $props();

  /** A failed action as one sentence for an outcome line: headline, then reason. */
  function failureText(action: FailureAction, cause: unknown): string {
    const failure = describeFailure(action, cause);
    return failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
  }

  let selectedTab = $state<HostLoadTab | null>(null);
  const activeTab = $derived<HostLoadTab>(selectedTab ?? initialTab);

  let tablistEl = $state<HTMLElement | null>(null);
  let error = $state<FailureCopy | null>(null);
  /** Which process tables the reader expanded; each opens on LIST_PREVIEW_ROWS rows. */
  let expanded = $state({ sessions: false, trees: false, foreign: false, orphans: false });
  let confirming = $state<number | null>(null);
  let terminating = $state(false);
  let outcome = $state("");
  let stopRefresh: (() => void) | null = null;

  let leases = $state<LeaseStatus | null>(null);
  let idle = $state<IdleReport | null>(null);
  let relief = $state<ReliefOutcome | null>(null);
  let leasesError = $state<FailureCopy | null>(null);
  let parking = $state<string | null>(null);
  let parkOutcome = $state("");
  let stopLeasesRefresh: (() => void) | null = null;
  let unsubRelief: (() => void) | null = null;

  const effectiveLeases = $derived(leases ?? initialLeases);
  const effectiveIdle = $derived(idle ?? initialIdle);
  const effectiveRelief = $derived(relief ?? initialRelief);

  const status = $derived($hostLoadStatus);
  const snap = $derived(status?.snapshot ?? null);
  const host = $derived(snap?.host ?? null);
  const fillLine = $derived(status ? fillRateLine(snap, status.governor.disk_fill) : null);
  const procs = $derived(status?.procs ?? null);
  const fastest = $derived(procs ? fastestWriter(procs.sessions, procs.sessions_truncated) : null);
  const steward = $derived($manviSteward);
  const latestStewardTick = $derived(steward.history.length > 0 ? steward.history[0] : null);
  const stewardAnyEnabled = $derived(
    isMasterStewardEnabled(steward.settings, steward.env_forced),
  );
  const mergedSessions = $derived(mergeHostLoadSessions(procs, effectiveIdle));
  const indicators = $derived(
    status
      ? computeHostLoadIndicators({
          status,
          leases: effectiveLeases,
          leasesError: leasesError !== null,
          idle: effectiveIdle,
          relief: effectiveRelief,
          steward,
        })
      : null,
  );
  const govBadge = $derived(status ? governorBadge(status) : null);

  let stewardRunning = $state(false);
  let stewardError = $state<FailureCopy | null>(null);

  function selectTab(next: HostLoadTab) {
    selectedTab = next;
  }

  function onTablistKeydown(event: KeyboardEvent) {
    const currentIndex = HOST_LOAD_TABS.findIndex((t) => t.id === activeTab);
    const move = handleTablistKeydown(event.key, currentIndex, HOST_LOAD_TABS.length);
    if (!move) return;
    event.preventDefault();
    const target = HOST_LOAD_TABS[move.index];
    if (!target) return;
    selectedTab = target.id;
    focusTabAt(tablistEl, move.index);
  }

  function pressureToneClass(level: string | null): string {
    if (level === "critical") return "text-danger";
    if (level === "warn") return "text-warn";
    return "text-textPrimary";
  }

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

  async function refreshLeases() {
    try {
      const [nextLeases, nextIdle] = await Promise.all([loadLeaseStatus(), loadIdleReport()]);
      leases = nextLeases;
      idle = nextIdle;
      leasesError = null;
    } catch (cause) {
      leasesError = describeFailure({ verb: "read", object: "build slots" }, cause);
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
      void refreshLeases();
    }
  }

  let leasesStarted = false;
  $effect(() => {
    if (status && !leasesStarted) {
      leasesStarted = true;
      void refreshLeases();
      stopLeasesRefresh = createAdaptiveTimer(() => void refreshLeases(), LEASES_REFRESH_MS);
    }
  });

  onMount(() => {
    void refresh();
    void refreshSteward();
    unsubRelief = hostRelief.subscribe((value) => {
      relief = value;
    });
    // Stops while the window is hidden and refreshes once when it returns.
    stopRefresh = createAdaptiveTimer(() => void refresh(), REFRESH_MS);
  });
  onDestroy(() => {
    stopRefresh?.();
    stopLeasesRefresh?.();
    unsubRelief?.();
  });

  let admitting = $state(false);
  let admitOutcome = $state("");

  /** A person's "Admit anyway": the backend asks in a native dialog, then admits for two minutes. */
  async function admit() {
    admitting = true;
    admitOutcome = "";
    try {
      admitOutcome = await admitAnyway();
    } catch (cause) {
      admitOutcome = failureText({ verb: "admit", object: "new runs" }, cause);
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
      outcome = failureText({ verb: "terminate", object: "that process" }, cause);
    } finally {
      terminating = false;
      confirming = null;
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
  {:else}
    <!-- Persistent compact header: pressure level, governor verdict, and live alert pills. -->
    <div
      class="rounded-2xl border border-edge bg-surface px-3 py-2.5 shadow-card space-y-1.5"
      data-testid="host-load-status-bar"
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <p class="font-medium {pressureToneClass(status.sensor.level)}" data-testid="host-load-sensor">
          Memory pressure {levelLabel(status.sensor.level)} · sensor {sensorStateLabel(status.sensor.state, status.sensor.age_ms)}
          {#if status.sensor.enabled === false}
            · switched off in Settings
          {/if}
        </p>
        <div class="flex flex-wrap items-center gap-1.5">
          {#if govBadge}
            <span class="gp-chip" data-kind="label" data-tone={govBadge.tone} data-testid="host-load-governor-pill">
              {govBadge.label}
            </span>
          {/if}
          {#if indicators && indicators.paused > 0}
            <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="host-load-pill-paused">
              {indicators.paused} paused
            </span>
          {/if}
          {#if indicators && indicators.orphans > 0}
            <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="host-load-pill-orphans">
              {indicators.orphans} {indicators.orphans === 1 ? "orphan" : "orphans"}
            </span>
          {/if}
          {#if indicators && indicators.idleCount > 0}
            <span
              class="gp-chip"
              data-kind="label"
              data-tone={indicators.parkableIdle > 0 ? "warn" : "neutral"}
              data-testid="host-load-pill-idle"
            >
              {indicators.idleCount} idle
            </span>
          {/if}
          {#if indicators && indicators.warnings > 0}
            <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="host-load-pill-warnings">
              {indicators.warnings} {indicators.warnings === 1 ? "warning" : "warnings"}
            </span>
          {/if}
        </div>
      </div>
      {#if status.sensor.reason}
        <p class="text-warn">{status.sensor.reason}</p>
      {/if}
    </div>

    <!-- Accessible three-tab switcher: Controls (default), Sessions, Diagnostics. -->
    <div
      bind:this={tablistEl}
      class="gp-segmented inline-flex p-0.5!"
      role="tablist"
      aria-label="Host load sections"
      tabindex="-1"
      onkeydown={onTablistKeydown}
      data-testid="host-load-tablist"
    >
      {#each HOST_LOAD_TABS as tab (tab.id)}
        {@const isActive = activeTab === tab.id}
        {@const props = tabProps(TAB_GROUP, tab.id, isActive)}
        {@const warnCount = indicators ? indicators.tabWarnings[tab.id] : 0}
        {@const showWarn = !isActive && warnCount > 0}
        {@const sessionCount = tab.id === "sessions" ? mergedSessions.sessions.length : 0}
        <button
          type="button"
          role={props.role}
          id={props.id}
          aria-selected={props["aria-selected"]}
          aria-controls={props["aria-controls"]}
          tabindex={props.tabindex}
          data-active={isActive ? "true" : "false"}
          data-testid={`host-load-tab-${tab.id}`}
          title={showWarn ? `${tab.label} (${warnCount} active ${warnCount === 1 ? "alert" : "alerts"})` : tab.label}
          class="gp-seg-btn inline-flex items-center gap-1.5 px-2.5! text-meta"
          onclick={() => selectTab(tab.id)}
        >
          <span>{tab.label}</span>
          {#if sessionCount > 0}
            <span class="font-mono text-micro text-textMuted" data-testid="host-load-sessions-count">
              {sessionCount}
            </span>
          {/if}
          {#if showWarn}
            <span
              class="inline-flex h-1.5 w-1.5 rounded-full bg-warn"
              aria-hidden="true"
              data-testid={`host-load-tab-warning-${tab.id}`}
            ></span>
            <span class="sr-only">{warnCount} {warnCount === 1 ? "alert" : "alerts"}</span>
          {/if}
        </button>
      {/each}
    </div>

    <!-- Tab 1: Controls (default) -->
    <div
      role="tabpanel"
      id={panelId(TAB_GROUP, "controls")}
      aria-labelledby={tabId(TAB_GROUP, "controls")}
      hidden={activeTab !== "controls"}
      class="space-y-3"
      data-testid="host-load-panel-controls"
    >
      <HostReliefSection outcome={effectiveRelief} />

      <div class="rounded-2xl border border-edge bg-surface p-3 shadow-card space-y-1" data-testid="host-load-governor">
        <p class="text-textPrimary font-medium" data-testid="host-load-governor-shedding">{governorLine(status.governor)}</p>
        <p class="{status.governor.verdict.admit ? 'text-textMuted' : 'text-warn'}" data-testid="host-load-governor-admission">{admissionLine(status.governor)}</p>
        <p class="text-textMuted" data-testid="host-load-exec-latency">{execLatencyLine(status.governor)}</p>
        {#if fillLine}
          <p class="{status.governor.disk_fill?.tier === 'severe' ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-disk-fill">{fillLine}</p>
        {/if}
        {#if status.governor.verdict.reason === "sensor_unavailable"}
          <p class="text-warn">New runs are admitted and nothing extra is shed while the sensor cannot be read.</p>
        {/if}
        {#if !status.governor.verdict.admit && status.governor.override_remaining_s === null}
          <div class="flex items-center gap-2 pt-1">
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

      <HostLoadLeases leases={effectiveLeases} error={leasesError} />

      {#if procs && procs.orphans.length > 0}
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
      {/if}
      {#if outcome}
        <p class="text-textMuted" data-testid="host-load-terminate-outcome">{outcome}</p>
      {/if}
    </div>

    <!-- Tab 2: Sessions -->
    <div
      role="tabpanel"
      id={panelId(TAB_GROUP, "sessions")}
      aria-labelledby={tabId(TAB_GROUP, "sessions")}
      hidden={activeTab !== "sessions"}
      class="space-y-3"
      data-testid="host-load-panel-sessions"
    >
      {#if procs && !procs.ok}
        <div role="status" class="gp-notice" data-tone="unknown">
          <div class="min-w-0 flex-1">
            <span class="font-medium">Couldn't read the process table.</span>
            {#if procs.error}{procs.error}.{/if}
            Sessions and memory use below are unknown, not zero.
          </div>
        </div>
      {/if}

      {#if fastest}
        <p class="text-textPrimary" data-testid="host-load-fastest-writer">{fastest.line}</p>
        <p class="text-textMuted">
          This is the session whose processes wrote the most over the last tick, not the folder that grew. A
          process that started and ended between two ticks is not counted, so the rate is a floor.
        </p>
      {/if}

      {#if effectiveIdle}
        {#if effectiveIdle.error}
          <p class="text-warn" data-testid="host-load-idle-error">Sessions couldn't be classified: {effectiveIdle.error}.</p>
        {:else}
          <p class="text-textMuted" data-testid="host-load-idle-summary">
            {effectiveIdle.idle} idle for {Math.round(effectiveIdle.idle_after_s / 60)} min or more, {effectiveIdle.unknown} not known either way.
            A session is idle only when it reported that it is waiting, its processes are nearly still and its terminal
            is quiet; anything Waylode couldn't read counts as not known.
          </p>
        {/if}
      {/if}

      {#if mergedSessions.sessions.length > 0}
        <HealthTable caption="Agent sessions running on this machine" columns={UNIFIED_SESSION_COLUMNS}>
          {#each keyedList(previewSlice(mergedSessions.sessions, expanded.sessions, LIST_PREVIEW_ROWS), (s) => s.key) as { item: session, key } (key)}
            <tr>
              <td class="px-3 py-1.5 text-textPrimary">
                {session.kind} <span class="font-mono text-textMuted">{session.pid}</span>
              </td>
              <td class="px-3 py-1.5 font-mono text-textMuted break-all">{session.cwd ?? "unknown"}</td>
              <td class="px-3 py-1.5 text-textMuted">
                {session.startedBy}
                {#if session.tree && session.members !== null}
                  <span class="block text-micro">{session.members} {session.members === 1 ? "process" : "processes"}</span>
                {/if}
              </td>
              <td class="px-3 py-1.5 text-textMuted">
                {describeReading(session.footprint, bytes)}{session.unreadableMembers > 0 ? ` (+${session.unreadableMembers} unreadable)` : ""}
              </td>
              <td class="px-3 py-1.5 text-textMuted">
                {session.writeRate ? describeReading(session.writeRate, (rate) => `at least ${bytesPerSecond(rate)}`) : "—"}
              </td>
              <td class="px-3 py-1.5 text-textMuted">
                {#if session.idle}
                  {activityLine(session.idle)}
                  {#if session.idle.activity.state === "idle" && session.idle.park_blocked}
                    <span class="block">Cannot be parked: {session.idle.park_blocked}.</span>
                  {/if}
                {:else}
                  —
                {/if}
              </td>
              <td class="px-3 py-1.5">
                {#if session.canPark && session.idle?.terminal_session}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={parking !== null}
                    onclick={() => session.idle?.terminal_session && void park(session.idle.terminal_session)}
                    data-testid="host-load-park"
                  >
                    {parking === session.idle.terminal_session ? "Parking" : "Park"}
                  </button>
                {/if}
              </td>
            </tr>
          {/each}
        </HealthTable>
        <ListPreviewToggle total={mergedSessions.sessions.length} noun="sessions" bind:expanded={expanded.sessions} />
        {#if effectiveIdle}
          <p class="text-textMuted">
            Park is offered once a session has been idle for {Math.round(effectiveIdle.park_after_s / 60)} min. It closes the
            terminal after you confirm in a system dialog, and keeps the conversation so Resume can reopen it. Nothing
            is parked on its own.
          </p>
        {/if}
        {#if procs?.sessions_truncated}
          <p class="text-warn">More sessions are running than one scan describes; the counts above are a floor.</p>
        {/if}
      {:else if !procs || procs.ok}
        <p class="text-textMuted" data-testid="host-load-sessions-empty">No agent sessions running right now.</p>
      {/if}

      {#if parkOutcome}
        <p class="text-textMuted" data-testid="host-load-park-outcome">{parkOutcome}</p>
      {/if}

      {#if mergedSessions.unmatchedTrees.length > 0}
        <HealthTable caption="Process trees Waylode started" columns={TREE_COLUMNS}>
          {#each keyedList(previewSlice(mergedSessions.unmatchedTrees, expanded.trees, LIST_PREVIEW_ROWS), (t) => t.tree) as { item: tree, key } (key)}
            <tr>
              <td class="px-3 py-1.5 font-mono text-textPrimary">{tree.run_id ? `task ${tree.run_id}` : (tree.session_id ?? tree.tree)}</td>
              <td class="px-3 py-1.5 text-textMuted">{tree.members}</td>
              <td class="px-3 py-1.5 text-textMuted">{describeReading(tree.footprint, bytes)}{tree.unreadable_members > 0 ? ` (+${tree.unreadable_members} unreadable)` : ""}</td>
              <td class="px-3 py-1.5 text-textMuted">{describeReading(tree.write_rate, bytesPerSecond)}</td>
            </tr>
          {/each}
        </HealthTable>
        <ListPreviewToggle total={mergedSessions.unmatchedTrees.length} noun="process trees" bind:expanded={expanded.trees} />
      {/if}

      {#if procs && procs.foreign_top.length > 0}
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
    </div>

    <!-- Tab 3: Diagnostics -->
    <div
      role="tabpanel"
      id={panelId(TAB_GROUP, "diagnostics")}
      aria-labelledby={tabId(TAB_GROUP, "diagnostics")}
      hidden={activeTab !== "diagnostics"}
      class="space-y-3"
      data-testid="host-load-panel-diagnostics"
    >
      {#if host && snap}
        <dl class="grid grid-cols-2 @2xl:grid-cols-4 gap-2" data-testid="host-load-readings">
          <div><dt class="text-textMuted">CPU usage</dt><dd class="text-textPrimary">{describeReading(host.cpu_usage, (c) => `${c.total_pct.toFixed(1)}% (user ${c.user_pct.toFixed(1)}% · sys ${c.system_pct.toFixed(1)}%)`)}</dd></div>
          <div><dt class="text-textMuted">GPU</dt><dd class="text-textPrimary">{describeReading(host.gpu, (g) => `${g.utilization_pct.toFixed(1)}%${g.memory_in_use !== null ? ` · ${bytes(g.memory_in_use)} in use` : ""}`)}</dd></div>
          <div><dt class="text-textMuted">Memory used</dt><dd class="text-textPrimary">{describeReading(host.memory, (m) => `${bytes(m.used_bytes)} of ${describeReading(host.memsize, bytes)}`)}</dd></div>
          <div><dt class="text-textMuted">Swap used</dt><dd class="text-textPrimary">{describeReading(host.swap_used, bytes)} of {describeReading(host.swap_total, bytes)}</dd></div>
          <div><dt class="text-textMuted">Compressor</dt><dd class="text-textPrimary">{describeReading(host.compressed_bytes, bytes)}{snap.compressor_thrash ? " · thrashing" : ""}</dd></div>
          <div><dt class="text-textMuted">Compressor segments</dt><dd class="text-textPrimary" data-testid="host-load-segments">{describeReading(host.compressor_segments, (s) => `${s.total.toLocaleString()} of ${s.limit.toLocaleString()}`)}</dd></div>
          <div><dt class="text-textMuted">Load (1 / 5 / 15 min)</dt><dd class="text-textPrimary font-mono">{describeReading(host.load, (l) => l.map((v) => v.toFixed(2)).join(" / "))}</dd></div>
          <div><dt class="text-textMuted">CPUs</dt><dd class="text-textPrimary">{describeReading(host.cores, (c) => c.levels > 0 ? `${c.logical} (${c.perf0} + ${c.perf1} by level)` : `${c.logical}`)}</dd></div>
          <div><dt class="text-textMuted">Open files</dt><dd class="text-textPrimary">{describeReading(host.open_files, String)} of {describeReading(host.max_files, String)}</dd></div>
          <div title={`Measures immediate unallocated space available to Waylode; ${fileManagerName($hostPlatform.os)} may report more by counting purgeable caches.`}><dt class="text-textMuted">Free disk</dt><dd class="text-textPrimary" data-testid="host-load-free-disk">{host.free_disk.status === "value" && host.total_disk?.status === "value" ? `${bytes(host.free_disk.value)} of ${bytes(host.total_disk.value)}` : describeReading(host.free_disk, bytes)}</dd></div>
          <div><dt class="text-textMuted">Thermal · power</dt><dd class="text-textPrimary">{describeReading(host.thermal, String)}{host.thermal_temp_c?.status === "value" ? ` (${host.thermal_temp_c.value.toFixed(1)} °C)` : ""} · {describeReading(host.power, (p) => p === "ac" ? "on power" : "on battery")}</dd></div>
          <div><dt class="text-textMuted">Processes</dt><dd class="text-textPrimary">{describeReading(snap.processes, String)}{snap.unreadable_processes > 0 ? ` (${snap.unreadable_processes} unreadable)` : ""}</dd></div>
          <div><dt class="text-textMuted">Started by Waylode</dt><dd class="text-textPrimary">{describeReading(snap.launched_footprint, bytes)} · writing {describeReading(snap.launched_write_rate, bytesPerSecond)}</dd></div>
          <div><dt class="text-textMuted">Other agent sessions</dt><dd class="text-textPrimary">{describeReading(snap.observed_footprint, bytes)}</dd></div>
          <div><dt class="text-textMuted">Claude sessions</dt><dd class="text-textPrimary">{describeReading(snap.claude, (c) => `${c.launched} started here · ${c.observed} other`)}</dd></div>
          <div><dt class="text-textMuted">Codex sessions</dt><dd class="text-textPrimary">{describeReading(snap.codex, (c) => `${c.launched} started here · ${c.observed} other`)}</dd></div>
        </dl>
      {/if}

      <div class="rounded-2xl border border-edge bg-surface p-3 shadow-card space-y-1">
        <p class="text-textMuted">{PLATFORM_LABEL[status.platform]}</p>
        <p class="text-textMuted font-mono" data-testid="host-load-writer">{roleLine()}</p>
        {#if status.snapshot_path}
          <p class="text-textMuted font-mono" data-testid="host-load-snapshot-path">{status.snapshot_path}</p>
        {/if}
        <p class="text-textMuted">
          Replay-verified; no real memory-pressure event has been observed by this sensor yet.
        </p>
      </div>

      {#if procs}
        <p class="{procs.memguard.warn ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-memguard">
          {memguardLine(procs.memguard)}
        </p>
        {#each procs.memguard.warnings as warning (warning)}
          <p class="text-warn">{warning}</p>
        {/each}
      {/if}

      {#if effectiveLeases}
        <div class="space-y-1">
          <p class="{effectiveLeases.misses === null || effectiveLeases.misses > 0 ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-lease-misses">
            {missesLine(effectiveLeases)}
          </p>
          <p class="{effectiveLeases.unleased_running === null || effectiveLeases.unleased_running > 0 ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-lease-unleased">
            {unleasedLine(effectiveLeases)}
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
      {#each status.problems as problem (problem)}
        <p class="text-warn">{problem}</p>
      {/each}
    </div>
  {/if}
</div>
