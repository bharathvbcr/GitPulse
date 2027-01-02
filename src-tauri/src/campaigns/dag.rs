// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Multi-step Task-Board Campaign DAG supervisor.
//!
//! Coordinates parallel `Author` and adversarial `Verifier` lanes over an
//! acyclic dependency graph, integrating directly with
//! [`crate::engine::campaign_formal::CampaignController`] for:
//! 1. Cycle detection (Kahn topological verification) and dangling-dependency refusal,
//! 2. Fail-closed dependency gating (a node runs only after all `depends_on` pass;
//!    any failed/blocked upstream cascades `Blocked` downstream),
//! 3. Bounded concurrency (`max_concurrency`), and
//! 4. Adversarial `Verifier` gating before any `Author` output can land on the
//!    target branch via `CampaignController::commit_target_branch`.

use crate::engine::campaign_formal::{
    validate_revision_oid, BulletinEntry, CampaignController, CampaignViolation, LaneRole,
    LeaseMode, LeaseScope, TargetCommitRecord,
};
use crate::engine::git_cli::{resolve_git_common_dir, validate_repo};
use crate::fs_entry::{read_bounded_nofollow, BoundedRead};
use crate::ipc_error::CommandError;
use crate::path_layout::{repo_records_dir, CAMPAIGN_RECORDS};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// Default maximum concurrency cap accepted for a Campaign DAG (configurable via `fleet_limits.max_campaign_concurrency`).
pub const MAX_CAMPAIGN_CONCURRENCY: usize = 128;
/// Most steps a campaign that runs agents may have.
pub const MAX_CAMPAIGN_STEPS: usize = 8;

/// Execution role of a node in a Campaign DAG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeRole {
    Author,
    Verifier,
}

/// Lifecycle state of a single DAG node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Pending,
    Running,
    Passed,
    Failed,
    Blocked,
    Cancelled,
}

/// Single step in a Task-Board Campaign DAG.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignNode {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub task_id: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub launcher: String,
    pub role: NodeRole,
    pub status: NodeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_id: Option<u64>,
    #[serde(default)]
    pub lease_scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
}

impl CampaignNode {
    /// Creates a new `Pending` node with empty error/timestamps.
    pub fn new(
        id: impl Into<String>,
        task_id: impl Into<String>,
        depends_on: Vec<String>,
        launcher: impl Into<String>,
        role: NodeRole,
    ) -> Self {
        let id = id.into();
        let task_id = task_id.into();
        let title = if task_id.is_empty() {
            id.clone()
        } else {
            task_id.clone()
        };
        Self {
            id,
            title,
            task_id,
            depends_on,
            launcher: launcher.into(),
            role,
            status: NodeStatus::Pending,
            proposal_id: None,
            lease_scopes: Vec::new(),
            error: None,
            started_at_ms: None,
            finished_at_ms: None,
            branch: None,
            worktree_path: None,
        }
    }
}

/// Declarative multi-step Campaign DAG specification + live state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignDag {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub repo_path: String,
    pub base_oid: String,
    pub max_concurrency: usize,
    pub nodes: Vec<CampaignNode>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Typed failure modes for Campaign DAG validation and state transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CampaignDagError {
    InvalidCampaignId(String),
    InvalidNodeId(String),
    DuplicateNodeId(String),
    EmptyField {
        node_id: String,
        field: String,
    },
    MissingDependency {
        node_id: String,
        dependency: String,
    },
    SelfDependency {
        node_id: String,
    },
    CycleDetected {
        nodes: Vec<String>,
    },
    InvalidConcurrency(usize),
    UnknownNode(String),
    NodeNotReady {
        node_id: String,
        reason: String,
    },
    InvalidTransition {
        node_id: String,
        from: NodeStatus,
        expected: NodeStatus,
    },
    ConcurrencyLimitReached {
        running: usize,
        max: usize,
    },
    VerifierGateNotSatisfied {
        reason: String,
    },
    FormalViolation(CampaignViolation),
    Io(String),
}

impl std::fmt::Display for CampaignDagError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidCampaignId(id) => write!(f, "invalid campaign id: {id:?}"),
            Self::InvalidNodeId(id) => write!(f, "invalid node id: {id:?}"),
            Self::DuplicateNodeId(id) => write!(f, "duplicate node id: {id}"),
            Self::EmptyField { node_id, field } => {
                write!(f, "node {node_id} has empty {field}")
            }
            Self::MissingDependency {
                node_id,
                dependency,
            } => {
                write!(f, "node {node_id} depends on unknown node {dependency}")
            }
            Self::SelfDependency { node_id } => {
                write!(f, "node {node_id} cannot depend on itself")
            }
            Self::CycleDetected { nodes } => {
                write!(
                    f,
                    "campaign DAG contains a cycle involving: {}",
                    nodes.join(", ")
                )
            }
            Self::InvalidConcurrency(max) => {
                let cap = crate::tool_config::fleet_limits().max_campaign_concurrency;
                write!(f, "invalid max_concurrency {max} (expected 1..={cap})")
            }
            Self::UnknownNode(id) => write!(f, "unknown campaign node: {id}"),
            Self::NodeNotReady { node_id, reason } => {
                write!(f, "node {node_id} is not ready: {reason}")
            }
            Self::InvalidTransition {
                node_id,
                from,
                expected,
            } => {
                write!(f, "node {node_id} is {from:?}, expected {expected:?}")
            }
            Self::ConcurrencyLimitReached { running, max } => {
                write!(f, "max concurrency reached ({running}/{max} running)")
            }
            Self::VerifierGateNotSatisfied { reason } => {
                write!(f, "adversarial verifier gate not satisfied: {reason}")
            }
            Self::FormalViolation(v) => write!(f, "formal campaign invariant violation: {v:?}"),
            Self::Io(msg) => write!(f, "campaign storage error: {msg}"),
        }
    }
}

impl std::error::Error for CampaignDagError {}

impl From<CampaignViolation> for CampaignDagError {
    fn from(v: CampaignViolation) -> Self {
        Self::FormalViolation(v)
    }
}

/// Validates a campaign or node identifier (ASCII alphanumeric, `-`, `_`).
pub fn validate_identifier(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl CampaignDag {
    /// Validates structural invariants, dependency integrity, and acyclicity,
    /// returning a deterministic topological ordering of node IDs.
    pub fn validate(&self) -> Result<Vec<String>, CampaignDagError> {
        if !validate_identifier(&self.id) {
            return Err(CampaignDagError::InvalidCampaignId(self.id.clone()));
        }
        let max_concurrency = crate::tool_config::fleet_limits().max_campaign_concurrency;
        if self.max_concurrency == 0 || self.max_concurrency > max_concurrency {
            return Err(CampaignDagError::InvalidConcurrency(self.max_concurrency));
        }
        validate_revision_oid(&self.base_oid)?;
        // Only a full commit id goes to Git from a record.
        if !crate::engine::git_writer::is_full_oid(&self.base_oid) {
            return Err(CampaignViolation::InvalidRevisionOid(self.base_oid.clone()).into());
        }

        let mut index_by_id: BTreeMap<&str, usize> = BTreeMap::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            if !validate_identifier(&node.id) {
                return Err(CampaignDagError::InvalidNodeId(node.id.clone()));
            }
            if node.task_id.trim().is_empty() {
                return Err(CampaignDagError::EmptyField {
                    node_id: node.id.clone(),
                    field: "task_id".to_string(),
                });
            }
            if node.launcher.trim().is_empty() {
                return Err(CampaignDagError::EmptyField {
                    node_id: node.id.clone(),
                    field: "launcher".to_string(),
                });
            }
            if index_by_id.insert(node.id.as_str(), idx).is_some() {
                return Err(CampaignDagError::DuplicateNodeId(node.id.clone()));
            }
        }

        // Build adjacency list & in-degrees for Kahn's topological sort.
        let n = self.nodes.len();
        let mut in_degree = vec![0usize; n];
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (idx, node) in self.nodes.iter().enumerate() {
            let mut seen_deps = BTreeSet::new();
            for dep in &node.depends_on {
                if dep == &node.id {
                    return Err(CampaignDagError::SelfDependency {
                        node_id: node.id.clone(),
                    });
                }
                let Some(&dep_idx) = index_by_id.get(dep.as_str()) else {
                    return Err(CampaignDagError::MissingDependency {
                        node_id: node.id.clone(),
                        dependency: dep.clone(),
                    });
                };
                if seen_deps.insert(dep_idx) {
                    in_degree[idx] += 1;
                    dependents[dep_idx].push(idx);
                }
            }
        }

        let mut queue = VecDeque::new();
        for (idx, &deg) in in_degree.iter().enumerate() {
            if deg == 0 {
                queue.push_back(idx);
            }
        }

        let mut topo = Vec::with_capacity(n);
        while let Some(u) = queue.pop_front() {
            topo.push(self.nodes[u].id.clone());
            for &v in &dependents[u] {
                in_degree[v] -= 1;
                if in_degree[v] == 0 {
                    queue.push_back(v);
                }
            }
        }

        if topo.len() != n {
            let cycle_nodes = in_degree
                .iter()
                .enumerate()
                .filter(|(_, &deg)| deg > 0)
                .map(|(idx, _)| self.nodes[idx].id.clone())
                .collect();
            return Err(CampaignDagError::CycleDetected { nodes: cycle_nodes });
        }

        Ok(topo)
    }

    /// Returns the number of nodes currently in [`NodeStatus::Running`].
    pub fn running_count(&self) -> usize {
        self.nodes
            .iter()
            .filter(|n| n.status == NodeStatus::Running)
            .count()
    }

    /// Returns true if `ancestor_id` reaches `descendant_id` along `depends_on` edges.
    pub fn reaches(&self, ancestor_id: &str, descendant_id: &str) -> bool {
        let map: BTreeMap<&str, &CampaignNode> =
            self.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let mut stack = vec![descendant_id];
        let mut visited = BTreeSet::new();
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            let Some(node) = map.get(cur) else {
                continue;
            };
            for dep in &node.depends_on {
                if dep == ancestor_id {
                    return true;
                }
                stack.push(dep.as_str());
            }
        }
        false
    }

    /// The steps no other step depends on, in the order of the campaign.
    fn terminals(&self) -> Vec<&CampaignNode> {
        let depended_on: BTreeSet<&str> = self
            .nodes
            .iter()
            .flat_map(|n| n.depends_on.iter().map(String::as_str))
            .collect();
        self.nodes
            .iter()
            .filter(|n| !depended_on.contains(n.id.as_str()))
            .collect()
    }

    /// Returns the single terminal node (out-degree 0) if the DAG has exactly one.
    pub fn terminal_node(&self) -> Option<&CampaignNode> {
        match self.terminals().as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    /// The verifiers the campaign ends in, in its order: one for a campaign that
    /// converges, one per branch for independent parallel branches.
    pub fn terminal_verifiers(&self) -> Vec<&CampaignNode> {
        self.terminals()
            .into_iter()
            .filter(|n| n.role == NodeRole::Verifier)
            .collect()
    }

    /// What may run agents: any acyclic DAG passing [`Self::validate`] with 2 to
    /// [`MAX_CAMPAIGN_STEPS`] steps where at least one `Author` exists, every
    /// branch ends in a `Verifier`, and every `Author` is gated by exactly one of
    /// those terminal verifiers. Branches either converge on one verifier or stay
    /// independent, each with its own; what lands is one commit either way.
    pub fn check_runnable(&self) -> Result<(), String> {
        let steps = self.nodes.len();
        if !(2..=MAX_CAMPAIGN_STEPS).contains(&steps) {
            return Err(format!(
                "A campaign runs 2 to {MAX_CAMPAIGN_STEPS} steps, not {steps}."
            ));
        }
        self.validate().map_err(|e| e.to_string())?;

        if !self.nodes.iter().any(|n| n.role == NodeRole::Author) {
            return Err("A campaign must include at least one author step.".to_string());
        }
        if let Some(unread) = self
            .nodes
            .iter()
            .find(|n| n.role == NodeRole::Verifier && n.depends_on.is_empty())
        {
            return Err(format!(
                "Verifier step '{}' depends on no step, so it has nothing to check.",
                unread.id
            ));
        }
        let terminals = self.terminals();
        if let Some(last) = terminals.iter().find(|n| n.role != NodeRole::Verifier) {
            return Err(format!(
                "Every branch of a campaign must end in a verifier step; '{}' is not one.",
                last.id
            ));
        }
        for author in self.nodes.iter().filter(|n| n.role == NodeRole::Author) {
            let gates: Vec<&str> = terminals
                .iter()
                .filter(|v| self.reaches(&author.id, &v.id))
                .map(|v| v.id.as_str())
                .collect();
            if gates.len() != 1 {
                return Err(format!(
                    "Author step '{}' must lead to exactly one terminal verifier step, not {} ({}).",
                    author.id,
                    gates.len(),
                    gates.join(", ")
                ));
            }
        }
        Ok(())
    }

    /// Enforces the adversarial verifier gate:
    /// - All nodes must be `Passed`.
    /// - At least one `Verifier` node must exist.
    /// - Every `Author` node must be transitively depended upon by at least one
    ///   `Verifier` node that has `Passed`.
    pub fn check_adversarial_verifier_gate(&self) -> Result<(), CampaignDagError> {
        let verifiers: Vec<&CampaignNode> = self
            .nodes
            .iter()
            .filter(|n| n.role == NodeRole::Verifier)
            .collect();
        if verifiers.is_empty() {
            return Err(CampaignDagError::VerifierGateNotSatisfied {
                reason: "campaign has no Verifier node".to_string(),
            });
        }
        for node in &self.nodes {
            if node.status != NodeStatus::Passed {
                return Err(CampaignDagError::VerifierGateNotSatisfied {
                    reason: format!(
                        "node {} ({:?}) has status {:?}, expected Passed",
                        node.id, node.role, node.status
                    ),
                });
            }
        }
        for author in self.nodes.iter().filter(|n| n.role == NodeRole::Author) {
            let covered = verifiers
                .iter()
                .any(|v| v.status == NodeStatus::Passed && self.reaches(&author.id, &v.id));
            if !covered {
                return Err(CampaignDagError::VerifierGateNotSatisfied {
                    reason: format!(
                        "author node {} is not gated by any passed Verifier node",
                        author.id
                    ),
                });
            }
        }
        Ok(())
    }
}

/// Summary status snapshot of a [`CampaignDagSupervisor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignDagSummary {
    pub id: String,
    pub repo_path: String,
    pub base_oid: String,
    pub target_oid: String,
    pub max_concurrency: usize,
    pub total_nodes: usize,
    pub pending: usize,
    pub running: usize,
    pub passed: usize,
    pub failed: usize,
    pub blocked: usize,
    pub cancelled: usize,
    pub ready_node_ids: Vec<String>,
    pub verifier_gate_satisfied: bool,
    pub bulletin_len: usize,
}

/// What running a campaign left behind. Empty until a person starts it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignRunRecord {
    /// Set when a person starts the campaign, and never cleared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    /// The branch checked out when the campaign was created, at its base
    /// commit: the only branch it can land on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    /// The author step whose work a person has to commit before the campaign
    /// goes on; see lane_hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting_commit: Option<String>,
    /// The commit each passed step ended at.
    #[serde(default)]
    pub commits: BTreeMap<String, String>,
    /// Host-created merge commit OIDs for multi-parent fan-in nodes, keyed by node ID.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub merged_inputs: BTreeMap<String, String>,
    /// The one commit that joins the branches of a campaign with several
    /// terminal verifiers, made once: it is what lands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed_into: Option<String>,
    /// What the clean-up after a landing kept, saved or could not do.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Read from the repository's own folder, where an agent could have written
    /// it ([`old_campaign_dir`]). It is shown and can be cancelled; nothing is
    /// run or landed on what it says.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub imported: bool,
}

/// Runtime supervisor pairing a [`CampaignDag`] with [`CampaignController`] formal invariants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignDagSupervisor {
    pub dag: CampaignDag,
    pub controller: CampaignController,
    pub integrator_lane: String,
    pub landed: bool,
    #[serde(default)]
    pub run: CampaignRunRecord,
    #[cfg(feature = "research-watchdog")]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub watchdog_telemetry:
        BTreeMap<String, crate::engine::research_watchdog::LaneWatchdogTelemetry>,
    #[cfg(feature = "research-watchdog")]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub watchdog_paused_nodes:
        BTreeMap<String, Vec<crate::engine::research_watchdog::WatchdogFinding>>,
}

impl CampaignDagSupervisor {
    /// Creates and validates a new supervisor, registering every node as a
    /// `LaneRole::Worker` lane plus a sole-committer `LaneRole::Integrator` lane.
    pub fn new(dag: CampaignDag) -> Result<Self, CampaignDagError> {
        dag.validate()?;
        let mut controller = CampaignController::try_new(dag.base_oid.clone())?;
        let integrator_lane = "integrator".to_string();
        controller.register_lane(&integrator_lane, LaneRole::Integrator)?;
        for node in &dag.nodes {
            if node.id == integrator_lane {
                return Err(CampaignDagError::InvalidNodeId(format!(
                    "{} is reserved for the integrator lane",
                    node.id
                )));
            }
            controller.register_lane(&node.id, LaneRole::Worker)?;
        }
        Ok(Self {
            dag,
            controller,
            integrator_lane,
            landed: false,
            run: CampaignRunRecord::default(),
            #[cfg(feature = "research-watchdog")]
            watchdog_telemetry: BTreeMap::new(),
            #[cfg(feature = "research-watchdog")]
            watchdog_paused_nodes: BTreeMap::new(),
        })
    }

    /// Returns node IDs eligible to launch now (fail-closed dependency gating,
    /// bounded by `max_concurrency`).
    pub fn ready_nodes(&self) -> Vec<String> {
        let running = self.dag.running_count();
        if running >= self.dag.max_concurrency {
            return Vec::new();
        }
        let available_slots = self.dag.max_concurrency - running;
        let status_by_id: BTreeMap<&str, NodeStatus> = self
            .dag
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.status))
            .collect();

        let mut ready = Vec::new();
        for node in &self.dag.nodes {
            if node.status != NodeStatus::Pending {
                continue;
            }
            let all_deps_passed = node
                .depends_on
                .iter()
                .all(|dep| status_by_id.get(dep.as_str()) == Some(&NodeStatus::Passed));
            if all_deps_passed {
                ready.push(node.id.clone());
                if ready.len() >= available_slots {
                    break;
                }
            }
        }
        crate::engine::research_runtime::select_campaign_ready_nodes(self, ready)
    }

    /// Study 010 double-gated blast-radius-aware scheduler extending
    /// [`Self::ready_nodes`] to partition pending nodes into non-overlapping
    /// predicted DevMap blast-radius cohorts so disjoint cohorts launch first
    /// and conflicting `Author` nodes serialize cleanly.
    #[cfg(feature = "research-task-routing")]
    pub fn ready_nodes_blast_radius_aware(
        &self,
        csr_opt: Option<&devmap_store::CsrGraphReader>,
        store_opt: Option<&devmap_store::Store>,
        config: &crate::engine::research_task_routing::BlastRadiusRoutingConfig,
    ) -> Result<
        crate::engine::research_task_routing::BlastRadiusSchedulePlan,
        crate::engine::research_task_routing::TaskRoutingError,
    > {
        crate::engine::research_task_routing::partition_ready_nodes_by_blast_radius(
            &self.dag, csr_opt, store_opt, config,
        )
    }

    /// Transitions a ready `Pending` node to `Running`, acquiring any declared
    /// write leases on [`CampaignController`] atomically.
    pub fn start_node(
        &mut self,
        node_id: &str,
        now_ms: u64,
    ) -> Result<BulletinEntry, CampaignDagError> {
        let running = self.dag.running_count();
        if running >= self.dag.max_concurrency {
            return Err(CampaignDagError::ConcurrencyLimitReached {
                running,
                max: self.dag.max_concurrency,
            });
        }

        let status_by_id: BTreeMap<String, NodeStatus> = self
            .dag
            .nodes
            .iter()
            .map(|n| (n.id.clone(), n.status))
            .collect();

        let idx = self
            .dag
            .nodes
            .iter()
            .position(|n| n.id == node_id)
            .ok_or_else(|| CampaignDagError::UnknownNode(node_id.to_string()))?;

        let node = &self.dag.nodes[idx];
        if node.status != NodeStatus::Pending {
            return Err(CampaignDagError::InvalidTransition {
                node_id: node_id.to_string(),
                from: node.status,
                expected: NodeStatus::Pending,
            });
        }
        for dep in &node.depends_on {
            match status_by_id.get(dep) {
                Some(NodeStatus::Passed) => {}
                Some(other) => {
                    return Err(CampaignDagError::NodeNotReady {
                        node_id: node_id.to_string(),
                        reason: format!("dependency {dep} has status {other:?}"),
                    });
                }
                None => {
                    return Err(CampaignDagError::MissingDependency {
                        node_id: node_id.to_string(),
                        dependency: dep.clone(),
                    });
                }
            }
        }

        if node.role == NodeRole::Author && !node.lease_scopes.is_empty() {
            let mut scopes = Vec::with_capacity(node.lease_scopes.len());
            for raw in &node.lease_scopes {
                let scope = if raw.ends_with('/') {
                    LeaseScope::dir(raw)?
                } else {
                    LeaseScope::file(raw)?
                };
                scopes.push(scope);
            }
            self.controller
                .acquire_leases(node_id, LeaseMode::Write, scopes)?;
        }

        let node_mut = &mut self.dag.nodes[idx];
        node_mut.status = NodeStatus::Running;
        node_mut.started_at_ms = Some(now_ms);
        self.dag.updated_at_ms = now_ms;
        #[cfg(feature = "research-watchdog")]
        {
            self.watchdog_telemetry.insert(
                node_id.to_string(),
                crate::engine::research_watchdog::LaneWatchdogTelemetry::new(now_ms),
            );
        }

        let entry = self.controller.post_bulletin(
            node_id,
            "node_started",
            &format!("task={} launcher={}", node_mut.task_id, node_mut.launcher),
        )?;
        crate::engine::research_runtime::on_campaign_node_started(self, node_id, now_ms);
        Ok(entry)
    }

    /// Completes a `Running` node as `Passed` or `Failed`.
    ///
    /// On `Passed` for an `Author` node with `staged_files`, stages a formal
    /// `PatchProposal` on `CampaignController`. On `Failed`, releases the node's
    /// write leases and marks all transitive dependents `Blocked` (fail-closed).
    pub fn complete_node(
        &mut self,
        node_id: &str,
        passed: bool,
        staged_files: Option<&[&str]>,
        error: Option<String>,
        now_ms: u64,
    ) -> Result<BulletinEntry, CampaignDagError> {
        let idx = self
            .dag
            .nodes
            .iter()
            .position(|n| n.id == node_id)
            .ok_or_else(|| CampaignDagError::UnknownNode(node_id.to_string()))?;

        if self.dag.nodes[idx].status != NodeStatus::Running {
            return Err(CampaignDagError::InvalidTransition {
                node_id: node_id.to_string(),
                from: self.dag.nodes[idx].status,
                expected: NodeStatus::Running,
            });
        }

        let role = self.dag.nodes[idx].role;
        let mut proposal_id = None;

        if passed {
            if role == NodeRole::Author {
                if let Some(files) = staged_files.filter(|f| !f.is_empty()) {
                    let target = self.controller.target_oid().to_string();
                    let pid = self.controller.stage_proposal(node_id, &target, files)?;
                    proposal_id = Some(pid);
                }
            }
            let node_mut = &mut self.dag.nodes[idx];
            node_mut.status = NodeStatus::Passed;
            node_mut.proposal_id = proposal_id;
            node_mut.error = None;
            node_mut.finished_at_ms = Some(now_ms);
            self.dag.updated_at_ms = now_ms;
            let entry = self.controller.post_bulletin(
                node_id,
                "node_passed",
                &format!("role={role:?} proposal_id={proposal_id:?}"),
            )?;
            Ok(entry)
        } else {
            let _ = self.controller.release_lane_leases(node_id);
            let err_msg = error.unwrap_or_else(|| "node execution failed".to_string());
            {
                let node_mut = &mut self.dag.nodes[idx];
                node_mut.status = NodeStatus::Failed;
                node_mut.error = Some(err_msg.clone());
                node_mut.finished_at_ms = Some(now_ms);
            }
            self.propagate_blocked(node_id);
            self.dag.updated_at_ms = now_ms;
            let entry = self
                .controller
                .post_bulletin(node_id, "node_failed", &err_msg)?;
            Ok(entry)
        }
    }

    /// Marks every transitive `Pending` dependent of `failed_id` as `Blocked`.
    fn propagate_blocked(&mut self, failed_id: &str) {
        let mut newly_blocked = vec![failed_id.to_string()];
        let mut visited = BTreeSet::new();
        while let Some(upstream) = newly_blocked.pop() {
            if !visited.insert(upstream.clone()) {
                continue;
            }
            for node in &mut self.dag.nodes {
                if node.status == NodeStatus::Pending
                    && node.depends_on.iter().any(|d| d == &upstream)
                {
                    node.status = NodeStatus::Blocked;
                    node.error = Some(format!("blocked by failed dependency {upstream}"));
                    newly_blocked.push(node.id.clone());
                }
            }
        }
    }

    /// Records one real `LandQueue`-landed commit OID for `proposal_id` through
    /// the sole `Integrator` lane after checking the adversarial `Verifier` gate.
    pub fn land_campaign_step(
        &mut self,
        proposal_id: u64,
        landed_oid: &str,
    ) -> Result<TargetCommitRecord, CampaignDagError> {
        self.dag.check_adversarial_verifier_gate()?;
        validate_revision_oid(landed_oid)?;
        let parent = self.controller.target_oid().to_string();
        if let Some(prop) = self.controller.proposals().get(&proposal_id).cloned() {
            if prop.base_oid != parent {
                let files_owned: Vec<String> = prop.touched_files.iter().cloned().collect();
                let files_refs: Vec<&str> = files_owned.iter().map(String::as_str).collect();
                let rebased_pid =
                    self.controller
                        .stage_proposal(&prop.worker_lane, &parent, &files_refs)?;
                return Ok(self.controller.commit_target_branch(
                    &self.integrator_lane,
                    rebased_pid,
                    &parent,
                    landed_oid,
                    true,
                )?);
            }
        }
        Ok(self.controller.commit_target_branch(
            &self.integrator_lane,
            proposal_id,
            &parent,
            landed_oid,
            true,
        )?)
    }

    /// Marks the campaign landed after the adversarial `Verifier` gate passes
    /// and all real `LandQueue` steps have been committed.
    pub fn mark_landed(&mut self, now_ms: u64) -> Result<(), CampaignDagError> {
        self.dag.check_adversarial_verifier_gate()?;
        self.landed = true;
        self.dag.updated_at_ms = now_ms;
        Ok(())
    }

    /// Lands the campaign onto `new_target_oid` ONLY after the adversarial
    /// `Verifier` gate passes and commits staged proposals through the sole
    /// `Integrator` lane.
    ///
    /// Multi-proposal landings must record real per-step commit OIDs from
    /// `LandQueue` via [`Self::land_campaign_step`] rather than synthetic step IDs.
    pub fn land_campaign(
        &mut self,
        new_target_oid: &str,
    ) -> Result<Vec<TargetCommitRecord>, CampaignDagError> {
        self.dag.check_adversarial_verifier_gate()?;
        validate_revision_oid(new_target_oid)?;

        let proposal_ids: Vec<u64> = self
            .dag
            .nodes
            .iter()
            .filter_map(|n| n.proposal_id)
            .collect();

        if proposal_ids.len() > 1 {
            return Err(CampaignDagError::Io(
                "multi-proposal campaign landing requires real LandQueue commit OIDs via land_campaign_step".to_string(),
            ));
        }

        let mut records = Vec::new();
        if let Some(&pid) = proposal_ids.first() {
            records.push(self.land_campaign_step(pid, new_target_oid)?);
        }
        self.landed = true;
        Ok(records)
    }

    /// Builds a read-only summary snapshot of the DAG state.
    pub fn summary(&self) -> CampaignDagSummary {
        let mut pending = 0;
        let mut running = 0;
        let mut passed = 0;
        let mut failed = 0;
        let mut blocked = 0;
        let mut cancelled = 0;
        for n in &self.dag.nodes {
            match n.status {
                NodeStatus::Pending => pending += 1,
                NodeStatus::Running => running += 1,
                NodeStatus::Passed => passed += 1,
                NodeStatus::Failed => failed += 1,
                NodeStatus::Blocked => blocked += 1,
                NodeStatus::Cancelled => cancelled += 1,
            }
        }
        CampaignDagSummary {
            id: self.dag.id.clone(),
            repo_path: self.dag.repo_path.clone(),
            base_oid: self.dag.base_oid.clone(),
            target_oid: self.controller.target_oid().to_string(),
            max_concurrency: self.dag.max_concurrency,
            total_nodes: self.dag.nodes.len(),
            pending,
            running,
            passed,
            failed,
            blocked,
            cancelled,
            ready_node_ids: self.ready_nodes(),
            verifier_gate_satisfied: self.dag.check_adversarial_verifier_gate().is_ok(),
            bulletin_len: self.controller.bulletin().entries().len(),
        }
    }

    /// Cancels a `Pending` or `Running` node (e.g., after coordinator intervention
    /// on a watchdog alert), releasing its write leases, blocking transitive
    /// dependents, and recording a `node_cancelled` bulletin entry.
    pub fn cancel_node(
        &mut self,
        node_id: &str,
        reason: Option<String>,
        now_ms: u64,
    ) -> Result<BulletinEntry, CampaignDagError> {
        let idx = self
            .dag
            .nodes
            .iter()
            .position(|n| n.id == node_id)
            .ok_or_else(|| CampaignDagError::UnknownNode(node_id.to_string()))?;

        let status = self.dag.nodes[idx].status;
        if !matches!(status, NodeStatus::Pending | NodeStatus::Running) {
            return Err(CampaignDagError::InvalidTransition {
                node_id: node_id.to_string(),
                from: status,
                expected: NodeStatus::Running,
            });
        }

        let _ = self.controller.release_lane_leases(node_id);
        let msg = reason.unwrap_or_else(|| "cancelled by coordinator".to_string());
        {
            let node_mut = &mut self.dag.nodes[idx];
            node_mut.status = NodeStatus::Cancelled;
            node_mut.error = Some(msg.clone());
            node_mut.finished_at_ms = Some(now_ms);
        }
        self.propagate_blocked(node_id);
        self.dag.updated_at_ms = now_ms;
        let entry = self
            .controller
            .post_bulletin(node_id, "node_cancelled", &msg)?;
        Ok(entry)
    }

    /// Prepares an interrupted or failed campaign to resume from its last
    /// passed checkpoint without rerunning `Passed` nodes.
    ///
    /// Releases stale write leases on every `Running`, `Failed`, or `Blocked`
    /// node, resets those nodes to `Pending` (clearing stale error/timestamps
    /// and worktree/branch metadata), and returns `(reset_node_ids, stale_lanes)`
    /// where `stale_lanes` lists `(node_id, branch, worktree_path)` tuples to
    /// retire safely before scheduling resumes.
    pub fn prepare_resume(
        &mut self,
        now_ms: u64,
    ) -> Result<(Vec<String>, Vec<(String, Option<String>, Option<String>)>), CampaignDagError>
    {
        if self.landed {
            return Err(CampaignDagError::Io(format!(
                "campaign '{}' has already been landed",
                self.dag.id
            )));
        }
        if self
            .dag
            .nodes
            .iter()
            .any(|n| n.status == NodeStatus::Cancelled)
        {
            return Err(CampaignDagError::Io(format!(
                "campaign '{}' was cancelled and cannot be resumed",
                self.dag.id
            )));
        }
        if !self.dag.nodes.is_empty()
            && self
                .dag
                .nodes
                .iter()
                .all(|n| n.status == NodeStatus::Passed)
        {
            return Err(CampaignDagError::Io(format!(
                "campaign '{}' already passed every step; land it instead of resuming",
                self.dag.id
            )));
        }

        let mut reset_ids = Vec::new();
        let mut stale_lanes = Vec::new();
        for node in &mut self.dag.nodes {
            if matches!(
                node.status,
                NodeStatus::Running | NodeStatus::Failed | NodeStatus::Blocked
            ) {
                let _ = self.controller.release_lane_leases(&node.id);
                if node.branch.is_some() || node.worktree_path.is_some() {
                    stale_lanes.push((
                        node.id.clone(),
                        node.branch.take(),
                        node.worktree_path.take(),
                    ));
                }
                self.run.merged_inputs.remove(&node.id);
                node.status = NodeStatus::Pending;
                node.error = None;
                node.started_at_ms = None;
                node.finished_at_ms = None;
                reset_ids.push(node.id.clone());
            }
        }
        self.run.awaiting_commit = None;
        self.dag.updated_at_ms = now_ms;
        let summary = if reset_ids.is_empty() {
            "resumed remaining pending nodes".to_string()
        } else {
            format!("reset nodes for resume: {}", reset_ids.join(", "))
        };
        let _ =
            self.controller
                .post_bulletin(&self.integrator_lane, "campaign_resumed", &summary)?;
        Ok((reset_ids, stale_lanes))
    }

    /// Takes the commit an `Author` step had already made when its run was cut
    /// off, instead of running the step again. The caller has checked that the
    /// step's worktree is settled at `commit_oid`, ahead of the step's input.
    pub fn adopt_recovered_author(
        &mut self,
        node_id: &str,
        commit_oid: &str,
        now_ms: u64,
    ) -> Result<BulletinEntry, CampaignDagError> {
        validate_revision_oid(commit_oid)?;
        let node = self
            .dag
            .nodes
            .iter_mut()
            .find(|n| n.id == node_id)
            .ok_or_else(|| CampaignDagError::UnknownNode(node_id.to_string()))?;
        if node.role != NodeRole::Author
            || !matches!(node.status, NodeStatus::Running | NodeStatus::Failed)
        {
            return Err(CampaignDagError::InvalidTransition {
                node_id: node_id.to_string(),
                from: node.status,
                expected: NodeStatus::Running,
            });
        }
        node.status = NodeStatus::Passed;
        node.error = None;
        node.started_at_ms.get_or_insert(now_ms);
        node.finished_at_ms = Some(now_ms);
        // A passed step keeps its leases until landing; see `complete_node`.
        self.run
            .commits
            .insert(node_id.to_string(), commit_oid.to_string());
        self.dag.updated_at_ms = now_ms;
        Ok(self.controller.post_bulletin(
            node_id,
            "node_recovered_adopted",
            &format!("adopted commit {commit_oid} made before the run was cut off"),
        )?)
    }

    /// Records a heartbeat for a DAG node (Study 008 consolidated watchdog).
    #[cfg(feature = "research-watchdog")]
    pub fn record_node_heartbeat(
        &mut self,
        node_id: &str,
        now_ms: u64,
    ) -> Result<(), CampaignDagError> {
        crate::engine::research_watchdog::require_runtime_flag()
            .map_err(|e| CampaignDagError::Io(e.to_string()))?;
        if !self.dag.nodes.iter().any(|n| n.id == node_id) {
            return Err(CampaignDagError::UnknownNode(node_id.to_string()));
        }
        self.watchdog_telemetry
            .entry(node_id.to_string())
            .or_insert_with(|| crate::engine::research_watchdog::LaneWatchdogTelemetry::new(now_ms))
            .record_heartbeat(now_ms);
        Ok(())
    }

    /// Records a retry attempt for a DAG node (`failed = true` increments consecutive retries).
    #[cfg(feature = "research-watchdog")]
    pub fn record_node_retry(
        &mut self,
        node_id: &str,
        failed: bool,
        now_ms: u64,
    ) -> Result<(), CampaignDagError> {
        crate::engine::research_watchdog::require_runtime_flag()
            .map_err(|e| CampaignDagError::Io(e.to_string()))?;
        if !self.dag.nodes.iter().any(|n| n.id == node_id) {
            return Err(CampaignDagError::UnknownNode(node_id.to_string()));
        }
        self.watchdog_telemetry
            .entry(node_id.to_string())
            .or_insert_with(|| crate::engine::research_watchdog::LaneWatchdogTelemetry::new(now_ms))
            .record_retry(failed, now_ms);
        Ok(())
    }

    /// Records a file edit and content hash for a DAG node (oscillation & scope-drift tracking).
    #[cfg(feature = "research-watchdog")]
    pub fn record_node_file_edit(
        &mut self,
        node_id: &str,
        file_path: &str,
        content_hash: &str,
        now_ms: u64,
        window: usize,
    ) -> Result<(), CampaignDagError> {
        crate::engine::research_watchdog::require_runtime_flag()
            .map_err(|e| CampaignDagError::Io(e.to_string()))?;
        if !self.dag.nodes.iter().any(|n| n.id == node_id) {
            return Err(CampaignDagError::UnknownNode(node_id.to_string()));
        }
        self.watchdog_telemetry
            .entry(node_id.to_string())
            .or_insert_with(|| crate::engine::research_watchdog::LaneWatchdogTelemetry::new(now_ms))
            .record_file_edit(file_path, content_hash, now_ms, window);
        Ok(())
    }

    /// Evaluates all `Running` DAG nodes against deterministic watchdog thresholds
    /// (stale heartbeat, retry loop, revert-safe edit oscillation, and out-of-`lease_scopes`
    /// scope drift).
    ///
    /// Emits structured `"watchdog_finding"` entries onto the hash-chained campaign
    /// bulletin. When `config.pause_on_trip` is enabled, pauses tripped nodes by
    /// releasing their write leases, transitioning them to `NodeStatus::Blocked`
    /// with a `[watchdog]` reason, and recording a `"watchdog_node_paused"` bulletin
    /// entry — without mutating any working tree or Git ref.
    #[cfg(feature = "research-watchdog")]
    pub fn sweep_watchdog(
        &mut self,
        now_ms: u64,
        config: &crate::engine::research_watchdog::WatchdogConfig,
    ) -> Result<CampaignWatchdogSweep, CampaignDagError> {
        use crate::engine::research_watchdog::{
            evaluate_lanes_sweep, require_runtime_flag, LaneWatchdogInput, LaneWatchdogTelemetry,
            WatchdogFinding,
        };
        require_runtime_flag().map_err(|e| CampaignDagError::Io(e.to_string()))?;
        config
            .validate()
            .map_err(|e| CampaignDagError::Io(e.to_string()))?;

        let mut inputs = Vec::new();
        let mut node_indices: BTreeMap<String, usize> = BTreeMap::new();
        for (idx, node) in self.dag.nodes.iter().enumerate() {
            if node.status != NodeStatus::Running {
                continue;
            }
            node_indices.insert(node.id.clone(), idx);
            let telemetry = self
                .watchdog_telemetry
                .get(&node.id)
                .cloned()
                .unwrap_or_else(|| {
                    LaneWatchdogTelemetry::new(node.started_at_ms.unwrap_or(now_ms))
                });
            inputs.push(LaneWatchdogInput {
                subject_id: node.id.clone(),
                branch: telemetry.branch.clone(),
                telemetry,
                sparse_cone: Vec::new(),
                lease_scopes: node.lease_scopes.clone(),
            });
        }

        let report = evaluate_lanes_sweep(&inputs, now_ms, config)
            .map_err(|e| CampaignDagError::Io(e.to_string()))?;

        let mut bulletin_entries = Vec::with_capacity(report.findings.len());
        let mut findings_by_node: BTreeMap<String, Vec<WatchdogFinding>> = BTreeMap::new();
        for finding in &report.findings {
            let payload = serde_json::to_string(finding)
                .map_err(|e| CampaignDagError::Io(format!("serialize watchdog finding: {e}")))?;
            let entry =
                self.controller
                    .post_bulletin(&finding.subject_id, "watchdog_finding", &payload)?;
            bulletin_entries.push(entry);
            findings_by_node
                .entry(finding.subject_id.clone())
                .or_default()
                .push(finding.clone());
        }

        let mut paused_nodes = Vec::new();
        if config.pause_on_trip {
            for (node_id, findings) in findings_by_node {
                let Some(&idx) = node_indices.get(&node_id) else {
                    continue;
                };
                let _ = self.controller.release_lane_leases(&node_id);
                let summary: Vec<&str> = findings.iter().map(|f| f.kind.as_str()).collect();
                let reason = format!("[watchdog] paused node: {}", summary.join(", "));
                {
                    let node_mut = &mut self.dag.nodes[idx];
                    node_mut.status = NodeStatus::Blocked;
                    node_mut.error = Some(reason.clone());
                }
                self.watchdog_paused_nodes.insert(node_id.clone(), findings);
                let pause_entry =
                    self.controller
                        .post_bulletin(&node_id, "watchdog_node_paused", &reason)?;
                bulletin_entries.push(pause_entry);
                paused_nodes.push(node_id);
            }
        }

        if !bulletin_entries.is_empty() {
            self.dag.updated_at_ms = now_ms;
        }

        Ok(CampaignWatchdogSweep {
            report,
            bulletin_entries,
            paused_nodes,
        })
    }

    /// Returns `true` if `node_id` is currently paused by the deterministic watchdog.
    #[cfg(feature = "research-watchdog")]
    pub fn is_node_watchdog_paused(&self, node_id: &str) -> bool {
        self.watchdog_paused_nodes.contains_key(node_id)
    }

    /// Resumes a node previously paused by [`Self::sweep_watchdog`].
    ///
    /// Re-acquires declared write leases fail-closed on `self.controller`,
    /// resets consecutive retries and updates the heartbeat timestamp to `now_ms`,
    /// transitions `NodeStatus::Blocked -> NodeStatus::Running`, and posts a
    /// `"watchdog_node_resumed"` bulletin entry.
    #[cfg(feature = "research-watchdog")]
    pub fn resume_watchdog_paused_node(
        &mut self,
        node_id: &str,
        now_ms: u64,
    ) -> Result<BulletinEntry, CampaignDagError> {
        crate::engine::research_watchdog::require_runtime_flag()
            .map_err(|e| CampaignDagError::Io(e.to_string()))?;
        let idx = self
            .dag
            .nodes
            .iter()
            .position(|n| n.id == node_id)
            .ok_or_else(|| CampaignDagError::UnknownNode(node_id.to_string()))?;
        if !self.watchdog_paused_nodes.contains_key(node_id)
            || self.dag.nodes[idx].status != NodeStatus::Blocked
        {
            return Err(CampaignDagError::InvalidTransition {
                node_id: node_id.to_string(),
                from: self.dag.nodes[idx].status,
                expected: NodeStatus::Blocked,
            });
        }

        let node = &self.dag.nodes[idx];
        if node.role == NodeRole::Author && !node.lease_scopes.is_empty() {
            let mut scopes = Vec::with_capacity(node.lease_scopes.len());
            for raw in &node.lease_scopes {
                let scope = if raw.ends_with('/') {
                    LeaseScope::dir(raw)?
                } else {
                    LeaseScope::file(raw)?
                };
                scopes.push(scope);
            }
            self.controller
                .acquire_leases(node_id, LeaseMode::Write, scopes)?;
        }

        self.watchdog_paused_nodes.remove(node_id);
        let tel = self
            .watchdog_telemetry
            .entry(node_id.to_string())
            .or_insert_with(|| {
                crate::engine::research_watchdog::LaneWatchdogTelemetry::new(now_ms)
            });
        tel.consecutive_retries = 0;
        tel.record_heartbeat(now_ms);

        let node_mut = &mut self.dag.nodes[idx];
        node_mut.status = NodeStatus::Running;
        node_mut.error = None;
        self.dag.updated_at_ms = now_ms;

        let entry = self.controller.post_bulletin(
            node_id,
            "watchdog_node_resumed",
            "watchdog pause acknowledged; leases re-acquired and node resumed",
        )?;
        Ok(entry)
    }
}

/// Result of a [`CampaignDagSupervisor::sweep_watchdog`] pass, pairing the
/// read-only sweep report, posted bulletin entries, and any paused node IDs.
#[cfg(feature = "research-watchdog")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampaignWatchdogSweep {
    pub report: crate::engine::research_watchdog::WatchdogSweepReport,
    pub bulletin_entries: Vec<BulletinEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paused_nodes: Vec<String>,
}

/// Largest campaign record that is read.
pub(crate) const MAX_RECORD_BYTES: usize = 16 * 1024 * 1024;
/// Most records that are read from [`old_campaign_dir`].
const MAX_OLD_RECORDS: usize = 1000;

fn io_error(error: impl std::fmt::Display) -> CampaignDagError {
    CampaignDagError::Io(error.to_string())
}

fn common_dir(repo: &Path) -> Result<PathBuf, CampaignDagError> {
    resolve_git_common_dir(repo).map_err(|e: CommandError| CampaignDagError::Io(e.into_message()))
}

/// Where the campaigns of `repo` are recorded, `<state_dir>/campaigns/<repo-key>`,
/// out of reach of a contained agent.
pub(crate) fn campaign_store_dir(repo: &Path) -> Result<PathBuf, CampaignDagError> {
    repo_records_dir(CAMPAIGN_RECORDS, &common_dir(repo)?).map_err(CampaignDagError::Io)
}

/// Where versions up to 0.2.0-beta.2 recorded them. An agent could write there, so a
/// campaign found only here is [`CampaignRunRecord::imported`]. Nothing deletes these.
pub(crate) fn old_campaign_dir(repo: &Path) -> Result<PathBuf, CampaignDagError> {
    Ok(common_dir(repo)?.join("gitpulse").join("campaigns"))
}

/// The records in `dir`, by name. A folder that is not there has none.
pub(crate) fn record_files(dir: &Path) -> Result<Vec<PathBuf>, CampaignDagError> {
    let unreadable = |e| io_error(format!("the campaigns could not be read: {e}"));
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unreadable(e)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(unreadable)?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            files.push(path);
        }
    }
    files.sort_unstable();
    Ok(files)
}

fn read_supervisor(path: &Path) -> Result<Option<CampaignDagSupervisor>, CampaignDagError> {
    let bytes = match read_bounded_nofollow(path, MAX_RECORD_BYTES) {
        Ok(bytes) => bytes,
        Err(BoundedRead::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error(format!("read {}: {e}", path.display()))),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| io_error(format!("parse {}: {e}", path.display())))
}

/// Validates raw JSON bytes of a persisted [`CampaignDagSupervisor`] against its
/// size bound, expected record ID, DAG structural invariants, and bulletin integrity.
pub(crate) fn validate_campaign_record_bytes(
    bytes: &[u8],
    expected_id: &str,
) -> Result<CampaignDagSupervisor, String> {
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(format!(
            "campaign record {expected_id:?} exceeds maximum size ({MAX_RECORD_BYTES} bytes)"
        ));
    }
    if !validate_identifier(expected_id) {
        return Err(format!("invalid campaign record id {expected_id:?}"));
    }
    let sup: CampaignDagSupervisor = serde_json::from_slice(bytes)
        .map_err(|e| format!("invalid campaign record JSON for {expected_id:?}: {e}"))?;
    if sup.dag.id != expected_id {
        return Err(format!(
            "campaign record id {:?} does not match filename stem {expected_id:?}",
            sup.dag.id
        ));
    }
    sup.dag
        .validate()
        .map_err(|e| format!("invalid campaign DAG {expected_id:?}: {e}"))?;
    sup.controller
        .bulletin()
        .verify_integrity()
        .map_err(|e| format!("invalid campaign bulletin for {expected_id:?}: {e:?}"))?;
    Ok(sup)
}

/// [`read_supervisor`] for a file in [`old_campaign_dir`], whatever the file itself
/// says about where it comes from.
fn read_old_supervisor(path: &Path) -> Result<Option<CampaignDagSupervisor>, CampaignDagError> {
    let Some(mut sup) = read_supervisor(path)? else {
        return Ok(None);
    };
    if path.file_stem().and_then(|stem| stem.to_str()) != Some(sup.dag.id.as_str()) {
        return Err(io_error(format!(
            "{} records a campaign of another name",
            path.display()
        )));
    }
    sup.run.imported = true;
    Ok(Some(sup))
}

/// Resolves the unified SQLite store path (`<state_dir>/repo-records.v1.sqlite`)
/// after validating `dag_id` and `repo_path`.
pub fn resolve_campaign_dag_path(
    repo_path: &str,
    dag_id: &str,
) -> Result<PathBuf, CampaignDagError> {
    if !validate_identifier(dag_id) {
        return Err(CampaignDagError::InvalidCampaignId(dag_id.to_string()));
    }
    let _repo = validate_repo(repo_path)
        .map_err(|e: CommandError| CampaignDagError::Io(e.into_message()))?;
    crate::repo_records_store::db_path().map_err(CampaignDagError::Io)
}

/// Persists a [`CampaignDagSupervisor`] in the unified SQLite store
/// (`<state_dir>/repo-records.v1.sqlite`) keyed by `(portable_repo_id, dag_id)`.
pub fn save_supervisor(supervisor: &CampaignDagSupervisor) -> Result<PathBuf, CampaignDagError> {
    if !validate_identifier(&supervisor.dag.id) {
        return Err(CampaignDagError::InvalidCampaignId(
            supervisor.dag.id.clone(),
        ));
    }
    let repo = validate_repo(&supervisor.dag.repo_path)
        .map_err(|e: CommandError| CampaignDagError::Io(e.into_message()))?;
    let common = common_dir(&repo)?;
    let repo_id = crate::repo_records_store::resolve_repo_id_for_write(&common)
        .map_err(CampaignDagError::Io)?;
    let db_path = crate::repo_records_store::db_path().map_err(CampaignDagError::Io)?;
    let mut conn = crate::repo_records_store::open_db(&db_path).map_err(CampaignDagError::Io)?;
    match crate::repo_records_store::import_legacy_campaigns(&mut conn, &repo_id, &common) {
        Ok(outcome) => {
            for (path, err) in outcome.errors {
                log::warn!(
                    target: "campaigns",
                    "legacy campaign {} could not be imported: {err}",
                    path.display()
                );
            }
        }
        Err(err) => log::warn!(target: "campaigns", "legacy campaign import failed: {err}"),
    }
    let json = serde_json::to_string_pretty(supervisor)
        .map_err(|e| io_error(format!("serialize campaign supervisor: {e}")))?;
    crate::repo_records_store::put_campaign(
        &conn,
        &repo_id,
        &supervisor.dag.id,
        &json,
        supervisor.dag.updated_at_ms,
    )
    .map_err(CampaignDagError::Io)?;
    Ok(db_path)
}

/// Loads a [`CampaignDagSupervisor`] from the unified SQLite store
/// (`<state_dir>/repo-records.v1.sqlite`), importing any legacy `<state_dir>/campaigns/<repo-key>`
/// records on first open, or falling back to `.git/gitpulse/campaigns` as an imported record.
pub fn load_supervisor(
    repo_path: &str,
    dag_id: &str,
) -> Result<Option<CampaignDagSupervisor>, CampaignDagError> {
    if !validate_identifier(dag_id) {
        return Err(CampaignDagError::InvalidCampaignId(dag_id.to_string()));
    }
    let repo = validate_repo(repo_path)
        .map_err(|e: CommandError| CampaignDagError::Io(e.into_message()))?;
    let common = common_dir(&repo)?;

    let from_store: Option<CampaignDagSupervisor> =
        match crate::repo_records_store::resolve_repo_id_for_read(&common) {
            crate::repo_records_store::ReadRepoIdentity::Portable(repo_id) => {
                let db_path = crate::repo_records_store::db_path().map_err(CampaignDagError::Io)?;
                let mut conn =
                    crate::repo_records_store::open_db(&db_path).map_err(CampaignDagError::Io)?;
                // Kept until it is known whether the store has this campaign: one that is
                // on disk but could not be imported is an error, not an absent campaign.
                let mut unreadable = None;
                match crate::repo_records_store::import_legacy_campaigns(
                    &mut conn, &repo_id, &common,
                ) {
                    Ok(outcome) => {
                        for (path, err) in outcome.errors {
                            log::warn!(
                                target: "campaigns",
                                "legacy campaign {} could not be imported: {err}",
                                path.display()
                            );
                            if path.file_stem().and_then(|stem| stem.to_str()) == Some(dag_id) {
                                unreadable = Some(format!("read {}: {err}", path.display()));
                            }
                        }
                    }
                    Err(err) => {
                        log::warn!(target: "campaigns", "legacy campaign import failed: {err}");
                        unreadable = Some(format!("import earlier campaigns: {err}"));
                    }
                }
                match crate::repo_records_store::get_campaign(&conn, &repo_id, dag_id)
                    .map_err(CampaignDagError::Io)?
                {
                    Some(raw) => Some(
                        serde_json::from_str(&raw)
                            .map_err(|e| io_error(format!("parse campaign {dag_id}: {e}")))?,
                    ),
                    None => match unreadable {
                        Some(why) => return Err(io_error(why)),
                        None => None,
                    },
                }
            }
            crate::repo_records_store::ReadRepoIdentity::ReadOnlyFallback => {
                let legacy_path = campaign_store_dir(&repo)?.join(format!("{dag_id}.json"));
                read_supervisor(&legacy_path)?
            }
        };

    let sup = match from_store {
        Some(sup) => sup,
        None => {
            let old = old_campaign_dir(&repo)?.join(format!("{dag_id}.json"));
            match read_old_supervisor(&old)? {
                Some(sup) => sup,
                None => return Ok(None),
            }
        }
    };
    sup.dag.validate()?;
    sup.controller.bulletin().verify_integrity()?;
    Ok(Some(sup))
}

/// Lists all persisted campaign DAG supervisors for a repository, with those that only an
/// earlier version recorded as imported ones. A record that cannot be read is left out,
/// and the log says so.
pub fn list_supervisor_records(
    repo_path: &str,
) -> Result<Vec<CampaignDagSupervisor>, CampaignDagError> {
    let repo = validate_repo(repo_path)
        .map_err(|e: CommandError| CampaignDagError::Io(e.into_message()))?;
    let common = common_dir(&repo)?;

    let mut out = Vec::new();
    let mut kept_ids = std::collections::HashSet::new();

    match crate::repo_records_store::resolve_repo_id_for_read(&common) {
        crate::repo_records_store::ReadRepoIdentity::Portable(repo_id) => {
            let db_path = crate::repo_records_store::db_path().map_err(CampaignDagError::Io)?;
            let mut conn =
                crate::repo_records_store::open_db(&db_path).map_err(CampaignDagError::Io)?;
            match crate::repo_records_store::import_legacy_campaigns(&mut conn, &repo_id, &common) {
                Ok(outcome) => {
                    for (path, err) in outcome.errors {
                        log::warn!(
                            target: "campaigns",
                            "legacy campaign {} could not be imported: {err}",
                            path.display()
                        );
                    }
                }
                Err(err) => {
                    log::warn!(target: "campaigns", "legacy campaign import failed: {err}");
                }
            }
            let rows = crate::repo_records_store::list_campaigns(&conn, &repo_id)
                .map_err(CampaignDagError::Io)?;
            for (record_id, raw) in rows {
                kept_ids.insert(record_id.clone());
                match serde_json::from_str::<CampaignDagSupervisor>(&raw) {
                    Ok(sup) => out.push(sup),
                    Err(e) => {
                        log::warn!(target: "campaigns", "a campaign ({record_id}) is not listed: {e}")
                    }
                }
            }
        }
        crate::repo_records_store::ReadRepoIdentity::ReadOnlyFallback => {
            let kept = record_files(&campaign_store_dir(&repo)?)?;
            for path in &kept {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    kept_ids.insert(stem.to_owned());
                }
                match read_supervisor(path) {
                    Ok(sup) => out.extend(sup),
                    Err(e) => log::warn!(target: "campaigns", "a campaign is not listed: {e}"),
                }
            }
        }
    }

    // An agent could make the old folder unreadable; that must not hide the campaigns here.
    let mut old = record_files(&old_campaign_dir(&repo)?).unwrap_or_else(|e| {
        log::warn!(target: "campaigns", "earlier campaigns are not listed: {e}");
        Vec::new()
    });
    old.retain(|path| {
        path.file_stem()
            .and_then(|s| s.to_str())
            .is_none_or(|stem| !kept_ids.contains(stem))
    });
    if old.len() > MAX_OLD_RECORDS {
        log::warn!(
            target: "campaigns",
            "listing {MAX_OLD_RECORDS} of {} earlier campaigns",
            old.len()
        );
        old.truncate(MAX_OLD_RECORDS);
    }
    for path in &old {
        match read_old_supervisor(path) {
            Ok(sup) => out.extend(sup),
            Err(e) => log::warn!(target: "campaigns", "a campaign is not listed: {e}"),
        }
    }
    out.sort_by(|a, b| a.dag.id.cmp(&b.dag.id));
    Ok(out)
}

/// Lists all persisted campaign DAG summaries for a repository.
pub fn list_supervisors(repo_path: &str) -> Result<Vec<CampaignDagSummary>, CampaignDagError> {
    Ok(list_supervisor_records(repo_path)?
        .into_iter()
        .map(|sup| sup.summary())
        .collect())
}

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[test]
    fn campaign_dag_accepts_100_max_concurrency_and_enforces_128_cap() {
        assert_eq!(MAX_CAMPAIGN_CONCURRENCY, 128);
        let nodes: Vec<CampaignNode> = (0..100)
            .map(|i| {
                CampaignNode::new(
                    format!("node-{i:03}"),
                    format!("task-{i:03}"),
                    Vec::new(),
                    "claude",
                    NodeRole::Author,
                )
            })
            .collect();
        let dag = CampaignDag {
            id: "fleet-100".to_string(),
            title: "100-branch fleet".to_string(),
            repo_path: "/tmp/repo".to_string(),
            base_oid: "a".repeat(40),
            max_concurrency: 100,
            nodes,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        let order = dag
            .validate()
            .expect("100-branch campaign DAG must pass validation");
        assert_eq!(order.len(), 100);

        for base in ["HEAD", "main", "abc123"] {
            let mut edited = dag.clone();
            edited.base_oid = base.to_string();
            assert!(edited.validate().is_err(), "{base}");
        }

        let mut over_cap = dag.clone();
        over_cap.max_concurrency = MAX_CAMPAIGN_CONCURRENCY + 1;
        assert_eq!(
            over_cap.validate().unwrap_err(),
            CampaignDagError::InvalidConcurrency(MAX_CAMPAIGN_CONCURRENCY + 1)
        );
    }
}
