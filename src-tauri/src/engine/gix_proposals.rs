//! In-process `gix` reader for conflict proposals, quarantined merge trees,
//! and conflict stage hydration.
//!
//! Follows the guard/fallback pattern of [`crate::engine::gix_status`]:
//! - Every entry point gates on [`crate::repository_trust::require_git_safe`]
//!   first (untrusted repositories return `Err`, never falling back).
//! - Partial clones (`extensions.partialClone` or any `remote.*.promisor` /
//!   `remote.*.partialCloneFilter`) and repositories `gix::open` rejects return
//!   [`GixOutcome::Fallback`] so callers fall back seamlessly to batched Git
//!   plumbing without triggering lazy fetches.
//! - Read/inspection paths never mutate the working tree, `.git/index`, or the
//!   repository ODB.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use gix::bstr::ByteSlice;
use gix::objs::tree::EntryKind;
use gix::objs::{CommitRef, Find, FindHeader, TreeRefIter};

use crate::diff::conflict_session::ConflictStage;
use crate::engine::git_cli::resolve_git_common_dir;
use crate::engine::land_proposals::{
    branch_proposal_hash, is_full_lowercase_oid, is_valid_proposal_ref, parse_proposal_commit_raw,
    validate_proposal_ref, validate_proposed_path, MergeStageEntry, ProposalListReport,
    ProposalPackage, ProposedFileEntry, MAX_PROPOSAL_FILES, MAX_PROPOSAL_FILE_BYTES,
    PROPOSAL_REF_PREFIX,
};
use crate::ipc_error::CommandError;

/// Maximum directory nesting depth when walking a proposal tree recursively.
const MAX_TREE_DEPTH: usize = 128;

/// Maximum blob size hydrated as UTF-8 text for conflict stage previews.
const MAX_STAGE_HYDRATE_BYTES: usize = 128 * 1024;

/// Outcome of an in-process `gix` read attempt.
#[derive(Debug)]
pub(crate) enum GixOutcome<T> {
    /// Completed in-process via `gix`.
    Ok(T),
    /// Caller should fall back to batched Git plumbing (reason for diagnostics/tests).
    #[cfg_attr(not(test), allow(dead_code))]
    Fallback(&'static str),
}

#[cfg(test)]
thread_local! {
    static FORCE_FALLBACK_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with in-process `gix` proposal reads forced to return
/// [`GixOutcome::Fallback`] on the current thread. Used by parity and
/// fallback-ceiling tests.
#[cfg(test)]
pub(crate) fn with_forced_git_fallback<T>(f: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE_FALLBACK_FOR_TEST.with(|cell| cell.set(self.0));
        }
    }
    let prev = FORCE_FALLBACK_FOR_TEST.with(|cell| cell.replace(true));
    let _reset = Reset(prev);
    f()
}

fn is_forced_fallback() -> bool {
    #[cfg(test)]
    {
        FORCE_FALLBACK_FOR_TEST.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Opens `repo` with `gix::open` after enforcing repository trust and refusing
/// partial clones or promisor remotes so in-process reads never trigger lazy
/// fetches or fail silently on missing promisor objects.
fn open_gix_repo(repo: &Path) -> Result<GixOutcome<gix::Repository>, CommandError> {
    crate::repository_trust::require_git_safe(repo)?;
    if is_forced_fallback() {
        return Ok(GixOutcome::Fallback("forced_test"));
    }
    let Ok(gix_repo) = gix::open(repo) else {
        return Ok(GixOutcome::Fallback("gix_open"));
    };
    if is_partial_clone_or_promisor(&gix_repo) {
        return Ok(GixOutcome::Fallback("partial_clone"));
    }
    Ok(GixOutcome::Ok(gix_repo))
}

fn is_partial_clone_or_promisor(repo: &gix::Repository) -> bool {
    let config = repo.config_snapshot();
    if let Some(val) = config
        .string("extensions.partialClone")
        .or_else(|| config.string("extensions.partialclone"))
    {
        if !val.trim().is_empty() {
            return true;
        }
    }
    if let Some(sections) = config.sections_by_name("remote") {
        for section in sections {
            if let Some(promisor) = section.value("promisor") {
                if gix::config::Boolean::try_from(promisor.as_bstr())
                    .map(|b| b.0)
                    .unwrap_or(false)
                {
                    return true;
                }
            }
            if let Some(filter) = section
                .value("partialCloneFilter")
                .or_else(|| section.value("partialclonefilter"))
            {
                if !filter.trim().is_empty() {
                    return true;
                }
            }
        }
    }
    false
}

fn kind_name(kind: gix::object::Kind) -> &'static str {
    match kind {
        gix::object::Kind::Commit => "commit",
        gix::object::Kind::Tree => "tree",
        gix::object::Kind::Blob => "blob",
        gix::object::Kind::Tag => "tag",
    }
}

fn entry_type_name(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Tree => "tree",
        EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link => "blob",
        EntryKind::Commit => "commit",
    }
}

fn committer_unix_from_commit_bytes(
    commit_bytes: &[u8],
    object_hash: gix::hash::Kind,
) -> Option<i64> {
    let commit = CommitRef::from_bytes(commit_bytes, object_hash).ok()?;
    let sig = commit.committer().ok()?;
    let time = sig.time().ok()?;
    Some(time.seconds)
}

/// Lists proposals under `refs/gitpulse/proposals/` (or for `branch`) in
/// process via `gix` with zero Git subprocess spawns on standard repositories.
pub(crate) fn list_proposals_report(
    repo: &Path,
    branch: Option<&str>,
) -> Result<GixOutcome<ProposalListReport>, CommandError> {
    let prefix = match branch {
        Some(b) => format!("{PROPOSAL_REF_PREFIX}{}/", branch_proposal_hash(b)?),
        None => PROPOSAL_REF_PREFIX.to_string(),
    };
    let gix_repo = match open_gix_repo(repo)? {
        GixOutcome::Ok(r) => r,
        GixOutcome::Fallback(reason) => return Ok(GixOutcome::Fallback(reason)),
    };

    let Ok(refs_platform) = gix_repo.references() else {
        return Ok(GixOutcome::Fallback("references"));
    };
    let Ok(iter) = refs_platform.prefixed(prefix.as_str()) else {
        return Ok(GixOutcome::Fallback("references_prefixed"));
    };

    let mut proposals = Vec::new();
    let mut skipped = 0usize;

    for item in iter {
        let Ok(reference) = item else {
            return Ok(GixOutcome::Fallback("ref_iter"));
        };
        let Ok(ref_name) = reference.name().as_bstr().to_str() else {
            skipped += 1;
            continue;
        };
        let oid = match reference.target() {
            gix::refs::TargetRef::Symbolic(_) => {
                skipped += 1;
                continue;
            }
            gix::refs::TargetRef::Object(oid) => oid.to_owned(),
        };
        let oid_hex = oid.to_hex().to_string();
        if !is_valid_proposal_ref(ref_name) || !is_full_lowercase_oid(&oid_hex) {
            skipped += 1;
            continue;
        }
        let Ok(obj) = gix_repo.find_object(oid) else {
            return Ok(GixOutcome::Fallback("object_read"));
        };
        if obj.kind != gix::object::Kind::Commit {
            skipped += 1;
            continue;
        }
        let Some(committer_unix) =
            committer_unix_from_commit_bytes(&obj.data, gix_repo.object_hash())
        else {
            skipped += 1;
            continue;
        };
        let Ok(raw_commit) = std::str::from_utf8(&obj.data) else {
            skipped += 1;
            continue;
        };
        match parse_proposal_commit_raw(ref_name, &oid_hex, committer_unix, raw_commit) {
            Ok(summary) => proposals.push(summary),
            Err(_) => skipped += 1,
        }
    }

    proposals.sort_by(|a, b| {
        b.committer_unix
            .cmp(&a.committer_unix)
            .then_with(|| a.ref_name.cmp(&b.ref_name))
    });

    Ok(GixOutcome::Ok(ProposalListReport { proposals, skipped }))
}

/// Reads a single proposal package by exact ref name in process via `gix`
/// with zero Git subprocess spawns on standard repositories.
pub(crate) fn read_proposal_by_ref(
    repo: &Path,
    ref_name: &str,
) -> Result<GixOutcome<Option<ProposalPackage>>, CommandError> {
    validate_proposal_ref(ref_name)?;
    let gix_repo = match open_gix_repo(repo)? {
        GixOutcome::Ok(r) => r,
        GixOutcome::Fallback(reason) => return Ok(GixOutcome::Fallback(reason)),
    };

    let reference = match gix_repo.refs.try_find(ref_name) {
        Ok(Some(r)) => r,
        Ok(None) => return Ok(GixOutcome::Ok(None)),
        Err(_) => return Ok(GixOutcome::Fallback("ref_find")),
    };

    let oid = match reference.target {
        gix::refs::Target::Symbolic(target) => {
            return Err(format!(
                "Refusing symbolic proposal ref {ref_name} -> {}",
                target.as_bstr()
            )
            .into());
        }
        gix::refs::Target::Object(oid) => oid,
    };

    let oid_hex = oid.to_hex().to_string();
    if !is_full_lowercase_oid(&oid_hex) {
        return Err(format!("Proposal ref {ref_name} holds invalid OID {oid_hex:?}").into());
    }

    let Ok(commit_obj) = gix_repo.find_object(oid) else {
        return Ok(GixOutcome::Fallback("commit_read"));
    };
    if commit_obj.kind != gix::object::Kind::Commit {
        return Err(format!(
            "Proposal ref {ref_name} targets non-commit object type {:?}",
            kind_name(commit_obj.kind)
        )
        .into());
    }
    let committer_unix = committer_unix_from_commit_bytes(&commit_obj.data, gix_repo.object_hash())
        .ok_or_else(|| format!("Invalid committer timestamp on {ref_name}"))?;
    let raw_commit = std::str::from_utf8(&commit_obj.data)
        .map_err(|e| format!("Invalid UTF-8 in proposal commit {oid_hex}: {e}"))?;
    let summary = parse_proposal_commit_raw(ref_name, &oid_hex, committer_unix, raw_commit)?;

    let Ok(root_tree_oid) = gix::ObjectId::from_hex(summary.tree_oid.as_bytes()) else {
        return Err(format!("Proposal commit {oid_hex} missing valid tree").into());
    };

    let mut files = Vec::new();
    match walk_proposal_tree(
        &gix_repo,
        root_tree_oid,
        &summary.tree_oid,
        "",
        0,
        &mut files,
    )? {
        GixOutcome::Ok(()) => Ok(GixOutcome::Ok(Some(ProposalPackage { summary, files }))),
        GixOutcome::Fallback(reason) => Ok(GixOutcome::Fallback(reason)),
    }
}

fn walk_proposal_tree(
    gix_repo: &gix::Repository,
    tree_oid: gix::ObjectId,
    root_tree_oid_hex: &str,
    prefix: &str,
    depth: usize,
    files: &mut Vec<ProposedFileEntry>,
) -> Result<GixOutcome<()>, CommandError> {
    if depth > MAX_TREE_DEPTH {
        return Err(format!(
            "Proposal tree {root_tree_oid_hex} exceeds maximum directory nesting depth"
        )
        .into());
    }
    let Ok(tree_obj) = gix_repo.find_object(tree_oid) else {
        return Ok(GixOutcome::Fallback("tree_read"));
    };
    if tree_obj.kind != gix::object::Kind::Tree {
        return Err(format!(
            "Failed reading proposal tree {root_tree_oid_hex}: object {} is not a tree",
            tree_oid.to_hex()
        )
        .into());
    }

    let object_hash = gix_repo.object_hash();
    for entry_res in TreeRefIter::from_bytes(&tree_obj.data, object_hash) {
        let Ok(entry) = entry_res else {
            return Err("Malformed tree entry in proposal tree".into());
        };
        let name = entry
            .filename
            .to_str()
            .map_err(|e| format!("Invalid UTF-8 in proposal file path: {e}"))?;
        let full_path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}{name}")
        };
        let entry_kind = entry.mode.kind();
        if entry_kind == EntryKind::Tree {
            let sub_prefix = format!("{full_path}/");
            match walk_proposal_tree(
                gix_repo,
                entry.oid.to_owned(),
                root_tree_oid_hex,
                &sub_prefix,
                depth + 1,
                files,
            )? {
                GixOutcome::Ok(()) => continue,
                GixOutcome::Fallback(reason) => return Ok(GixOutcome::Fallback(reason)),
            }
        }

        if files.len() >= MAX_PROPOSAL_FILES {
            return Err(format!(
                "Proposal tree {root_tree_oid_hex} exceeds maximum file count ({MAX_PROPOSAL_FILES})"
            )
            .into());
        }

        let obj_type = entry_type_name(entry_kind);
        let blob_oid_hex = entry.oid.to_hex().to_string();
        if obj_type != "blob" || !is_full_lowercase_oid(&blob_oid_hex) {
            return Err(format!(
                "Invalid proposal tree entry for {full_path:?}: type={obj_type:?}, oid={blob_oid_hex:?}"
            )
            .into());
        }
        validate_proposed_path(&full_path)?;

        let entry_oid = entry.oid.to_owned();
        let Ok(header) = gix_repo.find_header(entry_oid) else {
            return Ok(GixOutcome::Fallback("blob_header"));
        };
        if header.kind() != gix::object::Kind::Blob {
            return Err(format!(
                "Invalid proposal tree entry for {full_path:?}: type={:?}, oid={blob_oid_hex:?}",
                kind_name(header.kind())
            )
            .into());
        }
        if header.size() > MAX_PROPOSAL_FILE_BYTES as u64 {
            return Err(format!(
                "Proposal blob {blob_oid_hex} ({full_path}) exceeds {MAX_PROPOSAL_FILE_BYTES} bytes"
            )
            .into());
        }

        let Ok(blob_obj) = gix_repo.find_object(entry_oid) else {
            return Ok(GixOutcome::Fallback("blob_read"));
        };
        let mode = format!("{:06o}", entry.mode.value());
        files.push(ProposedFileEntry {
            path: full_path,
            mode,
            blob_oid: blob_oid_hex,
            bytes: blob_obj.detach().data,
        });
    }

    Ok(GixOutcome::Ok(()))
}

/// Result entry for a path lookup in a quarantined merge tree:
/// `(optional file mode, optional blob bytes)`.
pub(crate) type QuarantinedTreeBlob = (Option<String>, Option<Vec<u8>>);

/// Reads conflicted blob entries from `merged_tree_oid` inside a temporary
/// [`gix::odb::Store`] pointed at `quarantine_dir` with the repository's own
/// `objects` directory wired as its alternate.
///
/// Only writes `<quarantine_dir>/info/alternates` inside the ephemeral
/// quarantine directory (which is deleted when `ObjectQuarantine` drops) and
/// never mutates the repository ODB.
pub(crate) fn read_quarantined_tree_blobs(
    repo: &Path,
    quarantine_dir: &Path,
    merged_tree_oid: &str,
    paths: &[String],
) -> Result<GixOutcome<Vec<QuarantinedTreeBlob>>, CommandError> {
    if paths.is_empty() {
        return Ok(GixOutcome::Ok(Vec::new()));
    }
    let gix_repo = match open_gix_repo(repo)? {
        GixOutcome::Ok(r) => r,
        GixOutcome::Fallback(reason) => return Ok(GixOutcome::Fallback(reason)),
    };
    let object_hash = gix_repo.object_hash();
    let Ok(root_tree_oid) = gix::ObjectId::from_hex(merged_tree_oid.as_bytes()) else {
        return Err(format!("merge-tree returned invalid tree OID {merged_tree_oid:?}").into());
    };

    let objects_dir = resolve_git_common_dir(repo)?.join("objects");
    if !objects_dir.is_absolute() || !objects_dir.is_dir() {
        return Ok(GixOutcome::Fallback("alternates_dir"));
    }
    let Some(objects_str) = objects_dir.to_str() else {
        return Ok(GixOutcome::Fallback("alternates_non_utf8"));
    };
    if objects_str.contains('\n')
        || objects_str.contains('\r')
        || objects_str.starts_with('#')
        || objects_str.starts_with('"')
    {
        return Ok(GixOutcome::Fallback("alternates_special_chars"));
    }

    let info_dir = quarantine_dir.join("info");
    if fs::create_dir_all(&info_dir).is_err() {
        return Ok(GixOutcome::Fallback("quarantine_info_dir"));
    }
    let alternates_file = info_dir.join("alternates");
    if fs::write(&alternates_file, format!("{objects_str}\n")).is_err() {
        return Ok(GixOutcome::Fallback("quarantine_alternates_write"));
    }

    let store = match gix::odb::Store::at_opts(
        quarantine_dir.to_path_buf(),
        object_hash,
        &mut std::iter::empty(),
        Default::default(),
    ) {
        Ok(s) => Arc::new(s),
        Err(_) => {
            let _ = fs::remove_file(&alternates_file);
            return Ok(GixOutcome::Fallback("quarantine_odb_open"));
        }
    };
    let handle = store.to_handle_arc();

    let mut out = Vec::with_capacity(paths.len());
    let mut tree_buf = Vec::new();
    let mut blob_buf = Vec::new();

    for rel_path in paths {
        match lookup_path_in_odb_tree(
            &handle,
            object_hash,
            root_tree_oid,
            rel_path,
            &mut tree_buf,
            &mut blob_buf,
        )? {
            GixOutcome::Ok(pair) => out.push(pair),
            GixOutcome::Fallback(reason) => {
                let _ = fs::remove_file(&alternates_file);
                return Ok(GixOutcome::Fallback(reason));
            }
        }
    }

    Ok(GixOutcome::Ok(out))
}

fn lookup_path_in_odb_tree(
    handle: &(impl Find + FindHeader),
    object_hash: gix::hash::Kind,
    root_tree_oid: gix::ObjectId,
    rel_path: &str,
    tree_buf: &mut Vec<u8>,
    blob_buf: &mut Vec<u8>,
) -> Result<GixOutcome<QuarantinedTreeBlob>, CommandError> {
    let components: Vec<&str> = rel_path.split('/').filter(|c| !c.is_empty()).collect();
    if components.is_empty() {
        return Ok(GixOutcome::Ok((None, None)));
    }

    let mut current_tree_oid = root_tree_oid;
    for (idx, component) in components.iter().enumerate() {
        tree_buf.clear();
        let data = match handle.try_find(&current_tree_oid, tree_buf) {
            Ok(Some(d)) => d,
            Ok(None) | Err(_) => return Ok(GixOutcome::Fallback("quarantine_tree_find")),
        };
        if data.kind != gix::object::Kind::Tree {
            return Ok(GixOutcome::Ok((None, None)));
        }

        let mut matched: Option<(gix::objs::tree::EntryMode, gix::ObjectId)> = None;
        for entry_res in TreeRefIter::from_bytes(data.data, object_hash) {
            let Ok(entry) = entry_res else {
                return Ok(GixOutcome::Fallback("quarantine_tree_parse"));
            };
            if entry.filename == component.as_bytes() {
                matched = Some((entry.mode, entry.oid.to_owned()));
                break;
            }
        }

        let Some((mode, oid)) = matched else {
            return Ok(GixOutcome::Ok((None, None)));
        };

        let is_last = idx + 1 == components.len();
        if !is_last {
            if mode.kind() != EntryKind::Tree {
                return Ok(GixOutcome::Ok((None, None)));
            }
            current_tree_oid = oid;
            continue;
        }

        let mode_str = format!("{:06o}", mode.value());
        let obj_type = entry_type_name(mode.kind());
        if obj_type != "blob" {
            return Ok(GixOutcome::Ok((Some(mode_str), None)));
        }

        let header = match handle.try_header(&oid) {
            Ok(Some(h)) => h,
            Ok(None) | Err(_) => return Ok(GixOutcome::Fallback("quarantine_blob_header")),
        };
        if header.kind != gix::object::Kind::Blob {
            return Ok(GixOutcome::Ok((Some(mode_str), None)));
        }
        if header.size > MAX_PROPOSAL_FILE_BYTES as u64 {
            return Err(format!(
                "Merged conflict blob for {rel_path} exceeds {MAX_PROPOSAL_FILE_BYTES} bytes"
            )
            .into());
        }

        blob_buf.clear();
        let blob_data = match handle.try_find(&oid, blob_buf) {
            Ok(Some(d)) => d,
            Ok(None) | Err(_) => return Ok(GixOutcome::Fallback("quarantine_blob_find")),
        };
        return Ok(GixOutcome::Ok((
            Some(mode_str),
            Some(blob_data.data.to_vec()),
        )));
    }

    Ok(GixOutcome::Ok((None, None)))
}

/// Hydrates conflict stage metadata and UTF-8 previews (`<= 128 KiB`) for a
/// batch of conflicted files in a single `gix::open` with zero Git spawns.
pub(crate) fn hydrate_conflict_stages_batch(
    repo: &Path,
    all_raw_stages: &[&[MergeStageEntry]],
) -> Result<GixOutcome<Vec<Vec<ConflictStage>>>, CommandError> {
    if all_raw_stages.is_empty() {
        return Ok(GixOutcome::Ok(Vec::new()));
    }
    let gix_repo = match open_gix_repo(repo)? {
        GixOutcome::Ok(r) => r,
        GixOutcome::Fallback(reason) => return Ok(GixOutcome::Fallback(reason)),
    };

    let mut result = Vec::with_capacity(all_raw_stages.len());
    for raw_stages in all_raw_stages {
        let mut stages = Vec::with_capacity(raw_stages.len());
        for entry in *raw_stages {
            let mut stage = ConflictStage {
                stage: entry.stage,
                mode: entry.mode.clone(),
                oid: entry.oid.clone(),
                size: 0,
                text: None,
            };
            if stage.mode != "160000" {
                let Ok(oid) = gix::ObjectId::from_hex(stage.oid.as_bytes()) else {
                    return Ok(GixOutcome::Fallback("stage_oid_parse"));
                };
                let Ok(header) = gix_repo.find_header(oid) else {
                    return Ok(GixOutcome::Fallback("stage_header"));
                };
                stage.size = header.size();
                if stage.size <= MAX_STAGE_HYDRATE_BYTES as u64 {
                    let Ok(obj) = gix_repo.find_object(oid) else {
                        return Ok(GixOutcome::Fallback("stage_blob"));
                    };
                    if obj.kind != gix::object::Kind::Blob {
                        return Ok(GixOutcome::Fallback("stage_not_blob"));
                    }
                    if !obj.data.contains(&0) {
                        stage.text = std::str::from_utf8(&obj.data).ok().map(str::to_string);
                    }
                }
            }
            stages.push(stage);
        }
        result.push(stages);
    }

    Ok(GixOutcome::Ok(result))
}

/// Checks whether `core.autocrlf` is enabled (`true` or `input`) in the
/// repository's effective Git config without spawning a Git subprocess.
pub(crate) fn repo_autocrlf_enabled(repo: &Path) -> Result<GixOutcome<bool>, CommandError> {
    let gix_repo = match open_gix_repo(repo)? {
        GixOutcome::Ok(r) => r,
        GixOutcome::Fallback(reason) => return Ok(GixOutcome::Fallback(reason)),
    };
    let config = gix_repo.config_snapshot();
    let enabled = match config.string("core.autocrlf") {
        None => false,
        Some(raw) => {
            let lower = raw.to_str_lossy().trim().to_ascii_lowercase();
            !matches!(lower.as_str(), "" | "false" | "no" | "off" | "0")
        }
    };
    Ok(GixOutcome::Ok(enabled))
}

/// Checks whether a private temporary index file contains any unmerged
/// (stage != 0) entries in process via `gix::index::File::at`.
pub(crate) fn private_index_has_unmerged(
    repo: &Path,
    index_path: &Path,
) -> Result<GixOutcome<bool>, CommandError> {
    let gix_repo = match open_gix_repo(repo)? {
        GixOutcome::Ok(r) => r,
        GixOutcome::Fallback(reason) => return Ok(GixOutcome::Fallback(reason)),
    };
    let Ok(index) =
        gix::index::File::at(index_path, gix_repo.object_hash(), true, Default::default())
    else {
        return Ok(GixOutcome::Fallback("private_index_open"));
    };
    let has_unmerged = index
        .entries()
        .iter()
        .any(|entry| entry.stage() != gix::index::entry::Stage::Unconflicted);
    Ok(GixOutcome::Ok(has_unmerged))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_text;
    use crate::engine::land_proposals::{
        create_proposal, list_proposals_report as lp_list, read_proposal_by_ref as lp_read,
        CreateProposalRequest, ProposedFileInput,
    };

    fn init_repo_with_proposal() -> (tempfile::TempDir, std::path::PathBuf, String) {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        crate::test_support::trust_repo(&repo);

        fs::write(repo.join("f.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "f.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "base"]);

        crate::test_support::git_in(&repo, &["checkout", "-b", "feat"]);
        fs::write(repo.join("f.txt"), "theirs\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "f.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "feat"]);
        let feat = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(&repo, &["checkout", "main"]);
        fs::write(repo.join("f.txt"), "ours\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "f.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "ours"]);
        let tip = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: tip,
                source_commit_oid: feat,
                resolver: "test".to_string(),
                requested_by: "tester".to_string(),
                files: vec![ProposedFileInput {
                    path: "f.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"resolved\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .unwrap();
        (dir, repo, summary.ref_name)
    }

    #[test]
    fn partial_clone_and_promisor_remote_trigger_fallback_and_still_succeed() {
        let (_dir, repo, ref_name) = init_repo_with_proposal();

        // Standard local repo uses gix in-process.
        assert!(matches!(
            list_proposals_report(&repo, None).unwrap(),
            GixOutcome::Ok(_)
        ));
        assert!(matches!(
            read_proposal_by_ref(&repo, &ref_name).unwrap(),
            GixOutcome::Ok(Some(_))
        ));

        // Promisor remote triggers Fallback, and land_proposals falls back seamlessly.
        crate::test_support::git_in(&repo, &["config", "remote.origin.promisor", "true"]);
        assert!(matches!(
            list_proposals_report(&repo, None).unwrap(),
            GixOutcome::Fallback("partial_clone")
        ));
        assert!(matches!(
            read_proposal_by_ref(&repo, &ref_name).unwrap(),
            GixOutcome::Fallback("partial_clone")
        ));
        assert_eq!(lp_list(&repo, None).unwrap().proposals.len(), 1);
        assert!(lp_read(&repo, &ref_name).unwrap().is_some());

        // Clear promisor, set extensions.partialClone (with format version 1).
        crate::test_support::git_in(&repo, &["config", "--unset", "remote.origin.promisor"]);
        crate::test_support::git_in(&repo, &["config", "core.repositoryFormatVersion", "1"]);
        crate::test_support::git_in(&repo, &["config", "extensions.partialClone", "origin"]);
        assert!(matches!(
            list_proposals_report(&repo, None).unwrap(),
            GixOutcome::Fallback(_)
        ));
        assert_eq!(lp_list(&repo, None).unwrap().proposals.len(), 1);
        assert!(lp_read(&repo, &ref_name).unwrap().is_some());
    }
}
