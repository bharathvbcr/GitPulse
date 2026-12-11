import { invoke } from "../ipc/invoke";
import type { PolicyStatus, PolicyVerdict } from "../stores/harnessStore";

export interface CapabilityGrantMatch {
  grant_id: string;
  granted_by: string;
  reason: string;
  matched_path_glob: string | null;
  matched_argv_prefix: string | null;
  expires_at_epoch_secs: number;
  expires_at: string;
}

export interface PolicyDryRunResult {
  repo_path: string;
  working_dir: string;
  command: string;
  status: PolicyStatus;
  matched_rule: string;
  severity: string;
  reason: string;
  verdict: PolicyVerdict;
  active_grant: CapabilityGrantMatch | null;
  sandbox_eligible: boolean;
  sandbox_backend: string;
  sandbox_detail: string;
}

export type TerminalTeardownScope = "worktree_only" | "repo_family";

export interface TerminalTeardownGrant {
  scope: TerminalTeardownScope;
  allow_force_busy: boolean;
}

export interface CapabilityGrant {
  id: string;
  repo_path: string;
  granted_by: string;
  reason: string;
  path_globs: string[];
  argv_prefixes: string[];
  terminal_teardown?: TerminalTeardownGrant;
  created_at_epoch_secs: number;
  expires_at_epoch_secs: number;
  created_at: string;
  expires_at: string;
  ttl_secs: number;
}

export interface CreateCapabilityGrantInput {
  repoPath: string;
  ttlSecs: number;
  pathGlobs: string[];
  argvPrefixes: string[];
  reason: string;
  grantedBy?: string | null;
}

/**
 * Evaluates `command` in dry-run mode against Manvi policy + active scoped
 * capability grants + sandbox profile eligibility.
 */
export async function simulatePolicyCommand(
  repoPath: string,
  command: string,
  workingDir?: string | null,
): Promise<PolicyDryRunResult> {
  const trimmed = command.trim();
  if (!repoPath || !trimmed) {
    throw new Error("Repository path and command are required for policy dry-run.");
  }
  // `cmd_policy_dry_run` is registered in src-tauri/src/lib.rs; a failure is
  // passed on as it came, never classified here by its text (see
  // scripts/error-classifier-contract.test.ts). Tauri's own refusal of an
  // unregistered command names the command, so the caller still sees which.
  return invoke<PolicyDryRunResult>("cmd_policy_dry_run", {
    repoPath,
    command: trimmed,
    workingDir: workingDir?.trim() || null,
  });
}

export async function createCapabilityGrant(
  input: CreateCapabilityGrantInput,
): Promise<CapabilityGrant> {
  return invoke<CapabilityGrant>("cmd_create_capability_grant", {
    repoPath: input.repoPath,
    ttlSecs: input.ttlSecs,
    pathGlobs: input.pathGlobs,
    argvPrefixes: input.argvPrefixes,
    reason: input.reason,
    grantedBy: input.grantedBy ?? null,
  });
}

export async function listCapabilityGrants(repoPath: string): Promise<CapabilityGrant[]> {
  return invoke<CapabilityGrant[]>("cmd_list_capability_grants", { repoPath });
}

export async function revokeCapabilityGrant(
  repoPath: string,
  grantId: string,
): Promise<boolean> {
  return invoke<boolean>("cmd_revoke_capability_grant", { repoPath, grantId });
}

/** Splits comma- or newline-separated glob/prefix lists cleanly. */
export function parseScopeList(raw: string): string[] {
  return raw
    .split(/[,\n]+/)
    .map((entry) => entry.trim())
    .filter(Boolean);
}
