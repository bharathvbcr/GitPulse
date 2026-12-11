<script lang="ts">
  import { onMount } from "svelte";
  import { RefreshCw, ShieldCheck, Wrench } from "@lucide/svelte";
  import {
    fetchReadiness,
    hasRemediableDoctorIssues,
    remediateDoctor,
    type ReadinessReport,
    type ReadinessStatus,
  } from "../../repos/readiness";
  import IdentityPrompt from "../IdentityPrompt.svelte";

  let {
    repoPath = null,
    compact = false,
    onReport,
  }: {
    repoPath?: string | null;
    compact?: boolean;
    onReport?: (report: ReadinessReport) => void;
  } = $props();

  let report = $state<ReadinessReport | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let identityFormDismissed = $state(false);
  let showIdentityEditor = $state(false);

  let confirmingFix = $state(false);
  let fixing = $state(false);
  let fixError = $state<string | null>(null);
  let lastFixes = $state<string[]>([]);

  let loadGeneration = 0;

  async function refresh() {
    const generation = ++loadGeneration;
    loading = true;
    error = null;
    try {
      const next = await fetchReadiness(repoPath);
      if (generation !== loadGeneration) return;
      report = next;
      onReport?.(next);
    } catch (err) {
      if (generation !== loadGeneration) return;
      error = err instanceof Error ? err.message : "Couldn't run readiness checks.";
    } finally {
      if (generation === loadGeneration) loading = false;
    }
  }

  onMount(() => {
    void refresh();
  });

  function badgeTone(status: ReadinessStatus): "ok" | "warn" | "danger" | undefined {
    if (status === "ok") return "ok";
    if (status === "warning") return "warn";
    if (status === "error") return "danger";
    return undefined;
  }

  function badgeLabel(status: ReadinessStatus): string {
    switch (status) {
      case "ok":
        return "Ready";
      case "warning":
        return "Warning";
      case "error":
        return "Action needed";
      case "unchecked":
        return "Unchecked";
    }
  }

  const gitOverallStatus = $derived.by<ReadinessStatus>(() => {
    if (!report) return "unchecked";
    if (report.git.status === "unchecked") return "unchecked";
    if (report.git.status !== "ok") return "error";
    if (!report.git.clone_ready) return "warning";
    return "ok";
  });

  const needsIdentityForm = $derived(
    report !== null &&
      (showIdentityEditor || (report.identity.status !== "ok" && !identityFormDismissed)),
  );

  const canRemediate = $derived(report !== null && hasRemediableDoctorIssues(report.doctor));
  const installedBinaries = $derived(
    report?.doctor.binaries.filter((bin) => bin.installed).length ?? 0,
  );
  const totalBinaries = $derived(report?.doctor.binaries.length ?? 0);
  const unresolvedStale = $derived(
    report?.doctor.stale_processes.filter((proc) => !proc.killed) ?? [],
  );
  const unresolvedMcp = $derived(
    report?.doctor.mcp_duplicates.filter(
      (entry) => entry.status === "missing_env" || entry.status === "malformed",
    ) ?? [],
  );

  async function applyDoctorFix() {
    if (fixing) return;
    fixing = true;
    fixError = null;
    try {
      const updatedDoctor = await remediateDoctor(true);
      lastFixes = updatedDoctor.fixes_applied;
      confirmingFix = false;
      if (report) {
        report = { ...report, doctor: updatedDoctor };
        onReport?.(report);
      } else {
        await refresh();
      }
    } catch (err) {
      fixError = err instanceof Error ? err.message : "Doctor remediation failed.";
    } finally {
      fixing = false;
    }
  }

  function onIdentitySaved() {
    showIdentityEditor = false;
    identityFormDismissed = false;
    void refresh();
  }
</script>

<div class="space-y-2.5 text-xs" data-testid="readiness-panel">
  <div class="flex items-center justify-between gap-2">
    <div class="flex items-center gap-1.5 font-semibold text-textPrimary">
      <ShieldCheck size={14} class="text-accent shrink-0" />
      <span>Environment &amp; Credentials Readiness</span>
    </div>
    <button
      type="button"
      class="gp-btn inline-flex items-center gap-1"
      data-size="sm"
      disabled={loading}
      onclick={() => void refresh()}
    >
      <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
      {loading ? "Checking…" : "Rescan"}
    </button>
  </div>

  {#if error}
    <div role="alert" class="rounded-xl border border-danger/35 bg-danger/5 px-3 py-2 text-danger space-y-1">
      <p>{error}</p>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => void refresh()}>Try again</button>
    </div>
  {:else if !report}
    <p class="text-textMuted">Running parallel environment, Git, and credential checks…</p>
  {:else}
    <!-- 1. Git capabilities -->
    <div class="rounded-xl border border-edge bg-background/50 px-3 py-2 space-y-1.5" data-testid="readiness-git">
      <div class="flex items-center justify-between gap-2">
        <span class="font-medium text-textPrimary">Git</span>
        <span class="gp-chip text-micro" data-tone={badgeTone(gitOverallStatus)}>
          {badgeLabel(gitOverallStatus)}
        </span>
      </div>
      {#if report.git.version}
        <p class="font-mono text-micro text-textMuted">{report.git.version}</p>
      {/if}
      {#if report.git.message}
        <p class="text-warn leading-snug">{report.git.message}</p>
      {/if}
      {#if report.git.status === "ok" && !report.git.clone_ready && report.git.clone_warning}
        <p class="text-warn leading-snug" data-testid="readiness-clone-warning">
          {report.git.clone_warning}
        </p>
      {:else if report.git.status === "ok" && !report.git.submodule_ready && report.git.submodule_warning && !compact}
        <p class="text-textMuted leading-snug">
          {report.git.submodule_warning}
        </p>
      {:else if report.git.status === "ok"}
        <p class="text-textMuted leading-snug">
          Core Git, safe clone (2.45.1+), and submodule checks passed.
        </p>
      {/if}
    </div>

    <!-- 2. Git identity -->
    <div class="rounded-xl border border-edge bg-background/50 px-3 py-2 space-y-1.5" data-testid="readiness-identity">
      <div class="flex items-center justify-between gap-2">
        <span class="font-medium text-textPrimary">
          Git Identity ({report.identity.scope === "repo" ? "repository" : "global"})
        </span>
        <div class="flex items-center gap-1.5">
          <span class="gp-chip text-micro" data-tone={badgeTone(report.identity.status)}>
            {badgeLabel(report.identity.status)}
          </span>
          {#if report.identity.status === "ok" && !showIdentityEditor && !compact}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              onclick={() => (showIdentityEditor = true)}
            >
              Edit
            </button>
          {/if}
        </div>
      </div>

      {#if report.identity.status === "ok" && !showIdentityEditor}
        <p class="font-mono text-micro text-textMuted">
          {report.identity.name} &lt;{report.identity.email}&gt;
        </p>
      {:else if report.identity.message && !needsIdentityForm}
        <p class="text-warn leading-snug">{report.identity.message}</p>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => {
            identityFormDismissed = false;
            showIdentityEditor = true;
          }}
        >
          Configure identity
        </button>
      {/if}

      {#if needsIdentityForm}
        <IdentityPrompt
          onSaved={onIdentitySaved}
          onDismiss={() => {
            showIdentityEditor = false;
            identityFormDismissed = true;
          }}
          submitLabel="Save identity"
          description="Git requires user.name and user.email before your first commit."
          allowRepoScope={Boolean(repoPath)}
        />
      {/if}
    </div>

    <!-- 3. Optional credentials (GitHub CLI, SSH, Claude) -->
    <div class="rounded-xl border border-edge bg-background/50 px-3 py-2 space-y-2" data-testid="readiness-credentials">
      <div class="flex items-center justify-between gap-2">
        <span class="font-medium text-textPrimary">Credentials (optional for offline Git)</span>
      </div>

      <div class="space-y-1.5">
        <div class="flex items-start justify-between gap-2">
          <div class="min-w-0">
            <div class="font-medium text-textPrimary">GitHub CLI (gh)</div>
            <p class="text-textMuted leading-snug">{report.github_cli.detail}</p>
            {#if report.github_cli.remediation && !compact}
              <p class="text-micro text-textMuted mt-0.5">{report.github_cli.remediation}</p>
            {/if}
          </div>
          <span class="gp-chip text-micro shrink-0" data-tone={badgeTone(report.github_cli.status)}>
            {badgeLabel(report.github_cli.status)}
          </span>
        </div>

        <div class="flex items-start justify-between gap-2 pt-1.5">
          <div class="min-w-0">
            <div class="font-medium text-textPrimary">SSH</div>
            <p class="text-textMuted leading-snug">{report.ssh.detail}</p>
            {#if report.ssh.remediation && !compact}
              <p class="text-micro text-textMuted mt-0.5">{report.ssh.remediation}</p>
            {/if}
          </div>
          <span class="gp-chip text-micro shrink-0" data-tone={badgeTone(report.ssh.status)}>
            {badgeLabel(report.ssh.status)}
          </span>
        </div>

        <div class="flex items-start justify-between gap-2 pt-1.5">
          <div class="min-w-0">
            <div class="font-medium text-textPrimary">Claude Credentials</div>
            <p class="text-textMuted leading-snug">{report.claude.detail}</p>
            {#if report.claude.remediation && !compact}
              <p class="text-micro text-textMuted mt-0.5">{report.claude.remediation}</p>
            {/if}
          </div>
          <span class="gp-chip text-micro shrink-0" data-tone={badgeTone(report.claude.status)}>
            {badgeLabel(report.claude.status)}
          </span>
        </div>
      </div>
    </div>

    <!-- 4. Local environment doctor -->
    <div class="rounded-xl border border-edge bg-background/50 px-3 py-2 space-y-1.5" data-testid="readiness-doctor">
      <div class="flex items-center justify-between gap-2">
        <span class="font-medium text-textPrimary">Local Environment (Doctor)</span>
        <span class="gp-chip text-micro" data-tone={report.doctor.ok ? "ok" : "warn"}>
          {report.doctor.ok ? "Healthy" : "Warnings"}
        </span>
      </div>

      <div class="grid grid-cols-2 gap-x-3 gap-y-1 text-micro text-textMuted">
        <div>Companion binaries: <span class="text-textPrimary font-medium">{installedBinaries}/{totalBinaries}</span></div>
        <div>OS sandbox: <span class="text-textPrimary font-medium">{report.doctor.sandbox.available ? report.doctor.sandbox.backend : "Unavailable"}</span></div>
        <div>Stale MCP processes: <span class="text-textPrimary font-medium">{unresolvedStale.length}</span></div>
        <div>MCP config issues: <span class="text-textPrimary font-medium">{unresolvedMcp.length}</span></div>
      </div>

      {#if !compact && report.doctor.warnings.length > 0}
        <ul class="list-disc pl-4 space-y-0.5 text-micro text-warn">
          {#each report.doctor.warnings as warning (warning)}
            <li>{warning}</li>
          {/each}
        </ul>
      {/if}

      {#if lastFixes.length > 0}
        <div role="status" class="rounded-lg border border-ok/35 bg-ok/5 px-2.5 py-1.5 text-micro text-textPrimary space-y-0.5">
          <div class="font-medium">Applied fixes:</div>
          {#each lastFixes as fixLine (fixLine)}
            <div class="font-mono">{fixLine}</div>
          {/each}
        </div>
      {/if}

      {#if fixError}
        <p role="alert" class="text-micro text-danger">{fixError}</p>
      {/if}

      {#if canRemediate}
        {#if confirmingFix}
          <div class="rounded-lg border border-warn/35 bg-warn/5 p-2 space-y-1.5" data-testid="doctor-fix-confirm">
            <p class="text-micro text-textPrimary leading-snug">
              Confirm safe doctor remediation:
              {#if unresolvedStale.length > 0}
                send SIGTERM to {unresolvedStale.length} stale MCP {unresolvedStale.length === 1 ? "process" : "processes"}
              {/if}
              {#if unresolvedStale.length > 0 && unresolvedMcp.length > 0} and {/if}
              {#if unresolvedMcp.length > 0}
                set <code class="font-mono">WAYLODE_MCP_NO_DEVMAP=1</code> in {unresolvedMcp.length} MCP config {unresolvedMcp.length === 1 ? "file" : "files"}
              {/if}?
            </p>
            <div class="flex items-center gap-2">
              <button
                type="button"
                class="gp-btn gp-btn-primary"
                data-size="sm"
                disabled={fixing}
                onclick={() => void applyDoctorFix()}
              >
                {fixing ? "Applying…" : "Confirm & apply fixes"}
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={fixing}
                onclick={() => (confirmingFix = false)}
              >
                Cancel
              </button>
            </div>
          </div>
        {:else}
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            onclick={() => (confirmingFix = true)}
          >
            <Wrench size={12} />
            Fix stale processes &amp; MCP configs…
          </button>
        {/if}
      {/if}
    </div>
  {/if}
</div>
