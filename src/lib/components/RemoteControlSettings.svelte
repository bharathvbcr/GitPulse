<script lang="ts">
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import {
    Check,
    Copy,
    KeyRound,
    Lock,
    Play,
    QrCode,
    RefreshCw,
    ShieldCheck,
    ShieldOff,
    Smartphone,
    Square,
    Terminal,
    Trash2,
    TriangleAlert,
  } from "@lucide/svelte";
  import SettingToggle from "./SettingToggle.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import { isTauri } from "../platform";
  import { hostPlatform } from "../stores/platformStore";
  import { trustAnchorStoreName } from "../ui/platformCopy";
  import { copyText } from "../desktop/clipboard";
  import { formatError } from "../ui/formatError";
  import { encodeQrMatrix, type QrMatrix } from "../remote/qr";
  import {
    formatTtlCountdown,
    remoteConfigSave,
    remotePairDevice,
    remotePairingQrGenerate,
    remoteProvisionTrustAnchors,
    remotePtyConsentGrant,
    remotePtyConsentRevoke,
    remoteRelayStart,
    remoteRelayStop,
    remoteRevokeDevice,
    remoteStatus,
  } from "../remote/client";
  import {
    defaultRemoteControlConfig,
    type PairingQrPayload,
    type RemoteControlConfig,
    type RemoteControlStatusSnapshot,
    type RemoteTier,
  } from "../remote/types";

  let {
    shown,
    filtering = false,
    active = false,
  }: {
    shown: (id: string) => boolean;
    filtering?: boolean;
    active?: boolean;
  } = $props();

  const TIER_OPTIONS = [
    { value: "free", label: "Free", title: "Remote Control disabled on Free tier" },
    { value: "pro", label: "Pro", title: "Personal mobile relay access" },
    { value: "team", label: "Team", title: "Team mobile relay & policy support" },
    { value: "enterprise", label: "Enterprise", title: "Enterprise relay, org policy & PTY input entitlement" },
  ] as const;

  const PTY_TTL_OPTIONS = [
    { value: "300", label: "5m", title: "Grant PTY input lease for 5 minutes" },
    { value: "600", label: "10m", title: "Grant PTY input lease for 10 minutes" },
    { value: "900", label: "15m", title: "Grant PTY input lease for 15 minutes (maximum)" },
  ] as const;

  const any = (ids: readonly string[]) => ids.some((id) => shown(id));

  let config = $state<RemoteControlConfig>(defaultRemoteControlConfig());
  let snapshot = $state<RemoteControlStatusSnapshot | null>(null);
  let qrPayload = $state<PairingQrPayload | null>(null);
  let qrPayloadJson = $state<string | null>(null);
  let qrMatrix = $state<QrMatrix | null>(null);

  let busy = $state(false);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let copiedQr = $state(false);
  let nowSecs = $state(Math.floor(Date.now() / 1000));

  // Manual device pairing form
  let pairDeviceId = $state("");
  let pairDeviceName = $state("");
  let pairMobileX25519 = $state("");
  let pairMobileEd25519 = $state("");
  let pairMobileP256 = $state("");

  // PTY consent lease grant form
  let ptySessionId = $state("");
  let ptyMobileDeviceId = $state("");
  let ptyTtlSecs = $state("900");

  async function refresh() {
    if (!isTauri()) return;
    loading = true;
    try {
      const next = await remoteStatus();
      snapshot = next;
      config = { ...next.config };
      if (!ptySessionId && next.active_sessions.length > 0) {
        ptySessionId = next.active_sessions[0].session_id;
      }
      if (!ptyMobileDeviceId) {
        const now = Math.floor(Date.now() / 1000);
        const firstActive = next.paired_devices.find((d) => !d.revoked && d.expires_at > now);
        if (firstActive) ptyMobileDeviceId = firstActive.device_id;
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (!active || !isTauri()) return;
    void refresh();
    return createAdaptiveTimer(() => {
      nowSecs = Math.floor(Date.now() / 1000);
    }, 1000);
  });

  async function runAction<T>(fn: () => Promise<T>, successMessage?: string): Promise<T | null> {
    busy = true;
    error = null;
    notice = null;
    try {
      const result = await fn();
      if (successMessage) notice = successMessage;
      return result;
    } catch (err) {
      error = formatError(err);
      return null;
    } finally {
      busy = false;
    }
  }

  async function handleSaveConfig(next: RemoteControlConfig = config) {
    const updated = await runAction(() => remoteConfigSave(next), "Remote Control configuration saved.");
    if (updated) {
      snapshot = updated;
      config = { ...updated.config };
    }
  }

  async function handleToggleEnabled(enabled: boolean) {
    const next: RemoteControlConfig = { ...config, remote_control_enabled: enabled };
    config = next;
    await handleSaveConfig(next);
  }

  async function handleTogglePtyEntitled(enabled: boolean) {
    const next: RemoteControlConfig = { ...config, pty_input_entitled: enabled };
    config = next;
    await handleSaveConfig(next);
  }

  async function handleProvisionTrustAnchors() {
    const updated = await runAction(
      () => remoteProvisionTrustAnchors(),
      "OS keychain trust anchors provisioned.",
    );
    if (updated) {
      snapshot = updated;
      config = { ...updated.config };
    }
  }

  async function handleRelayStart() {
    const updated = await runAction(() => remoteRelayStart(), "Relay daemon started.");
    if (updated) snapshot = updated;
  }

  async function handleRelayStop() {
    const updated = await runAction(() => remoteRelayStop(), "Relay daemon stopped.");
    if (updated) snapshot = updated;
  }

  async function handleGenerateQr() {
    const result = await runAction(() => remotePairingQrGenerate());
    if (result) {
      qrPayload = result.payload;
      qrPayloadJson = result.payload_json;
      try {
        qrMatrix = encodeQrMatrix(result.payload_json);
      } catch (err) {
        qrMatrix = null;
        error = formatError(err);
      }
    }
  }

  async function handleCopyQrPayload() {
    if (!qrPayloadJson) return;
    await copyText(qrPayloadJson);
    copiedQr = true;
    setTimeout(() => {
      copiedQr = false;
    }, 1800);
  }

  async function handlePairDevice() {
    const result = await runAction(
      () =>
        remotePairDevice({
          device_id: pairDeviceId.trim(),
          name: pairDeviceName.trim(),
          x25519_pub_b64: pairMobileX25519.trim(),
          ed25519_pub_b64: pairMobileEd25519.trim(),
          approval_pub_p256_b64: pairMobileP256.trim() || null,
        }),
      "Mobile device certificate issued.",
    );
    if (result) {
      snapshot = result.status;
      pairDeviceId = "";
      pairDeviceName = "";
      pairMobileX25519 = "";
      pairMobileEd25519 = "";
      pairMobileP256 = "";
    }
  }

  async function handleRevokeDevice(deviceId: string) {
    const updated = await runAction(
      () => remoteRevokeDevice(deviceId),
      `Revoked device ${deviceId}.`,
    );
    if (updated) snapshot = updated;
  }

  async function handleGrantPtyConsent() {
    const ttl = Math.min(900, Math.max(60, Number.parseInt(ptyTtlSecs, 10) || 900));
    const granted = await runAction(
      () => remotePtyConsentGrant(ptySessionId.trim(), ptyMobileDeviceId.trim(), ttl),
      "In-memory interactive terminal input consent lease granted.",
    );
    if (granted) {
      await refresh();
    }
  }

  async function handleRevokePtyConsent(tokenId: string) {
    const removed = await runAction(
      () => remotePtyConsentRevoke(tokenId),
      "Interactive terminal input consent lease revoked.",
    );
    if (removed !== null) {
      await refresh();
    }
  }

  const relayStatusLabel = $derived(
    snapshot?.relay_running
      ? `Running${snapshot.relay_pid ? ` (PID ${snapshot.relay_pid})` : ""}`
      : "Stopped",
  );

  const approvalStateLabel = $derived(
    snapshot?.approval_state.state === "active" ? "Active" : "ReleasedToNative",
  );

  const keychainLabel = $derived(
    snapshot?.keychain_status.state === "unlocked"
      ? "Unlocked"
      : snapshot?.keychain_status.state === "keychain_locked"
        ? "Locked"
        : "Unavailable",
  );

  const canSaveConfig = $derived(!busy && (!isTauri() || snapshot !== null));
</script>

<div class="space-y-4">
  {#if error}
    <div class="gp-notice px-3 py-2.5 text-xs" data-tone="danger" role="alert">
      <TriangleAlert size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
      <span>{error}</span>
    </div>
  {/if}

  {#if notice}
    <div class="gp-notice px-3 py-2.5 text-xs" data-tone="ok" role="status">
      <Check size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
      <span>{notice}</span>
    </div>
  {/if}

  <!-- Group 1: Connection & Daemon -->
  {#if !filtering || any(["remote-control-enable", "remote-relay-config"])}
    <div class="gp-card p-4 space-y-4">
      <div class="flex items-center justify-between gap-2">
        <div>
          <h3 class="gp-label">Connection &amp; daemon</h3>
          <p class="text-meta text-textMuted mt-0.5">
            Supervises the standalone <code>wayloded --relay</code> daemon with end-to-end Noise IK encryption.
          </p>
        </div>
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          disabled={busy || loading}
          onclick={() => void refresh()}
          title="Refresh remote control status"
        >
          <RefreshCw size={13} class={loading ? "animate-spin" : ""} />
          Refresh
        </button>
      </div>

      <div data-setting="remote-control-enable" hidden={!shown("remote-control-enable")} class="space-y-3">
        <SettingToggle
          label="Enable Remote Control"
          description="Allow the standalone relay daemon to connect to the configured wss:// relay when on a Pro, Team, or Enterprise tier."
          checked={config.remote_control_enabled}
          disabled={busy}
          onchange={(checked) => void handleToggleEnabled(checked)}
        />

        <div class="flex flex-wrap items-center justify-between gap-2 pt-2">
          <div class="flex flex-wrap items-center gap-2 text-xs">
            <span class="gp-chip" data-tone={snapshot?.relay_running ? "ok" : "neutral"}>
              <span class="w-1.5 h-1.5 rounded-full bg-current" aria-hidden="true"></span>
              Relay: {relayStatusLabel}
            </span>
            <span class="gp-chip" data-tone="neutral">
              Approvals: {approvalStateLabel}
            </span>
          </div>

          <div class="flex items-center gap-2">
            {#if snapshot?.relay_running}
              <button
                type="button"
                class="gp-btn"
                data-variant="danger"
                disabled={busy}
                onclick={() => void handleRelayStop()}
              >
                <Square size={12} />
                Stop Relay
              </button>
            {:else}
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                disabled={busy || !config.remote_control_enabled || config.tier === "free"}
                onclick={() => void handleRelayStart()}
              >
                <Play size={12} />
                Start Relay
              </button>
            {/if}
          </div>
        </div>

        {#if config.tier === "free"}
          <p class="text-meta text-warn flex items-center gap-1.5">
            <TriangleAlert size={12} />
            Free tier blocks relay connections before opening any network socket. Select Pro, Team, or Enterprise below.
          </p>
        {/if}
      </div>

      <div
        data-setting="remote-relay-config"
        hidden={!shown("remote-relay-config")}
        class="space-y-3 pt-3"
      >
        <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
          <label class="block space-y-1">
            <span class="text-xs font-medium text-textPrimary">Relay URL (wss://)</span>
            <input
              type="url"
              class="gp-field w-full font-mono"
              placeholder="wss://relay.waylode.dev"
              value={config.relay_url ?? ""}
              oninput={(e) => {
                const v = (e.currentTarget as HTMLInputElement).value.trim();
                config = { ...config, relay_url: v || null };
              }}
              disabled={busy}
            />
          </label>

          <div class="space-y-1">
            <span class="text-xs font-medium text-textPrimary block">Entitlement tier</span>
            <SettingSegment
              ariaLabel="Entitlement tier"
              options={TIER_OPTIONS}
              value={config.tier}
              onselect={(val) => {
                config = { ...config, tier: val as RemoteTier };
              }}
            />
          </div>

          <label class="block space-y-1">
            <span class="text-xs font-medium text-textPrimary">Keychain access group</span>
            <input
              type="text"
              class="gp-field w-full font-mono"
              bind:value={config.keychain_access_group}
              disabled={busy}
            />
          </label>

          <div class="flex items-end">
            <SettingToggle
              label="Interactive terminal input entitlement"
              description="Allow granting time-bounded, in-memory interactive terminal input leases (off by default)."
              checked={config.pty_input_entitled}
              disabled={busy}
              onchange={(checked) => void handleTogglePtyEntitled(checked)}
            />
          </div>
        </div>

        <div class="flex justify-end">
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            disabled={!canSaveConfig}
            onclick={() => void handleSaveConfig()}
          >
            Save Configuration
          </button>
        </div>
      </div>
    </div>
  {/if}

  <!-- Group 2: Trust Anchors & OS Keychain -->
  {#if !filtering || shown("remote-trust-anchors")}
    <div class="gp-card p-4 space-y-3" data-setting="remote-trust-anchors" hidden={!shown("remote-trust-anchors")}>
      <div class="flex items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <KeyRound size={15} class="text-accent" />
          <div>
            <h3 class="gp-label">OS Keychain Trust Anchors</h3>
            <p class="text-meta text-textMuted">
              Pinned Ed25519 identity key &amp; X25519 host key stored in {trustAnchorStoreName($hostPlatform.os)}.
            </p>
          </div>
        </div>
        <div class="flex items-center gap-2">
          <span class="gp-chip" data-tone={snapshot?.keychain_status.state === "unlocked" ? "ok" : "warn"}>
            <Lock size={11} />
            Keychain: {keychainLabel}
          </span>
          <span class="gp-chip" data-tone={snapshot?.trust_anchors_provisioned ? "ok" : "neutral"}>
            {#if snapshot?.trust_anchors_provisioned}
              <ShieldCheck size={11} />
              Provisioned
            {:else}
              <ShieldOff size={11} />
              Not provisioned
            {/if}
          </span>
        </div>
      </div>

      <div class="flex items-center justify-between gap-2">
        <p class="text-meta text-textMuted">
          Fail-closed: never falls back to plaintext files or in-memory keys in production.
        </p>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          disabled={busy}
          onclick={() => void handleProvisionTrustAnchors()}
        >
          <KeyRound size={12} />
          Provision Trust Anchors
        </button>
      </div>
    </div>
  {/if}

  <!-- Group 3: Mobile Pairing & Devices -->
  {#if !filtering || any(["remote-pairing-qr", "remote-paired-devices"])}
    <div class="gp-card p-4 space-y-4">
      <div class="flex items-center gap-2">
        <Smartphone size={15} class="text-accent" />
        <div>
          <h3 class="gp-label">Mobile pairing &amp; devices</h3>
          <p class="text-meta text-textMuted">
            Pair mobile devices over Noise IK with a short-lived QR code and 6-digit safety code.
          </p>
        </div>
      </div>

      <div data-setting="remote-pairing-qr" hidden={!shown("remote-pairing-qr")} class="space-y-3">
        <div class="flex items-center justify-between gap-2">
          <span class="text-xs font-medium text-textPrimary">Pair mobile device (QR &amp; safety code)</span>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            disabled={busy}
            onclick={() => void handleGenerateQr()}
          >
            <QrCode size={13} />
            Generate Pairing QR
          </button>
        </div>

        {#if qrPayload}
          <div class="p-3 rounded-lg bg-background/50 flex flex-col sm:flex-row gap-4 items-center">
            {#if qrMatrix}
              <div class="p-2.5 rounded-md shrink-0 shadow-sm" style="background-color: rgb(var(--c-qr-paper))">
                <svg
                  width="156"
                  height="156"
                  viewBox="-4 -4 {qrMatrix.size + 8} {qrMatrix.size + 8}"
                  shape-rendering="crispEdges"
                  role="img"
                  aria-label="Mobile pairing QR code"
                >
                  <rect x="-4" y="-4" width={qrMatrix.size + 8} height={qrMatrix.size + 8} fill="rgb(var(--c-qr-paper))" />
                  <path d={qrMatrix.svgPath} fill="rgb(var(--c-qr-ink))" />
                </svg>
              </div>
            {/if}

            <div class="space-y-2 text-xs min-w-0 flex-1">
              <div class="flex items-center gap-2">
                <span class="text-textMuted">Safety code:</span>
                <code class="text-base font-semibold tracking-widest text-textPrimary bg-surface px-2 py-0.5 rounded">
                  {qrPayload.safety_code}
                </code>
              </div>
              <div class="text-meta text-textMuted space-y-0.5">
                <div>Host ID: <code class="font-mono">{qrPayload.host_id}</code></div>
                <div>Relay: <code class="font-mono">{qrPayload.relay_url}</code></div>
                <div>Expires in: <strong>{formatTtlCountdown(Math.floor(qrPayload.expires_at_ms / 1000), nowSecs)}</strong></div>
              </div>
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                onclick={() => void handleCopyQrPayload()}
              >
                {#if copiedQr}
                  <Check size={12} />
                  Copied JSON
                {:else}
                  <Copy size={12} />
                  Copy Pairing Payload JSON
                {/if}
              </button>
            </div>
          </div>
        {/if}

        <details class="text-xs rounded-md bg-background/50 p-2.5">
          <summary class="cursor-pointer font-medium text-textMuted">
            Issue DeviceCertificate v2 manually (for mobile public keys)
          </summary>
          <div class="grid grid-cols-1 md:grid-cols-2 gap-2.5 mt-3">
            <input
              type="text"
              class="gp-field font-mono"
              aria-label="Device ID"
              placeholder="Device ID from the mobile app"
              bind:value={pairDeviceId}
              disabled={busy}
            />
            <input
              type="text"
              class="gp-field"
              aria-label="Device name"
              placeholder="Device name (e.g. Bharath's iPhone)"
              bind:value={pairDeviceName}
              disabled={busy}
            />
            <input
              type="text"
              class="gp-field font-mono"
              aria-label="Mobile X25519 public key"
              placeholder="Mobile X25519 pubkey (base64, 32 bytes)"
              bind:value={pairMobileX25519}
              disabled={busy}
            />
            <input
              type="text"
              class="gp-field font-mono"
              aria-label="Mobile Ed25519 public key"
              placeholder="Mobile Ed25519 pubkey (base64, 32 bytes)"
              bind:value={pairMobileEd25519}
              disabled={busy}
            />
            <input
              type="text"
              class="gp-field font-mono md:col-span-2"
              aria-label="Mobile P-256 approval public key (optional)"
              placeholder="Mobile P-256 approval pubkey (base64, optional)"
              bind:value={pairMobileP256}
              disabled={busy}
            />
          </div>
          <div class="flex justify-end mt-2.5">
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              disabled={busy || !pairDeviceId.trim() || !pairMobileX25519.trim() || !pairMobileEd25519.trim()}
              onclick={() => void handlePairDevice()}
            >
              Issue Device Certificate
            </button>
          </div>
        </details>
      </div>

      <div
        data-setting="remote-paired-devices"
        hidden={!shown("remote-paired-devices")}
        class="space-y-2.5 pt-3"
      >
        <div class="flex items-center justify-between text-xs">
          <span class="font-medium text-textPrimary">Paired devices &amp; revocation</span>
          <span class="text-meta text-textMuted">
            Revocation list v{snapshot?.revocation_version ?? 0}
          </span>
        </div>

        {#if !snapshot || snapshot.paired_devices.length === 0}
          <p class="text-meta text-textMuted">No mobile devices paired yet.</p>
        {:else}
          <div class="space-y-1">
            {#each snapshot.paired_devices as device (device.device_id)}
              <div class="p-2.5 rounded-md bg-background/50 flex items-center justify-between gap-2 text-xs">
                <div class="min-w-0">
                  <div class="font-medium text-textPrimary flex items-center gap-2">
                    <span>{device.name}</span>
                    <span class="gp-chip" data-tone="neutral">{device.kind}</span>
                    {#if device.revoked}
                      <span class="gp-chip" data-tone="danger">Revoked</span>
                    {:else if device.expires_at <= nowSecs}
                      <span class="gp-chip" data-tone="warn">Expired</span>
                    {/if}
                  </div>
                  <div class="text-meta font-mono text-textMuted truncate">
                    {device.device_id}
                  </div>
                </div>
                {#if !device.revoked}
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-variant="danger"
                    disabled={busy}
                    onclick={() => void handleRevokeDevice(device.device_id)}
                  >
                    <Trash2 size={12} />
                    Revoke
                  </button>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      </div>
    </div>
  {/if}

  <!-- Group 4: Per-session interactive terminal input consent -->
  {#if !filtering || shown("remote-pty-consent")}
    <div class="gp-card p-4 space-y-3" data-setting="remote-pty-consent" hidden={!shown("remote-pty-consent")}>
      <div class="flex items-center gap-2">
        <Terminal size={15} class="text-accent" />
        <div>
          <h3 class="gp-label">Per-session interactive terminal input consent leases</h3>
          <p class="text-meta text-textMuted">
            Off by default and held strictly in memory (max 15m TTL). Grants a single paired device keyboard access to one terminal session.
          </p>
        </div>
      </div>

      <div class="grid grid-cols-1 md:grid-cols-3 gap-2.5">
        <label class="block space-y-1">
          <span class="text-xs font-medium text-textPrimary">Session ID</span>
          <input
            type="text"
            class="gp-field w-full font-mono"
            placeholder="Pick an open terminal session"
            list="remote-active-sessions"
            bind:value={ptySessionId}
            disabled={busy}
          />
          <datalist id="remote-active-sessions">
            {#each snapshot?.active_sessions ?? [] as sess (sess.session_id)}
              <option value={sess.session_id}>{sess.label}</option>
            {/each}
          </datalist>
        </label>

        <label class="block space-y-1">
          <span class="text-xs font-medium text-textPrimary">Mobile device ID</span>
          <input
            type="text"
            class="gp-field w-full font-mono"
            placeholder="Pick a paired device"
            list="remote-paired-device-ids"
            bind:value={ptyMobileDeviceId}
            disabled={busy}
          />
          <datalist id="remote-paired-device-ids">
            {#each (snapshot?.paired_devices ?? []).filter((d) => !d.revoked && d.expires_at > nowSecs) as dev (dev.device_id)}
              <option value={dev.device_id}>{dev.name}</option>
            {/each}
          </datalist>
        </label>

        <div class="space-y-1">
          <span class="text-xs font-medium text-textPrimary block">Lease TTL (max 15m)</span>
          <SettingSegment
            ariaLabel="Lease TTL"
            options={PTY_TTL_OPTIONS}
            value={ptyTtlSecs}
            onselect={(val) => {
              ptyTtlSecs = val;
            }}
          />
        </div>
      </div>

      <div class="flex justify-end">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          disabled={busy || !ptySessionId.trim() || !ptyMobileDeviceId.trim()}
          onclick={() => void handleGrantPtyConsent()}
        >
          Grant In-Memory Lease
        </button>
      </div>

      {#if snapshot && snapshot.active_consents.length > 0}
        <div class="space-y-1">
          {#each snapshot.active_consents as consent (consent.token_id)}
            <div class="p-2.5 rounded-md bg-background/50 flex items-center justify-between gap-2 text-xs">
              <div class="min-w-0">
                <div class="font-mono text-textPrimary truncate">
                  {consent.session_id} &larr; {consent.mobile_device_id}
                </div>
                <div class="text-meta text-textMuted">
                  Remaining: {formatTtlCountdown(consent.expires_at, nowSecs)}
                </div>
              </div>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-variant="danger"
                disabled={busy}
                onclick={() => void handleRevokePtyConsent(consent.token_id)}
              >
                Revoke Lease
              </button>
            </div>
          {/each}
        </div>
      {:else}
        <p class="text-meta text-textMuted">No active interactive terminal input consent leases.</p>
      {/if}
    </div>
  {/if}
</div>
