/**
 * The remote runner client as the webview sees it.
 *
 * `cmd_runner_start` and `cmd_runner_reconnect` open a terminal tab and take its
 * output channel, so only the terminal view calls them (`start` and `reconnect`
 * below); the Fleet → Machines view asks the dock for a runner tab instead.
 */

import { invoke, ipcErrorKind, readIpcError } from "../ipc/invoke";
import type { RunnerLauncher, RunnerMode } from "./tab";
import type {
  CloudVmsConfigInput,
  CloudVmsConfigView,
  CloudVmView,
  Origin,
  ProbeCheck,
  ProvisionBudgetView,
  ProvisionRequest,
  RunnerProbe,
  RunnerSession,
  RunnerStarted,
  RunnerStatus,
  RunnerView,
  SessionState,
  StopOutcome,
  TeardownOutcome,
  TerminalSpawned,
} from "./client";

const BUILDS = ["present", "absent"] as const;
const CHECK_STATES = ["pass", "fail", "not_run"] as const;
const STOP_RESULTS = ["stopped", "not_running", "unreachable"] as const;
const SESSION_STATES = ["starting", "active", "stop_pending", "ended"] as const satisfies readonly SessionState[];
const ORIGINS = ["user", "provisioned"] as const satisfies readonly Origin[];
const LIVENESS = ["live", "ended", "unknown", "not_asked"] as const;

function wireError(what: string): Error {
  return new Error(`Unexpected ${what} from the backend.`);
}

function obj(raw: unknown, what: string): Record<string, unknown> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) throw wireError(what);
  return raw as Record<string, unknown>;
}

function str(value: unknown, what: string): string {
  if (typeof value !== "string") throw wireError(what);
  return value;
}

function strOrNull(value: unknown, what: string): string | null {
  if (value === null) return null;
  return str(value, what);
}

function bool(value: unknown, what: string): boolean {
  if (typeof value !== "boolean") throw wireError(what);
  return value;
}

function whole(value: unknown, what: string): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) throw wireError(what);
  return value;
}

function wholeOrNull(value: unknown, what: string): number | null {
  if (value === null) return null;
  return whole(value, what);
}

function oneOf<T extends string>(value: unknown, allowed: readonly T[], what: string): T {
  const found = allowed.find((candidate) => candidate === value);
  if (found === undefined) throw wireError(what);
  return found;
}

function list<T>(value: unknown, what: string, each: (item: unknown) => T): T[] {
  if (!Array.isArray(value)) throw wireError(what);
  return value.map(each);
}

function optStr(value: unknown, what: string): string | undefined {
  if (value === undefined || value === null) return undefined;
  return str(value, what);
}

function optWhole(value: unknown, what: string): number | undefined {
  if (value === undefined || value === null) return undefined;
  return whole(value, what);
}

function optStrList(value: unknown, what: string): string[] | undefined {
  if (value === undefined || value === null) return undefined;
  return list(value, what, (item) => str(item, what));
}

/** The refusal code (`sign_in_required`, `labs_disabled`, `host_key_unknown`, …) of a runner error, or null. */
export function refusalCode(error: unknown): string | null {
  const kind: string = readIpcError(error)?.kind ?? ipcErrorKind(error);
  if (kind === "sign_in_required") return "sign_in_required";
  if (kind !== "runner_refused") return null;
  const detail = readIpcError(error)?.detail;
  const code = detail && typeof detail === "object" ? (detail as Record<string, unknown>).code : null;
  return typeof code === "string" ? code : null;
}

function probeCheck(raw: unknown): ProbeCheck {
  const value = obj(raw, "probe check");
  return {
    id: str(value.id, "probe check"),
    status: oneOf(value.status, CHECK_STATES, "probe check"),
    detail: str(value.detail, "probe check"),
    required: bool(value.required, "probe check"),
  };
}

export function runnerProbe(raw: unknown): RunnerProbe {
  const value = obj(raw, "runner probe");
  return {
    at: str(value.at, "runner probe"),
    ready: bool(value.ready, "runner probe"),
    checks: list(value.checks, "runner probe", probeCheck),
    os: strOrNull(value.os, "runner probe"),
    arch: strOrNull(value.arch, "runner probe"),
    free_bytes: wholeOrNull(value.free_bytes, "runner probe"),
  };
}

export function runnerStatus(raw: unknown): RunnerStatus {
  const value = obj(raw, "runner status");
  return {
    build: oneOf(value.build, BUILDS, "runner status"),
    primary: bool(value.primary, "runner status"),
    problem: strOrNull(value.problem, "runner status"),
    platform_supported: bool(value.platform_supported, "runner status"),
    multiplexing: bool(value.multiplexing, "runner status"),
    multiplexing_note: strOrNull(value.multiplexing_note, "runner status"),
    kill_switch_problem: strOrNull(value.kill_switch_problem, "runner status"),
  };
}

export function runnerView(raw: unknown): RunnerView {
  const value = obj(raw, "runner");
  return {
    id: str(value.id, "runner"),
    alias: str(value.alias, "runner"),
    label: str(value.label, "runner"),
    origin: oneOf(value.origin, ORIGINS, "runner"),
    added_at: str(value.added_at, "runner"),
    target: str(value.target, "runner"),
    last_probe: value.last_probe === null ? null : runnerProbe(value.last_probe),
    last_used_at: strOrNull(value.last_used_at, "runner"),
    sessions: whole(value.sessions, "runner"),
    host_key_pinned: value.host_key_pinned === undefined ? true : bool(value.host_key_pinned, "runner"),
  };
}

export function runnerSession(raw: unknown): RunnerSession {
  const value = obj(raw, "runner session");
  return {
    id: str(value.id, "runner session"),
    runner_id: str(value.runner_id, "runner session"),
    runner_label: str(value.runner_label, "runner session"),
    repo_path: str(value.repo_path, "runner session"),
    launcher: str(value.launcher, "runner session"),
    mode: strOrNull(value.mode, "runner session"),
    created_at: str(value.created_at, "runner session"),
    head: str(value.head, "runner session"),
    state: oneOf(value.state, SESSION_STATES, "runner session"),
    liveness: oneOf(value.liveness, LIVENESS, "runner session"),
    brought_back: bool(value.brought_back, "runner session"),
    ungated: bool(value.ungated, "runner session"),
    run_id: strOrNull(value.run_id, "runner session"),
  };
}

export function terminalSpawned(raw: unknown): TerminalSpawned {
  const value = obj(raw, "runner terminal");
  return {
    id: str(value.id, "runner terminal"),
    shell: str(value.shell, "runner terminal"),
    cwd: str(value.cwd, "runner terminal"),
  };
}

export function runnerStarted(raw: unknown): RunnerStarted {
  const value = obj(raw, "runner start");
  return { session: runnerSession(value.session), terminal: terminalSpawned(value.terminal) };
}

export function stopOutcome(raw: unknown): StopOutcome {
  const value = obj(raw, "stop outcome");
  return {
    result: oneOf(value.result, STOP_RESULTS, "stop outcome"),
    detail: str(value.detail, "stop outcome"),
  };
}

export function cloudVmView(raw: unknown): CloudVmView {
  const value = obj(raw, "cloud vm");
  return {
    id: str(value.id, "cloud vm"),
    alias: str(value.alias, "cloud vm"),
    label: str(value.label, "cloud vm"),
    kind: str(value.kind, "cloud vm"),
    resource_id: str(value.resource_id, "cloud vm"),
    region: strOrNull(value.region, "cloud vm"),
    size: strOrNull(value.size, "cloud vm"),
    hourly_cost_cents: whole(value.hourly_cost_cents, "cloud vm"),
    hourly_cost_usd: str(value.hourly_cost_usd, "cloud vm"),
    idle_destroy_after_s: whole(value.idle_destroy_after_s, "cloud vm"),
    live_sessions: whole(value.live_sessions, "cloud vm"),
    not_brought_back: whole(value.not_brought_back, "cloud vm"),
    ungated: bool(value.ungated, "cloud vm"),
  };
}

export function provisionBudgetView(raw: unknown): ProvisionBudgetView {
  const value = obj(raw, "provision budget");
  return {
    cap_set: bool(value.cap_set, "provision budget"),
    monthly_cap_cents: whole(value.monthly_cap_cents, "provision budget"),
    current_spend_cents: whole(value.current_spend_cents, "provision budget"),
    remaining_cents: whole(value.remaining_cents, "provision budget"),
    vms: list(value.vms, "provision budget", cloudVmView),
  };
}

export function teardownOutcome(raw: unknown): TeardownOutcome {
  const value = obj(raw, "teardown outcome");
  return {
    runner_id: str(value.runner_id, "teardown outcome"),
    resource_id: str(value.resource_id, "teardown outcome"),
    result: str(value.result, "teardown outcome"),
    detail: str(value.detail, "teardown outcome"),
  };
}

export function cloudVmsConfigView(raw: unknown): CloudVmsConfigView {
  const value = obj(raw, "cloud vms config");
  const identityFile = optStr(value.identity_file, "cloud vms config");
  const user = optStr(value.user, "cloud vms config");
  const arch = optStr(value.arch, "cloud vms config");
  const subnetId = optStr(value.subnet_id, "cloud vms config");
  const securityGroupIds = optStrList(value.security_group_ids, "cloud vms config");
  const instanceType = optStr(value.instance_type, "cloud vms config");
  const idleDestroyAfterS = optWhole(value.idle_destroy_after_s, "cloud vms config");
  const maxLifetimeS = optWhole(value.max_lifetime_s, "cloud vms config");
  return {
    configured: bool(value.configured, "cloud vms config"),
    provider: str(value.provider, "cloud vms config"),
    region: str(value.region, "cloud vms config"),
    profile: str(value.profile, "cloud vms config"),
    owner_tag: str(value.owner_tag, "cloud vms config"),
    monthly_budget_cap_cents: whole(value.monthly_budget_cap_cents, "cloud vms config"),
    ...(identityFile !== undefined ? { identity_file: identityFile } : {}),
    ...(user !== undefined ? { user } : {}),
    ...(arch !== undefined ? { arch } : {}),
    ...(subnetId !== undefined ? { subnet_id: subnetId } : {}),
    ...(securityGroupIds !== undefined ? { security_group_ids: securityGroupIds } : {}),
    ...(instanceType !== undefined ? { instance_type: instanceType } : {}),
    ...(idleDestroyAfterS !== undefined ? { idle_destroy_after_s: idleDestroyAfterS } : {}),
    ...(maxLifetimeS !== undefined ? { max_lifetime_s: maxLifetimeS } : {}),
  };
}

export const provisionApi = {
  status: async () => provisionBudgetView(await invoke<unknown>("cmd_provision_status")),
  setBudget: async (monthlyCapCents: number) =>
    provisionBudgetView(await invoke<unknown>("cmd_provision_budget_set", { monthlyCapCents })),
  create: async (req: ProvisionRequest) =>
    runnerView(await invoke<unknown>("cmd_provision_create", { req })),
  teardown: async (runnerId: string, confirmed = false) =>
    teardownOutcome(await invoke<unknown>("cmd_provision_teardown", { runnerId, confirmed })),
  getCloudVmsConfig: async () =>
    cloudVmsConfigView(await invoke<unknown>("cmd_get_cloud_vms_config")),
  saveCloudVmsConfig: async (config: CloudVmsConfigInput) =>
    cloudVmsConfigView(await invoke<unknown>("cmd_save_cloud_vms_config", { config })),
};

export const runnerApi = {
  status: async () => runnerStatus(await invoke<unknown>("cmd_runner_status")),
  list: async () => list(await invoke<unknown>("cmd_runner_list"), "runner list", runnerView),
  add: async (alias: string, label: string | null, hostPublicKey: string | null = null) =>
    runnerView(await invoke<unknown>("cmd_runner_add", { alias, label, hostPublicKey })),
  probe: async (runnerId: string) => runnerProbe(await invoke<unknown>("cmd_runner_probe", { runnerId })),
  repin: async (runnerId: string) => runnerView(await invoke<unknown>("cmd_runner_repin", { runnerId })),
  remove: async (runnerId: string) => {
    await invoke<unknown>("cmd_runner_remove", { runnerId });
  },
  sessions: async (repoPath: string | null) =>
    list(await invoke<unknown>("cmd_runner_sessions", { repoPath }), "runner sessions", runnerSession),
  stop: async (sessionId: string) => stopOutcome(await invoke<unknown>("cmd_runner_stop", { sessionId })),
  cleanup: async (sessionId: string) => {
    await invoke<unknown>("cmd_runner_cleanup", { sessionId });
  },
  start: async (
    args: {
      repoPath: string;
      runnerId: string;
      launcher: RunnerLauncher;
      mode: RunnerMode;
      prompt: string | null;
      attemptId?: string;
      signinAccount?: string | null;
      rows: number;
      cols: number;
    },
    onOutput: object,
  ) =>
    runnerStarted(
      await invoke<unknown>("cmd_runner_start", {
        repoPath: args.repoPath,
        runnerId: args.runnerId,
        launcher: args.launcher,
        permissionMode: args.mode,
        prompt: args.prompt,
        ...(args.attemptId ? { attemptId: args.attemptId } : {}),
        ...(args.signinAccount?.trim() ? { signinAccount: args.signinAccount.trim() } : {}),
        rows: args.rows,
        cols: args.cols,
        onOutput,
      }),
    ),
  reconnect: async (args: { sessionId: string; rows: number; cols: number }, onOutput: object) =>
    terminalSpawned(
      await invoke<unknown>("cmd_runner_reconnect", { sessionId: args.sessionId, rows: args.rows, cols: args.cols, onOutput }),
    ),
};

const REFUSAL_POINTERS: Readonly<Record<string, string>> = {
  sign_in_required: "Sign in under Settings → Account & Cloud to use remote runners.",
  mode_not_allowed_remotely: "A runner only runs Inspect, Ask and Edit sessions: nothing there stands between an agent that does not ask and the machine.",
  unknown_session: "That session is no longer on the runner. Start a new one.",
  team_paused: "Your team has paused agent runs, so nothing starts on a runner either.",
  snapshot_refused: "Waylode would not send this work to the runner. Nothing was sent.",
  labs_disabled: "Remote runners are off in Settings → Features.",
  not_in_this_build: "This build of Waylode does not include remote runners.",
  runner_not_ready: "The runner did not pass every required check. Probe it in Fleet → Machines.",
};

export function runnerRefusalText(cause: unknown): string | null {
  const code = refusalCode(cause);
  if (code === "declined") return null;
  const message =
    cause instanceof Error ? cause.message : typeof cause === "string" ? cause : "The runner session did not start.";
  const pointer = (code && (runnerHint(code) ?? REFUSAL_POINTERS[code])) || null;
  return pointer ? `${message} ${pointer}` : message;
}

export type RunnersView =
  | { kind: "not_in_build"; headline: string; detail: string }
  | { kind: "unsupported"; headline: string; detail: string }
  | { kind: "problem"; headline: string; detail: string }
  | { kind: "ready"; headline: string; detail: string };

export function describeRunners(status: RunnerStatus, runners: number | null): RunnersView {
  if (status.build === "absent") {
    return {
      kind: "not_in_build",
      headline: "Not in this build",
      detail: "This build of Waylode does not include remote runners.",
    };
  }
  if (!status.platform_supported) {
    return {
      kind: "unsupported",
      headline: "Not available on this system",
      detail: "Remote runners need /usr/bin/ssh, which this system does not have a contract for.",
    };
  }
  if (status.problem) {
    return { kind: "problem", headline: "Remote runners need attention", detail: status.problem };
  }
  return {
    kind: "ready",
    headline: runners === null ? "Remote runners" : runners === 0 ? "No runner registered" : `${runners} ${runners === 1 ? "runner" : "runners"} registered`,
    detail:
      "A runner is a machine you reach over SSH, named by a host alias in your ~/.ssh/config. Waylode stores no private key or password for it.",
  };
}

const CHECK_LABELS: Readonly<Record<string, string>> = {
  connect: "Connection and host key",
  os: "System",
  git: "Git",
  tmux: "tmux",
  agent_cli: "Agent CLI",
  disk: "Free disk",
  runner_dir: "Runner folder",
  load: "Load",
  signin: "Agent sign-in",
};

export function checkLabel(id: string): string {
  return CHECK_LABELS[id] ?? id;
}

export function checkStatusText(status: ProbeCheck["status"]): string {
  return status === "pass" ? "Passed" : status === "fail" ? "Failed" : "Not checked";
}

export function livenessText(liveness: string): string {
  switch (liveness) {
    case "live":
      return "Running";
    case "ended":
      return "Ended";
    case "unknown":
      return "Unknown: the runner wasn't reachable to ask, or doesn't list it yet";
    default:
      return "Not checked";
  }
}

export function sessionStateText(state: string): string | null {
  switch (state) {
    case "starting":
      return "Starting: the work is on its way to the runner.";
    case "stop_pending":
      return "Stop pending: the runner wasn't reachable, or the session wasn't there yet. Waylode tries again while it runs.";
    case "ended":
      return "Ended";
    default:
      return null;
  }
}

export function stopText(outcome: StopOutcome): { text: string; warn: boolean } {
  switch (outcome.result) {
    case "stopped":
      return { text: "Stopped.", warn: false };
    case "not_running":
      return { text: "It was not running.", warn: false };
    default:
      return { text: `The runner was not reachable, so the session is not stopped yet. ${outcome.detail}`, warn: true };
  }
}

const SSH_CODES = new Set(["host_key_unknown", "host_key_changed", "host_key_algorithm", "ssh_auth_failed", "runner_unreachable"]);

export function isSshCode(code: string | null): boolean {
  return code !== null && SSH_CODES.has(code);
}

export function runnerHint(code: string | null): string | null {
  switch (code) {
    case "host_key_unknown":
      return "Waylode never accepts an unknown host key. Connect once with plain ssh in a terminal or paste the host's explicit SSH public key, check the fingerprint yourself, then try again.";
    case "host_key_changed":
      return "The host key differs from the one on record. Find out why before trusting this machine; Waylode will not connect.";
    case "host_key_algorithm":
      return "SSH and the runner share no host key algorithm. That is a configuration mismatch, not an unknown key; fix it in ~/.ssh/config or on the runner.";
    case "ssh_auth_failed":
      return "SSH needs to sign in without a prompt. Load the key into your agent or fix ~/.ssh/config.";
    case "runner_unreachable":
      return "The runner did not answer. Check that it is on and reachable.";
    case "ssh_unavailable":
      return "Waylode uses /usr/bin/ssh, which is not available here.";
    case "session_running":
      return "Stop the session first.";
    case "already_added":
      return "A runner with this host alias is already registered.";
    case "snapshot_refused":
    case "labs_disabled":
    case "sign_in_required":
      return null;
    default:
      return null;
  }
}
