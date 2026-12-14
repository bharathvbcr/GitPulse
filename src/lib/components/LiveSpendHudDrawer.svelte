<script lang="ts">
  import { Clock, Coins, Flame, Settings, Trash2, X } from "@lucide/svelte";
  import {
    formatRemainingTime,
    formatUsd,
    SPEND_BOOST_PRESETS,
    type LiveSpendHudModel,
    type SpendBoostPreset,
    type SpendOverrideLease,
  } from "../insights/spendHud";
  import { LAYERS } from "../ui/layers";

  let {
    variant = "statusbar",
    hud,
    effectiveDailyCap = null,
    effectiveSessionCap = null,
    burnRateUsdPerHour = null,
    activeOverrides = [],
    nowMs = Date.now(),
    saving = false,
    drawerError = null,
    onClose,
    onGrantPreset,
    onRevokeOverride,
    onOpenSettings,
  }: {
    variant?: "statusbar" | "terminal" | "run";
    hud: LiveSpendHudModel;
    effectiveDailyCap?: number | null;
    effectiveSessionCap?: number | null;
    burnRateUsdPerHour?: number | null;
    activeOverrides?: readonly SpendOverrideLease[];
    nowMs?: number;
    saving?: boolean;
    drawerError?: string | null;
    onClose: () => void;
    onGrantPreset: (preset: SpendBoostPreset) => void;
    onRevokeOverride: (id: string) => void;
    onOpenSettings: () => void;
  } = $props();
</script>

<div
  class="gp-card absolute w-72 p-3 flex flex-col gap-2.5 shadow-lg {variant === 'statusbar'
    ? 'bottom-full right-0 mb-1.5'
    : 'top-full right-0 mt-1.5'}"
  style="z-index: {LAYERS.MENU}"
  role="dialog"
  aria-label="Spend governor controls"
  data-testid="spend-hud-drawer"
>
  <div class="flex items-center justify-between gap-2">
    <span class="gp-label flex items-center gap-1.5">
      <Coins size={12} class="text-accent" />
      <span>Spend Governor</span>
    </span>
    <button
      type="button"
      class="gp-icon-btn"
      data-size="sm"
      aria-label="Close spend drawer"
      onclick={onClose}
    >
      <X size={12} />
    </button>
  </div>

  {#if hud.alertReason}
    <div
      class="gp-notice text-micro"
      data-tone={hud.alertLevel === "tripped" ? "danger" : "warn"}
      role="status"
    >
      {hud.alertReason}
    </div>
  {/if}

  {#if drawerError}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{drawerError}</div>
  {/if}

  <div class="grid grid-cols-2 gap-2 text-micro font-mono">
    <div class="flex flex-col gap-0.5">
      <span class="text-textMuted font-sans">Today / Cap</span>
      <span class="text-textPrimary">
        {formatUsd(hud.costUsd)}
        {#if effectiveDailyCap !== null}
          / {formatUsd(effectiveDailyCap)}
        {/if}
      </span>
    </div>
    <div class="flex flex-col gap-0.5">
      <span class="text-textMuted font-sans">Burn rate</span>
      <span class="text-textPrimary flex items-center gap-1" data-testid="spend-hud-burn-rate">
        <Flame size={10} class="text-warn shrink-0" />
        {burnRateUsdPerHour !== null ? `${formatUsd(burnRateUsdPerHour)}/hr` : "Idle"}
      </span>
    </div>
  </div>

  {#if effectiveSessionCap !== null}
    <div class="text-micro text-textMuted font-mono">
      Session cap: {formatUsd(effectiveSessionCap)}
    </div>
  {/if}

  {#if activeOverrides.length > 0}
    <div class="flex flex-col gap-1 rounded bg-surfaceHover/40 p-2">
      <span class="text-micro font-medium text-textPrimary flex items-center gap-1">
        <Clock size={10} class="text-warn" />
        <span>Active timed overrides</span>
      </span>
      {#each activeOverrides as lease (lease.id)}
        {@const left = formatRemainingTime(lease.expires_at_utc, nowMs)}
        <div class="flex items-center justify-between gap-1.5 text-micro font-mono">
          <span class="truncate text-textPrimary">
            +{formatUsd(Math.max(lease.extra_daily_usd, lease.extra_session_usd))} · {left ?? "expiring"}
          </span>
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            data-tone="danger"
            aria-label="Revoke override"
            disabled={saving}
            onclick={() => onRevokeOverride(lease.id)}
            data-testid="spend-hud-revoke-override"
          >
            <Trash2 size={10} />
          </button>
        </div>
      {/each}
    </div>
  {/if}

  <div class="flex flex-col gap-1.5 pt-1">
    <span class="text-micro font-medium text-textPrimary">Timed override boost</span>
    <div class="flex items-center gap-1.5 flex-wrap">
      {#each SPEND_BOOST_PRESETS as preset (preset.id)}
        <button
          type="button"
          class="gp-btn font-mono"
          data-size="sm"
          disabled={saving}
          onclick={() => onGrantPreset(preset)}
          data-testid={`spend-hud-${preset.id}`}
        >
          {preset.label}
        </button>
      {/each}
    </div>
  </div>

  <div class="flex items-center justify-end pt-1">
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      onclick={onOpenSettings}
      data-testid="spend-hud-open-settings"
    >
      <Settings size={11} />
      <span>Settings → Agents</span>
    </button>
  </div>
</div>
