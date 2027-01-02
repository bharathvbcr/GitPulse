// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Other forges and issue trackers.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeKind {
    #[default]
    GitHub,
    GitLab,
    Bitbucket,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackerKind {
    #[default]
    Linear,
    Jira,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ForgeRepoRef {
    pub kind: ForgeKind,
    pub host: String,
    pub owner: String,
    pub name: String,
    pub full_path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ForgeNoteReceipt {
    pub id: String,
    pub url: Option<String>,
    pub body: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkbenchOutboxSeed {
    pub op: String,
    pub state: String,
    pub idempotency_key: String,
    pub payload_digest: String,
    pub confirmed: bool,
    pub canonical_payload: serde_json::Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorkbenchImportedTask {
    pub id: String,
    pub title: String,
    pub description: String,
    pub status: String,
    pub priority: String,
    pub labels: Vec<String>,
    pub source_tracker: TrackerKind,
    pub external_key: String,
    pub external_id: String,
    pub external_url: String,
    pub updated_at: String,
    pub outbox_seed: WorkbenchOutboxSeed,
}
