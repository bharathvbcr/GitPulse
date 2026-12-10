import { SvelteMap } from "svelte/reactivity";
import { beginGeneration } from "../async/guard";
import {
  addRunner as addRunnerIpc,
  bringBackRunnerSession as bringBackRunnerSessionIpc,
  cleanupRunnerSession as cleanupRunnerSessionIpc,
  createProvisionedVm as createProvisionedVmIpc,
  formatCentsUsd,
  getCloudVmsConfig as getCloudVmsConfigIpc,
  getProvisionStatus as getProvisionStatusIpc,
  getRunnerStatus as getRunnerStatusIpc,
  grantRunnerApproval as grantRunnerApprovalIpc,
  isValidHostPublicKeyFormat,
  listRunnerApprovals as listRunnerApprovalsIpc,
  listRunnerSessions as listRunnerSessionsIpc,
  listRunners as listRunnersIpc,
  parseBudgetCapCents,
  parseWholeNumber,
  probeNotice,
  probeRunner as probeRunnerIpc,
  reconnectRunnerSession as reconnectRunnerSessionIpc,
  removeRunner as removeRunnerIpc,
  removeRunnerMacSigninToken as removeRunnerMacSigninTokenIpc,
  revokeRunnerApproval as revokeRunnerApprovalIpc,
  saveCloudVmsConfig as saveCloudVmsConfigIpc,
  saveRunnerMacSigninToken as saveRunnerMacSigninTokenIpc,
  setProvisionBudget as setProvisionBudgetIpc,
  setRunnerMacSignin as setRunnerMacSigninIpc,
  startRunnerSession as startRunnerSessionIpc,
  stopRunnerSession as stopRunnerSessionIpc,
  teardownProvisionedVm as teardownProvisionedVmIpc,
  type ApprovalList,
  type ApprovalTier,
  type CloudVmsConfigInput,
  type CloudVmsConfigView,
  type ProvisionBudgetView,
  type ProvisionRequest,
  type RunnerLauncher,
  type RunnerPermissionMode,
  type RunnerSession,
  type RunnerStarted,
  type RunnerStatus,
  type RunnerView,
  type SnapshotReview,
} from "./client";
import { formatError } from "../ui/formatError";

export const MAX_CACHED_REPOS = 16;

const GLOBAL_SESSIONS_KEY = "";

export interface CloudConfigDraft {
  region: string;
  profile: string;
  ownerTag: string;
  instanceType: string;
  budgetCapDollars: string;
  idleSeconds: string;
}

export interface RunnerSessionsSlice {
  repoPath: string | null;
  sessions: RunnerSession[];
  lastBringBack: SnapshotReview | null;
  loaded: boolean;
  loading: boolean;
  syncing: boolean;
  error: string | null;
}

export interface RunnersStoreDeps {
  getRunnerStatus?: typeof getRunnerStatusIpc;
  listRunners?: typeof listRunnersIpc;
  listRunnerSessions?: typeof listRunnerSessionsIpc;
  getProvisionStatus?: typeof getProvisionStatusIpc;
  getCloudVmsConfig?: typeof getCloudVmsConfigIpc;
  listRunnerApprovals?: typeof listRunnerApprovalsIpc;
  addRunner?: typeof addRunnerIpc;
  probeRunner?: typeof probeRunnerIpc;
  removeRunner?: typeof removeRunnerIpc;
  startRunnerSession?: typeof startRunnerSessionIpc;
  reconnectRunnerSession?: typeof reconnectRunnerSessionIpc;
  stopRunnerSession?: typeof stopRunnerSessionIpc;
  bringBackRunnerSession?: typeof bringBackRunnerSessionIpc;
  cleanupRunnerSession?: typeof cleanupRunnerSessionIpc;
  grantRunnerApproval?: typeof grantRunnerApprovalIpc;
  revokeRunnerApproval?: typeof revokeRunnerApprovalIpc;
  setRunnerMacSignin?: typeof setRunnerMacSigninIpc;
  saveRunnerMacSigninToken?: typeof saveRunnerMacSigninTokenIpc;
  removeRunnerMacSigninToken?: typeof removeRunnerMacSigninTokenIpc;
  saveCloudVmsConfig?: typeof saveCloudVmsConfigIpc;
  setProvisionBudget?: typeof setProvisionBudgetIpc;
  createProvisionedVm?: typeof createProvisionedVmIpc;
  teardownProvisionedVm?: typeof teardownProvisionedVmIpc;
  maxCachedRepos?: number;
}

function defaultDraft(): CloudConfigDraft {
  return {
    region: "us-east-1",
    profile: "",
    ownerTag: "solo",
    instanceType: "t3.large",
    budgetCapDollars: "50",
    idleSeconds: "3600",
  };
}

function draftFromConfig(
  cfg: CloudVmsConfigView,
  budget: ProvisionBudgetView | null,
): CloudConfigDraft {
  return {
    region: cfg.region || "us-east-1",
    profile: cfg.profile || "",
    ownerTag: cfg.owner_tag || "solo",
    instanceType: cfg.instance_type ?? "t3.large",
    idleSeconds: String(cfg.idle_destroy_after_s ?? 3600),
    budgetCapDollars: String(
      Math.round((cfg.monthly_budget_cap_cents || budget?.monthly_cap_cents || 5000) / 100),
    ),
  };
}

function draftsEqual(a: CloudConfigDraft, b: CloudConfigDraft): boolean {
  return (
    a.region === b.region &&
    a.profile === b.profile &&
    a.ownerTag === b.ownerTag &&
    a.instanceType === b.instanceType &&
    a.budgetCapDollars === b.budgetCapDollars &&
    a.idleSeconds === b.idleSeconds
  );
}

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
    (a.instance_type ?? null) === (b.instance_type ?? null) &&
    (a.idle_destroy_after_s ?? null) === (b.idle_destroy_after_s ?? null)
  );
}

function emptySessionsSlice(repoPath: string | null): RunnerSessionsSlice {
  return {
    repoPath,
    sessions: [],
    lastBringBack: null,
    loaded: false,
    loading: false,
    syncing: false,
    error: null,
  };
}

function normalizeRepoKey(repoPath: string | null | undefined): string {
  const trimmed = repoPath?.trim() ?? "";
  return trimmed ? trimmed : GLOBAL_SESSIONS_KEY;
}

function accountLabel(account: string | null): string {
  return account ? `the '${account}' account` : "the unnamed token";
}

export function createRunnersStore(deps: RunnersStoreDeps = {}) {
  const api = {
    getRunnerStatus: deps.getRunnerStatus ?? getRunnerStatusIpc,
    listRunners: deps.listRunners ?? listRunnersIpc,
    listRunnerSessions: deps.listRunnerSessions ?? listRunnerSessionsIpc,
    getProvisionStatus: deps.getProvisionStatus ?? getProvisionStatusIpc,
    getCloudVmsConfig: deps.getCloudVmsConfig ?? getCloudVmsConfigIpc,
    listRunnerApprovals: deps.listRunnerApprovals ?? listRunnerApprovalsIpc,
    addRunner: deps.addRunner ?? addRunnerIpc,
    probeRunner: deps.probeRunner ?? probeRunnerIpc,
    removeRunner: deps.removeRunner ?? removeRunnerIpc,
    startRunnerSession: deps.startRunnerSession ?? startRunnerSessionIpc,
    reconnectRunnerSession: deps.reconnectRunnerSession ?? reconnectRunnerSessionIpc,
    stopRunnerSession: deps.stopRunnerSession ?? stopRunnerSessionIpc,
    bringBackRunnerSession: deps.bringBackRunnerSession ?? bringBackRunnerSessionIpc,
    cleanupRunnerSession: deps.cleanupRunnerSession ?? cleanupRunnerSessionIpc,
    grantRunnerApproval: deps.grantRunnerApproval ?? grantRunnerApprovalIpc,
    revokeRunnerApproval: deps.revokeRunnerApproval ?? revokeRunnerApprovalIpc,
    setRunnerMacSignin: deps.setRunnerMacSignin ?? setRunnerMacSigninIpc,
    saveRunnerMacSigninToken: deps.saveRunnerMacSigninToken ?? saveRunnerMacSigninTokenIpc,
    removeRunnerMacSigninToken: deps.removeRunnerMacSigninToken ?? removeRunnerMacSigninTokenIpc,
    saveCloudVmsConfig: deps.saveCloudVmsConfig ?? saveCloudVmsConfigIpc,
    setProvisionBudget: deps.setProvisionBudget ?? setProvisionBudgetIpc,
    createProvisionedVm: deps.createProvisionedVm ?? createProvisionedVmIpc,
    teardownProvisionedVm: deps.teardownProvisionedVm ?? teardownProvisionedVmIpc,
  };
  const maxCachedRepos = Math.max(1, deps.maxCachedRepos ?? MAX_CACHED_REPOS);

  // Domain 1: Global runner & Cloud VM state
  let status = $state<RunnerStatus | null>(null);
  let runners = $state<RunnerView[]>([]);
  let budget = $state<ProvisionBudgetView | null>(null);
  let approvals = $state<ApprovalList | null>(null);
  // True until the first approvals read settles, so "couldn't be read" is never shown for "not read yet".
  let approvalsPending = $state(true);
  let savedCloudConfig = $state<CloudVmsConfigView | null>(null);
  let draftCloudConfig = $state<CloudConfigDraft>(defaultDraft());
  let draftBaseline = defaultDraft();
  let draftDirty = $state(false);
  let hasRemoteConfigUpdate = $state(false);
  let globalLoaded = $state(false);
  let loading = $state(false);
  let syncing = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let busyId = $state<string | null>(null);

  const globalGen = beginGeneration();
  const approvalsGen = beginGeneration();
  let globalInFlight: Promise<void> | null = null;

  // Domain 2: Repository-keyed runner sessions & bring-back cache
  const sessionSlices = new SvelteMap<string, RunnerSessionsSlice>();
  const sessionGens = new Map<string, ReturnType<typeof beginGeneration>>();
  const sessionInFlight = new Map<string, Promise<void>>();

  function sessionGenFor(key: string): ReturnType<typeof beginGeneration> {
    let gen = sessionGens.get(key);
    if (!gen) {
      gen = beginGeneration();
      sessionGens.set(key, gen);
    }
    return gen;
  }

  function writeSessionSlice(key: string, slice: RunnerSessionsSlice): RunnerSessionsSlice {
    if (sessionSlices.has(key)) {
      sessionSlices.delete(key);
    }
    sessionSlices.set(key, slice);
    while (sessionSlices.size > maxCachedRepos) {
      const oldest = sessionSlices.keys().next().value;
      if (oldest === undefined || oldest === key) break;
      evictByKey(oldest);
    }
    return slice;
  }

  function ensureSessionSlice(key: string): RunnerSessionsSlice {
    const existing = sessionSlices.get(key);
    if (existing) return existing;
    return writeSessionSlice(key, emptySessionsSlice(key || null));
  }

  function patchSessionSlice(key: string, patch: Partial<RunnerSessionsSlice>): RunnerSessionsSlice {
    const current = ensureSessionSlice(key);
    return writeSessionSlice(key, { ...current, ...patch, repoPath: key || null });
  }

  function getSessionsSlice(repoPath: string | null | undefined): RunnerSessionsSlice {
    const key = normalizeRepoKey(repoPath);
    return sessionSlices.get(key) ?? emptySessionsSlice(key || null);
  }

  function hasSessionsSlice(repoPath: string | null | undefined): boolean {
    const key = normalizeRepoKey(repoPath);
    return sessionSlices.has(key);
  }

  async function refreshApprovals(): Promise<void> {
    const token = approvalsGen.next();
    // A failed read shows "could not be read", never an empty list.
    const next = await api.listRunnerApprovals().catch(() => null);
    if (!approvalsGen.isCurrent(token)) return;
    approvals = next;
    approvalsPending = false;
  }

  async function refreshGlobal(options?: { force?: boolean }): Promise<void> {
    const force = options?.force ?? false;
    if (!force && globalInFlight) return globalInFlight;

    const token = globalGen.next();
    loading = !globalLoaded;
    syncing = globalLoaded;
    error = null;

    let task!: Promise<void>;
    task = (async () => {
      try {
        const [nextStatus, nextRunners, nextBudget, nextCfg] = await Promise.all([
          api.getRunnerStatus(),
          api.listRunners(),
          api.getProvisionStatus(),
          api.getCloudVmsConfig(),
        ]);
        if (!globalGen.isCurrent(token)) return;

        const previousSaved = savedCloudConfig;
        status = nextStatus;
        runners = nextRunners;
        budget = nextBudget;
        savedCloudConfig = nextCfg;
        globalLoaded = true;

        if (nextCfg) {
          const nextBaseline = draftFromConfig(nextCfg, nextBudget);
          if (!draftDirty) {
            draftBaseline = nextBaseline;
            draftCloudConfig = { ...nextBaseline };
            hasRemoteConfigUpdate = false;
          } else if (
            (previousSaved !== null && !cloudConfigsEqual(previousSaved, nextCfg)) ||
            !draftsEqual(draftBaseline, nextBaseline)
          ) {
            hasRemoteConfigUpdate = true;
          }
        }
      } catch (err) {
        if (!globalGen.isCurrent(token)) return;
        error = formatError(err);
      } finally {
        if (globalGen.isCurrent(token)) {
          loading = false;
          syncing = false;
        }
        if (globalInFlight === task) {
          globalInFlight = null;
        }
      }

      // After the rest has rendered: the approvals read asks ssh about every approved host.
      if (globalGen.isCurrent(token)) {
        void refreshApprovals();
      }
    })();

    globalInFlight = task;
    return task;
  }

  async function refreshSessions(
    repoPath: string | null | undefined,
    options?: { force?: boolean },
  ): Promise<void> {
    const key = normalizeRepoKey(repoPath);
    const repoArg = key || null;
    const force = options?.force ?? false;
    if (!force) {
      const existing = sessionInFlight.get(key);
      if (existing) return existing;
    }

    const gen = sessionGenFor(key);
    const token = gen.next();
    const current = ensureSessionSlice(key);
    patchSessionSlice(key, {
      loading: !current.loaded,
      syncing: current.loaded,
      error: null,
    });

    let task!: Promise<void>;
    task = (async () => {
      try {
        const nextSessions = await api.listRunnerSessions(repoArg);
        if (!gen.isCurrent(token) || !sessionSlices.has(key)) return;
        patchSessionSlice(key, {
          sessions: nextSessions,
          loaded: true,
          loading: false,
          syncing: false,
          error: null,
        });
      } catch (err) {
        if (!gen.isCurrent(token) || !sessionSlices.has(key)) return;
        const msg = formatError(err);
        patchSessionSlice(key, {
          loading: false,
          syncing: false,
          error: msg,
        });
      } finally {
        if (sessionInFlight.get(key) === task) {
          sessionInFlight.delete(key);
        }
      }
    })();

    sessionInFlight.set(key, task);
    return task;
  }

  async function refreshAll(
    repoPath: string | null | undefined,
    options?: { force?: boolean },
  ): Promise<void> {
    await Promise.all([refreshGlobal(options), refreshSessions(repoPath, options)]);
  }

  function updateDraftCloudConfig(patch: Partial<CloudConfigDraft>): void {
    draftCloudConfig = { ...draftCloudConfig, ...patch };
    draftDirty = !draftsEqual(draftCloudConfig, draftBaseline);
  }

  function discardDraftCloudConfig(): void {
    const nextBaseline = savedCloudConfig ? draftFromConfig(savedCloudConfig, budget) : defaultDraft();
    draftBaseline = nextBaseline;
    draftCloudConfig = { ...nextBaseline };
    draftDirty = false;
    hasRemoteConfigUpdate = false;
  }

  async function saveCloudConfig(): Promise<boolean> {
    const cap = parseBudgetCapCents(draftCloudConfig.budgetCapDollars);
    const idle = parseWholeNumber(draftCloudConfig.idleSeconds, "an idle time in seconds", 60);
    if (!cap.ok || !idle.ok) {
      error = (!cap.ok ? cap.error : !idle.ok ? idle.error : "") || "Check the cloud settings.";
      notice = null;
      return false;
    }
    const capCents = cap.value;
    const input: CloudVmsConfigInput = {
      provider: "aws",
      region: draftCloudConfig.region.trim() || "us-east-1",
      profile: draftCloudConfig.profile.trim(),
      owner_tag: draftCloudConfig.ownerTag.trim() || "solo",
      monthly_budget_cap_cents: capCents,
      instance_type: draftCloudConfig.instanceType.trim() || null,
      idle_destroy_after_s: idle.value,
    };
    busyId = "save-cloud-cfg";
    error = null;
    notice = null;
    try {
      const saved = await api.saveCloudVmsConfig(input);
      const nextBudget = await api.setProvisionBudget(capCents);
      // Invalidate any older in-flight global refresh so it cannot overwrite the saved config.
      globalGen.next();
      globalInFlight = null;
      savedCloudConfig = saved;
      budget = nextBudget;
      const nextBaseline = draftFromConfig(saved, nextBudget);
      draftBaseline = nextBaseline;
      draftCloudConfig = { ...nextBaseline };
      draftDirty = false;
      hasRemoteConfigUpdate = false;
      notice = `Saved BYOK AWS cloud-vms.json (${saved.region}, cap ${formatCentsUsd(capCents)}/mo).`;
      return true;
    } catch (err) {
      error = formatError(err);
      return false;
    } finally {
      busyId = null;
    }
  }

  async function addRunner(alias: string, label: string, hostKey: string): Promise<RunnerView | null> {
    if (!alias.trim()) {
      error = "Enter an ~/.ssh/config Host alias.";
      return null;
    }
    if (!isValidHostPublicKeyFormat(hostKey)) {
      error =
        "A pinned SSH host public key (<type> <base64>) is required — Waylode never trusts on first connection (no TOFU).";
      return null;
    }
    busyId = "add-runner";
    error = null;
    notice = null;
    try {
      const added = await api.addRunner(alias, label || null, hostKey);
      runners = [...runners, added];
      notice = `Added SSH runner "${added.label}" with pinned host key.`;
      return added;
    } catch (err) {
      error = formatError(err);
      return null;
    } finally {
      busyId = null;
    }
  }

  async function probeRunner(runnerId: string): Promise<void> {
    busyId = `probe:${runnerId}`;
    error = null;
    notice = null;
    try {
      const probe = await api.probeRunner(runnerId);
      runners = runners.map((r) => (r.id === runnerId ? { ...r, last_probe: probe } : r));
      notice = probeNotice(probe);
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function removeRunner(runnerId: string): Promise<boolean> {
    busyId = `remove:${runnerId}`;
    error = null;
    notice = null;
    try {
      await api.removeRunner(runnerId);
      runners = runners.filter((r) => r.id !== runnerId);
      notice = "Removed runner.";
      return true;
    } catch (err) {
      error = formatError(err);
      return false;
    } finally {
      busyId = null;
    }
  }

  async function startSession(params: {
    repoPath: string | null;
    runnerId: string;
    launcher: RunnerLauncher;
    permissionMode: RunnerPermissionMode;
    prompt: string;
    signinAccount: string | null;
  }): Promise<RunnerStarted | null> {
    const repo = params.repoPath?.trim() ?? "";
    if (!repo) {
      error = "Open a repository first to start a remote runner session.";
      return null;
    }
    if (!params.runnerId) {
      error = "Select a runner first.";
      return null;
    }
    busyId = "start-session";
    error = null;
    notice = null;
    try {
      const started = await api.startRunnerSession({
        repoPath: repo,
        runnerId: params.runnerId,
        launcher: params.launcher,
        permissionMode: params.permissionMode,
        acknowledged: false,
        prompt: params.prompt || null,
        signinAccount: params.signinAccount,
      });
      const key = normalizeRepoKey(repo);
      const current = ensureSessionSlice(key);
      patchSessionSlice(key, {
        sessions: [started.session, ...current.sessions],
        loaded: true,
      });
      notice = `Started remote ${started.session.launcher} session ${started.session.id} (tab ${started.terminal.id}).`;
      return started;
    } catch (err) {
      error = formatError(err);
      return null;
    } finally {
      busyId = null;
    }
  }

  async function reconnectSession(sessionId: string): Promise<void> {
    busyId = `reconnect:${sessionId}`;
    error = null;
    try {
      const term = await api.reconnectRunnerSession({ sessionId });
      notice = `Reconnected session ${sessionId} in terminal tab ${term.id}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function stopSession(repoPath: string | null, sessionId: string): Promise<void> {
    busyId = `stop:${sessionId}`;
    error = null;
    try {
      const outcome = await api.stopRunnerSession(sessionId);
      notice = `${outcome.result}: ${outcome.detail}`;
      await refreshSessions(repoPath, { force: true });
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function bringBackSession(repoPath: string | null, sessionId: string): Promise<void> {
    busyId = `bringback:${sessionId}`;
    error = null;
    try {
      const review = await api.bringBackRunnerSession(sessionId);
      const key = normalizeRepoKey(repoPath);
      patchSessionSlice(key, { lastBringBack: review });
      notice = `Brought back ${review.files_total} file(s) to quarantine ref ${review.quarantine_ref}${review.files_truncated ? " (the list shown is partial)" : ""}.`;
      await refreshSessions(repoPath, { force: true });
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function cleanupSession(repoPath: string | null, sessionId: string): Promise<void> {
    busyId = `cleanup:${sessionId}`;
    error = null;
    try {
      await api.cleanupRunnerSession(sessionId);
      const key = normalizeRepoKey(repoPath);
      const current = ensureSessionSlice(key);
      patchSessionSlice(key, {
        sessions: current.sessions.filter((s) => s.id !== sessionId),
      });
      notice = `Cleaned up remote files for session ${sessionId}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busyId = null;
    }
  }

  async function approvalAction(id: string, run: () => Promise<unknown>, done: string): Promise<void> {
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

  const grantApproval = (runnerId: string, tier: ApprovalTier, remotePath: string | null) =>
    approvalAction(
      "approval-grant",
      () => api.grantRunnerApproval(runnerId, tier, remotePath),
      "Approved. The Mac confirmed it.",
    );

  const revokeApproval = (approvalId: string) =>
    approvalAction(
      `revoke:${approvalId}`,
      () => api.revokeRunnerApproval(approvalId),
      "Approval revoked.",
    );

  const toggleSignin = (approvalId: string, enabled: boolean, account: string | null) =>
    approvalAction(
      `signin:${approvalId}`,
      () => api.setRunnerMacSignin(approvalId, enabled, account),
      enabled
        ? `This host now uses your Mac's Claude sign-in (${accountLabel(account)}).`
        : "This host no longer uses your Mac's Claude sign-in.",
    );

  // The notice never carries the token, and a failed save's message comes from the backend, which redacts it.
  const saveToken = (token: string, account: string | null) =>
    approvalAction(
      "token-save",
      () => api.saveRunnerMacSigninToken(token, account),
      `Sign-in token for ${accountLabel(account)} saved in the Keychain.`,
    );

  const removeToken = (account: string | null) =>
    approvalAction(
      `token-remove:${account ?? ""}`,
      () => api.removeRunnerMacSigninToken(account),
      `Sign-in token for ${accountLabel(account)} removed from the Keychain.`,
    );

  async function provisionVm(req: ProvisionRequest, activeRepoPath?: string | null): Promise<RunnerView | null> {
    busyId = "provision-vm";
    error = null;
    notice = null;
    try {
      const created = await api.createProvisionedVm(req);
      notice = `Provisioned Cloud VM runner "${created.label}" (${created.alias}).`;
      await refreshAll(activeRepoPath ?? null, { force: true });
      return created;
    } catch (err) {
      error = formatError(err);
      return null;
    } finally {
      busyId = null;
    }
  }

  async function teardownVm(
    vmId: string,
    confirmed: boolean,
    activeRepoPath?: string | null,
  ): Promise<boolean> {
    busyId = `teardown:${vmId}`;
    error = null;
    notice = null;
    try {
      const out = await api.teardownProvisionedVm(vmId, confirmed);
      notice = `${out.result}: ${out.detail}`;
      await refreshAll(activeRepoPath ?? null, { force: true });
      return true;
    } catch (err) {
      error = formatError(err);
      return false;
    } finally {
      busyId = null;
    }
  }

  function setError(message: string | null): void {
    error = message;
    if (message) notice = null;
  }

  function evictByKey(key: string): void {
    sessionGens.get(key)?.next();
    sessionGens.delete(key);
    sessionInFlight.delete(key);
    sessionSlices.delete(key);
  }

  function evict(repoPath: string): void {
    const key = normalizeRepoKey(repoPath);
    if (!key) return;
    evictByKey(key);
  }

  function reset(): void {
    globalGen.next();
    approvalsGen.next();
    globalInFlight = null;
    for (const gen of sessionGens.values()) gen.next();
    sessionGens.clear();
    sessionInFlight.clear();
    sessionSlices.clear();
    status = null;
    runners = [];
    budget = null;
    approvals = null;
    approvalsPending = true;
    savedCloudConfig = null;
    draftBaseline = defaultDraft();
    draftCloudConfig = defaultDraft();
    draftDirty = false;
    hasRemoteConfigUpdate = false;
    globalLoaded = false;
    loading = false;
    syncing = false;
    error = null;
    notice = null;
    busyId = null;
  }

  return {
    get status() {
      return status;
    },
    get runners() {
      return runners;
    },
    get budget() {
      return budget;
    },
    get approvals() {
      return approvals;
    },
    get approvalsPending() {
      return approvalsPending;
    },
    get savedCloudConfig() {
      return savedCloudConfig;
    },
    get draftCloudConfig() {
      return draftCloudConfig;
    },
    get draftDirty() {
      return draftDirty;
    },
    get hasRemoteConfigUpdate() {
      return hasRemoteConfigUpdate;
    },
    get globalLoaded() {
      return globalLoaded;
    },
    get loading() {
      return loading;
    },
    get syncing() {
      return syncing;
    },
    get error() {
      return error;
    },
    get notice() {
      return notice;
    },
    get busyId() {
      return busyId;
    },
    get cachedSessionsCount() {
      return sessionSlices.size;
    },
    getSessionsSlice,
    hasSessionsSlice,
    refreshGlobal,
    refreshSessions,
    refreshApprovals,
    refreshAll,
    updateDraftCloudConfig,
    discardDraftCloudConfig,
    saveCloudConfig,
    addRunner,
    probeRunner,
    removeRunner,
    startSession,
    reconnectSession,
    stopSession,
    bringBackSession,
    cleanupSession,
    grantApproval,
    revokeApproval,
    toggleSignin,
    saveToken,
    removeToken,
    provisionVm,
    teardownVm,
    setError,
    evict,
    reset,
  };
}

export type RunnersStore = ReturnType<typeof createRunnersStore>;

export const runnersStore = createRunnersStore();
