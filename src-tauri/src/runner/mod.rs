// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Remote runners: BYOK OpenSSH machines & ephemeral Cloud VMs that take an
//! agent session and send their work back cleanly through a local quarantine ref.
//!
//! 100% sign-in-free and paywall-free in Waylode Primary (`specs/003`).
//! Uses strict OpenSSH host-key verification and pins Waylode-owned
//! `known_hosts` files.

pub mod approval;
pub(crate) mod bundle;
pub mod cloud;
pub mod error;
pub mod hostkey;
pub mod launch;
pub mod mac_signin;
pub mod probe;
pub mod provision;
pub mod ptyd;
pub mod registry;
pub mod service;
pub mod ssh;
pub mod transport;
pub mod tunnel;
pub mod types;
pub mod wire;

#[cfg(test)]
mod real_ssh_tests;
#[cfg(test)]
mod runner_tests;

pub use error::{Code, RunnerError, RunnerRefusal};
pub use provision::{BudgetCapConfig, RunnerTransport};
pub use registry::{Origin, Runner, Session, SessionState, SshRef};
pub use service::{
    start_tick, AddPins, AttemptLink, RunnerService, StartRequest, TabSpec, TabTransport,
};
pub use types::{
    ApprovalList, ApprovalView, CheckStatus, CloudVmView, EndedApproval, ProbeCheck,
    ProvisionBudgetView, RunnerProbe, RunnerSession, RunnerStarted, RunnerStatus, RunnerView,
    StopOutcome, TeardownOutcome, TickReport,
};
