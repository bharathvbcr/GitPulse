<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import Lock from "@lucide/svelte/icons/lock";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import { untrack } from "svelte";
  import { postureLabel } from "../enterprise/types";
  import {
    enterprisePolicyStore,
    loadEnterprisePolicy,
    openEnterpriseConsole,
  } from "../stores/enterprisePolicyStore";
  import { formatError } from "../ui/formatError";

  let { active = false }: { active?: boolean } = $props();

  const view = $derived($enterprisePolicyStore);
  const status = $derived(view.status);
  const floor = $derived(status?.floor ?? null);

  let opening = $state(false);
  let openError = $state<string | null>(null);

  async function openConsole() {
    opening = true;
    openError = null;
    try {
      await openEnterpriseConsole();
    } catch (error) {
      openError = formatError(error);
    } finally {
      opening = false;
    }
  }

  // Read again on every visit: an administrator changes the file, not this app.
  $effect(() => {
    if (active) untrack(() => void loadEnterprisePolicy());
  });
</script>

<div class="flex flex-col gap-3" data-testid="enterprise-policy">
  <div class="flex items-start justify-between gap-3">
    <div class="min-w-0 flex flex-wrap items-center gap-2">
      <h3 class="gp-label">Organization policy</h3>
      {#if status?.state === "managed"}
        <span class="gp-pill" data-testid="enterprise-policy-state"><Lock size={10} aria-hidden="true" />Managed</span>
      {:else if status?.state === "rejected"}
        <span class="gp-pill border-danger/35 bg-danger/15 text-danger" data-testid="enterprise-policy-state">
          <AlertTriangle size={10} aria-hidden="true" />Rejected
        </span>
      {/if}
    </div>
    <button
      type="button"
      class="gp-btn inline-flex items-center gap-1.5 shrink-0"
      data-size="sm"
      aria-label="Refresh organization policy"
      disabled={view.loading}
      onclick={() => void loadEnterprisePolicy()}
    >
      <RefreshCw size={11} class={view.loading ? "animate-spin" : ""} />
      {view.loading ? "Reading…" : "Refresh"}
    </button>
  </div>

  {#if view.error}
    <p class="text-micro text-danger break-words" role="alert">
      Couldn't read the organization policy, so what it restricts is unknown. {view.error}
    </p>
  {:else if !status}
    <p class="text-micro text-textMuted">Organization policy has not been read yet.</p>
  {:else}
    {#if status.state === "unmanaged"}
      <p class="text-micro text-textMuted break-words" data-testid="enterprise-policy-unmanaged">
        {#if status.searched_paths.length > 0}
          No policy file is installed. Waylode would read one from <span class="font-mono">{status.searched_paths.join(" or ")}</span>.
        {:else}
          No policy file is installed.
        {/if}
      </p>
    {:else if status.state === "unsupported"}
      <p class="text-micro text-textMuted" data-testid="enterprise-policy-unsupported">
        Waylode does not read organization policy files on this operating system, so none is enforced here.
      </p>
    {:else if status.state === "rejected"}
      <div class="rounded-xl border border-danger/35 bg-danger/10 px-3 py-2.5 text-micro flex flex-col gap-1" role="alert">
        <span class="text-meta font-medium text-textPrimary">Couldn't verify the policy file</span>
        {#if status.reason}
          <span class="text-textPrimary break-words">{status.reason}</span>
        {/if}
        <span class="text-textMuted">
          Until an administrator fixes it, updates are blocked and the settings a policy can lock cannot be changed.
        </span>
      </div>
    {/if}

    {#if status.state === "managed" || status.state === "rejected"}
      <dl class="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-1.5 text-micro">
        <dt class="text-textMuted">Policy file</dt>
        <dd class="font-mono text-textPrimary break-all">{status.path ?? "Unknown"}</dd>
        <dt class="text-textMuted">Updates</dt>
        <dd class="text-textPrimary">
          {#if status.state === "rejected"}
            Blocked while the policy is rejected
          {:else if status.updates_disabled}
            Turned off
          {:else}
            Allowed
          {/if}
        </dd>
        {#if status.state === "managed"}
          <dt class="text-textMuted">Release channel</dt>
          <dd class="text-textPrimary">
            {#if status.pinned_channel}
              Fixed to <span class="font-mono">{status.pinned_channel}</span>
            {:else}
              Not fixed
            {/if}
          </dd>
        {/if}
        {#if status.custom_update_base_url}
          <dt class="text-textMuted">Update server</dt>
          <dd class="font-mono text-textPrimary break-all">{status.custom_update_base_url}</dd>
        {/if}
      </dl>
    {/if}

    {#if status.locked_settings.length > 0}
      <div class="flex flex-col gap-1.5">
        <h4 class="text-meta font-medium text-textPrimary">Locked settings</h4>
        <ul class="flex flex-col rounded-xl border border-edge bg-surfaceHover/35 px-3 py-1" data-testid="enterprise-policy-locked">
          {#each status.locked_settings as setting (setting.path)}
            <li class="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-0.5 py-1.5 text-micro">
              <span class="min-w-0">
                <span class="text-textPrimary">{setting.label}</span>
                {#if setting.label !== setting.path}
                  <span class="font-mono text-textMuted break-all ml-1">{setting.path}</span>
                {/if}
              </span>
              <span class="font-mono text-textPrimary break-all">{setting.value}</span>
            </li>
          {/each}
        </ul>
      </div>
    {:else if status.state === "managed"}
      <p class="text-micro text-textMuted">No individual settings are locked.</p>
    {/if}

    {#if status.problems.length > 0}
      <div class="rounded-xl border border-warn/35 bg-warn/10 px-3 py-2.5 text-micro flex flex-col gap-1" data-testid="enterprise-policy-problems">
        <span class="flex items-center gap-1.5 text-meta font-medium text-textPrimary">
          <AlertTriangle size={12} class="shrink-0 text-warn" aria-hidden="true" />
          Not enforced
        </span>
        <span class="text-textMuted">These entries in the policy have no effect. An administrator needs to correct them.</span>
        <ul class="list-disc pl-4 text-textPrimary break-words">
          {#each status.problems as problem, index (index)}
            <li>{problem}</li>
          {/each}
        </ul>
      </div>
    {/if}

    {#if floor?.error}
      <div class="rounded-xl border border-danger/35 bg-danger/10 px-3 py-2.5 text-micro flex flex-col gap-1" role="alert" data-testid="enterprise-policy-floor">
        <span class="text-meta font-medium text-textPrimary">Couldn't verify the minimum isolation level</span>
        <span class="text-textPrimary break-words">{floor.error}</span>
        <span class="text-textMuted">New agent and terminal sessions are blocked until this is fixed.</span>
      </div>
    {:else if floor && floor.trust_level !== "none"}
      <div class="flex flex-col gap-1 text-micro" data-testid="enterprise-policy-floor">
        <h4 class="text-meta font-medium text-textPrimary">Minimum isolation level</h4>
        <p class="text-textPrimary">
          {floor.min_posture ? postureLabel(floor.min_posture) : "Unknown"}{floor.org_id ? `, set by ${floor.org_id}` : ""}{floor.trust_level === "local_advisory" ? ". Read from your own configuration folder, so it is advisory and not enforced by an administrator." : ""}
        </p>
        {#if floor.violations.length > 0}
          <p class="text-textMuted">Your saved isolation settings ask for less, so these are raised:</p>
          <ul class="list-disc pl-4 text-textPrimary break-words">
            {#each floor.violations as violation, index (index)}
              <li>{violation}</li>
            {/each}
          </ul>
        {/if}
      </div>
    {:else if status.state === "managed"}
      <p class="text-micro text-textMuted">No minimum isolation level is set.</p>
    {/if}
  {/if}

  <div class="flex flex-wrap items-center justify-between gap-3 pt-2">
    <p class="text-micro text-textMuted min-w-0 flex-1 basis-60">
      For administrators: write and check a policy file, and search and export the isolation logs. The page is served
      by Waylode on this machine only.
    </p>
    <button
      type="button"
      class="gp-btn inline-flex items-center gap-1.5 shrink-0"
      data-size="sm"
      data-testid="enterprise-console-open"
      disabled={opening}
      onclick={() => void openConsole()}
    >
      <ExternalLink size={11} aria-hidden="true" />
      {opening ? "Opening…" : "Open more controls in browser"}
    </button>
  </div>
  {#if openError}
    <p class="text-micro text-danger break-words" role="alert">{openError}</p>
  {/if}
</div>
