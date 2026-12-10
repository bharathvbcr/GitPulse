//! Typed cryptographic and wire-format errors for `waylode-vault`.
//!
//! Zero-leak invariant: no error variant carries plaintext secret material,
//! decrypted bytes, key bytes, or user paths. Every `Display` and `Debug`
//! representation emits only static category names.

use thiserror::Error;

/// Errors produced by `waylode-vault` cryptographic and wire-format operations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VaultCryptoError {
    /// A stored blob did not authenticate or is not a valid vault blob.
    #[error("vault blob is unreadable or failed authentication")]
    Unreadable,
    /// `master.gpk` is a version-1 Keychain-wrapped file from an earlier build.
    #[error("vault master file uses an unsupported earlier format")]
    EarlierFormat,
    /// A file or payload exceeds the format's maximum byte bound.
    #[error("payload exceeds maximum size ({0})")]
    TooLarge(&'static str),
    /// A file name or metadata field violates format validation rules.
    #[error("invalid vault input: {0}")]
    InvalidInput(&'static str),
    /// The OS CSPRNG failed to produce random bytes.
    #[error("random number generation failed")]
    RandomUnavailable,
    /// A wire payload or base64/length field is structurally malformed.
    #[error("malformed wire payload: {0}")]
    Malformed(&'static str),
    /// An Ed25519 signature failed strict verification.
    #[error("signature verification failed: {0}")]
    BadSignature(&'static str),
    /// AEAD encryption/decryption or X25519 key agreement failed.
    #[error("cryptographic operation failed: {0}")]
    CryptoFailed(&'static str),
    /// The local device is not listed as a recipient in a `SPEW` bundle.
    #[error("device is not a recipient of this epoch bundle")]
    NotARecipient,
}

pub type Result<T> = std::result::Result<T, VaultCryptoError>;
