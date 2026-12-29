// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import { harnessStore, type Guarded } from "../stores/harnessStore";
import type { ChannelFactory, PtyBus } from "../terminal/ptyBus";
import { ptyBus } from "../terminal/ptyBus.tauri";
import { rememberRunnerSession } from "../terminal/runnerSessions";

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
  /** Commands run in a container there, not on the machine ssh reaches. */
  container: boolean;
  last_probe: RunnerProbe | null;
  last_used_at: string | null;
  sessions: number;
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
  /** How many terminals are attached to it on the runner; null or absent when the runner did not say. */
  attached?: number | null;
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

/** Where brought-back work looks like it holds a secret; `line` is null when the file's name is the finding. */
export interface RunnerSecretFinding {
  path: string;
  line: number | null;
  reason: string;
}

/** Brought-back work that was neither accepted nor discarded yet. */
export interface RunnerQuarantineEntry {
  id: string;
  lane: string;
  quarantine_ref: string;
  tip_oid: string;
}

export interface RunnerQuarantineAccepted {
  branch: string;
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
  reserved_cents: number;
  idle_destroy_after_s: number;
  live_sessions: number;
  not_brought_back: number;
  ungated: boolean;
}

export interface ProvisionBudgetView {
  cap_set: boolean;
  monthly_cap_cents: number;
  current_spend_cents: number;
  remaining_cents: number;
  period_ym: string;
  vms: CloudVmView[];
}

export interface TeardownOutcome {
  runner_id: string;
  resource_id: string;
  result: string;
  detail: string;
}

/** Maximum VM lifetimes the panel offers, in hours. */
export const VM_LIFETIME_HOURS = [2, 4, 8, 12, 24] as const;

export interface ProvisionRequest {
  alias: string;
  label: string;
  kind: string;
  size: string;
  region: string;
  idle_destroy_after_s: number;
  estimated_hourly_cents: number;
  max_lifetime_s?: number | null;
}

export interface CloudVmsConfigInput {
  provider: string;
  region: string;
  profile: string;
  owner_tag: string;
  monthly_budget_cap_cents: number;
  identity_file?: string | null;
  user?: string | null;
  arch?: string | null;
  subnet_id?: string | null;
  security_group_ids?: string[];
  instance_type?: string | null;
  idle_destroy_after_s?: number | null;
  max_lifetime_s?: number | null;
  endpoint?: string | null;
  host_public_key?: string | null;
  oci_image?: string | null;
  oci_runtime?: string | null;
}

export interface CloudVmsConfigView {
  configured: boolean;
  provider: string;
  region: string;
  profile: string;
  owner_tag: string;
  monthly_budget_cap_cents: number;
  identity_file?: string;
  user?: string;
  arch?: string;
  subnet_id?: string;
  security_group_ids?: string[];
  instance_type?: string;
  idle_destroy_after_s?: number;
  max_lifetime_s?: number;
  endpoint?: string;
  host_public_key?: string;
  oci_image?: string;
  oci_runtime?: string;
}

/** The plain public-key types a host CA may be, as `hostkey.rs` `CA_KEY_TYPES` lists them. */
const CA_KEY_TYPES = new Set([
  "ssh-ed25519",
  "ecdsa-sha2-nistp256",
  "ecdsa-sha2-nistp384",
  "ecdsa-sha2-nistp521",
  "ssh-rsa",
]);

function isPlainHostKeyType(kind: string | undefined): boolean {
  return Boolean(kind && (kind.startsWith("ssh-") || kind.startsWith("ecdsa-")) && !kind.includes("-cert-"));
}

function isBase64Token(token: string | undefined): boolean {
  return Boolean(token && /^[A-Za-z0-9+/=]+$/.test(token));
}

/**
 * Validates an out-of-band pinned SSH host key (`<type> <base64>` or the
 * `<host> <type> <base64>` form `ssh-keyscan` prints) or a host certificate
 * authority line (`@cert-authority <host> <type> <base64>`), rejecting
 * empty/control input. Mirrors `hostkey.rs` (`parse_pasted_key`,
 * `parse_host_ca`), which has the final say.
 */
export function isValidHostPublicKeyFormat(raw: string): boolean {
  const key = raw.trim();
  if (!key || key.length > 4096 || /[\u0000-\u001f\u007f]/.test(key)) return false;
  const parts = key.split(/\s+/);
  if (parts[0] === "@cert-authority") {
    if (key.length > 2048 || parts.length < 4) return false;
    const [, pattern, kind, b64] = parts;
    if (!pattern || /[,!*?|]/.test(pattern)) return false;
    return Boolean(kind && CA_KEY_TYPES.has(kind)) && isBase64Token(b64);
  }
  if (isPlainHostKeyType(parts[0])) return isBase64Token(parts[1]);
  return isPlainHostKeyType(parts[1]) && isBase64Token(parts[2]);
}

/**
 * Splits the Runners panel host-key field into `addRunner`'s `hostPublicKey`
 * and `hostCaLine` arguments: an `@cert-authority` line is a host CA, anything
 * else a host key.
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

/** Changes only the name a runner is shown under; its sessions and approvals stay. */
export function renameRunner(id: string, label: string): Promise<RunnerView> {
  return invoke<RunnerView>("cmd_runner_rename", { id, label: label.trim() });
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

export async function startRunnerSession(params: {
  repoPath: string;
  runnerId: string;
  launcher: RunnerLauncher;
  permissionMode?: RunnerPermissionMode | null;
  acknowledged?: boolean | null;
  prompt?: string | null;
  /** A named sign-in account for this start, on a host that uses the Mac's sign-in; null uses the host's own. */
  signinAccount?: string | null;
  rows?: number;
  cols?: number;
  bus?: Pick<PtyBus, "openOutput">;
  makeChannel?: ChannelFactory;
}): Promise<RunnerStarted> {
  const output = (params.bus ?? ptyBus).openOutput();
  try {
    const started = await invoke<RunnerStarted>("cmd_runner_start", {
      repoPath: params.repoPath,
      runnerId: params.runnerId,
      launcher: params.launcher,
      permissionMode: params.permissionMode ?? null,
      acknowledged: params.acknowledged ?? null,
      prompt: params.prompt?.trim() ? params.prompt.trim() : null,
      signinAccount: accountArg(params.signinAccount),
      rows: params.rows ?? 32,
      cols: params.cols ?? 120,
      onOutput: output.channel,
    });
    output.bind(started.terminal.id);
    rememberRunnerSession(started.terminal.id);
    return started;
  } catch (err) {
    output.release();
    throw err;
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
    const spawned = await invoke<TerminalSpawned>("cmd_runner_reconnect", {
      sessionId: params.sessionId,
      rows: params.rows ?? 32,
      cols: params.cols ?? 120,
      onOutput: output.channel,
    });
    output.bind(spawned.id);
    rememberRunnerSession(spawned.id);
    return spawned;
  } catch (err) {
    output.release();
    throw err;
  }
}

/** Opens ssh to the runner's host in a terminal, for the person to answer its prompts. */
export async function signinRunner(params: {
  runnerId: string;
  repoPath: string;
  rows?: number;
  cols?: number;
  bus?: Pick<PtyBus, "openOutput">;
}): Promise<TerminalSpawned> {
  const output = (params.bus ?? ptyBus).openOutput();
  try {
    const spawned = await invoke<TerminalSpawned>("cmd_runner_signin", {
      runnerId: params.runnerId,
      repoPath: params.repoPath,
      rows: params.rows ?? 32,
      cols: params.cols ?? 120,
      onOutput: output.channel,
    });
    output.bind(spawned.id);
    return spawned;
  } catch (err) {
    output.release();
    throw err;
  }
}

/** Closes the connection a sign-in left open. False when none was open. */
export function endRunnerSignin(runnerId: string): Promise<boolean> {
  return invoke<boolean>("cmd_runner_signin_end", { runnerId });
}

export function listRunnerSessions(repoPath?: string | null): Promise<RunnerSession[]> {
  return invoke<RunnerSession[]>("cmd_runner_sessions", {
    repoPath: repoPath?.trim() ? repoPath.trim() : null,
  });
}

export function stopRunnerSession(sessionId: string): Promise<StopOutcome> {
  return invoke<StopOutcome>("cmd_runner_stop", { sessionId });
}

export function bringBackRunnerSession(sessionId: string): Promise<SnapshotReview> {
  return invoke<SnapshotReview>("cmd_runner_bring_back", { sessionId });
}

export function listRunnerQuarantine(repoPath: string): Promise<RunnerQuarantineEntry[]> {
  return invoke<RunnerQuarantineEntry[]>("cmd_runner_quarantine_list", { repoPath });
}

export function reviewRunnerQuarantine(repoPath: string, id: string): Promise<SnapshotReview> {
  return invoke<SnapshotReview>("cmd_runner_quarantine_review", { repoPath, id });
}

/** Puts `branch` at the work, after a system dialog. Records the gate verdict once. */
export async function acceptRunnerQuarantine(
  repoPath: string,
  id: string,
  branch: string,
): Promise<RunnerQuarantineAccepted> {
  const result = await invoke<Guarded<RunnerQuarantineAccepted>>("cmd_runner_quarantine_accept", {
    repoPath,
    id,
    branch,
  });
  harnessStore.recordVerdict(result.policy, repoPath);
  return result.output;
}

/** Deletes the work from quarantine, after a system dialog. */
export function discardRunnerQuarantine(repoPath: string, id: string): Promise<void> {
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

/** The branch a review offers: the session's name and the commit, so work brought back twice gets two. */
export function reviewBranchName(review: Pick<SnapshotReview, "lane" | "manifest">): string {
  return `runner/${review.lane.split("/").pop()}-${review.manifest.tip_oid.slice(0, 8)}`;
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
