//! Pure structural diagnostic observation helpers for deterministic provenance
//! replay.
//!
//! No filesystem, process, or database I/O occurs here: every function operates
//! strictly over immutable byte slices or in-memory [`Observation`] records.

use crate::{Error, Observation, strict_json};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Observation fact keys emitted for DevMap structural diagnostics.
pub const FACT_SCHEMA_VERSION: &str = "devmap.diagnostics.schema_version";
pub const FACT_GENERATION_ID: &str = "devmap.diagnostics.generation_id";
pub const FACT_DEAD_SYMBOL_COUNT: &str = "devmap.diagnostics.dead_symbol_count";
pub const FACT_DEAD_CLUSTER_COUNT: &str = "devmap.diagnostics.dead_cluster_count";
pub const FACT_UNWIRED_FILE_COUNT: &str = "devmap.diagnostics.unwired_file_count";
pub const FACT_CLONE_GROUP_COUNT: &str = "devmap.diagnostics.clone_group_count";
pub const FACT_BLOAT_FINDING_COUNT: &str = "devmap.diagnostics.bloat_finding_count";
pub const FACT_INCOMPLETE: &str = "devmap.diagnostics.incomplete";
pub const FACT_DEGRADED_REASONS: &str = "devmap.diagnostics.degraded_reasons";

/// Compact, deterministic summary of a DevMap structural diagnostics envelope
/// suitable for recording in an [`Observation`]'s `facts` map and replaying
/// without any external I/O.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuralDiagnosticsSummary {
    pub schema_version: u32,
    pub generation_id: Option<u32>,
    pub dead_symbol_count: u64,
    pub dead_cluster_count: u64,
    pub unwired_file_count: u64,
    pub clone_group_count: u64,
    pub bloat_finding_count: u64,
    pub incomplete: bool,
    pub degraded_reasons: Vec<String>,
}

/// Serialize a [`StructuralDiagnosticsSummary`] into canonical
/// [`Observation::facts`] entries.
pub fn structural_diagnostics_facts(
    summary: &StructuralDiagnosticsSummary,
) -> BTreeMap<String, Value> {
    let mut facts = BTreeMap::new();
    facts.insert(
        FACT_SCHEMA_VERSION.into(),
        Value::from(summary.schema_version),
    );
    facts.insert(
        FACT_GENERATION_ID.into(),
        match summary.generation_id {
            Some(id) => Value::from(id),
            None => Value::Null,
        },
    );
    facts.insert(
        FACT_DEAD_SYMBOL_COUNT.into(),
        Value::from(summary.dead_symbol_count),
    );
    facts.insert(
        FACT_DEAD_CLUSTER_COUNT.into(),
        Value::from(summary.dead_cluster_count),
    );
    facts.insert(
        FACT_UNWIRED_FILE_COUNT.into(),
        Value::from(summary.unwired_file_count),
    );
    facts.insert(
        FACT_CLONE_GROUP_COUNT.into(),
        Value::from(summary.clone_group_count),
    );
    facts.insert(
        FACT_BLOAT_FINDING_COUNT.into(),
        Value::from(summary.bloat_finding_count),
    );
    facts.insert(FACT_INCOMPLETE.into(), Value::Bool(summary.incomplete));
    facts.insert(
        FACT_DEGRADED_REASONS.into(),
        json!(summary.degraded_reasons),
    );
    facts
}

/// Extract a recorded [`StructuralDiagnosticsSummary`] from an [`Observation`],
/// returning `None` if the observation carries no structural diagnostics facts.
pub fn extract_structural_diagnostics(
    observation: &Observation,
) -> Option<StructuralDiagnosticsSummary> {
    let schema_version = observation
        .facts
        .get(FACT_SCHEMA_VERSION)?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())?;
    let generation_id = observation
        .facts
        .get(FACT_GENERATION_ID)
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let dead_symbol_count = observation
        .facts
        .get(FACT_DEAD_SYMBOL_COUNT)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let dead_cluster_count = observation
        .facts
        .get(FACT_DEAD_CLUSTER_COUNT)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let unwired_file_count = observation
        .facts
        .get(FACT_UNWIRED_FILE_COUNT)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let clone_group_count = observation
        .facts
        .get(FACT_CLONE_GROUP_COUNT)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let bloat_finding_count = observation
        .facts
        .get(FACT_BLOAT_FINDING_COUNT)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let incomplete = observation
        .facts
        .get(FACT_INCOMPLETE)
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let degraded_reasons = observation
        .facts
        .get(FACT_DEGRADED_REASONS)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    Some(StructuralDiagnosticsSummary {
        schema_version,
        generation_id,
        dead_symbol_count,
        dead_cluster_count,
        unwired_file_count,
        clone_group_count,
        bloat_finding_count,
        incomplete,
        degraded_reasons,
    })
}

/// Parse a raw `devmap diagnostics --json` byte payload into a
/// [`StructuralDiagnosticsSummary`] without performing any I/O.
///
/// Fails closed: sets `incomplete = true` and records explicit degraded reasons
/// whenever `walk_incomplete`, `dead_clusters_incomplete`,
/// `dead_clusters_truncated`, `dead.truncated`, `unwired.incomplete_reason`,
/// `clones.groups.walk_incomplete`, `clones.groups.truncated`,
/// `graph_intel.hotspots_computed == false`, `graph_intel.incomplete_reason`,
/// or any `graph_intel.*_truncated` flag is set.
pub fn parse_structural_diagnostics_from_json(
    bytes: &[u8],
) -> Result<StructuralDiagnosticsSummary, Error> {
    if bytes.len() > crate::MAX_BUNDLE_BYTES {
        return Err(Error(format!(
            "diagnostics payload exceeds {} byte limit",
            crate::MAX_BUNDLE_BYTES
        )));
    }
    strict_json::validate(bytes).map_err(|e| Error(format!("invalid JSON: {e}")))?;
    let val: Value = serde_json::from_slice(bytes)
        .map_err(|e| Error(format!("invalid diagnostics JSON: {e}")))?;

    let schema_version = val
        .get("schema_version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| Error("diagnostics missing integer schema_version".into()))?;
    let generation_id = val
        .get("generation_id")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());

    let mut degraded_reasons = Vec::new();
    if let Some(res) = val.get("resolution")
        && res.get("Unavailable").is_some()
    {
        degraded_reasons.push("diagnostics_unavailable".into());
    }

    let dead = val.get("dead");
    let dead_symbol_count = dead
        .and_then(|d| d.get("items"))
        .and_then(Value::as_array)
        .map(|a| a.len() as u64)
        .unwrap_or(0);
    let dead_cluster_count = dead
        .and_then(|d| d.get("dead_clusters"))
        .and_then(Value::as_array)
        .map(|a| a.len() as u64)
        .unwrap_or(0);
    if dead
        .and_then(|d| d.get("walk_incomplete"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        degraded_reasons.push("diagnostics_dead_incomplete".into());
    }
    if dead
        .and_then(|d| d.get("dead_clusters_incomplete"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        degraded_reasons.push("diagnostics_dead_clusters_incomplete".into());
    }
    if dead
        .and_then(|d| d.get("dead_clusters_truncated"))
        .and_then(Value::as_u64)
        .is_some_and(|n| n > 0)
        || dead
            .and_then(|d| d.get("truncated"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        degraded_reasons.push("diagnostics_dead_truncated".into());
    }

    let unwired = val.get("unwired");
    let unwired_file_count = unwired
        .and_then(|u| u.get("paths"))
        .and_then(Value::as_array)
        .map(|a| a.len() as u64)
        .unwrap_or(0);
    if unwired
        .and_then(|u| u.get("incomplete_reason"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        degraded_reasons.push("diagnostics_unwired_incomplete".into());
    }

    let clone_groups = val.get("clones").and_then(|c| c.get("groups"));
    let clone_group_count = clone_groups
        .and_then(|g| g.get("items"))
        .and_then(Value::as_array)
        .map(|a| a.len() as u64)
        .unwrap_or(0);
    if clone_groups
        .and_then(|g| g.get("walk_incomplete"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
        || clone_groups
            .and_then(|g| g.get("truncated"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        degraded_reasons.push("diagnostics_clones_incomplete".into());
    }

    let gi = val.get("graph_intel");
    let god_nodes = gi
        .and_then(|g| g.get("god_nodes"))
        .and_then(Value::as_array)
        .map(|a| a.len() as u64)
        .unwrap_or(0);
    let circular_imports = gi
        .and_then(|g| g.get("circular_imports"))
        .and_then(Value::as_array)
        .map(|a| a.len() as u64)
        .unwrap_or(0);
    let hotspots = gi
        .and_then(|g| g.get("hotspots"))
        .and_then(Value::as_array)
        .map(|a| a.len() as u64)
        .unwrap_or(0);
    let bloat_finding_count = god_nodes + circular_imports + hotspots;

    let hotspots_computed = gi
        .and_then(|g| g.get("hotspots_computed"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let gi_incomplete = gi
        .and_then(|g| g.get("incomplete_reason"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
        || !hotspots_computed
        || gi
            .and_then(|g| g.get("god_nodes_truncated"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || gi
            .and_then(|g| g.get("circular_imports_truncated"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || gi
            .and_then(|g| g.get("hotspots_truncated"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || gi
            .and_then(|g| g.get("hotspots_churn_truncated"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if gi_incomplete {
        degraded_reasons.push("diagnostics_graph_intel_incomplete".into());
    }

    degraded_reasons.sort();
    degraded_reasons.dedup();
    let incomplete = !degraded_reasons.is_empty();

    Ok(StructuralDiagnosticsSummary {
        schema_version,
        generation_id,
        dead_symbol_count,
        dead_cluster_count,
        unwired_file_count,
        clone_group_count,
        bloat_finding_count,
        incomplete,
        degraded_reasons,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Action, Bundle, Contract, Criterion, Disposition, ExpectedRun, Predicate, SCHEMA_VERSION,
        Verdict, sha256, verify,
    };

    #[test]
    fn parses_clean_and_incomplete_diagnostics_envelopes_without_io() {
        let clean = br#"{
            "schema_version": 1,
            "generation_id": 7,
            "resolution": "Available",
            "dead": {
                "items": [{"file_path": "a.rs", "symbol_name": "unused"}],
                "dead_clusters": [],
                "dead_clusters_truncated": 0,
                "truncated": false
            },
            "unwired": {"paths": ["b.rs"], "total": 1},
            "clones": {"groups": {"items": [], "truncated": false}, "signed_symbols": 4, "unsigned_symbols": 0},
            "graph_intel": {
                "god_nodes": [],
                "god_nodes_truncated": false,
                "circular_imports": [],
                "circular_imports_truncated": false,
                "hotspots": [],
                "hotspots_truncated": false,
                "hotspots_computed": true,
                "hotspots_churn_truncated": false
            }
        }"#;
        let summary = parse_structural_diagnostics_from_json(clean).expect("clean parse");
        assert_eq!(summary.schema_version, 1);
        assert_eq!(summary.generation_id, Some(7));
        assert_eq!(summary.dead_symbol_count, 1);
        assert_eq!(summary.unwired_file_count, 1);
        assert!(!summary.incomplete);
        assert!(summary.degraded_reasons.is_empty());

        let incomplete = br#"{
            "schema_version": 1,
            "generation_id": 7,
            "resolution": "Available",
            "dead": {
                "items": [],
                "dead_clusters_incomplete": "graph exceeded node cap",
                "truncated": false
            },
            "unwired": {"paths": [], "total": 0},
            "clones": {"groups": {"items": [], "truncated": false}},
            "graph_intel": {
                "god_nodes": [],
                "circular_imports": [],
                "hotspots": [],
                "hotspots_computed": false
            }
        }"#;
        let summary2 =
            parse_structural_diagnostics_from_json(incomplete).expect("incomplete parse");
        assert!(summary2.incomplete);
        assert!(
            summary2
                .degraded_reasons
                .contains(&"diagnostics_dead_clusters_incomplete".to_string())
        );
        assert!(
            summary2
                .degraded_reasons
                .contains(&"diagnostics_graph_intel_incomplete".to_string())
        );
    }

    #[test]
    fn replay_verifies_structural_diagnostics_and_fails_closed_when_incomplete() {
        let contract = Contract {
            schema_version: SCHEMA_VERSION,
            id: "structural_gate".into(),
            criteria: vec![Criterion {
                id: "no_unwired".into(),
                fact: FACT_UNWIRED_FILE_COUNT.into(),
                required: true,
                predicate: Predicate::Equals { value: json!(0) },
                subsystem_ids: vec![],
            }],
            subsystem_ids: vec![],
        };
        let contract_bytes = serde_json::to_vec(&contract).unwrap();
        let contract_sha = sha256(&contract_bytes);
        let cap_sha = "a".repeat(64);
        let expected = ExpectedRun {
            run_id: "run-1".into(),
            session_id: "sess-1".into(),
            epoch: 1,
            contract_sha256: contract_sha.clone(),
            capability_sha256: cap_sha.clone(),
        };

        let clean_summary = StructuralDiagnosticsSummary {
            schema_version: 1,
            generation_id: Some(3),
            dead_symbol_count: 0,
            dead_cluster_count: 0,
            unwired_file_count: 0,
            clone_group_count: 0,
            bloat_finding_count: 0,
            incomplete: false,
            degraded_reasons: vec![],
        };
        let make_bundle = |summary: &StructuralDiagnosticsSummary| {
            serde_json::to_vec(&Bundle {
                schema_version: SCHEMA_VERSION,
                run_id: "run-1".into(),
                session_id: "sess-1".into(),
                epoch: 1,
                epoch_transitions: vec![],
                contract_sha256: contract_sha.clone(),
                capability_sha256: cap_sha.clone(),
                policy_sha256: None,
                outcome: None,
                journal_complete: true,
                degraded: vec![],
                actions: vec![Action {
                    id: "diag".into(),
                    sequence: 1,
                    disposition: Disposition::Succeeded,
                }],
                observations: vec![Observation {
                    sequence: 2,
                    run_id: "run-1".into(),
                    session_id: "sess-1".into(),
                    epoch: 1,
                    after_action_id: "diag".into(),
                    facts: structural_diagnostics_facts(summary),
                    artifact_ids: vec![],
                }],
                artifacts: vec![],
                interventions: vec![],
                human_actions: vec![],
                recoveries: vec![],
                locator_hits: vec![],
                subsystem_ids: vec![],
            })
            .unwrap()
        };

        let rep_clean = verify(
            &contract_bytes,
            &make_bundle(&clean_summary),
            &expected,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(rep_clean.verdict, Verdict::Passed);

        let mut incomplete_summary = clean_summary.clone();
        incomplete_summary.incomplete = true;
        incomplete_summary.degraded_reasons = vec!["diagnostics_dead_clusters_incomplete".into()];
        let rep_incomplete = verify(
            &contract_bytes,
            &make_bundle(&incomplete_summary),
            &expected,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(rep_incomplete.verdict, Verdict::Incomplete);
        assert!(
            rep_incomplete
                .issues
                .iter()
                .any(|i| i.code == "structural_diagnostics_incomplete")
        );
    }
}
