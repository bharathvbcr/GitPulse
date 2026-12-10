<script lang="ts">
  /**
   * What of DevCouncil is installed, and whether the copy that is installed is
   * the one that answers.
   *
   * `ExternalToolsPanel` above this covers the two binaries GitPulse can
   * install and manage. This covers the rest of the suite the setup wizard
   * offers — `dcstore`, `dcverify`, `dcgrep` and the Go host — which nothing
   * probed before, so an "analysis suite" install reported success from a
   * shell exit code and the app could not say what actually arrived.
   *
   * Two things it must not blur:
   *
   * * **Installed is not the same as versioned.** Modern components report
   *   their universal version number and component ID via JSON on `--version`,
   *   while legacy copies fallback to read-only handshakes without a version flag.
   * * **Unchecked is not the same as healthy.** `devmap doctor` needs a
   *   trusted repository to run in; without one the warnings section says so
   *   instead of showing an empty, reassuring list.
   */
  import { AlertTriangle, Check, RefreshCw, Wrench } from "@lucide/svelte";
  import { describeFailure } from "../ui/copy/describeFailure";
  import Skeleton from "./Skeleton.svelte";
  import { getDevcouncilSuite } from "../codeintel/client";
  import {
    healthSummary,
    missingSummary,
    needLabel,
    presetSummary,
    versionText,
  } from "../tools/devcouncilSuite";
  import { openSetupWizard, setWizardPreset } from "../tools/onboardingStore";
  import type { SuiteReport } from "../codeintel/types";

  let {
    /** Where the read-only `devmap doctor` probe runs. */
    repoPath = null,
    active = true,
  }: { repoPath?: string | null; active?: boolean } = $props();

  let report = $state<SuiteReport | null>(null);
  let loadError = $state<string | null>(null);
  let loading = $state(false);

  const health = $derived(report ? healthSummary(report) : null);

  async function refresh() {
    if (loading) return;
    loading = true;
    try {
      report = await getDevcouncilSuite(repoPath);
      loadError = null;
    } catch (error) {
      report = null;
      const copy = describeFailure({ verb: "check", object: "the code analysis components" }, error);
      loadError = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      loading = false;
    }
  }

  // Probe when the section is *shown*, not when the modal mounts.
  //
  // Settings mounts once, on whichever section was last open, so an
  // `onMount`-only probe left this panel saying "Probing installed
  // components…" forever for every user whose last section was not Agents —
  // which is almost everyone, since this section is where they are going, not
  // where they were. Guarded on `report` so re-entering the section does not
  // re-spawn a child process every time; the Re-check button is the deliberate
  // way to ask again.
  $effect(() => {
    if (active && !report && !loading && !loadError) void refresh();
  });
</script>

<div class="space-y-2" data-testid="devcouncil-suite">
  <div class="flex items-center justify-between gap-2">
    <h4 class="text-textPrimary text-meta font-medium">Code analysis tools</h4>
    <div class="flex items-center gap-1.5">
      {#if report && !report.suite.complete}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => {
            openSetupWizard("devmap", "install");
            setWizardPreset("analysis");
          }}
        >
          <Wrench size={10} />
          Set up missing
        </button>
      {/if}
      <button
        type="button"
        class="gp-btn" data-size="sm"
        disabled={loading}
        onclick={() => void refresh()}
      >
        <RefreshCw size={10} class={loading ? "animate-spin" : undefined} />
        Rescan
      </button>
    </div>
  </div>

  {#if loadError}
    <div class="gp-notice" data-tone="unknown" role="status">{loadError}</div>
  {:else if !report}
    <Skeleton variant="text" count={3} />
  {:else}
    <p
      class="text-micro leading-snug {report.suite.complete
        ? 'text-textMuted'
        : 'text-warn'}"
      data-testid="suite-missing-summary"
    >
      {missingSummary(report.suite.components)}
    </p>

    <details class="space-y-2" data-testid="suite-technical-details">
      <summary class="cursor-pointer select-none text-micro text-textMuted hover:text-textPrimary">
        Technical details: CLI binaries and presets
      </summary>
      <ul class="space-y-1.5 mt-2">
        {#each report.suite.components as component (component.id)}
          <li class="rounded-xl bg-background/60 p-2 space-y-0.5">
            <div class="flex items-start gap-2">
              <span class="mt-0.5 shrink-0">
                {#if component.installed}
                  <Check size={11} class="text-ok" />
                {:else if component.need === "optional"}
                  <span class="text-textMuted text-meta leading-none">—</span>
                {:else}
                  <AlertTriangle size={11} class="text-warn" />
                {/if}
              </span>
              <div class="min-w-0 flex-1">
                <div class="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
                  <span class="text-textPrimary text-meta font-mono font-medium"
                    >{component.id}</span
                  >
                  <span class="text-textMuted text-micro">{needLabel(component.need)}</span>
                </div>
                <p class="text-textMuted text-micro leading-snug">{component.purpose}</p>
                {#if component.installed}
                  <p class="text-textMuted text-micro font-mono break-all leading-snug opacity-80">
                    {versionText(component.version)}
                  </p>
                  {#if component.path}
                    <p class="text-textMuted text-micro font-mono break-all leading-snug opacity-60">
                      {component.path}
                    </p>
                  {/if}
                {:else if component.reason}
                  <p class="text-micro leading-snug {component.need === 'optional' ? 'text-textMuted' : 'text-warn'}">
                    {component.reason}
                  </p>
                {/if}
              </div>
            </div>
          </li>
        {/each}
      </ul>

      <div class="space-y-0.5 mt-2">
        <h5 class="gp-label">Install presets</h5>
        {#each report.suite.presets as preset (preset.id)}
          <p class="text-textMuted text-micro leading-snug">
            <span class="font-mono">{preset.id}</span>: {presetSummary(preset)}
          </p>
        {/each}
      </div>
    </details>

    <div class="space-y-0.5">
      <h5 class="gp-label">Installation health</h5>
      {#if health?.kind === "unchecked"}
        <div class="gp-notice" data-tone="unknown" role="status" data-testid="doctor-unchecked">
          Couldn't check installation health. {health.reason}
        </div>
      {:else if health?.kind === "clean"}
        <p class="text-textMuted text-micro leading-snug">
          The installation check found nothing to report.
        </p>
      {:else if health}
        <ul class="space-y-1">
          {#each health.warnings as warning, i (`${i}:${warning.slice(0, 40)}`)}
            <li
              class="text-warn text-micro leading-snug break-words"
            >
              {warning}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  {/if}
</div>
