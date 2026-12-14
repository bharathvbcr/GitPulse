import type { FolderListing, GrantSource } from "../repos/trustedFolders";

/**
 * Structured outcome of `cmd_clone_repo` under the two-phase staging clone gate.
 *
 * Inert repositories complete checkout automatically (`status: "completed"`).
 * Non-inert repositories pause in staging before worktree checkout or
 * `rename_noreplace` (`status: "needs_confirmation"`).
 */
export interface CloneOutcome {
  status: "completed" | "needs_confirmation";
  path: string;
  staging_id?: string;
  findings?: string[];
  summary?: string;
  in_trusted_folder: boolean;
}

export interface TrustGrantItem {
  repository: string;
  approved: string;
  granted_by: GrantSource;
  granted_at: number | null;
  live: boolean;
}

export interface TrustAlwaysAskItem {
  repository: string;
  granted_at: number | null;
  live: boolean;
}

export interface TrustInventory {
  grants: TrustGrantItem[];
  folders: FolderListing[];
  always_ask: TrustAlwaysAskItem[];
  truncated: boolean;
  unreadable: number;
  from_legacy_store: boolean;
}

export interface ClonePolicy {
  /** Always enforced by Rust Phase 1 staging (`--no-checkout` + `GIT_LFS_SKIP_SMUDGE=1`). */
  stagingGateEnforced: true;
  /** Default value for skipping Git LFS smudge during Phase 2 checkout. */
  skipLfsSmudgeDefault: boolean;
  /** Prevent submodule recursion by default during clone. */
  blockSubmodulesByDefault: boolean;
}
