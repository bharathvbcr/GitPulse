use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use crate::engine::worktree::WorktreeInfo;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LiveSession {
    pub kind: String,
    pub pid: u32,
    pub entrypoint: String,
    pub status: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_us: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_caller: bool,
    #[serde(skip)]
    pub ide_hosted: bool,
    #[serde(skip)]
    pub terminal_session_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LiveSessionNode {
    pub pid: u32,
    pub kind: String,
    pub children: Vec<LiveSessionNode>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LiveWorktree {
    pub path: String,
    pub sessions: Vec<LiveSession>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<LiveSessionNode>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub children_truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveKindStatus {
    pub kind: String,
    pub ok: bool,
    pub error: String,
    pub sessions: u32,
    pub unverified: u32,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LiveSessionFacet {
    pub ok: bool,
    pub sessions: u32,
    pub kinds: Vec<LiveKindStatus>,
    pub worktrees: Vec<LiveWorktree>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub attribution_error: String,
}

pub mod live_sessions {
    use super::*;

    #[derive(Debug, Clone, Default)]
    pub struct Observation {
        pub facet: LiveSessionFacet,
    }

    pub fn observe() -> Observation {
        crate::host::insights_hooks()
            .map(|h| (h.observe_live_sessions)())
            .unwrap_or_else(|| Observation {
                facet: LiveSessionFacet {
                    ok: true,
                    ..LiveSessionFacet::default()
                },
            })
    }

    pub fn attribute(observation: &Observation, worktree_paths: &[String]) -> LiveSessionFacet {
        crate::host::insights_hooks()
            .map(|h| (h.attribute_live_sessions)(observation, worktree_paths))
            .unwrap_or_else(|| LiveSessionFacet {
                ok: true,
                ..LiveSessionFacet::default()
            })
    }
}

pub mod claims {
    use serde::{Deserialize, Serialize};
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ClaimSource {
        Declared,
        Observed,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct FileClaim {
        pub source: ClaimSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub run_id: Option<String>,
        pub path: String,
        pub worktree: String,
        pub ts_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub cwd: Option<String>,
    }

    #[derive(Debug, Clone, Default)]
    pub struct StoreRead {
        pub rows: Vec<FileClaim>,
        pub skipped: usize,
        pub future_rows: usize,
        pub dropped: usize,
        pub untrusted: bool,
    }

    pub fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }

    pub fn read_for_worktree(worktree: &Path, now_ms: u64) -> Result<StoreRead, String> {
        crate::host::insights_hooks()
            .map(|h| (h.read_claims_for_worktree)(worktree, now_ms))
            .unwrap_or_else(|| Ok(StoreRead::default()))
    }

    pub fn transfer_file_claims_with_holders(
        repo_path: &Path,
        from_holders: &[String],
        to_run_or_peer: &str,
        to_session_id: Option<&str>,
        to_worktree: &Path,
        files: &[String],
        now_ms: u64,
    ) -> Result<usize, String> {
        crate::host::insights_hooks()
            .map(|h| {
                (h.transfer_file_claims_with_holders)(
                    repo_path,
                    from_holders,
                    to_run_or_peer,
                    to_session_id,
                    to_worktree,
                    files,
                    now_ms,
                )
            })
            .unwrap_or(Ok(0))
    }
}

pub mod merge_conflicts {
    use super::*;
    use crate::engine::object_quarantine::MergeCandidate;

    #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
    pub struct PairVerdict {
        pub a_path: String,
        pub b_path: String,
        pub a_head: String,
        pub b_head: String,
        pub verdict: MergeCandidate,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
    pub struct MergeConflicts {
        pub ok: bool,
        pub error: String,
        pub worktrees: u32,
        pub pairs_total: u32,
        pub pairs_checked: u32,
        pub same_head_pairs: u32,
        pub clean: u32,
        pub conflict: u32,
        pub unknown: u32,
        pub truncated: bool,
        pub items: Vec<PairVerdict>,
    }

    pub fn merge_conflicts_from_lanes(
        repo: &Path,
        lanes: &[&WorktreeInfo],
        active_paths: Option<&HashSet<String>>,
        max_pairs: usize,
        budget: Duration,
    ) -> MergeConflicts {
        crate::host::insights_hooks()
            .map(|h| (h.merge_conflicts_from_lanes)(repo, lanes, active_paths, max_pairs, budget))
            .unwrap_or_else(|| MergeConflicts {
                ok: true,
                ..MergeConflicts::default()
            })
    }
}
