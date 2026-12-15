//! Experimental `PreToolUse` cross-file predictive claim and blast-cone advisory gate.
//!
//! Gated behind BOTH the Cargo feature `research-semantic-collision` (off in
//! `default = ["gui"]`) AND the runtime environment variable
//! `WAYLODE_RESEARCH_HOOK_BLAST=1`.
//!
//! Safety invariants:
//! * Runs only when same-file `facts.others` is empty, so same-file collision
//!   decisions are completely untouched.
//! * Reads live `Declared` and `Observed` claims from other worktrees via
//!   `insights::claims::read_for_worktree` without widening `LOCK_WAIT_MS`,
//!   fsyncing, or mutating the claim schema.
//! * Runs a bounded 1-hop `codeintel::blast::blast_report` (`at = Some(target)`,
//!   `depth = Some(1)`) capped by [`BLAST_SUB_BUDGET`] (500 ms) inside
//!   `hooks::BUDGET` (5 s).
//! * Emits ONLY non-blocking advisory notices (`permission_decision: None`),
//!   never `PermissionDecision::Ask` or `PermissionDecision::Deny`.
//! * Never silently swallows a stale/unavailable DevMap index or sub-budget
//!   timeout: surfaces an explicit incomplete notice consistent with `hooks`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use crate::codeintel::blast::{blast_report, CodeintelBlastPayload};
use crate::insights::claims::{self, ClaimSource, FileClaim};
use crate::insights::same_path;

use super::{clause, or_unknown, within_budget, HookOutput, HookSpecificOutput, PRE_TOOL_USE};

/// Runtime opt-in flag required in addition to `--features research-semantic-collision`.
pub const RESEARCH_HOOK_BLAST_ENV: &str = "WAYLODE_RESEARCH_HOOK_BLAST";

/// Strict wall-clock sub-budget for the 1-hop DevMap blast walk inside `hooks::BUDGET`.
pub const BLAST_SUB_BUDGET: Duration = Duration::from_millis(500);

/// Returns `true` only when `WAYLODE_RESEARCH_HOOK_BLAST=1` is set in the environment.
pub fn is_enabled() -> bool {
    is_enabled_value(std::env::var(RESEARCH_HOOK_BLAST_ENV).ok().as_deref())
}

fn is_enabled_value(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// One cross-file intersection between the target file's 1-hop DevMap blast cone
/// and a live `Declared` or `Observed` claim in another worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlastCollisionHit {
    pub peer_worktree: String,
    pub claim_path: String,
    pub claim_source: ClaimSource,
    pub holder: String,
    pub symbols: Vec<String>,
    pub distance: u32,
}

/// Outcome of the experimental 1-hop cross-file blast-cone check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlastAdvisoryOutcome {
    /// Clean: either no other worktree holds live claims, or the 1-hop blast
    /// cone was complete and disjoint from all peer worktree claims.
    Clean,
    /// One or more peer worktree claims intersect the target's 1-hop blast cone.
    /// `incomplete_reason` is populated if the blast walk was partial/stale
    /// despite producing hits.
    Hits {
        hits: Vec<BlastCollisionHit>,
        incomplete_reason: Option<String>,
    },
    /// The check could not complete (claim store error, stale/unavailable DevMap
    /// index, `complete: false`, or 500 ms sub-budget timeout). Must never be
    /// silent and must never block.
    Incomplete { reason: String },
}

#[derive(Debug, Clone)]
struct PeerClaim {
    worktree: String,
    path: String,
    source: ClaimSource,
    holder: String,
}

/// Filters live `Declared` and `Observed` claims to those owned by other
/// worktrees on paths distinct from `target`.
fn peer_claims_from(own_worktree: &Path, target: &str, rows: &[FileClaim]) -> Vec<PeerClaim> {
    let target_norm = claims::normalize_rel(target).unwrap_or_else(|_| target.to_string());
    let mut seen = BTreeSet::new();
    let mut peers = Vec::new();
    for claim in rows.iter().rev() {
        if same_path(&claim.worktree, own_worktree) {
            continue;
        }
        let path = claims::normalize_rel(&claim.path).unwrap_or_else(|_| claim.path.clone());
        if path == target_norm || path == target {
            continue;
        }
        let holder = match claim.source {
            ClaimSource::Observed => claim
                .session_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|id| format!("session {id}"))
                .unwrap_or_else(|| "observed session".to_string()),
            ClaimSource::Declared => claim
                .run_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|id| format!("run {id}"))
                .unwrap_or_else(|| "declared run".to_string()),
        };
        let key = (claim.worktree.clone(), path.clone(), holder.clone());
        if seen.insert(key) {
            peers.push(PeerClaim {
                worktree: claim.worktree.clone(),
                path,
                source: claim.source,
                holder,
            });
        }
    }
    peers
}

/// Intersects `CodeintelBlastFile` and `CodeintelBlastImpactedSymbol` from a
/// 1-hop `CodeintelBlastPayload` against live claims from other worktrees.
pub fn intersect_blast_with_peer_claims(
    target: &str,
    own_worktree: &Path,
    rows: &[FileClaim],
    payload: &CodeintelBlastPayload,
) -> BlastAdvisoryOutcome {
    let peers = peer_claims_from(own_worktree, target, rows);
    if peers.is_empty() {
        return BlastAdvisoryOutcome::Clean;
    }

    if !payload.response.available {
        let reason = payload
            .response
            .reason
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "DevMap index is unavailable".to_string());
        return BlastAdvisoryOutcome::Incomplete { reason };
    }

    let incomplete_reason = if !payload.complete || payload.response.walk_incomplete.is_some() {
        Some(
            payload
                .response
                .walk_incomplete
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    "DevMap 1-hop blast walk was incomplete (stale or unattributed index)"
                        .to_string()
                }),
        )
    } else {
        None
    };

    // Map normalized impacted file path -> nearest_distance from CodeintelBlastFile.
    let mut blast_files: BTreeMap<String, u32> = BTreeMap::new();
    for file in &payload.files {
        if file.changed && file.nearest_distance == 0 {
            continue;
        }
        let norm = claims::normalize_rel(&file.path).unwrap_or_else(|_| file.path.clone());
        blast_files
            .entry(norm)
            .and_modify(|d| *d = (*d).min(file.nearest_distance))
            .or_insert(file.nearest_distance);
    }

    // Map normalized impacted file path -> (downstream symbols, min distance) from CodeintelBlastImpactedSymbol.
    let mut blast_symbols: BTreeMap<String, (BTreeSet<String>, u32)> = BTreeMap::new();
    for sym in &payload.impacted {
        let norm = claims::normalize_rel(&sym.file_path).unwrap_or_else(|_| sym.file_path.clone());
        let entry = blast_symbols
            .entry(norm)
            .or_insert_with(|| (BTreeSet::new(), sym.distance));
        entry.0.insert(sym.qualified_name.clone());
        entry.1 = entry.1.min(sym.distance);
    }

    let mut hits = Vec::new();
    for peer in peers {
        let file_dist = blast_files.get(&peer.path).copied();
        let sym_entry = blast_symbols.get(&peer.path);
        if file_dist.is_none() && sym_entry.is_none() {
            continue;
        }
        let distance = match (file_dist, sym_entry.map(|(_, d)| *d)) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => unreachable!(),
        };
        let symbols: Vec<String> = sym_entry
            .map(|(set, _)| set.iter().cloned().collect())
            .unwrap_or_default();
        hits.push(BlastCollisionHit {
            peer_worktree: peer.worktree,
            claim_path: peer.path,
            claim_source: peer.source,
            holder: peer.holder,
            symbols,
            distance,
        });
    }

    if !hits.is_empty() {
        return BlastAdvisoryOutcome::Hits {
            hits,
            incomplete_reason,
        };
    }

    if let Some(reason) = incomplete_reason {
        return BlastAdvisoryOutcome::Incomplete { reason };
    }

    BlastAdvisoryOutcome::Clean
}

/// Converts a [`BlastAdvisoryOutcome`] into a strictly non-blocking [`HookOutput`].
///
/// Never emits `PermissionDecision::Ask` or `PermissionDecision::Deny`.
pub fn advisory_hook_output(target: &str, outcome: &BlastAdvisoryOutcome) -> HookOutput {
    match outcome {
        BlastAdvisoryOutcome::Clean => HookOutput::silent(),
        BlastAdvisoryOutcome::Incomplete { reason } => HookOutput::notice(format!(
            "GitPulse cross-file blast advisory was INCOMPLETE for {}: {}. \
             No cross-file collision was confirmed, and this edit was not blocked.",
            or_unknown(target),
            clause(reason),
        )),
        BlastAdvisoryOutcome::Hits {
            hits,
            incomplete_reason,
        } => {
            let mut detail = format!(
                "GitPulse advisory: editing {} may impact {} file{} actively claimed in another worktree (1-hop DevMap blast cone):\n",
                or_unknown(target),
                hits.len(),
                if hits.len() == 1 { "" } else { "s" }
            );
            for hit in hits {
                let kind = match hit.claim_source {
                    ClaimSource::Declared => "declared",
                    ClaimSource::Observed => "observed",
                };
                detail.push_str(&format!(
                    "  - {} [worktree {}] ({kind} by {}, hop={})",
                    hit.claim_path, hit.peer_worktree, hit.holder, hit.distance
                ));
                if !hit.symbols.is_empty() {
                    let shown: Vec<&str> = hit.symbols.iter().take(4).map(String::as_str).collect();
                    detail.push_str(&format!(" -> symbols: {}", shown.join(", ")));
                    if hit.symbols.len() > 4 {
                        detail.push_str(&format!(" (+{} more)", hit.symbols.len() - 4));
                    }
                }
                detail.push('\n');
            }
            if let Some(reason) = incomplete_reason {
                detail.push_str(&format!(
                    "(Blast walk was incomplete: {}.)\n",
                    clause(reason)
                ));
            }
            let summary = format!(
                "GitPulse advisory: {} has 1-hop downstream dependents claimed in another worktree (non-blocking).",
                or_unknown(target)
            );
            HookOutput {
                hook_specific_output: Some(HookSpecificOutput {
                    hook_event_name: PRE_TOOL_USE.to_string(),
                    permission_decision: None,
                    permission_decision_reason: None,
                    additional_context: Some(detail),
                }),
                system_message: Some(summary),
            }
        }
    }
}

/// Evaluates the 1-hop cross-file blast-cone advisory for `target` in `root`,
/// reading live claims via `insights::claims::read_for_worktree` and capping
/// the DevMap blast walk to `remaining_budget.min(BLAST_SUB_BUDGET)`.
pub fn evaluate_blast_advisory(
    root: &Path,
    claims_root: &Path,
    target: &str,
    remaining_budget: Duration,
) -> BlastAdvisoryOutcome {
    let root_str = root.to_string_lossy().into_owned();
    let target_owned = target.to_string();
    evaluate_blast_advisory_with(
        root,
        claims_root,
        target,
        remaining_budget,
        claims::now_ms(),
        move || blast_report(&root_str, None, Some(&target_owned), Some(1)),
    )
}

/// Injectable variant of [`evaluate_blast_advisory`] for deterministic unit
/// tests of timeouts, stale indexes, and claim intersections.
pub fn evaluate_blast_advisory_with<F>(
    root: &Path,
    claims_root: &Path,
    target: &str,
    remaining_budget: Duration,
    now_ms: u64,
    run_blast: F,
) -> BlastAdvisoryOutcome
where
    F: FnOnce() -> CodeintelBlastPayload + Send + 'static,
{
    let read = match claims::read_for_worktree(claims_root, now_ms) {
        Ok(read) => read,
        Err(error) => {
            return BlastAdvisoryOutcome::Incomplete {
                reason: format!("the claim store could not be read ({error})"),
            };
        }
    };
    if read.untrusted {
        return BlastAdvisoryOutcome::Clean;
    }

    let degraded = read.degraded();
    let peers = peer_claims_from(root, target, &read.rows);
    if peers.is_empty() {
        return match degraded {
            Some(reason) => BlastAdvisoryOutcome::Incomplete {
                reason: format!("the claim store was degraded ({reason})"),
            },
            None => BlastAdvisoryOutcome::Clean,
        };
    }

    let sub_budget = remaining_budget.min(BLAST_SUB_BUDGET);
    if sub_budget.is_zero() {
        return BlastAdvisoryOutcome::Incomplete {
            reason: "DevMap 1-hop blast walk sub-budget (500ms) was already exhausted".to_string(),
        };
    }

    let Some(payload) = within_budget(sub_budget, run_blast) else {
        return BlastAdvisoryOutcome::Incomplete {
            reason: format!(
                "DevMap 1-hop blast walk exceeded its {}ms sub-budget",
                BLAST_SUB_BUDGET.as_millis()
            ),
        };
    };

    let outcome = intersect_blast_with_peer_claims(target, root, &read.rows, &payload);
    match (outcome, degraded) {
        (BlastAdvisoryOutcome::Clean, Some(reason)) => BlastAdvisoryOutcome::Incomplete {
            reason: format!("the claim store was degraded ({reason})"),
        },
        (
            BlastAdvisoryOutcome::Hits {
                hits,
                incomplete_reason,
            },
            Some(deg),
        ) => {
            let merged = match incomplete_reason {
                Some(existing) => format!("{existing}; claim store degraded ({deg})"),
                None => format!("claim store degraded ({deg})"),
            };
            BlastAdvisoryOutcome::Hits {
                hits,
                incomplete_reason: Some(merged),
            }
        }
        (other, _) => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codeintel::blast::{CodeintelBlastFile, CodeintelBlastImpactedSymbol};
    use crate::codeintel::CodeintelResponse;
    use crate::hooks::{
        collision_decision_with_claims, lets_write_through, ClaimNotices, CollisionFacts,
        CollisionOther,
    };

    fn make_payload(
        available: bool,
        complete: bool,
        walk_incomplete: Option<&str>,
        files: Vec<CodeintelBlastFile>,
        impacted: Vec<CodeintelBlastImpactedSymbol>,
    ) -> CodeintelBlastPayload {
        let mut response = if available {
            let total = impacted.len() as u32;
            CodeintelResponse::ok(impacted.clone(), total, total, false)
        } else {
            CodeintelResponse::unavailable(
                walk_incomplete.unwrap_or("DevMap index is stale or missing"),
            )
        };
        if available {
            response.walk_incomplete = walk_incomplete.map(str::to_string);
        }
        CodeintelBlastPayload {
            response,
            change: "src/api.rs".to_string(),
            complete,
            seeds: Vec::new(),
            unattributed: Vec::new(),
            impacted,
            files,
            modules: Vec::new(),
            affected_tests: Vec::new(),
            owners: Vec::new(),
            scope: None,
        }
    }

    fn peer_claim(
        worktree: &str,
        path: &str,
        source: ClaimSource,
        id: &str,
        ts_ms: u64,
    ) -> FileClaim {
        FileClaim {
            source,
            session_id: (source == ClaimSource::Observed).then(|| id.to_string()),
            run_id: (source == ClaimSource::Declared).then(|| id.to_string()),
            path: path.to_string(),
            worktree: worktree.to_string(),
            ts_ms,
            cwd: Some(worktree.to_string()),
        }
    }

    #[test]
    fn runtime_env_flag_requires_explicit_one() {
        assert!(!is_enabled_value(None));
        assert!(!is_enabled_value(Some("")));
        assert!(!is_enabled_value(Some("0")));
        assert!(!is_enabled_value(Some("true")));
        assert!(is_enabled_value(Some("1")));
        assert!(is_enabled_value(Some(" 1 ")));
    }

    #[test]
    fn one_hop_intersection_emits_non_blocking_advisory_naming_peer_file_and_symbol() {
        let own = Path::new("/repo/wt-a");
        let claims = vec![
            peer_claim(
                "/repo/wt-b",
                "src/consumer.rs",
                ClaimSource::Observed,
                "sess-b",
                1_000,
            ),
            peer_claim(
                "/repo/wt-c",
                "src/handler.rs",
                ClaimSource::Declared,
                "run-c",
                1_100,
            ),
        ];
        let payload = make_payload(
            true,
            true,
            None,
            vec![
                CodeintelBlastFile {
                    path: "src/api.rs".into(),
                    symbols: 1,
                    nearest_distance: 0,
                    changed: true,
                },
                CodeintelBlastFile {
                    path: "src/consumer.rs".into(),
                    symbols: 1,
                    nearest_distance: 1,
                    changed: false,
                },
            ],
            vec![CodeintelBlastImpactedSymbol {
                qualified_name: "src/consumer.rs::call_api".into(),
                file_path: "src/consumer.rs".into(),
                distance: 1,
            }],
        );

        let outcome = intersect_blast_with_peer_claims("src/api.rs", own, &claims, &payload);
        let BlastAdvisoryOutcome::Hits {
            hits,
            incomplete_reason,
        } = &outcome
        else {
            panic!("expected Hits, got {outcome:?}");
        };
        assert!(incomplete_reason.is_none());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].peer_worktree, "/repo/wt-b");
        assert_eq!(hits[0].claim_path, "src/consumer.rs");
        assert_eq!(hits[0].symbols, vec!["src/consumer.rs::call_api"]);

        let output = advisory_hook_output("src/api.rs", &outcome);
        assert!(
            lets_write_through(&output),
            "blast advisory must never block"
        );
        let specific = output
            .hook_specific_output
            .as_ref()
            .expect("advisory carries additional_context");
        assert!(specific.permission_decision.is_none());
        let ctx = specific.additional_context.as_deref().unwrap_or("");
        assert!(ctx.contains("/repo/wt-b"), "{ctx}");
        assert!(ctx.contains("src/consumer.rs"), "{ctx}");
        assert!(ctx.contains("src/consumer.rs::call_api"), "{ctx}");
        assert!(output
            .system_message
            .as_deref()
            .is_some_and(|m| m.contains("non-blocking")));
    }

    #[test]
    fn disjoint_blast_cone_passes_silently() {
        let own = Path::new("/repo/wt-a");
        let claims = vec![peer_claim(
            "/repo/wt-b",
            "src/unrelated.rs",
            ClaimSource::Declared,
            "run-b",
            1_000,
        )];
        let payload = make_payload(
            true,
            true,
            None,
            vec![CodeintelBlastFile {
                path: "src/consumer.rs".into(),
                symbols: 1,
                nearest_distance: 1,
                changed: false,
            }],
            vec![CodeintelBlastImpactedSymbol {
                qualified_name: "src/consumer.rs::call_api".into(),
                file_path: "src/consumer.rs".into(),
                distance: 1,
            }],
        );

        let outcome = intersect_blast_with_peer_claims("src/api.rs", own, &claims, &payload);
        assert_eq!(outcome, BlastAdvisoryOutcome::Clean);
        let output = advisory_hook_output("src/api.rs", &outcome);
        assert!(
            output.is_silent(),
            "disjoint cone must be silent: {output:?}"
        );
    }

    #[test]
    fn stale_or_incomplete_devmap_index_emits_non_blocking_incomplete_notice() {
        let own = Path::new("/repo/wt-a");
        let claims = vec![peer_claim(
            "/repo/wt-b",
            "src/consumer.rs",
            ClaimSource::Observed,
            "sess-b",
            1_000,
        )];

        // Case 1: unavailable / stale map
        let unavailable = make_payload(false, false, Some("map is stale"), Vec::new(), Vec::new());
        let outcome = intersect_blast_with_peer_claims("src/api.rs", own, &claims, &unavailable);
        assert!(matches!(outcome, BlastAdvisoryOutcome::Incomplete { .. }));
        let out = advisory_hook_output("src/api.rs", &outcome);
        assert!(lets_write_through(&out));
        assert!(!out.is_silent());
        assert!(out
            .system_message
            .as_deref()
            .is_some_and(|m| m.contains("INCOMPLETE") && m.contains("not blocked")));

        // Case 2: available=true, complete=false, no hits
        let partial = make_payload(
            true,
            false,
            Some("1 range outside indexed symbols"),
            Vec::new(),
            Vec::new(),
        );
        let outcome2 = intersect_blast_with_peer_claims("src/api.rs", own, &claims, &partial);
        assert!(matches!(outcome2, BlastAdvisoryOutcome::Incomplete { .. }));
        let out2 = advisory_hook_output("src/api.rs", &outcome2);
        assert!(lets_write_through(&out2));
        assert!(out2
            .system_message
            .as_deref()
            .is_some_and(|m| m.contains("INCOMPLETE") && m.contains("outside indexed symbols")));
    }

    #[test]
    fn sub_budget_timeout_emits_non_blocking_incomplete_notice() {
        let repo = crate::test_support::git_repo();
        let root = repo.path().canonicalize().unwrap();
        let _trust = crate::repository_trust::allow_for_tests(&root);
        let now = claims::now_ms();
        claims::record_declared(&root, "run-peer", "src/consumer.rs", "/tmp/peer-wt", now)
            .expect("record peer declared claim");

        let outcome = evaluate_blast_advisory_with(
            &root,
            &root,
            "src/api.rs",
            Duration::from_millis(25),
            now,
            || {
                std::thread::sleep(Duration::from_millis(120));
                make_payload(true, true, None, Vec::new(), Vec::new())
            },
        );
        assert!(
            matches!(outcome, BlastAdvisoryOutcome::Incomplete { ref reason } if reason.contains("sub-budget")),
            "expected timeout incomplete outcome, got {outcome:?}"
        );
        let out = advisory_hook_output("src/api.rs", &outcome);
        assert!(lets_write_through(&out));
        assert!(out
            .system_message
            .as_deref()
            .is_some_and(|m| m.contains("INCOMPLETE") && m.contains("sub-budget")));
    }

    #[test]
    fn collision_decision_with_claims_folds_blast_advisory_only_when_others_empty() {
        let hit_outcome = BlastAdvisoryOutcome::Hits {
            hits: vec![BlastCollisionHit {
                peer_worktree: "/repo/wt-b".into(),
                claim_path: "src/consumer.rs".into(),
                claim_source: ClaimSource::Observed,
                holder: "session sess-b".into(),
                symbols: vec!["src/consumer.rs::use_api".into()],
                distance: 1,
            }],
            incomplete_reason: None,
        };

        let clean_facts = CollisionFacts {
            ok: true,
            error: String::new(),
            target: "src/api.rs".into(),
            others: Vec::new(),
            partial: String::new(),
            entity: None,
        };
        let notices = ClaimNotices {
            blast_advisory: Some(hit_outcome.clone()),
            ..ClaimNotices::default()
        };
        let out = collision_decision_with_claims(&clean_facts, &notices);
        assert!(lets_write_through(&out));
        assert!(out
            .hook_specific_output
            .as_ref()
            .and_then(|s| s.additional_context.as_deref())
            .is_some_and(|c| c.contains("src/consumer.rs::use_api")));

        // When same-file `others` is non-empty, existing Ask decision is untouched.
        let contended_facts = CollisionFacts {
            others: vec![CollisionOther {
                worktree: "/repo/wt-b".into(),
                branch: "feat".into(),
                session: "sess-b".into(),
                agent_kind: "claude".into(),
            }],
            ..clean_facts
        };
        let contended_out = collision_decision_with_claims(&contended_facts, &notices);
        assert_eq!(
            contended_out
                .hook_specific_output
                .as_ref()
                .and_then(|s| s.permission_decision),
            Some(crate::hooks::PermissionDecision::Ask)
        );
    }
}
