<script lang="ts">
  import { X, ChevronDown, Moon } from "@lucide/svelte";
  import { LAYERS } from "../ui/layers";
  import { cooldownStore } from "../cooldown/store.svelte";
  import { formatEntryCountdown, formatProviderLabel } from "../cooldown/client";

  let isOpen = $derived(cooldownStore.drawerOpen);
  let entries = $derived(cooldownStore.entries);
  let activeCount = $derived(cooldownStore.activeCount);
  let policy = $derived(cooldownStore.policy);
  let sleepGuard = $derived(cooldownStore.sleepGuard);
  let nowMs = $derived(cooldownStore.nowMs);
  let busyIds = $derived(cooldownStore.busyIds);

  let selectedFallback = $derived(policy.fallback_enabled ? policy.fallback_target : "none");

  function handleKeydown(event: KeyboardEvent) {
    if (isOpen && event.key === "Escape") {
      event.preventDefault();
      cooldownStore.closeDrawer();
    }
  }

  function toggleSleepGuard() {
    void cooldownStore.updatePolicy({
      sleep_guard_enabled: !policy.sleep_guard_enabled,
    });
  }

  function handleFallbackChange(event: Event) {
    const target = (event.currentTarget as HTMLSelectElement).value;
    if (target === "none") {
      void cooldownStore.updatePolicy({
        fallback_enabled: false,
        fallback_target: "none",
      });
    } else {
      void cooldownStore.updatePolicy({
        fallback_enabled: true,
        fallback_target: target,
      });
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if isOpen}
  <!-- Backdrop scrim -->
  <div
    class="fixed inset-0 bottom-6 bg-background/55 backdrop-blur-[1px] transition-opacity"
    style:z-index={LAYERS.MODAL}
    onclick={() => cooldownStore.closeDrawer()}
    aria-hidden="true"
  ></div>

  <!-- Right-hand slide-over drawer (~420px wide) -->
  <div
    id="cooldown-drawer"
    data-testid="cooldown-queue-drawer"
    role="dialog"
    aria-modal="false"
    aria-label="Cooldown Queue"
    class="fixed top-0 right-0 bottom-6 w-[420px] max-w-full bg-surface border-l border-edge flex flex-col shadow-float text-textPrimary"
    style:z-index={LAYERS.MODAL + 1}
  >
    <!-- Drawer Header -->
    <div class="px-4 py-3 border-b border-edge flex items-start justify-between bg-surfaceHover/35 shrink-0">
      <div class="flex flex-col gap-0.5 min-w-0">
        <div class="flex items-center gap-2">
          <h2 class="text-sm font-semibold text-textPrimary tracking-tight">Cooldown Queue</h2>
          <span
            data-testid="cooldown-drawer-count"
            class="px-1.5 py-0.5 rounded bg-warn/15 border border-warn/45 text-warn font-mono text-micro tabular-nums leading-none"
          >
            {activeCount}
          </span>
        </div>
        <p class="text-meta text-textMuted">
          {#if activeCount === 0}
            No paused agents waiting for quota reset
          {:else}
            {activeCount} paused agent{activeCount === 1 ? "" : "s"} across Mavi and Terminal
          {/if}
        </p>
      </div>
      <button
        type="button"
        aria-label="Close Cooldown Queue"
        data-testid="cooldown-drawer-close"
        onclick={() => cooldownStore.closeDrawer()}
        class="w-7 h-7 rounded-lg flex items-center justify-center text-textMuted hover:bg-surfaceHover hover:text-textPrimary transition-colors shrink-0"
      >
        <X size={15} />
      </button>
    </div>

    <!-- Controls Strip (Two compact native rows matching Stitch design) -->
    <div class="border-b border-edge bg-surfaceHover/20 divide-y divide-edge/60 shrink-0">
      <!-- Row 1: Keep Mac awake toggle -->
      <div class="px-4 py-2.5 flex items-center justify-between gap-3">
        <div class="flex flex-col min-w-0">
          <div class="flex items-center gap-1.5">
            <Moon size={12} class={sleepGuard.active ? "text-accent shrink-0" : "text-textMuted shrink-0"} />
            <span class="text-meta font-medium text-textPrimary">Keep Mac awake while queued</span>
          </div>
          <span
            data-testid="cooldown-sleep-guard-note"
            class="text-micro {sleepGuard.battery_paused ? 'text-warn' : 'text-textMuted'} truncate"
          >
            {sleepGuard.reason}
          </span>
        </div>
        <button
          type="button"
          role="switch"
          aria-checked={policy.sleep_guard_enabled}
          aria-label="Keep Mac awake while queued"
          data-testid="cooldown-sleep-guard-toggle"
          onclick={toggleSleepGuard}
          class="relative inline-flex h-5 w-9 shrink-0 cursor-pointer rounded-full border transition-colors duration-150 focus:outline-none focus:ring-2 focus:ring-accent/50 {policy.sleep_guard_enabled
            ? 'border-accent/50 bg-accent'
            : 'border-edge bg-surfaceHover'}"
        >
          <span
            class="pointer-events-none inline-block h-3.5 w-3.5 transform rounded-full shadow transition duration-150 mt-[2px] {policy.sleep_guard_enabled
              ? 'translate-x-4 bg-background'
              : 'translate-x-0.5 bg-textMuted'}"
          ></span>
        </button>
      </div>

      <!-- Row 2: Fallback selector -->
      <div class="px-4 py-2 flex items-center justify-between gap-3">
        <label class="text-meta font-medium text-textPrimary" for="cooldown-fallback-select">
          Fallback if wait &gt; {policy.fallback_threshold_mins}m
        </label>
        <div class="relative shrink-0">
          <select
            id="cooldown-fallback-select"
            data-testid="cooldown-fallback-select"
            value={selectedFallback}
            onchange={handleFallbackChange}
            class="h-7 pl-2.5 pr-7 rounded-lg bg-background border border-edge text-meta text-textPrimary focus:outline-none focus:border-accent appearance-none cursor-pointer"
          >
            <option value="none">Keep paused</option>
            <option value="codex">Route to Codex</option>
            <option value="claude-sonnet">Route to Sonnet</option>
            <option value="claude-haiku">Route to Haiku</option>
          </select>
          <ChevronDown
            size={13}
            class="pointer-events-none absolute right-2 top-1/2 -translate-y-1/2 text-textMuted"
          />
        </div>
      </div>
    </div>

    {#if cooldownStore.lastError}
      <div class="px-4 py-2 bg-danger/10 border-b border-danger/30 text-micro text-danger">
        {cooldownStore.lastError}
      </div>
    {/if}

    <!-- Ordered List of Queued Sessions (Wakeup Stagger Order) -->
    <div class="flex-1 overflow-y-auto divide-y divide-edge/70">
      {#if entries.length === 0}
        <div class="px-4 py-10 text-center flex flex-col items-center gap-2">
          <p class="text-meta text-textPrimary font-medium">Fleet queue is clear</p>
          <p class="text-micro text-textMuted max-w-[280px] leading-relaxed">
            Rate-limited Mavi threads and terminal agents will appear here with staggered auto-resume timers.
          </p>
        </div>
      {:else}
        {#each entries as entry (entry.id)}
          {@const isBusy = Boolean(busyIds[entry.id])}
          {@const canSwitchModel = entry.fallback_eligible && policy.fallback_enabled && policy.fallback_target !== "none"}
          <div
            data-testid="cooldown-entry"
            class="px-4 py-3 hover:bg-surfaceHover/35 transition-colors"
          >
            <div class="flex items-start justify-between gap-2">
              <div class="flex flex-col gap-0.5 min-w-0">
                <div class="flex items-center gap-1.5 min-w-0">
                  <span class="w-1.5 h-1.5 rounded-full bg-warn shrink-0"></span>
                  <span class="text-meta font-medium text-textPrimary truncate">{entry.title}</span>
                </div>
                <div class="flex items-center gap-1.5 text-micro text-textMuted">
                  <span>{entry.session_kind === "mavi" ? "Mavi" : "Terminal"}</span>
                  <span>·</span>
                  <span>{formatProviderLabel(entry.provider)}</span>
                  {#if entry.permission_mode}
                    <span>·</span>
                    <span class="font-mono">{entry.permission_mode}</span>
                  {/if}
                </div>
              </div>
            </div>

            <div class="mt-2 flex items-center justify-between gap-2">
              <span class="font-mono text-micro text-warn tabular-nums leading-snug">
                {formatEntryCountdown(entry, nowMs)}
              </span>
              <div class="flex items-center gap-1.5 shrink-0">
                {#if canSwitchModel}
                  <button
                    type="button"
                    disabled={isBusy}
                    data-testid="cooldown-switch-model"
                    onclick={() => void cooldownStore.resumeNow(entry.id, true)}
                    class="h-7 px-2.5 rounded-lg bg-accent text-background font-medium text-micro hover:opacity-90 disabled:opacity-50 transition-opacity cursor-pointer"
                  >
                    Switch model now
                  </button>
                {:else}
                  <button
                    type="button"
                    disabled={isBusy}
                    data-testid="cooldown-resume-now"
                    onclick={() => void cooldownStore.resumeNow(entry.id, false)}
                    class="h-7 px-2.5 rounded-lg bg-surfaceHover border border-edge text-micro text-textPrimary hover:bg-surfaceHover/80 disabled:opacity-50 transition-colors cursor-pointer"
                  >
                    Resume now
                  </button>
                {/if}
                <button
                  type="button"
                  disabled={isBusy}
                  data-testid="cooldown-cancel"
                  onclick={() => void cooldownStore.cancel(entry.id)}
                  class="h-7 px-2 rounded-lg text-micro text-textMuted hover:bg-surfaceHover hover:text-textPrimary disabled:opacity-50 transition-colors cursor-pointer"
                >
                  Cancel
                </button>
              </div>
            </div>
          </div>
        {/each}
      {/if}
    </div>
  </div>
{/if}
