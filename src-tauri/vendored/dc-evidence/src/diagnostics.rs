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

/// Current schema version for [`DevMapCompletenessEnvelope`].
///
/// v2 unifies `walk_incomplete` to the nullable string type `["string", "null"]`
/// shared across `protocols/devmap/stdio.v4.json` and all `devmap --json`
/// structs. v1 envelopes (`walk_incomplete: bool`) remain readable during
/// migration so historical provenance logs continue to replay.
pub const COMPLETENESS_ENVELOPE_SCHEMA_VERSION: u32 = 2;

/// Minimum supported schema version accepted when replaying historical
/// [`DevMapCompletenessEnvelope`] records.
pub const COMPLETENESS_ENVELOPE_MIN_SUPPORTED_SCHEMA_VERSION: u32 = 1;

/// Observation fact keys emitted for the shared DevMap completeness envelope.
pub const FACT_COMPLETENESS_SCHEMA_VERSION: &str = "devmap.completeness.schema_version";
pub const FACT_COMPLETENESS_COMPLETE: &str = "devmap.completeness.complete";
pub const FACT_COMPLETENESS_WALK_INCOMPLETE: &str = "devmap.completeness.walk_incomplete";
pub const FACT_COMPLETENESS_TRUNCATED: &str = "devmap.completeness.truncated";
pub const FACT_COMPLETENESS_STALE: &str = "devmap.completeness.stale";
pub const FACT_COMPLETENESS_DEGRADED_REASONS: &str = "devmap.completeness.degraded_reasons";
pub const FACT_COMPLETENESS_UNATTRIBUTED: &str = "devmap.completeness.unattributed";

/// One unattributed repository path entry in a [`DevMapCompletenessEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletenessUnattributed {
    pub path: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

fn deserialize_walk_incomplete<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    match val {
        Value::Null => Ok(None),
        Value::String(s) => {
            if s.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(s))
            }
        }
        // Historical v1 provenance logs serialized `walk_incomplete` as a boolean.
        Value::Bool(false) => Ok(None),
        Value::Bool(true) => Ok(Some("walk_incomplete".to_string())),
        other => Err(serde::de::Error::custom(format!(
            "walk_incomplete must be string or null (or legacy v1 bool), got {other}"
        ))),
    }
}

/// Shared, versioned, fail-closed DevMap completeness envelope recorded in an
/// [`Observation`]'s `facts` map and replayed deterministically with zero I/O.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevMapCompletenessEnvelope {
    pub schema_version: u32,
    pub complete: bool,
    #[serde(default, deserialize_with = "deserialize_walk_incomplete")]
    pub walk_incomplete: Option<String>,
    pub truncated: bool,
    pub stale: bool,
    pub degraded_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unattributed: Vec<CompletenessUnattributed>,
}

impl DevMapCompletenessEnvelope {
    /// Returns `true` whenever the envelope reports an unsupported schema
    /// version, incomplete or truncated graph walk, stale index, degraded
    /// reasons, or unattributed paths (fail-closed).
    pub fn is_incomplete_or_degraded(&self) -> bool {
        let supported_version = self.schema_version
            >= COMPLETENESS_ENVELOPE_MIN_SUPPORTED_SCHEMA_VERSION
            && self.schema_version <= COMPLETENESS_ENVELOPE_SCHEMA_VERSION;
        !supported_version
            || !self.complete
            || self.walk_incomplete.is_some()
            || self.truncated
            || self.stale
            || !self.degraded_reasons.is_empty()
            || !self.unattributed.is_empty()
    }
}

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

/// Serialize a [`DevMapCompletenessEnvelope`] into canonical
/// [`Observation::facts`] entries for deterministic replay.
pub fn completeness_envelope_facts(
    envelope: &DevMapCompletenessEnvelope,
) -> BTreeMap<String, Value> {
    let mut facts = BTreeMap::new();
    facts.insert(
        FACT_COMPLETENESS_SCHEMA_VERSION.into(),
        Value::from(envelope.schema_version),
    );
    facts.insert(
        FACT_COMPLETENESS_COMPLETE.into(),
        Value::Bool(envelope.complete),
    );
    facts.insert(
        FACT_COMPLETENESS_WALK_INCOMPLETE.into(),
        match &envelope.walk_incomplete {
            Some(reason) => Value::String(reason.clone()),
            None => Value::Null,
        },
    );
    facts.insert(
        FACT_COMPLETENESS_TRUNCATED.into(),
        Value::Bool(envelope.truncated),
    );
    facts.insert(FACT_COMPLETENESS_STALE.into(), Value::Bool(envelope.stale));
    facts.insert(
        FACT_COMPLETENESS_DEGRADED_REASONS.into(),
        json!(envelope.degraded_reasons),
    );
    facts.insert(
        FACT_COMPLETENESS_UNATTRIBUTED.into(),
        json!(envelope.unattributed),
    );
    facts
}

/// Extract a recorded [`DevMapCompletenessEnvelope`] from an [`Observation`],
/// returning `None` if the observation carries no `devmap.completeness.*` facts.
///
/// Fails closed if any completeness key is present while required fields are
/// missing, malformed, or carry an unsupported schema version.
pub fn extract_completeness_envelope(
    observation: &Observation,
) -> Option<DevMapCompletenessEnvelope> {
    const KEYS: [&str; 7] = [
        FACT_COMPLETENESS_SCHEMA_VERSION,
        FACT_COMPLETENESS_COMPLETE,
        FACT_COMPLETENESS_WALK_INCOMPLETE,
        FACT_COMPLETENESS_TRUNCATED,
        FACT_COMPLETENESS_STALE,
        FACT_COMPLETENESS_DEGRADED_REASONS,
        FACT_COMPLETENESS_UNATTRIBUTED,
    ];
    if !KEYS.iter().any(|k| observation.facts.contains_key(*k)) {
        return None;
    }

    let mut degraded_reasons = Vec::new();
    let schema_version = observation
        .facts
        .get(FACT_COMPLETENESS_SCHEMA_VERSION)
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);

    let complete = observation
        .facts
        .get(FACT_COMPLETENESS_COMPLETE)
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let walk_incomplete = match observation.facts.get(FACT_COMPLETENESS_WALK_INCOMPLETE) {
        Some(Value::Null) => None,
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                None
            } else {
                Some(s.clone())
            }
        }
        Some(Value::Bool(false)) if schema_version == 1 => None,
        Some(Value::Bool(true)) if schema_version == 1 => Some("walk_incomplete".to_string()),
        _ => Some("malformed_walk_incomplete".to_string()),
    };

    let truncated = observation
        .facts
        .get(FACT_COMPLETENESS_TRUNCATED)
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let stale = observation
        .facts
        .get(FACT_COMPLETENESS_STALE)
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if let Some(raw_reasons) = observation.facts.get(FACT_COMPLETENESS_DEGRADED_REASONS) {
        if let Some(arr) = raw_reasons.as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    if !s.trim().is_empty() {
                        degraded_reasons.push(s.to_string());
                    }
                } else {
                    degraded_reasons.push("malformed_degraded_reason".into());
                }
            }
        } else if !raw_reasons.is_null() {
            degraded_reasons.push("malformed_degraded_reasons".into());
        }
    }

    let mut unattributed = Vec::new();
    if let Some(raw_unattrib) = observation.facts.get(FACT_COMPLETENESS_UNATTRIBUTED) {
        if let Some(arr) = raw_unattrib.as_array() {
            for item in arr {
                match serde_json::from_value::<CompletenessUnattributed>(item.clone()) {
                    Ok(entry) => unattributed.push(entry),
                    Err(_) => degraded_reasons.push("malformed_unattributed_entry".into()),
                }
            }
        } else if !raw_unattrib.is_null() {
            degraded_reasons.push("malformed_unattributed".into());
        }
    }

    degraded_reasons.sort();
    degraded_reasons.dedup();

    Some(DevMapCompletenessEnvelope {
        schema_version,
        complete,
        walk_incomplete,
        truncated,
        stale,
        degraded_reasons,
        unattributed,
    })
}

/// Parse a raw JSON byte payload into a [`DevMapCompletenessEnvelope`] without
/// performing any external I/O.
pub fn parse_completeness_envelope_from_json(
    bytes: &[u8],
) -> Result<DevMapCompletenessEnvelope, Error> {
    if bytes.len() > crate::MAX_BUNDLE_BYTES {
        return Err(Error(format!(
            "completeness envelope payload exceeds {} byte limit",
            crate::MAX_BUNDLE_BYTES
        )));
    }
    strict_json::validate(bytes).map_err(|e| Error(format!("invalid JSON: {e}")))?;
    let raw: Value = serde_json::from_slice(bytes)
        .map_err(|e| Error(format!("invalid completeness envelope JSON: {e}")))?;
    if let Some(sv) = raw.get("schema_version").and_then(Value::as_u64)
        && sv >= 2
        && raw.get("walk_incomplete").is_some_and(Value::is_boolean)
    {
        return Err(Error(
            "invalid completeness envelope JSON: v2 walk_incomplete must be string or null, not boolean"
                .into(),
        ));
    }
    let env: DevMapCompletenessEnvelope = serde_json::from_value(raw)
        .map_err(|e| Error(format!("invalid completeness envelope JSON: {e}")))?;
    Ok(env)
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

    #[test]
    fn replay_verifies_completeness_envelope_and_fails_closed() {
        let contract = Contract {
            schema_version: SCHEMA_VERSION,
            id: "completeness_gate".into(),
            criteria: vec![Criterion {
                id: "devmap_complete".into(),
                fact: FACT_COMPLETENESS_COMPLETE.into(),
                required: true,
                predicate: Predicate::Equals { value: json!(true) },
                subsystem_ids: vec![],
            }],
            subsystem_ids: vec![],
        };
        let contract_bytes = serde_json::to_vec(&contract).unwrap();
        let contract_sha = sha256(&contract_bytes);
        let cap_sha = "b".repeat(64);
        let expected = ExpectedRun {
            run_id: "run-2".into(),
            session_id: "sess-2".into(),
            epoch: 1,
            contract_sha256: contract_sha.clone(),
            capability_sha256: cap_sha.clone(),
        };

        let make_bundle_with_facts = |facts: BTreeMap<String, Value>| {
            serde_json::to_vec(&Bundle {
                schema_version: SCHEMA_VERSION,
                run_id: "run-2".into(),
                session_id: "sess-2".into(),
                epoch: 1,
                epoch_transitions: vec![],
                contract_sha256: contract_sha.clone(),
                capability_sha256: cap_sha.clone(),
                policy_sha256: None,
                outcome: None,
                journal_complete: true,
                degraded: vec![],
                actions: vec![Action {
                    id: "cone".into(),
                    sequence: 1,
                    disposition: Disposition::Succeeded,
                }],
                observations: vec![Observation {
                    sequence: 2,
                    run_id: "run-2".into(),
                    session_id: "sess-2".into(),
                    epoch: 1,
                    after_action_id: "cone".into(),
                    facts,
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

        let clean_env = DevMapCompletenessEnvelope {
            schema_version: COMPLETENESS_ENVELOPE_SCHEMA_VERSION,
            complete: true,
            walk_incomplete: None,
            truncated: false,
            stale: false,
            degraded_reasons: vec![],
            unattributed: vec![],
        };
        let clean_json = serde_json::to_vec(&clean_env).unwrap();
        let clean_val: Value = serde_json::from_slice(&clean_json).unwrap();
        assert!(clean_val["walk_incomplete"].is_null());
        let parsed =
            parse_completeness_envelope_from_json(&clean_json).expect("parse clean envelope");
        assert_eq!(parsed, clean_env);
        assert!(!parsed.is_incomplete_or_degraded());

        // Historical v1 boolean envelopes remain readable during v2 migration.
        let v1_clean = br#"{
            "schema_version": 1,
            "complete": true,
            "walk_incomplete": false,
            "truncated": false,
            "stale": false,
            "degraded_reasons": []
        }"#;
        let parsed_v1_clean =
            parse_completeness_envelope_from_json(v1_clean).expect("parse v1 clean envelope");
        assert_eq!(parsed_v1_clean.schema_version, 1);
        assert_eq!(parsed_v1_clean.walk_incomplete, None);
        assert!(!parsed_v1_clean.is_incomplete_or_degraded());

        let v1_incomplete = br#"{
            "schema_version": 1,
            "complete": false,
            "walk_incomplete": true,
            "truncated": false,
            "stale": false,
            "degraded_reasons": ["blast_partial_coverage"]
        }"#;
        let parsed_v1_inc = parse_completeness_envelope_from_json(v1_incomplete)
            .expect("parse v1 incomplete envelope");
        assert_eq!(
            parsed_v1_inc.walk_incomplete.as_deref(),
            Some("walk_incomplete")
        );
        assert!(parsed_v1_inc.is_incomplete_or_degraded());

        // v2 envelopes must reject legacy boolean walk_incomplete.
        let v2_bool = br#"{
            "schema_version": 2,
            "complete": true,
            "walk_incomplete": false,
            "truncated": false,
            "stale": false,
            "degraded_reasons": []
        }"#;
        assert!(parse_completeness_envelope_from_json(v2_bool).is_err());

        // Historical v1 observation facts with boolean walk_incomplete replay cleanly.
        let mut v1_facts = BTreeMap::new();
        v1_facts.insert(FACT_COMPLETENESS_SCHEMA_VERSION.into(), Value::from(1));
        v1_facts.insert(FACT_COMPLETENESS_COMPLETE.into(), Value::Bool(true));
        v1_facts.insert(FACT_COMPLETENESS_WALK_INCOMPLETE.into(), Value::Bool(false));
        v1_facts.insert(FACT_COMPLETENESS_TRUNCATED.into(), Value::Bool(false));
        v1_facts.insert(FACT_COMPLETENESS_STALE.into(), Value::Bool(false));
        v1_facts.insert(FACT_COMPLETENESS_DEGRADED_REASONS.into(), json!([]));
        v1_facts.insert(FACT_COMPLETENESS_UNATTRIBUTED.into(), json!([]));
        let rep_v1_clean = verify(
            &contract_bytes,
            &make_bundle_with_facts(v1_facts),
            &expected,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(rep_v1_clean.verdict, Verdict::Passed);

        let rep_clean = verify(
            &contract_bytes,
            &make_bundle_with_facts(completeness_envelope_facts(&clean_env)),
            &expected,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(rep_clean.verdict, Verdict::Passed);

        let degraded_variants = vec![
            DevMapCompletenessEnvelope {
                complete: false,
                ..clean_env.clone()
            },
            DevMapCompletenessEnvelope {
                walk_incomplete: Some("depth cap reached".into()),
                ..clean_env.clone()
            },
            DevMapCompletenessEnvelope {
                truncated: true,
                ..clean_env.clone()
            },
            DevMapCompletenessEnvelope {
                stale: true,
                ..clean_env.clone()
            },
            DevMapCompletenessEnvelope {
                degraded_reasons: vec!["blast_partial_coverage".into()],
                ..clean_env.clone()
            },
            DevMapCompletenessEnvelope {
                unattributed: vec![CompletenessUnattributed {
                    path: "pkg/a.go".into(),
                    reason: "file_not_indexed".into(),
                    status: None,
                }],
                ..clean_env.clone()
            },
            DevMapCompletenessEnvelope {
                schema_version: 99,
                ..clean_env.clone()
            },
        ];

        for variant in degraded_variants {
            let rep = verify(
                &contract_bytes,
                &make_bundle_with_facts(completeness_envelope_facts(&variant)),
                &expected,
                &BTreeMap::new(),
            )
            .unwrap();
            assert_eq!(rep.verdict, Verdict::Incomplete);
            assert!(
                rep.issues
                    .iter()
                    .any(|i| i.code == "devmap_completeness_incomplete")
            );
        }

        // Partial/malformed completeness facts fail closed as Verdict::Incomplete.
        let mut malformed_facts = BTreeMap::new();
        malformed_facts.insert(FACT_COMPLETENESS_COMPLETE.into(), Value::Bool(true));
        let rep_malformed = verify(
            &contract_bytes,
            &make_bundle_with_facts(malformed_facts),
            &expected,
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(rep_malformed.verdict, Verdict::Incomplete);
        assert!(
            rep_malformed
                .issues
                .iter()
                .any(|i| i.code == "devmap_completeness_incomplete")
        );
    }
}
