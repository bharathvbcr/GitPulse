//! Feature-gated DSSE `in-toto` + Sigstore Rekor provenance & rewrite-resilient
//! hunk attribution prototype (Study 004).
//!
//! # Double Gate (Requirement 1)
//!
//! Every operation in this module is double-gated:
//! 1. Compile-time Cargo feature: `research-code-provenance` (off by default).
//! 2. Runtime environment variable: `WAYLODE_RESEARCH_PROVENANCE=1`.
//!
//! Unless BOTH gates are active, no Git notes are written, no Rekor network
//! calls are issued, and [`crate::engine::git_reader::GitReader::get_file_blame`]
//! performs zero extra work.

pub mod attribution;
pub mod dsse;
pub mod rekor;

use crate::engine::git_cli::{git, git_captured, validate_repo_git_safe};
use crate::engine::git_reader::BlameLine;
use crate::engine::provenance::VerificationNote;
use crate::ipc_error::CommandError;
use attribution::{
    project_commit_attribution, read_attribution_note, resolve_commit_oid, resolve_commit_tree_oid,
    write_attribution_note, HunkAttributionNote,
};
use dsse::{
    build_verification_statement, generate_ephemeral_signing_key, sign_statement, OidcIdentity,
    SigningMode,
};
use ed25519_dalek::SigningKey;
use rekor::{
    create_attestation_bundle, verify_attestation_bundle, AttestationBundle, RekorConfig,
    VerificationOutcome, DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
};
use std::collections::HashMap;
use std::path::Path;

/// Runtime environment variable gate for Study 004.
pub const RESEARCH_PROVENANCE_ENV: &str = "WAYLODE_RESEARCH_PROVENANCE";

/// Git notes ref for DSSE `in-toto` + Rekor attestation bundles.
pub const ATTESTATION_NOTES_REF: &str = "refs/notes/waylode/attestation";

/// Returns `true` iff the runtime environment gate `WAYLODE_RESEARCH_PROVENANCE=1`
/// is active.
pub fn is_enabled() -> bool {
    std::env::var(RESEARCH_PROVENANCE_ENV)
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
}

/// Fails closed if `WAYLODE_RESEARCH_PROVENANCE=1` is not active.
pub fn require_enabled() -> Result<(), CommandError> {
    if !is_enabled() {
        return Err(format!(
            "research provenance prototype is disabled; set {RESEARCH_PROVENANCE_ENV}=1 to enable"
        )
        .into());
    }
    Ok(())
}

/// Writes an [`AttestationBundle`] under `refs/notes/waylode/attestation`.
pub fn write_attestation_bundle(
    repo: &Path,
    commit_sha: &str,
    bundle: &AttestationBundle,
) -> Result<(), CommandError> {
    require_enabled()?;
    if commit_sha.starts_with('-') {
        return Err("refusing option-like commit sha".into());
    }
    let payload = serde_json::to_string(bundle)
        .map_err(|e| CommandError::from(format!("serialize attestation bundle: {e}")))?;
    let ref_arg = format!("--ref={ATTESTATION_NOTES_REF}");
    git(
        repo,
        &["notes", &ref_arg, "add", "-f", "-m", &payload, commit_sha],
    )
    .map(|_| ())
    .map_err(|e| e.wrap(|m| format!("write attestation note failed: {m}")))
}

/// Reads an [`AttestationBundle`] from `refs/notes/waylode/attestation`.
pub fn read_attestation_bundle(
    repo: &Path,
    commit_sha: &str,
) -> Result<Option<AttestationBundle>, CommandError> {
    if commit_sha.starts_with('-') {
        return Err("refusing option-like commit sha".into());
    }
    let ref_arg = format!("--ref={ATTESTATION_NOTES_REF}");
    let run = git_captured(repo, &["notes", &ref_arg, "show", commit_sha])?;
    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr);
        if stderr.contains("no note found") {
            return Ok(None);
        }
        return Err(format!("read attestation note failed: {}", stderr.trim()).into());
    }
    serde_json::from_slice::<AttestationBundle>(&run.stdout)
        .map(Some)
        .map_err(|e| CommandError::from(format!("decode attestation bundle failed: {e}")))
}

/// Projects turn checkpoints onto `commit_sha` and writes the resulting note to
/// `refs/notes/waylode/attribution`. Double-gated.
pub fn attribute_commit(
    repo_path: &str,
    commit_sha: &str,
) -> Result<HunkAttributionNote, CommandError> {
    require_enabled()?;
    let repo = validate_repo_git_safe(repo_path)?;
    let resolved_sha = resolve_commit_oid(&repo, commit_sha)?;
    let note = project_commit_attribution(&repo, &resolved_sha)?;
    write_attribution_note(&repo, &resolved_sha, &note)?;
    Ok(note)
}

/// Emits a tree-bound DSSE `in-toto` v1 verification attestation for `commit_sha`,
/// submits a privacy-preserving digest-only entry to Rekor (with graceful
/// offline fallback), and stores the bundle under `refs/notes/waylode/attestation`.
/// Double-gated.
#[allow(clippy::too_many_arguments)]
pub fn attest_commit(
    repo_path: &str,
    commit_sha: &str,
    note: &VerificationNote,
    signing_mode: SigningMode,
    local_key: Option<&SigningKey>,
    oidc: Option<OidcIdentity>,
    rekor_cfg: &RekorConfig,
) -> Result<AttestationBundle, CommandError> {
    require_enabled()?;
    let repo = validate_repo_git_safe(repo_path)?;
    let resolved_sha = resolve_commit_oid(&repo, commit_sha)?;
    let tree_oid = resolve_commit_tree_oid(&repo, &resolved_sha)?;

    let hunk_attribution_digest = read_attribution_note(&repo, &resolved_sha)?
        .map(|n| n.digest_hex())
        .transpose()?;

    let statement = build_verification_statement(
        note,
        &resolved_sha,
        &tree_oid,
        signing_mode,
        oidc,
        hunk_attribution_digest,
    );

    let ephemeral_key;
    let signing_key: &SigningKey = match local_key {
        Some(k) => k,
        None => {
            ephemeral_key = generate_ephemeral_signing_key()?;
            &ephemeral_key
        }
    };

    let (envelope, public_key_pem) = sign_statement(&statement, signing_key)?;
    let bundle = create_attestation_bundle(
        envelope,
        public_key_pem,
        signing_key,
        note.verified_at,
        rekor_cfg,
    )
    .map_err(CommandError::from)?;

    write_attestation_bundle(&repo, &resolved_sha, &bundle)?;
    Ok(bundle)
}

/// Verifies the stored attestation bundle for `commit_sha` offline against the
/// commit's actual Git `tree_oid`. Double-gated.
pub fn verify_commit(
    repo_path: &str,
    commit_sha: &str,
    require_rekor: bool,
) -> Result<VerificationOutcome, CommandError> {
    require_enabled()?;
    let repo = validate_repo_git_safe(repo_path)?;
    let resolved_sha = resolve_commit_oid(&repo, commit_sha)?;
    let tree_oid = resolve_commit_tree_oid(&repo, &resolved_sha)?;
    let Some(bundle) = read_attestation_bundle(&repo, &resolved_sha)? else {
        return Ok(VerificationOutcome::Invalid {
            reason: format!(
                "no attestation bundle found under {ATTESTATION_NOTES_REF} for {resolved_sha}"
            ),
        });
    };
    Ok(verify_attestation_bundle(
        &bundle,
        &tree_oid,
        require_rekor,
        DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
    ))
}

/// Origin-commit coordinates `(path, line_no)` extracted from `git blame --porcelain`
/// so provenance lookup tracks shifted lines and renames accurately without
/// changing the serialized [`BlameLine`] IPC shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlameOrigin {
    pub path: String,
    pub line_no: usize,
}

/// Enriches `BlameLine` rows in-place with hunk attribution (`refs/notes/waylode/attribution`)
/// and offline-verified attestation status (`refs/notes/waylode/attestation`).
///
/// Uses `origins` (porcelain original file path and original line number) when
/// provided so lines shifted by later edits or moved by renames still resolve
/// against their origin commit's attribution note. Enforces `max_budget_bytes`
/// *before* cloning session IDs or status strings onto lines to prevent memory
/// amplification from oversized notes.
///
/// No-op when `WAYLODE_RESEARCH_PROVENANCE=1` is not set.
pub fn enrich_blame_lines(
    repo: &Path,
    fallback_path: &str,
    origins: Option<&[BlameOrigin]>,
    lines: &mut [BlameLine],
    max_budget_bytes: usize,
) -> Result<(), CommandError> {
    if !is_enabled() {
        return Ok(());
    }

    let mut attr_cache: HashMap<String, Option<HunkAttributionNote>> = HashMap::new();
    let mut attest_cache: HashMap<String, (String, Option<u64>)> = HashMap::new();
    let mut cumulative_bytes: usize = 2;

    for (idx, line) in lines.iter_mut().enumerate() {
        // Account for base serialized BlameLine footprint first.
        let base_line_bytes = line
            .commit_id
            .len()
            .saturating_add(line.author_name.len())
            .saturating_add(line.author_email.len())
            .saturating_add(line.content.len())
            .saturating_add(128);
        cumulative_bytes = cumulative_bytes.saturating_add(base_line_bytes);
        if cumulative_bytes > max_budget_bytes {
            return Err(format!(
                "Blame unavailable: exceeded {} MB of blame payload",
                max_budget_bytes / (1024 * 1024)
            )
            .into());
        }

        if line.commit_id.chars().all(|c| c == '0') {
            continue;
        }
        let commit_sha = line.commit_id.clone();

        let (lookup_path, lookup_line) = origins
            .and_then(|o| o.get(idx))
            .map(|origin| {
                let p = if origin.path.is_empty() {
                    fallback_path
                } else {
                    origin.path.as_str()
                };
                (p, origin.line_no)
            })
            .unwrap_or((fallback_path, line.line_no));

        let attr_note = attr_cache
            .entry(commit_sha.clone())
            .or_insert_with(|| read_attribution_note(repo, &commit_sha).ok().flatten());
        if let Some(note) = attr_note {
            if let Some(hunk) = note.attribution_for_line(lookup_path, lookup_line) {
                let actor_str = hunk.actor.as_str();
                let added_attr_bytes = actor_str.len().saturating_add(24).saturating_add(
                    hunk.session_id
                        .as_ref()
                        .map_or(0, |s| s.len().saturating_add(30)),
                );
                cumulative_bytes = cumulative_bytes.saturating_add(added_attr_bytes);
                if cumulative_bytes > max_budget_bytes {
                    return Err(format!(
                        "Blame unavailable: provenance enrichment exceeded {} MB budget",
                        max_budget_bytes / (1024 * 1024)
                    )
                    .into());
                }
                line.provenance_actor = Some(actor_str.to_string());
                line.provenance_session_id = hunk.session_id.clone();
            }
        }

        let (status_label, log_index) =
            attest_cache.entry(commit_sha.clone()).or_insert_with(|| {
                let Ok(tree_oid) = resolve_commit_tree_oid(repo, &commit_sha) else {
                    return ("absent".to_string(), None);
                };
                match read_attestation_bundle(repo, &commit_sha) {
                    Ok(Some(bundle)) => {
                        let outcome = verify_attestation_bundle(
                            &bundle,
                            &tree_oid,
                            false,
                            DEFAULT_MAX_TIMESTAMP_SKEW_SECS,
                        );
                        let idx = match &outcome {
                            VerificationOutcome::VerifiedAnchored { log_index, .. } => {
                                Some(*log_index)
                            }
                            _ => None,
                        };
                        (outcome.status_label().to_string(), idx)
                    }
                    Ok(None) => ("absent".to_string(), None),
                    Err(_) => ("invalid".to_string(), None),
                }
            });

        let added_attest_bytes = status_label
            .len()
            .saturating_add(28)
            .saturating_add(if log_index.is_some() { 36 } else { 0 });
        cumulative_bytes = cumulative_bytes.saturating_add(added_attest_bytes);
        if cumulative_bytes > max_budget_bytes {
            return Err(format!(
                "Blame unavailable: provenance enrichment exceeded {} MB budget",
                max_budget_bytes / (1024 * 1024)
            )
            .into());
        }

        line.attestation_status = Some(status_label.clone());
        line.rekor_log_index = *log_index;
    }

    Ok(())
}
