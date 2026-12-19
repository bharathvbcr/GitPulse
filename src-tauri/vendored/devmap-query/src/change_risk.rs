//! Per-repository shallow tree-ensemble change-risk scorer (`DEVMAP_EXP_CHANGE_RISK`).
//!
//! Pure-Rust deterministic evaluator over a compact, versioned JSON sidecar
//! (`change-risk-model.v1.json`) containing shallow gradient-boosted decision
//! trees (depth <= 3, capped tree count <= 64).
//!
//! Gated behind `DEVMAP_EXP_CHANGE_RISK=1` (off by default). When the flag is
//! unset, no sidecar is read and callers preserve their default behavior. When
//! the flag is enabled but the sidecar is missing, invalid, or below the
//! cold-start threshold (`labeled_fix_commits < min_labeled_fixes`), callers
//! receive an explicit degraded experimental status and fall back safely to the
//! existing heuristic scorer.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use devmap_store::Store;
use serde::{Deserialize, Serialize};

use crate::context_pack::parse_exp_flag;

/// Environment variable gating the experimental per-repo change-risk scorer.
pub const EXP_CHANGE_RISK_ENV: &str = "DEVMAP_EXP_CHANGE_RISK";

/// Current schema version for `change-risk-model.v1.json`.
pub const CHANGE_RISK_SCHEMA_VERSION: u32 = 1;

/// Default sidecar filename stored beside the DevMap SQLite index.
pub const CHANGE_RISK_SIDECAR_FILENAME: &str = "change-risk-model.v1.json";

/// Hard ceiling on decision-tree depth (root is depth 0).
pub const MAX_TREE_DEPTH: usize = 3;

/// Hard ceiling on trees in a single ensemble.
pub const MAX_TREE_COUNT: usize = 64;

/// Hard ceiling on nodes per tree (a complete binary tree of depth 3 has 15 nodes).
pub const MAX_NODES_PER_TREE: usize = (1usize << (MAX_TREE_DEPTH + 1)) - 1;

/// Hard ceiling on sidecar file size in bytes (512 KiB).
pub const MAX_SIDECAR_BYTES: u64 = 512 * 1024;

/// Default minimum labeled historical fix/revert commits required to exit cold-start.
pub const DEFAULT_MIN_LABELED_FIXES: u32 = 30;

/// Canonical feature names supported by `change-risk-model.v1.json`.
pub const CANONICAL_FEATURE_NAMES: &[&str] = &[
    "blast_radius",
    "call_fan_in",
    "touched_symbols",
    "hot_file_overlap",
    "total_body_nodes",
    "file_churn",
    "prior_fix_density",
    "prior_revert_density",
    "diff_dispersion",
    "diff_loc",
];

/// Returns `true` when `DEVMAP_EXP_CHANGE_RISK` is set to a truthy value
/// (`1`, `true`, `yes`, `on`, case-insensitive).
pub fn is_change_risk_enabled() -> bool {
    std::env::var(EXP_CHANGE_RISK_ENV)
        .ok()
        .is_some_and(|raw| parse_exp_flag(&raw))
}

/// Canonical per-commit / per-target feature vector for change-risk scoring.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ChangeRiskFeatures {
    #[serde(default)]
    pub blast_radius: f64,
    #[serde(default)]
    pub call_fan_in: f64,
    #[serde(default)]
    pub touched_symbols: f64,
    #[serde(default)]
    pub hot_file_overlap: f64,
    #[serde(default)]
    pub total_body_nodes: f64,
    #[serde(default)]
    pub file_churn: f64,
    #[serde(default)]
    pub prior_fix_density: f64,
    #[serde(default)]
    pub prior_revert_density: f64,
    #[serde(default)]
    pub diff_dispersion: f64,
    #[serde(default)]
    pub diff_loc: f64,
}

impl ChangeRiskFeatures {
    /// Look up a feature value by canonical name. Non-finite values are clamped to `0.0`
    /// so tree evaluation remains strictly deterministic.
    pub fn value_by_name(&self, name: &str) -> Option<f64> {
        let raw = match name {
            "blast_radius" => self.blast_radius,
            "call_fan_in" => self.call_fan_in,
            "touched_symbols" => self.touched_symbols,
            "hot_file_overlap" => self.hot_file_overlap,
            "total_body_nodes" => self.total_body_nodes,
            "file_churn" => self.file_churn,
            "prior_fix_density" => self.prior_fix_density,
            "prior_revert_density" => self.prior_revert_density,
            "diff_dispersion" => self.diff_dispersion,
            "diff_loc" => self.diff_loc,
            _ => return None,
        };
        Some(if raw.is_finite() { raw } else { 0.0 })
    }
}

/// One node in a flat-array shallow decision tree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TreeNode {
    /// Internal threshold split: routes to `left` when `feature <= threshold`,
    /// otherwise `right`.
    Split {
        feature_index: usize,
        threshold: f64,
        left: usize,
        right: usize,
    },
    /// Terminal leaf carrying an additive log-odds contribution.
    Leaf { value: f64 },
}

/// One shallow decision tree in flat-array representation (root at index 0).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DecisionTree {
    pub nodes: Vec<TreeNode>,
}

/// Versioned compact JSON sidecar representing a per-repository GBDT ensemble.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChangeRiskModel {
    pub schema_version: u32,
    pub model_id: String,
    pub repo_id: String,
    #[serde(default)]
    pub trained_at_commit: Option<String>,
    pub feature_names: Vec<String>,
    pub labeled_fix_commits: u32,
    pub total_training_commits: u32,
    #[serde(default = "default_min_labeled_fixes")]
    pub min_labeled_fixes: u32,
    pub base_score: f64,
    pub learning_rate: f64,
    pub trees: Vec<DecisionTree>,
}

fn default_min_labeled_fixes() -> u32 {
    DEFAULT_MIN_LABELED_FIXES
}

/// Validation or evaluation failure for a [`ChangeRiskModel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeRiskError {
    UnsupportedSchemaVersion(u32),
    TooManyTrees {
        count: usize,
        max: usize,
    },
    EmptyFeatureNames,
    UnknownFeatureName(String),
    NonFiniteParameter(&'static str),
    InvalidTree {
        tree_index: usize,
        reason: String,
    },
    ColdStart {
        labeled_fix_commits: u32,
        min_required: u32,
    },
}

impl std::fmt::Display for ChangeRiskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedSchemaVersion(v) => {
                write!(f, "unsupported change-risk schema_version {v} (expected {CHANGE_RISK_SCHEMA_VERSION})")
            }
            Self::TooManyTrees { count, max } => {
                write!(f, "ensemble has {count} trees, exceeding cap of {max}")
            }
            Self::EmptyFeatureNames => write!(f, "model feature_names must not be empty"),
            Self::UnknownFeatureName(name) => write!(f, "unknown feature name {name:?}"),
            Self::NonFiniteParameter(param) => write!(f, "non-finite model parameter: {param}"),
            Self::InvalidTree { tree_index, reason } => {
                write!(f, "invalid tree at index {tree_index}: {reason}")
            }
            Self::ColdStart {
                labeled_fix_commits,
                min_required,
            } => write!(
                f,
                "cold-start guard triggered: {labeled_fix_commits} labeled fix commits < threshold {min_required}"
            ),
        }
    }
}

impl std::error::Error for ChangeRiskError {}

/// Feature attribution entry for a scored change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeatureContribution {
    pub feature: String,
    pub contribution: f64,
}

/// Output of evaluating a [`ChangeRiskModel`] on a [`ChangeRiskFeatures`] vector.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChangeRiskEvaluation {
    /// Raw additive log-odds margin (`base_score + learning_rate * sum(leaves)`).
    pub raw_margin: f64,
    /// Calibrated defect probability in `(0, 1)`.
    pub probability: f64,
    /// Probability expressed in basis points `0..=10_000`.
    pub risk_bps: u32,
    /// Integer merge-queue risk score `0..=100`.
    pub risk_score: u64,
    /// `"low"`, `"medium"`, or `"high"`.
    pub risk_tier: String,
    /// Top contributing split features along the traversed tree paths.
    pub top_features: Vec<FeatureContribution>,
}

/// Outcome of loading a repository's change-risk sidecar from disk.
#[derive(Debug, Clone, PartialEq)]
pub enum SidecarLoadOutcome {
    Loaded(ChangeRiskModel),
    Missing,
    ColdStart {
        labeled_fix_commits: u32,
        min_required: u32,
    },
    Invalid(String),
}

impl ChangeRiskModel {
    /// Effective minimum labeled fixes threshold (never below `1`; defaults to
    /// [`DEFAULT_MIN_LABELED_FIXES`] if zero).
    pub fn effective_min_labeled_fixes(&self) -> u32 {
        if self.min_labeled_fixes == 0 {
            DEFAULT_MIN_LABELED_FIXES
        } else {
            self.min_labeled_fixes
        }
    }

    /// Returns `true` when the repository lacks enough labeled historical fix
    /// commits (or has zero fitted trees) to score safely without overfitting.
    pub fn is_cold_start(&self) -> bool {
        self.labeled_fix_commits < self.effective_min_labeled_fixes() || self.trees.is_empty()
    }

    /// Validates schema version, bounds, feature names, finite parameters, and
    /// tree depth / acyclicity. Does not reject cold-start models with empty trees
    /// (call [`Self::is_cold_start`] or [`Self::score`] for cold-start handling).
    pub fn validate(&self) -> Result<(), ChangeRiskError> {
        if self.schema_version != CHANGE_RISK_SCHEMA_VERSION {
            return Err(ChangeRiskError::UnsupportedSchemaVersion(
                self.schema_version,
            ));
        }
        if self.trees.len() > MAX_TREE_COUNT {
            return Err(ChangeRiskError::TooManyTrees {
                count: self.trees.len(),
                max: MAX_TREE_COUNT,
            });
        }
        if self.feature_names.is_empty() {
            return Err(ChangeRiskError::EmptyFeatureNames);
        }
        for name in &self.feature_names {
            if !CANONICAL_FEATURE_NAMES.contains(&name.as_str()) {
                return Err(ChangeRiskError::UnknownFeatureName(name.clone()));
            }
        }
        if !self.base_score.is_finite() {
            return Err(ChangeRiskError::NonFiniteParameter("base_score"));
        }
        if !self.learning_rate.is_finite() || self.learning_rate < 0.0 {
            return Err(ChangeRiskError::NonFiniteParameter("learning_rate"));
        }

        for (tree_index, tree) in self.trees.iter().enumerate() {
            validate_tree(tree_index, tree, self.feature_names.len())?;
        }
        Ok(())
    }

    /// Parses and validates a JSON sidecar payload.
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let model: Self =
            serde_json::from_str(raw).map_err(|e| format!("failed to parse sidecar JSON: {e}"))?;
        model.validate().map_err(|e| e.to_string())?;
        Ok(model)
    }

    /// Evaluates the tree ensemble deterministically on `features`.
    pub fn score(
        &self,
        features: &ChangeRiskFeatures,
    ) -> Result<ChangeRiskEvaluation, ChangeRiskError> {
        self.validate()?;
        if self.is_cold_start() {
            return Err(ChangeRiskError::ColdStart {
                labeled_fix_commits: self.labeled_fix_commits,
                min_required: self.effective_min_labeled_fixes(),
            });
        }

        let feature_values: Vec<f64> = self
            .feature_names
            .iter()
            .map(|name| features.value_by_name(name).unwrap_or(0.0))
            .collect();

        let mut margin = self.base_score;
        let mut contrib_by_feature: BTreeMap<usize, f64> = BTreeMap::new();
        let mut path_features: Vec<usize> = Vec::with_capacity(MAX_TREE_DEPTH);

        for tree in &self.trees {
            path_features.clear();
            let mut node_idx = 0usize;
            for _ in 0..=MAX_TREE_DEPTH {
                match &tree.nodes[node_idx] {
                    TreeNode::Leaf { value } => {
                        let step = self.learning_rate * value;
                        margin += step;
                        if !path_features.is_empty() {
                            let share = step / (path_features.len() as f64);
                            for &fi in &path_features {
                                *contrib_by_feature.entry(fi).or_insert(0.0) += share;
                            }
                        }
                        break;
                    }
                    TreeNode::Split {
                        feature_index,
                        threshold,
                        left,
                        right,
                    } => {
                        path_features.push(*feature_index);
                        let val = feature_values[*feature_index];
                        node_idx = if val <= *threshold { *left } else { *right };
                    }
                }
            }
        }

        let probability = sigmoid(margin);
        let risk_bps = (probability * 10_000.0).round().clamp(0.0, 10_000.0) as u32;
        let risk_score = (probability * 100.0).round().clamp(0.0, 100.0) as u64;
        let risk_tier = if probability >= 0.70 {
            "high"
        } else if probability >= 0.35 {
            "medium"
        } else {
            "low"
        };

        let mut top_features: Vec<FeatureContribution> = contrib_by_feature
            .into_iter()
            .map(|(fi, contribution)| FeatureContribution {
                feature: self.feature_names[fi].clone(),
                contribution: (contribution * 10_000.0).round() / 10_000.0,
            })
            .collect();
        top_features.sort_by(|a, b| {
            b.contribution
                .abs()
                .partial_cmp(&a.contribution.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.feature.cmp(&b.feature))
        });
        top_features.truncate(3);

        Ok(ChangeRiskEvaluation {
            raw_margin: margin,
            probability,
            risk_bps,
            risk_score,
            risk_tier: risk_tier.to_string(),
            top_features,
        })
    }
}

fn validate_tree(
    tree_index: usize,
    tree: &DecisionTree,
    feature_count: usize,
) -> Result<(), ChangeRiskError> {
    if tree.nodes.is_empty() {
        return Err(ChangeRiskError::InvalidTree {
            tree_index,
            reason: "tree has zero nodes".to_string(),
        });
    }
    if tree.nodes.len() > MAX_NODES_PER_TREE {
        return Err(ChangeRiskError::InvalidTree {
            tree_index,
            reason: format!(
                "tree has {} nodes, exceeding cap of {MAX_NODES_PER_TREE}",
                tree.nodes.len()
            ),
        });
    }

    // DFS from root (index 0) enforcing depth <= MAX_TREE_DEPTH and acyclicity.
    let mut stack: Vec<(usize, usize, Vec<usize>)> = vec![(0, 0, Vec::new())];
    while let Some((idx, depth, mut ancestors)) = stack.pop() {
        if idx >= tree.nodes.len() {
            return Err(ChangeRiskError::InvalidTree {
                tree_index,
                reason: format!("node index {idx} out of bounds (len {})", tree.nodes.len()),
            });
        }
        if ancestors.contains(&idx) {
            return Err(ChangeRiskError::InvalidTree {
                tree_index,
                reason: format!("cycle detected at node {idx}"),
            });
        }
        match &tree.nodes[idx] {
            TreeNode::Leaf { value } => {
                if !value.is_finite() {
                    return Err(ChangeRiskError::InvalidTree {
                        tree_index,
                        reason: format!("non-finite leaf value at node {idx}"),
                    });
                }
            }
            TreeNode::Split {
                feature_index,
                threshold,
                left,
                right,
            } => {
                if depth >= MAX_TREE_DEPTH {
                    return Err(ChangeRiskError::InvalidTree {
                        tree_index,
                        reason: format!("split at node {idx} exceeds max depth {MAX_TREE_DEPTH}"),
                    });
                }
                if *feature_index >= feature_count {
                    return Err(ChangeRiskError::InvalidTree {
                        tree_index,
                        reason: format!(
                            "feature_index {feature_index} out of bounds (len {feature_count})"
                        ),
                    });
                }
                if !threshold.is_finite() {
                    return Err(ChangeRiskError::InvalidTree {
                        tree_index,
                        reason: format!("non-finite threshold at node {idx}"),
                    });
                }
                ancestors.push(idx);
                stack.push((*left, depth + 1, ancestors.clone()));
                stack.push((*right, depth + 1, ancestors));
            }
        }
    }
    Ok(())
}

fn sigmoid(x: f64) -> f64 {
    let clamped = x.clamp(-50.0, 50.0);
    1.0 / (1.0 + (-clamped).exp())
}

/// Candidate sidecar paths in priority order: beside the SQLite store first,
/// then `<repo_root>/.devmap/change-risk-model.v1.json`.
pub fn candidate_sidecar_paths(store: &Store, repo_root: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(db_path) = store.db_path() {
        if let Some(parent) = db_path.parent() {
            paths.push(parent.join(CHANGE_RISK_SIDECAR_FILENAME));
        }
    }
    let repo_sidecar = repo_root.join(".devmap").join(CHANGE_RISK_SIDECAR_FILENAME);
    if !paths.contains(&repo_sidecar) {
        paths.push(repo_sidecar);
    }
    paths
}

/// Loads and validates a repository's change-risk sidecar if present.
pub fn load_change_risk_sidecar(store: &Store, repo_root: &Path) -> SidecarLoadOutcome {
    for path in candidate_sidecar_paths(store, repo_root) {
        if !path.is_file() {
            continue;
        }
        return load_change_risk_sidecar_from_path(&path);
    }
    SidecarLoadOutcome::Missing
}

/// Loads and validates a change-risk sidecar from an explicit path.
pub fn load_change_risk_sidecar_from_path(path: &Path) -> SidecarLoadOutcome {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return SidecarLoadOutcome::Missing,
    };
    if meta.len() > MAX_SIDECAR_BYTES {
        return SidecarLoadOutcome::Invalid(format!(
            "sidecar {} is {} bytes, exceeding cap of {MAX_SIDECAR_BYTES}",
            path.display(),
            meta.len()
        ));
    }
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => {
            return SidecarLoadOutcome::Invalid(format!(
                "failed to read sidecar {}: {err}",
                path.display()
            ));
        }
    };
    match ChangeRiskModel::from_json_str(&raw) {
        Ok(model) => {
            if model.is_cold_start() {
                SidecarLoadOutcome::ColdStart {
                    labeled_fix_commits: model.labeled_fix_commits,
                    min_required: model.effective_min_labeled_fixes(),
                }
            } else {
                SidecarLoadOutcome::Loaded(model)
            }
        }
        Err(reason) => SidecarLoadOutcome::Invalid(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn sample_model() -> ChangeRiskModel {
        ChangeRiskModel {
            schema_version: CHANGE_RISK_SCHEMA_VERSION,
            model_id: "test-v1".to_string(),
            repo_id: "example/repo".to_string(),
            trained_at_commit: Some("0123456789abcdef".to_string()),
            feature_names: vec![
                "blast_radius".to_string(),
                "file_churn".to_string(),
                "diff_loc".to_string(),
            ],
            labeled_fix_commits: 45,
            total_training_commits: 400,
            min_labeled_fixes: DEFAULT_MIN_LABELED_FIXES,
            base_score: -0.5,
            learning_rate: 0.35,
            trees: vec![
                DecisionTree {
                    nodes: vec![
                        TreeNode::Split {
                            feature_index: 0,
                            threshold: 5.0,
                            left: 1,
                            right: 2,
                        },
                        TreeNode::Leaf { value: -1.0 },
                        TreeNode::Split {
                            feature_index: 1,
                            threshold: 10.0,
                            left: 3,
                            right: 4,
                        },
                        TreeNode::Leaf { value: 0.5 },
                        TreeNode::Leaf { value: 3.0 },
                    ],
                },
                DecisionTree {
                    nodes: vec![
                        TreeNode::Split {
                            feature_index: 2,
                            threshold: 100.0,
                            left: 1,
                            right: 2,
                        },
                        TreeNode::Leaf { value: -0.4 },
                        TreeNode::Leaf { value: 2.0 },
                    ],
                },
            ],
        }
    }

    #[test]
    fn deterministic_tree_ensemble_scoring_and_top_features() {
        let model = sample_model();
        let low_feat = ChangeRiskFeatures {
            blast_radius: 2.0,
            file_churn: 3.0,
            diff_loc: 20.0,
            ..Default::default()
        };
        let high_feat = ChangeRiskFeatures {
            blast_radius: 12.0,
            file_churn: 25.0,
            diff_loc: 250.0,
            ..Default::default()
        };

        let eval_low_1 = model.score(&low_feat).expect("score low");
        let eval_low_2 = model.score(&low_feat).expect("score low repeat");
        assert_eq!(
            eval_low_1, eval_low_2,
            "scoring must be strictly deterministic"
        );

        let eval_high = model.score(&high_feat).expect("score high");
        assert!(eval_high.probability > eval_low_1.probability);
        assert!(eval_high.risk_score > eval_low_1.risk_score);
        assert_eq!(eval_low_1.risk_tier, "low");
        assert_eq!(eval_high.risk_tier, "high");
        assert!(!eval_high.top_features.is_empty());
        assert_eq!(eval_high.top_features[0].feature, "diff_loc");

        // Round-trip through compact JSON sidecar format.
        let json = serde_json::to_string(&model).expect("serialize model");
        let parsed = ChangeRiskModel::from_json_str(&json).expect("parse model");
        assert_eq!(parsed.score(&high_feat).expect("score parsed"), eval_high);
    }

    #[test]
    fn cold_start_guard_blocks_sparse_repositories() {
        let mut model = sample_model();
        model.labeled_fix_commits = 12;
        assert!(model.is_cold_start());
        let err = model
            .score(&ChangeRiskFeatures::default())
            .expect_err("cold-start model must refuse scoring");
        assert_eq!(
            err,
            ChangeRiskError::ColdStart {
                labeled_fix_commits: 12,
                min_required: DEFAULT_MIN_LABELED_FIXES,
            }
        );
    }

    #[test]
    fn validation_rejects_deep_trees_excess_trees_and_cycles() {
        // Depth 4 tree exceeds MAX_TREE_DEPTH = 3.
        let mut deep = sample_model();
        deep.trees = vec![DecisionTree {
            nodes: vec![
                TreeNode::Split {
                    feature_index: 0,
                    threshold: 1.0,
                    left: 1,
                    right: 5,
                },
                TreeNode::Split {
                    feature_index: 0,
                    threshold: 2.0,
                    left: 2,
                    right: 5,
                },
                TreeNode::Split {
                    feature_index: 0,
                    threshold: 3.0,
                    left: 3,
                    right: 5,
                },
                TreeNode::Split {
                    feature_index: 0,
                    threshold: 4.0,
                    left: 4,
                    right: 5,
                },
                TreeNode::Leaf { value: 1.0 },
                TreeNode::Leaf { value: 0.0 },
            ],
        }];
        assert!(matches!(
            deep.validate(),
            Err(ChangeRiskError::InvalidTree { .. })
        ));

        // Cycle detection.
        let mut cyclic = sample_model();
        cyclic.trees = vec![DecisionTree {
            nodes: vec![
                TreeNode::Split {
                    feature_index: 0,
                    threshold: 1.0,
                    left: 1,
                    right: 0,
                },
                TreeNode::Leaf { value: 0.0 },
            ],
        }];
        assert!(matches!(
            cyclic.validate(),
            Err(ChangeRiskError::InvalidTree { .. })
        ));

        // Tree count cap.
        let mut too_many = sample_model();
        too_many.trees = vec![
            DecisionTree {
                nodes: vec![TreeNode::Leaf { value: 0.1 }],
            };
            MAX_TREE_COUNT + 1
        ];
        assert!(matches!(
            too_many.validate(),
            Err(ChangeRiskError::TooManyTrees { .. })
        ));
    }

    #[test]
    fn sidecar_loader_handles_missing_cold_start_and_valid_files() {
        let dir =
            std::env::temp_dir().join(format!("devmap-change-risk-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let missing = dir.join("missing.json");
        assert_eq!(
            load_change_risk_sidecar_from_path(&missing),
            SidecarLoadOutcome::Missing
        );

        let cold_path = dir.join("cold.json");
        let mut cold = sample_model();
        cold.labeled_fix_commits = 5;
        fs::write(&cold_path, serde_json::to_string(&cold).unwrap()).unwrap();
        assert_eq!(
            load_change_risk_sidecar_from_path(&cold_path),
            SidecarLoadOutcome::ColdStart {
                labeled_fix_commits: 5,
                min_required: DEFAULT_MIN_LABELED_FIXES,
            }
        );

        let valid_path = dir.join("valid.json");
        let valid = sample_model();
        fs::write(&valid_path, serde_json::to_string(&valid).unwrap()).unwrap();
        assert_eq!(
            load_change_risk_sidecar_from_path(&valid_path),
            SidecarLoadOutcome::Loaded(valid)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn release_inference_latency_under_budget() {
        // Build a worst-case bounded ensemble: 64 depth-3 trees (15 nodes each).
        let depth3_tree = DecisionTree {
            nodes: vec![
                TreeNode::Split {
                    feature_index: 0,
                    threshold: 5.0,
                    left: 1,
                    right: 2,
                },
                TreeNode::Split {
                    feature_index: 1,
                    threshold: 3.0,
                    left: 3,
                    right: 4,
                },
                TreeNode::Split {
                    feature_index: 2,
                    threshold: 4.0,
                    left: 5,
                    right: 6,
                },
                TreeNode::Split {
                    feature_index: 3,
                    threshold: 2.0,
                    left: 7,
                    right: 8,
                },
                TreeNode::Split {
                    feature_index: 4,
                    threshold: 500.0,
                    left: 9,
                    right: 10,
                },
                TreeNode::Split {
                    feature_index: 5,
                    threshold: 10.0,
                    left: 11,
                    right: 12,
                },
                TreeNode::Split {
                    feature_index: 6,
                    threshold: 0.2,
                    left: 13,
                    right: 14,
                },
                TreeNode::Leaf { value: -0.3 },
                TreeNode::Leaf { value: 0.1 },
                TreeNode::Leaf { value: -0.1 },
                TreeNode::Leaf { value: 0.4 },
                TreeNode::Leaf { value: 0.2 },
                TreeNode::Leaf { value: 0.7 },
                TreeNode::Leaf { value: 0.3 },
                TreeNode::Leaf { value: 0.9 },
            ],
        };
        let model = ChangeRiskModel {
            schema_version: CHANGE_RISK_SCHEMA_VERSION,
            model_id: "bench-max-64x3".to_string(),
            repo_id: "bench/max".to_string(),
            trained_at_commit: None,
            feature_names: CANONICAL_FEATURE_NAMES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            labeled_fix_commits: 100,
            total_training_commits: 2_000,
            min_labeled_fixes: DEFAULT_MIN_LABELED_FIXES,
            base_score: -1.2,
            learning_rate: 0.1,
            trees: vec![depth3_tree; MAX_TREE_COUNT],
        };
        let features = ChangeRiskFeatures {
            blast_radius: 14.0,
            call_fan_in: 9.0,
            touched_symbols: 7.0,
            hot_file_overlap: 2.0,
            total_body_nodes: 1200.0,
            file_churn: 18.0,
            prior_fix_density: 0.25,
            prior_revert_density: 0.05,
            diff_dispersion: 4.0,
            diff_loc: 180.0,
        };

        let mut durations_ns: Vec<u128> = Vec::with_capacity(1_000);
        for _ in 0..1_000 {
            let t0 = Instant::now();
            let eval = model.score(&features).expect("score");
            std::hint::black_box(eval.risk_score);
            durations_ns.push(t0.elapsed().as_nanos());
        }
        durations_ns.sort_unstable();
        let p50_us = durations_ns[500] as f64 / 1_000.0;
        let p95_us = durations_ns[950] as f64 / 1_000.0;
        let p99_us = durations_ns[990] as f64 / 1_000.0;
        eprintln!(
            "change_risk_latency (64 trees x depth 3, n=1000): p50={p50_us:.2}us p95={p95_us:.2}us p99={p99_us:.2}us"
        );
        // Budget is 250 ms = 250,000 us.
        assert!(
            p95_us < 250_000.0,
            "p95 latency {p95_us}us exceeded 250ms budget"
        );
    }
}
