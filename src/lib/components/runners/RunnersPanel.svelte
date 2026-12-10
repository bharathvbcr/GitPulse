<script lang="ts">
  import { untrack } from "svelte";
  import {
    CircleCheck,
    ChevronDown,
    ChevronUp,
    CircleAlert,
    Cloud,
    Compass,
    Cpu,
    Download,
    HardDrive,
    Play,
    Plus,
    RefreshCw,
    RotateCcw,
    Search,
    Server,
    Settings,
    ShieldCheck,
    Square,
    Trash,
    Wrench,
  } from "@lucide/svelte";
  import Skeleton from "../Skeleton.svelte";
  import RunnerApprovals from "./RunnerApprovals.svelte";
  import RunnerProbeFindings from "./RunnerProbeFindings.svelte";
  import BringBackReview from "./BringBackReview.svelte";
  import HostDiscoveryDrawer from "./HostDiscoveryDrawer.svelte";
  import UngatedChip from "./UngatedChip.svelte";
  import { beginGeneration } from "../../async/guard";
  import { repoScope } from "../../repos/repoScope.svelte";
  import {
    VM_SIZES,
    RUNNER_LAUNCHERS,
    RUNNER_PERMISSION_MODES,
    addRunner,
    bringBackRunnerSession,
    cleanupRunnerSession,
    createProvisionedVm,
    formatCentsUsd,
    formatRunnerBytes,
    getCloudVmsConfig,
    getProvisionStatus,
    getRunnerStatus,
    grantRunnerApproval,
    isApprovalRefusalError,
    isProxyScanRefusal,
    listRunnerApprovals,
    parseBudgetCapCents,
    parseHourlyEstimateCents,
    parseWholeNumber,
    prepareAddRunnerInput,
    preflightRunnerAlias,
    probeNotice,
    removeRunnerMacSigninToken,
    revokeRunnerApproval,
    runnerApprovalState,
    saveRunnerMacSigninToken,
    setRunnerMacSignin,
    listRunnerSessions,
    listRunners,
    probeRunner,
    reconnectRunnerSession,
    removeRunner,
    saveCloudVmsConfig,
    setProvisionBudget,
    startRunnerSession,
    stopRunnerSession,
    teardownProvisionedVm,
    type ApprovalList,
    type ApprovalTier,
    type CloudPreflightCheck,
    type CloudVmView,
    type CloudVmsConfigInput,
    type CloudVmsConfigView,
    type HostKeyMode,
    type ProvisionBudgetView,
    type RunnerAliasPreflight,
    type RunnerLauncher,
    type RunnerPermissionMode,
    type RunnerSession,
    startSigninChoices,
    type RunnerStatus,
    type RunnerView,
    type SnapshotReview,
  } from "../../runners/client";
  import { openRunnerTerminalTab } from "../../runners/terminalTab";
  import { currentRepoPath } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  let {
    active = true,
    initialHostKeyMode = "auto",
  }: {
    active?: boolean;
    initialHostKeyMode?: HostKeyMode;
  } = $props();

  let status = $state<RunnerStatus | null>(null);
  let runners = $state<RunnerView[]>([]);
  let sessions = $state<RunnerSession[]>([]);
  let budget = $state<ProvisionBudgetView | null>(null);
  let approvals = $state<ApprovalList | null>(null);
  // True until the first approvals read settles, so "couldn't be read" is never shown for "not read yet".
  let approvalsPending = $state(true);
  let cloudConfig = $state<CloudVmsConfigView | null>(null);
  let loading = $state(false);
  let sessionsLoading = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let busyId = $state<string | null>(null);

  // Add runner form
  const HOST_KEY_MODE_OPTIONS: readonly { value: HostKeyMode; label: string; testId: string }[] = [
    { value: "auto", label: "Auto-verify", testId: "runner-mode-auto" },
    { value: "key", label: "Paste host key", testId: "runner-mode-key" },
    { value: "ca", label: "Host CA pin", testId: "runner-mode-ca" },
  ];
  const HOST_KEY_MODE_HELP: Record<HostKeyMode, string> = {
    auto: "Checks your known hosts first; new direct hosts prompt for native SHA256 confirmation (no TOFU).",
    key: "Pins a pasted host key (<type> <base64> or <host> <type> <base64>) after native confirmation (no TOFU).",
    ca: "Pins a literal-host @cert-authority CA after native confirmation (no wildcards, no TOFU).",
  };
  let selectedHostKeyMode = $state<HostKeyMode | null>(null);
  const hostKeyMode = $derived(selectedHostKeyMode ?? initialHostKeyMode);
  let newAlias = $state("");
  let newLabel = $state("");
  let newHostKey = $state("");
  let newHostCa = $state("");
  let preflight = $state<RunnerAliasPreflight | null>(null);
  const showProxySwitchAction = $derived(hostKeyMode === "auto" && isProxyScanRefusal(error));

  const addSubmitLabel = $derived.by(() => {
    if (hostKeyMode === "key" && newHostKey.trim()) return "Pin key & add runner";
    if (hostKeyMode === "ca" && newHostCa.trim()) return "Pin CA & add runner";
    if (
      hostKeyMode === "auto" &&
      preflight &&
      !preflight.known_hosts_present &&
      !preflight.scan_blocked_reason
    ) {
      return "Scan & confirm fingerprint";
    }
    return "Add runner";
  });

  function selectHostKeyMode(mode: HostKeyMode) {
    selectedHostKeyMode = mode;
    error = null;
  }

  let discoveryOpen = $state(false);

  function handleDiscoveredHostSelect(alias: string, label: string) {
    newAlias = alias;
    preflight = null;
    if (!newLabel.trim()) {
      newLabel = label;
    }
    error = null;
  }

  // Start session form
  let startRunnerId = $state("");
  let startLauncher = $state<RunnerLauncher>("claude");
  let startMode = $state<RunnerPermissionMode>("ask");
  let startPrompt = $state("");
  /** A named sign-in account for this start; blank uses the host's own setting. */
  let startAccount = $state("");
  /** The accounts this start can pick from; empty hides the picker. */
  const startChoices = $derived(startSigninChoices(approvals, startRunnerId, startLauncher));
  /** Local approval status for the runner currently selected in the Launch form. */
  const startApprovalState = $derived(runnerApprovalState(approvals, approvalsPending, startRunnerId));
  let lastBringBack = $state<SnapshotReview | null>(null);

  // Cloud VMs config, preflight & setup drawer
  let cloudSetupOpen = $state(false);
  let budgetCapDollars = $state("50");
  let cfgHelperPath = $state("");
  let cfgIdentityFile = $state("");
  let cfgRegion = $state("us-east-1");
  let cfgProfile = $state("");
  let cfgOwnerTag = $state("solo");
  let cfgInstanceType = $state("t3.large");
  let cfgIdleSeconds = $state("3600");
  let cloudFormHydrated = $state(false);
  let cloudFormDirty = $state(false);
  /** The saved config changed in the background while the form held unsaved edits. */
  let cloudConfigRemoteChanged = $state(false);

  function cloudConfigsEqual(a: CloudVmsConfigView | null, b: CloudVmsConfigView | null): boolean {
    if (a === b) return true;
    if (!a || !b) return false;
    return (
      a.configured === b.configured &&
      a.provider === b.provider &&
      a.region === b.region &&
      a.profile === b.profile &&
      a.owner_tag === b.owner_tag &&
      a.monthly_budget_cap_cents === b.monthly_budget_cap_cents &&
      (a.helper_path ?? "") === (b.helper_path ?? "") &&
      (a.identity_file ?? "") === (b.identity_file ?? "") &&
      (a.instance_type ?? null) === (b.instance_type ?? null) &&
      (a.idle_destroy_after_s ?? null) === (b.idle_destroy_after_s ?? null)
    );
  }

  function hydrateCloudForm(cfg: CloudVmsConfigView | null, nextBudget: ProvisionBudgetView | null) {
    if (cfg) {
      cfgHelperPath = cfg.helper_path ?? "";
      cfgIdentityFile = cfg.identity_file ?? "";
      cfgRegion = cfg.region || "us-east-1";
      cfgProfile = cfg.profile || "";
      cfgOwnerTag = cfg.owner_tag || "solo";
      cfgInstanceType = cfg.instance_type ?? "t3.large";
      cfgIdleSeconds = String(cfg.idle_destroy_after_s ?? 3600);
      budgetCapDollars = String(
        Math.round((cfg.monthly_budget_cap_cents || nextBudget?.monthly_cap_cents || 5000) / 100),
      );
      vmRegion = cfg.region || "us-east-1";
      cloudFormHydrated = true;
    } else {
      cfgHelperPath = "";
      cfgIdentityFile = "";
      cfgRegion = "us-east-1";
      cfgProfile = "";
      cfgOwnerTag = "solo";
      cfgInstanceType = "t3.large";
      cfgIdleSeconds = "3600";
      budgetCapDollars = "50";
    }
    cloudFormDirty = false;
    cloudConfigRemoteChanged = false;
  }

  function markCloudFormDirty() {
    cloudFormDirty = true;
  }

  function resetCloudForm() {
    hydrateCloudForm(cloudConfig, budget);
  }

  const DEFAULT_PREFLIGHT_CHECKS: CloudPreflightCheck[] = [
    {
      id: "helper",
      label: "External helper",
      passed: false,
      detail: "gitpulse-cloud helper binary not found.",
      hint: "Open Configure Cloud VMs and set the gitpulse-cloud executable path, or set WAYLODE_CLOUD_PATH.",
    },
    {
      id: "config",
      label: "AWS config",
      passed: false,
      detail: "cloud-vms.json is not configured yet.",
      hint: "Open Configure Cloud VMs to enter your AWS CLI profile, region, and monthly cap.",
    },
    {
      id: "identity_key",
      label: "SSH identity key",
      passed: false,
      detail: "No SSH identity_file is set in cloud-vms.json.",
      hint: "Enter an absolute SSH private key path (e.g. /Users/you/.ssh/id_ed25519) with a readable .pub file in Configure Cloud VMs.",
    },
  ];

  const cloudPreflightChecks = $derived(budget?.preflight?.checks ?? DEFAULT_PREFLIGHT_CHECKS);
  const cloudReady = $derived(Boolean(budget?.preflight?.ready));
  const cloudPassedCount = $derived(cloudPreflightChecks.filter((c) => c.passed).length);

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

  const globalGen = beginGeneration();
  const sessionsGen = beginGeneration();
  const approvalsGen = beginGeneration();

  const tabScope = repoScope(
    () => $currentRepoPath,
    () => {
      sessionsGen.next();
      sessions = [];
      lastBringBack = null;
      sessionsLoading = active;
      if (
        busyId === "start-session" ||
        busyId?.startsWith("stop:") ||
        busyId?.startsWith("bringback:") ||
        busyId?.startsWith("cleanup:")
      ) {
        busyId = null;
      }
    },
  );

  async function refreshAll() {
    await Promise.all([refreshGlobal(), refreshSessions($currentRepoPath)]);
  }

  async function refreshGlobal() {
    const token = globalGen.next();
    loading = true;
    error = null;
    try {
      const [nextStatus, nextRunners, nextBudget, nextCfg] = await Promise.all([
        getRunnerStatus(),
        listRunners(),
        getProvisionStatus(),
        getCloudVmsConfig(),
      ]);
      if (!globalGen.isCurrent(token)) return;
      const previousCfg = cloudConfig;
      status = nextStatus;
      runners = nextRunners;
      budget = nextBudget;
      cloudConfig = nextCfg;
      if (!startRunnerId && nextRunners[0]) {
        startRunnerId = nextRunners[0].id;
      }
      if (nextCfg && !cloudFormHydrated && !cloudFormDirty) {
        hydrateCloudForm(nextCfg, nextBudget);
      } else if (cloudFormDirty && previousCfg && nextCfg && !cloudConfigsEqual(previousCfg, nextCfg)) {
        // Keep the unsaved edits, but say the saved config moved underneath them.
        cloudConfigRemoteChanged = true;
      }
    } catch (err) {
      if (!globalGen.isCurrent(token)) return;
      error = formatError(err);
    } finally {
      if (globalGen.isCurrent(token)) {
        loading = false;
      }
    }
    // After the rest has rendered: the approvals read asks ssh about every approved host.
    if (globalGen.isCurrent(token)) {
      void refreshApprovals();
    }
  }

  async function refreshSessions(repo: string | null = $currentRepoPath) {
    const token = sessionsGen.next();
    const epoch = tabScope.epoch;
    sessionsLoading = true;
    try {
      const nextSessions = await listRunnerSessions(repo);
      if (!sessionsGen.isCurrent(token) || !tabScope.isCurrent(epoch)) return;
      sessions = nextSessions;
    } catch (err) {
      if (!sessionsGen.isCurrent(token) || !tabScope.isCurrent(epoch)) return;
      error = formatError(err);
    } finally {
      if (sessionsGen.isCurrent(token) && tabScope.isCurrent(epoch)) {
        sessionsLoading = false;
      }
    }
  }

  $effect(() => {
    if (active) {
      untrack(() => {
        void refreshGlobal();
      });
    }
  });

  $effect(() => {
    const isActive = active;
    const repo = $currentRepoPath;
    if (isActive) {
      untrack(() => {
        void refreshSessions(repo);
      });
    }
  });

  function handleAliasInput() {
    preflight = null;
  }

  async function handlePreflightAlias() {
    const alias = newAlias.trim();
    if (!alias) {
      error = "Enter an ~/.ssh/config Host alias.";
      return;
    }
    busyId = "preflight-runner";
    error = null;
    notice = null;
    try {
      const result = await preflightRunnerAlias(alias);
      preflight = result;
      // A host a key scan cannot reach needs a pasted pin: open that mode for the person.
      if (result.scan_blocked_reason && !result.known_hosts_present && hostKeyMode === "auto") {
        selectHostKeyMode("key");
      }
    } catch (err) {
      preflight = null;
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleAddRunner(event: SubmitEvent) {
    event.preventDefault();
    const prepared = prepareAddRunnerInput({
      alias: newAlias,
      label: newLabel,
      mode: hostKeyMode,
      hostKey: newHostKey,
      hostCaLine: newHostCa,
    });
    if (!prepared.ok) {
      error = prepared.error;
      return;
    }
    if (hostKeyMode === "auto" && preflight?.scan_blocked_reason && !preflight.known_hosts_present) {
      selectHostKeyMode("key");
      error =
        "This host cannot be key-scanned through a proxy. Paste a host public key or @cert-authority line before adding.";
      return;
    }
    busyId = "add-runner";
    error = null;
    notice = null;
    try {
      const added = await addRunner(
        prepared.alias,
        prepared.label,
        prepared.hostPublicKey,
        prepared.hostCaLine,
      );
      runners = [...runners, added];
      if (!startRunnerId) startRunnerId = added.id;
      newAlias = "";
      newLabel = "";
      newHostKey = "";
      newHostCa = "";
      preflight = null;
      notice =
        hostKeyMode === "ca"
          ? `Added SSH runner "${added.label}" with pinned host CA.`
          : hostKeyMode === "key"
            ? `Added SSH runner "${added.label}" with pinned host key.`
            : `Added SSH runner "${added.label}" with verified host key.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleProbe(runnerId: string) {
    busyId = `probe:${runnerId}`;
    error = null;
    notice = null;
    try {
      const probe = await probeRunner(runnerId);
      runners = runners.map((r) => (r.id === runnerId ? { ...r, last_probe: probe } : r));
      notice = probeNotice(probe);
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleRemoveRunner(runnerId: string) {
    busyId = `remove:${runnerId}`;
    error = null;
    notice = null;
    try {
      await removeRunner(runnerId);
      runners = runners.filter((r) => r.id !== runnerId);
      if (startRunnerId === runnerId) startRunnerId = runners[0]?.id ?? "";
      notice = "Removed runner.";
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleStartSession(event: SubmitEvent) {
    event.preventDefault();
    const repo = $currentRepoPath;
    if (!repo) {
      error = "Open a repository first to start a remote runner session.";
      return;
    }
    if (!startRunnerId) {
      error = "Select a runner first.";
      return;
    }
    const epoch = tabScope.epoch;
    busyId = "start-session";
    error = null;
    notice = null;
    try {
      const started = await startRunnerSession({
        repoPath: repo,
        runnerId: startRunnerId,
        launcher: startLauncher,
        permissionMode: startMode,
        acknowledged: false,
        prompt: startPrompt || null,
        // Only a name the picker still offers: one picked before the runner,
        // launcher or switch changed, or since removed, is not sent.
        signinAccount: startChoices.includes(startAccount) ? startAccount : null,
      });
      if (!tabScope.isCurrent(epoch)) return;
      sessions = [started.session, ...sessions];
      startPrompt = "";
      await openRunnerTerminalTab({
        sessionId: started.terminal.id,
        repoPath: started.session.repo_path || repo,
        launcher: started.session.launcher,
        title: `${started.session.runner_label} · ${started.session.launcher}`,
        runId: started.session.run_id ?? started.session.id,
      });
      notice = `Started remote ${started.session.launcher} session ${started.session.id} (tab ${started.terminal.id}).`;
      void refreshApprovals();
    } catch (err) {
      if (!tabScope.isCurrent(epoch)) return;
      const formatted = formatError(err);
      error = formatted;
      if (isApprovalRefusalError(formatted)) {
        void refreshApprovals();
      }
    } finally {
      if (tabScope.isCurrent(epoch)) busyId = null;
    }
  }

  async function handleReconnect(sessionId: string) {
    busyId = `reconnect:${sessionId}`;
    error = null;
    try {
      const existing = sessions.find((s) => s.id === sessionId);
      const term = await reconnectRunnerSession({ sessionId });
      await openRunnerTerminalTab({
        sessionId: term.id,
        repoPath: existing?.repo_path || term.cwd || $currentRepoPath || "",
        launcher: existing?.launcher || "claude",
        title: existing
          ? `${existing.runner_label} · ${existing.launcher}`
          : `Remote session ${sessionId}`,
        runId: existing?.run_id ?? sessionId,
      });
      notice = `Reconnected session ${sessionId} in terminal tab ${term.id}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleStopSession(sessionId: string) {
    const repo = $currentRepoPath;
    const epoch = tabScope.epoch;
    busyId = `stop:${sessionId}`;
    error = null;
    try {
      const outcome = await stopRunnerSession(sessionId);
      if (!tabScope.isCurrent(epoch)) return;
      notice = `${outcome.result}: ${outcome.detail}`;
      const token = sessionsGen.next();
      const nextSessions = await listRunnerSessions(repo);
      if (!sessionsGen.isCurrent(token) || !tabScope.isCurrent(epoch)) return;
      sessions = nextSessions;
    } catch (err) {
      if (!tabScope.isCurrent(epoch)) return;
      error = formatError(err);
    } finally {
      if (tabScope.isCurrent(epoch)) busyId = null;
    }
  }

  async function handleBringBack(sessionId: string) {
    const repo = $currentRepoPath;
    const epoch = tabScope.epoch;
    busyId = `bringback:${sessionId}`;
    error = null;
    try {
      const review = await bringBackRunnerSession(sessionId);
      if (!tabScope.isCurrent(epoch)) return;
      lastBringBack = review;
      notice = `Brought back ${review.files_total} file(s) to quarantine ref ${review.quarantine_ref}${review.files_truncated ? " (the list shown is partial)" : ""}.`;
      const token = sessionsGen.next();
      const nextSessions = await listRunnerSessions(repo);
      if (!sessionsGen.isCurrent(token) || !tabScope.isCurrent(epoch)) return;
      sessions = nextSessions;
    } catch (err) {
      if (!tabScope.isCurrent(epoch)) return;
      error = formatError(err);
    } finally {
      if (tabScope.isCurrent(epoch)) busyId = null;
    }
  }

  async function handleCleanup(sessionId: string) {
    const epoch = tabScope.epoch;
    busyId = `cleanup:${sessionId}`;
    error = null;
    try {
      await cleanupRunnerSession(sessionId);
      if (!tabScope.isCurrent(epoch)) return;
      sessions = sessions.filter((s) => s.id !== sessionId);
      notice = `Cleaned up remote files for session ${sessionId}.`;
    } catch (err) {
      if (!tabScope.isCurrent(epoch)) return;
      error = formatError(err);
    } finally {
      if (tabScope.isCurrent(epoch)) busyId = null;
    }
  }

  async function refreshApprovals() {
    const token = approvalsGen.next();
    // A failed read shows "could not be read", never an empty list.
    const nextApprovals = await listRunnerApprovals().catch(() => null);
    if (!approvalsGen.isCurrent(token)) return;
    approvals = nextApprovals;
    approvalsPending = false;
  }

  async function approvalAction(id: string, run: () => Promise<unknown>, done: string) {
    busyId = id;
    error = null;
    notice = null;
    try {
      await run();
      notice = done;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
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

  async function handleSaveCloudConfig(event: SubmitEvent) {
    event.preventDefault();
    const cap = parseBudgetCapCents(budgetCapDollars);
    const idle = parseWholeNumber(cfgIdleSeconds, "an idle time in seconds", 60);
    if (!cap.ok || !idle.ok) {
      error = (!cap.ok ? cap.error : !idle.ok ? idle.error : "") || "Check the cloud settings.";
      notice = null;
      return;
    }
    const capCents = cap.value;
    const input: CloudVmsConfigInput = {
      provider: "aws",
      region: cfgRegion.trim() || "us-east-1",
      profile: cfgProfile.trim(),
      owner_tag: cfgOwnerTag.trim() || "solo",
      monthly_budget_cap_cents: capCents,
      helper_path: cfgHelperPath.trim(),
      identity_file: cfgIdentityFile.trim(),
      instance_type: cfgInstanceType.trim(),
      idle_destroy_after_s: idle.value,
    };
    busyId = "save-cloud-cfg";
    error = null;
    notice = null;
    try {
      const savedConfig = await saveCloudVmsConfig(input);
      cloudConfig = savedConfig;
      const savedBudget = await setProvisionBudget(capCents);
      budget = savedBudget;
      hydrateCloudForm(savedConfig, savedBudget);
      // Mirror what was stored: no saved instance type means none is configured.
      cfgInstanceType = savedConfig.instance_type ?? "";
      notice = `Saved BYOK AWS cloud-vms.json (${savedConfig.region}, cap ${formatCentsUsd(capCents)}/mo).`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleProvisionVm(event: SubmitEvent) {
    event.preventDefault();
    const idle = parseWholeNumber(vmIdleSeconds, "an idle time in seconds", 60);
    // Blank is allowed: Waylode prices the sizes it knows. A typed value must be a real one.
    const estimate = parseHourlyEstimateCents(vmHourlyCents);
    if (!idle.ok || !estimate.ok) {
      error = (!idle.ok ? idle.error : !estimate.ok ? estimate.error : "") || "Check the VM settings.";
      notice = null;
      return;
    }
    busyId = "provision-vm";
    error = null;
    notice = null;
    try {
      const created = await createProvisionedVm({
        alias: vmAlias.trim(),
        label: vmLabel.trim(),
        kind: "aws-ec2",
        size: vmSize,
        region: vmRegion.trim() || cfgRegion.trim() || "us-east-1",
        idle_destroy_after_s: idle.value,
        estimated_hourly_cents: estimate.value,
      });
      vmAlias = "";
      vmLabel = "";
      notice = `Provisioned Cloud VM runner "${created.label}" (${created.alias}).`;
      await refreshAll();
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleTeardownVm(vm: CloudVmView, confirmed: boolean) {
    if ((vm.live_sessions > 0 || vm.not_brought_back > 0) && !confirmed) {
      teardownConfirmId = vm.id;
      return;
    }
    busyId = `teardown:${vm.id}`;
    error = null;
    notice = null;
    try {
      const out = await teardownProvisionedVm(vm.id, confirmed);
      teardownConfirmId = null;
      notice = `${out.result}: ${out.detail}`;
      await refreshAll();
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }
</script>

<section class="gp-card p-4 flex flex-col gap-4" data-testid="runners-panel" aria-label="Remote SSH Runners and Cloud VMs">
  <header class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2 min-w-0">
      <Server size={15} class="text-accent shrink-0" />
      <div>
        <h3 class="text-xs font-semibold text-textPrimary">Remote SSH Runners &amp; Cloud VMs</h3>
        <p class="text-micro text-textMuted">
          Your own hosts and your own AWS account. No Waylode account, no relay; host keys are pinned.
        </p>
      </div>
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={loading || sessionsLoading}
      onclick={() => void refreshAll()}
      data-testid="runners-refresh"
    >
      <RefreshCw size={11} class={loading || sessionsLoading ? "animate-spin" : ""} />
      <span>Refresh</span>
    </button>
  </header>

  {#if status}
    <div class="flex flex-wrap items-center gap-2 text-micro text-textMuted" data-testid="runners-status-strip">
      <span class="gp-chip" data-tone={status.primary ? "ok" : "warn"}>
        <ShieldCheck size={10} /> Primary ({status.build})
      </span>
      <span class="gp-chip" data-tone={status.platform_supported ? "neutral" : "warn"}>
        {status.platform_supported ? "SSH transport supported" : "SSH transport unsupported on this OS"}
      </span>
      <span class="gp-chip" data-tone={status.multiplexing ? "ok" : "neutral"} title={status.multiplexing_note ?? undefined}>
        Multiplexing: {status.multiplexing ? "on" : "off"}
      </span>
      {#if status.problem || status.kill_switch_problem}
        <span class="gp-chip" data-tone="danger">{status.problem ?? status.kill_switch_problem}</span>
      {/if}
    </div>
  {/if}

  {#if error}
    <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="runners-error">{error}</div>
  {/if}
  {#if notice}
    <div class="gp-notice text-meta" data-tone="ok" role="status" data-testid="runners-notice">{notice}</div>
  {/if}

  <div class="grid grid-cols-1 lg:grid-cols-2 gap-4">
    <!-- Left column: SSH Runners + Add + Launch -->
    <div class="flex flex-col gap-3">
      <h4 class="gp-label flex items-center gap-1.5">
        <Server size={12} />
        <span>BYOK SSH Runners ({runners.length})</span>
      </h4>

      <form class="gp-card p-3 flex flex-col gap-2.5 bg-background/60" onsubmit={handleAddRunner} data-testid="runner-add-form">
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
          <input
            type="text"
            class="gp-field"
            placeholder="SSH Host alias (e.g. devbox)"
            bind:value={newAlias}
            oninput={handleAliasInput}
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
        <div class="flex items-center justify-between gap-2 flex-wrap">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={!newAlias.trim() || busyId === "preflight-runner" || busyId === "add-runner"}
            onclick={() => void handlePreflightAlias()}
            data-testid="runner-preflight-btn"
          >
            <Search size={11} />
            <span>{busyId === "preflight-runner" ? "Checking…" : "Check host"}</span>
          </button>
          <span class="text-micro text-textMuted">
            Reads local <code class="font-mono">~/.ssh/config</code> and known hosts only.
          </span>
        </div>

        {#if preflight}
          <div class="gp-card p-2.5 flex flex-col gap-1.5 bg-background/40" data-testid="runner-preflight-card">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <span class="text-micro font-mono text-textPrimary" data-testid="runner-preflight-target">
                {preflight.host}:{preflight.port}
              </span>
              {#if preflight.known_hosts_present}
                <span class="gp-chip" data-tone="ok" data-testid="runner-preflight-status">
                  Trusted in known hosts
                </span>
              {:else if preflight.scan_blocked_reason}
                <span class="gp-chip" data-tone="warn" data-testid="runner-preflight-status">
                  Manual pin required
                </span>
              {:else}
                <span class="gp-chip" data-tone="neutral" data-testid="runner-preflight-status">
                  Not yet pinned
                </span>
              {/if}
            </div>
            {#if preflight.scan_blocked_reason}
              <p class="text-micro text-textMuted" data-testid="runner-preflight-blocked">
                {preflight.scan_blocked_reason}
              </p>
            {:else if preflight.known_hosts_present}
              <p class="text-micro text-textMuted">
                Existing host key found locally. Waylode will verify via <code class="font-mono">StrictHostKeyChecking=yes</code>.
              </p>
            {:else}
              <p class="text-micro text-textMuted">
                No local key recorded. Adding will scan the host key and ask for native SHA256 fingerprint confirmation.
              </p>
            {/if}
          </div>
        {/if}

        <div
          class="gp-segmented w-fit"
          role="group"
          aria-label="Host key verification mode"
          data-size="sm"
          data-testid="runner-hostkey-mode"
        >
          {#each HOST_KEY_MODE_OPTIONS as opt (opt.value)}
            <button
              type="button"
              class="gp-seg-btn"
              aria-pressed={hostKeyMode === opt.value}
              data-active={hostKeyMode === opt.value ? "true" : "false"}
              onclick={() => selectHostKeyMode(opt.value)}
              data-testid={opt.testId}
            >
              {opt.label}
            </button>
          {/each}
        </div>
        {#if hostKeyMode === "key"}
          <input
            type="text"
            class="gp-field font-mono text-micro"
            placeholder="Pinned host public key (e.g. ssh-ed25519 AAAAC3Nza… or host ssh-ed25519 AAAAC3Nza…)"
            bind:value={newHostKey}
            aria-label="Pinned SSH host public key"
            data-testid="runner-hostkey-input"
          />
        {:else if hostKeyMode === "ca"}
          <input
            type="text"
            class="gp-field font-mono text-micro"
            placeholder="Host CA line (e.g. @cert-authority devbox ssh-ed25519 AAAAC3Nza…)"
            bind:value={newHostCa}
            aria-label="Pinned SSH host certificate authority line"
            data-testid="runner-hostca-input"
          />
        {/if}
        {#if showProxySwitchAction}
          <div class="flex items-center justify-between gap-2 text-micro text-textMuted" data-testid="runner-proxy-fallback">
            <span>This host uses ProxyJump or ProxyCommand and cannot be scanned directly.</span>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              onclick={() => selectHostKeyMode("key")}
              data-testid="runner-switch-to-paste-key"
            >
              Switch to Paste host key
            </button>
          </div>
        {/if}
        <div class="flex items-center justify-between gap-2">
          <span class="text-micro text-textMuted" data-testid="runner-hostkey-help">{HOST_KEY_MODE_HELP[hostKeyMode]}</span>
          <div class="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              onclick={() => (discoveryOpen = true)}
              data-testid="runner-discover-btn"
            >
              <Compass size={11} />
              <span>Discover hosts</span>
            </button>
            <button
              type="submit"
              class="gp-btn shrink-0"
              data-variant="primary"
              data-size="sm"
              disabled={busyId === "add-runner" || busyId === "preflight-runner"}
              data-testid="runner-add-btn"
            >
              <Plus size={11} />
              <span>{addSubmitLabel}</span>
            </button>
          </div>
        </div>
      </form>

      {#if loading && runners.length === 0}
        <Skeleton variant="card" count={2} />
      {:else if !loading && runners.length === 0}
        <p class="text-meta text-textMuted" data-testid="runners-empty">
          No SSH runners registered yet. Add an <code class="font-mono">~/.ssh/config</code> host alias with a pinned host key above.
        </p>
      {:else}
        <ul class="flex flex-col gap-2">
          {#each runners as runner (runner.id)}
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
                    disabled={busyId === `probe:${runner.id}`}
                    onclick={() => void handleProbe(runner.id)}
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
                    disabled={busyId === `remove:${runner.id}`}
                    onclick={() => void handleRemoveRunner(runner.id)}
                    aria-label={`Remove runner ${runner.label}`}
                  >
                    <Trash size={12} />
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
        list={approvals}
        pending={approvalsPending}
        {runners}
        busy={busyId}
        onGrant={handleGrant}
        onRevoke={handleRevoke}
        onToggleSignin={handleToggleSignin}
        onSaveToken={handleSaveToken}
        onRemoveToken={handleRemoveToken}
      />

      <!-- Start Remote Session -->
      <form class="gp-card p-3 flex flex-col gap-2 bg-background/60" onsubmit={handleStartSession}>
        <div class="gp-label">Launch remote session</div>
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
          <select class="gp-select" bind:value={startRunnerId} aria-label="Target runner" data-testid="runner-start-select">
            <option value="">Select runner…</option>
            {#each runners as runner (runner.id)}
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
        {#if startApprovalState === "approved"}
          <div class="text-micro text-textMuted flex items-center gap-1.5" data-testid="runner-start-approval-status">
            <span class="gp-chip" data-tone="ok">Approved locally</span>
            <span>Launch re-verifies host keys, SSH target, and remote folder identity before starting.</span>
          </div>
        {:else if startApprovalState === "unverified"}
          <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="runner-start-approval-status">
            Approval for this runner couldn't be verified just now. Launch will re-check the host and refuse if it changed.
          </div>
        {:else if startApprovalState === "unapproved"}
          <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="runner-start-approval-status">
            This runner has no valid local approval. Approve the host or folder under <strong>Approved hosts &amp; Mac sign-in</strong> above before starting a session.
          </div>
        {:else if startApprovalState === "unavailable"}
          <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="runner-start-approval-status">
            Local approvals couldn't be read, so launch will be refused until the approvals store is readable.
          </div>
        {:else if startApprovalState === "pending"}
          <p class="text-micro text-textMuted" data-testid="runner-start-approval-status">Checking local approval…</p>
        {/if}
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
            disabled={!startRunnerId || !$currentRepoPath || busyId === "start-session"}
            data-testid="runner-start-btn"
          >
            <Play size={11} />
            <span>Start</span>
          </button>
        </div>
      </form>
    </div>

    <!-- Right column: Cloud VMs BYOK AWS + Preflight + Collapsible Setup + Sessions -->
    <div class="flex flex-col gap-3">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <h4 class="gp-label flex items-center gap-1.5">
          <Cloud size={12} />
          <span>Cloud VMs (BYOK AWS)</span>
        </h4>
        <span class="gp-chip" data-tone={cloudReady ? "ok" : "neutral"} data-testid="cloud-preflight-badge">
          {cloudReady ? "Ready" : `Optional · ${cloudPassedCount}/${cloudPreflightChecks.length} ready`}
        </span>
      </div>

      <div class="gp-card p-3 flex flex-col gap-2.5 bg-background/60" data-testid="cloud-preflight-card">
        <div class="flex items-center justify-between gap-2 flex-wrap">
          <div class="min-w-0">
            <div class="text-xs font-medium text-textPrimary">
              {cloudReady ? "Cloud VM preflight passed" : "Optional Cloud VMs not configured"}
            </div>
            <p class="text-micro text-textMuted">
              {cloudReady
                ? "External helper, AWS config, and SSH identity key are verified."
                : "Local Git and BYOK SSH runners work without Cloud VMs. Complete all three checks to unlock VM provisioning."}
            </p>
          </div>
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            aria-expanded={cloudSetupOpen}
            onclick={() => (cloudSetupOpen = !cloudSetupOpen)}
            data-testid="cloud-setup-toggle"
          >
            <Settings size={11} />
            <span>Configure Cloud VMs</span>
            {#if cloudSetupOpen}
              <ChevronUp size={11} />
            {:else}
              <ChevronDown size={11} />
            {/if}
          </button>
        </div>

        <ul class="flex flex-col gap-1.5" data-testid="cloud-preflight-list" aria-label="Cloud VM preflight checklist">
          {#each cloudPreflightChecks as check (check.id)}
            <li class="flex items-start gap-2 text-micro" data-testid={`cloud-preflight-${check.id}`} data-passed={check.passed}>
              {#if check.passed}
                <CircleCheck size={13} class="text-success shrink-0 mt-0.5" />
              {:else}
                <CircleAlert size={13} class="text-textMuted shrink-0 mt-0.5" />
              {/if}
              <div class="min-w-0 flex-1">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="font-medium text-textPrimary">{check.label}</span>
                  <span class="gp-chip" data-tone={check.passed ? "ok" : "warn"}>
                    {check.passed ? "Pass" : "Action needed"}
                  </span>
                </div>
                <div class="text-textMuted break-all">{check.detail}</div>
                {#if !check.passed && check.hint}
                  <div class="text-textMuted/90">{check.hint}</div>
                {/if}
              </div>
            </li>
          {/each}
        </ul>
      </div>

      {#if cloudSetupOpen}
        <form
          class="gp-card p-3 flex flex-col gap-2 bg-background/60"
          onsubmit={handleSaveCloudConfig}
          data-testid="cloud-setup-drawer"
        >
          <div class="flex items-center justify-between gap-2">
            <div class="gp-label">BYOK AWS Setup (<code class="font-mono">cloud-vms.json</code>)</div>
            {#if cloudFormDirty}
              <span class="gp-chip" data-tone="warn" data-testid="cloud-config-unsaved">Unsaved changes</span>
            {/if}
          </div>
          {#if cloudFormDirty && cloudConfigRemoteChanged}
            <div
              class="gp-notice text-micro flex items-center justify-between gap-2 flex-wrap"
              data-tone="warn"
              role="status"
              data-testid="cloud-config-conflict-banner"
            >
              <span>Saved Cloud VM config changed in the background while you were editing.</span>
              <div class="flex items-center gap-1.5 shrink-0">
                <button type="button" class="gp-btn" data-size="sm" onclick={resetCloudForm} data-testid="cloud-config-discard-btn">
                  Discard
                </button>
                <button
                  type="submit"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={busyId === "save-cloud-cfg"}
                  data-testid="cloud-config-conflict-save-btn"
                >
                  Save
                </button>
              </div>
            </div>
          {/if}
          <div class="grid grid-cols-1 gap-2">
            <input
              type="text"
              class="gp-field font-mono text-micro"
              placeholder="External gitpulse-cloud path (optional if WAYLODE_CLOUD_PATH is set)"
              bind:value={cfgHelperPath}
              oninput={markCloudFormDirty}
              aria-label="External cloud helper path"
              data-testid="cloud-helper-path-input"
            />
            <input
              type="text"
              class="gp-field font-mono text-micro"
              placeholder="SSH private key path (absolute path with matching .pub file)"
              bind:value={cfgIdentityFile}
              oninput={markCloudFormDirty}
              aria-label="SSH identity file path"
              data-testid="cloud-identity-file-input"
            />
          </div>
          <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
            <input type="text" class="gp-field" placeholder="AWS CLI profile (no keys)" bind:value={cfgProfile} oninput={markCloudFormDirty} aria-label="AWS CLI profile" data-testid="cloud-profile-input" />
            <input type="text" class="gp-field" placeholder="Region (us-east-1)" bind:value={cfgRegion} oninput={markCloudFormDirty} aria-label="AWS region" data-testid="cloud-region-input" />
            <input type="text" class="gp-field" placeholder="Owner tag" bind:value={cfgOwnerTag} oninput={markCloudFormDirty} aria-label="Owner tag" data-testid="cloud-owner-tag-input" />
          </div>
          <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
            <input type="text" class="gp-field" placeholder="Instance type (t3.large)" bind:value={cfgInstanceType} oninput={markCloudFormDirty} aria-label="Instance type" data-testid="cloud-instance-type-input" />
            <input type="number" min="1" class="gp-field" placeholder="Monthly cap ($)" bind:value={budgetCapDollars} oninput={markCloudFormDirty} aria-label="Monthly budget cap USD" data-testid="cloud-budget-cap-input" />
            <input type="number" min="60" class="gp-field" placeholder="Idle TTL (s)" bind:value={cfgIdleSeconds} oninput={markCloudFormDirty} aria-label="Idle destroy seconds" data-testid="cloud-idle-ttl-input" />
          </div>
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <span class="text-micro text-textMuted">
              Merges safely into <code class="font-mono">cloud-vms.json</code> without overwriting advanced fields.
            </span>
            <div class="flex items-center gap-2">
              {#if cloudFormDirty}
                <button type="button" class="gp-btn" data-size="sm" onclick={resetCloudForm} data-testid="cloud-config-reset">
                  <RotateCcw size={11} />
                  <span>Reset</span>
                </button>
              {/if}
              <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busyId === "save-cloud-cfg"} data-testid="cloud-config-save">
                Save Cloud VM config
              </button>
            </div>
          </div>
        </form>
      {/if}

      {#if budget && (cloudReady || budget.cap_set || budget.vms.length > 0)}
        <div class="gp-card p-3 flex flex-col gap-1.5 bg-background/60" data-testid="cloud-budget-card">
          <div class="flex items-center justify-between text-meta">
            <span class="font-medium text-textPrimary">Committed hourly estimates / cap</span>
            <span class="font-mono text-textMuted">
              {formatCentsUsd(budget.current_spend_cents)} / {budget.cap_set ? formatCentsUsd(budget.monthly_cap_cents) : "not set"}
              ({formatCentsUsd(budget.remaining_cents)} remaining)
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

      {#if cloudReady}
        <form class="gp-card p-3 flex flex-col gap-2 bg-background/60" onsubmit={handleProvisionVm} data-testid="cloud-provision-form">
          <div class="gp-label">Provision Cloud VM</div>
          {#if cloudConfig?.instance_type}
            <p class="text-micro text-textMuted" data-testid="vm-instance-override">
              The configured instance type <code class="font-mono">{cloudConfig.instance_type}</code> is used for every VM; the size below applies only when none is configured.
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
              disabled={!vmAlias.trim() || !vmLabel.trim() || busyId === "provision-vm"}
              data-testid="provision-create-btn"
            >
              <Cpu size={11} />
              <span>Provision VM</span>
            </button>
          </div>
        </form>
      {/if}

      {#if budget && budget.vms.length > 0}
        <ul class="flex flex-col gap-2">
          {#each budget.vms as vm (vm.id)}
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
                      disabled={busyId === `teardown:${vm.id}`}
                      onclick={() => void handleTeardownVm(vm, false)}
                      data-testid="vm-teardown-btn"
                    >
                      <Trash size={11} />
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
    <h4 class="gp-label">Remote Sessions ({sessions.length})</h4>
    {#if sessionsLoading && sessions.length === 0}
      <Skeleton variant="card" count={2} />
    {:else if !sessionsLoading && sessions.length === 0}
      <p class="text-meta text-textMuted" data-testid="sessions-empty">No tracked remote runner sessions for this workspace.</p>
    {:else}
      <ul class="flex flex-col gap-1.5">
        {#each sessions as session (session.id)}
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
              <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleReconnect(session.id)} disabled={busyId === `reconnect:${session.id}`}>
                <RotateCcw size={11} />
                <span>Reconnect</span>
              </button>
              <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleStopSession(session.id)} disabled={busyId === `stop:${session.id}`}>
                <Square size={11} />
                <span>Stop</span>
              </button>
              <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleBringBack(session.id)} disabled={busyId === `bringback:${session.id}`}>
                <Download size={11} />
                <span>Bring back</span>
              </button>
              <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleCleanup(session.id)} disabled={busyId === `cleanup:${session.id}`}>
                <Trash size={11} />
                <span>Cleanup</span>
              </button>
            </div>
          </li>
        {/each}
      </ul>
    {/if}
  </div>

  {#if lastBringBack}
    <BringBackReview
      review={lastBringBack}
      repoPath={$currentRepoPath}
      onAccepted={(outcome) => {
        notice = `${outcome.created ? "Created" : "Updated"} branch ${outcome.branch} at ${outcome.after_oid.slice(0, 10)}.`;
        lastBringBack = null;
      }}
      onDiscarded={() => {
        notice = "Discarded runner quarantine review.";
        lastBringBack = null;
      }}
      onClose={() => {
        lastBringBack = null;
      }}
    />
  {/if}

  <HostDiscoveryDrawer
    isOpen={discoveryOpen}
    onClose={() => (discoveryOpen = false)}
    onSelect={handleDiscoveredHostSelect}
  />
</section>
