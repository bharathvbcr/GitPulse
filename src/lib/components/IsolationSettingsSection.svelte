<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onMount } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Shield from "@lucide/svelte/icons/shield";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import ContainedEnvSettings from "./ContainedEnvSettings.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import SigningSettings from "./SigningSettings.svelte";
  import { postureLabel } from "../enterprise/types";
  import { formatDate } from "../format";
  import {
    auditDevcontainer,
    isolationStore,
    loadEgressAuditLog,
    loadIsolationState,
    loadSigningAuditLog,
    probeIsolationBackends,
    reconcileContainerLanes,
    saveIsolationPolicy,
    setContainerRuntime,
  } from "../stores/isolationStore";
  import type {
    ContainerRuntimeKind,
    EgressDecision,
    EgressMode,
    IsolationPosture,
    SigningDecision,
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
  let showSigningLog = $state(false);

  const view = $derived($isolationStore);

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

  /** Weakest first, the order `IsolationPosture` has in Rust. */
  const POSTURE_ORDER: readonly IsolationPosture[] = ["native", "contained", "container"];

  // Only a floor an administrator owns takes a level away. A local one is the
  // reader's own file: it still clamps, and the notice below says so.
  const enforcedMinimum = $derived(
    view.floor && view.trustLevel === "enterprise_enforced" ? view.floor.min_posture : null,
  );
  const postureOptions = $derived(
    POSTURE_OPTIONS.map((option) => ({
      ...option,
      disabled:
        enforcedMinimum !== null &&
        POSTURE_ORDER.indexOf(option.value) < POSTURE_ORDER.indexOf(enforcedMinimum),
    })),
  );
  const blockedPostures = $derived(
    postureOptions.filter((option) => option.disabled).map((option) => option.label),
  );
  // Until the first answer the store holds a default, which is not the setting.
  const policyKnown = $derived(view.loadError === null && (view.loaded || !view.loading));

  const EGRESS_DECISIONS: Record<EgressDecision, string> = {
    allowed: "Allowed",
    blocked_allowlist: "Blocked: not on the allowlist",
    blocked_raw_ip: "Blocked: raw IP address",
    blocked_metadata_ssrf: "Blocked: cloud metadata address",
    blocked_deny_all: "Blocked: network is off",
    blocked_invalid_target: "Blocked: invalid address",
    blocked_unauthorized: "Blocked: not authorized",
  };

  const SIGNING_DECISIONS: Record<SigningDecision, string> = {
    signed: "Signed",
    rejected_unauthorized: "Refused: not authorized",
    rejected_invalid_payload: "Refused: not a valid commit or tag",
    rejected_repo_mismatch: "Refused: a different repository",
    rejected_unsupported_format: "Refused: unsupported format",
    rejected_host_signing_failed: "Failed: the signing program did not sign",
  };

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

  // Opened only once it was read, so an unread log never shows as an empty one.
  async function toggleEgressLog() {
    if (!showAuditLog) await loadEgressAuditLog(25);
    showAuditLog = !showAuditLog;
  }

  async function toggleSigningLog() {
    if (!showSigningLog) await loadSigningAuditLog(25);
    showSigningLog = !showSigningLog;
  }
</script>

<div class="flex flex-col gap-3">
  <div class="flex items-start justify-between gap-2">
    <div>
      <h3 class="gp-label mb-1">Runtime isolation level</h3>
      <p class="text-textMuted text-micro leading-snug">
        Controls how new agent and terminal sessions are sandboxed on this host. Provider sandboxes are never double-wrapped.
      </p>
    </div>
    {#if view.floor && view.trustLevel === "enterprise_enforced"}
      <span
        class="inline-flex items-center gap-1 rounded px-2 py-0.5 text-meta font-medium bg-accent/15 text-accent border border-accent/35 shrink-0"
        data-testid="enterprise-floor-badge"
        title="Enforced by root-owned managed Enterprise isolation bundle"
      >
        <ShieldCheck size={12} />
        Enterprise Enforced: {postureLabel(view.floor.min_posture)}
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
        Local floor (advisory): {postureLabel(view.floor.min_posture)}
      </span>
    {/if}
  </div>

  {#if view.error && view.error !== view.egressLogError}
    <div role="alert" class="flex items-center gap-1.5 text-micro text-danger">
      <AlertTriangle size={12} class="shrink-0" />
      <span>{view.error}</span>
    </div>
  {/if}

  {#if view.loadError !== null}
    <div role="alert" class="rounded border border-danger/35 bg-danger/10 px-2.5 py-2 text-micro flex flex-wrap items-start justify-between gap-2" data-testid="isolation-load-error">
      <div class="min-w-0 flex-1 flex flex-col gap-1">
        <span class="font-medium text-textPrimary">Couldn't read isolation settings</span>
        <span class="text-textPrimary break-words">{view.loadError}</span>
        <span class="text-textMuted">
          The level in force is unknown, so it is not shown and cannot be changed here. New sessions may be refused until this is fixed.
        </span>
      </div>
      <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={view.loading} onclick={() => void loadIsolationState(repoPath)}>
        {view.loading ? "Reading…" : "Try again"}
      </button>
    </div>
  {:else if !policyKnown}
    <p class="text-micro text-textMuted">Reading isolation settings…</p>
  {/if}

  {#if policyKnown}
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-col">
        <span class="text-xs text-textPrimary">Default isolation level</span>
        {#if view.savedPolicy.posture !== view.policy.posture}
          <span class="text-meta text-textMuted">
            Saved preference: {postureLabel(view.savedPolicy.posture)} (effective: {postureLabel(view.policy.posture)})
          </span>
        {/if}
      </div>
      <SettingSegment
        ariaLabel="Runtime isolation level"
        options={postureOptions}
        value={view.policy.posture}
        disabled={view.saving}
        onselect={(next) => void selectPosture(next)}
      />
    </div>

    {#if enforcedMinimum !== null && blockedPostures.length > 0}
      <p class="text-micro text-textMuted" data-testid="isolation-floor-reason">
        {blockedPostures.join(" and ")} {blockedPostures.length === 1 ? "is" : "are"} unavailable: {view.orgId ?? "your organization"} requires at least {postureLabel(enforcedMinimum)}.
      </p>
    {/if}

    {#if view.violations.length > 0}
      <div class="rounded border border-warn/35 bg-warn/10 px-2.5 py-2 text-micro text-textPrimary flex flex-col gap-1">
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
            <span class="font-mono text-textPrimary">{v.field}</span> [{v.rule}]: {v.message}
          </div>
        {/each}
      </div>
    {/if}

    {#if view.policy.posture !== "native"}
      <div class="flex flex-col gap-2 pt-2">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="text-xs text-textPrimary">Outbound network</span>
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

    {#if view.policy.posture === "contained"}
      <ContainedEnvSettings {active} {repoPath} />
    {/if}

    {#if view.policy.posture === "container"}
      <div class="flex flex-col gap-2 pt-2">
        <div class="flex items-center justify-between gap-2">
          <label class="flex items-center gap-2 text-xs text-textPrimary" for="isolation-runtime-select">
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

    <SigningSettings />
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
            <span class="text-ok">admitted</span> ({view.devcontainerAudit.safe_image ?? "custom build"})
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

  <div class="flex flex-col gap-1.5 pt-2">
    <div class="flex flex-wrap items-center gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        aria-expanded={showAuditLog}
        onclick={() => void toggleEgressLog()}
      >
        {showAuditLog ? "Hide egress log" : "Egress log"}
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        aria-expanded={showSigningLog}
        onclick={() => void toggleSigningLog()}
      >
        {showSigningLog ? "Hide signing log" : "Signing log"}
      </button>
    </div>

    {#if showAuditLog}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex (Justified: a scroller holding only text needs a tab stop to be scrolled by keyboard) -->
      <div class="rounded border border-edgeSoft bg-surface p-2 text-micro max-h-40 overflow-y-auto" role="region" aria-label="Egress log" tabindex="0">
        {#if view.egressLogError !== null}
          <p role="alert" class="text-danger break-words">Couldn't read the egress log. {view.egressLogError}</p>
        {:else if view.egressLog.length === 0}
          <p class="text-textMuted">No egress proxy decisions recorded since the terminal host started.</p>
        {:else}
          <ul class="flex flex-col gap-2">
            {#each view.egressLog as entry, idx (`${entry.timestamp_secs}-${idx}`)}
              <li class="flex flex-col gap-0.5">
                <div class="flex flex-wrap items-baseline justify-between gap-x-3">
                  <span class="font-mono text-textPrimary break-all">{entry.method} {entry.target_host}</span>
                  <span class={entry.decision === "allowed" ? "text-ok" : "text-danger"}>
                    {EGRESS_DECISIONS[entry.decision] ?? entry.decision}
                  </span>
                </div>
                <div class="text-textMuted break-words">
                  {formatDate(entry.timestamp_secs)}{entry.credential_injected ? " · Credential added" : ""}{entry.detail ? ` · ${entry.detail}` : ""}
                </div>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {/if}

    {#if showSigningLog}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex (Justified: a scroller holding only text needs a tab stop to be scrolled by keyboard) -->
      <div class="rounded border border-edgeSoft bg-surface p-2 text-micro max-h-40 overflow-y-auto" role="region" aria-label="Signing log" tabindex="0">
        {#if view.signingLogError !== null}
          <p role="alert" class="text-danger break-words">Couldn't read the signing log. {view.signingLogError}</p>
        {:else if view.signingLog.length === 0}
          <p class="text-textMuted">No signing requests recorded since the terminal host started.</p>
        {:else}
          <ul class="flex flex-col gap-2">
            {#each view.signingLog as entry, idx (`${entry.timestamp_secs}-${idx}`)}
              <li class="flex flex-col gap-0.5">
                <div class="flex flex-wrap items-baseline justify-between gap-x-3">
                  <span class="text-textPrimary break-all">{entry.object_kind} ({entry.format}) in <span class="font-mono">{entry.repo_root}</span></span>
                  <span class={entry.decision === "signed" ? "text-ok" : "text-danger"}>
                    {SIGNING_DECISIONS[entry.decision] ?? entry.decision}
                  </span>
                </div>
                <div class="text-textMuted break-words">
                  {formatDate(entry.timestamp_secs)} · Session {entry.lane_id}{entry.detail ? ` · ${entry.detail}` : ""}
                </div>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {/if}
  </div>
</div>
