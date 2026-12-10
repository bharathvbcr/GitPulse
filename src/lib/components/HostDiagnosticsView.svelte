<script lang="ts">
  import { Activity } from "@lucide/svelte";
  import PageBody from "./PageBody.svelte";
  import HealthSection from "./health/HealthSection.svelte";
  import HostLoadSection from "./health/HostLoadSection.svelte";
  import HostReliefSection from "./health/HostReliefSection.svelte";
  import TerminalIncidentsSection from "./health/TerminalIncidentsSection.svelte";

  /**
   * Standalone global surface for machine-wide host diagnostics.
   *
   * Renders memory pressure, host load relief, and externally killed terminal
   * incidents independently of any open repository or per-repository Health scan.
   */
</script>

<div class="flex-1 flex flex-col min-h-0 min-w-0 bg-background" data-testid="host-diagnostics-view">
  <div class="shrink-0 flex items-center justify-between gap-3 px-4 py-2.5 bg-surface/60">
    <div class="flex items-center gap-2 min-w-0">
      <Activity size={15} class="text-accent shrink-0" aria-hidden="true" />
      <div class="min-w-0">
        <h2 class="text-xs font-semibold text-textPrimary leading-tight">Host Diagnostics</h2>
        <p class="text-micro text-textMuted leading-snug truncate">
          Machine-wide memory pressure, load relief, and terminal incidents — independent of any repository scan.
        </p>
      </div>
    </div>
  </div>

  <PageBody testId="host-diagnostics-body">
    <HealthSection id="host-load">
      <HostLoadSection />
      <HostReliefSection />
    </HealthSection>

    <TerminalIncidentsSection />
  </PageBody>
</div>
