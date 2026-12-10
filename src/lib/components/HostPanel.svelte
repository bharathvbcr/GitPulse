<script lang="ts">
  import PageHeader from "./PageHeader.svelte";
  import PageBody from "./PageBody.svelte";
  import HostLoadSection from "./health/HostLoadSection.svelte";
  import HostReliefSection from "./health/HostReliefSection.svelte";
  import TerminalIncidentsSection from "./health/TerminalIncidentsSection.svelte";
</script>

<div class="flex-1 flex flex-col min-h-0 bg-background" data-testid="host-panel">
  <PageHeader
    title="Host"
    description="This machine's load, memory protection, and terminal recovery across every repository."
  />

  <PageBody>
    <section
      id="host-section-host-load"
      tabindex="-1"
      aria-labelledby="host-heading-host-load"
      aria-describedby="host-heading-host-load-desc"
      data-host-section="host-load"
      class="scroll-mt-2 space-y-2 focus:outline-hidden"
    >
      <span id="host-heading-host-load-desc" class="sr-only">
        This machine's memory pressure, the agent sessions running on it, and what is using memory — for every repository, not just this one.
      </span>
      <div class="flex items-center justify-between gap-3 flex-wrap">
        <h3 id="host-heading-host-load" class="gp-label flex items-baseline gap-2">
          <span>Host load</span>
        </h3>
      </div>
      <HostLoadSection>
        {#snippet relief()}
          <HostReliefSection />
        {/snippet}
      </HostLoadSection>
    </section>

    <TerminalIncidentsSection />
  </PageBody>
</div>
