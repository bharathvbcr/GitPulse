// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Firebase App Hosting, as `src-tauri/src/firebase` sends it.

use super::RolloutState;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirebaseFailureKind {
    #[default]
    CliMissing,
    CliStartup,
    LocalFiles,
    NotSignedIn,
    WrongAccount,
    MissingPermission,
    ApiDisabled,
    Network,
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RolloutCommit {
    pub hash: String,
    pub branch: Option<String>,
    pub message: Option<String>,
    pub author: Option<String>,
    pub commit_time: Option<String>,
    pub present_locally: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RolloutInfo {
    pub id: String,
    pub state: RolloutState,
    pub create_time: Option<String>,
    pub update_time: Option<String>,
    pub error: Option<String>,
    pub commit: Option<RolloutCommit>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BackendInfo {
    pub id: String,
    pub location: Option<String>,
    pub uri: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FirebaseProjectAlias {
    pub alias: String,
    pub project_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FirebaseFailure {
    pub kind: FirebaseFailureKind,
    pub title: String,
    pub next_step: String,
    pub permission: Option<String>,
    pub role: Option<String>,
    pub api: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FirebaseAttempt {
    pub argv: Vec<String>,
    pub cwd: String,
    pub started_at_ms: u64,
    pub duration_ms: u64,
    pub exit_code: Option<i32>,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub spawn_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FirebaseAccount {
    pub checked: bool,
    pub email: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FirebaseCliProbe {
    pub present: bool,
    pub program: String,
    pub version: Option<String>,
    pub reason: Option<String>,
    pub failure: Option<FirebaseFailure>,
    pub attempt: Option<FirebaseAttempt>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FirebaseCapability {
    pub available: bool,
    pub checked: bool,
    pub reason: Option<String>,
    pub attempt: Option<FirebaseAttempt>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FirebaseStatus {
    pub configured: bool,
    pub projects: Vec<FirebaseProjectAlias>,
    pub default_alias: Option<String>,
    pub projects_truncated: bool,
    pub has_apphosting_config: bool,
    pub cli: FirebaseCliProbe,
    pub rollout_listing: FirebaseCapability,
    pub firebaserc_error: Option<String>,
    pub firebasejson_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FirebaseRolloutsReport {
    pub available: bool,
    pub checked: bool,
    pub cli_present: bool,
    pub project_id: String,
    pub truncated: bool,
    pub unreachable: Vec<String>,
    pub walk_incomplete: Option<String>,
    pub error: Option<String>,
    pub failure: Option<FirebaseFailure>,
    pub attempts: Vec<FirebaseAttempt>,
    pub account: Option<FirebaseAccount>,
    pub backend_id: String,
    pub rollouts: Vec<RolloutInfo>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FirebaseBackendsReport {
    pub available: bool,
    pub checked: bool,
    pub cli_present: bool,
    pub project_id: String,
    pub truncated: bool,
    pub unreachable: Vec<String>,
    pub walk_incomplete: Option<String>,
    pub error: Option<String>,
    pub failure: Option<FirebaseFailure>,
    pub attempts: Vec<FirebaseAttempt>,
    pub account: Option<FirebaseAccount>,
    pub backends: Vec<BackendInfo>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RolloutCreateOutcome {
    pub project_id: String,
    pub backend_id: String,
    pub git_commit: String,
    pub created: bool,
    pub unconfirmed: Option<String>,
    pub error: Option<String>,
    pub failure: Option<FirebaseFailure>,
    pub attempts: Vec<FirebaseAttempt>,
    pub account: Option<FirebaseAccount>,
}
