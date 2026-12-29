// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * TypeScript wire contracts mirroring `src-tauri/src/isolation/*` and `src-tauri/src/commands/isolation.rs`.
 */

export type IsolationPosture = "native" | "contained" | "container";

export type FloorTrustLevel = "none" | "local_advisory" | "enterprise_enforced";

export type SandboxOwner =
  | "none"
  | "provider_codex"
  | "provider_claude"
  | "provider_agy"
  | "waylode_seatbelt"
  | "waylode_bwrap"
  | "oci_container"
  | "apple_microvm"
  | "remote_container";

export type ContainerRuntimeKind =
  | "auto"
  | "docker"
  | "podman"
  | "kiri"
  | "orbstack"
  | "colima"
  | "rancher"
  | "apple_container"
  | "remote_ssh";

export type EgressMode = "open" | "allowlist" | "deny_all";

export type FindingSeverity = "block" | "warn";

export type EgressDecision =
  | "allowed"
  | "blocked_allowlist"
  | "blocked_raw_ip"
  | "blocked_metadata_ssrf"
  | "blocked_deny_all"
  | "blocked_invalid_target"
  | "blocked_unauthorized";

export interface CredentialBinding {
  env_var: string;
  allowed_origins: string[];
  header_name: string;
  header_prefix?: string;
}

export interface EgressPolicy {
  mode: EgressMode;
  allowed_domains: string[];
  deny_raw_ips: boolean;
  inject_credential_origins: string[];
  credential_bindings?: CredentialBinding[];
}

export interface ResourceLimits {
  memory_mib: number;
  cpus: number;
  pids_limit: number;
}

export type SigningFormat = "ssh" | "openpgp";

export interface HostSigningProfile {
  format: SigningFormat;
  signing_key: string;
  program?: string;
  /** Digest of the program as confirmed; set by the app, never typed. */
  program_sha256?: string;
}

/** What the person's global git settings say about signing. */
export interface GitSigningSettings {
  /** `openpgp`, `ssh`, or a format sandboxed sessions cannot use, such as `x509`. */
  format: string;
  signing_key: string;
  program: string;
  /** Why these cannot be confirmed as they stand, when they cannot. */
  problem: string | null;
}

export interface IsolationPolicy {
  posture: IsolationPosture;
  runtime: ContainerRuntimeKind;
  egress: EgressPolicy;
  limits: ResourceLimits;
  deny_read: string[];
  deny_write: string[];
  writable_roots: string[];
  allow_devcontainer: boolean;
  break_glass_devcontainer: boolean;
  scoped_git_signing?: boolean;
  host_signing_profile?: HostSigningProfile;
  /** Hide the repository's `.env` files from Contained sessions; absent while off. */
  protect_repo_env?: boolean;
  /** Shared Git directories of the repositories that switch leaves alone. */
  repo_env_readable?: string[];
  /** Contained Claude, Codex and Antigravity do not inherit other credentials; absent while off. */
  scrub_agent_credentials?: boolean;
}

/**
 * The isolation a session actually runs under (`EffectiveIsolation` in
 * `isolation/policy.rs`). `egress_mode` is what is enforced, not what was
 * asked for; `degraded_reason` says why the two differ.
 */
export interface EffectiveIsolation {
  owner: SandboxOwner;
  posture: IsolationPosture;
  runtime: ContainerRuntimeKind;
  egress_mode: EgressMode;
  limits: ResourceLimits;
  degraded_reason?: string;
}

export interface EnterprisePostureFloor {
  min_posture: IsolationPosture;
  mandatory_deny_read: string[];
  allowed_domains_cap: string[];
  allow_break_glass_devcontainer: boolean;
}

export interface FloorViolation {
  field: string;
  rule: string;
  message: string;
}

export interface EnforcedIsolationPolicy {
  saved_policy: IsolationPolicy;
  policy: IsolationPolicy;
  violations: FloorViolation[];
  floor?: EnterprisePostureFloor;
  trust_level: FloorTrustLevel;
  org_id?: string;
}

export interface BackendProbe {
  kind: ContainerRuntimeKind;
  available: boolean;
  version?: string;
  detail: string;
}

export interface DevcontainerFinding {
  severity: FindingSeverity;
  field: string;
  value: string;
  reason: string;
}

export interface DevcontainerAudit {
  found: boolean;
  path?: string;
  admitted: boolean;
  findings: DevcontainerFinding[];
  safe_image?: string;
  safe_workspace_folder?: string;
  safe_remote_user?: string;
  safe_features: string[];
}

export interface ReconcileReport {
  boot_id: string;
  removed: string[];
  kept: string[];
  errors: string[];
}

export interface EgressAuditEntry {
  timestamp_secs: number;
  method: string;
  target_host: string;
  target_origin: string;
  decision: EgressDecision;
  credential_injected: boolean;
  detail: string;
}

export type SigningDecision =
  | "signed"
  | "rejected_unauthorized"
  | "rejected_invalid_payload"
  | "rejected_repo_mismatch"
  | "rejected_unsupported_format"
  | "rejected_host_signing_failed";

export interface SigningAuditEntry {
  timestamp_secs: number;
  lane_id: string;
  repo_root: string;
  object_kind: string;
  format: string;
  decision: SigningDecision;
  detail: string;
}

export interface HostResignPushResult {
  lane_branch: string;
  previous_sha: string;
  resigned_sha: string;
  commits_resigned: number;
  /** `null` when the re-signed branch was not pushed. */
  pushed_remote: string | null;
  pushed_ref: string | null;
}
