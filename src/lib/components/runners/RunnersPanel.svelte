<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import Cloud from "@lucide/svelte/icons/cloud";
  import Cpu from "@lucide/svelte/icons/cpu";
  import Download from "@lucide/svelte/icons/download";
  import HardDrive from "@lucide/svelte/icons/hard-drive";
  import LogIn from "@lucide/svelte/icons/log-in";
  import LogOut from "@lucide/svelte/icons/log-out";
  import Pencil from "@lucide/svelte/icons/pencil";
  import Play from "@lucide/svelte/icons/play";
  import Plus from "@lucide/svelte/icons/plus";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import Server from "@lucide/svelte/icons/server";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import Square from "@lucide/svelte/icons/square";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import Wrench from "@lucide/svelte/icons/wrench";
  import RunnerApprovals from "./RunnerApprovals.svelte";
  import RunnerProbeFindings from "./RunnerProbeFindings.svelte";
  import BringBackReview from "./BringBackReview.svelte";
  import RunnerReach from "./RunnerReach.svelte";
  import UngatedChip from "./UngatedChip.svelte";
  import {
    VM_LIFETIME_HOURS,
    VM_SIZES,
    RUNNER_LAUNCHERS,
    RUNNER_PERMISSION_MODES,
    addRunner,
    bringBackRunnerSession,
    cleanupRunnerSession,
    createProvisionedVm,
    endRunnerSignin,
    formatCentsUsd,
    formatRunnerBytes,
    getCloudVmsConfig,
    getProvisionStatus,
    getRunnerStatus,
    grantRunnerApproval,
    isValidHostPublicKeyFormat,
    listRunnerApprovals,
    parseBudgetCapCents,
    parseHourlyEstimateCents,
    parseWholeNumber,
    probeNotice,
    removeRunnerMacSigninToken,
    revokeRunnerApproval,
    routeAddRunnerHostKey,
    saveRunnerMacSigninToken,
    setRunnerMacSignin,
    listRunnerQuarantine,
    listRunnerSessions,
    listRunners,
    reviewRunnerQuarantine,
    probeRunner,
    reconnectRunnerSession,
    removeRunner,
    renameRunner,
    saveCloudVmsConfig,
    setProvisionBudget,
    signinRunner,
    startRunnerSession,
    stopRunnerSession,
    teardownProvisionedVm,
    type ApprovalList,
    type ApprovalTier,
    type CloudVmView,
    type CloudVmsConfigInput,
    type CloudVmsConfigView,
    type ProvisionBudgetView,
    type RunnerLauncher,
    type RunnerPermissionMode,
    type RunnerQuarantineEntry,
    type RunnerSession,
    startSigninChoices,
    type RunnerStatus,
    type RunnerView,
    type SnapshotReview,
  } from "../../runners/client";
  import {
    MAX_PARALLEL_CHECKS,
    offersSignin,
    pinInputError,
    reachFailure,
    runLimited,
    settledRunners,
    suggestedHosts,
    type ReachFailure,
  } from "./reach";
  import { maviClient } from "../../mavi/client";
  import type { TerminalSpawned } from "../../terminal/runResult";
  import { currentRepoPath } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  /** A runner session's (or a sign-in's) local terminal, already started, for the host to show in a tab. */
  interface RunnerTerminalTab {
    repoPath: string;
    terminal: TerminalSpawned;
    launcher: RunnerLauncher | "shell";
    title: string;
    /** The runner session it shows, so its tab can reconnect it. */
    runnerSessionId?: string;
  }

  let {
    active = true,
    onOpenTerminalTab,
  }: {
    active?: boolean;
    /** Resolves false when the tab was refused and the host has said why. */
    onOpenTerminalTab?: (tab: RunnerTerminalTab) => Promise<boolean>;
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
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let busyId = $state<string | null>(null);

  // Add runner form
  let newAlias = $state("");
  let newLabel = $state("");
  let newHostKey = $state("");
  let newHostCa = $state("");
  /** Hosts ssh already knows, offered while the alias is typed. */
  let sshHosts = $state<string[]>([]);
  const hostSuggestions = $derived(suggestedHosts(sshHosts, runners));

  /** Failed checks by runner. The backend keeps the last good probe, so a host that is down is only known here. */
  let reach = $state<Record<string, ReachFailure>>({});
  /** Runners being checked now; several can be at once. */
  let probing = $state<ReadonlySet<string>>(new Set());
  let checkingAll = $state(false);

  let renamingId = $state<string | null>(null);
  let renameLabel = $state("");

  // Start session form
  let startRunnerId = $state("");
  let startLauncher = $state<RunnerLauncher>("claude");
  let startMode = $state<RunnerPermissionMode>("ask");
  let startPrompt = $state("");
  /** A named sign-in account for this start; blank uses the host's own setting. */
  let startAccount = $state("");
  /** The accounts this start can pick from; empty hides the picker. */
  const startChoices = $derived(startSigninChoices(approvals, startRunnerId, startLauncher));
  /** The review on screen and the repository its work is in, which stays when the open one changes. */
  let openReview = $state<{ repoPath: string; review: SnapshotReview } | null>(null);
  /** Brought-back work of the open repository that waits for a review; null when it could not be read. */
  let quarantine = $state<RunnerQuarantineEntry[] | null>([]);

  // Cloud VMs config & budget form
  let budgetCapDollars = $state("50");
  let cfgRegion = $state("us-east-1");
  let cfgProfile = $state("");
  let cfgOwnerTag = $state("solo");
  let cfgInstanceType = $state("t3.large");
  let cfgIdleSeconds = $state("3600");

  // Provision VM form
  let vmAlias = $state("");
  let vmLabel = $state("");
  let vmSize = $state<(typeof VM_SIZES)[number]>("medium");
  let vmRegion = $state("us-east-1");
  let vmIdleSeconds = $state("3600");
  /** Blank uses the configured lifetime, else 24 hours (`DEFAULT_MAX_LIFETIME_S`). */
  let vmMaxLifetimeHours = $state("");
  const defaultLifetimeHours = $derived(Math.ceil((cloudConfig?.max_lifetime_s ?? 24 * 3600) / 3600));
  // Only used when the configured instance type is one Waylode has no price for.
  // `<input type="number">` binds a number, or null once cleared.
  let vmHourlyCents = $state<string | number | null>("");
  let teardownConfirmId = $state<string | null>(null);

  /** Switching repositories starts a new read; an older one must not draw over it. */
  let refreshTicket = 0;
  /** Counts changes to the runners' rows, so a slow refresh does not undo one made meanwhile. */
  let runnerEdits = 0;

  async function refreshAll() {
    const ticket = ++refreshTicket;
    const edits = runnerEdits;
    loading = true;
    error = null;
    try {
      const [nextStatus, nextRunners, nextSessions, nextBudget, nextCfg] = await Promise.all([
        getRunnerStatus(),
        listRunners(),
        listRunnerSessions($currentRepoPath),
        getProvisionStatus(),
        getCloudVmsConfig(),
      ]);
      // The sessions read asks every host, which takes a while when one is down.
      const settled = await settledRunners(nextRunners, edits !== runnerEdits, listRunners);
      if (ticket !== refreshTicket) return;
      const labels = new Map(settled.map((r) => [r.id, r.label]));
      status = nextStatus;
      runners = settled;
      sessions = nextSessions.map((s) => ({ ...s, runner_label: labels.get(s.runner_id) ?? s.runner_label }));
      budget = nextBudget;
      cloudConfig = nextCfg;
      if (!startRunnerId && settled[0]) {
        startRunnerId = settled[0].id;
      }
      if (nextCfg) {
        cfgRegion = nextCfg.region || "us-east-1";
        cfgProfile = nextCfg.profile || "";
        cfgOwnerTag = nextCfg.owner_tag || "solo";
        cfgInstanceType = nextCfg.instance_type ?? "t3.large";
        cfgIdleSeconds = String(nextCfg.idle_destroy_after_s ?? 3600);
        budgetCapDollars = String(Math.round((nextCfg.monthly_budget_cap_cents || nextBudget.monthly_cap_cents || 5000) / 100));
      }
    } catch (err) {
      if (ticket !== refreshTicket) return;
      error = formatError(err);
    } finally {
      if (ticket === refreshTicket) loading = false;
    }
    void refreshQuarantine();
    // After the rest has rendered: the approvals read asks ssh about every approved host.
    void refreshApprovals();
  }

  async function refreshQuarantine() {
    const repo = $currentRepoPath;
    const listed = repo ? await listRunnerQuarantine(repo).catch(() => null) : [];
    if (repo === $currentRepoPath) quarantine = listed;
  }

  $effect(() => {
    if (active) void refreshAll();
  });

  $effect(() => {
    // Suggestions only: a failed read leaves the field to be typed.
    if (active) void maviClient.sshHosts().then((list) => (sshHosts = list)).catch(() => {});
  });

  /** Runners whose sign-in tab was opened, each checked once when the panel is back on screen. */
  let awaitingSignin: string[] = [];
  $effect(() => {
    if (!active) return;
    const ids = awaitingSignin;
    awaitingSignin = [];
    untrack(() => { for (const id of ids) void checkRunner(id); });
  });

  onMount(() => {
    if (active && !status && !loading) void refreshAll();
  });

  async function handleAddRunner(event: SubmitEvent) {
    event.preventDefault();
    if (!newAlias.trim()) {
      error = "Enter an ~/.ssh/config Host alias.";
      return;
    }
    const pinError = pinInputError(newHostKey, newHostCa, isValidHostPublicKeyFormat);
    if (pinError) {
      error = pinError;
      return;
    }
    // A CA line is taken from either field; `pinInputError` refused both at once.
    const routed = routeAddRunnerHostKey(newHostKey);
    const hostPublicKey = routed.hostPublicKey;
    const hostCaLine = routed.hostCaLine ?? (newHostCa.trim() || null);
    busyId = "add-runner";
    error = null;
    notice = null;
    try {
      const how = hostPublicKey
        ? "with the host key you pinned"
        : hostCaLine
          ? "with the host CA you pinned"
          : "with the host key you confirmed. If the dialog said none is pinned, approving this host needs its key pasted";
      const added = await addRunner(newAlias, newLabel || null, hostPublicKey, hostCaLine);
      runnerEdits++;
      runners = [...runners, added];
      if (!startRunnerId) startRunnerId = added.id;
      newAlias = "";
      newLabel = "";
      newHostKey = "";
      newHostCa = "";
      notice = added.last_probe
        ? `Added SSH runner "${added.label}" ${how}.`
        : `Added SSH runner "${added.label}" without a check. Sign in to it, then probe it.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  /** The host answered since its last failed check. */
  function clearReach(runnerId: string) {
    const { [runnerId]: _cleared, ...rest } = reach;
    reach = rest;
  }

  /** Checks one runner and keeps the outcome on its row, so checks running together never overwrite each other. */
  async function checkRunner(runnerId: string) {
    if (probing.has(runnerId)) return null;
    probing = new Set([...probing, runnerId]);
    try {
      const probe = await probeRunner(runnerId);
      runnerEdits++;
      runners = runners.map((r) => (r.id === runnerId ? { ...r, last_probe: probe } : r));
      clearReach(runnerId);
      return probe;
    } catch (err) {
      reach = { ...reach, [runnerId]: reachFailure(err) };
      return null;
    } finally {
      probing = new Set([...probing].filter((id) => id !== runnerId));
    }
  }

  async function handleProbe(runnerId: string) {
    error = null;
    notice = null;
    const probe = await checkRunner(runnerId);
    if (probe) notice = probeNotice(probe);
  }

  /** Only ever on a click: each check runs commands on the host. */
  async function handleCheckAll() {
    if (checkingAll) return;
    checkingAll = true;
    error = null;
    notice = null;
    try {
      await runLimited(runners.map((r) => r.id), MAX_PARALLEL_CHECKS, async (id) => { await checkRunner(id); });
    } finally {
      checkingAll = false;
    }
  }

  function startRename(runner: RunnerView) {
    renamingId = runner.id;
    renameLabel = runner.label;
  }

  /** Closes the form and hands the keyboard back to the row's rename button. */
  function endRename() {
    const id = renamingId;
    renamingId = null;
    void tick().then(() => document.getElementById(`runner-rename-${id}`)?.focus());
  }

  function escapeRename(event: KeyboardEvent) {
    if (event.key !== "Escape") return;
    event.stopPropagation();
    endRename();
  }

  function focusRename(input: HTMLInputElement) {
    input.focus();
    input.select();
  }

  async function handleRename(event: SubmitEvent, runnerId: string) {
    event.preventDefault();
    if (!renameLabel.trim()) {
      error = "Enter a name for the runner.";
      return;
    }
    busyId = `rename:${runnerId}`;
    error = null;
    notice = null;
    try {
      const renamed = await renameRunner(runnerId, renameLabel);
      runnerEdits++;
      runners = runners.map((r) => (r.id === runnerId ? { ...r, label: renamed.label } : r));
      sessions = sessions.map((s) => (s.runner_id === runnerId ? { ...s, runner_label: renamed.label } : s));
      if (renamingId === runnerId) endRename();
      // The approvals name the runner too.
      void refreshApprovals();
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
      runnerEdits++;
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
      clearReach(started.session.runner_id);
      sessions = [started.session, ...sessions];
      startPrompt = "";
      const startedNotice = `Started remote ${started.session.launcher} session ${started.session.id}`;
      notice = `${startedNotice}.`;
      if (await showTerminalTab(started.session, started.terminal, repo)) notice = `${startedNotice} (tab ${started.terminal.id}).`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  /**
   * Shows a started or reconnected session's terminal in a tab of its
   * repository's dock. The session is running either way, so a tab that could
   * not open is said without taking back the notice.
   */
  async function showTerminalTab(session: RunnerSession | undefined, terminal: TerminalSpawned, fallbackRepo: string): Promise<boolean> {
    if (!onOpenTerminalTab) return false;
    const launcher: RunnerLauncher = session?.launcher === "codex" ? "codex" : "claude";
    try {
      return await onOpenTerminalTab({
        repoPath: session?.repo_path || fallbackRepo,
        terminal,
        launcher,
        title: `${launcher} · ${session?.runner_label || terminal.id}`,
        runnerSessionId: session?.id,
      });
    } catch (err) {
      error = `The session is running, but its terminal tab did not open: ${formatError(err)}`;
      return false;
    }
  }

  /** Opens ssh to the host in a tab of the open repository, for the person to answer its prompts. */
  async function handleSignin(runner: RunnerView) {
    const repo = $currentRepoPath;
    if (!repo) {
      error = "Open a repository first to show the sign-in tab.";
      return;
    }
    if (!onOpenTerminalTab) return;
    busyId = `runner-signin:${runner.id}`;
    error = null;
    notice = null;
    try {
      const terminal = await signinRunner({ runnerId: runner.id, repoPath: repo });
      awaitingSignin = [...awaitingSignin.filter((id) => id !== runner.id), runner.id];
      await onOpenTerminalTab({ repoPath: repo, terminal, launcher: "shell", title: `Sign in · ${runner.label}` });
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleReconnect(sessionId: string) {
    busyId = `reconnect:${sessionId}`;
    error = null;
    try {
      const session = sessions.find((s) => s.id === sessionId);
      const term = await reconnectRunnerSession({ sessionId });
      if (session) clearReach(session.runner_id);
      notice = `Reconnected session ${sessionId}.`;
      if (await showTerminalTab(session, term, $currentRepoPath ?? "")) notice = `Reconnected session ${sessionId} in terminal tab ${term.id}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  /** Closes the connection a sign-in to the host left open. */
  async function handleEndSignin(runner: RunnerView) {
    busyId = `runner-signin-end:${runner.id}`;
    error = null;
    notice = null;
    try {
      const ended = await endRunnerSignin(runner.id);
      awaitingSignin = awaitingSignin.filter((id) => id !== runner.id);
      notice = ended ? `Ended the sign-in to ${runner.label}.` : `No sign-in to ${runner.label} was open.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleStopSession(sessionId: string) {
    busyId = `stop:${sessionId}`;
    error = null;
    try {
      const outcome = await stopRunnerSession(sessionId);
      notice = `${outcome.result}: ${outcome.detail}`;
      sessions = await listRunnerSessions($currentRepoPath);
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleBringBack(sessionId: string) {
    busyId = `bringback:${sessionId}`;
    error = null;
    try {
      const review = await bringBackRunnerSession(sessionId);
      openReview = {
        repoPath: sessions.find((s) => s.id === sessionId)?.repo_path || ($currentRepoPath ?? ""),
        review,
      };
      void refreshQuarantine();
      notice = `Brought back ${review.files_total} file(s) to quarantine ref ${review.quarantine_ref}${review.files_truncated ? " (the list shown is partial)" : ""}.`;
      sessions = await listRunnerSessions($currentRepoPath);
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function handleReview(id: string) {
    const repo = $currentRepoPath;
    if (!repo) return;
    busyId = `review:${id}`;
    error = null;
    try {
      openReview = { repoPath: repo, review: await reviewRunnerQuarantine(repo, id) };
    } catch (err) {
      error = formatError(err);
      void refreshQuarantine();
    } finally {
      busyId = null;
    }
  }

  /** The reviewed work was accepted or discarded, so its entry is gone. */
  function handleSettled(message: string) {
    openReview = null;
    notice = message;
    void refreshQuarantine();
  }

  async function handleCleanup(sessionId: string) {
    busyId = `cleanup:${sessionId}`;
    error = null;
    try {
      await cleanupRunnerSession(sessionId);
      sessions = sessions.filter((s) => s.id !== sessionId);
      notice = `Cleaned up remote files for session ${sessionId}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function refreshApprovals() {
    // A failed read shows "could not be read", never an empty list.
    approvals = await listRunnerApprovals().catch(() => null);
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
      instance_type: cfgInstanceType.trim() || null,
      idle_destroy_after_s: idle.value,
      // Not in this form: kept, since it sets what each VM reserves.
      max_lifetime_s: cloudConfig?.max_lifetime_s ?? null,
    };
    busyId = "save-cloud-cfg";
    error = null;
    notice = null;
    try {
      cloudConfig = await saveCloudVmsConfig(input);
      budget = await setProvisionBudget(capCents);
      notice = `Saved BYOK AWS cloud-vms.json (${cloudConfig.region}, cap ${formatCentsUsd(capCents)}/mo).`;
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
        max_lifetime_s: vmMaxLifetimeHours ? Number(vmMaxLifetimeHours) * 3600 : null,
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
      disabled={loading}
      onclick={() => void refreshAll()}
      data-testid="runners-refresh"
    >
      <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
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
      <div class="flex items-center justify-between gap-2">
        <h4 class="gp-label flex items-center gap-1.5">
          <Server size={12} />
          <span>BYOK SSH Runners ({runners.length})</span>
        </h4>
        {#if runners.length > 0}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={checkingAll}
            onclick={() => void handleCheckAll()}
            data-testid="runners-check-all"
          >
            <Wrench size={11} />
            <span>Check all</span>
          </button>
        {/if}
      </div>

      <form class="gp-card p-3 flex flex-col gap-2 bg-background/60" onsubmit={handleAddRunner}>
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
          <input
            type="text"
            class="gp-field"
            placeholder="SSH Host alias (e.g. devbox)"
            bind:value={newAlias}
            aria-label="SSH Host alias"
            list="runner-ssh-hosts"
            autocomplete="off"
            spellcheck="false"
            data-testid="runner-alias-input"
          />
          <datalist id="runner-ssh-hosts">
            {#each hostSuggestions as host (host)}<option value={host}></option>{/each}
          </datalist>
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
          placeholder="Host public key (optional, e.g. ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA…) or @cert-authority line"
          bind:value={newHostKey}
          aria-label="Pinned SSH host public key or host CA line"
          data-testid="runner-hostkey-input"
        />
        <input
          type="text"
          class="gp-field font-mono text-micro"
          placeholder="Host CA line (optional, e.g. @cert-authority devbox ssh-ed25519 AAAA…)"
          bind:value={newHostCa}
          aria-label="SSH host CA line"
          data-testid="runner-hostca-input"
        />
        <div class="flex items-center justify-between gap-2">
          <span class="text-micro text-textMuted">Leave blank to use your known hosts, or to check the fingerprint in a native dialog (no TOFU). A host behind a proxy needs its key pasted.</span>
          <button
            type="submit"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={busyId === "add-runner"}
            data-testid="runner-add-btn"
          >
            <Plus size={11} />
            <span>Add runner</span>
          </button>
        </div>
      </form>

      {#if runners.length === 0}
        <p class="text-meta text-textMuted" data-testid="runners-empty">
          No SSH runners registered yet. Add an <code class="font-mono">~/.ssh/config</code> host alias above.
        </p>
      {:else}
        <ul class="flex flex-col gap-2">
          {#each runners as runner (runner.id)}
            <li class="gp-card p-2.5 flex flex-col gap-1.5 bg-background/40" data-testid="runner-row">
              <div class="flex items-center justify-between gap-2">
                <div class="min-w-0">
                  {#if renamingId === runner.id}
                    <form
                      class="flex items-center gap-1"
                      onsubmit={(event) => void handleRename(event, runner.id)}
                    >
                      <input
                        type="text"
                        class="gp-field"
                        bind:value={renameLabel}
                        use:focusRename
                        onkeydown={escapeRename}
                        aria-label={`New name for ${runner.label}`}
                        data-testid="runner-rename-input"
                      />
                      <button type="submit" class="gp-btn" data-size="sm" onkeydown={escapeRename} disabled={busyId === `rename:${runner.id}`}>Save</button>
                      <button type="button" class="gp-btn" data-size="sm" onkeydown={escapeRename} onclick={endRename}>Cancel</button>
                    </form>
                  {:else}
                    <div class="text-xs font-medium text-textPrimary truncate">
                      {runner.label} <span class="text-micro font-mono text-textMuted">({runner.alias})</span>
                    </div>
                  {/if}
                  <div class="text-micro text-textMuted font-mono truncate">{runner.target} · {runner.origin}</div>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  {#if onOpenTerminalTab && offersSignin(runner, reach[runner.id])}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busyId === `runner-signin:${runner.id}`}
                      onclick={() => void handleSignin(runner)}
                      aria-label={`Sign in to ${runner.label}`}
                      aria-describedby={`runner-signin-note-${runner.id}`}
                      data-testid="runner-signin-btn"
                    >
                      <LogIn size={11} />
                      <span>Sign in…</span>
                    </button>
                  {/if}
                  {#if status?.multiplexing}
                    <!-- Always there: once a sign-in worked, "Sign in…" is no longer offered. -->
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busyId === `runner-signin-end:${runner.id}`}
                      onclick={() => void handleEndSignin(runner)}
                      aria-label={`End sign-in to ${runner.label}`}
                      title="Close the connection a sign-in left open. Sessions that use it disconnect; their agents keep running on the host."
                      data-testid="runner-signin-end-btn"
                    >
                      <LogOut size={11} />
                      <span>End sign-in</span>
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={probing.has(runner.id)}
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
                    onclick={() => startRename(runner)}
                    aria-label={`Rename runner ${runner.label}`}
                    id={`runner-rename-${runner.id}`}
                    data-testid="runner-rename-btn"
                  >
                    <Pencil size={12} />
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
                    <Trash2 size={12} />
                  </button>
                </div>
              </div>
              <RunnerReach failure={reach[runner.id] ?? null} probe={runner.last_probe} />
              {#if onOpenTerminalTab && offersSignin(runner, reach[runner.id])}
                <p class="text-micro text-textMuted" id={`runner-signin-note-${runner.id}`}>
                  Sign in opens ssh in a terminal tab so you can answer its prompts. Waylode then reuses that connection
                  for up to 10 minutes after its last use, or until you choose End sign-in.
                </p>
              {/if}
              {#if runner.last_probe}
                <div class="flex flex-wrap items-center gap-1.5 text-micro">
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

    <!-- Right column: Cloud VMs BYOK AWS + Budget + Sessions -->
    <div class="flex flex-col gap-3">
      <h4 class="gp-label flex items-center gap-1.5">
        <Cloud size={12} />
        <span>Cloud VMs (AWS, helper required)</span>
      </h4>
      <p id="cloud-helper-note" class="text-meta text-textMuted" data-testid="cloud-helper-note">
        Creating or tearing down a VM needs <code class="font-mono">gitpulse-cloud</code>, a separate helper that does not come with Waylode. You can save the settings below without it.
      </p>

      {#if budget}
        <div class="gp-card p-3 flex flex-col gap-1.5 bg-background/60" data-testid="cloud-budget-card">
          <div class="flex items-center justify-between text-meta">
            <span class="font-medium text-textPrimary">Reserved for <span data-testid="cloud-budget-period">{budget.period_ym}</span> (UTC) / cap</span>
            <span class="font-mono text-textMuted">
              {formatCentsUsd(budget.current_spend_cents)} / {budget.cap_set ? formatCentsUsd(budget.monthly_cap_cents) : "not set"}
              ({formatCentsUsd(budget.remaining_cents)} remaining)
            </span>
          </div>
          <div class="text-micro text-textMuted" data-testid="cloud-budget-honesty">
            Each VM reserves its whole maximum lifetime at launch, at the hourly price from Waylode's table or the value you typed. Teardown in the same UTC month returns the unused hours, and each UTC month starts from zero. It is not AWS billing.
          </div>
          {#if cloudConfig}
            <div class="text-micro text-textMuted">
              Config: {cloudConfig.configured ? `${cloudConfig.provider} · ${cloudConfig.region} · profile "${cloudConfig.profile}"` : "cloud-vms.json not configured yet"}
            </div>
          {/if}
        </div>
      {/if}

      <form class="gp-card p-3 flex flex-col gap-2 bg-background/60" onsubmit={handleSaveCloudConfig}>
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
          <button type="submit" class="gp-btn" data-size="sm" disabled={busyId === "save-cloud-cfg"} data-testid="cloud-config-save">
            Save Cloud VM config
          </button>
        </div>
      </form>

      <form class="gp-card p-3 flex flex-col gap-2 bg-background/60" onsubmit={handleProvisionVm}>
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
        <select class="gp-select" bind:value={vmMaxLifetimeHours} aria-label="VM maximum lifetime" data-testid="vm-max-lifetime-select">
          <option value="">Maximum lifetime: {defaultLifetimeHours}h (default)</option>
          {#each VM_LIFETIME_HOURS as hours (hours)}
            <option value={String(hours)}>Maximum lifetime: {hours}h</option>
          {/each}
        </select>
        <p class="text-micro text-textMuted" data-testid="vm-lifetime-note">
          Launch reserves all {vmMaxLifetimeHours || defaultLifetimeHours}h against the monthly cap; choose a shorter lifetime to reserve less.
        </p>
        <div class="flex justify-end">
          <button
            type="submit"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={!vmAlias.trim() || !vmLabel.trim() || busyId === "provision-vm"}
            aria-describedby="cloud-helper-note"
            data-testid="provision-create-btn"
          >
            <Cpu size={11} />
            <span>Provision VM</span>
          </button>
        </div>
      </form>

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
                    {vm.region ?? "?"} · {vm.size ?? "?"} · {vm.hourly_cost_usd} · {formatCentsUsd(vm.reserved_cents)} reserved · {vm.live_sessions} live · {vm.not_brought_back} unquarantined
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
    <h4 class="gp-label">Remote Sessions ({sessions.length})</h4>
    {#if sessions.length === 0}
      <p class="text-meta text-textMuted">No tracked remote runner sessions for this workspace.</p>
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
              {#if session.attached}
                <span class="gp-chip" data-tone="warn" title="Reconnect adds one more view: each shows the same screen and can type into it" data-testid="runner-session-attached">
                  Open in {session.attached} {session.attached === 1 ? "place" : "places"}
                </span>
              {/if}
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
                <Trash2 size={11} />
                <span>Cleanup</span>
              </button>
            </div>
          </li>
        {/each}
      </ul>
    {/if}
  </div>

  {#if quarantine === null}
    <p class="text-meta text-textMuted" data-testid="runner-quarantine-unread">
      Couldn't read the work waiting for review. Refresh to try again.
    </p>
  {:else if quarantine.length > 0}
    <div class="flex flex-col gap-2" data-testid="runner-quarantine-list">
      <h4 class="gp-label">Waiting for review ({quarantine.length})</h4>
      <ul class="flex flex-col gap-1.5">
        {#each quarantine as entry (entry.id)}
          <li class="gp-card p-2.5 flex items-center justify-between gap-2 bg-background/40">
            <span class="text-micro text-textMuted font-mono truncate">{entry.lane} · {entry.tip_oid.slice(0, 8)}</span>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busyId === `review:${entry.id}`}
              onclick={() => void handleReview(entry.id)}
              aria-label={`Review ${entry.lane} at ${entry.tip_oid.slice(0, 8)}`}
            >
              Review
            </button>
          </li>
        {/each}
      </ul>
    </div>
  {/if}

  {#if openReview}
    {#key openReview.review.id}
      <BringBackReview
        review={openReview.review}
        repoPath={openReview.repoPath}
        onSettled={handleSettled}
        onClose={() => (openReview = null)}
      />
    {/key}
  {/if}
</section>
