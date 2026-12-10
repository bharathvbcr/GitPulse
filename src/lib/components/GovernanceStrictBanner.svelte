<script lang="ts">
  /**
   * Persistent top-level non-strict governance banner mirroring
   * `DrawStrictBanner` in `manvi/ui/tui/statusbar.go:L332-L356`.
   *
   * - Renders with zero layout height (unmounted) whenever `strict_run` is true
   *   or governance has not been reported.
   * - Intentionally NOT gated by `interfaceStore.showHarnessBadges` so relaxed,
   *   degraded, or grant-overridden runs can never masquerade as strict.
   */
  import { ShieldAlert } from "@lucide/svelte";
  import { activeGovernance, type GovernanceSummary } from "../stores/harnessStore";
  import { governanceReasonText } from "../harness/availability";
  import { openManviFocus } from "../ui/openManviFocus";

  let {
    governance: governanceProp,
  }: {
    /** Optional override for tests; defaults to the live `activeGovernance` store. */
    governance?: GovernanceSummary | null;
  } = $props();

  let governance = $derived(governanceProp !== undefined ? governanceProp : $activeGovernance);
  let show = $derived(Boolean(governance && !governance.strict_run));
  let reasonText = $derived(governanceReasonText(governance));
  let isYolo = $derived(governance?.posture_tier === "yolo");
</script>

{#if show && governance}
  <div
    role="status"
    aria-live="polite"
    data-testid="governance-strict-banner"
    data-posture-tier={governance.posture_tier}
    class="flex items-center gap-2 border-b px-3 py-1 text-xs shrink-0 select-none {isYolo
      ? 'border-danger/40 bg-danger/10 text-danger'
      : 'border-warning/40 bg-warning/10 text-warning'}"
  >
    <ShieldAlert size={13} class="shrink-0" aria-hidden="true" />
    <span class="gp-chip font-mono text-micro shrink-0" data-kind="label" data-tone={isYolo ? "danger" : "warn"}>
      {governance.posture_tier}
    </span>
    <span class="min-w-0 truncate">
      <strong class="font-semibold">not a strict run:</strong>
      {#if reasonText}
        <span> {reasonText}</span>
      {/if}
    </span>
    {#if governance.active_grant_count > 0}
      <span class="gp-chip font-mono text-micro shrink-0" data-kind="label" data-tone="accent">
        {governance.active_grant_count} granted
      </span>
    {/if}
    {#if governance.degraded_checks.length > 0}
      <span class="gp-chip font-mono text-micro shrink-0" data-kind="label" data-tone="warn">
        {governance.degraded_checks.length} degraded
      </span>
    {/if}
    <button
      type="button"
      class="ml-auto shrink-0 text-micro underline underline-offset-2 opacity-85 hover:opacity-100 cursor-pointer"
      onclick={() => openManviFocus("harness")}
    >
      Policy details
    </button>
  </div>
{/if}
