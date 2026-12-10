<script lang="ts">
  import { tick } from "svelte";
  import { Settings, X } from "@lucide/svelte";
  import { portal } from "../dom/portal";
  import {
    formatCompactTokens,
    formatRemainingWaiver,
    formatUsd,
    notifySpendBreakersChanged,
    spendApi,
    type LiveSpendHudModel,
    type SpendBreakerWaiveRequest,
    type SpendSummary,
  } from "../insights/spendHud";
  import { formatError } from "../ui/formatError";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit } from "../ui/popover";

  let {
    variant = "statusbar",
    repoPath = null,
    summary = null,
    hud,
    triggerEl = null,
    onClose,
    onRefresh,
  }: {
    variant?: "statusbar" | "terminal" | "run";
    repoPath?: string | null;
    summary?: SpendSummary | null;
    hud: LiveSpendHudModel;
    triggerEl?: HTMLButtonElement | null;
    onClose: (restoreFocus?: boolean) => void;
    onRefresh: () => Promise<void>;
  } = $props();

  let busyAction = $state<string | null>(null);
  let error = $state("");
  let waiverReason = $state("");
  let firstActionEl = $state<HTMLButtonElement | null>(null);

  $effect(() => {
    void tick().then(() => firstActionEl?.focus());
  });

  const effectiveDailyCap = $derived(
    summary?.breaker_status.effective_daily_cap_usd ?? summary?.breakers.daily_cap_usd ?? null,
  );
  const dailyPercent = $derived(
    effectiveDailyCap && effectiveDailyCap > 0
      ? Math.min(100, Math.round((hud.costUsd / effectiveDailyCap) * 100))
      : null,
  );
  const activeWaivers = $derived(
    summary?.breaker_status.active_waivers ?? summary?.breakers.active_waivers ?? [],
  );
  const trippedSessionRows = $derived(
    (summary?.sessions ?? []).filter(
      (row) =>
        row.tripped || (summary?.breaker_status.tripped_sessions ?? []).includes(row.session_id),
    ),
  );

  function openSpendSettings(): void {
    onClose(false);
    if (typeof window !== "undefined") {
      window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: { section: "agents" } }));
    }
  }

  async function grantWaiver(
    actionKey: string,
    partial: Omit<SpendBreakerWaiveRequest, "repo_path" | "reason">,
  ) {
    busyAction = actionKey;
    error = "";
    try {
      const note = waiverReason.trim();
      await spendApi.waiveBreaker({
        ...partial,
        repo_path: repoPath,
        reason: note || null,
      });
      waiverReason = "";
      notifySpendBreakersChanged({ repoPath });
      await onRefresh();
    } catch (err) {
      error = formatError(err);
    } finally {
      busyAction = null;
    }
  }

  async function revokeWaiver(waiverId: string) {
    busyAction = `revoke:${waiverId}`;
    error = "";
    try {
      await spendApi.revokeWaiver(waiverId, repoPath);
      notifySpendBreakersChanged({ repoPath });
      await onRefresh();
    } catch (err) {
      error = formatError(err);
    } finally {
      busyAction = null;
    }
  }

  const popoverConfig = $derived({
    anchor: {
      kind: "element" as const,
      element: triggerEl,
      gap: 6,
      place: variant === "statusbar" ? ("above" as const) : ("below" as const),
      align: "end" as const,
    },
    dismiss: {
      inside: "[data-spend-hud-panel], [data-spend-hud-trigger]",
      escape: "capture" as const,
      resize: true,
    },
    onDismiss: (reason: string) => onClose(reason === "escape"),
    revision: `${activeWaivers.length}:${trippedSessionRows.length}:${hud.alertLevel}:${Boolean(error)}`,
  });
</script>

<div
  use:portal={"body"}
  use:popover={popoverConfig}
  out:popoverExit
  data-spend-hud-panel
  data-testid="spend-hud-popover"
  role="dialog"
  aria-label="Live AI spend and circuit breaker overrides"
  class="fixed w-80 max-w-[calc(100vw-1rem)] gp-menu gp-pop p-3 text-xs text-textPrimary"
  style="z-index: {LAYERS.MENU}"
>
  <div class="flex flex-col gap-2.5">
    <div class="flex items-center justify-between gap-2">
      <div class="flex items-center gap-1.5 min-w-0">
        <span class="font-semibold text-textPrimary">Live AI spend</span>
        <span
          class="rounded px-1.5 py-0.5 text-micro font-medium {hud.alertLevel === 'tripped'
            ? 'bg-danger/15 text-danger'
            : hud.alertLevel === 'waived'
              ? 'bg-info/15 text-info'
              : summary?.breaker_status.armed
                ? 'bg-ok/15 text-ok'
                : 'bg-surfaceHover text-textMuted'}"
          data-testid="spend-popover-status"
        >
          {hud.alertLevel === "tripped"
            ? "Tripped"
            : hud.alertLevel === "waived"
              ? "Waived"
              : summary?.breaker_status.armed
                ? "Armed"
                : "Local"}
        </span>
      </div>
      <button
        type="button"
        class="gp-icon-btn"
        aria-label="Close spend popover"
        onclick={() => onClose(true)}
      >
        <X size={12} aria-hidden="true" />
      </button>
    </div>

    <div class="rounded-lg bg-surface p-2 flex flex-col gap-1.5">
      <div class="flex items-center justify-between gap-2 text-micro tabular-nums">
        <span class="text-textMuted">Today</span>
        <span class="font-semibold text-textPrimary">
          {formatUsd(hud.costUsd)}
          {#if effectiveDailyCap !== null}
            <span class="text-textMuted font-normal">/ {formatUsd(effectiveDailyCap)}</span>
          {/if}
        </span>
      </div>
      {#if dailyPercent !== null}
        <div class="h-1.5 w-full rounded-full bg-surfaceHover overflow-hidden">
          <div
            class="h-full rounded-full {hud.alertLevel === 'tripped'
              ? 'bg-danger'
              : hud.alertLevel === 'waived'
                ? 'bg-info'
                : dailyPercent >= 80
                  ? 'bg-warn'
                  : 'bg-accent'}"
            style="width: {dailyPercent}%"
          ></div>
        </div>
      {/if}
      <div class="flex items-center justify-between gap-2 text-micro text-textMuted tabular-nums">
        <span>{formatCompactTokens(hud.totalTokens)} tokens</span>
        {#if summary}
          <span>Month {formatUsd(summary.month_cost_usd)}</span>
        {/if}
      </div>
    </div>

    {#if activeWaivers.length > 0}
      <div
        class="rounded-lg border border-info/35 bg-info/10 p-2 flex flex-col gap-1.5"
        data-testid="spend-popover-waivers"
      >
        <div class="text-micro font-semibold text-info">Active waivers</div>
        {#each activeWaivers as waiver (waiver.id)}
          <div class="flex items-center justify-between gap-2 rounded bg-surface px-2 py-1 text-micro">
            <div class="min-w-0">
              <div class="font-medium text-textPrimary truncate">
                {#if waiver.scope === "session"}
                  Session {waiver.session_id}
                {:else if waiver.temp_cap_delta_usd}
                  +{formatUsd(waiver.temp_cap_delta_usd)} today
                {:else}
                  Daily snooze
                {/if}
              </div>
              <div class="text-textMuted truncate">
                {formatRemainingWaiver(waiver.expires_at_utc)}{waiver.reason ? ` · ${waiver.reason}` : ""}
              </div>
            </div>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={busyAction !== null}
              onclick={() => void revokeWaiver(waiver.id)}
              data-testid="spend-popover-revoke-waiver"
            >
              Revoke waiver
            </button>
          </div>
        {/each}
      </div>
    {/if}

    {#if trippedSessionRows.length > 0}
      <div
        class="rounded-lg border border-danger/35 bg-danger/10 p-2 flex flex-col gap-1.5"
        data-testid="spend-popover-tripped-sessions"
      >
        <div class="text-micro font-semibold text-danger">
          Tripped sessions ({trippedSessionRows.length})
        </div>
        {#each trippedSessionRows as row (row.session_id)}
          <div class="flex items-center justify-between gap-2 rounded bg-surface px-2 py-1 text-micro">
            <div class="min-w-0">
              <div class="font-mono text-textPrimary truncate">{row.session_id}</div>
              <div class="text-textMuted tabular-nums">
                {formatUsd(row.cost_usd)}
                {#if summary?.breakers.session_cap_usd}
                  / {formatUsd(summary.breakers.session_cap_usd)}
                {/if}
                · {row.agent_kind}
              </div>
            </div>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={busyAction !== null}
              onclick={() =>
                void grantWaiver(`session:${row.session_id}`, {
                  scope: "session",
                  session_id: row.session_id,
                  until_end_of_utc_day: true,
                })}
              data-testid="spend-popover-waive-session"
            >
              Waive session
            </button>
          </div>
        {/each}
      </div>
    {/if}

    <div class="flex flex-col gap-1.5">
      <label class="sr-only" for="spend-waiver-reason-{variant}">Optional waiver reason</label>
      <input
        id="spend-waiver-reason-{variant}"
        type="text"
        maxlength="240"
        bind:value={waiverReason}
        placeholder="Optional reason (logged to ledger)"
        class="gp-field text-micro"
        data-testid="spend-popover-reason-input"
      />
      <div class="grid grid-cols-2 gap-1.5">
        <button
          bind:this={firstActionEl}
          type="button"
          class="gp-btn justify-center"
          data-size="sm"
          disabled={busyAction !== null}
          onclick={() =>
            void grantWaiver("daily:30m", {
              scope: "daily",
              duration_minutes: 30,
            })}
          data-testid="spend-waive-30m"
        >
          Snooze 30m
        </button>
        <button
          type="button"
          class="gp-btn justify-center"
          data-size="sm"
          disabled={busyAction !== null}
          onclick={() =>
            void grantWaiver("daily:60m", {
              scope: "daily",
              duration_minutes: 60,
            })}
          data-testid="spend-waive-1h"
        >
          Snooze 1h
        </button>
        <button
          type="button"
          class="gp-btn justify-center"
          data-size="sm"
          disabled={busyAction !== null}
          onclick={() =>
            void grantWaiver("daily:eod", {
              scope: "daily",
              until_end_of_utc_day: true,
            })}
          data-testid="spend-waive-eod"
        >
          Rest of day
        </button>
        <button
          type="button"
          class="gp-btn justify-center"
          data-size="sm"
          disabled={busyAction !== null}
          onclick={() =>
            void grantWaiver("daily:+10", {
              scope: "daily",
              until_end_of_utc_day: true,
              temp_cap_delta_usd: 10,
            })}
          data-testid="spend-waive-plus10"
        >
          +$10 today
        </button>
      </div>
    </div>

    {#if error}
      <div
        class="rounded border border-danger/35 bg-danger/10 px-2 py-1 text-micro text-danger"
        role="alert"
        data-testid="spend-popover-error"
      >
        {error}
      </div>
    {/if}

    <div class="flex items-center justify-between pt-1">
      <span class="text-micro text-faint">Audited in local ledger</span>
      <button
        type="button"
        class="inline-flex items-center gap-1 text-micro font-medium text-accent hover:underline cursor-pointer"
        onclick={openSpendSettings}
        data-testid="spend-popover-open-settings"
      >
        <Settings size={11} aria-hidden="true" />
        <span>Spend breaker settings…</span>
      </button>
    </div>
  </div>
</div>
