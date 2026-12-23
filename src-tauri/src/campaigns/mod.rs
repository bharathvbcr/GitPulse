// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Task-Board Campaign DAG supervisor and deterministic Failed-Run Replay Bundle exporter.

pub mod commands;
pub mod dag;
pub mod replay_bundle;
pub mod runner;

#[cfg(feature = "gui")]
pub use commands::{
    cmd_campaign_cancel, cmd_campaign_create, cmd_campaign_export_replay, cmd_campaign_land,
    cmd_campaign_list, cmd_campaign_start,
};
pub use commands::{
    export_campaign_replay_bundle_for_node, to_dag_view, CampaignDagView, CampaignNodeSpec,
    CampaignNodeView, ReplayBundleExport,
};
pub use dag::{
    list_supervisor_records, list_supervisors, load_supervisor, resolve_campaign_dag_path,
    save_supervisor, CampaignDag, CampaignDagError, CampaignDagSummary, CampaignDagSupervisor,
    CampaignNode, NodeRole, NodeStatus, MAX_CAMPAIGN_CONCURRENCY,
};
pub use replay_bundle::{
    export_replay_bundle, export_replay_bundle_json, write_replay_bundle, PolicyVerdictEntry,
    ReplayBundle, ReplayBundleRequest, ToolTraceEntry, MAX_BUNDLE_FIELD_BYTES,
    REPLAY_BUNDLE_VERSION,
};
pub use runner::{
    shared_campaign_runner, ActiveCampaignNodeHandle, CampaignConsent, CampaignLaunch,
    CampaignNodeConsent, CampaignNodeLaunchRequest, CampaignNodeLauncher, CampaignNodeRunOutcome,
    CampaignRunner, CampaignUpdateEmitter, CampaignUpdatedEvent, OnCampaignNodeComplete,
    CAMPAIGN_UPDATED_EVENT, DEFAULT_NODE_TIMEOUT,
};

#[cfg(test)]
mod tests;
