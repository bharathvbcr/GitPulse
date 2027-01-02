// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

pub mod agent_bus;
pub mod asset_read;
pub mod batch_land;
pub mod best_of_n;
pub mod budget;
pub mod campaign_formal;
pub mod churn_store;
pub mod commit_signature;
pub mod conflict_resolver;
pub mod conflict_service;
pub mod content_search;
pub mod cow_clone;
pub mod dcgrep;
pub mod deadbranch;
pub mod diff_dedup;
pub mod discard;
pub mod discard_lines;
pub mod file_commits;
pub mod file_save;
pub mod folder_browse;
pub mod folder_write;
pub mod git_cli;
pub mod git_reader;
pub mod git_writer;
pub(crate) mod gix_diff_stat;
pub(crate) mod gix_history;
pub(crate) mod gix_pool;
pub(crate) mod gix_refs;
pub mod gix_status;
pub mod handoff;
pub(crate) mod index_notes;
pub mod land_proposals;
pub mod land_queue;
pub(crate) mod lane_hooks;
pub(crate) mod left_behind;
pub mod lfs;
pub mod maintenance;
pub mod merge_tree;
#[cfg(test)]
mod merge_tree_adversarial_tests;
#[cfg(test)]
mod merge_tree_tests;
pub mod object_quarantine;
pub mod portless;
pub mod post_land_restack;
pub mod process;
pub mod provenance;
pub mod ref_cache;
pub(crate) mod remote_error;
pub mod remotes;
pub mod repo_op;
#[cfg(feature = "research-patch-fusion")]
pub mod research_patch_fusion;
pub mod research_runtime;
#[cfg(feature = "research-semantic-collision")]
pub mod research_semantic_collision;
#[cfg(feature = "research-task-routing")]
pub mod research_task_routing;
#[cfg(feature = "research-watchdog")]
pub mod research_watchdog;
pub mod restack_facts;
pub mod restore_loss;
pub mod retired_lane;
pub mod scope_inference;
pub mod sparse_checkout;
pub mod sqlite_wal;
pub mod stack_restack;
pub mod stash;
pub mod stash_clear;
pub mod submodules;
pub mod text_shape;
pub mod tuning_apply;
pub mod turn_checkpoint;
pub mod worktree;
#[cfg(all(test, unix))]
mod worktree_family_adversarial_tests;
mod worktree_family_disk;
pub mod worktree_hooks;
pub mod worktree_move;
pub mod worktree_tool;
pub(crate) mod worktree_undo;

pub use agent_bus::{
    list_lanes, post_message, read_messages, register_or_update_lane,
    register_or_update_lane_with_conflicts, release_lane, scan_parallel_agent_radar,
    AgentBusMessage, AgentInboxPage, AgentLaneClaim, ClaimConflict, OdbPairConflict,
    ParallelAgentRadarReport, SemanticLaneConflict,
};
pub use cow_clone::{reflink_copy_dir, reflink_ignored_caches, ReflinkResult};
pub use portless::{detect_worktree_routes, hash_port, read_portless_routes, WorktreeRouteInfo};
pub use worktree_hooks::{
    approve_worktree_hooks, preview_worktree_hooks, run_repo_hooks, HookCaller,
    HookExecutionResult, HookOutcome, WorktreeHooksConfig, WorktreeHooksPreview,
};

pub use commit_signature::{CommitSignature, CommitSignatureCheck, SignatureStatus};
pub use deadbranch::{
    DeadbranchBackupInfo, DeadbranchCleanResult, DeadbranchConfig, DeadbranchRestoreResult,
    DeadbranchScanResult, StaleBranchInfo,
};
pub use git_cli::{
    find_git_root, resolve_git_dir, resolve_repo, resolve_repo_git_safe, sandbox_join,
    sandbox_write, validate_repo, validate_repo_git_safe, ResolvedRepo,
};
pub use git_reader::{
    AuthorOwnership, BlameLine, BranchInfo, BranchStatsReport, BranchStatsUpdate,
    CodeAgeDistribution, CommitDetails, CommitFileChange, DoraReport, FileStatus, GitReader,
    HistoryWalkFilter, KnowledgeReport, OrphanedFile, PulseCommitSummary, PulseExtensionChurn,
    PulseFileChurn, PulseReport, ReflogEntry, RepoLanguageStat, TagInfo, TagList,
};
pub use git_writer::{
    CommitSessionContext, FixupMode, GitWriter, LatestOpSnapshot, OpRefEntry, OpRefSince,
    OpSnapshotList, OpSnapshotSummary, OpUndoExpectation, OpUndoOutcome, OpUndoPlan,
    RebaseActionKind, RebaseOutcome, RebaseOutcomeStatus, RebaseStep, ResetMode,
};
pub use provenance::{
    hydrate_trailer_session_notes, write_session_note, ProvenanceFreshness, SessionEpisodeNote,
    TrailerHydrationReport, VerificationNote,
};
pub use remotes::{RemoteChange, RemoteInfo, RemoteList};
pub use repo_op::{OperationAction, OperationKind, PauseReason, RepoOperation};
pub use stash::{StashAction, StashEntry};
pub use submodules::{SubmoduleChange, SubmoduleInfo, SubmoduleList, SubmoduleState};
pub use worktree::{
    add_sparse_worktree_zero_copy, add_worktree_extended, agent_kind, agent_session_slug,
    expand_sparse_cone_with_devmap, fork_worktree_extended, merge_and_teardown_worktree,
    merge_teardown_argv, MergeTeardownError, MergeTeardownResult, SparseWorktreeCreated,
    WorktreeDiffStat, WorktreeDivergence, WorktreeInfo,
};
