<script lang="ts">
  /**
   * Agent slots card in Health: shows active vs. available agent slot capacity
   * (scaled dynamically with governor tier), inline policy & opt-in auto-park
   * controls, active & idle sessions with Park actions, and the FIFO slot
   * waitlist with Cancel and human-confirmed Admit anyway actions.
   */
  import { onDestroy, onMount } from "svelte";
  import Checkbox from "../Checkbox.svelte";
  import HealthTable from "./HealthTable.svelte";
  import SettingSegment from "../SettingSegment.svelte";
  import {
    admitWaitlistAnyway,
    cancelAgentSlotWaitlist,
    DEFAULT_SESSIONS,
    ensureHostLoadSettings,
    hostLoadSettings,
    listenAgentSlotPromoted,
    loadAgentSlotStatus,
    parkSession,
    updateHostLoadSettings,
    type AgentSlotMode,
    type AgentSlotSession,
    type AgentSlotStatus,
  } from "../../stores/hostLoadStore";
  import { bytes } from "../../health/hostLoad";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { describeFailure, type FailureCopy } from "../../ui/copy/describeFailure";
  import type { UnlistenFn } from "@tauri-apps/api/event";

  const REFRESH_MS = 5_000;

  const MODE_OPTIONS: readonly { value: AgentSlotMode; label: string; title: string }[] = [
    { value: "queue", label: "Queue", title: "Queue launches beyond the slot cap in FIFO order" },
    { value: "refuse", label: "Refuse", title: "Refuse launches beyond the slot cap" },
    { value: "off", label: "Off", title: "Disable the adaptive agent slot cap" },
  ];

  const SESSION_COLUMNS = Object.freeze([
    { label: "Slot", width: "w-14" },
    { label: "Agent" },
    { label: "Directory" },
    { label: "Memory", width: "w-24" },
    { label: "State" },
    { label: "Action", width: "w-24" },
  ]);

  const WAITLIST_COLUMNS = Object.freeze([
    { label: "Place", width: "w-16" },
    { label: "Task" },
    { label: "Repository" },
    { label: "Waiting", width: "w-24" },
    { label: "Action", width: "w-44" },
  ]);

  let status = $state<AgentSlotStatus | null>(null);
  let error = $state<FailureCopy | null>(null);
  let busyMode = $state(false);
  let busyAutoPark = $state(false);
  let parking = $state<string | null>(null);
  let actingWaitlist = $state<string | null>(null);
  let outcome = $state("");
  let stopRefresh: (() => void) | null = null;
  let unlistenPromoted: UnlistenFn | null = null;

  async function refresh() {
    try {
      const next = await loadAgentSlotStatus();
      if (next) status = next;
      error = null;
    } catch (cause) {
      error = describeFailure({ verb: "read", object: "agent slots" }, cause);
    }
  }

  onMount(() => {
    void ensureHostLoadSettings().catch(() => undefined);
    void refresh();
    stopRefresh = createAdaptiveTimer(() => void refresh(), REFRESH_MS);
    void listenAgentSlotPromoted(() => {
      void refresh();
    }).then((fn) => {
      unlistenPromoted = fn;
    });
  });

  onDestroy(() => {
    stopRefresh?.();
    unlistenPromoted?.();
  });

  function formatDuration(ms: number): string {
    const totalSec = Math.max(0, Math.floor(ms / 1000));
    const min = Math.floor(totalSec / 60);
    const sec = totalSec % 60;
    if (min >= 60) {
      const hr = Math.floor(min / 60);
      const remMin = min % 60;
      return `${hr}h ${remMin}m`;
    }
    if (min > 0) return sec > 0 ? `${min}m ${sec}s` : `${min}m`;
    return `${sec}s`;
  }

  function agentLabel(kind: AgentSlotSession["kind"]): string {
    switch (kind) {
      case "claude":
        return "Claude";
      case "codex":
        return "Codex";
      case "cursor":
        return "Cursor";
      case "antigravity":
        return "Antigravity";
      case "dev_council":
        return "DevCouncil";
      case "manvi":
        return "Manvi";
      case "grok":
        return "Grok";
    }
  }

  function slotSegments(s: AgentSlotStatus): ("active" | "idle" | "free" | "paused")[] {
    const total = Math.max(s.configured_slots, s.available_slots, s.active_sessions, 1);
    const idleParkable = s.parkable_idle.length;
    const busyCount = Math.max(0, s.active_sessions - idleParkable);
    const out: ("active" | "idle" | "free" | "paused")[] = [];
    for (let i = 0; i < total; i++) {
      if (i < busyCount) {
        out.push("active");
      } else if (i < busyCount + idleParkable) {
        out.push("idle");
      } else if (i < s.available_slots) {
        out.push("free");
      } else {
        out.push("paused");
      }
    }
    return out;
  }

  async function setMode(next: AgentSlotMode) {
    if (busyMode) return;
    busyMode = true;
    outcome = "";
    try {
      const current = $hostLoadSettings?.sessions ?? DEFAULT_SESSIONS;
      await updateHostLoadSettings({ sessions: { ...current, mode: next } });
      await refresh();
    } catch (cause) {
      outcome = cause instanceof Error ? cause.message : String(cause);
    } finally {
      busyMode = false;
    }
  }

  async function toggleAutoPark() {
    if (busyAutoPark || !status) return;
    busyAutoPark = true;
    outcome = "";
    try {
      const current = $hostLoadSettings?.sessions ?? DEFAULT_SESSIONS;
      await updateHostLoadSettings({
        sessions: { ...current, auto_park_idle: !status.auto_park_idle },
      });
      await refresh();
    } catch (cause) {
      outcome = cause instanceof Error ? cause.message : String(cause);
    } finally {
      busyAutoPark = false;
    }
  }

  async function park(terminalSession: string) {
    parking = terminalSession;
    outcome = "";
    try {
      outcome = await parkSession(terminalSession);
    } catch (cause) {
      outcome = cause instanceof Error ? cause.message : String(cause);
    } finally {
      parking = null;
      void refresh();
    }
  }

  async function cancelWaiter(id: string) {
    actingWaitlist = id;
    outcome = "";
    try {
      status = await cancelAgentSlotWaitlist(id);
    } catch (cause) {
      outcome = cause instanceof Error ? cause.message : String(cause);
    } finally {
      actingWaitlist = null;
    }
  }

  async function admitWaiter(id: string) {
    actingWaitlist = id;
    outcome = "";
    try {
      outcome = await admitWaitlistAnyway(id);
      await refresh();
    } catch (cause) {
      outcome = cause instanceof Error ? cause.message : String(cause);
    } finally {
      actingWaitlist = null;
    }
  }
</script>

<section
  class="rounded-2xl border border-edge bg-surface p-3 shadow-card space-y-3"
  data-testid="host-load-agent-slots-card"
>
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="flex flex-wrap items-center gap-2 min-w-0">
      <h4 class="gp-label">Agent slots</h4>
      {#if status}
        <span class="text-textMuted">·</span>
        <span class="text-textPrimary font-medium" data-testid="host-load-agent-slots-count">
          {status.active_sessions} of {status.available_slots} active
        </span>
        {#if status.severe_paused}
          <span
            class="rounded-full border border-warn/35 bg-warn/10 px-2 py-0.5 text-micro text-warn"
            data-testid="host-load-agent-slots-tier-badge"
          >
            Paused · Severe load
          </span>
        {:else if status.tier === "elevated" && status.available_slots < status.configured_slots}
          <span
            class="rounded-full border border-warn/35 bg-warn/10 px-2 py-0.5 text-micro text-warn"
            data-testid="host-load-agent-slots-tier-badge"
          >
            Halved from {status.configured_slots} · Elevated load
          </span>
        {/if}
      {/if}
    </div>
    {#if status}
      <div class="flex items-center gap-2">
        <span class="text-micro text-textMuted">Mode:</span>
        <SettingSegment
          ariaLabel="Agent slot mode"
          options={MODE_OPTIONS}
          value={status.mode}
          onselect={(next) => void setMode(next)}
        />
      </div>
    {/if}
  </div>

  {#if error}
    <p class="text-warn">{error.headline}{#if error.detail} {error.detail}{/if}</p>
  {/if}

  {#if status}
    {@const segments = slotSegments(status)}
    <div class="space-y-1.5">
      <div
        class="flex h-2 w-full gap-1.5 overflow-hidden rounded-full"
        role="img"
        aria-label={`${status.active_sessions} of ${status.available_slots} agent slots active`}
        data-testid="host-load-agent-slots-bar"
      >
        {#each segments as kind, idx (idx)}
          <div
            class="h-full flex-1 rounded-full transition-colors {kind === 'active'
              ? 'bg-accent'
              : kind === 'idle'
                ? 'bg-warn'
                : kind === 'free'
                  ? 'bg-surfaceHover'
                  : 'bg-edge/60'}"
            title={kind === "active"
              ? "Active session"
              : kind === "idle"
                ? "Idle Waylode session (parkable)"
                : kind === "free"
                  ? "Available slot"
                  : "Paused by host load tier"}
          ></div>
        {/each}
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted">
        <label class="inline-flex items-center gap-2 cursor-pointer select-none" data-testid="host-load-auto-park-toggle">
          <Checkbox
            ariaLabel="Auto-park idle Waylode sessions when launches wait"
            checked={status.auto_park_idle}
            disabled={busyAutoPark || status.mode === "off"}
            onchange={() => void toggleAutoPark()}
          />
          <span>Auto-park idle Waylode sessions when launches wait</span>
        </label>
        <span>
          Cap: {status.configured_slots}
          {#if status.configured_slots === status.profile_default_slots}(profile default){/if}
        </span>
      </div>
    </div>

    <div class="space-y-1.5">
      <div class="flex items-center justify-between gap-2">
        <h5 class="gp-label">
          Active and idle sessions
        </h5>
        <span class="text-micro font-mono text-textMuted">
          {bytes(status.total_footprint_bytes)} total
        </span>
      </div>

      {#if status.sessions.length > 0}
        <HealthTable caption="Active and idle agent sessions" columns={SESSION_COLUMNS}>
          {#each status.sessions as session (`${session.pid}:${session.start_us}`)}
            <tr>
              <td class="px-3 py-1.5 font-mono text-textMuted">#{session.slot_index}</td>
              <td class="px-3 py-1.5 text-textPrimary font-medium">{agentLabel(session.kind)}</td>
              <td class="px-3 py-1.5 font-mono text-textMuted break-all" title={session.cwd ?? ""}>
                {session.directory_name}
              </td>
              <td class="px-3 py-1.5 font-mono text-textMuted">
                {session.footprint.status === "value" ? bytes(session.footprint.value) : "unknown"}
              </td>
              <td class="px-3 py-1.5">
                {#if session.state === "idle"}
                  <span class="inline-flex items-center gap-1.5 text-warn">
                    <span class="h-1.5 w-1.5 rounded-full bg-warn"></span>
                    Idle{#if session.idle_since_ms !== null} · {formatDuration(session.idle_since_ms)}{/if}
                  </span>
                {:else if session.state === "active"}
                  <span class="inline-flex items-center gap-1.5 text-textPrimary">
                    <span class="h-1.5 w-1.5 rounded-full bg-accent"></span>
                    Active
                  </span>
                {:else}
                  <span class="text-textMuted">Unknown</span>
                {/if}
              </td>
              <td class="px-3 py-1.5">
                {#if session.parkable && session.terminal_session}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={parking !== null}
                    onclick={() => session.terminal_session && void park(session.terminal_session)}
                    data-testid="host-load-agent-slot-park"
                  >
                    {parking === session.terminal_session ? "Parking…" : "Park"}
                  </button>
                {:else}
                  <span
                    class="text-textMuted"
                    title={session.park_blocked ?? (session.launched_by_waylode ? "Session is active" : "Foreign session")}
                  >
                    —
                  </span>
                {/if}
              </td>
            </tr>
          {/each}
        </HealthTable>
      {:else}
        <p class="text-micro text-textMuted">No active agent sessions right now.</p>
      {/if}
    </div>

    <div class="space-y-1.5" data-testid="host-load-waitlist">
      <div class="flex items-center justify-between gap-2">
        <h5 class="gp-label">
          Slot waitlist ({status.waitlist.length})
        </h5>
        <span class="text-micro text-textMuted">
          FIFO · max {status.waitlist_cap} · expires after {Math.round(status.waitlist_expiry_s / 60)} min
        </span>
      </div>

      {#if status.waitlist.length > 0}
        <HealthTable caption="Launches waiting for an agent slot" columns={WAITLIST_COLUMNS}>
          {#each status.waitlist as item (item.id)}
            <tr>
              <td class="px-3 py-1.5 font-mono text-textPrimary">#{item.position}</td>
              <td class="px-3 py-1.5 text-textPrimary break-words">{item.task_title}</td>
              <td class="px-3 py-1.5 font-mono text-textMuted break-all" title={item.repo_path}>
                {item.repo_name}
              </td>
              <td class="px-3 py-1.5 font-mono text-textMuted">{formatDuration(item.waiting_ms)}</td>
              <td class="px-3 py-1.5">
                <div class="flex flex-wrap items-center gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={actingWaitlist !== null}
                    onclick={() => void cancelWaiter(item.id)}
                    data-testid="host-load-waitlist-cancel"
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={actingWaitlist !== null}
                    onclick={() => void admitWaiter(item.id)}
                    data-testid="host-load-waitlist-admit"
                  >
                    Admit anyway
                  </button>
                </div>
              </td>
            </tr>
          {/each}
        </HealthTable>
      {:else}
        <p class="text-micro text-textMuted" data-testid="host-load-waitlist-empty">
          No launches waiting for a slot.
        </p>
      {/if}
    </div>

    {#if outcome}
      <p class="text-textMuted" data-testid="host-load-agent-slots-outcome">{outcome}</p>
    {/if}
  {:else if !error}
    <p class="text-textMuted">Reading agent slots…</p>
  {/if}
</section>
