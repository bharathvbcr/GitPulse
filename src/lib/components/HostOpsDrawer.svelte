<script lang="ts">
  import { Gauge } from "@lucide/svelte";
  import Dialog from "./Dialog.svelte";
  import HostLoadSection from "./health/HostLoadSection.svelte";
  import HostReliefSection from "./health/HostReliefSection.svelte";
  import TerminalIncidentsSection from "./health/TerminalIncidentsSection.svelte";

  /**
   * Global slide-over drawer for machine-wide host operations: live host load,
   * memory-pressure relief controls, and terminal incident recovery.
   *
   * Mounted at the App.svelte shell level outside the repository surface so
   * urgent memory-pressure triage and crashed-session recovery stay reachable
   * from any surface, with no repository open, or while a repository scan is
   * loading or failed. Composes the shared Dialog sheet shell so scrim
   * dismissal, Escape handling, transitions, and focus trapping stay unified;
   * all child polling and event listeners mount inside Dialog's `{#if open}`
   * and dispose cleanly when the drawer closes.
   */
  let {
    isOpen = false,
    onClose,
    returnFocusTo = null,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
    /** Trigger control to restore focus to when the drawer closes. */
    returnFocusTo?: HTMLElement | null;
  } = $props();

  // Set when handing off directly to another modal (e.g. steward Settings) so
  // Dialog's focus-trap teardown does not pull focus back to the drawer trigger.
  let suppressFocusRestore = false;

  $effect(() => {
    if (isOpen) suppressFocusRestore = false;
  });

  function handoffToSettings(): void {
    suppressFocusRestore = true;
    onClose?.();
  }
</script>

<Dialog
  open={isOpen}
  size="sheet"
  edge="right"
  sheetWidth="wide"
  subtitle="Machine-wide load, memory protection, and terminal incident recovery across every repository."
  bodyClass="@container py-4 space-y-6"
  {returnFocusTo}
  restoreFocus={() => !suppressFocusRestore}
  panelTestId="host-ops-drawer"
  backdropTestId="host-ops-backdrop"
  closeTestId="host-ops-close"
  closeLabel="Close Host Operations"
  onclose={onClose}
>
  {#snippet title()}
    <span class="flex items-center gap-2">
      <Gauge size={16} class="shrink-0 text-accent" aria-hidden="true" />
      <span>Host Operations</span>
    </span>
  {/snippet}

  <section
    id="host-ops-section-host-load"
    aria-labelledby="host-ops-heading-host-load"
    aria-describedby="host-ops-heading-host-load-desc"
    data-host-ops-section="host-load"
    class="space-y-2"
  >
    <span id="host-ops-heading-host-load-desc" class="sr-only">
      This machine's memory pressure, the agent sessions running on it, and what is using memory — for every repository.
    </span>
    <h3 id="host-ops-heading-host-load" class="gp-label">Host load</h3>
    <HostLoadSection onBeforeOpenSettings={handoffToSettings} />
    <HostReliefSection />
  </section>

  <div class="pt-2">
    <TerminalIncidentsSection />
  </div>
</Dialog>
