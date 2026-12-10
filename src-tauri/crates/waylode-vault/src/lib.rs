//! `waylode-vault`: auditable, dependency-minimal cryptographic primitives and
//! wire formats for Waylode's local secrets vault and E2EE team space secrets.
//!
//! # Scope and audit boundary
//!
//! This crate contains **zero** UI, Tauri, filesystem, or network dependencies.
//! It owns:
//!
//! - [`vault_format`]: Local vault version files (`GPVF` v1), Secure Enclave
//!   master wraps (`GPVK` v2), and cross-platform OS keychain master wraps
//!   (`GPVK` v3).
//! - [`space`]: Team Space epoch key distribution (`SPEW` v1), Space secrets
//!   (`SPSE` v1), Space messaging (`SMSE` v1), sealed wake previews (`GPPV` v1),
//!   generic E2EE envelopes, and killswitch reason envelopes.
//! - [`error`]: Zero-leak typed error enum ([`VaultCryptoError`]).
//!
//! # Zero-leak contract
//!
//! Secret material stays in [`zeroize::Zeroizing`] buffers and never enters
//! error strings or `Debug` output.

pub mod error;
pub mod space;
pub mod vault_format;

pub use error::{Result, VaultCryptoError};

/// Largest plaintext file accepted by the local vault (256 KiB).
pub const MAX_FILE_BYTES: usize = 256 * 1024;

/// Versions kept per file in the local vault.
pub const MAX_VERSIONS: usize = 10;

/// Maximum files per repository in the local vault.
pub const MAX_FILES_PER_REPOSITORY: usize = 32;

/// Default idle timeout (seconds) before an unlocked vault master key is zeroized.
pub const IDLE_TIMEOUT_SECS: u64 = 5 * 60;

#[cfg(test)]
mod kat_tests;
