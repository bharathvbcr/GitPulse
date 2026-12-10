<script lang="ts">
  import {
    AlertTriangle,
    CheckCircle2,
    KeyRound,
    Lock,
    QrCode,
    RefreshCw,
    Shield,
    Smartphone,
    Terminal,
    Trash2,
    X,
  } from "@lucide/svelte";
  import {
    MAX_PTY_CONSENT_TTL_SECS,
    buildPairingMatrix,
    generatePairingQr,
    getRemoteControlStatus,
    grantPtyConsent,
    provisionRemoteKeychain,
    revokePairedDevice,
    revokePtyConsent,
    saveRemoteControlConfig,
    type PairingQrResultDto,
    type RemoteControlConfig,
    type RemoteControlStatusDto,
    type RemoteTier,
  } from "../remote/remoteControl";

  let {
    isOpen = false,
    onClose,
    initialStatus = null,
  }: {
    isOpen: boolean;
    onClose: () => void;
    initialStatus?: RemoteControlStatusDto | null;
  } = $props();

  type WizardStep = 1 | 2 | 3;

  let step = $state<WizardStep>(1);
  let status = $state<RemoteControlStatusDto | null>(null);
  let loading = $state(false);
  let busy = $state(false);
  let errorMsg = $state<string | null>(null);
  let successMsg = $state<string | null>(null);

  let activeStatus = $derived(status ?? initialStatus);

  // Editable form state synced from loaded config
  let enabled = $state(false);
  let tier = $state<RemoteTier>("free");
  let relayUrl = $state("wss://relay.gitpulse.dev");
  let keychainAccessGroup = $state("com.gitpulse.desktop.shared");
  let ptyInputEntitled = $state(false);

  // Step 2 pairing state
  let pairingQr = $state<PairingQrResultDto | null>(null);
  let copiedPayload = $state(false);

  // Step 3 PTY consent grant form
  let consentSessionId = $state("");
  let consentDeviceId = $state("");
  let consentTtlMins = $state(15);

  function syncFormFromStatus(next: RemoteControlStatusDto) {
    status = next;
    enabled = next.config.remote_control_enabled;
    tier = next.config.tier;
    relayUrl = next.config.relay_url ?? "wss://relay.gitpulse.dev";
    keychainAccessGroup = next.config.keychain_access_group || "com.gitpulse.desktop.shared";
    ptyInputEntitled = next.config.pty_input_entitled;
    if (!consentDeviceId && next.paired_devices.length > 0) {
      const active = next.paired_devices.find((d) => !d.revoked);
      if (active) consentDeviceId = active.device_id;
    }
  }

  async function refreshStatus() {
    loading = true;
    errorMsg = null;
    try {
      const next = await getRemoteControlStatus();
      syncFormFromStatus(next);
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (!isOpen) return;
    if (initialStatus) {
      syncFormFromStatus(initialStatus);
    } else {
      void refreshStatus();
    }
  });

  async function handleSaveConfig() {
    if (!status?.platform_supported) return;
    busy = true;
    errorMsg = null;
    successMsg = null;
    try {
      const payload: RemoteControlConfig = {
        remote_control_enabled: enabled,
        tier,
        relay_url: relayUrl.trim() || null,
        keychain_access_group: keychainAccessGroup.trim() || "com.gitpulse.desktop.shared",
        pty_input_entitled: ptyInputEntitled,
        workspace_roots: status.config.workspace_roots ?? [],
      };
      const updated = await saveRemoteControlConfig(payload);
      syncFormFromStatus(updated);
      successMsg = "Remote Control configuration saved (0600 atomic write).";
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      busy = false;
    }
  }

  async function handleProvisionKeychain(rotate = false) {
    if (!status?.platform_supported) return;
    busy = true;
    errorMsg = null;
    successMsg = null;
    try {
      const res = await provisionRemoteKeychain(rotate);
      syncFormFromStatus(res.status);
      successMsg = rotate
        ? `Rotated trust anchors in macOS Data Protection Keychain (${res.host_device_id}).`
        : `Provisioned macOS Data Protection Keychain anchors (${res.host_device_id}).`;
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      busy = false;
    }
  }

  async function handleGenerateQr() {
    if (!status?.platform_supported) return;
    busy = true;
    errorMsg = null;
    successMsg = null;
    try {
      pairingQr = await generatePairingQr();
      copiedPayload = false;
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      busy = false;
    }
  }

  async function handleCopyPairingJson() {
    if (!pairingQr) return;
    try {
      await navigator.clipboard.writeText(pairingQr.payload_json);
      copiedPayload = true;
    } catch {
      copiedPayload = false;
    }
  }

  async function handleRevokeDevice(deviceId: string) {
    busy = true;
    errorMsg = null;
    successMsg = null;
    try {
      const res = await revokePairedDevice(deviceId);
      syncFormFromStatus(res.status);
      successMsg = `Revoked ${res.device_id} (evicted Noise session: ${res.session_evicted ? "yes" : "no"}, cleared ${res.revoked_consents} PTY consent lease(s)).`;
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      busy = false;
    }
  }

  async function handleGrantConsent() {
    if (!consentSessionId.trim() || !consentDeviceId.trim()) {
      errorMsg = "Session ID and Mobile Device ID are required.";
      return;
    }
    busy = true;
    errorMsg = null;
    successMsg = null;
    try {
      const ttlSecs = Math.min(MAX_PTY_CONSENT_TTL_SECS, Math.max(60, consentTtlMins * 60));
      await grantPtyConsent(consentSessionId.trim(), consentDeviceId.trim(), ttlSecs);
      await refreshStatus();
      successMsg = `Granted in-memory PTY input consent for ${consentSessionId.trim()} (${Math.round(ttlSecs / 60)}m max).`;
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      busy = false;
    }
  }

  async function handleRevokeConsent(tokenId: string) {
    busy = true;
    errorMsg = null;
    successMsg = null;
    try {
      await revokePtyConsent(tokenId);
      await refreshStatus();
      successMsg = "Revoked PTY input consent lease.";
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : String(err);
    } finally {
      busy = false;
    }
  }

  let qrMatrix = $derived(pairingQr ? buildPairingMatrix(pairingQr.payload_json) : null);

  function tunnelBadgeLabel(st: RemoteControlStatusDto | null): string {
    if (!st) return "Loading…";
    if (!st.platform_supported) return "macOS Only";
    if (st.tunnel_state === "running") return "Tunnel Running";
    if (st.tunnel_state === "stopped") return "Tunnel Stopped";
    return "Blocked";
  }

  function handleKeydown(e: KeyboardEvent) {
    if (e.key === "Escape") onClose();
  }
</script>

{#if isOpen}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/55 backdrop-blur-xs p-4"
    role="dialog"
    aria-modal="true"
    aria-label="Remote Control Setup and Device Management"
    data-testid="remote-control-sheet"
    tabindex="-1"
    onkeydown={handleKeydown}
  >
    <div class="gp-card w-full max-w-2xl max-h-[88vh] flex flex-col overflow-hidden bg-surface border border-border shadow-2xl rounded-xl">
      <!-- Header -->
      <div class="px-5 py-4 border-b border-border flex items-center justify-between gap-3">
        <div class="flex items-center gap-2.5">
          <div class="w-8 h-8 rounded-lg bg-accent/15 text-accent flex items-center justify-center">
            <Smartphone size={16} />
          </div>
          <div>
            <h3 class="text-sm font-semibold text-text">Remote Control</h3>
            <p class="text-micro text-textMuted">
              End-to-end encrypted Noise IK relay tunnel &amp; hardware-signed mobile approvals
            </p>
          </div>
        </div>
        <div class="flex items-center gap-2">
          <span
            class="px-2 py-0.5 rounded-full text-[11px] font-medium border {activeStatus?.tunnel_state === 'running'
              ? 'bg-emerald-500/15 text-emerald-400 border-emerald-500/30'
              : activeStatus?.platform_supported === false
                ? 'bg-amber-500/15 text-amber-300 border-amber-500/30'
                : 'bg-surfaceHover text-textMuted border-border'}"
            data-testid="remote-tunnel-badge"
          >
            {tunnelBadgeLabel(activeStatus)}
          </span>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            aria-label="Close Remote Control sheet"
            onclick={onClose}
          >
            <X size={14} />
          </button>
        </div>
      </div>

      <!-- Body -->
      <div class="p-5 overflow-y-auto flex-1 flex flex-col gap-4">
        {#if loading && !activeStatus}
          <div class="py-10 text-center text-xs text-textMuted">
            Checking macOS Data Protection Keychain and relay tunnel state…
          </div>
        {:else if activeStatus && !activeStatus.platform_supported}
          <!-- Fail-closed non-macOS notice -->
          <div
            class="p-4 rounded-lg border border-amber-500/35 bg-amber-500/10 flex items-start gap-3"
            data-testid="remote-non-macos-notice"
          >
            <AlertTriangle size={18} class="text-amber-400 shrink-0 mt-0.5" />
            <div class="flex flex-col gap-1.5">
              <h4 class="text-xs font-semibold text-text">
                macOS Data Protection Keychain Required
              </h4>
              <p class="text-xs text-textMuted leading-relaxed">
                {activeStatus.platform_notice ??
                  "Remote Control requires the macOS Data Protection Keychain to store host trust anchors securely. On this platform, Remote Control remains disabled and fail-closed."}
              </p>
              <p class="text-micro text-textMuted">
                Waylode never falls back to plaintext or <code>0600</code> key files for Remote Control trust anchors. All Git state, worktrees, and agent execution stay local on this host.
              </p>
            </div>
          </div>
        {:else if activeStatus}
          <!-- Stepper navigation -->
          <div class="grid grid-cols-3 gap-2" role="tablist" aria-label="Remote Control setup steps">
            <button
              type="button"
              role="tab"
              aria-selected={step === 1}
              data-testid="remote-step-1-tab"
              onclick={() => (step = 1)}
              class="px-3 py-2 rounded-lg border text-left transition-colors {step === 1
                ? 'border-accent bg-accent/10 text-text'
                : 'border-border bg-surfaceHover/30 text-textMuted hover:text-text'}"
            >
              <div class="flex items-center gap-1.5 text-[11px] font-semibold">
                <KeyRound size={12} />
                <span>1. Keychain &amp; Policy</span>
              </div>
              <div class="text-[10px] opacity-80 mt-0.5">
                {activeStatus.keychain_provisioned ? "Anchors provisioned" : "Setup required"}
              </div>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={step === 2}
              data-testid="remote-step-2-tab"
              onclick={() => (step = 2)}
              class="px-3 py-2 rounded-lg border text-left transition-colors {step === 2
                ? 'border-accent bg-accent/10 text-text'
                : 'border-border bg-surfaceHover/30 text-textMuted hover:text-text'}"
            >
              <div class="flex items-center gap-1.5 text-[11px] font-semibold">
                <QrCode size={12} />
                <span>2. Tunnel &amp; Pair</span>
              </div>
              <div class="text-[10px] opacity-80 mt-0.5">
                {activeStatus.tunnel_state === "running" ? "Connected" : "QR + safety code"}
              </div>
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={step === 3}
              data-testid="remote-step-3-tab"
              onclick={() => (step = 3)}
              class="px-3 py-2 rounded-lg border text-left transition-colors {step === 3
                ? 'border-accent bg-accent/10 text-text'
                : 'border-border bg-surfaceHover/30 text-textMuted hover:text-text'}"
            >
              <div class="flex items-center gap-1.5 text-[11px] font-semibold">
                <Shield size={12} />
                <span>3. Devices &amp; PTY</span>
              </div>
              <div class="text-[10px] opacity-80 mt-0.5">
                {activeStatus.paired_devices.filter((d) => !d.revoked).length} paired device(s)
              </div>
            </button>
          </div>

          {#if errorMsg}
            <div
              class="px-3 py-2 rounded-lg border border-red-500/35 bg-red-500/10 text-xs text-red-300"
              data-testid="remote-error-banner"
            >
              {errorMsg}
            </div>
          {/if}
          {#if successMsg}
            <div
              class="px-3 py-2 rounded-lg border border-emerald-500/35 bg-emerald-500/10 text-xs text-emerald-300"
              data-testid="remote-success-banner"
            >
              {successMsg}
            </div>
          {/if}

          {#if step === 1}
            <!-- Step 1: Keychain & Config -->
            <div class="flex flex-col gap-3" data-testid="remote-step-1-panel">
              <div class="p-3.5 rounded-lg border border-border bg-surfaceHover/20 flex flex-col gap-2.5">
                <div class="flex items-center justify-between gap-2">
                  <div class="flex items-center gap-2">
                    <Lock size={14} class="text-accent" />
                    <span class="text-xs font-semibold text-text">
                      macOS Data Protection Keychain
                    </span>
                  </div>
                  {#if activeStatus.keychain_provisioned}
                    <span class="inline-flex items-center gap-1 text-[11px] text-emerald-400">
                      <CheckCircle2 size={12} />
                      Provisioned
                    </span>
                  {:else}
                    <span class="text-[11px] text-amber-300">Not provisioned</span>
                  {/if}
                </div>
                <p class="text-micro text-textMuted">
                  Host Ed25519 identity, Noise X25519 static key, and pinned account key are stored strictly in the macOS Data Protection Keychain (<code>{keychainAccessGroup}</code>).
                </p>
                <div class="flex items-center gap-2 flex-wrap">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy}
                    data-testid="remote-provision-keychain-btn"
                    onclick={() => handleProvisionKeychain(false)}
                  >
                    <KeyRound size={12} />
                    <span>
                      {activeStatus.keychain_provisioned
                        ? "Verify Keychain Anchors"
                        : "Provision Keychain Anchors"}
                    </span>
                  </button>
                  {#if activeStatus.keychain_provisioned}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busy}
                      data-testid="remote-rotate-keychain-btn"
                      onclick={() => handleProvisionKeychain(true)}
                    >
                      <RefreshCw size={12} />
                      <span>Rotate Keys</span>
                    </button>
                  {/if}
                </div>
              </div>

              <div class="p-3.5 rounded-lg border border-border bg-surfaceHover/20 flex flex-col gap-3">
                <label class="flex items-center justify-between gap-3 cursor-pointer">
                  <div>
                    <div class="text-xs font-medium text-text">Enable Remote Control</div>
                    <div class="text-micro text-textMuted">
                      Runs the embedded Noise IK relay tunnel inside Waylode Desktop.
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    bind:checked={enabled}
                    data-testid="remote-enabled-toggle"
                  />
                </label>

                <div class="grid grid-cols-2 gap-3">
                  <label class="flex flex-col gap-1">
                    <span class="text-micro text-textMuted">Subscription Tier</span>
                    <select
                      bind:value={tier}
                      data-testid="remote-tier-select"
                      class="px-2.5 py-1.5 rounded-md bg-surface border border-border text-xs text-text"
                    >
                      <option value="free">Free (local only — relay blocked)</option>
                      <option value="pro">Pro</option>
                      <option value="team">Team</option>
                      <option value="enterprise">Enterprise</option>
                    </select>
                  </label>
                  <label class="flex flex-col gap-1">
                    <span class="text-micro text-textMuted">Relay URL (wss://)</span>
                    <input
                      type="text"
                      bind:value={relayUrl}
                      placeholder="wss://relay.gitpulse.dev"
                      data-testid="remote-relay-url-input"
                      class="px-2.5 py-1.5 rounded-md bg-surface border border-border text-xs text-text font-mono"
                    />
                  </label>
                </div>

                <label class="flex items-center justify-between gap-3 cursor-pointer">
                  <div>
                    <div class="text-xs font-medium text-text">
                      Allow time-boxed PTY input grants
                    </div>
                    <div class="text-micro text-textMuted">
                      Off by default. Even when entitled, every mobile session requires an explicit in-memory Desktop consent token (&le; 15 min).
                    </div>
                  </div>
                  <input
                    type="checkbox"
                    bind:checked={ptyInputEntitled}
                    data-testid="remote-pty-entitled-toggle"
                  />
                </label>

                {#if !activeStatus.gate_allowed && activeStatus.gate_reason}
                  <p class="text-micro text-amber-300" data-testid="remote-gate-reason">
                    Gate status: {activeStatus.gate_reason}
                  </p>
                {/if}

                <div class="flex items-center justify-end gap-2">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy}
                    data-testid="remote-save-config-btn"
                    onclick={handleSaveConfig}
                  >
                    Save Configuration
                  </button>
                </div>
              </div>
            </div>
          {:else if step === 2}
            <!-- Step 2: Tunnel & QR Pairing -->
            <div class="flex flex-col gap-3" data-testid="remote-step-2-panel">
              <div class="p-3.5 rounded-lg border border-border bg-surfaceHover/20 flex items-center justify-between gap-3">
                <div>
                  <div class="text-xs font-semibold text-text">Host Identity &amp; Tunnel</div>
                  <div class="text-micro text-textMuted font-mono mt-0.5">
                    {activeStatus.host_device_id ?? "Provision Keychain anchors in Step 1 first"}
                  </div>
                </div>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy || !activeStatus.keychain_provisioned || !activeStatus.gate_allowed}
                  data-testid="remote-generate-qr-btn"
                  onclick={handleGenerateQr}
                >
                  <QrCode size={12} />
                  <span>{pairingQr ? "Regenerate Pairing QR" : "Generate Pairing QR"}</span>
                </button>
              </div>

              {#if pairingQr && qrMatrix}
                <div
                  class="p-4 rounded-lg border border-border bg-surfaceHover/20 flex flex-col sm:flex-row items-center gap-5"
                  data-testid="remote-pairing-qr-card"
                >
                  <div class="p-3 bg-white rounded-lg shrink-0 shadow-xs">
                    <svg
                      viewBox="0 0 29 29"
                      width="156"
                      height="156"
                      shape-rendering="crispEdges"
                      aria-label="Mobile pairing QR code"
                      data-testid="remote-qr-svg"
                    >
                      <rect width="29" height="29" fill="#ffffff" />
                      {#each qrMatrix as row, r}
                        {#each row as cell, c}
                          {#if cell}
                            <rect x={c} y={r} width="1" height="1" fill="#111111" />
                          {/if}
                        {/each}
                      {/each}
                    </svg>
                  </div>
                  <div class="flex-1 flex flex-col gap-2.5 min-w-0">
                    <div>
                      <div class="text-micro uppercase tracking-wider text-textMuted">
                        6-Digit Safety Code
                      </div>
                      <div
                        class="text-2xl font-mono font-bold tracking-widest text-text mt-0.5"
                        data-testid="remote-safety-code"
                      >
                        {pairingQr.safety_code}
                      </div>
                      <p class="text-micro text-textMuted mt-1">
                        Confirm this exact code appears on your mobile device before completing Noise IK pairing. Expires in 10 minutes.
                      </p>
                    </div>
                    <div class="flex items-center gap-2">
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        onclick={handleCopyPairingJson}
                      >
                        {copiedPayload ? "Copied Pairing Payload" : "Copy Pairing JSON"}
                      </button>
                    </div>
                  </div>
                </div>
              {:else}
                <div class="p-6 rounded-lg border border-dashed border-border text-center text-xs text-textMuted">
                  Click <strong>Generate Pairing QR</strong> to mint an ephemeral 10-minute pairing token and 6-digit safety code.
                </div>
              {/if}
            </div>
          {:else}
            <!-- Step 3: Paired Devices & PTY Input Consent -->
            <div class="flex flex-col gap-3" data-testid="remote-step-3-panel">
              <div class="p-3.5 rounded-lg border border-border bg-surfaceHover/20 flex flex-col gap-2.5">
                <div class="text-xs font-semibold text-text">Paired Mobile Devices</div>
                {#if activeStatus.paired_devices.length === 0}
                  <p class="text-micro text-textMuted">
                    No mobile devices have paired yet. Pair a device in Step 2 to manage its Noise IK session here.
                  </p>
                {:else}
                  <div class="flex flex-col gap-2">
                    {#each activeStatus.paired_devices as device (device.device_id)}
                      <div
                        class="px-3 py-2 rounded-md border border-border bg-surface flex items-center justify-between gap-3"
                        data-testid="remote-device-row-{device.device_id}"
                      >
                        <div class="min-w-0">
                          <div class="text-xs font-medium text-text truncate">{device.label}</div>
                          <div class="text-micro text-textMuted font-mono">{device.device_id}</div>
                        </div>
                        <div class="flex items-center gap-2 shrink-0">
                          <span class="text-[11px] text-textMuted">
                            {device.revoked ? "Revoked" : device.connected ? "Connected" : "Offline"}
                          </span>
                          {#if !device.revoked}
                            <button
                              type="button"
                              class="gp-btn"
                              data-size="sm"
                              disabled={busy}
                              data-testid="remote-revoke-device-{device.device_id}"
                              onclick={() => handleRevokeDevice(device.device_id)}
                            >
                              <Trash2 size={12} />
                              <span>Revoke</span>
                            </button>
                          {/if}
                        </div>
                      </div>
                    {/each}
                  </div>
                {/if}
              </div>

              <div class="p-3.5 rounded-lg border border-border bg-surfaceHover/20 flex flex-col gap-2.5">
                <div class="flex items-center justify-between gap-2">
                  <div class="flex items-center gap-2">
                    <Terminal size={14} class="text-accent" />
                    <span class="text-xs font-semibold text-text">
                      In-Memory PTY Input Consent (&le; 15m TTL)
                    </span>
                  </div>
                  <span class="text-[11px] text-textMuted">
                    {activeStatus.pty_input_entitled ? "Entitled" : "Read-only (off by default)"}
                  </span>
                </div>

                {#if activeStatus.pty_input_entitled}
                  <div class="grid grid-cols-3 gap-2">
                    <input
                      type="text"
                      bind:value={consentSessionId}
                      placeholder="Session ID (e.g. sess-1)"
                      data-testid="remote-consent-session-input"
                      class="px-2.5 py-1.5 rounded-md bg-surface border border-border text-xs text-text font-mono"
                    />
                    <input
                      type="text"
                      bind:value={consentDeviceId}
                      placeholder="Mobile Device ID"
                      data-testid="remote-consent-device-input"
                      class="px-2.5 py-1.5 rounded-md bg-surface border border-border text-xs text-text font-mono"
                    />
                    <div class="flex items-center gap-1.5">
                      <input
                        type="number"
                        min="1"
                        max="15"
                        bind:value={consentTtlMins}
                        data-testid="remote-consent-ttl-input"
                        class="w-16 px-2 py-1.5 rounded-md bg-surface border border-border text-xs text-text font-mono"
                      />
                      <button
                        type="button"
                        class="gp-btn flex-1"
                        data-size="sm"
                        disabled={busy}
                        data-testid="remote-grant-consent-btn"
                        onclick={handleGrantConsent}
                      >
                        Grant
                      </button>
                    </div>
                  </div>
                {/if}

                {#if activeStatus.active_pty_consents.length > 0}
                  <div class="flex flex-col gap-1.5 mt-1">
                    {#each activeStatus.active_pty_consents as lease (lease.token_id)}
                      <div
                        class="px-3 py-1.5 rounded-md border border-border bg-surface flex items-center justify-between gap-2 text-xs"
                        data-testid="remote-consent-row-{lease.token_id}"
                      >
                        <span class="font-mono truncate">
                          {lease.session_id} &larr; {lease.mobile_device_id}
                        </span>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          disabled={busy}
                          data-testid="remote-revoke-consent-{lease.token_id}"
                          onclick={() => handleRevokeConsent(lease.token_id)}
                        >
                          Revoke
                        </button>
                      </div>
                    {/each}
                  </div>
                {:else}
                  <p class="text-micro text-textMuted">
                    No active PTY input leases. Mobile sessions are strictly read-only until granted here.
                  </p>
                {/if}
              </div>
            </div>
          {/if}
        {/if}
      </div>

      <!-- Footer -->
      <div class="px-5 py-3 border-t border-border bg-surfaceHover/25 flex items-center justify-between gap-2">
        {#if activeStatus?.platform_supported}
          <div class="flex items-center gap-2">
            {#if step > 1}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => (step = (step - 1) as WizardStep)}
              >
                Back
              </button>
            {/if}
            {#if step < 3}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => (step = (step + 1) as WizardStep)}
              >
                Next
              </button>
            {/if}
          </div>
        {:else}
          <div></div>
        {/if}
        <button type="button" class="gp-btn" data-size="sm" onclick={onClose}>Done</button>
      </div>
    </div>
  </div>
{/if}
