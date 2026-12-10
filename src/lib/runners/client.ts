import { invoke } from "../ipc/invoke";
import type { ChannelFactory, PtyBus } from "../terminal/ptyBus";
import { ptyBus } from "../terminal/ptyBus.tauri";

/** Mirrors `Origin` in src-tauri/src/runner/types.rs (same name, so enum-variant-contract compares them). */
export type Origin = "user" | "provisioned";
/** Mirrors `SessionState` in src-tauri/src/runner/types.rs (same name, so enum-variant-contract compares them). */
export type SessionState = "starting" | "active" | "stop_pending" | "ended";
export type CheckStatus = "pass" | "fail" | "not_run";

export const RUNNER_LAUNCHERS = ["claude", "codex"] as const;
export type RunnerLauncher = (typeof RUNNER_LAUNCHERS)[number];

/** Only modes that prompt or stay read-only are allowed on remote runners (no bypass/preapproved/auto_review). */
export const RUNNER_PERMISSION_MODES = ["inspect", "ask", "edit"] as const;
export type RunnerPermissionMode = (typeof RUNNER_PERMISSION_MODES)[number];

export interface ProbeCheck {
  id: string;
  status: CheckStatus;
  detail: string;
  required: boolean;
}

export interface RunnerProbe {
  at: string;
  ready: boolean;
  checks: ProbeCheck[];
  os: string | null;
  arch: string | null;
  free_bytes: number | null;
}

export interface RunnerStatus {
  build: string;
  primary: boolean;
  problem: string | null;
  platform_supported: boolean;
  multiplexing: boolean;
  multiplexing_note: string | null;
  kill_switch_problem: string | null;
}

export interface RunnerView {
  id: string;
  alias: string;
  label: string;
  origin: Origin;
  added_at: string;
  target: string;
  last_probe: RunnerProbe | null;
  last_used_at: string | null;
  sessions: number;
}

export interface DiscoveredSshHost {
  alias: string;
  hostname: string | null;
  user: string | null;
  port: number | null;
  proxy_jump: string | null;
  registered: boolean;
  registered_runner_id: string | null;
  registered_runner_label: string | null;
}

export interface DiscoveredTailscalePeer {
  alias: string;
  hostname: string;
  dns_name: string | null;
  tailscale_ips: string[];
  os: string | null;
  online: boolean;
  registered: boolean;
  registered_runner_id: string | null;
  registered_runner_label: string | null;
}

export interface DiscoveredHosts {
  ssh_hosts: DiscoveredSshHost[];
  ssh_truncated: boolean;
  tailscale_available: boolean;
  tailscale_note: string | null;
  tailscale_peers: DiscoveredTailscalePeer[];
}

/** Advisory local SSH config preflight for an `~/.ssh/config` host alias. */
export interface RunnerAliasPreflight {
  host: string;
  port: string;
  known_hosts_present: boolean;
  scan_blocked_reason: string | null;
}

export interface RunnerSession {
  id: string;
  runner_id: string;
  runner_label: string;
  repo_path: string;
  launcher: string;
  mode: string | null;
  created_at: string;
  head: string;
  state: SessionState;
  liveness: string;
  brought_back: boolean;
  ungated: boolean;
  run_id: string | null;
}

export interface TerminalSpawned {
  id: string;
  shell: string;
  cwd: string;
}

export interface RunnerStarted {
  session: RunnerSession;
  terminal: TerminalSpawned;
}

export interface StopOutcome {
  result: string;
  detail: string;
}

export interface SnapshotManifest {
  format_version: number;
  source_repo_fingerprint: string;
  lane: string;
  base_oid: string;
  tip_oid: string;
  created_at: string;
  files_changed: number;
}

export interface ReviewedFile {
  path: string;
  status: string;
  old_mode: string;
  new_mode: string;
}

export interface RunnerSecretFinding {
  path: string;
  line: number | null;
  reason: string;
}

export interface RunnerQuarantineEntry {
  id: string;
  lane: string;
  quarantine_ref: string;
  tip_oid: string;
}

export interface RunnerQuarantineAcceptOutcome {
  branch: string;
  before_oid: string | null;
  after_oid: string;
  created: boolean;
}

export interface SnapshotReview {
  id: string;
  lane: string;
  quarantine_ref: string;
  manifest: SnapshotManifest;
  merge_base: string;
  files: ReviewedFile[];
  files_total: number;
  files_truncated: boolean;
  diff: string;
  diff_truncated: boolean;
  secrets: RunnerSecretFinding[];
  secrets_scan_incomplete: string | null;
  diverged: boolean;
  divergence_note?: string | null;
}

export interface SnapshotFilePage {
  quarantine_ref: string;
  merge_base: string;
  offset: number;
  limit: number;
  files: ReviewedFile[];
  files_total: number;
  has_more: boolean;
}

export type BootstrapTool = "waylode_ptyd" | "devmap";
export type BootstrapTrigger = "user_consented" | "background_reconnect";

export type BootstrapFallback = { kind: "tmux"; tmux_path: string };

export interface BootstrapOutcome {
  tool: BootstrapTool;
  target_triple: string;
  remote_binary_path: string;
  expected_sha256: string;
  fallback: BootstrapFallback;
}

export interface IncrementalSyncResult {
  session_id: string;
  head: string;
  tree: string;
  changed: boolean;
  checkpoint_ref: string | null;
  review: SnapshotReview | null;
}

export interface CloudVmView {
  id: string;
  alias: string;
  label: string;
  kind: string;
  resource_id: string;
  region: string | null;
  size: string | null;
  hourly_cost_cents: number;
  hourly_cost_usd: string;
  idle_destroy_after_s: number;
  live_sessions: number;
  not_brought_back: number;
  ungated: boolean;
}

export interface CloudPreflightCheck {
  id: string;
  label: string;
  passed: boolean;
  detail: string;
  hint: string | null;
}

export interface CloudPreflight {
  ready: boolean;
  helper_path: string | null;
  checks: CloudPreflightCheck[];
}

export interface ProvisionBudgetView {
  cap_set: boolean;
  monthly_cap_cents: number;
  current_spend_cents: number;
  remaining_cents: number;
  vms: CloudVmView[];
  preflight: CloudPreflight;
}

export interface TeardownOutcome {
  runner_id: string;
  resource_id: string;
  result: string;
  detail: string;
}

export interface ProvisionRequest {
  alias: string;
  label: string;
  kind: string;
  size: string;
  region: string;
  idle_destroy_after_s: number;
  estimated_hourly_cents: number;
}

export interface CloudVmsConfigInput {
  provider: string;
  region: string;
  profile: string;
  owner_tag: string;
  monthly_budget_cap_cents: number;
  helper_path?: string | null;
  identity_file?: string | null;
  user?: string | null;
  arch?: string | null;
  subnet_id?: string | null;
  security_group_ids?: string[];
  instance_type?: string | null;
  idle_destroy_after_s?: number | null;
  max_lifetime_s?: number | null;
}

export interface CloudVmsConfigView {
  configured: boolean;
  provider: string;
  region: string;
  profile: string;
  owner_tag: string;
  monthly_budget_cap_cents: number;
  helper_path?: string;
  identity_file?: string;
  user?: string;
  arch?: string;
  subnet_id?: string;
  security_group_ids?: string[];
  instance_type?: string;
  idle_destroy_after_s?: number;
  max_lifetime_s?: number;
}

/** Verification modes supported by the Add Runner form (all zero-TOFU). */
export const HOST_KEY_MODES = ["auto", "key", "ca"] as const;
export type HostKeyMode = (typeof HOST_KEY_MODES)[number];

/** Plain public-key types accepted by `parse_host_ca` in `src-tauri/src/runner/hostkey.rs`. */
const HOST_CA_KEY_TYPES = new Set([
  "ssh-ed25519",
  "ecdsa-sha2-nistp256",
  "ecdsa-sha2-nistp384",
  "ecdsa-sha2-nistp521",
  "ssh-rsa",
]);

function isPlainHostKeyType(token: string | undefined): token is string {
  return Boolean(
    token && (token.startsWith("ssh-") || token.startsWith("ecdsa-")) && !token.includes("-cert-"),
  );
}

function isBase64Token(token: string | undefined): boolean {
  return Boolean(token && /^[A-Za-z0-9+/=]+$/.test(token));
}

/**
 * Validates an out-of-band pinned SSH host public key line before sending it
 * to `cmd_runner_add`. Accepts both `<type> <base64> [comment]` and the
 * three-token `<host> <type> <base64> [comment]` form from `ssh-keyscan` or
 * `known_hosts`, while rejecting `-cert-` types, `@` markers and control
 * characters, mirroring `parse_pasted_key` in `src-tauri/src/runner/hostkey.rs`.
 */
export function isValidHostPublicKeyFormat(raw: string): boolean {
  const key = raw.trim();
  if (!key || key.length > 4096 || /[\u0000-\u001f\u007f-\u009f]/.test(key)) return false;
  const parts = key.split(/\s+/);
  if (parts.length < 2) return false;
  if (isPlainHostKeyType(parts[0])) {
    return isBase64Token(parts[1]);
  }
  if (parts.length >= 3 && !parts[0]!.startsWith("@") && isPlainHostKeyType(parts[1])) {
    return isBase64Token(parts[2]);
  }
  return false;
}

/**
 * Validates a literal-host `@cert-authority <host> <type> <base64> [comment]`
 * line before sending it to `cmd_runner_add`. Rejects wildcards, lists,
 * negations, hashed hosts, `-cert-` types, and control characters, mirroring
 * `parse_host_ca` in `src-tauri/src/runner/hostkey.rs`.
 */
export function isValidHostCaLineFormat(raw: string): boolean {
  const line = raw.trim();
  if (!line || line.length > 2048 || /[\u0000-\u001f\u007f-\u009f]/.test(line)) return false;
  const parts = line.split(/\s+/);
  if (parts.length < 4) return false;
  const [marker, pattern, keyType, b64] = parts;
  if (marker !== "@cert-authority") return false;
  if (!pattern || /[,!*?|]/.test(pattern)) return false;
  if (!keyType || !HOST_CA_KEY_TYPES.has(keyType)) return false;
  return Boolean(b64 && /^[A-Za-z0-9+/=]+$/.test(b64));
}

/**
 * Splits the Runners panel host-key field into the `hostPublicKey` and
 * `hostCaLine` arguments expected by `addRunner`: blank input passes `null`
 * for both (triggering `ssh-keyscan` + native SHA-256 fingerprint confirmation),
 * `@cert-authority ...` routes to `hostCaLine`, and plain or host-prefixed keys
 * route to `hostPublicKey`.
 */
export function routeAddRunnerHostKey(raw: string): {
  hostPublicKey: string | null;
  hostCaLine: string | null;
} {
  const trimmed = raw.trim();
  if (!trimmed) return { hostPublicKey: null, hostCaLine: null };
  if (trimmed.split(/\s+/)[0] === "@cert-authority") {
    return { hostPublicKey: null, hostCaLine: trimmed };
  }
  return { hostPublicKey: trimmed, hostCaLine: null };
}

/**
 * Detects a backend `hostkey::scan_refusal` error for `ProxyJump` or
 * `ProxyCommand` hosts so the Add Runner form can offer a one-click switch to
 * Paste host key mode.
 */
export function isProxyScanRefusal(message: string | null | undefined): boolean {
  if (!message) return false;
  return /\bproxy(?:jump|command)\b/i.test(message) && /key scan|cannot fetch|paste its public key/i.test(message);
}

export interface AddRunnerInput {
  alias: string;
  label: string;
  mode: HostKeyMode;
  hostKey: string;
  hostCaLine: string;
}

export type AddRunnerPrepared =
  | {
      ok: true;
      alias: string;
      label: string | null;
      hostPublicKey: string | null;
      hostCaLine: string | null;
    }
  | { ok: false; error: string };

/**
 * Validates Add Runner form inputs and enforces mutual exclusion between
 * `hostPublicKey` and `hostCaLine` so switching modes never sends both pins
 * to `cmd_runner_add`.
 */
export function prepareAddRunnerInput(input: AddRunnerInput): AddRunnerPrepared {
  if (!input.alias.trim()) {
    return { ok: false, error: "Enter an ~/.ssh/config Host alias." };
  }
  const label = input.label || null;
  if (input.mode === "auto") {
    return { ok: true, alias: input.alias, label, hostPublicKey: null, hostCaLine: null };
  }
  if (input.mode === "key") {
    if (!isValidHostPublicKeyFormat(input.hostKey)) {
      return {
        ok: false,
        error:
          "Enter a valid SSH host public key (<type> <base64> or <host> <type> <base64>) — Waylode never trusts on first connection (no TOFU).",
      };
    }
    return { ok: true, alias: input.alias, label, hostPublicKey: input.hostKey, hostCaLine: null };
  }
  if (!isValidHostCaLineFormat(input.hostCaLine)) {
    return {
      ok: false,
      error:
        "Enter a literal-host @cert-authority line (@cert-authority <host> <type> <base64>, no wildcards or lists) — Waylode never trusts on first connection (no TOFU).",
    };
  }
  return { ok: true, alias: input.alias, label, hostPublicKey: null, hostCaLine: input.hostCaLine };
}

export function formatCentsUsd(cents: number): string {
  if (!Number.isFinite(cents) || cents <= 0) return "$0.00";
  return `$${(cents / 100).toFixed(2)}`;
}

export function formatRunnerBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) return "unknown";
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(1)} GiB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${Math.round(bytes)} B`;
}

export function getRunnerStatus(): Promise<RunnerStatus> {
  return invoke<RunnerStatus>("cmd_runner_status");
}

export function listRunners(): Promise<RunnerView[]> {
  return invoke<RunnerView[]>("cmd_runner_list");
}

export function discoverRunnerHosts(): Promise<DiscoveredHosts> {
  return invoke<DiscoveredHosts>("cmd_runner_discover_hosts");
}

/** Inspects `~/.ssh/config` and `known_hosts` locally without connecting or scanning. */
export function preflightRunnerAlias(alias: string): Promise<RunnerAliasPreflight> {
  return invoke<RunnerAliasPreflight>("cmd_runner_preflight_alias", {
    alias: alias.trim(),
  });
}

export function addRunner(
  alias: string,
  label?: string | null,
  hostPublicKey?: string | null,
  hostCaLine?: string | null,
): Promise<RunnerView> {
  return invoke<RunnerView>("cmd_runner_add", {
    alias: alias.trim(),
    label: label?.trim() ? label.trim() : null,
    hostPublicKey: hostPublicKey?.trim() ? hostPublicKey.trim() : null,
    hostCaLine: hostCaLine?.trim() ? hostCaLine.trim() : null,
  });
}

export function probeRunner(runnerId: string): Promise<RunnerProbe> {
  return invoke<RunnerProbe>("cmd_runner_probe", { runnerId });
}

export function removeRunner(runnerId: string): Promise<void> {
  return invoke<void>("cmd_runner_remove", { runnerId });
}

/** What an approval lets Waylode start on the host. */
export type ApprovalTier = "host" | "folder";

/** One approval of a host or folder. Kept on this Mac only. */
export interface ApprovalView {
  /** Names the approval in revoke and in the Mac sign-in switch. */
  id: string;
  runner_id: string;
  runner_label: string;
  tier: ApprovalTier;
  remote_path: string;
  granted_at: string;
  last_used_at: string;
  /** When it ends if it is not used again (90 days after the last use). */
  expires_at: string;
  /** `valid`, or `unverified` when the host could not be read just now. */
  status: "valid" | "unverified";
  /** Whether Claude agents started here get the Mac's Claude sign-in. */
  use_mac_signin: boolean;
  /** "uses your Mac's sign-in" while the switch is on and the approval holds, with the account's name after it. */
  mac_signin_label: string | null;
  /** The named sign-in account the switch hands over; null for the unnamed token or while it is off. */
  mac_signin_account: string | null;
}

/** A named sign-in account. Only its name and whether its token is saved, never the token. */
export interface SigninAccountView {
  name: string;
  /** Whether its token is in the Keychain; null when the Keychain could not be asked. */
  saved: boolean | null;
}

/**
 * Mirrors Rust runner::approval::Verdict. Only the verdicts for which
 * Verdict::is_gone holds end an approval, so EndedApproval.reason is the
 * gone subset (runner/service.rs maps them to these strings).
 */
export type Verdict = "valid" | "expired" | "host_key_changed" | "target_changed" | "reask";

/** An approval that ended because the host changed or it was not used for 90 days. */
export interface EndedApproval {
  id: string;
  runner_id: string;
  remote_path: string;
  reason: Exclude<Verdict, "valid" | "reask">;
}

export interface ApprovalList {
  approvals: ApprovalView[];
  ended: EndedApproval[];
  /** Entries in the approvals folder that were not usable records. */
  refused: number;
  /** More approvals than are read at once: this is not all of them. */
  truncated: boolean;
  /** Whether the unnamed Mac sign-in token is saved in the Keychain; null when it could not be asked. */
  mac_signin_token_saved: boolean | null;
  /** The named sign-in accounts; null when their list could not be read (not the same as none). */
  signin_accounts: SigninAccountView[] | null;
}

/** The longest sign-in account name, as the backend allows it. */
export const MAX_SIGNIN_ACCOUNT_LEN = 32;

/**
 * Why `raw` cannot name a sign-in account, or null when it can. The backend
 * checks again and is the one that decides; this only answers before a round trip.
 */
export function signinAccountNameError(raw: string): string | null {
  const name = raw.trim();
  if (name === "default") return "`default` names the token saved without a name; choose another name.";
  if (!new RegExp(`^[a-z0-9][a-z0-9-]{0,${MAX_SIGNIN_ACCOUNT_LEN - 1}}$`).test(name)) {
    return `An account name is 1 to ${MAX_SIGNIN_ACCOUNT_LEN} lowercase letters, digits or \`-\`, starting with a letter or digit.`;
  }
  return null;
}

/**
 * The named accounts a start can pick from: only for a Claude start on a runner
 * with an approval whose Mac sign-in switch is on, since the backend refuses an
 * account picked anywhere else. Empty when there is nothing to pick.
 */
export function startSigninChoices(
  list: ApprovalList | null,
  runnerId: string,
  launcher: string,
): string[] {
  if (launcher !== "claude" || !runnerId || !list?.signin_accounts?.length) return [];
  if (!list.approvals.some((a) => a.runner_id === runnerId && a.use_mac_signin)) return [];
  return list.signin_accounts.map((a) => a.name);
}

/** Local approval status for a selected runner in the launch form. */
export type RunnerApprovalState = "pending" | "unavailable" | "approved" | "unverified" | "unapproved";

/**
 * Summarizes whether `runnerId` has a local approval in `list`, so the launch
 * form can show approval posture and direct unapproved runners to RunnerApprovals.
 */
export function runnerApprovalState(
  list: ApprovalList | null,
  pending: boolean,
  runnerId: string,
): RunnerApprovalState | null {
  if (!runnerId) return null;
  if (list === null) return pending ? "pending" : "unavailable";
  const matches = list.approvals.filter((a) => a.runner_id === runnerId);
  if (matches.some((a) => a.status === "valid")) return "approved";
  if (matches.length > 0) return "unverified";
  return "unapproved";
}

/**
 * Whether a formatted runner error came from the launch approval gate (so the
 * panel should refresh approvals to surface swept or ended records).
 */
export function isApprovalRefusalError(message: string): boolean {
  return (
    message.includes("[approval_required]") ||
    message.includes("[approval_reask]") ||
    message.includes("[host_key_changed]")
  );
}

/** A blank account name means the unnamed token (null); anything else is sent trimmed. */
function accountArg(account: string | null | undefined): string | null {
  return account?.trim() ? account.trim() : null;
}

/** The approvals of one runner, or of every runner. */
export function listRunnerApprovals(runnerId?: string | null): Promise<ApprovalList> {
  return invoke<ApprovalList>("cmd_runner_approval_list", { runnerId: runnerId ?? null });
}

/**
 * Approves a host (`host`) or one folder on it (`folder`, an absolute path).
 * The Mac asks the person in a native dialog; this resolves only when they say yes.
 */
export function grantRunnerApproval(
  runnerId: string,
  tier: ApprovalTier,
  remotePath?: string | null,
): Promise<ApprovalView> {
  return invoke<ApprovalView>("cmd_runner_approval_grant", {
    runnerId,
    tier,
    remotePath: tier === "folder" && remotePath?.trim() ? remotePath.trim() : null,
  });
}

/** Takes an approval back. The Mac sign-in switch goes with it. */
export function revokeRunnerApproval(approvalId: string): Promise<void> {
  return invoke<void>("cmd_runner_approval_revoke", { approvalId });
}

/**
 * Turns "use my Mac's Claude sign-in" on or off for an approved host, with the
 * named account it hands over (null: the unnamed token). Turning it on, or
 * moving it to another account, is confirmed by the person in a native dialog
 * and needs that account's saved token.
 */
export function setRunnerMacSignin(
  approvalId: string,
  enabled: boolean,
  account?: string | null,
): Promise<ApprovalView> {
  return invoke<ApprovalView>("cmd_runner_approval_set_mac_signin", {
    approvalId,
    enabled,
    account: enabled ? accountArg(account) : null,
  });
}

/**
 * Saves a `claude setup-token` token in the macOS Keychain under a named
 * account (null or blank: the unnamed token). It cannot be read back.
 */
export function saveRunnerMacSigninToken(token: string, account?: string | null): Promise<void> {
  return invoke<void>("cmd_runner_mac_signin_token_save", { token: token.trim(), account: accountArg(account) });
}

/** Removes an account's token from the Keychain (null or blank: the unnamed one). */
export function removeRunnerMacSigninToken(account?: string | null): Promise<void> {
  return invoke<void>("cmd_runner_mac_signin_token_remove", { account: accountArg(account) });
}

/**
 * Checks whether a task attempt may be prepared to run on `runnerId` and
 * returns the runner's label if ready.
 */
export function checkRunnerTarget(
  runnerId: string,
  launcher: string,
  permissionMode: string,
): Promise<string> {
  return invoke<string>("cmd_runner_check_target", {
    runnerId,
    launcher,
    permissionMode,
  });
}

export async function startRunnerSession(params: {
  repoPath: string;
  runnerId: string;
  launcher: RunnerLauncher;
  permissionMode?: RunnerPermissionMode | null;
  acknowledged?: boolean | null;
  prompt?: string | null;
  /** A named sign-in account for this start, on a host that uses the Mac's sign-in; null uses the host's own. */
  signinAccount?: string | null;
  /** Prepared workbench attempt ID to claim and link to this remote session. */
  attemptId?: string | null;
  rows?: number;
  cols?: number;
  bus?: Pick<PtyBus, "openOutput">;
  makeChannel?: ChannelFactory;
}): Promise<RunnerStarted> {
  const output = (params.bus ?? ptyBus).openOutput();
  try {
    return await invoke<RunnerStarted>("cmd_runner_start", {
      repoPath: params.repoPath,
      runnerId: params.runnerId,
      launcher: params.launcher,
      permissionMode: params.permissionMode ?? null,
      acknowledged: params.acknowledged ?? null,
      prompt: params.prompt?.trim() ? params.prompt.trim() : null,
      signinAccount: accountArg(params.signinAccount),
      attemptId: params.attemptId?.trim() ? params.attemptId.trim() : null,
      rows: params.rows ?? 32,
      cols: params.cols ?? 120,
      onOutput: output.channel,
    });
  } finally {
    // The backend hands off the spawned PTY detached so the terminal dock tab
    // attaches through `cmd_terminal_attach` with its own output channel and
    // replays buffered output; releasing this temporary channel prevents an
    // orphaned ptyBus entry from buffering and evicting chunks.
    output.release();
  }
}

export async function reconnectRunnerSession(params: {
  sessionId: string;
  rows?: number;
  cols?: number;
  bus?: Pick<PtyBus, "openOutput">;
}): Promise<TerminalSpawned> {
  const output = (params.bus ?? ptyBus).openOutput();
  try {
    return await invoke<TerminalSpawned>("cmd_runner_reconnect", {
      sessionId: params.sessionId,
      rows: params.rows ?? 32,
      cols: params.cols ?? 120,
      onOutput: output.channel,
    });
  } finally {
    output.release();
  }
}

export type MachineConnectionState =
  | "connecting"
  | "connected"
  | "needs_login"
  | "needs_update"
  | "unreachable";

export type DisconnectCause =
  | "network_drop"
  | "silent_line_timeout"
  | "auth_denied"
  | "too_many_auth_failures"
  | "host_key_rejected"
  | "protocol_mismatch";

export type RemotePosture = "ungated" | "gated";

export interface MachineStatusSnapshot {
  machine_id: string;
  state: MachineConnectionState;
  posture: RemotePosture;
  posture_badge: string;
  consecutive_network_failures: number;
  consecutive_auth_failures: number;
  next_retry_after_ms: number | null;
  last_disconnect_cause: DisconnectCause | null;
  total_rx_bytes: number;
}

export function listRunnerSessions(repoPath?: string | null): Promise<RunnerSession[]> {
  return invoke<RunnerSession[]>("cmd_runner_sessions", {
    repoPath: repoPath?.trim() ? repoPath.trim() : null,
  });
}

export function listRunnerMachineStatuses(): Promise<MachineStatusSnapshot[]> {
  return invoke<MachineStatusSnapshot[]>("cmd_runner_machine_statuses");
}

export function stopRunnerSession(sessionId: string): Promise<StopOutcome> {
  return invoke<StopOutcome>("cmd_runner_stop", { sessionId });
}

export function bringBackRunnerSession(sessionId: string): Promise<SnapshotReview> {
  return invoke<SnapshotReview>("cmd_runner_bring_back", { sessionId });
}

export function syncRunnerSessionIncremental(
  sessionId: string,
  pullCheckpoint = false,
): Promise<IncrementalSyncResult> {
  return invoke<IncrementalSyncResult>("cmd_runner_sync_incremental", {
    sessionId,
    pullCheckpoint,
  });
}

export function listQuarantineReviewFilesPage(params: {
  repoPath: string;
  mergeBase: string;
  quarantineRef: string;
  offset: number;
  limit: number;
}): Promise<SnapshotFilePage> {
  return invoke<SnapshotFilePage>("cmd_runner_review_files_page", {
    repoPath: params.repoPath,
    mergeBase: params.mergeBase,
    quarantineRef: params.quarantineRef,
    offset: params.offset,
    limit: params.limit,
  });
}

export function bootstrapRunnerHelper(params: {
  runnerId: string;
  tool: BootstrapTool;
  version: string;
  expectedSha256: string;
  binaryPath: string;
  installDir?: string | null;
  trigger: BootstrapTrigger;
}): Promise<BootstrapOutcome> {
  return invoke<BootstrapOutcome>("cmd_runner_bootstrap_helper", {
    runnerId: params.runnerId,
    tool: params.tool,
    version: params.version,
    expectedSha256: params.expectedSha256,
    binaryPath: params.binaryPath,
    installDir: params.installDir ?? null,
    trigger: params.trigger,
  });
}

export function listRunnerQuarantine(repoPath: string): Promise<RunnerQuarantineEntry[]> {
  return invoke<RunnerQuarantineEntry[]>("cmd_runner_quarantine_list", { repoPath });
}

export function reviewRunnerQuarantine(repoPath: string, id: string): Promise<SnapshotReview> {
  return invoke<SnapshotReview>("cmd_runner_quarantine_review", { repoPath, id });
}

export function acceptRunnerQuarantine(
  repoPath: string,
  id: string,
  branch: string,
): Promise<RunnerQuarantineAcceptOutcome> {
  return invoke<RunnerQuarantineAcceptOutcome>("cmd_runner_quarantine_accept", {
    repoPath,
    id,
    branch,
  });
}

export function rejectRunnerQuarantine(repoPath: string, id: string): Promise<void> {
  return invoke<void>("cmd_runner_quarantine_reject", { repoPath, id });
}

export function cleanupRunnerSession(sessionId: string): Promise<void> {
  return invoke<void>("cmd_runner_cleanup", { sessionId });
}

export function getProvisionStatus(): Promise<ProvisionBudgetView> {
  return invoke<ProvisionBudgetView>("cmd_provision_status");
}

export function setProvisionBudget(monthlyCapCents: number): Promise<ProvisionBudgetView> {
  return invoke<ProvisionBudgetView>("cmd_provision_budget_set", { monthlyCapCents });
}

export function createProvisionedVm(req: ProvisionRequest): Promise<RunnerView> {
  return invoke<RunnerView>("cmd_provision_create", { req });
}

export function teardownProvisionedVm(
  runnerId: string,
  confirmed?: boolean | null,
): Promise<TeardownOutcome> {
  return invoke<TeardownOutcome>("cmd_provision_teardown", {
    runnerId,
    confirmed: confirmed ?? null,
  });
}

export function getCloudVmsConfig(): Promise<CloudVmsConfigView> {
  return invoke<CloudVmsConfigView>("cmd_get_cloud_vms_config");
}

export function saveCloudVmsConfig(config: CloudVmsConfigInput): Promise<CloudVmsConfigView> {
  return invoke<CloudVmsConfigView>("cmd_save_cloud_vms_config", { config });
}

/** The word every surface uses for a session whose tool calls Waylode cannot gate (the waylode-core badge). */
export const UNGATED_BADGE = "ungated";

export const UNGATED_EXPLANATION =
  "Waylode's command gate does not run on this host, so nothing here stops what the agent does there.";

/** One probe check that did not pass, as the panel lists it. */
export interface ProbeFinding {
  id: string;
  detail: string;
  /** `blocking`: a required check failed (the host is not Ready). `advisory`: not required. `not_run`: could not be checked. */
  kind: "blocking" | "advisory" | "not_run";
}

/**
 * Every check that is not a pass, so an advisory failure stays visible while the
 * chip says Ready, and a check that could not run is never shown as a failure
 * or as a pass.
 */
export function probeFindings(probe: Pick<RunnerProbe, "checks">): ProbeFinding[] {
  return probe.checks
    .filter((check) => check.status !== "pass")
    .map((check) => ({
      id: check.id,
      detail: check.detail,
      kind: check.status === "not_run" ? "not_run" : check.required ? "blocking" : "advisory",
    }));
}

/** Probe result as a notice: names the failing required checks (those that failed or could not run). */
export function probeNotice(probe: RunnerProbe): string {
  if (probe.ready) {
    const advisory = probeFindings(probe).filter((f) => f.kind === "advisory");
    const base = `Runner probe passed (${probe.os ?? "unknown"} / ${probe.arch ?? "unknown"}).`;
    return advisory.length ? `${base} Advisory: ${advisory.map((f) => f.id).join(", ")}.` : base;
  }
  const required = probe.checks.filter((c) => c.required && c.status !== "pass").map((c) => c.id);
  return `Runner is not ready. Required checks that did not pass: ${required.length ? required.join(", ") : "unknown"}.`;
}

/** A sentence when the bring-back list is a capped sample; `null` when it is the whole list. */
export function truncationNotice(
  review: Pick<SnapshotReview, "files" | "files_total" | "files_truncated" | "merge_base" | "quarantine_ref">,
): string | null {
  if (!review.files_truncated) return null;
  return `Showing first ${review.files.length} of ${review.files_total} files. Inspect the rest with git diff ${review.merge_base}..${review.quarantine_ref}`;
}

export type Parsed = { ok: true; value: number } | { ok: false; error: string };

/** A whole number of at least `min` from typed text. Blank, non-numeric or too small input is an error, never a substitute. */
export function parseWholeNumber(raw: string | number | null | undefined, label: string, min: number): Parsed {
  const text = String(raw ?? "").trim();
  if (text === "") return { ok: false, error: `Enter ${label}.` };
  const value = Number(text);
  if (!Number.isFinite(value) || !Number.isInteger(value)) {
    return { ok: false, error: `${label[0].toUpperCase()}${label.slice(1)} must be a whole number.` };
  }
  if (value < min) return { ok: false, error: `${label[0].toUpperCase()}${label.slice(1)} must be at least ${min}.` };
  return { ok: true, value };
}

/**
 * The optional hourly estimate in cents. Blank means "none given" (value 0, the
 * backend then prices a size it knows or refuses an unpriced one). Takes what
 * `<input type="number">` binds to: a number, `null` once cleared, or text.
 */
export function parseHourlyEstimateCents(raw: string | number | null | undefined): Parsed {
  if (String(raw ?? "").trim() === "") return { ok: true, value: 0 };
  return parseWholeNumber(raw, "an hourly estimate in cents", 1);
}

/** The monthly cap in dollars as cents; at least $1. */
export function parseBudgetCapCents(raw: string | number | null | undefined): Parsed {
  const parsed = parseWholeNumber(raw, "a monthly cap in whole dollars", 1);
  return parsed.ok ? { ok: true, value: parsed.value * 100 } : parsed;
}

/** What the Size control offers: the sizes the AWS adapter accepts when no instance type is configured. */
export const VM_SIZES = ["small", "medium", "large"] as const;
export type VmSize = (typeof VM_SIZES)[number];

/** What the saved sign-in token line says. `null` means the Keychain couldn't be asked. */
export function tokenSavedLabel(saved: boolean | null): string {
  if (saved === null) return "Saved in Keychain: unknown (the Keychain couldn't be asked)";
  return saved ? "Saved in Keychain: yes" : "Saved in Keychain: no";
}
