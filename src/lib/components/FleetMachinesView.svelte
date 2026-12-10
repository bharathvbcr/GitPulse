<script module lang="ts">
  export interface MachineSelectionInput {
    selectedId: string;
    initialRunnerId: string | null;
    lastAppliedInitialRunnerId: string | null;
    runners: readonly { id: string }[];
  }

  export interface MachineSelectionResult {
    selectedId: string;
    lastAppliedInitialRunnerId: string | null;
  }

  /**
   * Resolves the active machine selection without snapping back to `initialRunnerId`
   * after it has already been applied once for that `initialRunnerId` value.
   */
  export function resolveMachineSelection(input: MachineSelectionInput): MachineSelectionResult {
    const { selectedId, initialRunnerId, lastAppliedInitialRunnerId, runners } = input;
    if (!initialRunnerId) {
      const nextSelected =
        selectedId !== "local" && !runners.some((r) => r.id === selectedId)
          ? (runners[0]?.id ?? "local")
          : selectedId;
      return { selectedId: nextSelected, lastAppliedInitialRunnerId: null };
    }
    if (
      initialRunnerId !== lastAppliedInitialRunnerId &&
      runners.some((r) => r.id === initialRunnerId)
    ) {
      return { selectedId: initialRunnerId, lastAppliedInitialRunnerId: initialRunnerId };
    }
    if (selectedId !== "local" && !runners.some((r) => r.id === selectedId)) {
      return {
        selectedId: runners[0]?.id ?? "local",
        lastAppliedInitialRunnerId,
      };
    }
    return { selectedId, lastAppliedInitialRunnerId };
  }
</script>

<script lang="ts">
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    CircleAlert,
    Cloud,
    Download,
    Laptop,
    Monitor,
    Play,
    Plus,
    RefreshCw,
    Server,
    ShieldAlert,
    ShieldCheck,
    Square,
    Terminal,
    Trash2,
  } from "@lucide/svelte";
  import RunnerApprovals from "./runners/RunnerApprovals.svelte";
  import RunnerProbeFindings from "./runners/RunnerProbeFindings.svelte";
  import BringBackReview from "./runners/BringBackReview.svelte";
  import {
    VM_SIZES,
    bringBackRunnerSession,
    formatCentsUsd,
    grantRunnerApproval,
    listRunnerApprovals,
    parseBudgetCapCents,
    parseHourlyEstimateCents,
    parseWholeNumber,
    removeRunnerMacSigninToken,
    revokeRunnerApproval,
    saveRunnerMacSigninToken,
    setRunnerMacSignin,
    startSigninChoices,
    type ApprovalList,
    type ApprovalTier,
    type CloudVmsConfigInput,
    type CloudVmsConfigView,
    type ProvisionBudgetView,
    type RunnerProbe,
    type RunnerSession,
    type RunnerStatus,
    type RunnerView,
    type SnapshotReview,
  } from "../runners/client";
  import {
    checkLabel,
    checkStatusText,
    describeRunners,
    isSshCode,
    livenessText,
    provisionApi,
    refusalCode,
    runnerApi,
    runnerHint,
    sessionStateText,
    stopText,
  } from "../runners/runners";
  import {
    RUNNER_LAUNCHERS,
    RUNNER_MODES,
    ungatedNotice,
    type RunnerLauncher,
    type RunnerMode,
  } from "../runners/tab";
  import { get } from "svelte/store";
  import { interfaceStore } from "../stores/interfaceStore";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { terminalLaunchRequests } from "../terminal/launchRequests";
  import { displayName } from "../repos/paths";
  import { formatError } from "../ui/formatError";

  let {
    active = true,
    initialRunnerId = null,
  }: {
    active?: boolean;
    initialRunnerId?: string | null;
  } = $props();

  let status = $state<RunnerStatus | null>(null);
  let runners = $state<RunnerView[]>([]);
  let sessions = $state<RunnerSession[]>([]);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let selectedId = $state<string>("local");
  let lastAppliedInitialRunnerId: string | null = null;

  let addOpen = $state(false);
  let aliasInput = $state("");
  let labelInput = $state("");
  let hostKeyInput = $state("");
  let adding = $state(false);
  let addError = $state<string | null>(null);
  let addErrorCode = $state<string | null>(null);
  let addHint = $state<string | null>(null);

  let probingId = $state<string | null>(null);
  let repinningId = $state<string | null>(null);
  let probeErrors = $state<Record<string, { message: string; code: string | null; hint: string | null }>>({});
  let removingId = $state<string | null>(null);
  let sessionBusy = $state<Record<string, string>>({});
  let sessionNotices = $state<Record<string, { text: string; warn: boolean }>>({});
  let lastBringBack = $state<SnapshotReview | null>(null);

  let approvals = $state<ApprovalList | null>(null);
  // True until the first approvals read settles, so "couldn't be read" is never shown for "not read yet".
  let approvalsPending = $state(true);
  let approvalBusy = $state<string | null>(null);
  let approvalError = $state<string | null>(null);
  let approvalNotice = $state<string | null>(null);

  let chosenRepo = $state("");
  let handoffLauncher = $state<RunnerLauncher>("claude");
  let handoffMode = $state<RunnerMode>("ask");
  let handoffPrompt = $state("");
  /** A named sign-in account for this start; blank uses the host's own setting. */
  let handoffAccount = $state("");
  let starting = $state(false);
  let startError = $state<string | null>(null);
  let openRepos = $state<Array<{ path: string; label: string }>>(
    untrack(() => get(repoStore).openTabs.map((tab) => ({ path: tab.path, label: displayName(tab.path) }))),
  );

  const sshRunners = $derived(runners.filter((r) => r.origin === "user"));

  let provisionBudget = $state<ProvisionBudgetView | null>(null);
  let cloudConfig = $state<CloudVmsConfigView | null>(null);
  let budgetCapDollars = $state("50");
  let cfgRegion = $state("us-east-1");
  let cfgProfile = $state("");
  let cfgOwnerTag = $state("solo");
  let cfgInstanceType = $state("t3.large");
  let cfgIdleSeconds = $state("3600");
  let savingCloudConfig = $state(false);
  let cloudConfigNotice = $state<string | null>(null);
  let provisionError = $state<string | null>(null);
  let provisionAlias = $state("");
  let provisionLabel = $state("");
  let provisionRegion = $state("us-east-1");
  let provisionSize = $state<(typeof VM_SIZES)[number]>("medium");
  let provisionIdleSeconds = $state("3600");
  // `<input type="number">` binds a number, or null once cleared.
  let vmHourlyCents = $state<string | number | null>("");
  let provisioning = $state(false);
  let teardownBusyId = $state<string | null>(null);
  let confirmTeardownId = $state<string | null>(null);
  let teardownWarning = $state<string | null>(null);

  const statusView = $derived(status ? describeRunners(status, runners.length) : null);
  const selectedRunner = $derived(runners.find((r) => r.id === selectedId) ?? null);
  const startChoices = $derived(
    selectedRunner ? startSigninChoices(approvals, selectedRunner.id, handoffLauncher) : [],
  );
  const effectiveRepo = $derived(
    chosenRepo && openRepos.some((repo) => repo.path === chosenRepo)
      ? chosenRepo
      : $currentRepoPath && openRepos.some((repo) => repo.path === $currentRepoPath)
        ? $currentRepoPath
        : openRepos[0]?.path ?? "",
  );
  const selectedSessions = $derived(
    selectedRunner ? sessions.filter((s) => s.runner_id === selectedRunner.id) : sessions,
  );

  $effect(() => {
    const cur = untrack(() => ({
      selectedId,
      lastAppliedInitialRunnerId,
    }));
    const resolved = resolveMachineSelection({
      ...cur,
      initialRunnerId,
      runners,
    });
    selectedId = resolved.selectedId;
    lastAppliedInitialRunnerId = resolved.lastAppliedInitialRunnerId;
  });

  $effect(() => {
    if (!active) return;
    untrack(() => {
      void loadAll();
    });
  });

  async function loadProvisionStatus() {
    provisionError = null;
    try {
      const [nextBudget, nextCfg] = await Promise.all([
        provisionApi.status(),
        provisionApi.getCloudVmsConfig().catch(() => null),
      ]);
      provisionBudget = nextBudget;
      cloudConfig = nextCfg;
      if (nextCfg) {
        cfgRegion = nextCfg.region || "us-east-1";
        cfgProfile = nextCfg.profile || "";
        cfgOwnerTag = nextCfg.owner_tag || "solo";
        cfgInstanceType = nextCfg.instance_type ?? "t3.large";
        cfgIdleSeconds = String(nextCfg.idle_destroy_after_s ?? 3600);
        budgetCapDollars = String(
          Math.round((nextCfg.monthly_budget_cap_cents || nextBudget.monthly_cap_cents || 5000) / 100),
        );
      }
    } catch (cause) {
      provisionBudget = null;
      provisionError = formatError(cause);
    }
  }

  async function saveCloudConfig(event: SubmitEvent) {
    event.preventDefault();
    if (savingCloudConfig) return;
    const cap = parseBudgetCapCents(budgetCapDollars);
    const idle = parseWholeNumber(cfgIdleSeconds, "an idle time in seconds", 60);
    if (!cap.ok || !idle.ok) {
      provisionError = (!cap.ok ? cap.error : !idle.ok ? idle.error : "") || "Check the cloud settings.";
      cloudConfigNotice = null;
      return;
    }
    const capCents = cap.value;
    const input: CloudVmsConfigInput = {
      provider: "aws",
      region: cfgRegion.trim() || "us-east-1",
      profile: cfgProfile.trim(),
      owner_tag: cfgOwnerTag.trim() || "solo",
      monthly_budget_cap_cents: capCents,
      instance_type: cfgInstanceType.trim() || undefined,
      idle_destroy_after_s: idle.value,
    };
    savingCloudConfig = true;
    provisionError = null;
    cloudConfigNotice = null;
    try {
      cloudConfig = await provisionApi.saveCloudVmsConfig(input);
      provisionBudget = await provisionApi.setBudget(capCents);
      cloudConfigNotice = `Saved BYOK AWS cloud-vms.json (${cloudConfig.region}, cap ${formatCentsUsd(capCents)}/mo).`;
      toastStore.success(cloudConfigNotice);
    } catch (cause) {
      provisionError = formatError(cause);
    } finally {
      savingCloudConfig = false;
    }
  }

  async function createCloudVm(event: SubmitEvent) {
    event.preventDefault();
    if (provisioning || !provisionBudget?.cap_set) return;
    const alias = provisionAlias.trim();
    const label = provisionLabel.trim() || alias;
    if (!alias) {
      provisionError = "Enter a Cloud VM host alias.";
      return;
    }
    const idle = parseWholeNumber(provisionIdleSeconds, "an idle time in seconds", 60);
    // Blank is allowed: Waylode prices the sizes it knows. A typed value must be a real one.
    const estimate = parseHourlyEstimateCents(vmHourlyCents);
    if (!idle.ok || !estimate.ok) {
      provisionError = (!idle.ok ? idle.error : !estimate.ok ? estimate.error : "") || "Check the VM settings.";
      return;
    }
    provisioning = true;
    provisionError = null;
    try {
      await provisionApi.create({
        alias,
        label,
        kind: "aws-ec2",
        size: provisionSize,
        region: provisionRegion.trim() || cfgRegion.trim() || "us-east-1",
        idle_destroy_after_s: idle.value,
        estimated_hourly_cents: estimate.value,
      });
      provisionAlias = "";
      provisionLabel = "";
      await loadAll();
    } catch (cause) {
      provisionError = formatError(cause);
    } finally {
      provisioning = false;
    }
  }

  async function teardownCloudVm(vmId: string, confirmed = false) {
    if (teardownBusyId) return;
    teardownBusyId = vmId;
    if (!confirmed) {
      teardownWarning = null;
    }
    try {
      const outcome = await provisionApi.teardown(vmId, confirmed);
      confirmTeardownId = null;
      teardownWarning = null;
      toastStore.info(`Cloud VM teardown ${outcome.result}.`);
      await loadAll();
    } catch (cause) {
      const code = refusalCode(cause);
      if (!confirmed && code === "session_running") {
        confirmTeardownId = vmId;
        teardownWarning = formatError(cause);
      } else if (code !== "declined") {
        provisionError = formatError(cause);
      }
    } finally {
      teardownBusyId = null;
    }
  }

  async function loadAll() {
    if (loading) return;
    loading = true;
    loadError = null;
    openRepos = get(repoStore).openTabs.map((tab) => ({ path: tab.path, label: displayName(tab.path) }));
    try {
      const nextStatus = await runnerApi.status();
      status = nextStatus;
      if (describeRunners(nextStatus, null).kind !== "ready") {
        runners = [];
        sessions = [];
      } else {
        const [nextRunners, nextSessions] = await Promise.all([
          runnerApi.list(),
          runnerApi.sessions(null),
        ]);
        runners = nextRunners;
        sessions = nextSessions;
        const resolved = resolveMachineSelection({
          selectedId,
          initialRunnerId,
          lastAppliedInitialRunnerId,
          runners: nextRunners,
        });
        selectedId = resolved.selectedId;
        lastAppliedInitialRunnerId = resolved.lastAppliedInitialRunnerId;
      }
      await loadProvisionStatus();
    } catch (cause) {
      loadError = formatError(cause);
    } finally {
      loading = false;
    }
    // After the rest has rendered: the approvals read asks ssh about every approved host.
    void refreshApprovals();
  }

  async function refreshApprovals() {
    // A failed read shows "could not be read", never an empty list.
    approvals = await listRunnerApprovals().catch(() => null);
    approvalsPending = false;
  }

  async function approvalAction(id: string, run: () => Promise<unknown>, done: string) {
    approvalBusy = id;
    approvalError = null;
    approvalNotice = null;
    try {
      await run();
      approvalNotice = done;
    } catch (err) {
      approvalError = formatError(err);
    } finally {
      approvalBusy = null;
      await refreshApprovals();
    }
  }

  const handleGrant = (runnerId: string, tier: ApprovalTier, remotePath: string | null) =>
    approvalAction(
      "approval-grant",
      () => grantRunnerApproval(runnerId, tier, remotePath),
      "Approved. The Mac confirmed it.",
    );
  const handleRevoke = (approvalId: string) =>
    approvalAction(`revoke:${approvalId}`, () => revokeRunnerApproval(approvalId), "Approval revoked.");
  const accountLabel = (account: string | null) => (account ? `the '${account}' account` : "the unnamed token");
  const handleToggleSignin = (approvalId: string, enabled: boolean, account: string | null) =>
    approvalAction(
      `signin:${approvalId}`,
      () => setRunnerMacSignin(approvalId, enabled, account),
      enabled
        ? `This host now uses your Mac's Claude sign-in (${accountLabel(account)}).`
        : "This host no longer uses your Mac's Claude sign-in.",
    );
  // The notice never carries the token, and a failed save's message comes from the backend, which redacts it.
  const handleSaveToken = (token: string, account: string | null) =>
    approvalAction(
      "token-save",
      () => saveRunnerMacSigninToken(token, account),
      `Sign-in token for ${accountLabel(account)} saved in the Keychain.`,
    );
  const handleRemoveToken = (account: string | null) =>
    approvalAction(
      `token-remove:${account ?? ""}`,
      () => removeRunnerMacSigninToken(account),
      `Sign-in token for ${accountLabel(account)} removed from the Keychain.`,
    );

  async function addRunner(event: SubmitEvent) {
    event.preventDefault();
    if (adding) return;
    const alias = aliasInput.trim();
    if (!alias) {
      addError = "Enter an SSH host alias from ~/.ssh/config.";
      return;
    }
    adding = true;
    addError = null;
    addErrorCode = null;
    addHint = null;
    try {
      const created = await runnerApi.add(
        alias,
        labelInput.trim() || null,
        hostKeyInput.trim() || null,
      );
      runners = [...runners, created];
      selectedId = created.id;
      aliasInput = "";
      labelInput = "";
      hostKeyInput = "";
      addOpen = false;
      toastStore.success(`Added SSH runner ${created.label}.`);
      await loadAll();
    } catch (cause) {
      const code = refusalCode(cause);
      if (code === "declined") {
        addError = "Cancelled: no runner was added.";
      } else {
        addErrorCode = code;
        addError = formatError(cause);
        addHint = runnerHint(code);
      }
    } finally {
      adding = false;
    }
  }

  async function probeRunner(runner: RunnerView) {
    if (probingId) return;
    probingId = runner.id;
    const nextErrors = { ...probeErrors };
    delete nextErrors[runner.id];
    probeErrors = nextErrors;
    try {
      const probe: RunnerProbe = await runnerApi.probe(runner.id);
      runners = runners.map((r) => (r.id === runner.id ? { ...r, last_probe: probe } : r));
      if (probe.ready) {
        toastStore.success(`${runner.label} passed all required checks.`);
      } else {
        toastStore.warning(`${runner.label} failed one or more required checks.`);
      }
    } catch (cause) {
      const code = refusalCode(cause);
      probeErrors = {
        ...probeErrors,
        [runner.id]: {
          message: formatError(cause),
          code,
          hint: runnerHint(code),
        },
      };
    } finally {
      probingId = null;
    }
  }

  async function repinRunner(runner: RunnerView) {
    if (repinningId) return;
    repinningId = runner.id;
    const nextErrors = { ...probeErrors };
    delete nextErrors[runner.id];
    probeErrors = nextErrors;
    try {
      const updated = await runnerApi.repin(runner.id);
      runners = runners.map((r) => (r.id === runner.id ? updated : r));
      toastStore.success(`Pinned SSH host key for ${updated.label}.`);
    } catch (cause) {
      const code = refusalCode(cause);
      if (code !== "declined") {
        probeErrors = {
          ...probeErrors,
          [runner.id]: {
            message: formatError(cause),
            code,
            hint: runnerHint(code),
          },
        };
      }
    } finally {
      repinningId = null;
    }
  }

  async function removeRunner(runner: RunnerView) {
    if (removingId) return;
    removingId = runner.id;
    try {
      await runnerApi.remove(runner.id);
      runners = runners.filter((r) => r.id !== runner.id);
      if (selectedId === runner.id) selectedId = runners[0]?.id ?? "local";
      toastStore.info(`Removed ${runner.label}.`);
    } catch (cause) {
      const code = refusalCode(cause);
      if (code !== "declined") {
        toastStore.error(`${formatError(cause)}${runnerHint(code) ? ` ${runnerHint(code)}` : ""}`);
      }
    } finally {
      removingId = null;
    }
  }

  async function openSessionTab(session: RunnerSession) {
    const launcher: RunnerLauncher = session.launcher === "codex" ? "codex" : "claude";
    try {
      await repoStore.openRepo(session.repo_path, { activate: true });
      interfaceStore.setGlobalSurface("repository");
      repoStore.setTerminalOpen(true);
      await terminalLaunchRequests.requestRunner(session.repo_path, {
        kind: "reconnect",
        sessionId: session.id,
        label: session.runner_label,
        launcher,
      });
    } catch (cause) {
      toastStore.error(formatError(cause));
    }
  }

  async function stopSession(session: RunnerSession) {
    sessionBusy = { ...sessionBusy, [session.id]: "Stopping…" };
    try {
      const out = await runnerApi.stop(session.id);
      const summary = stopText(out);
      sessionNotices = { ...sessionNotices, [session.id]: summary };
      await loadAll();
    } catch (cause) {
      sessionNotices = {
        ...sessionNotices,
        [session.id]: { text: formatError(cause), warn: true },
      };
    } finally {
      const next = { ...sessionBusy };
      delete next[session.id];
      sessionBusy = next;
    }
  }

  async function bringBackSession(session: RunnerSession) {
    sessionBusy = { ...sessionBusy, [session.id]: "Bringing work to quarantine…" };
    try {
      const review = await bringBackRunnerSession(session.id);
      lastBringBack = review;
      sessionNotices = {
        ...sessionNotices,
        [session.id]: {
          text: `Brought back ${review.files_total} file(s) to quarantine ref ${review.quarantine_ref}${review.files_truncated ? " (the list shown is partial)" : ""}.`,
          warn: false,
        },
      };
      await loadAll();
    } catch (cause) {
      sessionNotices = {
        ...sessionNotices,
        [session.id]: { text: formatError(cause), warn: true },
      };
    } finally {
      const next = { ...sessionBusy };
      delete next[session.id];
      sessionBusy = next;
    }
  }

  async function cleanupSession(session: RunnerSession) {
    sessionBusy = { ...sessionBusy, [session.id]: "Cleaning up…" };
    try {
      await runnerApi.cleanup(session.id);
      sessions = sessions.filter((s) => s.id !== session.id);
      toastStore.info(`Cleaned up remote files for session ${session.id.slice(0, 8)}.`);
    } catch (cause) {
      const code = refusalCode(cause);
      if (code !== "declined") {
        sessionNotices = {
          ...sessionNotices,
          [session.id]: { text: formatError(cause), warn: true },
        };
      }
    } finally {
      const next = { ...sessionBusy };
      delete next[session.id];
      sessionBusy = next;
    }
  }

  async function startHandoff(event: SubmitEvent) {
    event.preventDefault();
    const targetRepo = effectiveRepo;
    if (!selectedRunner || !targetRepo || starting) return;
    starting = true;
    startError = null;
    try {
      await repoStore.openRepo(targetRepo, { activate: true });
      interfaceStore.setGlobalSurface("repository");
      repoStore.setTerminalOpen(true);
      await terminalLaunchRequests.requestRunner(targetRepo, {
        kind: "start",
        runnerId: selectedRunner.id,
        label: selectedRunner.label,
        launcher: handoffLauncher,
        mode: handoffMode,
        prompt: handoffPrompt.trim() || null,
        // Only a name the picker still offers: one picked before the runner,
        // launcher or switch changed, or since removed, is not sent.
        signinAccount: startChoices.includes(handoffAccount) ? handoffAccount : null,
      });
      handoffPrompt = "";
    } catch (cause) {
      startError = formatError(cause);
    } finally {
      starting = false;
    }
  }

  function formatFree(bytes: number | null): string | null {
    if (bytes === null) return null;
    const gib = bytes / (1024 * 1024 * 1024);
    if (gib >= 1) return `${gib.toFixed(1)} GiB free`;
    const mib = bytes / (1024 * 1024);
    return `${Math.round(mib)} MiB free`;
  }
</script>

<div class="flex-1 min-h-0 flex flex-col lg:flex-row overflow-hidden" data-testid="fleet-machines-view">
  <!-- Left pane: This Mac, SSH runners, Host approvals, Active sessions, Cloud VMs -->
  <div class="flex-1 min-w-0 overflow-y-auto px-4 py-3 flex flex-col gap-4">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div>
        <h2 class="text-xs font-semibold text-textPrimary">Machines & remote runners</h2>
        <p class="text-micro text-textMuted">
          Registered SSH hosts run Claude or Codex without Waylode's command gate or secrets vault.
        </p>
      </div>
      <div class="flex items-center gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={loading}
          onclick={() => void loadAll()}
          data-testid="machines-rescan"
        >
          <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
          <span>Rescan</span>
        </button>
        {#if statusView?.kind === "ready"}
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            onclick={() => { addOpen = !addOpen; addError = null; addHint = null; }}
            data-testid="machines-add-toggle"
          >
            <Plus size={12} />
            <span>Add SSH runner</span>
          </button>
        {/if}
      </div>
    </div>

    {#if status?.kill_switch_problem}
      <div class="gp-notice" data-tone="danger" role="alert" data-testid="machines-kill-switch-warning">
        <ShieldAlert size={13} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
        <div class="min-w-0 flex-1 text-meta">
          <strong>Kill switch unreachable:</strong> {status.kill_switch_problem}
        </div>
      </div>
    {/if}

    {#if statusView && statusView.kind !== "ready"}
      <div class="gp-notice" data-tone="warn" role="status" data-testid="machines-gate-notice">
        <CircleAlert size={13} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
        <div class="min-w-0 flex-1 text-meta">
          <div class="font-medium text-textPrimary">{statusView.headline}</div>
          <p class="text-textMuted mt-0.5">{statusView.detail}</p>
        </div>
      </div>
    {/if}

    {#if loadError}
      <div class="gp-notice border-dashed!" data-tone="unknown" role="alert" data-testid="machines-load-error">
        <AlertTriangle size={13} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
        <div class="min-w-0 flex-1 text-meta">
          <span>{loadError}</span>
        </div>
      </div>
    {/if}

    <!-- This Mac -->
    <section class="flex flex-col gap-2">
      <div class="gp-label">Local workstation</div>
      <button
        type="button"
        class="gp-card text-left p-3 flex items-center gap-3 cursor-pointer transition-colors {selectedId === 'local' ? 'border-accent/65 bg-surfaceHover/60' : 'hover:bg-surfaceHover/40'}"
        onclick={() => (selectedId = "local")}
        data-testid="machine-card-local"
      >
        <div class="w-8 h-8 rounded-lg bg-accent/15 text-accent flex items-center justify-center shrink-0">
          <Laptop size={15} />
        </div>
        <div class="min-w-0 flex-1">
          <div class="flex items-center gap-2">
            <span class="text-xs font-medium text-textPrimary">This Mac</span>
            <span class="gp-chip" data-kind="label" data-tone="ok">local · gated</span>
            <span class="gp-chip" data-kind="label" data-tone="neutral">Vault ready</span>
          </div>
          <p class="text-micro text-textMuted mt-0.5">
            Local terminal and managed runs use the command gate, collision guard, and secrets vault.
          </p>
        </div>
      </button>
    </section>

    <!-- Add SSH runner form -->
    {#if addOpen}
      <form class="gp-card p-3 flex flex-col gap-2.5" onsubmit={addRunner} data-testid="add-runner-form">
        <div class="flex items-center justify-between gap-2">
          <span class="text-xs font-medium text-textPrimary">Register SSH runner</span>
          <span class="text-micro text-textMuted">No TOFU · Explicit key or pre-pinned SSH trusted host required</span>
        </div>
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            SSH host alias (~/.ssh/config)
            <input
              type="text"
              class="gp-field"
              placeholder="e.g. mini"
              bind:value={aliasInput}
              disabled={adding}
              required
              data-testid="add-runner-alias"
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            Display label (optional)
            <input
              type="text"
              class="gp-field"
              placeholder="e.g. Mac mini build box"
              bind:value={labelInput}
              disabled={adding}
              data-testid="add-runner-label"
            />
          </label>
        </div>
        <label class="flex flex-col gap-1 text-micro text-textMuted">
          SSH host public key (optional if already pinned in your SSH trusted hosts file)
          <input
            type="text"
            class="gp-field font-mono"
            placeholder="ssh-ed25519 AAAA…"
            bind:value={hostKeyInput}
            disabled={adding}
            data-testid="add-runner-host-key"
          />
        </label>
        {#if addError}
          <div class="gp-notice border-dashed!" data-tone="unknown" role="alert" data-testid="add-runner-error">
            <AlertTriangle size={12} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
            <div class="min-w-0 flex-1 text-micro">
              <div class="text-textPrimary">{addError}</div>
              {#if addHint}<div class="text-textMuted mt-0.5">{addHint}</div>{/if}
              {#if isSshCode(addErrorCode) && aliasInput.trim()}
                <div class="font-mono text-textMuted mt-1">ssh {aliasInput.trim()}</div>
              {/if}
            </div>
          </div>
        {/if}
        <div class="flex items-center justify-end gap-2">
          <button type="button" class="gp-btn" data-size="sm" disabled={adding} onclick={() => (addOpen = false)}>Cancel</button>
          <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={adding} data-testid="add-runner-submit">
            {adding ? "Probing…" : "Probe & add"}
          </button>
        </div>
      </form>
    {/if}

    <!-- SSH runners list -->
    <section class="flex flex-col gap-2">
      <div class="gp-label">SSH runners ({sshRunners.length})</div>
      {#if sshRunners.length === 0 && statusView?.kind === "ready"}
        <div class="gp-card p-4 text-meta text-textMuted" data-testid="machines-empty-runners">
          No SSH runners registered yet. Add a host alias from your <code class="font-mono">~/.ssh/config</code> to run Claude or Codex remotely.
        </div>
      {/if}
      {#each sshRunners as runner (runner.id)}
        {@const probeErr = probeErrors[runner.id]}
        {@const freeText = formatFree(runner.last_probe?.free_bytes ?? null)}
        <div
          class="gp-card p-3 flex flex-col gap-2.5 {selectedId === runner.id ? 'border-accent/65 bg-surfaceHover/50' : ''}"
          data-testid={`runner-card-${runner.id}`}
        >
          <div class="flex flex-wrap items-start justify-between gap-2">
            <button
              type="button"
              class="min-w-0 flex-1 text-left flex items-start gap-2.5 cursor-pointer"
              onclick={() => (selectedId = runner.id)}
            >
              <div class="w-8 h-8 rounded-lg bg-surfaceHover text-textPrimary flex items-center justify-center shrink-0">
                <Server size={15} />
              </div>
              <div class="min-w-0">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="text-xs font-medium text-textPrimary">{runner.label}</span>
                  <span class="text-micro font-mono text-textMuted">{runner.target}</span>
                  <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="runner-ungated-chip">remote · ungated</span>
                  {#if runner.last_probe}
                    <span class="gp-chip" data-kind="label" data-tone={runner.last_probe.ready ? "ok" : "danger"}>
                      {runner.last_probe.ready ? "Ready" : "Not ready"}
                    </span>
                  {:else}
                    <span class="gp-chip" data-kind="label" data-tone="neutral">Not probed</span>
                  {/if}
                  {#if !runner.host_key_pinned}
                    <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="runner-unpinned-badge">
                      Host key unpinned
                    </span>
                  {/if}
                </div>
                <div class="text-micro text-textMuted mt-0.5 flex flex-wrap items-center gap-x-2">
                  <span>alias <code class="font-mono">{runner.alias}</code></span>
                  {#if runner.last_probe?.os}
                    <span>· {runner.last_probe.os}{runner.last_probe.arch ? `/${runner.last_probe.arch}` : ""}</span>
                  {/if}
                  {#if freeText}<span>· {freeText}</span>{/if}
                  <span>· {runner.sessions} live {runner.sessions === 1 ? "session" : "sessions"}</span>
                </div>
              </div>
            </button>
            <div class="flex items-center gap-1.5 shrink-0">
              {#if !runner.host_key_pinned}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={repinningId === runner.id}
                  onclick={() => void repinRunner(runner)}
                  data-testid={`runner-repin-${runner.id}`}
                >
                  <ShieldCheck size={11} />
                  <span>{repinningId === runner.id ? "Pinning…" : "Re-pin host key"}</span>
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={probingId === runner.id}
                onclick={() => void probeRunner(runner)}
                data-testid={`runner-probe-${runner.id}`}
              >
                <RefreshCw size={11} class={probingId === runner.id ? "animate-spin" : ""} />
                <span>Probe</span>
              </button>
              <button
                type="button"
                class="gp-btn"
                data-variant="danger"
                data-size="sm"
                disabled={removingId === runner.id || runner.sessions > 0}
                title={runner.sessions > 0 ? "Stop active sessions before removing." : "Remove runner"}
                onclick={() => void removeRunner(runner)}
                data-testid={`runner-remove-${runner.id}`}
              >
                <Trash2 size={11} />
                <span>Remove</span>
              </button>
            </div>
          </div>

          {#if probeErr}
            <div class="gp-notice border-dashed!" data-tone="unknown" role="alert" data-testid={`runner-probe-error-${runner.id}`}>
              <AlertTriangle size={12} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
              <div class="min-w-0 flex-1 text-micro">
                <div class="text-textPrimary">{probeErr.message.startsWith("Couldn't check") ? probeErr.message : `Couldn't check ${runner.label}. ${probeErr.message}`}</div>
                {#if probeErr.hint}<div class="text-textMuted mt-0.5">{probeErr.hint}</div>{/if}
                {#if isSshCode(probeErr.code)}
                  <div class="font-mono text-textMuted mt-1">ssh {runner.alias}</div>
                {/if}
              </div>
            </div>
          {/if}

          {#if runner.last_probe}
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-1 pt-2 mt-1">
              {#each runner.last_probe.checks as check (check.id)}
                <div class="flex items-center justify-between gap-2 text-micro py-0.5">
                  <span class="text-textMuted">{checkLabel(check.id)}{check.required ? "" : " (optional)"}</span>
                  <span
                    class={check.status === "pass" ? "text-ok" : check.status === "fail" ? "text-danger" : "text-textMuted"}
                    title={check.detail}
                  >
                    {checkStatusText(check.status)}
                  </span>
                </div>
              {/each}
            </div>
            <RunnerProbeFindings probe={runner.last_probe} />
          {/if}
        </div>
      {/each}
    </section>

    <!-- Host approvals & Mac Claude sign-in -->
    <section class="flex flex-col gap-2" data-testid="machines-approvals-section">
      {#if approvalError}
        <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="machines-approval-error">{approvalError}</div>
      {/if}
      {#if approvalNotice}
        <div class="gp-notice text-meta" data-tone="ok" role="status" data-testid="machines-approval-notice">{approvalNotice}</div>
      {/if}
      <RunnerApprovals
        list={approvals}
        pending={approvalsPending}
        {runners}
        busy={approvalBusy}
        onGrant={handleGrant}
        onRevoke={handleRevoke}
        onToggleSignin={handleToggleSignin}
        onSaveToken={handleSaveToken}
        onRemoveToken={handleRemoveToken}
      />
    </section>

    <!-- Active runner sessions -->
    {#if sessions.length > 0}
      <section class="flex flex-col gap-2">
        <div class="gp-label">Remote sessions ({selectedSessions.length})</div>
        {#each selectedSessions as session (session.id)}
          {@const busyText = sessionBusy[session.id]}
          {@const sNotice = sessionNotices[session.id]}
          {@const stateLine = sessionStateText(session.state)}
          <div class="gp-card p-3 flex flex-col gap-2" data-testid={`runner-session-${session.id}`}>
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div class="min-w-0">
                <div class="flex flex-wrap items-center gap-1.5">
                  <Terminal size={12} class="text-accent shrink-0" />
                  <span class="text-xs font-medium text-textPrimary">{session.launcher} on {session.runner_label}</span>
                  <span class="gp-chip" data-kind="label" data-tone="warn">remote · ungated</span>
                  {#if session.mode}
                    <span class="gp-chip" data-kind="label" data-tone="neutral">{session.mode}</span>
                  {/if}
                </div>
                <div class="text-micro text-textMuted mt-0.5 truncate" title={session.repo_path}>
                  {displayName(session.repo_path)} · {livenessText(session.liveness)}
                  {#if session.brought_back} · Brought back{/if}
                </div>
                {#if stateLine}
                  <div class="text-micro text-textMuted mt-0.5">{stateLine}</div>
                {/if}
              </div>
              <div class="flex flex-wrap items-center gap-1.5 shrink-0">
                {#if session.state !== "ended"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={Boolean(busyText)}
                    onclick={() => void openSessionTab(session)}
                    data-testid={`runner-session-open-${session.id}`}
                  >
                    <Monitor size={11} />
                    <span>Open tab</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={Boolean(busyText)}
                    onclick={() => void stopSession(session)}
                    data-testid={`runner-session-stop-${session.id}`}
                  >
                    <Square size={11} />
                    <span>Stop</span>
                  </button>
                {/if}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={Boolean(busyText)}
                  title="Bring this session's work into local quarantine for review"
                  onclick={() => void bringBackSession(session)}
                  data-testid={`runner-session-bring-back-${session.id}`}
                >
                  <Download size={11} />
                  <span>Bring work to quarantine</span>
                </button>
                {#if session.state === "ended"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="danger"
                    data-size="sm"
                    disabled={Boolean(busyText)}
                    onclick={() => void cleanupSession(session)}
                    data-testid={`runner-session-cleanup-${session.id}`}
                  >
                    <Trash2 size={11} />
                    <span>Cleanup</span>
                  </button>
                {/if}
              </div>
            </div>
            {#if busyText}
              <div class="text-micro text-textMuted" role="status">{busyText}</div>
            {/if}
            {#if sNotice}
              <div class="gp-notice" data-tone={sNotice.warn ? "warn" : "info"} role="status">
                <span class="text-micro">{sNotice.text}</span>
              </div>
            {/if}
          </div>
        {/each}
      </section>
    {/if}

    {#if lastBringBack}
      <BringBackReview review={lastBringBack} />
    {/if}

    <!-- Cloud VMs -->
    <section class="flex flex-col gap-2" data-testid="machines-cloud-vms-section">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <div class="gp-label">Cloud VMs</div>
          <span class="gp-chip" data-kind="label" data-tone="neutral" data-testid="cloud-vms-labs-pill">Free · BYOK</span>
        </div>
        {#if provisionBudget?.cap_set}
          <span class="text-micro text-textMuted" data-testid="cloud-vms-budget-summary">
            Cap ${(provisionBudget.monthly_cap_cents / 100).toFixed(2)}/mo · Spend ${(provisionBudget.current_spend_cents / 100).toFixed(2)}
          </span>
        {/if}
      </div>

      {#if provisionBudget}
        <div class="gp-card p-3 flex flex-col gap-1.5" data-testid="cloud-budget-card">
          <div class="flex items-center justify-between text-meta">
            <span class="font-medium text-textPrimary">Committed hourly estimates / cap</span>
            <span class="font-mono text-textMuted">
              {formatCentsUsd(provisionBudget.current_spend_cents)} / {provisionBudget.cap_set ? formatCentsUsd(provisionBudget.monthly_cap_cents) : "not set"}
              ({formatCentsUsd(provisionBudget.remaining_cents)} remaining)
            </span>
          </div>
          <div class="text-micro text-textMuted" data-testid="cloud-budget-honesty">
            A sum of one-hour estimates, one added per VM provisioned, from Waylode's price table or the value you typed. It is not AWS billing and does not grow while a VM runs.
          </div>
          {#if cloudConfig}
            <div class="text-micro text-textMuted">
              Config: {cloudConfig.configured ? `${cloudConfig.provider} · ${cloudConfig.region} · profile "${cloudConfig.profile}"` : "cloud-vms.json not configured yet"}
            </div>
          {/if}
        </div>
      {/if}

      <form class="gp-card p-3 flex flex-col gap-2" onsubmit={saveCloudConfig} data-testid="cloud-vms-config-form">
        <div class="gp-label">BYOK AWS Config (<code class="font-mono">cloud-vms.json</code>)</div>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
          <input type="text" class="gp-field" placeholder="AWS CLI profile (no keys)" bind:value={cfgProfile} aria-label="AWS CLI profile" data-testid="cloud-profile-input" />
          <input type="text" class="gp-field" placeholder="Region (us-east-1)" bind:value={cfgRegion} aria-label="AWS region" />
          <input type="text" class="gp-field" placeholder="Owner tag" bind:value={cfgOwnerTag} aria-label="Owner tag" />
        </div>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
          <input type="text" class="gp-field" placeholder="Instance type (t3.large)" bind:value={cfgInstanceType} aria-label="Instance type" />
          <input type="number" min="1" class="gp-field" placeholder="Monthly cap ($)" bind:value={budgetCapDollars} aria-label="Monthly budget cap USD" />
          <input type="number" min="60" class="gp-field" placeholder="Idle TTL (s)" bind:value={cfgIdleSeconds} aria-label="Idle destroy seconds" />
        </div>
        <div class="flex justify-end">
          <button type="submit" class="gp-btn" data-size="sm" disabled={savingCloudConfig} data-testid="cloud-config-save">
            {savingCloudConfig ? "Saving…" : "Save Cloud VM config"}
          </button>
        </div>
      </form>

      {#if cloudConfigNotice}
        <div class="gp-notice" data-tone="ok" role="status" data-testid="cloud-vms-config-notice">
          <span class="text-micro">{cloudConfigNotice}</span>
        </div>
      {/if}

      <form
        class="gp-card p-3 flex flex-col gap-2"
        onsubmit={createCloudVm}
        data-testid="cloud-vms-provision-form"
      >
        <div class="gp-label">Provision Cloud VM</div>
        {#if cloudConfig?.instance_type}
          <p class="text-micro text-textMuted" data-testid="vm-instance-override">
            The configured instance type <code class="font-mono">{cloudConfig.instance_type}</code> is used for every VM; the size below applies only when none is configured.
          </p>
        {/if}
        <div class="flex flex-wrap items-end gap-2">
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            VM alias
            <input
              type="text"
              class="gp-field w-36"
              placeholder="e.g. cloud-box-1"
              bind:value={provisionAlias}
              disabled={provisioning || !provisionBudget?.cap_set}
              data-testid="cloud-vm-alias-input"
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            Label
            <input
              type="text"
              class="gp-field w-40"
              placeholder="e.g. Linux sandbox"
              bind:value={provisionLabel}
              disabled={provisioning || !provisionBudget?.cap_set}
              data-testid="cloud-vm-label-input"
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            Size
            <select
              class="gp-select"
              bind:value={provisionSize}
              disabled={provisioning || !provisionBudget?.cap_set}
              aria-label="VM size"
              data-testid="vm-size-select"
            >
              {#each VM_SIZES as size (size)}
                <option value={size}>{size}</option>
              {/each}
            </select>
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            Region
            <input
              type="text"
              class="gp-field w-28"
              bind:value={provisionRegion}
              disabled={provisioning || !provisionBudget?.cap_set}
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            Idle TTL (s)
            <input
              type="number"
              min="60"
              class="gp-field w-24"
              bind:value={provisionIdleSeconds}
              disabled={provisioning || !provisionBudget?.cap_set}
              aria-label="VM idle TTL"
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            Est. ¢/hr
            <input
              type="number"
              min="1"
              class="gp-field w-28"
              placeholder="unpriced only"
              bind:value={vmHourlyCents}
              disabled={provisioning || !provisionBudget?.cap_set}
              aria-label="Estimated hourly cents"
            />
          </label>
          <button
            type="submit"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={provisioning || !provisionBudget?.cap_set}
            data-testid="cloud-vm-provision-submit"
          >
            <Cloud size={12} />
            <span>{provisioning ? "Provisioning…" : "Provision Cloud VM"}</span>
          </button>
        </div>
      </form>

      {#if provisionError}
        <div class="gp-notice" data-tone="warn" role="alert" data-testid="cloud-vms-error">
          <AlertTriangle size={12} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
          <span class="text-micro">{provisionError}</span>
        </div>
      {/if}

      {#if (provisionBudget?.vms.length ?? 0) === 0}
        <div class="gp-card p-3 flex items-center gap-3 text-textMuted" data-testid="machines-cloud-vms-seam">
          <div class="w-8 h-8 rounded-lg bg-surfaceHover flex items-center justify-center shrink-0">
            <Cloud size={15} />
          </div>
          <div class="min-w-0">
            <div class="text-xs font-medium text-textPrimary">Ephemeral cloud sandboxes</div>
            <p class="text-micro text-textMuted">
              No Cloud VMs provisioned yet. Set a monthly budget cap above, then provision a sandbox when a provider adapter is configured.
            </p>
          </div>
        </div>
      {:else}
        {#each provisionBudget?.vms ?? [] as vm (vm.id)}
          <div class="gp-card p-3 flex flex-col gap-2" data-testid={`cloud-vm-row-${vm.id}`}>
            <div class="flex flex-wrap items-center justify-between gap-2">
              <button
                type="button"
                class="min-w-0 flex-1 text-left flex items-center gap-2.5 cursor-pointer"
                onclick={() => (selectedId = vm.id)}
              >
                <div class="w-8 h-8 rounded-lg bg-surfaceHover text-textPrimary flex items-center justify-center shrink-0">
                  <Cloud size={15} />
                </div>
                <div class="min-w-0">
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span class="text-xs font-medium text-textPrimary">{vm.label}</span>
                    <span class="gp-chip" data-kind="label" data-tone="warn">remote · ungated</span>
                    <span class="gp-chip" data-kind="label" data-tone="neutral">{vm.hourly_cost_usd}</span>
                    {#if vm.region}
                      <span class="text-micro text-textMuted">{vm.region}{vm.size ? ` · ${vm.size}` : ""}</span>
                    {/if}
                  </div>
                  <div class="text-micro text-textMuted mt-0.5">
                    {vm.live_sessions} active {vm.live_sessions === 1 ? "session" : "sessions"} · {vm.not_brought_back} unreturned {vm.not_brought_back === 1 ? "tree" : "trees"} · idle TTL {Math.round(vm.idle_destroy_after_s / 60)}m
                  </div>
                </div>
              </button>
              <div class="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="danger"
                  data-size="sm"
                  disabled={teardownBusyId === vm.id}
                  onclick={() => void teardownCloudVm(vm.id, false)}
                  data-testid={`cloud-vm-teardown-${vm.id}`}
                >
                  <Trash2 size={11} />
                  <span>{teardownBusyId === vm.id ? "Tearing down…" : "Teardown"}</span>
                </button>
              </div>
            </div>

            {#if confirmTeardownId === vm.id}
              <div class="gp-notice" data-tone="warn" role="alert" data-testid={`cloud-vm-teardown-confirm-${vm.id}`}>
                <AlertTriangle size={12} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
                <div class="min-w-0 flex-1 text-micro">
                  <div class="text-textPrimary">{teardownWarning ?? "Active session or unreturned work detected."}</div>
                  <div class="flex items-center gap-2 mt-1.5">
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="danger"
                      data-size="sm"
                      disabled={teardownBusyId === vm.id}
                      onclick={() => void teardownCloudVm(vm.id, true)}
                      data-testid={`cloud-vm-teardown-force-${vm.id}`}
                    >
                      Confirm teardown
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => { confirmTeardownId = null; teardownWarning = null; }}
                    >
                      Cancel
                    </button>
                  </div>
                </div>
              </div>
            {/if}
          </div>
        {/each}
      {/if}
    </section>
  </div>

  <!-- Right-hand Inspector: Machine posture & Run handoff -->
  <aside
    class="w-full lg:w-88 shrink-0 bg-surface/50 overflow-y-auto px-4 py-3 flex flex-col gap-3"
    aria-label="Run handoff inspector"
    data-testid="machines-inspector"
  >
    {#if selectedRunner}
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-xs font-semibold text-textPrimary">{selectedRunner.label}</h3>
        <span class="gp-chip" data-kind="label" data-tone="warn">remote · ungated</span>
      </div>
      <div class="gp-card p-3 flex flex-col gap-1.5 text-micro">
        <div class="flex items-center justify-between gap-2">
          <span class="text-textMuted">SSH target</span>
          <span class="font-mono text-textPrimary">{selectedRunner.target}</span>
        </div>
        <div class="flex items-center justify-between gap-2">
          <span class="text-textMuted">Host key</span>
          <span class={selectedRunner.host_key_pinned ? "text-ok" : "text-warn"}>
            {selectedRunner.host_key_pinned ? "Pinned" : "Unpinned — re-pin required"}
          </span>
        </div>
        <div class="flex items-center justify-between gap-2">
          <span class="text-textMuted">Command gate</span>
          <span class="text-warn">Not active remotely</span>
        </div>
        <div class="flex items-center justify-between gap-2">
          <span class="text-textMuted">Secrets vault</span>
          <span class="text-textPrimary" data-testid="inspector-vault-posture">Secrets vault: not available to remote agents</span>
        </div>
      </div>
      <p class="text-micro text-textMuted leading-relaxed">
        {ungatedNotice(selectedRunner.label)} Agents cannot auto-start runs on runners; only explicit user action here or from a task card launches a remote session.
      </p>

      {#if status?.multiplexing_note}
        <div class="gp-notice" data-tone="info">
          <span class="text-micro">{status.multiplexing_note}</span>
        </div>
      {/if}

      <form class="gp-card p-3 flex flex-col gap-2.5" onsubmit={startHandoff} data-testid="runner-handoff-form">
        <div class="gp-label">Run handoff on {selectedRunner.label}</div>
        <label class="flex flex-col gap-1 text-micro text-textMuted">
          Repository
          <select
            class="gp-select"
            value={effectiveRepo}
            onchange={(e) => {
              chosenRepo = e.currentTarget.value;
            }}
            disabled={starting || openRepos.length === 0}
          >
            {#if openRepos.length === 0}
              <option value="">Open a repository first</option>
            {/if}
            {#each openRepos as repo (repo.path)}
              <option value={repo.path}>{repo.label}</option>
            {/each}
          </select>
        </label>
        <div class="grid grid-cols-2 gap-2">
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            Agent
            <select class="gp-select" bind:value={handoffLauncher} disabled={starting}>
              {#each RUNNER_LAUNCHERS as launcher (launcher)}
                <option value={launcher}>{launcher === "claude" ? "Claude Code" : "Codex"}</option>
              {/each}
            </select>
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            Permission mode
            <select class="gp-select" bind:value={handoffMode} disabled={starting}>
              {#each RUNNER_MODES as mode (mode)}
                <option value={mode}>{mode === "inspect" ? "Inspect" : mode === "ask" ? "Ask" : "Edit"}</option>
              {/each}
            </select>
          </label>
        </div>
        {#if startChoices.length > 0}
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            Claude sign-in account
            <select
              class="gp-select"
              bind:value={handoffAccount}
              disabled={starting}
              aria-label="Claude sign-in account for this session"
              data-testid="runner-start-account"
            >
              <option value="">Sign-in account: the host's setting</option>
              {#each startChoices as name (name)}
                <option value={name}>Sign-in account: {name}</option>
              {/each}
            </select>
          </label>
        {/if}
        <label class="flex flex-col gap-1 text-micro text-textMuted">
          First message (optional)
          <textarea
            rows="3"
            class="gp-field gp-field-multi"
            placeholder="Instructions sent on stdin once the runner opens…"
            bind:value={handoffPrompt}
            disabled={starting}
          ></textarea>
        </label>
        {#if startError}
          <div class="gp-notice" data-tone="danger" role="alert">
            <span class="text-micro">{startError}</span>
          </div>
        {/if}
        <button
          type="submit"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={starting || !effectiveRepo || !selectedRunner.last_probe?.ready}
          data-testid="runner-handoff-run"
        >
          <Play size={11} />
          <span>{starting ? "Starting…" : selectedRunner.last_probe?.ready ? `Run on ${selectedRunner.label}` : "Probe runner to verify readiness"}</span>
        </button>
      </form>
    {:else}
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-xs font-semibold text-textPrimary">This Mac</h3>
        <span class="gp-chip" data-kind="label" data-tone="ok">Online</span>
      </div>
      <div class="gp-card p-3 flex flex-col gap-1.5 text-micro">
        <div class="flex items-center justify-between gap-2">
          <span class="text-textMuted">Command gate</span>
          <span class="text-ok">Active locally</span>
        </div>
        <div class="flex items-center justify-between gap-2">
          <span class="text-textMuted">Collision guard</span>
          <span class="text-ok">Active locally</span>
        </div>
        <div class="flex items-center justify-between gap-2">
          <span class="text-textMuted">Secrets vault</span>
          <span class="text-textPrimary">User-initiated tabs only</span>
        </div>
      </div>
      <p class="text-micro text-textMuted leading-relaxed">
        Select an SSH runner on the left to inspect its probe checks, active remote sessions, or start a remote run handoff.
      </p>
    {/if}
  </aside>
</div>
