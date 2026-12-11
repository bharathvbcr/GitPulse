//! Shared zero-paywall PR orchestration library for Waylode Primary, Waylode Labs,
//! and headless binaries (`wayloded`, `waylode-mcp`, `waylode-hook`).
//!
//! This crate intentionally has **zero** dependency on `waylode-edition-contract`,
//! `RemoteControlConfig`, or Tauri GUI crates. All safety invariants are enforced
//! inside the library behind narrow host traits:
//! - [`stacked_pr::GitExecutor`] for Git command execution and ref/OID validation
//! - [`pre_review::SecretRedactor`] (floored by `dc_redact::redact_secrets`) and
//!   [`pre_review::InspectToolPolicy`] for read-only pre-review inspection
//! - [`automations::CommandGate`] and [`automations::LoadVerdictReader`] /
//!   [`automations::LoadGovernorGate`] plus SHA-256 byte-for-byte repo approval
//! - [`best_of_n::validate_isolated_worktrees`] for strict CoW worktree isolation

pub mod automations;
pub mod best_of_n;
pub mod pre_review;
pub mod stacked_pr;
