// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Restacks: after a landing, and by hand (`engine/stack_restack.rs`, `engine/post_land_restack.rs`).

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoResolvedFile {
    pub path: String,
    pub tier: ResolutionTier,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostLandRestackStep {
    pub branch: String,
    pub onto: String,
    pub fork_point: String,
    pub old_tip: String,
    pub new_tip: Option<String>,
    pub status: RestackStatus,
    pub note: Option<String>,
    pub settled: Vec<AutoResolvedFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RestackRecord {
    pub id: String,
    pub created_at_ms: u64,
    pub target_branch: String,
    pub snapshot_ref: String,
    pub finished: bool,
    pub undone: bool,
    pub by_hand: bool,
    pub undo_held: bool,
    pub undo_left: Vec<String>,
    pub interrupted: bool,
    pub steps: Vec<PostLandRestackStep>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MovedBranch {
    pub branch: String,
    pub old_tip: String,
    pub new_tip: String,
    pub settled: Vec<AutoResolvedFile>,
}

/// A branch that points into the restacked commits and stays where it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LeftOutBranch {
    pub branch: String,
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StackRestack {
    pub branch: String,
    pub onto: String,
    pub moved: Vec<MovedBranch>,
    pub left_out: Vec<LeftOutBranch>,
    pub record_id: Option<String>,
    pub backup: Option<String>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlannedMove {
    pub branch: String,
    pub old_tip: String,
}

/// What the person agreed to. The host refuses when any of it is different now.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgreedRestack {
    pub base: String,
    pub onto_tip: String,
    pub moves: Vec<PlannedMove>,
}

/// What a restack would do. Nothing has changed yet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StackRestackPlan {
    pub branch: String,
    pub onto: String,
    pub onto_tip: String,
    pub base: String,
    pub moves: Vec<PlannedMove>,
    pub left_out: Vec<LeftOutBranch>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResolutionTier {
    #[default]
    Tier1Imports,
    Tier1ManifestJson,
    Tier1ManifestToml,
    Tier1Lockfile,
    Tier2DevMapSymbolDisjoint,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestackStatus {
    #[default]
    Planned,
    Rewriting,
    Restacked,
    Suggested,
    Skipped,
    Kept,
    Refused,
    Conflict,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostLandRestackMode {
    Off,
    #[default]
    Suggest,
    Auto,
}
