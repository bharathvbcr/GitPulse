<script lang="ts">
  /**
   * Host load in Health: the sampler's readings for this machine, the agent
   * sessions running on it, and what is using memory
   * (`docs/LOAD_GOVERNOR.md`).
   *
   * Machine-wide, not per repository, which the section's summary says. It
   * reads the status while it is on screen, every few seconds; the sampler
   * itself runs whether or not anyone is looking.
   *
   * The one action here is Terminate on a foreign orphan, and it takes two
   * clicks and then a Yes in a system dialog this page cannot answer. The
   * backend checks again, on the live process, before and after that dialog,
   * that it is still the same orphan before it signals anything.
   */
  import { onDestroy, onMount } from "svelte";
  import { RefreshCw } from "@lucide/svelte";
  import { keyedList } from "../../ui/eachKeys";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";
  import BrandMark from "../BrandMark.svelte";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";
  import SettingSegment from "../SettingSegment.svelte";
  import HealthTable from "./HealthTable.svelte";
  import HostLoadLeases from "./HostLoadLeases.svelte";
  import {
    admitAnyway,
    admitQueuedLaunch,
    cancelQueuedLaunch,
    DEFAULT_HOST_LOAD_SETTINGS,
    effectiveLaunchPolicy,
    ensureHostLoadSettings,
    hostLoadSettings,
    hostLoadStatus,
    queuedLaunches,
    refreshHostLoad,
    terminateOrphan,
    updateHostLoadSettings,
    type LaunchPolicy,
    type Orphan,
    type QueuedLaunchTicket,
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
  import { describeFailure, type FailureAction, type FailureCopy } from "../../ui/copy/describeFailure";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { hostPlatform } from "../../stores/platformStore";
  import { fileManagerName } from "../../ui/platformCopy";

  const REFRESH_MS = 4_000;
  const SESSION_COLUMNS = Object.freeze([
    { label: "Agent" },
    { label: "PID" },
    { label: "Directory" },
    { label: "Started by" },
    { label: "Memory" },
    { label: "Disk writes" },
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
  const QUEUED_LAUNCH_COLUMNS = Object.freeze([
    { label: "Place", width: "w-16" },
    { label: "Task" },
    { label: "Repository" },
    { label: "Waiting", width: "w-24" },
    { label: "Action", hideLabel: true, width: "w-48" },
  ]);
  const LAUNCH_POLICIES: readonly { value: LaunchPolicy; label: string; title: string }[] = [
    { value: "queue", label: "Queue", title: "Queue launches in FIFO order under severe load" },
    { value: "refuse", label: "Refuse", title: "Refuse launches under severe load" },
    { value: "off", label: "Off", title: "Never refuse or queue launches under load" },
  ];

  /** A failed action as one sentence for an outcome line: headline, then reason. */
  function failureText(action: FailureAction, cause: unknown): string {
    const failure = describeFailure(action, cause);
    return failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
  }

  let error = $state<FailureCopy | null>(null);
  /** Which process tables the reader expanded; each opens on LIST_PREVIEW_ROWS rows. */
  let expanded = $state({ sessions: false, trees: false, foreign: false, orphans: false });
  let confirming = $state<number | null>(null);
  let terminating = $state(false);
  let outcome = $state("");
  let stopRefresh: (() => void) | null = null;

  const status = $derived($hostLoadStatus);
  const settings = $derived($hostLoadSettings ?? DEFAULT_HOST_LOAD_SETTINGS);
  const launchPolicy = $derived<LaunchPolicy>(
    status?.governor.launch_policy ?? effectiveLaunchPolicy(settings),
  );
  const waitingLaunches = $derived($queuedLaunches);
  let policySaving = $state(false);
  let queueBusyTicket = $state<string | null>(null);
  let queueOutcome = $state("");
  let queueNowMs = $state(Date.now());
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
    void ensureHostLoadSettings().catch(() => undefined);
    // Stops while the window is hidden and refreshes once when it returns.
    stopRefresh = createAdaptiveTimer(() => void refresh(), REFRESH_MS);
  });
  onDestroy(() => {
    stopRefresh?.();
  });

  $effect(() => {
    if (waitingLaunches.length === 0) return;
    queueNowMs = Date.now();
    return createAdaptiveTimer(() => {
      queueNowMs = Date.now();
    }, 1_000);
  });

  function formatWaitClock(elapsedMs: number): string {
    const totalSeconds = Math.max(0, Math.floor(elapsedMs / 1000));
    const minutes = Math.floor(totalSeconds / 60);
    const seconds = totalSeconds % 60;
    return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
  }

  async function selectLaunchPolicy(next: LaunchPolicy) {
    if (policySaving || next === launchPolicy) return;
    policySaving = true;
    admitOutcome = "";
    try {
      await updateHostLoadSettings({ launch_policy: next });
    } catch (cause) {
      admitOutcome = failureText({ verb: "save", object: "launch policy" }, cause);
    } finally {
      policySaving = false;
    }
  }

  async function cancelTicket(ticket: QueuedLaunchTicket) {
    if (queueBusyTicket) return;
    queueBusyTicket = ticket.ticket_id;
    queueOutcome = "";
    try {
      await cancelQueuedLaunch(ticket.ticket_id);
      queueOutcome = `Cancelled queued launch "${ticket.label}".`;
    } catch (cause) {
      queueOutcome = failureText({ verb: "cancel", object: "queued launch" }, cause);
    } finally {
      queueBusyTicket = null;
    }
  }

  async function admitTicket(ticket: QueuedLaunchTicket) {
    if (queueBusyTicket) return;
    queueBusyTicket = ticket.ticket_id;
    queueOutcome = "";
    try {
      await admitQueuedLaunch(ticket.ticket_id);
      queueOutcome = `Admitted queued launch "${ticket.label}".`;
    } catch (cause) {
      queueOutcome = failureText({ verb: "admit", object: "queued launch" }, cause);
    } finally {
      queueBusyTicket = null;
    }
  }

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
    <div class="rounded-2xl border border-edge bg-surface p-3 shadow-card space-y-1">
      <p class="text-textPrimary font-medium" data-testid="host-load-sensor">
        Memory pressure {levelLabel(status.sensor.level)} · sensor {sensorStateLabel(status.sensor.state, status.sensor.age_ms)}
        {#if status.sensor.enabled === false}
          · switched off in Settings
        {/if}
      </p>
      {#if status.sensor.reason}
        <p class="text-warn">{status.sensor.reason}</p>
      {/if}
      <p class="text-textMuted">{PLATFORM_LABEL[status.platform]}</p>
      <p class="text-textMuted font-mono" data-testid="host-load-writer">{roleLine()}</p>
      {#if status.snapshot_path}
        <p class="text-textMuted font-mono">{status.snapshot_path}</p>
      {/if}
      <p class="text-textMuted">
        Replay-verified; no real memory-pressure event has been observed by this sensor yet.
      </p>
    </div>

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
      <div class="flex flex-wrap items-center justify-between gap-2 pt-1.5" data-testid="host-load-governor-policy">
        <div class="flex items-center gap-2">
          <span class="text-textMuted">Launch policy</span>
          <SettingSegment
            ariaLabel="Launch policy when the machine is overloaded"
            options={LAUNCH_POLICIES}
            value={launchPolicy}
            onselect={(next) => void selectLaunchPolicy(next)}
          />
        </div>
        {#if !status.governor.verdict.admit && status.governor.override_remaining_s === null}
          <div class="flex items-center gap-2">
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
      </div>
      {#if admitOutcome}
        <p class="text-textMuted" data-testid="host-load-admit-outcome">{admitOutcome}</p>
      {/if}
    </div>

    {#if waitingLaunches.length > 0}
      <div class="space-y-1.5" data-testid="host-load-launch-queue">
        <HealthTable caption="Launches waiting for admission" columns={QUEUED_LAUNCH_COLUMNS}>
          {#each keyedList(waitingLaunches, (ticket) => ticket.ticket_id) as { item: ticket, key } (key)}
            <tr data-testid="host-load-queued-row">
              <td class="px-3 py-1.5 font-mono text-textMuted tabular-nums">#{ticket.position}</td>
              <td class="px-3 py-1.5 text-textPrimary font-medium">
                {ticket.label}
                {#if ticket.task_id}
                  <span class="block text-micro font-mono text-textMuted">{ticket.task_id}</span>
                {/if}
              </td>
              <td class="px-3 py-1.5 font-mono text-textMuted break-all">{ticket.repo_path}</td>
              <td class="px-3 py-1.5 font-mono text-textMuted tabular-nums">{formatWaitClock(queueNowMs - ticket.enqueued_wall_ms)}</td>
              <td class="px-3 py-1.5">
                <div class="flex items-center gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={queueBusyTicket === ticket.ticket_id}
                    onclick={() => void cancelTicket(ticket)}
                    data-testid="host-load-queued-cancel"
                  >Cancel</button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={queueBusyTicket === ticket.ticket_id}
                    onclick={() => void admitTicket(ticket)}
                    data-testid="host-load-queued-admit"
                  >Admit anyway</button>
                </div>
              </td>
            </tr>
          {/each}
        </HealthTable>
        {#if queueOutcome}
          <p class="text-textMuted" data-testid="host-load-queue-outcome">{queueOutcome}</p>
        {/if}
      </div>
    {/if}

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

    {#if procs}
      {#if !procs.ok}
        <div role="status" class="gp-notice" data-tone="unknown">
          <div class="min-w-0 flex-1">
            <span class="font-medium">Couldn't read the process table.</span>
            {#if procs.error}{procs.error}.{/if}
            Sessions and memory use below are unknown, not zero.
          </div>
        </div>
      {/if}

      <p class="{procs.memguard.warn ? 'text-warn' : 'text-textMuted'}" data-testid="host-load-memguard">
        {memguardLine(procs.memguard)}
      </p>
      {#each procs.memguard.warnings as warning (warning)}
        <p class="text-warn">{warning}</p>
      {/each}

      {#if procs.sessions.length > 0}
        {#if fastest}
          <p class="text-textPrimary" data-testid="host-load-fastest-writer">{fastest.line}</p>
          <p class="text-textMuted">
            This is the session whose processes wrote the most over the last tick, not the folder that grew. A
            process that started and ended between two ticks is not counted, so the rate is a floor.
          </p>
        {/if}
        <HealthTable caption="Agent sessions running on this machine" columns={SESSION_COLUMNS}>
          {#each keyedList(previewSlice(procs.sessions, expanded.sessions, LIST_PREVIEW_ROWS), (s) => `${s.pid}:${s.start_us}`) as { item: session, key } (key)}
            <tr>
              <td class="px-3 py-1.5 text-textPrimary">{session.kind}</td>
              <td class="px-3 py-1.5 font-mono text-textMuted">{session.pid}</td>
              <td class="px-3 py-1.5 font-mono text-textMuted break-all">{session.cwd ?? "unknown"}</td>
              <td class="px-3 py-1.5 text-textMuted">{session.tree ? (session.run_id ? `task ${session.run_id}` : "Waylode terminal") : "elsewhere"}</td>
              <td class="px-3 py-1.5 text-textMuted">{describeReading(session.footprint, bytes)}{session.unreadable_members > 0 ? ` (+${session.unreadable_members} unreadable)` : ""}</td>
              <td class="px-3 py-1.5 text-textMuted">{describeReading(session.write_rate, (rate) => `at least ${bytesPerSecond(rate)}`)}</td>
            </tr>
          {/each}
        </HealthTable>
        <ListPreviewToggle total={procs.sessions.length} noun="sessions" bind:expanded={expanded.sessions} />
        {#if procs.sessions_truncated}
          <p class="text-warn">More sessions are running than one scan describes; the counts above are a floor.</p>
        {/if}
      {/if}

      {#if procs.trees.length > 0}
        <HealthTable caption="Process trees Waylode started" columns={TREE_COLUMNS}>
          {#each keyedList(previewSlice(procs.trees, expanded.trees, LIST_PREVIEW_ROWS), (t) => t.tree) as { item: tree, key } (key)}
            <tr>
              <td class="px-3 py-1.5 font-mono text-textPrimary">{tree.run_id ? `task ${tree.run_id}` : (tree.session_id ?? tree.tree)}</td>
              <td class="px-3 py-1.5 text-textMuted">{tree.members}</td>
              <td class="px-3 py-1.5 text-textMuted">{describeReading(tree.footprint, bytes)}{tree.unreadable_members > 0 ? ` (+${tree.unreadable_members} unreadable)` : ""}</td>
              <td class="px-3 py-1.5 text-textMuted">{describeReading(tree.write_rate, bytesPerSecond)}</td>
            </tr>
          {/each}
        </HealthTable>
        <ListPreviewToggle total={procs.trees.length} noun="process trees" bind:expanded={expanded.trees} />
      {/if}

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

      {#if procs.orphans.length > 0}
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
    {/if}

    <HostLoadLeases />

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
  {/if}
</div>
