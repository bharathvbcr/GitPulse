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
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

/// Maximum concurrency cap accepted for a Campaign DAG.
pub const MAX_CAMPAIGN_CONCURRENCY: usize = 64;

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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Optional per-node wall-clock timeout override in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Cumulative USD cost recorded for this node.
    #[serde(default)]
    pub cost_usd: f64,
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
            timeout_ms: None,
            cost_usd: 0.0,
        }
    }
}

/// Declarative multi-step Campaign DAG specification + live state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CampaignDag {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub repo_path: String,
    pub base_oid: String,
    pub max_concurrency: usize,
    /// Optional cumulative USD budget ceiling for the entire campaign.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    /// Cumulative USD spend accrued across all campaign nodes.
    #[serde(default)]
    pub spent_usd: f64,
    /// Optional default per-node wall-clock timeout in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_timeout_ms: Option<u64>,
    pub nodes: Vec<CampaignNode>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Typed failure modes for Campaign DAG validation and state transitions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    InvalidBudget(String),
    InvalidTimeout {
        node_id: Option<String>,
        timeout_ms: u64,
    },
    BudgetExceeded {
        spent_usd: f64,
        max_budget_usd: f64,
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
                write!(
                    f,
                    "invalid max_concurrency {max} (expected 1..={MAX_CAMPAIGN_CONCURRENCY})"
                )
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
            Self::InvalidBudget(msg) => write!(f, "invalid campaign budget: {msg}"),
            Self::InvalidTimeout {
                node_id,
                timeout_ms,
            } => match node_id {
                Some(id) => write!(f, "invalid timeout {timeout_ms}ms for node {id} (must be > 0)"),
                None => write!(f, "invalid campaign node_timeout_ms {timeout_ms} (must be > 0)"),
            },
            Self::BudgetExceeded {
                spent_usd,
                max_budget_usd,
            } => write!(
                f,
                "campaign budget exceeded (${spent_usd:.2} / ${max_budget_usd:.2}); new node launches are halted"
            ),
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
        if self.max_concurrency == 0 || self.max_concurrency > MAX_CAMPAIGN_CONCURRENCY {
            return Err(CampaignDagError::InvalidConcurrency(self.max_concurrency));
        }
        if let Some(cap) = self.max_budget_usd {
            if !cap.is_finite() || cap <= 0.0 {
                return Err(CampaignDagError::InvalidBudget(format!(
                    "max_budget_usd must be finite and > 0 (got {cap})"
                )));
            }
        }
        if !self.spent_usd.is_finite() || self.spent_usd < 0.0 {
            return Err(CampaignDagError::InvalidBudget(format!(
                "spent_usd must be finite and >= 0 (got {})",
                self.spent_usd
            )));
        }
        if let Some(0) = self.node_timeout_ms {
            return Err(CampaignDagError::InvalidTimeout {
                node_id: None,
                timeout_ms: 0,
            });
        }
        validate_revision_oid(&self.base_oid)?;

        let mut index_by_id: BTreeMap<&str, usize> = BTreeMap::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            if !validate_identifier(&node.id) {
                return Err(CampaignDagError::InvalidNodeId(node.id.clone()));
            }
            if let Some(0) = node.timeout_ms {
                return Err(CampaignDagError::InvalidTimeout {
                    node_id: Some(node.id.clone()),
                    timeout_ms: 0,
                });
            }
            if !node.cost_usd.is_finite() || node.cost_usd < 0.0 {
                return Err(CampaignDagError::InvalidBudget(format!(
                    "node {} cost_usd must be finite and >= 0 (got {})",
                    node.id, node.cost_usd
                )));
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

    /// Returns true when the campaign has reached or exceeded its configured USD budget cap.
    pub fn budget_exceeded(&self) -> bool {
        self.max_budget_usd
            .is_some_and(|cap| cap.is_finite() && self.spent_usd >= cap)
    }

    /// Returns the effective wall-clock timeout for `node` (node override or campaign default).
    pub fn effective_node_timeout_ms(&self, node: &CampaignNode) -> Option<u64> {
        node.timeout_ms.or(self.node_timeout_ms)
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CampaignDagSummary {
    pub id: String,
    pub repo_path: String,
    pub base_oid: String,
    pub target_oid: String,
    pub max_concurrency: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    #[serde(default)]
    pub spent_usd: f64,
    #[serde(default)]
    pub budget_halted: bool,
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

/// Runtime supervisor pairing a [`CampaignDag`] with [`CampaignController`] formal invariants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CampaignDagSupervisor {
    pub dag: CampaignDag,
    pub controller: CampaignController,
    pub integrator_lane: String,
    pub landed: bool,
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
        })
    }

    /// Returns node IDs eligible to launch now (fail-closed dependency gating,
    /// bounded by `max_concurrency` and halted when `max_budget_usd` is reached).
    pub fn ready_nodes(&self) -> Vec<String> {
        if self.dag.budget_exceeded() {
            return Vec::new();
        }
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
        ready
    }

    /// Transitions a ready `Pending` node to `Running`, acquiring any declared
    /// write leases on [`CampaignController`] atomically.
    pub fn start_node(
        &mut self,
        node_id: &str,
        now_ms: u64,
    ) -> Result<BulletinEntry, CampaignDagError> {
        if let Some(max_budget_usd) = self.dag.max_budget_usd {
            if self.dag.spent_usd >= max_budget_usd {
                return Err(CampaignDagError::BudgetExceeded {
                    spent_usd: self.dag.spent_usd,
                    max_budget_usd,
                });
            }
        }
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

        let entry = self.controller.post_bulletin(
            node_id,
            "node_started",
            &format!("task={} launcher={}", node_mut.task_id, node_mut.launcher),
        )?;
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

    /// Records incremental USD spend for `node_id` and returns `true` when the
    /// campaign budget ceiling has been reached or exceeded (halting new launches).
    pub fn record_node_cost(
        &mut self,
        node_id: &str,
        cost_usd: f64,
        now_ms: u64,
    ) -> Result<bool, CampaignDagError> {
        if !cost_usd.is_finite() || cost_usd < 0.0 {
            return Err(CampaignDagError::InvalidBudget(format!(
                "node {node_id} cost_usd must be finite and >= 0 (got {cost_usd})"
            )));
        }
        let idx = self
            .dag
            .nodes
            .iter()
            .position(|n| n.id == node_id)
            .ok_or_else(|| CampaignDagError::UnknownNode(node_id.to_string()))?;
        self.dag.nodes[idx].cost_usd += cost_usd;
        self.dag.spent_usd += cost_usd;
        self.dag.updated_at_ms = now_ms;
        if let Some(cap) = self.dag.max_budget_usd {
            if self.dag.spent_usd >= cap {
                let _ = self.controller.post_bulletin(
                    node_id,
                    "budget_halted",
                    &format!("spent=${:.2} max_budget=${:.2}", self.dag.spent_usd, cap),
                );
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Fails any `Running` node whose elapsed wall-clock time meets or exceeds
    /// its effective timeout (`node.timeout_ms` or `dag.node_timeout_ms`),
    /// releasing its write leases and cascading `Blocked` downstream.
    pub fn enforce_node_timeouts(&mut self, now_ms: u64) -> Result<Vec<String>, CampaignDagError> {
        let timed_out: Vec<(String, u64)> = self
            .dag
            .nodes
            .iter()
            .filter_map(|node| {
                if node.status != NodeStatus::Running {
                    return None;
                }
                let started = node.started_at_ms?;
                let timeout_ms = self.dag.effective_node_timeout_ms(node)?;
                if now_ms.saturating_sub(started) >= timeout_ms {
                    Some((node.id.clone(), timeout_ms))
                } else {
                    None
                }
            })
            .collect();

        let mut retired = Vec::with_capacity(timed_out.len());
        for (node_id, timeout_ms) in timed_out {
            self.complete_node(
                &node_id,
                false,
                None,
                Some(format!("node timed out after {timeout_ms}ms")),
                now_ms,
            )?;
            retired.push(node_id);
        }
        Ok(retired)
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

    /// Lands the campaign onto `new_target_oid` ONLY after the adversarial
    /// `Verifier` gate passes and commits staged proposals through the sole
    /// `Integrator` lane.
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

        let mut records = Vec::new();
        if !proposal_ids.is_empty() {
            // Advance target branch monotonically across staged proposals.
            for (i, pid) in proposal_ids.iter().enumerate() {
                let parent = self.controller.target_oid().to_string();
                let step_oid = if i + 1 == proposal_ids.len() {
                    new_target_oid.to_string()
                } else {
                    format!("{new_target_oid}-step-{}", i + 1)
                };
                // Ensure subsequent proposals stay rebased on the updated target_oid.
                if let Some(prop) = self.controller.proposals().get(pid).cloned() {
                    if prop.base_oid != parent {
                        // Re-stage under current target_oid to reflect linear integration.
                        let files_owned: Vec<String> = prop.touched_files.iter().cloned().collect();
                        let files_refs: Vec<&str> =
                            files_owned.iter().map(String::as_str).collect();
                        let rebased_pid = self.controller.stage_proposal(
                            &prop.worker_lane,
                            &parent,
                            &files_refs,
                        )?;
                        let rec = self.controller.commit_target_branch(
                            &self.integrator_lane,
                            rebased_pid,
                            &parent,
                            &step_oid,
                            true,
                        )?;
                        records.push(rec);
                        continue;
                    }
                }
                let rec = self.controller.commit_target_branch(
                    &self.integrator_lane,
                    *pid,
                    &parent,
                    &step_oid,
                    true,
                )?;
                records.push(rec);
            }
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
            max_budget_usd: self.dag.max_budget_usd,
            spent_usd: self.dag.spent_usd,
            budget_halted: self.dag.budget_exceeded(),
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
}

/// Resolves `<git-common-dir>/gitpulse/campaigns/<dag_id>.json` safely.
pub fn resolve_campaign_dag_path(
    repo_path: &str,
    dag_id: &str,
) -> Result<PathBuf, CampaignDagError> {
    if !validate_identifier(dag_id) {
        return Err(CampaignDagError::InvalidCampaignId(dag_id.to_string()));
    }
    let repo = validate_repo(repo_path)
        .map_err(|e: CommandError| CampaignDagError::Io(e.into_message()))?;
    let common = resolve_git_common_dir(&repo)
        .map_err(|e: CommandError| CampaignDagError::Io(e.into_message()))?;
    Ok(common
        .join("gitpulse")
        .join("campaigns")
        .join(format!("{dag_id}.json")))
}

/// Persists a [`CampaignDagSupervisor`] under `<git-common-dir>/gitpulse/campaigns/<dag_id>.json`.
pub fn save_supervisor(supervisor: &CampaignDagSupervisor) -> Result<PathBuf, CampaignDagError> {
    let path = resolve_campaign_dag_path(&supervisor.dag.repo_path, &supervisor.dag.id)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| CampaignDagError::Io(e.to_string()))?;
    }
    let json = serde_json::to_string_pretty(supervisor)
        .map_err(|e| CampaignDagError::Io(format!("serialize campaign supervisor: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json.as_bytes()).map_err(|e| CampaignDagError::Io(e.to_string()))?;
    std::fs::rename(&tmp, &path).map_err(|e| CampaignDagError::Io(e.to_string()))?;
    Ok(path)
}

/// Loads a [`CampaignDagSupervisor`] from `<git-common-dir>/gitpulse/campaigns/<dag_id>.json`.
pub fn load_supervisor(
    repo_path: &str,
    dag_id: &str,
) -> Result<Option<CampaignDagSupervisor>, CampaignDagError> {
    let path = resolve_campaign_dag_path(repo_path, dag_id)?;
    match std::fs::read_to_string(&path) {
        Ok(raw) => {
            let sup: CampaignDagSupervisor = serde_json::from_str(&raw)
                .map_err(|e| CampaignDagError::Io(format!("parse {}: {e}", path.display())))?;
            sup.dag.validate()?;
            sup.controller.bulletin().verify_integrity()?;
            Ok(Some(sup))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(CampaignDagError::Io(e.to_string())),
    }
}

/// Lists all persisted campaign DAG supervisors for a repository.
pub fn list_supervisor_records(
    repo_path: &str,
) -> Result<Vec<CampaignDagSupervisor>, CampaignDagError> {
    let repo = validate_repo(repo_path)
        .map_err(|e: CommandError| CampaignDagError::Io(e.into_message()))?;
    let common = resolve_git_common_dir(&repo)
        .map_err(|e: CommandError| CampaignDagError::Io(e.into_message()))?;
    let dir = common.join("gitpulse").join("campaigns");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&p) {
            if let Ok(sup) = serde_json::from_str::<CampaignDagSupervisor>(&raw) {
                out.push(sup);
            }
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
