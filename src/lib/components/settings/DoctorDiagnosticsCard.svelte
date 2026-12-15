<script lang="ts">
  import { AlertTriangle, Check, RefreshCw, ShieldCheck, Stethoscope, Wrench } from "@lucide/svelte";
  import {
    getDoctorReport,
    proposedDoctorFixes,
    runDoctorFix,
    type DoctorReport,
  } from "../../settings/doctor";
  import { formatError } from "../../ui/formatError";

  let {
    compact = false,
    onOpenSettings,
  }: {
    compact?: boolean;
    onOpenSettings?: () => void;
  } = $props();

  let busy = $state(false);
  let fixing = $state(false);
  let confirmingFix = $state(false);
  let error = $state<string | null>(null);
  let report = $state<DoctorReport | null>(null);

  const proposedFixes = $derived(proposedDoctorFixes(report));
  const installedCount = $derived(report ? report.binaries.filter((b) => b.installed).length : 0);

  async function handleRunDoctor() {
    busy = true;
    error = null;
    confirmingFix = false;
    try {
      report = await getDoctorReport();
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleConfirmFix() {
    fixing = true;
    error = null;
    try {
      report = await runDoctorFix(true);
      confirmingFix = false;
    } catch (err) {
      error = formatError(err);
    } finally {
      fixing = false;
    }
  }

  function mcpStatusLabel(status: string): string {
    switch (status) {
      case "ok":
        return "Ready";
      case "fixed":
        return "Fixed";
      case "missing_env":
        return "Needs update";
      case "malformed":
        return "Invalid JSON";
      default:
        return "Check";
    }
  }

  function mcpStatusTone(status: string): "ok" | "warn" | "danger" {
    if (status === "ok" || status === "fixed") return "ok";
    if (status === "malformed") return "danger";
    return "warn";
  }
</script>

<div class="flex flex-col gap-2.5" data-testid="doctor-diagnostics-card">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div>
      <h4 class="gp-label flex items-center gap-1.5">
        <Stethoscope size={12} class="text-accent" />
        <span>Environment Doctor</span>
        {#if report}
          <span
            class="gp-chip text-micro"
            data-tone={report.ok ? "ok" : "warn"}
            data-kind="label"
            data-testid="doctor-status-chip"
          >
            {report.ok ? "Healthy" : "Issues found"}
          </span>
        {/if}
      </h4>
      {#if !compact}
        <p class="text-micro text-textMuted">
          Checks companion binaries, stale MCP servers, duplicate MCP registrations, and OS sandbox support.
        </p>
      {/if}
    </div>
    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-variant={compact ? undefined : "primary"}
        data-size="sm"
        disabled={busy || fixing}
        onclick={() => void handleRunDoctor()}
        data-testid="run-doctor-btn"
      >
        <RefreshCw size={11} />
        <span>{busy ? "Checking…" : report ? "Re-run Doctor" : "Run Doctor"}</span>
      </button>
      {#if onOpenSettings}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={onOpenSettings}
          data-testid="open-doctor-settings-btn"
        >
          <span>Open Diagnostics</span>
        </button>
      {/if}
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert" data-testid="doctor-error">
      {error}
    </div>
  {/if}

  {#if report}
    <div class="gp-card p-3 bg-background/65 flex flex-col gap-2.5 text-micro" data-testid="doctor-report">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <span class="font-medium text-textPrimary">
          Companion binaries ({installedCount}/{report.binaries.length} ready)
        </span>
        <span class="inline-flex items-center gap-1 text-textMuted">
          <ShieldCheck size={11} class={report.sandbox.available ? "text-ok" : "text-warn"} />
          <span>Sandbox: {report.sandbox.available ? "Available" : "Unavailable"} ({report.sandbox.backend})</span>
        </span>
      </div>

      <ul class="grid gap-1.5 sm:grid-cols-2" data-testid="doctor-binaries-list">
        {#each report.binaries as bin (bin.id)}
          <li class="rounded-lg bg-surfaceHover/35 px-2.5 py-1.5 flex items-center justify-between gap-2">
            <div class="min-w-0">
              <div class="font-mono text-textPrimary truncate">{bin.id}</div>
              <div class="text-textMuted truncate">
                {bin.installed ? (bin.version ?? bin.path ?? "Installed") : (bin.reason ?? "Not found")}
              </div>
            </div>
            <span class="gp-chip text-micro shrink-0" data-tone={bin.installed ? "ok" : "warn"} data-kind="label">
              {bin.installed ? "Ready" : "Missing"}
            </span>
          </li>
        {/each}
      </ul>

      {#if report.stale_processes.length > 0}
        <div class="space-y-1" data-testid="doctor-stale-list">
          <div class="font-medium text-textPrimary">Stale MCP processes ({report.stale_processes.length})</div>
          {#each report.stale_processes as proc (proc.pid)}
            <div class="rounded-lg bg-surfaceHover/35 px-2.5 py-1.5 flex items-center justify-between gap-2">
              <span class="font-mono text-textSecondary truncate">
                PID {proc.pid} · {proc.binary_id}
              </span>
              <span class="gp-chip text-micro shrink-0" data-tone={proc.killed ? "ok" : "warn"} data-kind="label">
                {proc.killed ? "Stopped" : "Stale"}
              </span>
            </div>
          {/each}
        </div>
      {/if}

      {#if report.mcp_duplicates.length > 0}
        <div class="space-y-1" data-testid="doctor-mcp-list">
          <div class="font-medium text-textPrimary">MCP registrations ({report.mcp_duplicates.length})</div>
          {#each report.mcp_duplicates as dup (`${dup.host}:${dup.config_path}`)}
            <div class="rounded-lg bg-surfaceHover/35 px-2.5 py-1.5 flex items-center justify-between gap-2">
              <div class="min-w-0">
                <div class="font-medium text-textPrimary truncate">{dup.host}</div>
                <div class="text-textMuted truncate">{dup.detail}</div>
              </div>
              <span class="gp-chip text-micro shrink-0" data-tone={mcpStatusTone(dup.status)} data-kind="label">
                {mcpStatusLabel(dup.status)}
              </span>
            </div>
          {/each}
        </div>
      {/if}

      {#if report.fixes_applied.length > 0}
        <div class="gp-notice text-micro" data-tone="ok" role="status" data-testid="doctor-fixes-applied">
          <Check size={13} class="mt-0.5 shrink-0" />
          <div class="space-y-0.5">
            <div class="font-medium">Applied fixes</div>
            {#each report.fixes_applied as applied (applied)}
              <div>{applied}</div>
            {/each}
          </div>
        </div>
      {/if}

      {#if proposedFixes.length > 0}
        {#if !confirmingFix}
          <div class="flex items-center justify-between gap-2 flex-wrap pt-1">
            <span class="text-warn inline-flex items-center gap-1">
              <AlertTriangle size={12} />
              <span>{proposedFixes.length} safe remediation{proposedFixes.length === 1 ? "" : "s"} available.</span>
            </span>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={fixing}
              onclick={() => (confirmingFix = true)}
              data-testid="doctor-review-fixes-btn"
            >
              <Wrench size={11} />
              <span>Review &amp; Confirm Fixes</span>
            </button>
          </div>
        {:else}
          <div class="gp-notice text-micro flex-col items-stretch gap-2" data-tone="warn" role="region" aria-label="Confirm doctor fixes" data-testid="doctor-confirm-panel">
            <div class="font-medium">Confirm safe fixes to apply:</div>
            <ul class="list-disc pl-4 space-y-0.5">
              {#each proposedFixes as action (action)}
                <li>{action}</li>
              {/each}
            </ul>
            <div class="flex items-center justify-end gap-1.5 pt-1">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={fixing}
                onclick={() => (confirmingFix = false)}
                data-testid="doctor-cancel-fix-btn"
              >
                Cancel
              </button>
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={fixing}
                onclick={() => void handleConfirmFix()}
                data-testid="doctor-confirm-fix-btn"
              >
                <Wrench size={11} />
                <span>{fixing ? "Applying…" : "Confirm & Apply Fixes"}</span>
              </button>
            </div>
          </div>
        {/if}
      {/if}
    </div>
  {/if}
</div>
