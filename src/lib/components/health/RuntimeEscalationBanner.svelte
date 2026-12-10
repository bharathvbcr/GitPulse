<script lang="ts">
  import { AlertTriangle, ArrowDown, Play, RotateCw, ShieldQuestionMark } from "@lucide/svelte";
  import {
    buildRuntimeEscalation,
    jumpToHealthSection,
  } from "../../health/runtimeEscalation";
  import {
    hostReliefActionStore,
    reliefStatusKey,
    triggerResumeAll,
    type ReliefOutcome,
  } from "../../health/hostRelief";
  import {
    reopenAllTerminalLedgerOffers,
    terminalIncidentsStore,
    type SessionLedgerOffer,
  } from "../../health/terminalIncidents";
  import type { HealthSummary } from "../../health/summary";
  import type { TerminalIncident } from "../../terminal/incident";
  import type { HostLoadStatus } from "../../stores/hostLoadStore";
  import type { ManviStewardStatus } from "../../steward/types";
  import { roleTextClass, roleTone } from "./tone";

  /**
   * Compact above-the-fold runtime escalation strip rendered directly below
   * `HealthSummaryCard` inside the `summary` region only when `host-load` or
   * `terminal-incidents` has tone `warn`, `critical`, or `unknown`.
   *
   * Renders nothing when both runtime facets are calm.
   */
  let {
    summary,
    incidents,
    ledgerOffers,
    hostLoad,
    relief,
    steward,
  }: {
    summary: HealthSummary;
    incidents: readonly TerminalIncident[];
    ledgerOffers: readonly SessionLedgerOffer[];
    hostLoad: HostLoadStatus | null;
    relief: ReliefOutcome | null;
    steward: ManviStewardStatus | null;
  } = $props();

  const model = $derived(
    buildRuntimeEscalation({
      summary,
      incidents,
      ledgerOffers,
      hostLoad,
      relief,
      steward,
    }),
  );

  const reliefAction = $derived($hostReliefActionStore);
  const reliefRequested = $derived(
    reliefAction.requestedAgainst !== null &&
      reliefAction.requestedAgainst === reliefStatusKey(relief),
  );
  const reopeningAll = $derived($terminalIncidentsStore.reopeningAll);
  const reopenAllError = $derived($terminalIncidentsStore.reopenAllError);

  const actionBusy = $derived(
    model?.primaryAction === "resume-all"
      ? reliefAction.requesting
      : model?.primaryAction === "reopen-all"
        ? reopeningAll
        : false,
  );

  const actionError = $derived(
    model?.primaryAction === "resume-all"
      ? reliefAction.error || null
      : model?.primaryAction === "reopen-all"
        ? reopenAllError
        : null,
  );

  function handlePrimaryAction() {
    if (!model?.primaryAction) return;
    if (model.primaryAction === "resume-all") {
      void triggerResumeAll(relief);
    } else if (model.primaryAction === "reopen-all") {
      void reopenAllTerminalLedgerOffers(ledgerOffers);
    }
  }
</script>

{#if model}
  <div
    class="gp-notice px-3.5 py-2 shadow-card"
    data-tone={roleTone(model.tone)}
    data-testid="runtime-escalation-banner"
    role="status"
  >
    <div class="min-w-0 flex-1 flex items-center justify-between gap-3 flex-wrap">
      <div class="min-w-0 flex-1 flex items-center gap-2">
        {#if model.tone === "unknown"}
          <ShieldQuestionMark
            size={16}
            class="{roleTextClass(roleTone(model.tone))} shrink-0"
            aria-hidden="true"
          />
        {:else}
          <AlertTriangle
            size={16}
            class="{roleTextClass(roleTone(model.tone))} shrink-0"
            aria-hidden="true"
          />
        {/if}
        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-2 min-w-0">
            <span
              class="text-meta font-medium text-textPrimary truncate"
              title={model.headline}
              data-testid="runtime-escalation-headline"
            >
              {model.headline}
            </span>
            {#if model.affectedLabel}
              <span
                class="gp-chip shrink-0"
                data-kind="label"
                data-tone={roleTone(model.tone)}
                data-testid="runtime-escalation-count"
              >
                {model.affectedLabel}
              </span>
            {/if}
            {#if model.secondaryLabel}
              <span
                class="text-micro text-textMuted truncate hidden @xl:inline"
                title={model.secondaryLabel}
                data-testid="runtime-escalation-secondary"
              >
                · {model.secondaryLabel}
              </span>
            {/if}
          </div>
          {#if actionError}
            <p
              class="text-micro text-danger truncate"
              role="alert"
              title={actionError}
              data-testid="runtime-escalation-error"
            >
              {actionError}
            </p>
          {:else if model.primaryAction === "resume-all" && reliefRequested}
            <p
              class="text-micro text-textMuted truncate"
              data-testid="runtime-escalation-requested"
            >
              Resume requested. The supervisor resumes them on its next check.
            </p>
          {/if}
        </div>
      </div>

      <div class="flex items-center gap-1.5 shrink-0">
        {#if model.primaryAction && model.primaryActionLabel}
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={actionBusy}
            data-testid={model.primaryAction === "resume-all"
              ? "runtime-escalation-resume-all"
              : "runtime-escalation-reopen-all"}
            onclick={handlePrimaryAction}
          >
            {#if model.primaryAction === "resume-all"}
              <Play size={12} aria-hidden="true" />
            {:else}
              <RotateCw size={12} class={actionBusy ? "animate-spin" : ""} aria-hidden="true" />
            {/if}
            {model.primaryActionLabel}
          </button>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="runtime-escalation-jump"
          onclick={() => jumpToHealthSection(model.targetSection)}
        >
          <ArrowDown size={12} aria-hidden="true" />
          {model.jumpLabel}
        </button>
      </div>
    </div>
  </div>
{/if}
