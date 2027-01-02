// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the policy said about a write, and the write's answer.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicyVerdict {
    pub status: PolicyStatus,
    pub checked: bool,
    pub target: String,
    pub rule: String,
    pub severity: String,
    pub reason: String,
    pub demoted: String,
    pub grant_id: String,
    pub granted_by: String,
    pub widened: String,
    pub degraded: Vec<String>,
    pub task_id: String,
    pub detail: String,
    pub detail_code: String,
    pub ticket_id: String,
    pub key_id: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyStatus {
    Allowed,
    Demoted,
    Granted,
    Widened,
    Degraded,
    Warned,
    Blocked,
    /// The default: an absent verdict is a check that did not run.
    #[default]
    Unchecked,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Guarded<T> {
    pub policy: PolicyVerdict,
    pub output: T,
}

impl<T> Guarded<T> {
    pub fn allowed(output: T) -> Self {
        let policy = PolicyVerdict {
            status: PolicyStatus::Allowed,
            checked: true,
            ..Default::default()
        };
        Self { policy, output }
    }
}
