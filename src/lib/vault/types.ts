/**
 * The secrets vault payloads (`cmd_vault_*`), as Rust sends them.
 * Mirrors `src-tauri/src/vault/wire.rs`; `scripts/check-coverage-types.mjs`
 * pins each interface against its Rust struct, so the field names are the
 * wire's own (snake_case).
 *
 * Nothing here is secret, and that is the point: the page learns file names,
 * sizes, version numbers, times, the variable NAMES a dotenv file defines and
 * whether the vault is unlocked. There is deliberately no value, content or
 * secret field in any type below, and `vault.test.ts` reads this file to keep
 * it that way. A value only ever travels from the encrypted vault to the
 * process GitPulse launches, inside Rust.
 */

/** Whether the vault can be used here, in the order the gates are tested. */
export type VaultAvailability =
  | "disabled"
  | "crypto_audit_gate_blocked"
  | "presence_unavailable"
  | "available";

/** What a launch did with the vault; carried on `TerminalSpawned`. */
export type VaultLaunch =
  | "not_used"
  | "injected"
  | "agent_refused"
  | "presence_refused"
  | "presence_unavailable"
  | "reference_failed"
  | "unreadable";

/** How a vault file is delivered at launch: variables from a dotenv file, or a file in the session's private folder. */
export type VaultFileKind = "dotenv" | "file";

/** What became of the plaintext copy after it was encrypted into the vault. */
export type PlaintextDisposition = "not_offered" | "kept" | "removed" | "remove_failed";

/** Where the vault stands, from local state only. */
export interface VaultStatus {
  availability: VaultAvailability;
  unlocked: boolean;
  idle_timeout_secs: number;
  /** Seconds until the key is dropped if nothing uses it; `null` while locked. */
  expires_in_secs: number | null;
  problem: string | null;
}

/** One kept version of a file: its number, when it was stored (unix seconds) and its size in bytes. */
export interface VaultVersionInfo {
  version: number;
  created_at: number;
  size: number;
}

/** One vault file as the panel lists it. */
export interface VaultFileInfo {
  file_id: string;
  name: string;
  kind: VaultFileKind;
  size: number;
  version: number;
  updated_at: number;
  variable_names: string[];
  /** The subset of `variable_names` whose stored value is a raw value, not an `op://` reference. */
  raw_variables: string[];
  /** Every kept version, newest first. */
  versions: VaultVersionInfo[];
}

/** A repository's slot. `locked` with no `files` means the names are unreadable without the key, not that there are none. */
export interface VaultListing {
  locked: boolean;
  file_count: number;
  files: VaultFileInfo[];
}

/** The result of adding a file. */
export interface VaultAdded {
  file: VaultFileInfo;
  local_copy: PlaintextDisposition;
}

/** Drift status of one vault file relative to a linked worktree. */
export type VaultDriftKind =
  | "in_sync"
  | "missing_in_worktree"
  | "modified_in_worktree"
  | "not_ignored"
  | "skipped_symlink";

/** Drift status entry for one vault file in a linked worktree. */
export interface VaultDriftItem {
  file_id: string;
  name: string;
  status: VaultDriftKind;
  variable_names: string[];
}

/** Worktree `.env` / file drift report relative to the encrypted vault. */
export interface VaultDriftReport {
  locked: boolean;
  in_sync_count: number;
  drifted_count: number;
  items: VaultDriftItem[];
}

/** Result of hydrating vault files into a linked worktree. */
export interface VaultHydrateOutcome {
  hydrated_count: number;
  skipped_count: number;
  hydrated_names: string[];
  skipped_names: string[];
  reference_only_names: string[];
}

/** Result of pushing or pulling encrypted vault snapshots across devices. */
export interface VaultSyncOutcome {
  repo_id: string;
  pushed_count: number;
  pulled_count: number;
  conflict_names: string[];
  snapshot_id: string | null;
  seq: number;
}

/** One entry in the tamper-evident vault audit trail (names/ids only). */
export interface VaultAuditEntry {
  event_id: string;
  action: string;
  file_id: string;
  name: string;
  epoch: number;
  occurred_at: number;
  variable_names: string[];
}

/** Tail of vault audit entries for a repository. */
export interface VaultAuditLog {
  entries: VaultAuditEntry[];
}
