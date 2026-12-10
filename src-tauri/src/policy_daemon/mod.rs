//! OS MDM-anchored organization policy verification and local policy daemon
//! (`wayloded --policy-daemon`).
//!
//! # Trust model
//!
//! On MDM-enrolled workstations:
//! - Pinned Ed25519 verifying key sets (`pinned-keys.json`) and signed
//!   [`crate::remote::config::OrgPolicyBundle`] manifests (`org-policy-bundle.json`)
//!   live in OS-managed, root-owned directories (macOS `/Library/Managed Preferences`,
//!   Linux `/etc/gitpulse/policy`, Windows `HKLM\SOFTWARE\Policies\GitPulse`).
//! - Anti-rollback state (`anti-rollback.json`) lives in a root-owned state
//!   directory managed exclusively by `wayloded --policy-daemon`.
//! - Agent `PreToolUse` hooks query the local policy daemon over an authenticated
//!   local IPC socket and fail closed whenever MDM enrollment is present and the
//!   daemon, `manvi` sidecar, or signed bundle is missing, expired, revoked,
//!   rolled back, or unverifiable.
//! - On workstations without an MDM policy profile, single-developer local
//!   workflows continue unchanged without requiring elevated daemon installation.

pub mod client;
pub mod ipc;
pub mod mdm;
pub mod server;
pub mod state;

#[cfg(test)]
mod tests;
