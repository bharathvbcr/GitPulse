//! Quarantined snapshot import (ungated primary quarantine core).
//!
//! A snapshot is a lane (a branch) cut into a portable `git bundle` plus a
//! manifest. Importing one never checks anything out and never lands on a
//! branch: the bundle is verified, fetched into
//! `refs/gitpulse/quarantine/<id>/<lane>`, and reviewed (a risk list, secret
//! scan, and unified diff) until a human accepts it into a branch they name,
//! fast-forward only, or rejects it, which deletes the quarantine refs.
//!
//! Security-impact statement:
//! - Authority: every entry point requires a trusted repository
//!   ([`crate::engine::git_cli::validate_repo`]). Accept and reject are desktop
//!   IPC commands only; no MCP tool exists for them.
//! - Writes: only `refs/gitpulse/quarantine*/` on import and reject, and one
//!   `refs/heads/<name>` on accept. No working tree, index or config is written.
//! - Hooks: every git call runs with `core.hooksPath` pointed at nothing, so a
//!   `reference-transaction` or `post-*` hook the repository carries cannot fire
//!   during an import, a review or a decision.

pub mod bundle;
pub mod risk;

#[cfg(test)]
mod snapshot_tests;

/// Primary GitPulse runs snapshot quarantine ungated (zero sign-in/paywall).
pub(crate) fn require_gate() -> Result<(), crate::ipc_error::CommandError> {
    Ok(())
}

pub use bundle::{
    accept, export, import, list, reject, review, AcceptOutcome, ExportResult, ImportOptions,
    QuarantineEntry, ReviewedFile, SnapshotManifest, SnapshotReview, FORMAT_VERSION,
    MAX_BUNDLE_BYTES,
};
