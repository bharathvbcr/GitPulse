// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shell out to the installed `devmap` CLI for operations Waylode delegates
//! out-of-process (full repository indexing and CLI `preview`), and read the
//! consumer `repo_map.json` navigator artifact.
//!
//! Waylode links `devmap-query` with the `parse` feature enabled so in-process
//! merge-queue planning (`plan_merge_queue`) has full AST delta extraction,
//! semantic filtering, and declaration-change verification with no external
//! daemon. Full map builds (`build` / `refresh`) and CLI `preview` remain
//! delegated to the installed `devmap` CLI through this module so repository
//! indexing stays out of the desktop/headless app lifecycle.

pub mod cli;
pub mod diagnostics;
pub mod init;
pub mod integrate;
pub mod live;
pub mod repo_map;
pub mod serve;
pub mod viz;

pub use cli::{
    build, doctor, is_build_in_flight, merge_queue_plan as cli_merge_queue_plan, preview,
    preview_many, preview_path_eligible, refresh, resolve_binary, status as cli_status,
    BuildOutcome, CliStatus, DevmapLookup, DoctorReport, PreviewFileResult, PreviewOutcome,
    MERGE_QUEUE_PLAN_DEADLINE, PREVIEW_DEBOUNCE,
};
#[cfg(feature = "gui")]
pub use diagnostics::set_app_handle as set_build_progress_handle;
pub use diagnostics::DevmapBuildProgress;
pub use init::{
    ensure_state_dir_excluded, initialize as initialize_repository, ExcludeOutcome, InitReport,
};
pub use integrate::{
    apply as apply_integration, host_cli_program, preview as preview_integration,
    probe_host_cli_with, probe_host_clis_with, survey as survey_integrations, HostCliStatus,
    IntegrationEntry, IntegrationHost, IntegrationKind, IntegrationPlan,
};
pub use live::{
    clear_live_echo_cooldown, decide_live_refresh, freshness_from_cli_status, maybe_refresh,
    missing_artifacts, LiveRefreshDecision, LiveRefreshFacts, LiveRefreshFactsDto,
    LiveRefreshOutcome,
};
pub use repo_map::{
    load_repo_map, parse_repo_map, repo_map_path, CapMeta, LivenessMeta, PreferredDeadLists,
    RepoMapDocument, RepoMapLoad, RepoMapSubsystem,
};
pub use serve::MergeQueuePlanRequest;
pub use viz::{
    code_graph_path, load_code_graph_viz, load_map_preview, GraphVizKind, GraphVizLoad,
    DEFAULT_VIZ_MAX_NODES,
};
