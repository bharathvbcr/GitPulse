<script lang="ts">
  import { untrack } from "svelte";
  import {
    Cloud,
    Cpu,
    Download,
    HardDrive,
    Play,
    Plus,
    RefreshCw,
    RotateCcw,
    Server,
    ShieldCheck,
    Square,
    Trash2,
    Wrench,
  } from "@lucide/svelte";
  import Skeleton from "../Skeleton.svelte";
  import RunnerApprovals from "./RunnerApprovals.svelte";
  import RunnerProbeFindings from "./RunnerProbeFindings.svelte";
  import BringBackReview from "./BringBackReview.svelte";
  import UngatedChip from "./UngatedChip.svelte";
  import {
    VM_SIZES,
    RUNNER_LAUNCHERS,
    RUNNER_PERMISSION_MODES,
    formatCentsUsd,
    formatRunnerBytes,
    parseHourlyEstimateCents,
    parseWholeNumber,
    startSigninChoices,
    type CloudVmView,
    type RunnerLauncher,
    type RunnerPermissionMode,
  } from "../../runners/client";
  import { runnersStore } from "../../runners/runnersStore.svelte";
  import { currentRepoPath } from "../../stores/repoStore";

  let { active = true }: { active?: boolean } = $props();

  // Add runner form
  let newAlias = $state("");
  let newLabel = $state("");
  let newHostKey = $state("");

  // Start session form
  let startRunnerId = $state("");
  let startLauncher = $state<RunnerLauncher>("claude");
  let startMode = $state<RunnerPermissionMode>("ask");
  let startPrompt = $state("");
  /** A named sign-in account for this start; blank uses the host's own setting. */
  let startAccount = $state("");

  // Provision VM form
  let vmAlias = $state("");
  let vmLabel = $state("");
  let vmSize = $state<(typeof VM_SIZES)[number]>("medium");
  let vmRegion = $state("us-east-1");
  let vmIdleSeconds = $state("3600");
  // Only used when the configured instance type is one Waylode has no price for.
  // `<input type="number">` binds a number, or null once cleared.
  let vmHourlyCents = $state<string | number | null>("");
  let teardownConfirmId = $state<string | null>(null);

  const sessionSlice = $derived(runnersStore.getSessionsSlice($currentRepoPath));
  const sessions = $derived(sessionSlice.sessions);
  const lastBringBack = $derived(sessionSlice.lastBringBack);
  /** The accounts this start can pick from; empty hides the picker. */
  const startChoices = $derived(startSigninChoices(runnersStore.approvals, startRunnerId, startLauncher));

  $effect(() => {
    if (!active) return;
    untrack(() => {
      void runnersStore.refreshGlobal();
    });
  });

  $effect(() => {
    if (!active) return;
    const repo = $currentRepoPath;
    untrack(() => {
      void runnersStore.refreshSessions(repo);
    });
  });

  $effect(() => {
    if (!startRunnerId && runnersStore.runners[0]) {
      startRunnerId = runnersStore.runners[0].id;
    }
  });

  async function handleAddRunner(event: SubmitEvent) {
    event.preventDefault();
    const added = await runnersStore.addRunner(newAlias, newLabel, newHostKey);
    if (added) {
      if (!startRunnerId) startRunnerId = added.id;
      newAlias = "";
      newLabel = "";
      newHostKey = "";
    }
  }

  async function handleRemoveRunner(runnerId: string) {
    const removed = await runnersStore.removeRunner(runnerId);
    if (removed && startRunnerId === runnerId) {
      startRunnerId = runnersStore.runners[0]?.id ?? "";
    }
  }

  async function handleStartSession(event: SubmitEvent) {
    event.preventDefault();
    const repo = sessionSlice.repoPath ?? $currentRepoPath;
    const started = await runnersStore.startSession({
      repoPath: repo,
      runnerId: startRunnerId,
      launcher: startLauncher,
      permissionMode: startMode,
      prompt: startPrompt,
      // Only a name the picker still offers: one picked before the runner,
      // launcher or switch changed, or since removed, is not sent.
      signinAccount: startChoices.includes(startAccount) ? startAccount : null,
    });
    if (started) {
      startPrompt = "";
    }
  }

  async function handleSaveCloudConfig(event: SubmitEvent) {
    event.preventDefault();
    await runnersStore.saveCloudConfig();
  }

  async function handleProvisionVm(event: SubmitEvent) {
    event.preventDefault();
    const idle = parseWholeNumber(vmIdleSeconds, "an idle time in seconds", 60);
    // Blank is allowed: Waylode prices the sizes it knows. A typed value must be a real one.
    const estimate = parseHourlyEstimateCents(vmHourlyCents);
    if (!idle.ok || !estimate.ok) {
      runnersStore.setError(
        (!idle.ok ? idle.error : !estimate.ok ? estimate.error : "") || "Check the VM settings.",
      );
      return;
    }
    const created = await runnersStore.provisionVm(
      {
        alias: vmAlias.trim(),
        label: vmLabel.trim(),
        kind: "aws-ec2",
        size: vmSize,
        region: vmRegion.trim() || runnersStore.draftCloudConfig.region.trim() || "us-east-1",
        idle_destroy_after_s: idle.value,
        estimated_hourly_cents: estimate.value,
      },
      sessionSlice.repoPath ?? $currentRepoPath,
    );
    if (created) {
      vmAlias = "";
      vmLabel = "";
    }
  }

  async function handleTeardownVm(vm: CloudVmView, confirmed: boolean) {
    if ((vm.live_sessions > 0 || vm.not_brought_back > 0) && !confirmed) {
      teardownConfirmId = vm.id;
      return;
    }
    const done = await runnersStore.teardownVm(
      vm.id,
      confirmed,
      sessionSlice.repoPath ?? $currentRepoPath,
    );
    if (done) {
      teardownConfirmId = null;
    }
  }
</script>

<section class="gp-card p-4 flex flex-col gap-4" data-testid="runners-panel" aria-label="Remote SSH Runners and Cloud VMs">
  <header class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2 min-w-0">
      <Server size={15} class="text-accent shrink-0" />
      <div>
        <div class="flex items-center gap-2">
          <h3 class="text-xs font-semibold text-textPrimary">Remote SSH Runners &amp; Cloud VMs</h3>
          {#if runnersStore.syncing && runnersStore.globalLoaded}
            <span class="gp-chip" data-tone="neutral" data-testid="runners-syncing-badge">Syncing…</span>
          {/if}
        </div>
        <p class="text-micro text-textMuted">
          Your own hosts and your own AWS account. No Waylode account, no relay; host keys are pinned.
        </p>
      </div>
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={runnersStore.loading || runnersStore.syncing}
      onclick={() => void runnersStore.refreshAll($currentRepoPath, { force: true })}
      data-testid="runners-refresh"
    >
      <RefreshCw size={11} class={runnersStore.loading || runnersStore.syncing ? "animate-spin" : ""} />
      <span>Refresh</span>
    </button>
  </header>

  {#if runnersStore.status}
    <div class="flex flex-wrap items-center gap-2 text-micro text-textMuted" data-testid="runners-status-strip">
      <span class="gp-chip" data-tone={runnersStore.status.primary ? "ok" : "warn"}>
        <ShieldCheck size={10} /> Primary ({runnersStore.status.build})
      </span>
      <span class="gp-chip" data-tone={runnersStore.status.platform_supported ? "neutral" : "warn"}>
        {runnersStore.status.platform_supported ? "SSH transport supported" : "SSH transport unsupported on this OS"}
      </span>
      <span class="gp-chip" data-tone={runnersStore.status.multiplexing ? "ok" : "neutral"} title={runnersStore.status.multiplexing_note ?? undefined}>
        Multiplexing: {runnersStore.status.multiplexing ? "on" : "off"}
      </span>
      {#if runnersStore.status.problem || runnersStore.status.kill_switch_problem}
        <span class="gp-chip" data-tone="danger">{runnersStore.status.problem ?? runnersStore.status.kill_switch_problem}</span>
      {/if}
    </div>
  {/if}

  {#if runnersStore.error}
    <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="runners-error">{runnersStore.error}</div>
  {/if}
  {#if runnersStore.notice}
    <div class="gp-notice text-meta" data-tone="ok" role="status" data-testid="runners-notice">{runnersStore.notice}</div>
  {/if}

  <div class="grid grid-cols-1 lg:grid-cols-2 gap-4">
    <!-- Left column: SSH Runners + Add + Launch -->
    <div class="flex flex-col gap-3">
      <h4 class="gp-label flex items-center gap-1.5">
        <Server size={12} />
        <span>BYOK SSH Runners ({runnersStore.runners.length})</span>
      </h4>

      <form class="gp-card p-3 flex flex-col gap-2 bg-background/60" onsubmit={handleAddRunner}>
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
          <input
            type="text"
            class="gp-field"
            placeholder="SSH Host alias (e.g. devbox)"
            bind:value={newAlias}
            aria-label="SSH Host alias"
            data-testid="runner-alias-input"
          />
          <input
            type="text"
            class="gp-field"
            placeholder="Label (optional)"
            bind:value={newLabel}
            aria-label="Runner label"
          />
        </div>
        <input
          type="text"
          class="gp-field font-mono text-micro"
          placeholder="Pinned host public key (e.g. ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA…)"
          bind:value={newHostKey}
          aria-label="Pinned SSH host public key"
          data-testid="runner-hostkey-input"
        />
        <div class="flex items-center justify-between gap-2">
          <span class="text-micro text-textMuted">Out-of-band host key required (no TOFU).</span>
          <button
            type="submit"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={runnersStore.busyId === "add-runner"}
            data-testid="runner-add-btn"
          >
            <Plus size={11} />
            <span>Add runner</span>
          </button>
        </div>
      </form>

      {#if runnersStore.loading && !runnersStore.globalLoaded}
        <div data-testid="runners-loading-skeleton">
          <Skeleton variant="card" count={2} />
        </div>
      {:else if runnersStore.runners.length === 0}
        <p class="text-meta text-textMuted" data-testid="runners-empty">
          No SSH runners registered yet. Add an <code class="font-mono">~/.ssh/config</code> host alias with a pinned host key above.
        </p>
      {:else}
        <ul class="flex flex-col gap-2">
          {#each runnersStore.runners as runner (runner.id)}
            <li class="gp-card p-2.5 flex flex-col gap-1.5 bg-background/40" data-testid="runner-row">
              <div class="flex items-center justify-between gap-2">
                <div class="min-w-0">
                  <div class="text-xs font-medium text-textPrimary truncate">
                    {runner.label} <span class="text-micro font-mono text-textMuted">({runner.alias})</span>
                  </div>
                  <div class="text-micro text-textMuted font-mono truncate">{runner.target} · {runner.origin}</div>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={runnersStore.busyId === `probe:${runner.id}`}
                    onclick={() => void runnersStore.probeRunner(runner.id)}
                    data-testid="runner-probe-btn"
                  >
                    <Wrench size={11} />
                    <span>Probe</span>
                  </button>
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    data-tone="danger"
                    disabled={runnersStore.busyId === `remove:${runner.id}`}
                    onclick={() => void handleRemoveRunner(runner.id)}
                    aria-label={`Remove runner ${runner.label}`}
                  >
                    <Trash2 size={12} />
                  </button>
                </div>
              </div>
              {#if runner.last_probe}
                <div class="flex flex-wrap items-center gap-1.5 text-micro">
                  <span class="gp-chip" data-tone={runner.last_probe.ready ? "ok" : "warn"}>
                    {runner.last_probe.ready ? "Ready" : "Check failed"}
                  </span>
                  {#if runner.last_probe.os || runner.last_probe.arch}
                    <span class="text-textMuted font-mono">
                      {runner.last_probe.os ?? "?"}/{runner.last_probe.arch ?? "?"}
                    </span>
                  {/if}
                  {#if runner.last_probe.free_bytes !== null}
                    <span class="text-textMuted inline-flex items-center gap-1">
                      <HardDrive size={10} />
                      {formatRunnerBytes(runner.last_probe.free_bytes)} free
                    </span>
                  {/if}
                </div>
                <RunnerProbeFindings probe={runner.last_probe} />
              {/if}
            </li>
          {/each}
        </ul>
      {/if}

      <RunnerApprovals
        list={runnersStore.approvals}
        pending={runnersStore.approvalsPending}
        runners={runnersStore.runners}
        busy={runnersStore.busyId}
        onGrant={runnersStore.grantApproval}
        onRevoke={runnersStore.revokeApproval}
        onToggleSignin={runnersStore.toggleSignin}
        onSaveToken={runnersStore.saveToken}
        onRemoveToken={runnersStore.removeToken}
      />

      <!-- Start Remote Session -->
      <form class="gp-card p-3 flex flex-col gap-2 bg-background/60" onsubmit={handleStartSession}>
        <div class="gp-label">Launch remote session</div>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
          <select class="gp-select" bind:value={startRunnerId} aria-label="Target runner" data-testid="runner-start-select">
            <option value="">Select runner…</option>
            {#each runnersStore.runners as runner (runner.id)}
              <option value={runner.id}>{runner.label} ({runner.alias})</option>
            {/each}
          </select>
          <select class="gp-select" bind:value={startLauncher} aria-label="Remote launcher">
            {#each RUNNER_LAUNCHERS as l (l)}
              <option value={l}>{l}</option>
            {/each}
          </select>
          <select class="gp-select" bind:value={startMode} aria-label="Permission mode">
            {#each RUNNER_PERMISSION_MODES as mode (mode)}
              <option value={mode}>{mode}</option>
            {/each}
          </select>
        </div>
        {#if startChoices.length > 0}
          <select
            class="gp-select"
            bind:value={startAccount}
            aria-label="Claude sign-in account for this session"
            data-testid="runner-start-account"
          >
            <option value="">Sign-in account: the host's setting</option>
            {#each startChoices as name (name)}
              <option value={name}>Sign-in account: {name}</option>
            {/each}
          </select>
        {/if}
        <div class="flex items-center gap-2">
          <input
            type="text"
            class="gp-field flex-1"
            placeholder="Optional initial prompt for remote agent…"
            bind:value={startPrompt}
            aria-label="Remote session prompt"
          />
          <button
            type="submit"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={!startRunnerId || !$currentRepoPath || runnersStore.busyId === "start-session"}
            data-testid="runner-start-btn"
          >
            <Play size={11} />
            <span>Start</span>
          </button>
        </div>
      </form>
    </div>

    <!-- Right column: Cloud VMs BYOK AWS + Budget + Sessions -->
    <div class="flex flex-col gap-3">
      <h4 class="gp-label flex items-center gap-1.5">
        <Cloud size={12} />
        <span>Cloud VMs (BYOK AWS)</span>
      </h4>

      {#if runnersStore.budget}
        <div class="gp-card p-3 flex flex-col gap-1.5 bg-background/60" data-testid="cloud-budget-card">
          <div class="flex items-center justify-between text-meta">
            <span class="font-medium text-textPrimary">Committed hourly estimates / cap</span>
            <span class="font-mono text-textMuted">
              {formatCentsUsd(runnersStore.budget.current_spend_cents)} / {runnersStore.budget.cap_set ? formatCentsUsd(runnersStore.budget.monthly_cap_cents) : "not set"}
              ({formatCentsUsd(runnersStore.budget.remaining_cents)} remaining)
            </span>
          </div>
          <div class="text-micro text-textMuted" data-testid="cloud-budget-honesty">
            A sum of one-hour estimates, one added per VM provisioned, from Waylode's price table or the value you typed. It is not AWS billing and does not grow while a VM runs.
          </div>
          {#if runnersStore.savedCloudConfig}
            <div class="text-micro text-textMuted">
              Config: {runnersStore.savedCloudConfig.configured ? `${runnersStore.savedCloudConfig.provider} · ${runnersStore.savedCloudConfig.region} · profile "${runnersStore.savedCloudConfig.profile}"` : "cloud-vms.json not configured yet"}
            </div>
          {/if}
        </div>
      {/if}

      <form class="gp-card p-3 flex flex-col gap-2 bg-background/60" onsubmit={handleSaveCloudConfig}>
        <div class="gp-label">BYOK AWS Config (<code class="font-mono">cloud-vms.json</code>)</div>
        {#if runnersStore.hasRemoteConfigUpdate}
          <div
            class="gp-notice text-micro flex items-center justify-between gap-2 flex-wrap"
            data-tone="warn"
            role="status"
            data-testid="cloud-config-conflict-banner"
          >
            <span>Saved Cloud VM config changed in the background while you were editing.</span>
            <div class="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => runnersStore.discardDraftCloudConfig()}
                data-testid="cloud-config-discard-btn"
              >
                Discard
              </button>
              <button
                type="submit"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={runnersStore.busyId === "save-cloud-cfg"}
                data-testid="cloud-config-conflict-save-btn"
              >
                Save
              </button>
            </div>
          </div>
        {/if}
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
          <input
            type="text"
            class="gp-field"
            placeholder="AWS CLI profile (no keys)"
            value={runnersStore.draftCloudConfig.profile}
            oninput={(e) => runnersStore.updateDraftCloudConfig({ profile: e.currentTarget.value })}
            aria-label="AWS CLI profile"
            data-testid="cloud-profile-input"
          />
          <input
            type="text"
            class="gp-field"
            placeholder="Region (us-east-1)"
            value={runnersStore.draftCloudConfig.region}
            oninput={(e) => runnersStore.updateDraftCloudConfig({ region: e.currentTarget.value })}
            aria-label="AWS region"
          />
          <input
            type="text"
            class="gp-field"
            placeholder="Owner tag"
            value={runnersStore.draftCloudConfig.ownerTag}
            oninput={(e) => runnersStore.updateDraftCloudConfig({ ownerTag: e.currentTarget.value })}
            aria-label="Owner tag"
          />
        </div>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
          <input
            type="text"
            class="gp-field"
            placeholder="Instance type (t3.large)"
            value={runnersStore.draftCloudConfig.instanceType}
            oninput={(e) => runnersStore.updateDraftCloudConfig({ instanceType: e.currentTarget.value })}
            aria-label="Instance type"
          />
          <input
            type="number"
            min="1"
            class="gp-field"
            placeholder="Monthly cap ($)"
            value={runnersStore.draftCloudConfig.budgetCapDollars}
            oninput={(e) => runnersStore.updateDraftCloudConfig({ budgetCapDollars: e.currentTarget.value })}
            aria-label="Monthly budget cap USD"
          />
          <input
            type="number"
            min="60"
            class="gp-field"
            placeholder="Idle TTL (s)"
            value={runnersStore.draftCloudConfig.idleSeconds}
            oninput={(e) => runnersStore.updateDraftCloudConfig({ idleSeconds: e.currentTarget.value })}
            aria-label="Idle destroy seconds"
          />
        </div>
        <div class="flex justify-end">
          <button type="submit" class="gp-btn" data-size="sm" disabled={runnersStore.busyId === "save-cloud-cfg"} data-testid="cloud-config-save">
            Save Cloud VM config
          </button>
        </div>
      </form>

      <form class="gp-card p-3 flex flex-col gap-2 bg-background/60" onsubmit={handleProvisionVm}>
        <div class="gp-label">Provision Cloud VM</div>
        {#if runnersStore.savedCloudConfig?.instance_type}
          <p class="text-micro text-textMuted" data-testid="vm-instance-override">
            The configured instance type <code class="font-mono">{runnersStore.savedCloudConfig.instance_type}</code> is used for every VM; the size below applies only when none is configured.
          </p>
        {/if}
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
          <input type="text" class="gp-field" placeholder="VM alias" bind:value={vmAlias} aria-label="VM alias" />
          <input type="text" class="gp-field" placeholder="VM label" bind:value={vmLabel} aria-label="VM label" />
          <select class="gp-select" bind:value={vmSize} aria-label="VM size" data-testid="vm-size-select">
            {#each VM_SIZES as size (size)}
              <option value={size}>{size}</option>
            {/each}
          </select>
        </div>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
          <input type="text" class="gp-field" placeholder="Region" bind:value={vmRegion} aria-label="VM region" />
          <input type="number" min="60" class="gp-field" placeholder="Idle TTL (s)" bind:value={vmIdleSeconds} aria-label="VM idle TTL" />
          <input type="number" min="1" class="gp-field" placeholder="Est. ¢/hr (only for an unpriced instance type)" bind:value={vmHourlyCents} aria-label="Estimated hourly cents" />
        </div>
        <div class="flex justify-end">
          <button
            type="submit"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={!vmAlias.trim() || !vmLabel.trim() || runnersStore.busyId === "provision-vm"}
            data-testid="provision-create-btn"
          >
            <Cpu size={11} />
            <span>Provision VM</span>
          </button>
        </div>
      </form>

      {#if runnersStore.budget && runnersStore.budget.vms.length > 0}
        <ul class="flex flex-col gap-2">
          {#each runnersStore.budget.vms as vm (vm.id)}
            <li class="gp-card p-2.5 flex flex-col gap-1.5 bg-background/40" data-testid="cloud-vm-row">
              <div class="flex items-center justify-between gap-2">
                <div class="min-w-0">
                  <div class="text-xs font-medium text-textPrimary truncate">
                    {vm.label} <span class="text-micro font-mono text-textMuted">({vm.resource_id})</span>
                    {#if vm.ungated}<UngatedChip />{/if}
                  </div>
                  <div class="text-micro text-textMuted">
                    {vm.region ?? "?"} · {vm.size ?? "?"} · {vm.hourly_cost_usd}/hr · {vm.live_sessions} live · {vm.not_brought_back} unquarantined
                  </div>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  {#if teardownConfirmId === vm.id}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => void handleTeardownVm(vm, true)}
                      data-testid="vm-confirm-teardown-btn"
                    >
                      Confirm teardown
                    </button>
                    <button type="button" class="gp-btn" data-size="sm" onclick={() => (teardownConfirmId = null)}>
                      Cancel
                    </button>
                  {:else}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={runnersStore.busyId === `teardown:${vm.id}`}
                      onclick={() => void handleTeardownVm(vm, false)}
                      data-testid="vm-teardown-btn"
                    >
                      <Trash2 size={11} />
                      <span>Teardown</span>
                    </button>
                  {/if}
                </div>
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </div>

  <!-- Tracked Runner Sessions -->
  <div class="flex flex-col gap-2">
    <div class="flex items-center gap-2">
      <h4 class="gp-label">Remote Sessions ({sessions.length})</h4>
      {#if sessionSlice.syncing && sessionSlice.loaded}
        <span class="gp-chip" data-tone="neutral" data-testid="runner-sessions-syncing-badge">Syncing…</span>
      {/if}
    </div>
    {#if sessionSlice.error}
      <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="runner-sessions-error">{sessionSlice.error}</div>
    {/if}
    {#if sessionSlice.loading && !sessionSlice.loaded}
      <div data-testid="runner-sessions-loading-skeleton">
        <Skeleton variant="card" count={2} />
      </div>
    {:else if sessions.length === 0}
      <p class="text-meta text-textMuted">No tracked remote runner sessions for this workspace.</p>
    {:else}
      <ul class="flex flex-col gap-1.5">
        {#each sessions as session (session.id)}
          {@const sessionRepo = session.repo_path || sessionSlice.repoPath}
          <li class="gp-card p-2.5 flex items-center justify-between gap-2 flex-wrap bg-background/40" data-testid="runner-session-row">
            <div class="min-w-0">
              <div class="text-xs font-medium text-textPrimary">
                {session.runner_label} · {session.launcher}
                <span class="gp-chip ml-1" data-tone={session.state === "active" ? "ok" : "neutral"}>{session.state}</span>
                {#if session.ungated}<UngatedChip />{/if}
                {#if session.brought_back}
                  <span class="gp-chip ml-1" data-tone="ok">Brought back</span>
                {/if}
              </div>
              <div class="text-micro text-textMuted font-mono truncate">
                {session.id} · {session.liveness} · HEAD {session.head.slice(0, 8)}
              </div>
            </div>
            <div class="flex items-center gap-1 shrink-0">
              <button type="button" class="gp-btn" data-size="sm" onclick={() => void runnersStore.reconnectSession(session.id)} disabled={runnersStore.busyId === `reconnect:${session.id}`}>
                <RotateCcw size={11} />
                <span>Reconnect</span>
              </button>
              <button type="button" class="gp-btn" data-size="sm" onclick={() => void runnersStore.stopSession(sessionRepo, session.id)} disabled={runnersStore.busyId === `stop:${session.id}`}>
                <Square size={11} />
                <span>Stop</span>
              </button>
              <button type="button" class="gp-btn" data-size="sm" onclick={() => void runnersStore.bringBackSession(sessionRepo, session.id)} disabled={runnersStore.busyId === `bringback:${session.id}`}>
                <Download size={11} />
                <span>Bring back</span>
              </button>
              <button type="button" class="gp-btn" data-size="sm" onclick={() => void runnersStore.cleanupSession(sessionRepo, session.id)} disabled={runnersStore.busyId === `cleanup:${session.id}`}>
                <Trash2 size={11} />
                <span>Cleanup</span>
              </button>
            </div>
          </li>
        {/each}
      </ul>
    {/if}
  </div>

  {#if lastBringBack}
    <BringBackReview review={lastBringBack} />
  {/if}
</section>
