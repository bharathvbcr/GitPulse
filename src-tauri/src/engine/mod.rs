pub mod best_of_n;
pub mod content_search;
pub mod dcgrep;
pub mod folder_browse;
pub mod submodules;
pub mod tuning_apply;

pub use waylode_core::engine::{
    agent_bus, budget, campaign_formal, churn_store, commit_signature, cow_clone, deadbranch,
    git_cli, git_reader, git_writer, gix_status, handoff, land_proposals, land_queue, merge_tree,
    object_quarantine, portless, process, provenance, ref_cache, remotes, repo_op, sqlite_wal,
    stash, text_shape, turn_checkpoint, worktree, worktree_family_disk, worktree_hooks,
};

pub use agent_bus::{
    list_lanes, post_message, read_messages, register_or_update_lane,
    register_or_update_lane_with_conflicts, release_lane, scan_parallel_agent_radar,
    AgentBusMessage, AgentInboxPage, AgentLaneClaim, ClaimConflict, OdbPairConflict,
    ParallelAgentRadarReport, SemanticLaneConflict,
};
pub use cow_clone::{reflink_copy_dir, reflink_ignored_caches, ReflinkResult};
pub use portless::{detect_worktree_routes, hash_port, read_portless_routes, WorktreeRouteInfo};
pub use worktree_hooks::{
    approve_worktree_hooks, preview_worktree_hooks, run_repo_hooks, HookExecutionResult,
    HookOutcome, WorktreeHooksConfig, WorktreeHooksPreview,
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
    KnowledgeReport, OrphanedFile, PulseCommitSummary, PulseExtensionChurn, PulseFileChurn,
    PulseReport, ReflogEntry, RepoLanguageStat, TagInfo, TagList,
};
pub use git_writer::{
    GitWriter, OpRefEntry, OpSnapshotList, OpSnapshotSummary, OpUndoExpectation, OpUndoOutcome,
    OpUndoPlan, RebaseActionKind, RebaseStep, ResetMode,
};
pub use provenance::{ProvenanceFreshness, SessionEpisodeNote, VerificationNote};
pub use remotes::{RemoteChange, RemoteInfo, RemoteList};
pub use repo_op::{OperationAction, OperationKind, RepoOperation};
pub use stash::{StashAction, StashEntry};
pub use submodules::{SubmoduleChange, SubmoduleInfo, SubmoduleList, SubmoduleState};
pub use worktree::{
    add_sparse_worktree_zero_copy, add_worktree_extended, agent_kind, agent_session_slug,
    expand_sparse_cone_with_devmap, fork_worktree_extended, merge_and_teardown_worktree,
    merge_teardown_argv, MergeTeardownError, MergeTeardownResult, SparseWorktreeCreated,
    WorktreeDiffStat, WorktreeDivergence, WorktreeInfo,
};
