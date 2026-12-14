//! Canonical SHA-256 hash-chain computation and verification for Waylode audit ledgers.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Genesis `prev_sha256` (64 ASCII zero hex characters) used for `chain_seq = 1`.
pub const CHAIN_GENESIS_PREV_SHA256: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// Lowercase hex encoding helper.
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Computes lowercase hex SHA-256 of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

fn hash_str(h: &mut Sha256, val: &str) {
    h.update((val.len() as u64).to_be_bytes());
    h.update(val.as_bytes());
}

fn hash_opt_str(h: &mut Sha256, val: Option<&str>) {
    match val {
        Some(s) => {
            h.update([1u8]);
            hash_str(h, s);
        }
        None => h.update([0u8]),
    }
}

fn hash_opt_i64(h: &mut Sha256, val: Option<i64>) {
    match val {
        Some(n) => {
            h.update([1u8]);
            h.update(n.to_be_bytes());
        }
        None => h.update([0u8]),
    }
}

/// Canonical ledger event row representation shared across hash-chain verification and export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEventRow {
    pub id: i64,
    pub ulid: String,
    pub ts_utc: String,
    pub schema_version: i64,
    pub repo_path: String,
    pub worktree_path: Option<String>,
    pub actor_kind: String,
    pub actor_id: Option<String>,
    pub session_id: Option<String>,
    pub task_id: Option<String>,
    pub action: String,
    pub object: Option<String>,
    pub argv_json: Option<String>,
    pub outcome: String,
    pub verdict_json: Option<String>,
    pub before_ref: Option<String>,
    pub after_ref: Option<String>,
    pub duration_ms: Option<i64>,
    pub detail_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_sha256: Option<String>,
}

/// Computes the canonical on-disk SHA-256 chain link digest for a ledger event row.
#[allow(clippy::too_many_arguments)]
pub fn compute_event_row_sha256(
    prev_sha256: &str,
    chain_seq: i64,
    ulid: &str,
    ts_utc: &str,
    schema_version: i64,
    repo_path: &str,
    worktree_path: Option<&str>,
    actor_kind: &str,
    actor_id: Option<&str>,
    session_id: Option<&str>,
    task_id: Option<&str>,
    action: &str,
    object: Option<&str>,
    argv_json: Option<&str>,
    outcome: &str,
    verdict_json: Option<&str>,
    before_ref: Option<&str>,
    after_ref: Option<&str>,
    duration_ms: Option<i64>,
    detail_json: Option<&str>,
) -> String {
    let mut h = Sha256::new();
    h.update(b"gitpulse-ledger-chain/v1\0");
    hash_str(&mut h, prev_sha256);
    h.update(chain_seq.to_be_bytes());
    hash_str(&mut h, ulid);
    hash_str(&mut h, ts_utc);
    h.update(schema_version.to_be_bytes());
    hash_str(&mut h, repo_path);
    hash_opt_str(&mut h, worktree_path);
    hash_str(&mut h, actor_kind);
    hash_opt_str(&mut h, actor_id);
    hash_opt_str(&mut h, session_id);
    hash_opt_str(&mut h, task_id);
    hash_str(&mut h, action);
    hash_opt_str(&mut h, object);
    hash_opt_str(&mut h, argv_json);
    hash_str(&mut h, outcome);
    hash_opt_str(&mut h, verdict_json);
    hash_opt_str(&mut h, before_ref);
    hash_opt_str(&mut h, after_ref);
    hash_opt_i64(&mut h, duration_ms);
    hash_opt_str(&mut h, detail_json);
    hex_encode(&h.finalize())
}

/// Computes the expected `row_sha256` for an [`AuditEventRow`] given its `prev_sha256` and `chain_seq`.
pub fn compute_audit_event_row_sha256(
    ev: &AuditEventRow,
    prev_sha256: &str,
    chain_seq: i64,
) -> String {
    compute_event_row_sha256(
        prev_sha256,
        chain_seq,
        &ev.ulid,
        &ev.ts_utc,
        ev.schema_version,
        &ev.repo_path,
        ev.worktree_path.as_deref(),
        &ev.actor_kind,
        ev.actor_id.as_deref(),
        ev.session_id.as_deref(),
        ev.task_id.as_deref(),
        &ev.action,
        ev.object.as_deref(),
        ev.argv_json.as_deref(),
        &ev.outcome,
        ev.verdict_json.as_deref(),
        ev.before_ref.as_deref(),
        ev.after_ref.as_deref(),
        ev.duration_ms,
        ev.detail_json.as_deref(),
    )
}

/// Computes the canonical hash-chain digest matching `gitpulse-relay`'s
/// `store.SpaceAuditEventHash(prev_sha256, seq, payload_json)`.
pub fn space_audit_event_hash(prev_sha256: &str, seq: i64, payload_json: &str) -> String {
    let mut h = Sha256::new();
    h.update(prev_sha256.as_bytes());
    h.update(b"\n");
    h.update(seq.to_string().as_bytes());
    h.update(b"\n");
    h.update(payload_json.as_bytes());
    hex_encode(&h.finalize())
}

/// Result of verifying the on-disk SQLite SHA-256 hash chain for a repository or user ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalChainVerification {
    pub valid: bool,
    pub total_events: usize,
    pub legacy_unchained_count: usize,
    pub verified_count: usize,
    pub genesis_event_id: Option<i64>,
    pub head_seq: Option<i64>,
    pub head_sha256: Option<String>,
    pub mismatch_event_id: Option<i64>,
    pub mismatch_reason: Option<String>,
}

impl LocalChainVerification {
    /// Returns a clean verification result for an empty or uninitialised ledger.
    pub fn empty() -> Self {
        Self {
            valid: true,
            total_events: 0,
            legacy_unchained_count: 0,
            verified_count: 0,
            genesis_event_id: None,
            head_seq: None,
            head_sha256: None,
            mismatch_event_id: None,
            mismatch_reason: None,
        }
    }
}

/// Verifies an ordered sequence of [`AuditEventRow`]s (`ORDER BY id ASC`).
///
/// Legacy rows written prior to writer generation 3 (where `chain_seq`, `prev_sha256`,
/// and `row_sha256` are all `None`) are allowed only before the genesis boundary.
pub fn verify_local_chain<'a, I>(events: I) -> LocalChainVerification
where
    I: IntoIterator<Item = &'a AuditEventRow>,
{
    let mut total_events = 0usize;
    let mut legacy_unchained_count = 0usize;
    let mut verified_count = 0usize;
    let mut genesis_event_id: Option<i64> = None;
    let mut expected_seq: i64 = 1;
    let mut expected_prev = CHAIN_GENESIS_PREV_SHA256.to_string();
    let mut head_seq: Option<i64> = None;
    let mut head_sha256: Option<String> = None;

    for ev in events {
        total_events += 1;
        match (&ev.chain_seq, &ev.prev_sha256, &ev.row_sha256) {
            (None, None, None) => {
                if genesis_event_id.is_some() {
                    return LocalChainVerification {
                        valid: false,
                        total_events,
                        legacy_unchained_count,
                        verified_count,
                        genesis_event_id,
                        head_seq,
                        head_sha256,
                        mismatch_event_id: Some(ev.id),
                        mismatch_reason: Some(format!(
                            "event id={} is unchained after hash-chain genesis boundary",
                            ev.id
                        )),
                    };
                }
                legacy_unchained_count += 1;
            }
            (Some(seq), Some(prev), Some(stored_hash)) => {
                if genesis_event_id.is_none() {
                    genesis_event_id = Some(ev.id);
                }
                if *seq != expected_seq {
                    return LocalChainVerification {
                        valid: false,
                        total_events,
                        legacy_unchained_count,
                        verified_count,
                        genesis_event_id,
                        head_seq,
                        head_sha256,
                        mismatch_event_id: Some(ev.id),
                        mismatch_reason: Some(format!(
                            "event id={} has chain_seq={}, expected {}",
                            ev.id, seq, expected_seq
                        )),
                    };
                }
                if prev != &expected_prev {
                    return LocalChainVerification {
                        valid: false,
                        total_events,
                        legacy_unchained_count,
                        verified_count,
                        genesis_event_id,
                        head_seq,
                        head_sha256,
                        mismatch_event_id: Some(ev.id),
                        mismatch_reason: Some(format!(
                            "event id={} prev_sha256 mismatch (expected {}, found {})",
                            ev.id, expected_prev, prev
                        )),
                    };
                }
                let recomputed = compute_audit_event_row_sha256(ev, prev, *seq);
                if stored_hash != &recomputed {
                    return LocalChainVerification {
                        valid: false,
                        total_events,
                        legacy_unchained_count,
                        verified_count,
                        genesis_event_id,
                        head_seq,
                        head_sha256,
                        mismatch_event_id: Some(ev.id),
                        mismatch_reason: Some(format!(
                            "event id={} row_sha256 mismatch (tampered row)",
                            ev.id
                        )),
                    };
                }
                verified_count += 1;
                expected_seq += 1;
                expected_prev = stored_hash.clone();
                head_seq = Some(*seq);
                head_sha256 = Some(stored_hash.clone());
            }
            _ => {
                return LocalChainVerification {
                    valid: false,
                    total_events,
                    legacy_unchained_count,
                    verified_count,
                    genesis_event_id,
                    head_seq,
                    head_sha256,
                    mismatch_event_id: Some(ev.id),
                    mismatch_reason: Some(format!(
                        "event id={} has partially populated hash chain columns",
                        ev.id
                    )),
                };
            }
        }
    }

    LocalChainVerification {
        valid: true,
        total_events,
        legacy_unchained_count,
        verified_count,
        genesis_event_id,
        head_seq,
        head_sha256,
        mismatch_event_id: None,
        mismatch_reason: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_row(id: i64, action: &str) -> AuditEventRow {
        AuditEventRow {
            id,
            ulid: format!("01TESTULID000000000000000{id}"),
            ts_utc: "2026-12-13T18:00:00.000Z".into(),
            schema_version: 1,
            repo_path: "/tmp/repo".into(),
            worktree_path: None,
            actor_kind: "agent".into(),
            actor_id: Some("waylode-mcp".into()),
            session_id: None,
            task_id: None,
            action: action.into(),
            object: Some("refs/heads/main".into()),
            argv_json: None,
            outcome: "ok".into(),
            verdict_json: None,
            before_ref: None,
            after_ref: None,
            duration_ms: Some(12),
            detail_json: None,
            chain_seq: None,
            prev_sha256: None,
            row_sha256: None,
        }
    }

    #[test]
    fn verifies_legacy_prefix_chained_rows_and_detects_tamper() {
        let legacy = sample_row(1, "git.commit");
        let mut e1 = sample_row(2, "mcp.waylode_status");
        e1.chain_seq = Some(1);
        e1.prev_sha256 = Some(CHAIN_GENESIS_PREV_SHA256.to_string());
        e1.row_sha256 = Some(compute_audit_event_row_sha256(
            &e1,
            CHAIN_GENESIS_PREV_SHA256,
            1,
        ));

        let mut e2 = sample_row(3, "mcp.waylode_insights");
        e2.chain_seq = Some(2);
        e2.prev_sha256 = e1.row_sha256.clone();
        e2.row_sha256 = Some(compute_audit_event_row_sha256(
            &e2,
            e1.row_sha256.as_deref().unwrap(),
            2,
        ));

        let ok = verify_local_chain([&legacy, &e1, &e2]);
        assert!(ok.valid);
        assert_eq!(ok.legacy_unchained_count, 1);
        assert_eq!(ok.verified_count, 2);
        assert_eq!(ok.genesis_event_id, Some(2));
        assert_eq!(ok.head_seq, Some(2));

        let mut tampered = e2.clone();
        tampered.outcome = "failed".into();
        let bad = verify_local_chain([&legacy, &e1, &tampered]);
        assert!(!bad.valid);
        assert_eq!(bad.mismatch_event_id, Some(3));
    }
}
