<script lang="ts">
  import SettingToggle from "./SettingToggle.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import { cooldownStore } from "../cooldown/store.svelte";
  import type { FallbackConfirmationMode } from "../cooldown/types";

  let policy = $derived(cooldownStore.policy);

  const THRESHOLD_OPTIONS = [
    { value: "15", label: "15m", title: "Trigger fallback when wait exceeds 15 minutes" },
    { value: "30", label: "30m", title: "Trigger fallback when wait exceeds 30 minutes" },
    { value: "60", label: "1h", title: "Trigger fallback when wait exceeds 1 hour" },
    { value: "120", label: "2h", title: "Trigger fallback when wait exceeds 2 hours" },
  ] as const;

  const STAGGER_OPTIONS = [
    { value: "5", label: "5s", title: "Stagger parallel wakeups by 5 seconds" },
    { value: "15", label: "15s", title: "Stagger parallel wakeups by 15 seconds" },
    { value: "30", label: "30s", title: "Stagger parallel wakeups by 30 seconds" },
    { value: "60", label: "60s", title: "Stagger parallel wakeups by 60 seconds" },
  ] as const;

  const CONFIRM_OPTIONS = [
    { value: "ask", label: "Ask first", title: "Highlight eligible sessions and wait for one-click switch" },
    { value: "auto", label: "Auto-handoff", title: "Automatically hand off eligible sessions to the fallback model" },
  ] as const;

  function toggleFallback(enabled: boolean) {
    void cooldownStore.updatePolicy({
      fallback_enabled: enabled,
      fallback_target: enabled && policy.fallback_target === "none" ? "codex" : policy.fallback_target,
    });
  }

  function setTarget(event: Event) {
    const value = (event.currentTarget as HTMLSelectElement).value;
    void cooldownStore.updatePolicy({
      fallback_target: value,
      fallback_enabled: value !== "none",
    });
  }
</script>

<div class="flex flex-col gap-3">
  <div class="flex items-center justify-between gap-2">
    <div>
      <h3 class="gp-label">Cooldown queue &amp; fallback routing</h3>
      <p class="text-micro text-textMuted mt-0.5">
        Automatically queue rate-limited Mavi and terminal agents, stagger batch wakeups through RateGovernor, and optionally hand off long waits.
      </p>
    </div>
  </div>

  <SettingToggle
    label="Keep Mac awake while cooldown timers are active"
    description="Acquires a macOS idle-sleep assertion while queued timers are pending. Releases automatically when the queue empties or battery drops below 20%."
    checked={policy.sleep_guard_enabled}
    onchange={(checked) => void cooldownStore.updatePolicy({ sleep_guard_enabled: checked })}
  />

  <div class="flex items-start justify-between gap-3 py-1.5 flex-wrap">
    <div class="min-w-0">
      <div class="text-textPrimary text-meta font-medium">Wakeup stagger interval</div>
      <div class="text-textMuted text-micro mt-0.5">
        Spacing between parallel sessions resuming on the same provider to avoid re-triggering HTTP 429 limits.
      </div>
    </div>
    <div class="shrink-0">
      <SettingSegment
        ariaLabel="Wakeup stagger interval"
        size="sm"
        value={String(policy.stagger_interval_secs)}
        options={STAGGER_OPTIONS}
        onselect={(val) => void cooldownStore.updatePolicy({ stagger_interval_secs: Number(val) })}
      />
    </div>
  </div>

  <SettingToggle
    label="Enable fallback model routing"
    description="Off by default so Waylode never switches providers or incurs unexpected API billing silently. Preserves permission mode and worktree boundary."
    checked={policy.fallback_enabled}
    onchange={toggleFallback}
  />

  {#if policy.fallback_enabled}
    <div class="pl-3 border-l border-edge/70 flex flex-col gap-3">
      <div class="flex items-center justify-between gap-3">
        <div>
          <label for="settings-fallback-target" class="text-meta font-medium text-textPrimary">
            Fallback target model / provider
          </label>
          <p class="text-micro text-textMuted">
            Model or provider used when a cooldown exceeds your wait threshold.
          </p>
        </div>
        <select
          id="settings-fallback-target"
          value={policy.fallback_target}
          onchange={setTarget}
          class="h-8 px-2.5 rounded-lg bg-background border border-edge text-meta text-textPrimary"
        >
          <option value="codex">Codex</option>
          <option value="claude-sonnet">Claude Sonnet</option>
          <option value="claude-haiku">Claude Haiku</option>
        </select>
      </div>

      <div class="flex items-start justify-between gap-3 py-1.5 flex-wrap">
        <div class="min-w-0">
          <div class="text-textPrimary text-meta font-medium">Wait threshold before fallback</div>
          <div class="text-textMuted text-micro mt-0.5">
            Minimum cooldown wait time before a queued session becomes eligible for fallback routing.
          </div>
        </div>
        <div class="shrink-0">
          <SettingSegment
            ariaLabel="Wait threshold before fallback"
            size="sm"
            value={String(policy.fallback_threshold_mins)}
            options={THRESHOLD_OPTIONS}
            onselect={(val) => void cooldownStore.updatePolicy({ fallback_threshold_mins: Number(val) })}
          />
        </div>
      </div>

      <div class="flex items-start justify-between gap-3 py-1.5 flex-wrap">
        <div class="min-w-0">
          <div class="text-textPrimary text-meta font-medium">Fallback confirmation mode</div>
          <div class="text-textMuted text-micro mt-0.5">
            Choose whether to confirm each handoff in the Cooldown Queue drawer or switch automatically.
          </div>
        </div>
        <div class="shrink-0">
          <SettingSegment
            ariaLabel="Fallback confirmation mode"
            size="sm"
            value={policy.fallback_confirmation}
            options={CONFIRM_OPTIONS}
            onselect={(val) =>
              void cooldownStore.updatePolicy({
                fallback_confirmation: val as FallbackConfirmationMode,
              })}
          />
        </div>
      </div>
    </div>
  {/if}
</div>
