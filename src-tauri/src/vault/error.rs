//! Every way a vault operation refuses.
//!
//! Typed so a caller can tell a locked vault from a damaged one, and so a
//! command can put a stable `code` on the wire. No variant carries a value, a
//! key or a path inside the vault: the one refusal for "this blob did not
//! open" is [`VaultError::Unreadable`], whatever made it not open (a wrong key,
//! a flipped bit, a file moved to another repository's slot), because telling
//! them apart would tell an attacker which part of a forged file was wrong.

use crate::ipc_error::{CommandError, IpcError, IpcErrorKind};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultError {
    /// The key is not in memory. Asking for presence is the caller's choice.
    Locked,
    /// The person refused or cancelled the user-presence check.
    PresenceRefused,
    /// This machine has no Secure Enclave, or no device password to check.
    PresenceUnavailable,
    /// A stored blob did not authenticate, or is not a vault blob at all.
    Unreadable,
    /// The Secure Enclave key the vault key is sealed to cannot be used on this
    /// Mac (the files came from another Mac, the enclave was reset, or the blob
    /// is damaged) while the sealed key is still on disk. Making a new key would
    /// orphan every file.
    KeyLost,
    /// `master.gpk` is a version-1 file, made by an earlier Labs build that
    /// kept its wrapping key in the Keychain. This build cannot open it and
    /// never replaces it: a new key would orphan every file it protects.
    EarlierFormat,
    /// The Secure Enclave (or the random source) failed in a way that is none
    /// of the above; the text is an error domain and code, never key material.
    KeyStore(String),
    /// No such file or version.
    NotFound,
    /// A file over [`super::MAX_FILE_BYTES`].
    TooLarge,
    /// The repository already holds [`super::MAX_FILES_PER_REPOSITORY`] files.
    TooManyFiles,
    /// The file cannot be a vault file (not UTF-8 where a dotenv is expected, a
    /// line that is not `KEY=VALUE`, an unusable name). The text names a line
    /// number, never a line.
    InvalidFile(String),
    /// A dotenv variable the vault will not inject (`PATH`, `DYLD_*`,
    /// `GITPULSE_*`, ...). The text is the variable's name.
    ReservedVariable(String),
    /// `op` is not installed, so an `op://` reference cannot be read. The
    /// reference is never injected as a literal.
    OpNotInstalled,
    /// `op` ran and did not return the item (signed out, no such item, too slow).
    ReferenceFailed,
    /// A stored `op://` reference is not shaped like one.
    InvalidReference,
    /// A filesystem operation failed; the text is an `io::ErrorKind` label.
    Io(String),
    /// The person said No in a native confirmation or closed the file picker.
    Declined,
    /// `secrets_vault` is disabled in Settings → Features.
    FeatureDisabled,
    /// `secrets_vault` is blocked by the offline E2EE Crypto-Audit Gate until
    /// preview acknowledgement is confirmed in Settings → Features.
    CryptoAuditGateBlocked,
    /// Worktree hydration or sync failed; text is a fixed category, never a secret.
    HydrateRefused(String),
}

pub type Result<T> = std::result::Result<T, VaultError>;

impl VaultError {
    /// The stable wire code (`IpcError.detail.code`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::Locked => "locked",
            Self::PresenceRefused => "presence_refused",
            Self::PresenceUnavailable => "presence_unavailable",
            Self::Unreadable => "unreadable",
            Self::KeyLost => "key_lost",
            Self::EarlierFormat => "earlier_format",
            Self::KeyStore(_) => "key_store",
            Self::NotFound => "not_found",
            Self::TooLarge => "too_large",
            Self::TooManyFiles => "too_many_files",
            Self::InvalidFile(_) => "invalid_file",
            Self::ReservedVariable(_) => "reserved_variable",
            Self::OpNotInstalled => "op_not_installed",
            Self::ReferenceFailed => "reference_failed",
            Self::InvalidReference => "invalid_reference",
            Self::Io(_) => "io",
            Self::Declined => "declined",
            Self::FeatureDisabled => "feature_disabled",
            Self::CryptoAuditGateBlocked => "crypto_audit_gate_active",
            Self::HydrateRefused(_) => "hydrate_refused",
        }
    }

    pub(crate) fn io(error: &std::io::Error) -> Self {
        Self::Io(format!("{:?}", error.kind()))
    }
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locked => f.write_str("The vault is locked."),
            Self::PresenceRefused => f.write_str("The identity check was refused or cancelled."),
            Self::PresenceUnavailable => {
                f.write_str("This computer has no identity check the vault can use.")
            }
            Self::Unreadable => f.write_str("A vault file could not be read; it is damaged or does not belong here."),
            Self::KeyLost => f.write_str(
                "The key that protects the vault cannot be used on this Mac (the vault came from another Mac, or the Secure Enclave was reset), so the vault files cannot be opened.",
            ),
            Self::EarlierFormat => f.write_str(
                "This vault was made by an earlier Labs build and cannot be opened by this one. Nothing was changed.",
            ),
            Self::KeyStore(why) => write!(f, "The Secure Enclave could not be used for the vault key: {why}"),
            Self::NotFound => f.write_str("That vault file or version does not exist."),
            Self::TooLarge => f.write_str("That file is too large for the vault."),
            Self::TooManyFiles => f.write_str("This repository already has the most vault files it can hold."),
            Self::InvalidFile(why) => write!(f, "That file cannot go in the vault: {why}"),
            Self::ReservedVariable(name) => write!(
                f,
                "The variable {name} is one Waylode will not set in a session, so this file was not added."
            ),
            Self::OpNotInstalled => f.write_str(
                "A vault entry is a 1Password reference and the 1Password command line tool (op) is not installed, so no secrets were added.",
            ),
            Self::ReferenceFailed => f.write_str(
                "A 1Password reference could not be read; sign in to 1Password and try again. No secrets were added.",
            ),
            Self::InvalidReference => f.write_str("A stored 1Password reference is not valid."),
            Self::Io(kind) => write!(f, "The vault could not read or write its files ({kind})."),
            Self::Declined => f.write_str("Nothing was changed."),
            Self::FeatureDisabled => f.write_str(
                "The secrets vault is disabled in Settings → Features.",
            ),
            Self::CryptoAuditGateBlocked => f.write_str(
                "The secrets vault is held under the E2EE Crypto-Audit Gate until you acknowledge preview usage.",
            ),
            Self::HydrateRefused(why) => write!(f, "Worktree hydration refused: {why}"),
        }
    }
}

impl std::error::Error for VaultError {}

impl From<VaultError> for CommandError {
    fn from(error: VaultError) -> Self {
        CommandError::typed_with_detail(
            IpcErrorKind::VaultRefused,
            error.to_string(),
            serde_json::json!({ "code": error.code() }),
        )
    }
}

impl From<VaultError> for IpcError {
    fn from(error: VaultError) -> Self {
        IpcError::new(IpcErrorKind::VaultRefused, error.to_string())
            .with_detail(serde_json::json!({ "code": error.code() }))
    }
}
