//! What the webview sees of the vault. Names, sizes, numbers and enums; never a
//! value.
//!
//! Every type here is an output of a `cmd_vault_*` command (or part of one) and
//! is mirrored field for field in `src/lib/vault/types.ts`. The contract test
//! `no_command_return_type_can_carry_a_value` (in `vault/tests.rs`) reads this
//! file and refuses a field whose name says "value", "content", "secret" and the
//! like, or whose type is anything but a number, a bool, an enum from this file
//! or a name list. It exists because a `String` field called `data` would pass
//! the compiler and leak the file.

use serde::{Deserialize, Serialize};

/// Whether the vault can be used on this machine, in the order the panel tests
/// the gates: feature enabled, E2EE Crypto-Audit Gate, presence support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultAvailability {
    /// `secrets_vault` is disabled in Settings -> Features.
    Disabled,
    /// `secrets_vault` is blocked by the offline E2EE Crypto-Audit Gate.
    CryptoAuditGateBlocked,
    /// No user-presence / keystore check exists here. The vault does not fall back.
    PresenceUnavailable,
    Available,
}

/// What a launch did with the vault. Carried on the spawned session so a tab
/// can say it holds secrets, or say why it does not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultLaunch {
    /// The repository has no vault files (or the feature is disabled/signed out): nothing was asked.
    #[default]
    NotUsed,
    /// The session was launched with the repository's vault secrets.
    Injected,
    /// An agent-originated or orchestrated launch never receives vault secrets.
    AgentRefused,
    /// The vault was locked and the person refused or cancelled the check. The
    /// session runs without its secrets.
    PresenceRefused,
    /// The vault was locked and this machine has no presence check. The session
    /// runs without its secrets.
    PresenceUnavailable,
    /// An `op://` reference could not be read (1Password CLI missing, signed
    /// out, slow, or no such item). The session runs without any of them.
    ReferenceFailed,
    /// The vault could not be read (damaged file, lost key). The session runs
    /// without its secrets.
    Unreadable,
}

/// How a vault file is delivered at launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultFileKind {
    /// `KEY=value` lines; each becomes an environment variable.
    Dotenv,
    /// Any other file; it appears in the session's private directory.
    File,
}

/// What happened to the plaintext after it was encrypted into the vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaintextDisposition {
    /// The file chosen was not in the repository's working tree, so nothing was
    /// offered for removal.
    NotOffered,
    /// The person was asked and kept it.
    Kept,
    /// The person was asked and it was deleted.
    Removed,
    /// The person said yes and the delete failed; the file is still there.
    RemoveFailed,
}

/// Where the vault stands, from local state only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultStatus {
    pub availability: VaultAvailability,
    pub unlocked: bool,
    /// How long the key stays in memory with no use.
    pub idle_timeout_secs: u32,
    /// Seconds until the key is dropped if nothing uses it; `None` when locked.
    pub expires_in_secs: Option<u32>,
    /// Why the vault is unusable beyond "not turned on".
    pub problem: Option<String>,
}

/// One stored version of a file. Size and time are what the version's header
/// says; they are shown, never trusted to decide anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultVersionInfo {
    pub version: u32,
    /// Unix seconds.
    pub created_at: u64,
    pub size: u32,
}

/// One vault file as the panel lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultFileInfo {
    /// Hex; names the file inside the repository's slot.
    pub file_id: String,
    pub name: String,
    pub kind: VaultFileKind,
    /// Bytes of the current version.
    pub size: u32,
    /// The current version number.
    pub version: u32,
    /// Unix seconds the current version was stored.
    pub updated_at: u64,
    /// The variable names a dotenv file defines (empty for other files).
    pub variable_names: Vec<String>,
    /// The subset of `variable_names` whose stored value is a raw value rather
    /// than an `op://` reference, so the panel can suggest a reference.
    pub raw_variables: Vec<String>,
    /// Every kept version, newest first.
    pub versions: Vec<VaultVersionInfo>,
}

/// A repository's vault slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultListing {
    /// True when the key is not in memory: `files` is empty because naming a
    /// file's variables needs the key, not because there are none.
    pub locked: bool,
    /// Files in the slot; known without the key.
    pub file_count: u32,
    pub files: Vec<VaultFileInfo>,
}

/// The result of adding a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultAdded {
    pub file: VaultFileInfo,
    /// What became of the file's plaintext copy in the working tree.
    pub local_copy: PlaintextDisposition,
}

/// Drift status of one vault file relative to a linked worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultDriftKind {
    InSync,
    MissingInWorktree,
    ModifiedInWorktree,
    NotIgnored,
    SkippedSymlink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultDriftItem {
    pub file_id: String,
    pub name: String,
    pub status: VaultDriftKind,
    pub variable_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultDriftReport {
    pub locked: bool,
    pub in_sync_count: u32,
    pub drifted_count: u32,
    pub items: Vec<VaultDriftItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultHydrateOutcome {
    pub hydrated_count: u32,
    pub skipped_count: u32,
    pub hydrated_names: Vec<String>,
    pub skipped_names: Vec<String>,
    pub reference_only_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSyncOutcome {
    pub repo_id: String,
    pub pushed_count: u32,
    pub pulled_count: u32,
    pub conflict_names: Vec<String>,
    pub snapshot_id: Option<String>,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultAuditEntry {
    pub event_id: String,
    pub action: String,
    pub file_id: String,
    pub name: String,
    pub epoch: u64,
    pub occurred_at: u64,
    pub variable_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultAuditLog {
    pub entries: Vec<VaultAuditEntry>,
}

/// Every field name any type in this file may have. The contract test checks
/// that the declarations above use only these, so adding a field is a decision
/// someone makes here, in review, rather than by accident.
pub const OUTPUT_FIELD_NAMES: &[&str] = &[
    "availability",
    "unlocked",
    "idle_timeout_secs",
    "expires_in_secs",
    "problem",
    "version",
    "created_at",
    "size",
    "file_id",
    "name",
    "kind",
    "updated_at",
    "variable_names",
    "raw_variables",
    "versions",
    "locked",
    "file_count",
    "files",
    "file",
    "local_copy",
    "status",
    "in_sync_count",
    "drifted_count",
    "items",
    "hydrated_count",
    "skipped_count",
    "hydrated_names",
    "skipped_names",
    "reference_only_names",
    "repo_id",
    "pushed_count",
    "pulled_count",
    "conflict_names",
    "snapshot_id",
    "seq",
    "event_id",
    "action",
    "epoch",
    "occurred_at",
    "entries",
];
