<script lang="ts">
  /**
   * Compact Remote Control (wayloded --relay) status card for Settings -> Agents.
   *
   * Intentionally minimal: shows live daemon/tunnel status, a start/stop toggle
   * for `wayloded --relay`, and copyable CLI commands for provisioning, pairing,
   * revocation, and ephemeral PTY input grants. Interactive QR rendering, device
   * revocation buttons, and terminal consent pickers live in the `wayloded relay`
   * CLI rather than inside Desktop UI.
   */
  import { invoke } from "@tauri-apps/api/core";
  import { onMount } from "svelte";
  import { Check, Copy, RefreshCw } from "@lucide/svelte";
  import { formatError } from "../ui/formatError";
  import SettingToggle from "./SettingToggle.svelte";

  export interface KeychainStatusDto {
    state: "unlocked" | "keychain_locked" | "unavailable";
    access_group?: string;
    reason?: string;
  }

  export interface RemoteStatusDto {
    tier: string;
    remote_control_enabled: boolean;
    relay_url: string;
    host_device_id: string | null;
    daemon_running: boolean;
    daemon_pid: number | null;
    tunnel_connected: boolean;
    active_mobile_sessions: number;
    paired_devices_count: number;
    revocation_version: number;
    revocation_stale: boolean;
    active_pty_leases: number;
    pty_input_entitled: boolean;
    keychain_status: KeychainStatusDto;
    last_error: string | null;
    can_toggle: boolean;
  }

  interface CliAction {
    id: string;
    label: string;
    command: string;
  }

  const CLI_ACTIONS: readonly CliAction[] = [
    {
      id: "init",
      label: "Provision trust anchor & config",
      command: "wayloded relay init --tier pro",
    },
    {
      id: "pair",
      label: "Pair a mobile device (terminal QR)",
      command: "wayloded relay pair",
    },
    {
      id: "revoke",
      label: "Revoke a mobile device",
      command: "wayloded relay revoke <device-id>",
    },
    {
      id: "grant-pty",
      label: "Grant ephemeral PTY input (<= 15m)",
      command: "wayloded relay grant-pty <session-id> <device-id>",
    },
  ];

  let { active = true }: { active?: boolean } = $props();

  let status = $state<RemoteStatusDto | null>(null);
  let loading = $state(false);
  let toggling = $state(false);
  let error = $state("");
  let copiedId = $state<string | null>(null);
  let loaded = false;

  async function refresh() {
    loading = true;
    error = "";
    try {
      status = await invoke<RemoteStatusDto>("cmd_remote_status");
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  async function toggleDaemon(enable: boolean) {
    toggling = true;
    error = "";
    try {
      status = await invoke<RemoteStatusDto>("cmd_remote_toggle_daemon", { enable });
    } catch (err) {
      error = formatError(err);
    } finally {
      toggling = false;
    }
  }

  async function copyCommand(action: CliAction) {
    try {
      await navigator.clipboard.writeText(action.command);
      copiedId = action.id;
      setTimeout(() => {
        if (copiedId === action.id) copiedId = null;
      }, 1500);
    } catch (err) {
      error = formatError(err);
    }
  }

  onMount(() => {
    if (active && !loaded) {
      loaded = true;
      void refresh();
    }
  });

  $effect(() => {
    if (active && !loaded) {
      loaded = true;
      void refresh();
    }
  });

  const statusTone = $derived.by(() => {
    if (!status) return "text-textMuted";
    if (status.daemon_running && status.tunnel_connected) return "text-success";
    if (status.daemon_running) return "text-warn";
    return "text-textMuted";
  });

  const statusLabel = $derived.by(() => {
    if (!status) return loading ? "Checking relay status…" : "Status unavailable";
    if (status.daemon_running && status.tunnel_connected) {
      return `Connected (PID ${status.daemon_pid ?? "?"})`;
    }
    if (status.daemon_running) {
      return `Daemon running, reconnecting (PID ${status.daemon_pid ?? "?"})`;
    }
    return "Stopped";
  });

  const keychainLabel = $derived.by(() => {
    if (!status) return "Unknown";
    if (status.keychain_status.state === "unlocked") return "Unlocked";
    if (status.keychain_status.state === "keychain_locked") return "Locked";
    return "Not provisioned";
  });
</script>

<div class="flex flex-col gap-3" data-testid="remote-control-status-card">
  <div class="flex items-center justify-between gap-2">
    <div>
      <h3 class="gp-label">Remote control relay</h3>
      <p class="text-textMuted text-micro leading-snug">
        Outbound-only <code class="font-mono">wayloded --relay</code> daemon for mobile approvals and monitoring.
        Git state, worktrees, and agents stay strictly on this host.
      </p>
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={loading || toggling}
      onclick={() => void refresh()}
      aria-label="Refresh remote control status"
      data-testid="remote-status-refresh"
    >
      <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
      Refresh
    </button>
  </div>

  <SettingToggle
    label="Run remote control relay daemon (wayloded --relay)"
    checked={status?.daemon_running ?? false}
    disabled={toggling || loading || (status !== null && !status.can_toggle)}
    onchange={(next) => void toggleDaemon(next)}
  />

  {#if status}
    <div
      class="grid grid-cols-2 sm:grid-cols-4 gap-2 text-micro border border-border rounded p-2.5 bg-surface/40"
      data-testid="remote-status-metrics"
    >
      <div>
        <div class="text-textMuted">Daemon</div>
        <div class="font-medium {statusTone}" data-testid="remote-daemon-state">{statusLabel}</div>
      </div>
      <div>
        <div class="text-textMuted">Tier</div>
        <div class="font-medium capitalize" data-testid="remote-tier">{status.tier}</div>
      </div>
      <div>
        <div class="text-textMuted">Paired devices</div>
        <div class="font-medium" data-testid="remote-paired-count">
          {status.paired_devices_count} ({status.active_mobile_sessions} online)
        </div>
      </div>
      <div>
        <div class="text-textMuted">OS Keychain</div>
        <div class="font-medium" data-testid="remote-keychain-state">{keychainLabel}</div>
      </div>
    </div>

    {#if status.host_device_id}
      <p class="text-textMuted text-micro font-mono">
        Host ID: {status.host_device_id} · Relay: {status.relay_url}
        {#if status.revocation_version > 0}
          · Revocation list v{status.revocation_version}{status.revocation_stale ? " (stale)" : ""}
        {/if}
      </p>
    {/if}

    {#if status.last_error}
      <p class="text-warn text-micro" data-testid="remote-last-error">
        Last relay notice: {status.last_error}
      </p>
    {/if}
  {/if}

  {#if error}
    <p class="text-danger text-micro" role="alert" data-testid="remote-status-error">{error}</p>
  {/if}

  <div class="flex flex-col gap-1.5 pt-1" data-testid="remote-cli-actions">
    <div class="text-micro text-textMuted font-medium">CLI provisioning &amp; device management</div>
    {#each CLI_ACTIONS as action (action.id)}
      <div class="flex items-center justify-between gap-2 rounded border border-border px-2.5 py-1.5 bg-surface/30">
        <div class="min-w-0 flex-1">
          <div class="text-micro text-textMuted">{action.label}</div>
          <code class="text-micro font-mono text-textPrimary block truncate">{action.command}</code>
        </div>
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          onclick={() => void copyCommand(action)}
          data-testid={`remote-copy-${action.id}`}
        >
          {#if copiedId === action.id}
            <Check size={12} />
            Copied
          {:else}
            <Copy size={12} />
            Copy
          {/if}
        </button>
      </div>
    {/each}
  </div>
</div>
