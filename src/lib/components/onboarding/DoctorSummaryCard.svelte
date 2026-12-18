<script lang="ts">
  import { onMount } from "svelte";
  import {
    AlertTriangle,
    CheckCircle2,
    RefreshCw,
    ShieldCheck,
    Wrench,
  } from "@lucide/svelte";
  import { isTauri } from "../../platform";
  import {
    applyWaylodeDoctorFixPlan,
    fetchWaylodeDoctorFixPlan,
    fetchWaylodeDoctorSummary,
    type DoctorFixPlan,
    type WaylodeDoctorSummary,
  } from "../../tools/doctorSummary";
  import { openSetupWizard } from "../../tools/onboardingStore";
  import { formatError } from "../../ui/formatError";

  let {
    onOpenSetup,
  }: {
    onOpenSetup?: () => void;
  } = $props();

  let summary = $state<WaylodeDoctorSummary | null>(null);
  let loading = $state(false);
  let loadError = $state<string | null>(null);

  let fixPlan = $state<DoctorFixPlan | null>(null);
  let planning = $state(false);
  let applying = $state(false);
  let fixError = $state<string | null>(null);
  let appliedNotes = $state<string[]>([]);

  const installedCount = $derived(
    summary ? summary.binaries.filter((b) => b.installed).length : 0,
  );
  const totalBinaries = $derived(summary ? summary.binaries.length : 0);
  const unresolvedMcpCount = $derived(
    summary
      ? summary.mcp_duplicates.filter(
          (d) => d.status === "missing_env" || d.status === "malformed",
        ).length
      : 0,
  );
  const hasFixableIssues = $derived((summary?.fixable_count ?? 0) > 0);
  const hasMissingBinaries = $derived((summary?.missing_binaries.length ?? 0) > 0);
  const planTargetCount = $derived(
    fixPlan ? fixPlan.stale_processes.length + fixPlan.mcp_configs.length : 0,
  );

  async function refreshSummary() {
    if (!isTauri()) return;
    loading = true;
    loadError = null;
    try {
      summary = await fetchWaylodeDoctorSummary();
    } catch (err) {
      loadError = formatError(err);
    } finally {
      loading = false;
    }
  }

  async function reviewFixes() {
    if (!isTauri() || planning || applying) return;
    planning = true;
    fixError = null;
    appliedNotes = [];
    try {
      const plan = await fetchWaylodeDoctorFixPlan();
      if (plan.stale_processes.length === 0 && plan.mcp_configs.length === 0) {
        fixPlan = null;
        await refreshSummary();
      } else {
        fixPlan = plan;
      }
    } catch (err) {
      fixError = formatError(err);
    } finally {
      planning = false;
    }
  }

  async function applyFixes() {
    if (!fixPlan || applying) return;
    applying = true;
    fixError = null;
    try {
      const result = await applyWaylodeDoctorFixPlan(fixPlan);
      summary = result.summary;
      appliedNotes = result.applied;
      fixPlan = null;
    } catch (err) {
      fixError = formatError(err);
    } finally {
      applying = false;
    }
  }

  function cancelReview() {
    fixPlan = null;
    fixError = null;
  }

  function launchCompanionInstall() {
    if (onOpenSetup) {
      onOpenSetup();
    } else {
      openSetupWizard("devmap", "explain");
    }
  }

  onMount(() => {
    void refreshSummary();
  });
</script>

<section
  class="rounded-xl bg-surface p-3.5 border border-edge space-y-3 text-left"
  aria-label="Environment diagnostics"
  data-testid="doctor-summary-card"
>
  <div class="flex items-center justify-between gap-2">
    <div class="flex items-center gap-2 min-w-0">
      {#if summary?.ok}
        <CheckCircle2 size={15} class="text-success shrink-0" />
      {:else if summary}
        <AlertTriangle size={15} class="text-warning shrink-0" />
      {:else}
        <ShieldCheck size={15} class="text-accent shrink-0" />
      {/if}
      <div class="min-w-0">
        <div class="text-xs font-semibold text-textPrimary truncate">Environment diagnostics</div>
        <div class="text-micro text-textMuted">
          {#if !isTauri()}
            Live diagnostics run in the desktop app.
          {:else if loading && !summary}
            Checking companion tools and MCP health…
          {:else if summary?.ok}
            All companion binaries, sandbox, and MCP configs look healthy.
          {:else if summary}
            {summary.warnings.length} {summary.warnings.length === 1 ? "item needs" : "items need"} attention
          {:else}
            Status unavailable
          {/if}
        </div>
      </div>
    </div>

    {#if isTauri()}
      <button
        type="button"
        class="gp-btn px-2! py-1! text-micro! shrink-0"
        disabled={loading || applying}
        onclick={() => void refreshSummary()}
      >
        <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
        <span>Refresh</span>
      </button>
    {/if}
  </div>

  {#if loadError}
    <p class="text-micro text-danger" role="alert">{loadError}</p>
  {/if}

  {#if summary}
    <div class="grid grid-cols-3 gap-2 text-micro">
      <div class="rounded-lg bg-background p-2 border border-edge">
        <div class="text-textMuted">Binaries</div>
        <div class="font-semibold text-textPrimary mt-0.5">
          {installedCount}/{totalBinaries}
        </div>
      </div>
      <div class="rounded-lg bg-background p-2 border border-edge">
        <div class="text-textMuted">Stale MCP</div>
        <div class="font-semibold mt-0.5 {summary.stale_processes.length > 0 ? 'text-warning' : 'text-textPrimary'}">
          {summary.stale_processes.length}
        </div>
      </div>
      <div class="rounded-lg bg-background p-2 border border-edge">
        <div class="text-textMuted">MCP configs</div>
        <div class="font-semibold mt-0.5 {unresolvedMcpCount > 0 ? 'text-warning' : 'text-textPrimary'}">
          {unresolvedMcpCount === 0 ? "Clean" : `${unresolvedMcpCount} issue${unresolvedMcpCount === 1 ? "" : "s"}`}
        </div>
      </div>
    </div>

    {#if hasMissingBinaries}
      <div class="rounded-lg bg-background p-2.5 border border-edge space-y-2">
        <div class="text-micro text-textMuted">
          Missing companion tools:
          <span class="font-mono text-textPrimary">{summary.missing_binaries.join(", ")}</span>
        </div>
        <button
          type="button"
          class="gp-btn px-2.5! py-1! text-micro!"
          onclick={launchCompanionInstall}
          data-testid="doctor-install-companions"
        >
          <span>Install DevCouncil &amp; Manvi</span>
        </button>
      </div>
    {/if}

    {#if hasFixableIssues && !fixPlan}
      <div class="flex items-center justify-between gap-2 pt-1">
        <span class="text-micro text-textMuted">
          {summary.fixable_count} {summary.fixable_count === 1 ? "fixable issue" : "fixable issues"} ready to review
        </span>
        <button
          type="button"
          class="gp-btn-primary px-2.5! py-1! text-micro!"
          disabled={planning || applying}
          onclick={() => void reviewFixes()}
          data-testid="doctor-review-fixes"
        >
          <Wrench size={12} />
          <span>{planning ? "Inspecting…" : "Review & fix"}</span>
        </button>
      </div>
    {/if}

    {#if fixPlan && planTargetCount > 0}
      <div
        class="rounded-lg bg-background p-3 border border-accent/35 space-y-2.5"
        data-testid="doctor-fix-preview"
      >
        <div class="text-xs font-semibold text-textPrimary">
          Review exact repair targets ({planTargetCount})
        </div>

        {#if fixPlan.stale_processes.length > 0}
          <div class="space-y-1">
            <div class="text-micro font-medium text-textMuted">Stale MCP processes to stop (SIGTERM)</div>
            <ul class="space-y-1 text-micro font-mono text-textPrimary">
              {#each fixPlan.stale_processes as proc (proc.pid)}
                <li class="truncate" title={proc.binary_path}>
                  PID {proc.pid} · {proc.binary_id} · {proc.binary_path}
                </li>
              {/each}
            </ul>
          </div>
        {/if}

        {#if fixPlan.mcp_configs.length > 0}
          <div class="space-y-1">
            <div class="text-micro font-medium text-textMuted">MCP configs to update (WAYLODE_MCP_NO_DEVMAP=1)</div>
            <ul class="space-y-1 text-micro font-mono text-textPrimary">
              {#each fixPlan.mcp_configs as cfg (cfg.config_path)}
                <li class="truncate" title={cfg.config_path}>
                  {cfg.host} · {cfg.config_path} ({cfg.server_names.join(", ")})
                </li>
              {/each}
            </ul>
          </div>
        {/if}

        <p class="text-micro text-textMuted">
          Waylode will ask for confirmation in a native system dialog listing these exact targets before making any changes.
        </p>

        <div class="flex items-center gap-2">
          <button
            type="button"
            class="gp-btn-primary px-2.5! py-1! text-micro!"
            disabled={applying}
            onclick={() => void applyFixes()}
            data-testid="doctor-apply-fixes"
          >
            <span>{applying ? "Awaiting confirmation…" : "Apply fixes"}</span>
          </button>
          <button
            type="button"
            class="gp-btn px-2.5! py-1! text-micro!"
            disabled={applying}
            onclick={cancelReview}
          >
            <span>Cancel</span>
          </button>
        </div>
      </div>
    {/if}

    {#if appliedNotes.length > 0}
      <div class="rounded-lg bg-background p-2 border border-edge text-micro text-success" role="status">
        Applied {appliedNotes.length} {appliedNotes.length === 1 ? "fix" : "fixes"}.
      </div>
    {/if}

    {#if fixError}
      <p class="text-micro text-danger" role="alert">{fixError}</p>
    {/if}
  {/if}
</section>
