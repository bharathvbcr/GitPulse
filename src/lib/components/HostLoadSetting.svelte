<script lang="ts">
  /**
   * The host-load sensor's kill switch (`host_load.enabled`), on by default,
   * the launch-refusal switch, and a reset for the per-input thresholds below
   * them (each input is its own row, `HostLoadInputSetting`).
   *
   * Off stops the readings, not the heartbeat: the sampler keeps publishing
   * a snapshot that says "switched off", so other GitPulse processes can tell
   * that apart from a sampler that died. Health shows what the sensor reads.
   */
  import { explainError } from "../workbench/client";
  import SettingToggle from "./SettingToggle.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import {
    DEFAULT_HOST_LOAD_SETTINGS,
    DEFAULT_SESSIONS,
    DEFAULT_THRESHOLDS,
    defaultAgentSlotsForTier,
    hostLoadSettings,
    thresholdsAreDefault as defaultThresholds,
    loadHostLoadSettings,
    resourceProfile,
    updateHostLoadSettings,
    type AgentSlotMode,
    type HostLoadHookMode,
    type LeaseMode,
    type HostLoadSettings,
    type SupervisorMode,
  } from "../stores/hostLoadStore";
  import { asProfileChoice, PROFILE_CHOICES, profileNote } from "../health/hostLoad";
  import { loadOnce } from "../settings/loadOnce";

  let { active = true }: { active?: boolean } = $props();

  // The shared copy: the input rows save through the same store, so a toggle
  // here never saves their thresholds back stale.
  const settings = $derived<HostLoadSettings>($hostLoadSettings ?? DEFAULT_HOST_LOAD_SETTINGS);
  const thresholdsAreDefault = $derived(defaultThresholds(settings.thresholds));
  const HOOK_MODES: readonly { value: HostLoadHookMode; label: string; title: string }[] = [
    { value: "enforce", label: "Refuse", title: "Refuse a heavy command the host cannot take, with a reason" },
    { value: "advise", label: "Advise", title: "Tell the agent, never refuse" },
    { value: "off", label: "Off", title: "Say nothing about load" },
  ];
  const SUPERVISOR_MODES: readonly { value: SupervisorMode; label: string; title: string }[] = [
    { value: "act", label: "Act", title: "Pause the heaviest build or test under an agent" },
    { value: "advise", label: "Advise", title: "Only say what it would pause" },
    { value: "off", label: "Off", title: "Do nothing" },
  ];
  const supervisor = $derived(settings.supervisor);
  const LEASE_MODES: readonly { value: LeaseMode; label: string; title: string }[] = [
    { value: "on", label: "Queue", title: "A cargo or go build waits for a free slot" },
    { value: "off", label: "Off", title: "Builds run at once and the wrapper says nothing" },
  ];
  const AGENT_SLOT_MODES: readonly { value: AgentSlotMode; label: string; title: string }[] = [
    { value: "queue", label: "Queue", title: "Launches beyond the slot cap wait in a FIFO queue until a slot opens" },
    { value: "refuse", label: "Refuse", title: "Refuse launches beyond the slot cap until a session finishes or you Admit anyway" },
    { value: "off", label: "Off", title: "Do not cap concurrent agent slots (only the high-water ceiling applies)" },
  ];
  const profileDefaultAgentSlots = $derived(defaultAgentSlotsForTier($resourceProfile?.tier));
  const agentSlotCounts = $derived<readonly { value: string; label: string }[]>([
    { value: "auto", label: `Auto (${profileDefaultAgentSlots})` },
    ...["1", "2", "3", "4", "6", "8"].map((n) => ({ value: n, label: n })),
  ]);
  const agentSessions = $derived(settings.sessions ?? DEFAULT_SESSIONS);
  const SLOT_COUNTS: readonly { value: string; label: string }[] = ["1", "2", "3", "4", "6", "8"].map((n) => ({
    value: n,
    label: n,
  }));
  let busy = $state(false);
  let error = $state("");
  // False until a read succeeds: before that `settings` is the defaults, and a
  // toggle on defaults would save them over the real configuration.
  let readOk = $state(false);

  async function load() {
    busy = true;
    error = "";
    try {
      await loadHostLoadSettings();
      readOk = true;
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function save(change: Partial<HostLoadSettings>) {
    if (busy) return;
    busy = true;
    error = "";
    try {
      await updateHostLoadSettings(change);
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  // One automatic attempt: a failed load shows its error and a Retry button
  // rather than re-running this effect as `busy` settles.
  const loader = loadOnce(load);
  $effect(() => {
    if (active) loader.request();
  });
</script>

<div class="space-y-1 text-meta" data-testid="host-load-settings">
  <h3 class="gp-label mb-1.5">Host load</h3>
  <SettingToggle
    label="Measure memory pressure and agent sessions"
    description="On by default. Every 2 seconds Waylode reads this computer's memory pressure, swap and compressor, and finds the agent sessions running on it, for Health and for the agents Waylode launches. Off stops the readings; nothing is ever sent anywhere."
    checked={settings.enabled}
    disabled={busy || !readOk}
    onchange={(next) => void save({ enabled: next })}
  />
  <SettingToggle
    label="Refuse agent launches when the machine is overloaded"
    description="On by default. When the kernel reports critical memory pressure, the memory compressor is thrashing, or an input below is set to refuse launches and reaches its limit, Waylode refuses to start an agent until it clears, and says which. You can always choose Admit anyway in Health. Off still slows Waylode's own background and refresh work under load, but never refuses a launch. Needs the measurement above."
    checked={settings.govern_launches}
    disabled={busy || !readOk || !settings.enabled}
    onchange={(next) => void save({ govern_launches: next })}
  />
  <div class="space-y-1 pt-1">
    <label class="text-textPrimary" for="gp-host-load-profile">Memory profile</label>
    <select
      id="gp-host-load-profile"
      class="gp-select text-meta w-full min-w-0"
      data-size="sm"
      data-testid="host-load-profile"
      disabled={busy || !readOk}
      value={settings.profile}
      onchange={(event) => void save({ profile: asProfileChoice(event.currentTarget.value) })}
    >
      {#each PROFILE_CHOICES as choice (choice.value)}
        <option value={choice.value}>{choice.label}</option>
      {/each}
    </select>
    <p class="text-textMuted text-micro leading-snug" data-testid="host-load-profile-note">
      Sizes how much Waylode keeps ready in memory. Every terminal you can see always keeps its GPU drawing
      (up to 8, about 49 MB each), whatever you pick here. Only terminals that are out of sight are limited:
      the number allowed to keep theirs is
      {#if $resourceProfile}{$resourceProfile.budgets.gpu_contexts}{:else}this setting's limit{/if}
      minus the terminals on screen, never below zero, and each is let go after a while. While you
      switch terminals quickly (about six new ones in a minute), hidden terminals keep theirs for the full
      hold time (15 seconds, 1 minute or 5 minutes, by size), up to 8 in all, and the limit applies again once you slow down. It also sets how many repositories
      keep their commit graph.
      It never changes your session limits or scrollback. Automatic picks from this computer's memory.
      {#if $resourceProfile}{profileNote($resourceProfile)}{/if}
    </p>
  </div>
  <div class="space-y-1 pt-1" data-testid="host-load-agent-slots">
    <p class="text-text">Agent slots: concurrent agent sessions</p>
    <p class="text-textMuted text-micro leading-snug">
      Queue (the default): limits concurrent agent sessions to the memory-profile default ({profileDefaultAgentSlots}) or
      your chosen count, halving available slots under elevated load and pausing new grants under severe load. Extra
      launches wait in a FIFO queue (up to 16 pending, 30-minute expiry) and start automatically as soon as a slot opens
      or an idle session is parked. Refuse: blocks launches at the cap instead of queuing. Off: disables the slot cap.
    </p>
    <SettingSegment
      ariaLabel="What Waylode does when agent slots are full"
      options={AGENT_SLOT_MODES}
      value={agentSessions.mode}
      onselect={(next) => {
        if (readOk && !busy) void save({ sessions: { ...agentSessions, mode: next } });
      }}
    />
    <SettingSegment
      ariaLabel="Maximum concurrent agent slots"
      options={agentSlotCounts}
      value={agentSessions.slots === null ? "auto" : String(agentSessions.slots)}
      onselect={(next) => {
        if (readOk && !busy) {
          void save({ sessions: { ...agentSessions, slots: next === "auto" ? null : Number(next) } });
        }
      }}
    />
    <SettingToggle
      label="Auto-park idle Waylode sessions when launches wait"
      description="Off by default. When a new launch is waiting for a slot, automatically parks the longest-idle session that Waylode itself launched (never foreign sessions, and never a session with an active build, file write, or recent terminal output) so the queued launch can start immediately."
      checked={agentSessions.auto_park_idle}
      disabled={busy || !readOk || agentSessions.mode === "off"}
      onchange={(next) => void save({ sessions: { ...agentSessions, auto_park_idle: next } })}
    />
  </div>
  <div class="space-y-1 pt-1" data-testid="host-load-hook-mode">
    <p class="text-text">Command gate: heavy commands in agent sessions</p>
    <p class="text-textMuted text-micro leading-snug">
      Refuse (the default): when the machine is overloaded, Waylode's hook refuses a build or test command (cargo, go, npm test, vitest) in any Claude session with a reason telling the agent to wait, even a session Waylode did not launch. Advise: the same message, but the command runs. Off: the hook says nothing about load. A command it couldn't check (Waylode not running, or too old) is never refused; the agent is told it was not checked.
    </p>
    <SettingSegment
      ariaLabel="What the command gate does with a heavy command under load"
      options={HOOK_MODES}
      value={settings.hook_mode}
      onselect={(next) => {
        // Before a read has succeeded `settings` is the defaults; saving one
        // would write them over the real configuration.
        if (readOk && !busy) void save({ hook_mode: next });
      }}
    />
  </div>
  <div class="space-y-1 pt-1" data-testid="host-load-supervisor">
    <p class="text-text">When memory runs out</p>
    <p class="text-textMuted text-micro leading-snug">
      Act (the default): pause the heaviest build or test under an agent Waylode launched, never the agent
      itself, until the pressure eases or 10 minutes pass; first, agent processes are slowed to background
      priority. A build under an agent Waylode did not start is only offered for pausing, and you decide.
      Advise: only tell me what it would pause. Off: do nothing.
    </p>
    <SettingSegment
      ariaLabel="What Waylode does when memory runs out"
      options={SUPERVISOR_MODES}
      value={supervisor}
      onselect={(next) => {
        if (readOk && !busy) void save({ supervisor: next });
      }}
    />
    <SettingToggle
      label="When a paused build is still paused after 10 minutes, end it instead of resuming it"
      description="Off by default. Ending stops the build for good (SIGTERM, then SIGKILL after 10 seconds) and the agent sees it fail. A build you end yourself from the banner or Health never needs this. Only a build Waylode paused is ever ended."
      checked={settings.supervisor_terminate}
      disabled={busy || !readOk || supervisor !== "act"}
      onchange={(next) => void save({ supervisor_terminate: next })}
    />
  </div>
  <div class="space-y-1 pt-1" data-testid="host-load-lease-settings">
    <p class="text-text">Build slots: heavy cargo and go builds</p>
    <p class="text-textMuted text-micro leading-snug">
      Queue (the default): a cargo or go build started from an agent session takes one of this many slots and
      waits when they are all held, so a handful of sessions cannot compile at once. Under elevated load it
      halves the count, and under severe load it starts nothing new. A build that cannot be leased still runs and
      says so. Off: builds run at once.
    </p>
    <SettingSegment
      ariaLabel="Whether heavy builds queue for a slot"
      options={LEASE_MODES}
      value={settings.leases.mode}
      onselect={(next) => {
        if (readOk && !busy) void save({ leases: { ...settings.leases, mode: next } });
      }}
    />
    <SettingSegment
      ariaLabel="How many builds may run at once"
      options={SLOT_COUNTS}
      value={String(settings.leases.slots)}
      onselect={(next) => {
        if (readOk && !busy) void save({ leases: { ...settings.leases, slots: Number(next) } });
      }}
    />
  </div>
  <SettingToggle
    label="Turn incremental compilation off for leased builds"
    description="On by default. Sets CARGO_INCREMENTAL=0 for a build that holds a slot: smaller target directories, slower rebuilds. Nothing is deleted."
    checked={settings.leases.incremental_off}
    disabled={busy || !readOk}
    onchange={(next) => void save({ leases: { ...settings.leases, incremental_off: next } })}
  />
  <div class="flex items-center gap-2 pt-1">
    <p class="text-textMuted text-micro leading-snug flex-1">
      Each input below can slow Waylode's background work, also refuse agent launches, or be ignored. The starting values come from one crash and are a protective guess, not a measured optimum.
    </p>
    <button
      type="button"
      class="gp-btn text-meta px-2 py-0.5 shrink-0"
      disabled={!readOk || busy || thresholdsAreDefault}
      data-testid="host-load-reset-thresholds"
      onclick={() => void save({ thresholds: DEFAULT_THRESHOLDS })}
    >
      Reset to defaults
    </button>
  </div>
  {#if error}
    <p class="text-warn">{error}</p>
    <button type="button" class="gp-btn text-meta px-2 py-0.5" disabled={busy} onclick={() => loader.retry()}>Try again</button>
  {/if}
</div>
