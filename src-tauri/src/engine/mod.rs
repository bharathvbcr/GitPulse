pub mod agent_bus;
pub mod best_of_n;
pub mod bisect;
pub(crate) mod blame_cache;
pub mod budget;
pub mod campaign_formal;
pub mod churn_store;
pub mod commit_signature;
pub mod content_search;
pub mod cow_clone;
pub mod dcgrep;
pub mod deadbranch;
pub mod document_buffer;
pub mod folder_browse;
pub mod git_cli;
pub mod git_reader;
pub mod git_writer;
pub mod gix_pool;
pub mod gix_refs;
pub mod gix_status;
pub mod handoff;
pub mod investigation;
pub mod land_proposals;
pub mod land_queue;
pub mod merge_tree;
#[cfg(test)]
mod merge_tree_adversarial_tests;
#[cfg(test)]
mod merge_tree_tests;
pub mod object_quarantine;
pub mod patch_session;
pub mod portless;
pub mod process;
pub mod provenance;
pub mod ref_cache;
pub mod regex_safety;
pub mod remotes;
pub mod repo_op;
pub mod sqlite_wal;
pub mod stash;
pub mod submodules;
pub mod text_shape;
pub mod tuning_apply;
pub mod turn_checkpoint;
pub mod workspace_tree;
pub mod worktree;
#[cfg(all(test, unix))]
mod worktree_family_adversarial_tests;
mod worktree_family_disk;
pub mod worktree_hooks;
pub mod worktree_hooks_import;

pub use agent_bus::{
    list_lanes, post_message, read_messages, register_or_update_lane,
    register_or_update_lane_with_conflicts, release_lane, scan_parallel_agent_radar,
    AgentBusMessage, AgentInboxPage, AgentLaneClaim, ClaimConflict, OdbPairConflict,
    ParallelAgentRadarReport, SemanticLaneConflict,
};
pub use cow_clone::{reflink_copy_dir, reflink_ignored_caches, ReflinkResult};
pub use portless::{detect_worktree_routes, hash_port, read_portless_routes, WorktreeRouteInfo};
pub use worktree_hooks::{
    approve_worktree_hooks, prepare_worktree_run_action, preview_worktree_hooks, run_repo_hooks,
    save_worktree_hooks, HookExecutionResult, HookOutcome, WorktreeHooksConfig,
    WorktreeHooksPreview, WorktreeRunPlan,
};
pub use worktree_hooks_import::{
    detect_competitor_hooks, import_competitor_hooks, CompetitorHooksCandidate,
};

pub use commit_signature::{CommitSignature, CommitSignatureCheck, SignatureStatus};
pub use deadbranch::{
    DeadbranchBackupInfo, DeadbranchCleanResult, DeadbranchConfig, DeadbranchRestoreResult,
    DeadbranchScanResult, StaleBranchInfo,
};
pub use git_cli::{
    find_git_root, resolve_git_dir, resolve_repo, resolve_repo_batch_entry, resolve_repo_git_safe,
    sandbox_join, sandbox_write, validate_repo, validate_repo_git_safe, BatchResolveEntry,
    BatchResolveError, ResolvedRepo,
};
pub use git_reader::{
    AuthorOwnership, BlameLine, BranchCounts, BranchInfo, BranchListQuery, BranchListScope,
    BranchPage, BranchStatsReport, BranchStatsUpdate, CodeAgeDistribution, CommitDetails,
    CommitFileChange, DoraReport, FileStatus, GitReader, KnowledgeReport, OrphanedFile,
    PulseCommitSummary, PulseExtensionChurn, PulseFileChurn, PulseReport, ReflogEntry,
    ReflogPage, RepoLanguageStat, TagInfo, TagList,
};
pub use git_writer::{
    CommitOptions, CommitSigningConfig, CommitSigningMode, GitWriter, OpRefEntry, OpSnapshotList,
    OpSnapshotSummary, OpUndoExpectation, OpUndoOutcome, OpUndoPlan, RebaseActionKind, RebaseStep,
    ResetMode,
};
pub use investigation::{
    BlameOptions, FileHistoryEntry, FileHistoryOptions, FileHistoryReport, InvestigationEngine,
    LineHistoryEntry, LineHistoryOptions, LineHistoryReport, PickaxeFileChange, PickaxeHit,
    PickaxeMode, PickaxeOptions, PickaxeReport,
};
pub use provenance::{ProvenanceFreshness, SessionEpisodeNote, VerificationNote};
pub use remotes::{RemoteChange, RemoteInfo, RemoteList};
pub use repo_op::{
    BisectLogAction, BisectLogEntry, BisectState, OperationAction, OperationKind, RepoOperation,
};
pub use stash::{StashAction, StashEntry};
pub use submodules::{SubmoduleChange, SubmoduleInfo, SubmoduleList, SubmoduleState};
pub use worktree::{
    add_sparse_worktree_zero_copy, add_worktree_extended, agent_kind, agent_session_slug,
    expand_sparse_cone_with_devmap, fork_worktree_extended, merge_and_teardown_worktree,
    merge_teardown_argv, MergeTeardownError, MergeTeardownResult, SparseWorktreeCreated,
    WorktreeDiffStat, WorktreeDivergence, WorktreeInfo,
};
