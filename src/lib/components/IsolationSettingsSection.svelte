<script lang="ts">
  import { onMount } from "svelte";
  import { AlertTriangle, Check, KeyRound, RefreshCw, Shield, ShieldAlert, ShieldCheck } from "@lucide/svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import {
    applySecurityPreset,
    auditDevcontainer,
    detectSecurityPreset,
    importOrgFloorBundle,
    isolationStore,
    loadEgressAuditLog,
    loadIsolationState,
    probeIsolationBackends,
    reconcileContainerLanes,
    saveIsolationPolicy,
    setContainerRuntime,
  } from "../stores/isolationStore";
  import type {
    ContainerRuntimeKind,
    EgressMode,
    IsolationPosture,
    SecurityPreset,
  } from "../isolation/types";

  let {
    active = true,
    repoPath = null,
  }: {
    active?: boolean;
    repoPath?: string | null;
  } = $props();

  let loaded = false;
  let lastAuditedRepo: string | null = null;
  let showAuditLog = $state(false);
  let showOrgImport = $state(false);
  let orgBundlePath = $state("");
  let orgPubkeyPath = $state("");
  let orgKeyId = $state("");
  let orgImportSuccess = $state<string | null>(null);

  const view = $derived($isolationStore);
  const activePreset = $derived(detectSecurityPreset(view.policy));

  const POSTURE_OPTIONS: readonly {
    value: IsolationPosture;
    label: string;
    title: string;
  }[] = [
    {
      value: "native",
      label: "Native",
      title: "Host execution with Waylode trust, command, and hook gates only",
    },
    {
      value: "contained",
      label: "Contained",
      title: "Provider-first sandbox (Claude/Codex/Agy) or Waylode Seatbelt/bwrap for Grok and shells",
    },
    {
      value: "container",
      label: "Container",
      title: "Ephemeral OCI container or Apple microVM with Option A git boundary and egress proxy",
    },
  ];

  const EGRESS_OPTIONS: readonly {
    value: EgressMode;
    label: string;
    title: string;
  }[] = [
    { value: "open", label: "Open", title: "Allow outbound network connections" },
    { value: "allowlist", label: "Allowlist", title: "Only allow listed domains through the egress proxy" },
    { value: "deny_all", label: "Offline", title: "Disable outbound network access (--network=none)" },
  ];

  const RUNTIME_LABELS: Record<ContainerRuntimeKind, string> = {
    auto: "Auto (strongest available)",
    apple_container: "Apple Container (microVM)",
    orbstack: "OrbStack",
    docker: "Docker",
    podman: "Podman",
    colima: "Colima",
    rancher: "Rancher Desktop",
    kiri: "Kiri",
    remote_ssh: "Remote SSH Container",
  };

  onMount(() => {
    if (active && !loaded) {
      loaded = true;
      lastAuditedRepo = repoPath;
      void loadIsolationState(repoPath);
    }
  });

  $effect(() => {
    if (active && !loaded) {
      loaded = true;
      lastAuditedRepo = repoPath;
      void loadIsolationState(repoPath);
    } else if (active && loaded && repoPath && repoPath !== lastAuditedRepo) {
      lastAuditedRepo = repoPath;
      void auditDevcontainer(repoPath);
    }
  });

  function runtimeStatusText(kind: ContainerRuntimeKind): string {
    if (kind === "auto") {
      const first = view.backends.find((b) => b.available);
      return first ? `Using ${RUNTIME_LABELS[first.kind]}` : "No local runtime ready";
    }
    const probe = view.backends.find((b) => b.kind === kind);
    if (!probe) return "Not probed";
    return probe.available ? `Ready${probe.version ? ` (${probe.version})` : ""}` : probe.detail;
  }

  // A change that weakens isolation is confirmed by a dialog the OS draws from
  // Rust (`cmd_isolation_set_policy`), not by anything on this page: page
  // script can reach the command directly, so a confirmation drawn here would
  // be one it could answer.
  async function selectPosture(next: IsolationPosture) {
    await saveIsolationPolicy({ ...view.savedPolicy, posture: next });
  }

  async function selectEgressMode(next: EgressMode) {
    await saveIsolationPolicy({
      ...view.savedPolicy,
      egress: { ...view.savedPolicy.egress, mode: next },
    });
  }

  async function updateDomains(raw: string) {
    const allowed_domains = raw
      .split(",")
      .map((s) => s.trim())
      .filter((s) => s.length > 0);
    await saveIsolationPolicy({
      ...view.savedPolicy,
      egress: { ...view.savedPolicy.egress, allowed_domains },
    });
  }

  async function toggleEgressLog() {
    showAuditLog = !showAuditLog;
    if (showAuditLog) {
      await loadEgressAuditLog(25);
    }
  }

  async function selectPreset(preset: SecurityPreset) {
    orgImportSuccess = null;
    await applySecurityPreset(preset);
  }

  async function submitOrgBundle() {
    const bundlePath = orgBundlePath.trim();
    const pubkeyPath = orgPubkeyPath.trim();
    if (!bundlePath || !pubkeyPath) return;
    orgImportSuccess = null;
    const res = await importOrgFloorBundle(bundlePath, pubkeyPath, orgKeyId.trim() || null);
    if (res) {
      orgImportSuccess = res.org_id
        ? `Verified and applied Enterprise floor bundle (${res.org_id}).`
        : "Verified and applied Enterprise floor bundle.";
      orgBundlePath = "";
      orgPubkeyPath = "";
      orgKeyId = "";
      showOrgImport = false;
    }
  }
</script>

<div class="flex flex-col gap-3">
  <div class="flex items-start justify-between gap-2">
    <div>
      <h3 class="gp-label mb-1">Security presets &amp; runtime isolation</h3>
      <p class="text-textMuted text-micro leading-snug">
        Pick a curated security preset or fine-tune runtime isolation below. Provider sandboxes are never double-wrapped.
      </p>
    </div>
    {#if view.floor && view.trustLevel === "enterprise_enforced"}
      <span
        class="inline-flex items-center gap-1 rounded px-2 py-0.5 text-meta font-medium bg-accent/15 text-accent border border-accent/35 shrink-0"
        data-testid="enterprise-floor-badge"
        title="Enforced by root-owned managed Enterprise isolation bundle"
      >
        <ShieldCheck size={12} />
        Enterprise Enforced: {view.floor.min_posture}
        {#if view.orgId}
          ({view.orgId})
        {/if}
      </span>
    {:else if view.floor && view.trustLevel === "local_advisory"}
      <span
        class="inline-flex items-center gap-1 rounded px-2 py-0.5 text-meta font-medium bg-warn/15 text-warn border border-warn/35 shrink-0"
        data-testid="local-floor-badge"
        title="Loaded from user-writable config directory (not admin-enforced)"
      >
        <ShieldAlert size={12} />
        Local floor (advisory): {view.floor.min_posture}
      </span>
    {/if}
  </div>

  <!-- Curated Security Presets -->
  <div class="grid grid-cols-1 sm:grid-cols-3 gap-2" role="group" aria-label="Security presets" data-testid="security-preset-cards">
    {#each view.presets as preset (preset.id)}
      {@const selected = activePreset === preset.id}
      <button
        type="button"
        disabled={view.saving}
        onclick={() => void selectPreset(preset.id)}
        data-testid={`security-preset-${preset.id}`}
        aria-pressed={selected}
        class="text-left rounded-xl border p-2.5 transition-colors flex flex-col gap-1 {selected
          ? 'border-accent bg-accent/10'
          : 'border-edge bg-surfaceHover/35 hover:border-edge/90'}"
      >
        <div class="flex items-center justify-between gap-1.5">
          <span class="text-xs font-semibold text-textPrimary">{preset.name}</span>
          {#if selected}
            <span class="inline-flex items-center gap-0.5 text-meta font-medium text-accent">
              <Check size={11} />
              Active
            </span>
          {/if}
        </div>
        <span class="text-meta text-textMuted leading-snug">{preset.tagline}</span>
      </button>
    {/each}
  </div>

  {#if view.error}
    <div class="flex items-center gap-1.5 text-micro text-danger">
      <AlertTriangle size={12} class="shrink-0" />
      <span>{view.error}</span>
    </div>
  {/if}

  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="flex flex-col">
      <span class="text-xs text-textMain">Default isolation level</span>
      {#if view.savedPolicy.posture !== view.policy.posture}
        <span class="text-meta text-textMuted">
          Saved preference: {view.savedPolicy.posture} (effective: {view.policy.posture})
        </span>
      {/if}
    </div>
    <SettingSegment
      ariaLabel="Runtime isolation level"
      options={POSTURE_OPTIONS}
      value={view.policy.posture}
      disabled={view.saving}
      onselect={(next) => void selectPosture(next)}
    />
  </div>

  {#if view.violations.length > 0}
    <div class="rounded border border-warn/35 bg-warn/10 px-2.5 py-2 text-micro text-textMain flex flex-col gap-1">
      <div class="flex items-center gap-1.5 font-medium text-warn">
        <ShieldAlert size={12} />
        <span>
          {view.trustLevel === "enterprise_enforced"
            ? "Clamped by Enterprise isolation floor"
            : "Clamped by local advisory floor"}
        </span>
      </div>
      {#each view.violations as v (`${v.field}:${v.rule}`)}
        <div class="text-textMuted">
          <span class="font-mono text-textMain">{v.field}</span> [{v.rule}]: {v.message}
        </div>
      {/each}
    </div>
  {/if}

  {#if view.policy.posture !== "native"}
    <div class="flex flex-col gap-2 pt-2">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span class="text-xs text-textMain">Outbound network</span>
        <SettingSegment
          ariaLabel="Outbound network egress mode"
          size="sm"
          options={EGRESS_OPTIONS}
          value={view.policy.egress.mode}
          disabled={view.saving}
          onselect={(next) => void selectEgressMode(next)}
        />
      </div>

      {#if view.policy.egress.mode === "allowlist"}
        <label class="flex flex-col gap-1">
          <span class="text-micro text-textMuted">Allowed egress domains (comma-separated)</span>
          <input
            type="text"
            class="gp-field text-xs"
            value={view.policy.egress.allowed_domains.join(", ")}
            placeholder="api.anthropic.com, api.openai.com, github.com"
            onchange={(e) => void updateDomains((e.currentTarget as HTMLInputElement).value)}
          />
        </label>
      {/if}
    </div>
  {/if}

  {#if view.policy.posture === "container"}
    <div class="flex flex-col gap-2 pt-2">
      <div class="flex items-center justify-between gap-2">
        <label class="flex items-center gap-2 text-xs text-textMain" for="isolation-runtime-select">
          <span>Container engine</span>
        </label>
        <div class="flex items-center gap-1.5">
          <select
            id="isolation-runtime-select"
            class="gp-select text-xs"
            value={view.policy.runtime}
            disabled={view.saving}
            onchange={(e) =>
              void setContainerRuntime((e.currentTarget as HTMLSelectElement).value as ContainerRuntimeKind)}
          >
            {#each Object.entries(RUNTIME_LABELS) as [kind, label] (kind)}
              <option value={kind}>{label}</option>
            {/each}
          </select>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={view.probing}
            onclick={() => void probeIsolationBackends()}
            title="Re-probe local container runtimes"
          >
            <RefreshCw size={12} class={view.probing ? "animate-spin" : ""} />
            Probe
          </button>
        </div>
      </div>

      <div class="text-micro text-textMuted flex flex-wrap items-center justify-between gap-2">
        <span>Engine status: {runtimeStatusText(view.policy.runtime)}</span>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => void reconcileContainerLanes(true)}
        >
          <Shield size={12} />
          Reap orphan containers
        </button>
      </div>

      {#if view.lastReconcileSummary}
        <p class="text-micro text-textMuted">{view.lastReconcileSummary}</p>
      {/if}
    </div>
  {/if}

  {#if repoPath}
    <div class="flex flex-col gap-1.5 pt-2">
      <div class="flex items-center justify-between gap-2">
        <span class="text-micro text-textMuted">
          Devcontainer audit:
          {#if view.auditing}
            checking…
          {:else if !view.devcontainerAudit}
            not checked
          {:else if !view.devcontainerAudit.found}
            none in repository (plain shells use ubuntu:24.04; provider CLIs require a devcontainer image)
          {:else if view.devcontainerAudit.admitted}
            <span class="text-success">admitted</span> ({view.devcontainerAudit.safe_image ?? "custom build"})
          {:else}
            <span class="text-danger">blocked</span> ({view.devcontainerAudit.findings.length} finding{view.devcontainerAudit.findings.length === 1 ? "" : "s"})
          {/if}
        </span>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={view.auditing}
            onclick={() => repoPath && void auditDevcontainer(repoPath)}
          >
            Audit
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={() => void toggleEgressLog()}
          >
            {showAuditLog ? "Hide egress log" : "Egress log"}
          </button>
        </div>
      </div>

      {#if view.devcontainerAudit?.found && view.devcontainerAudit.findings.length > 0}
        <ul class="text-micro text-textMuted flex flex-col gap-0.5 pl-3 list-disc">
          {#each view.devcontainerAudit.findings as f (`${f.field}:${f.value}`)}
            <li>
              <span class={f.severity === "block" ? "text-danger font-medium" : "text-warn"}>
                [{f.severity}]
              </span>
              <span class="font-mono">{f.field}</span>: {f.reason}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  {/if}

  {#if showAuditLog}
    <div class="rounded border border-borderSubtle bg-bgElevated p-2 text-micro flex flex-col gap-1 max-h-40 overflow-y-auto">
      {#if view.egressLog.length === 0}
        <span class="text-textMuted">No egress proxy decisions recorded in this session.</span>
      {:else}
        {#each view.egressLog as entry, idx (`${entry.timestamp_secs}-${idx}`)}
          <div class="flex items-center justify-between gap-2 font-mono text-meta">
            <span class="truncate">{entry.method} {entry.target_host}</span>
            <span class={entry.decision === "allowed" ? "text-success" : "text-danger"}>
              {entry.decision}
            </span>
          </div>
        {/each}
      {/if}
    </div>
  {/if}

  <!-- Optional Org Signer Bundle Import -->
  <div class="mt-1 rounded-xl bg-surfaceHover/25 p-3 flex flex-col gap-2">
    <div class="flex items-center justify-between gap-2">
      <div class="flex items-center gap-1.5 text-micro text-textMuted">
        <KeyRound size={12} class="shrink-0" />
        <span>Organization enterprise floor bundle (optional, verified offline via Ed25519)</span>
      </div>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="toggle-org-floor-import"
        onclick={() => {
          showOrgImport = !showOrgImport;
          orgImportSuccess = null;
        }}
      >
        {showOrgImport ? "Hide import" : "Import org signer bundle…"}
      </button>
    </div>

    {#if orgImportSuccess}
      <p class="text-micro text-success" role="status" data-testid="org-floor-import-success">
        {orgImportSuccess}
      </p>
    {/if}

    {#if showOrgImport}
      <div class="flex flex-col gap-2" data-testid="org-floor-import-panel">
        <input
          type="text"
          class="gp-field font-mono text-meta"
          placeholder="Path to signed enterprise-floor.json…"
          bind:value={orgBundlePath}
          aria-label="Signed enterprise floor bundle path"
        />
        <input
          type="text"
          class="gp-field font-mono text-meta"
          placeholder="Path to Ed25519 verifying key (.pub)…"
          bind:value={orgPubkeyPath}
          aria-label="Organization verifying key path"
        />
        <input
          type="text"
          class="gp-field font-mono text-meta"
          placeholder="Optional pinned key ID…"
          bind:value={orgKeyId}
          aria-label="Optional pinned key ID"
        />
        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={() => {
              showOrgImport = false;
              orgBundlePath = "";
              orgPubkeyPath = "";
              orgKeyId = "";
            }}
          >
            Cancel
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={view.saving || !orgBundlePath.trim() || !orgPubkeyPath.trim()}
            onclick={() => void submitOrgBundle()}
            data-testid="submit-org-floor-import"
          >
            Verify &amp; import bundle
          </button>
        </div>
      </div>
    {/if}
  </div>
</div>
