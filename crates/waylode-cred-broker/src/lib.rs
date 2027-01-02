// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Per-VM ephemeral in-memory credential broker (`waylode-cred-broker`).
//!
//! Holds trust anchors, Claude API keys / setup tokens, forge tokens, and Manvi
//! provider credentials strictly in memory (`Zeroizing` buffers) and serves
//! authorized local processes over a `0600` Unix domain socket or pre-connected
//! `socketpair` inherited FD with `SO_PEERCRED` and caller-scoping enforcement.

pub mod peer;
pub mod protocol;
pub mod server;
pub mod sha256;
pub mod store;
#[cfg(unix)]
pub mod supervisor;
