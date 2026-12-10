//! Export a lane to a bundle, import a bundle into quarantine, review it, and
//! the human's decision. All git work goes through the repository's own runner
//! ([`crate::engine::git_cli`]) with hooks switched off; the judgement lives in
//! [`super::risk`].

use super::require_gate;
use super::risk::{self, AddedLine, ChangedEntry, RiskFlag, ScriptsChange, SecretScan, Severity};
use crate::engine::git_cli::{
    git_bytes_capped, git_text, git_text_capped, git_with_stdin, validate_repo,
};
use crate::engine::git_writer::{repo_mutation_lock, validate_oid_or_revision, validate_ref_name};
use crate::engine::process::Incomplete;
use crate::ipc_error::CommandError;
use crate::ledger::{self, ActorKind, Draft, Outcome};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The manifest format this build writes and the only one it reads.
pub const FORMAT_VERSION: u32 = 1;

/// The largest bundle an import will look at, by default.
pub const MAX_BUNDLE_BYTES: u64 = 256 * 1024 * 1024;

/// A manifest larger than this is not one.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// How much of the change list is read.
const RAW_CAP: usize = 4 * 1024 * 1024;
/// How much of the patch is read, for the secret scan and the diff both.
const PATCH_CAP: usize = 16 * 1024 * 1024;
/// How much of the patch is handed to the UI.
const DISPLAY_DIFF_BYTES: usize = 512 * 1024;
/// How many changed files are listed to the UI (the risk list covers them all).
const LISTED_FILES: usize = 500;
/// Symlink targets read per review; a link past this is reported unreadable.
const MAX_SYMLINK_READS: usize = 64;
/// `package.json` files compared per review.
const MAX_PACKAGE_COMPARES: usize = 32;
/// A blob read for a symlink target or a `package.json`.
const BLOB_CAP: usize = 1024 * 1024;
const SYMLINK_CAP: usize = 4096;
/// Quarantine refs listed.
const MAX_LISTED_REFS: usize = 1000;

const QUARANTINE: &str = "refs/gitpulse/quarantine/";
const BASE_REFS: &str = "refs/gitpulse/quarantine-base/";
const META_REFS: &str = "refs/gitpulse/quarantine-meta/";

#[cfg(windows)]
const NO_HOOKS: &str = "core.hooksPath=NUL";
#[cfg(not(windows))]
const NO_HOOKS: &str = "core.hooksPath=/dev/null";

static ID_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub format_version: u32,
    pub source_repo_fingerprint: String,
    pub lane: String,
    pub base_oid: String,
    pub tip_oid: String,
    pub created_at: String,
    pub files_changed: u32,
    /// Set when a remote runner branch diverged (amended or rebased) from the
    /// session's starting commit and was recovered against a local merge base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diverged_from_head: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExportResult {
    pub bundle_path: String,
    pub manifest_path: String,
    pub manifest: SnapshotManifest,
}

#[derive(Clone, Debug, Serialize)]
pub struct QuarantineEntry {
    pub id: String,
    pub lane: String,
    pub quarantine_ref: String,
    pub tip_oid: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReviewedFile {
    pub path: String,
    pub status: String,
    pub old_mode: String,
    pub new_mode: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SnapshotReview {
    pub id: String,
    pub lane: String,
    pub quarantine_ref: String,
    pub manifest: SnapshotManifest,
    pub merge_base: String,
    pub files: Vec<ReviewedFile>,
    pub files_total: usize,
    pub files_truncated: bool,
    /// Most severe first.
    pub risks: Vec<RiskFlag>,
    pub highest_severity: Option<Severity>,
    pub secrets: SecretScan,
    pub diff: String,
    pub diff_truncated: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct AcceptOutcome {
    pub branch: String,
    pub before_oid: Option<String>,
    pub after_oid: String,
    pub created: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct ImportOptions {
    pub max_bundle_bytes: u64,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            max_bundle_bytes: MAX_BUNDLE_BYTES,
        }
    }
}

/// What is kept beside the quarantined tip, in a blob a ref points at.
#[derive(Serialize, Deserialize)]
struct Meta {
    manifest: SnapshotManifest,
}

pub(crate) fn hardened<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut all = vec![
        "-c",
        NO_HOOKS,
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=0",
    ];
    all.extend_from_slice(args);
    all
}

pub(crate) fn git_out(repo: &Path, args: &[&str]) -> Result<String, CommandError> {
    git_text(repo, &hardened(args))
}

pub(crate) fn is_hex_oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_zero(oid: &str) -> bool {
    oid.bytes().all(|b| b == b'0')
}

pub(crate) fn valid_id(id: &str) -> bool {
    let Some((head, tail)) = id.split_once('-') else {
        return false;
    };
    let hex = |s: &str, max: usize| {
        !s.is_empty() && s.len() <= max && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    hex(head, 16) && hex(tail, 20)
}

pub(crate) fn validate_lane(repo: &Path, lane: &str) -> Result<(), CommandError> {
    validate_ref_name(lane)?;
    git_out(repo, &["check-ref-format", &format!("refs/heads/{lane}")])
        .map_err(|_| CommandError::from(format!("'{lane}' is not a valid branch name")))?;
    Ok(())
}

fn manifest_path_for(bundle: &Path) -> PathBuf {
    let mut name = bundle.as_os_str().to_os_string();
    name.push(".manifest.json");
    PathBuf::from(name)
}

fn short(oid: &str) -> &str {
    &oid[..oid.len().min(12)]
}

// ---------------------------------------------------------------- the change

struct RawEntry {
    old_mode: String,
    new_mode: String,
    old_oid: String,
    new_oid: String,
    status: char,
    path: String,
}

/// `git diff --raw -z --no-abbrev` output: `:<old> <new> <old oid> <new oid> <status>\0<path>\0`.
fn parse_raw(text: &str) -> Vec<RawEntry> {
    let mut entries = Vec::new();
    let mut tokens = text.split('\0');
    while let Some(meta) = tokens.next() {
        let Some(meta) = meta.strip_prefix(':') else {
            continue;
        };
        let Some(path) = tokens.next() else {
            break;
        };
        let mut fields = meta.split(' ');
        let (Some(old_mode), Some(new_mode), Some(old_oid), Some(new_oid), Some(status)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        entries.push(RawEntry {
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            old_oid: old_oid.to_string(),
            new_oid: new_oid.to_string(),
            status: status.chars().next().unwrap_or('M'),
            path: path.to_string(),
        });
    }
    entries
}

struct Added {
    path: String,
    line: u32,
    text: String,
}

/// What a unified patch adds, read for the secret scan.
struct PatchLines {
    /// The added lines, with their new-file line numbers.
    added: Vec<Added>,
    /// Sections whose content is binary (not text, so not scanned).
    binary: usize,
    /// Added lines no `+++` header tied to a path: their content was read, but
    /// the scan cannot say where it is, so the scan is not complete.
    unattributed: usize,
    /// One per `diff --git` section.
    sections: usize,
    /// Every path a `+++` header named.
    paths: std::collections::BTreeSet<String>,
}

/// Undoes git's C-style quoting of a path (`quote_c_style`): the quotes, the
/// backslash escapes and the octal bytes. `None` when `quoted` is not one
/// well-formed quoted string.
fn unquote_c(quoted: &str) -> Option<String> {
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    let mut bytes = Vec::with_capacity(inner.len());
    let mut chars = inner.bytes();
    while let Some(byte) = chars.next() {
        match byte {
            b'"' => return None,
            b'\\' => {}
            _ => {
                bytes.push(byte);
                continue;
            }
        }
        let escape = chars.next()?;
        bytes.push(match escape {
            b'a' => 0x07,
            b'b' => 0x08,
            b't' => b'\t',
            b'n' => b'\n',
            b'v' => 0x0b,
            b'f' => 0x0c,
            b'r' => b'\r',
            b'"' => b'"',
            b'\\' => b'\\',
            b'0'..=b'3' => {
                let (high, low) = (chars.next()?, chars.next()?);
                if !matches!(high, b'0'..=b'7') || !matches!(low, b'0'..=b'7') {
                    return None;
                }
                (escape - b'0') * 64 + (high - b'0') * 8 + (low - b'0')
            }
            _ => return None,
        });
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The new path a `+++ ` header names, with the `b/` prefix the review asks
/// git for. `None` for `/dev/null` (a deleted file) and for a header this does
/// not understand.
fn new_path(header: &str) -> Option<String> {
    let rest = header.strip_prefix("+++ ")?;
    // A name with a space ends in one tab; one with a tab is quoted.
    let rest = rest.strip_suffix('\t').unwrap_or(rest);
    let name = if rest.starts_with('"') {
        unquote_c(rest)?
    } else {
        rest.to_string()
    };
    name.strip_prefix("b/").map(str::to_string)
}

/// The lines a unified patch adds, read as `git diff --src-prefix=a/
/// --dst-prefix=b/` prints them.
fn added_lines(patch: &str) -> PatchLines {
    let mut out = PatchLines {
        added: Vec::new(),
        binary: 0,
        unattributed: 0,
        sections: 0,
        paths: std::collections::BTreeSet::new(),
    };
    let mut path: Option<String> = None;
    let mut in_hunk = false;
    let mut new_line = 0u32;
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            out.sections += 1;
            path = None;
            in_hunk = false;
        } else if !in_hunk && line.starts_with("+++ ") {
            path = new_path(line);
            if let Some(path) = &path {
                out.paths.insert(path.clone());
            }
        } else if !in_hunk
            && (line.starts_with("Binary files ") || line.starts_with("GIT binary patch"))
        {
            out.binary += 1;
        } else if line.starts_with("@@") {
            in_hunk = true;
            new_line = line
                .split(" +")
                .nth(1)
                .and_then(|rest| rest.split([',', ' ']).next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        } else if in_hunk {
            if let Some(text) = line.strip_prefix('+') {
                match &path {
                    Some(path) => out.added.push(Added {
                        path: path.clone(),
                        line: new_line,
                        text: text.to_string(),
                    }),
                    None => out.unattributed += 1,
                }
                new_line = new_line.saturating_add(1);
            } else if line.starts_with(' ') {
                new_line = new_line.saturating_add(1);
            }
        }
    }
    out
}

/// The blob of an empty file, which a patch shows with no `+++` header.
fn is_empty_blob(oid: &str) -> bool {
    oid == "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        || oid == "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813"
}

/// Changed text the patch should have shown and did not: regular files whose
/// content changed to something non-empty, with no `+++` header for them, less
/// the binary sections that explain some. Nonzero means content went unread.
fn unshown_changes(raw: &[RawEntry], lines: &PatchLines) -> usize {
    let missing = raw
        .iter()
        .filter(|e| {
            e.status != 'D'
                && matches!(e.new_mode.as_str(), "100644" | "100755")
                && e.old_oid != e.new_oid
                && !is_empty_blob(&e.new_oid)
                && !lines.paths.contains(&e.path)
        })
        .count();
    missing.saturating_sub(lines.binary)
}

fn scripts_of(repo: &Path, oid: &str) -> Result<serde_json::Value, ()> {
    if is_zero(oid) {
        return Ok(serde_json::Value::Null);
    }
    let (bytes, incomplete) =
        git_bytes_capped(repo, &hardened(&["cat-file", "blob", oid]), BLOB_CAP).map_err(|_| ())?;
    if incomplete.is_some() {
        return Err(());
    }
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| ())?;
    Ok(parsed
        .get("scripts")
        .cloned()
        .unwrap_or(serde_json::Value::Null))
}

fn symlink_target(repo: &Path, oid: &str) -> Option<String> {
    let (bytes, incomplete) =
        git_bytes_capped(repo, &hardened(&["cat-file", "blob", oid]), SYMLINK_CAP).ok()?;
    if incomplete.is_some() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn range(base: &str, tip: &str) -> String {
    format!("{base}...{tip}")
}

fn raw_change(repo: &Path, base: &str, tip: &str) -> Result<(Vec<RawEntry>, bool), CommandError> {
    let span = range(base, tip);
    let (bytes, incomplete) = git_bytes_capped(
        repo,
        &hardened(&[
            "diff",
            "--raw",
            "-z",
            "--no-renames",
            "--no-abbrev",
            "--submodule=short",
            &span,
            "--",
        ]),
        RAW_CAP,
    )?;
    Ok((
        parse_raw(&String::from_utf8_lossy(&bytes)),
        incomplete.is_some(),
    ))
}

// -------------------------------------------------------------------- export

/// Cuts the local branch `lane` into a bundle at `output`, relative to `base`,
/// with the manifest beside it (`<output>.manifest.json`). Refuses to overwrite
/// either file.
pub fn export(
    repo_path: &str,
    lane: &str,
    base: &str,
    output: &Path,
) -> Result<ExportResult, CommandError> {
    require_gate()?;
    let repo = validate_repo(repo_path)?;
    validate_lane(&repo, lane)?;
    validate_oid_or_revision(base)?;
    if !output.is_absolute() {
        return Err("The bundle path must be absolute".into());
    }
    let manifest_path = manifest_path_for(output);
    if std::fs::symlink_metadata(output).is_ok()
        || std::fs::symlink_metadata(&manifest_path).is_ok()
    {
        return Err(format!("Refusing to overwrite {} or its manifest", output.display()).into());
    }
    if !output.parent().is_some_and(Path::is_dir) {
        return Err("The bundle's folder does not exist".into());
    }
    let output_text = output.to_str().ok_or("The bundle path is not UTF-8")?;

    let tip = git_out(
        &repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{lane}^{{commit}}"),
        ],
    )
    .map_err(|_| CommandError::from(format!("There is no local branch '{lane}'")))?
    .trim()
    .to_string();
    let base_oid = git_out(
        &repo,
        &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
    )
    .map_err(|_| CommandError::from(format!("'{base}' is not a commit in this repository")))?
    .trim()
    .to_string();
    if tip == base_oid {
        return Err("The lane is at the base: there is nothing to export".into());
    }
    let merge_base = git_out(&repo, &["merge-base", &base_oid, &tip])
        .map_err(|_| CommandError::from("The base and the lane share no history"))?;
    if merge_base.trim() != base_oid {
        return Err("The base must be an ancestor of the lane's tip".into());
    }

    let (entries, truncated) = raw_change(&repo, &base_oid, &tip)?;
    if truncated {
        return Err("The change is too large to list for a manifest".into());
    }
    let roots = git_out(&repo, &["rev-list", "--max-parents=0", &tip])?;
    let mut roots: Vec<&str> = roots.lines().collect();
    roots.sort_unstable();
    let manifest = SnapshotManifest {
        format_version: FORMAT_VERSION,
        source_repo_fingerprint: roots.first().copied().unwrap_or_default().to_string(),
        lane: lane.to_string(),
        base_oid: base_oid.clone(),
        tip_oid: tip.clone(),
        created_at: ledger::ids::iso8601_utc(ledger::ids::now_millis()),
        files_changed: u32::try_from(entries.len()).unwrap_or(u32::MAX),
        diverged_from_head: None,
    };

    git_out(
        &repo,
        &[
            "bundle",
            "create",
            output_text,
            &format!("refs/heads/{lane}"),
            &format!("^{base_oid}"),
        ],
    )?;
    let written = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| CommandError::from(e.to_string()))
        .and_then(|json| {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&manifest_path)
                .and_then(|mut file| file.write_all(&json))
                .map_err(|e| CommandError::from(format!("Could not write the manifest: {e}")))
        });
    if let Err(error) = written {
        let _ = std::fs::remove_file(output);
        return Err(error);
    }
    record_decision(
        &repo,
        "snapshot.export",
        &format!("refs/heads/{lane}"),
        Outcome::Ok,
        Some(&base_oid),
        Some(&tip),
        serde_json::json!({ "bundle": output_text, "files_changed": manifest.files_changed }),
    );
    Ok(ExportResult {
        bundle_path: output_text.to_string(),
        manifest_path: manifest_path.to_string_lossy().into_owned(),
        manifest,
    })
}

// -------------------------------------------------------------------- import

fn read_manifest(bundle: &Path) -> Result<SnapshotManifest, CommandError> {
    let path = manifest_path_for(bundle);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| {
        CommandError::from(format!(
            "The manifest {} is missing: a snapshot is a bundle and its manifest together",
            path.display()
        ))
    })?;
    if !meta.is_file() || meta.len() > MAX_MANIFEST_BYTES {
        return Err("The manifest is not a regular file of a sensible size".into());
    }
    let bytes = std::fs::read(&path)
        .map_err(|e| CommandError::from(format!("Cannot read the manifest: {e}")))?;
    let manifest: SnapshotManifest = serde_json::from_slice(&bytes)
        .map_err(|e| CommandError::from(format!("The manifest is not valid: {e}")))?;
    if manifest.format_version != FORMAT_VERSION {
        return Err(format!(
            "Unsupported snapshot format version {} (this build reads {FORMAT_VERSION})",
            manifest.format_version
        )
        .into());
    }
    if !is_hex_oid(&manifest.tip_oid) || !is_hex_oid(&manifest.base_oid) {
        return Err("The manifest's base or tip is not an object id".into());
    }
    Ok(manifest)
}

fn quarantine_ref(id: &str, lane: &str) -> String {
    format!("{QUARANTINE}{id}/{lane}")
}

fn new_id(tip: &str) -> String {
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed) % 1000;
    format!(
        "{}-{:x}",
        short(tip),
        ledger::ids::now_millis().saturating_mul(1000) + seq
    )
}

fn transaction(repo: &Path, commands: &[String]) -> Result<(), CommandError> {
    let mut input = String::from("start\n");
    for command in commands {
        input.push_str(command);
        input.push('\n');
    }
    input.push_str("prepare\ncommit\n");
    git_with_stdin(
        repo,
        &hardened(&["update-ref", "--stdin"]),
        input.as_bytes(),
    )
    .map(|_| ())
}

/// Verifies `bundle`, fetches it into `refs/gitpulse/quarantine/<id>/<lane>`,
/// and returns its review. Nothing is checked out and no branch is touched.
pub fn import(
    repo_path: &str,
    bundle: &Path,
    options: ImportOptions,
) -> Result<SnapshotReview, CommandError> {
    require_gate()?;
    import_ungated(repo_path, bundle, options)
}

/// Internal quarantine import entry point for callers that already enforced
/// their own feature gate (such as `runner::service::RunnerService::bring_back`).
/// Runs the full bundle verification, `fsckObjects`, base reachability check,
/// atomic quarantine ref writes, ledger recording, and inbound secret/risk review.
pub(crate) fn import_ungated(
    repo_path: &str,
    bundle: &Path,
    options: ImportOptions,
) -> Result<SnapshotReview, CommandError> {
    let repo = validate_repo(repo_path)?;
    if !bundle.is_absolute() {
        return Err("The bundle path must be absolute".into());
    }
    let meta = std::fs::symlink_metadata(bundle)
        .map_err(|e| CommandError::from(format!("Cannot read the bundle: {e}")))?;
    if !meta.is_file() {
        return Err("The bundle must be a regular file (not a link or a folder)".into());
    }
    if meta.len() == 0 {
        return Err("The bundle is empty".into());
    }
    if meta.len() > options.max_bundle_bytes {
        return Err(format!(
            "The bundle is {} bytes, over the {} byte limit for an import",
            meta.len(),
            options.max_bundle_bytes
        )
        .into());
    }
    let bundle_text = bundle.to_str().ok_or("The bundle path is not UTF-8")?;
    let manifest = read_manifest(bundle)?;
    validate_lane(&repo, &manifest.lane)?;

    git_out(&repo, &["bundle", "verify", bundle_text]).map_err(|error| {
        let detail = error.message().to_string();
        if detail.contains("prerequisite") {
            CommandError::from(format!(
                "The bundle needs commits this repository does not have, so it was refused: {detail}"
            ))
        } else {
            CommandError::from(format!("The bundle did not verify: {detail}"))
        }
    })?;

    let heads = git_out(&repo, &["bundle", "list-heads", bundle_text])?;
    let heads: Vec<(&str, &str)> = heads
        .lines()
        .filter_map(|line| line.split_once(' '))
        .collect();
    let expected = format!("refs/heads/{}", manifest.lane);
    match heads.as_slice() {
        [(oid, name)] if *name == expected && *oid == manifest.tip_oid => {}
        [(_, name)] if *name == expected => {
            return Err("The manifest's tip is not the bundle's tip".into())
        }
        _ => return Err("The bundle must carry exactly the one branch its manifest names".into()),
    }
    git_out(
        &repo,
        &[
            "cat-file",
            "-e",
            &format!("{}^{{commit}}", manifest.base_oid),
        ],
    )
    .map_err(|_| {
        CommandError::from(
            "The snapshot's base commit is not in this repository, so it was refused",
        )
    })?;
    // The review is a diff from the base, so the base must be something the
    // person already has, not something a snapshot put here. A commit that is
    // only reachable from a quarantine ref (or is a loose leftover of a rejected
    // snapshot) is not a base: a second bundle built on a quarantined tip would
    // otherwise review as its top commit alone while accepting both.
    let held_by = git_out(
        &repo,
        &[
            "for-each-ref",
            "--count=1",
            "--format=%(refname)",
            "--contains",
            &manifest.base_oid,
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )?;
    if held_by.trim().is_empty() {
        return Err("The snapshot's base is not on any of your branches, remotes or tags (it may belong to another snapshot), so it was refused. Accept the earlier snapshot first, or export against a commit you already have.".into());
    }

    let lock = repo_mutation_lock(&repo);
    let _held = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let id = new_id(&manifest.tip_oid);
    let lane_ref = quarantine_ref(&id, &manifest.lane);
    let imported = fetch_into_quarantine(&repo, bundle_text, &manifest, &id, &lane_ref);
    let outcome = if imported.is_ok() {
        Outcome::Ok
    } else {
        Outcome::Failed
    };
    record_decision(
        &repo,
        "snapshot.import",
        &lane_ref,
        outcome,
        Some(&manifest.base_oid),
        Some(&manifest.tip_oid),
        serde_json::json!({ "id": id, "bundle": bundle_text, "ok": imported.is_ok() }),
    );
    imported?;
    review_in(&repo, &id)
}

fn fetch_into_quarantine(
    repo: &Path,
    bundle_text: &str,
    manifest: &SnapshotManifest,
    id: &str,
    lane_ref: &str,
) -> Result<(), CommandError> {
    let refspec = format!("refs/heads/{}:{lane_ref}", manifest.lane);
    git_out(
        repo,
        &[
            "-c",
            "transfer.fsckObjects=true",
            // `fetch.fsckObjects`, when set (a repository may turn it off for
            // its own fetches), wins over `transfer.fsckObjects`; set both.
            "-c",
            "fetch.fsckObjects=true",
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--",
            bundle_text,
            &refspec,
        ],
    )?;
    let finish = || -> Result<(), CommandError> {
        let landed = git_out(repo, &["rev-parse", "--verify", lane_ref])?;
        if landed.trim() != manifest.tip_oid {
            return Err("The fetched tip is not the one the bundle declared".into());
        }
        let ancestor = git_out(repo, &["merge-base", &manifest.base_oid, &manifest.tip_oid])
            .map(|out| out.trim() == manifest.base_oid)
            .unwrap_or(false);
        if !ancestor {
            return Err("The snapshot's base is not an ancestor of its tip".into());
        }
        let blob = git_with_stdin(
            repo,
            &hardened(&["hash-object", "-w", "--stdin"]),
            &serde_json::to_vec(&Meta {
                manifest: manifest.clone(),
            })
            .map_err(|e| CommandError::from(e.to_string()))?,
        )?;
        let blob = String::from_utf8_lossy(&blob).trim().to_string();
        transaction(
            repo,
            &[
                format!("create {BASE_REFS}{id} {}", manifest.base_oid),
                format!("create {META_REFS}{id} {blob}"),
            ],
        )
    };
    finish().inspect_err(|_| {
        let _ = delete_refs(repo, id, lane_ref);
    })
}

fn delete_refs(repo: &Path, id: &str, lane_ref: &str) -> Result<(), CommandError> {
    let mut commands = Vec::new();
    for name in [
        lane_ref.to_string(),
        format!("{BASE_REFS}{id}"),
        format!("{META_REFS}{id}"),
    ] {
        if git_out(repo, &["rev-parse", "--verify", "--quiet", &name]).is_ok() {
            commands.push(format!("delete {name}"));
        }
    }
    if commands.is_empty() {
        return Ok(());
    }
    transaction(repo, &commands)
}

// -------------------------------------------------------------------- review

/// What is quarantined, newest id last.
pub fn list(repo_path: &str) -> Result<Vec<QuarantineEntry>, CommandError> {
    require_gate()?;
    let repo = validate_repo(repo_path)?;
    list_in(&repo)
}

fn list_in(repo: &Path) -> Result<Vec<QuarantineEntry>, CommandError> {
    let count = format!("--count={MAX_LISTED_REFS}");
    let out = git_out(
        repo,
        &[
            "for-each-ref",
            &count,
            "--format=%(objectname) %(refname)",
            QUARANTINE,
        ],
    )?;
    let mut entries: Vec<QuarantineEntry> = out
        .lines()
        .filter_map(|line| {
            let (oid, name) = line.split_once(' ')?;
            let (id, lane) = name.strip_prefix(QUARANTINE)?.split_once('/')?;
            (valid_id(id) && is_hex_oid(oid)).then(|| QuarantineEntry {
                id: id.to_string(),
                lane: lane.to_string(),
                quarantine_ref: name.to_string(),
                tip_oid: oid.to_string(),
            })
        })
        .collect();
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(entries)
}

fn entry_in(repo: &Path, id: &str) -> Result<QuarantineEntry, CommandError> {
    if !valid_id(id) {
        return Err("Not a quarantine id".into());
    }
    list_in(repo)?
        .into_iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| CommandError::from(format!("Nothing is quarantined as '{id}'")))
}

pub fn review(repo_path: &str, id: &str) -> Result<SnapshotReview, CommandError> {
    require_gate()?;
    let repo = validate_repo(repo_path)?;
    review_in(&repo, id)
}

fn review_in(repo: &Path, id: &str) -> Result<SnapshotReview, CommandError> {
    let entry = entry_in(repo, id)?;
    let (meta_text, meta_cut) = git_text_capped(
        repo,
        &hardened(&["cat-file", "blob", &format!("{META_REFS}{id}")]),
        MAX_MANIFEST_BYTES as usize,
    )?;
    if meta_cut.is_some() {
        return Err("The quarantine record is too large to read".into());
    }
    let manifest = serde_json::from_str::<Meta>(&meta_text)
        .map_err(|e| CommandError::from(format!("The quarantine record is unreadable: {e}")))?
        .manifest;
    let base = manifest.base_oid.as_str();
    let tip = entry.tip_oid.as_str();
    let merge_base = git_out(repo, &["merge-base", base, tip])
        .map_err(|_| CommandError::from("The snapshot shares no history with its base"))?
        .trim()
        .to_string();

    let (raw, raw_truncated) = raw_change(repo, base, tip)?;
    let mut changed: Vec<ChangedEntry> = Vec::with_capacity(raw.len());
    let (mut symlink_reads, mut package_compares) = (0usize, 0usize);
    for entry in &raw {
        let symlink_target = (entry.new_mode == "120000").then(|| {
            symlink_reads += 1;
            if symlink_reads > MAX_SYMLINK_READS {
                None
            } else {
                symlink_target(repo, &entry.new_oid)
            }
        });
        let is_package = entry
            .path
            .rsplit('/')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("package.json"));
        let scripts = if is_package {
            package_compares += 1;
            if package_compares > MAX_PACKAGE_COMPARES {
                ScriptsChange::Unreadable
            } else {
                match (
                    scripts_of(repo, &entry.old_oid),
                    scripts_of(repo, &entry.new_oid),
                ) {
                    (Ok(old), Ok(new)) if old == new => ScriptsChange::Unchanged,
                    (Ok(_), Ok(_)) => ScriptsChange::Changed,
                    _ => ScriptsChange::Unreadable,
                }
            }
        } else {
            ScriptsChange::NotApplicable
        };
        changed.push(ChangedEntry {
            path: entry.path.clone(),
            status: entry.status,
            old_mode: entry.old_mode.clone(),
            new_mode: entry.new_mode.clone(),
            symlink_target: symlink_target.flatten(),
            scripts,
        });
    }

    let span = range(base, tip);
    // The prefixes are fixed here because `git_cli` pins `diff.noprefix` and
    // `diff.mnemonicPrefix` but not `diff.srcPrefix`/`diff.dstPrefix`, and a
    // person's `diff.dstPrefix` alone used to hide every added line from the
    // scan. `--no-ext-diff` and `--no-textconv` repeat what `git_cli` already
    // adds to every diff, so this read does not depend on that staying true.
    let (patch, patch_cut) = git_text_capped(
        repo,
        &hardened(&[
            "diff",
            "--no-renames",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--submodule=short",
            &span,
            "--",
        ]),
        PATCH_CAP,
    )?;
    let lines = added_lines(&patch);
    let added_refs: Vec<AddedLine<'_>> = lines
        .added
        .iter()
        .map(|a| AddedLine {
            path: &a.path,
            line: a.line,
            text: &a.text,
        })
        .collect();

    let mut reasons: Vec<String> = Vec::new();
    if let Some(cut) = &patch_cut {
        reasons.push(match cut {
            Incomplete::OverCap(_) => {
                format!("the diff is larger than {PATCH_CAP} bytes, so only its start was read")
            }
            _ => "the diff could not be read in full".to_string(),
        });
    }
    if lines.binary > 0 {
        reasons.push("binary files are not scanned".to_string());
    }
    // Lines read but not tied to a file, a section count that disagrees with
    // the file list, or changed text with no section: the scan cannot say it
    // read the whole change. Only judged on a patch that was read in full.
    let unshown = if patch_cut.is_none() && !raw_truncated {
        let sections_missing = raw.len().saturating_sub(lines.sections);
        unshown_changes(&raw, &lines).max(sections_missing)
    } else {
        0
    };
    if lines.unattributed > 0 {
        reasons.push(format!(
            "{} added line(s) could not be tied to a file",
            lines.unattributed
        ));
    }
    if unshown > 0 {
        reasons.push(format!(
            "{unshown} changed file(s) did not appear in the diff"
        ));
    }
    let secrets = risk::scan_secrets(
        &added_refs,
        (!reasons.is_empty()).then(|| reasons.join("; ")),
    );

    let mut risks = risk::assess(&changed, &added_refs);
    risks.extend(risk::secret_flags(&secrets));
    if lines.unattributed > 0 || unshown > 0 {
        risks.push(RiskFlag {
            path: "(whole change)".to_string(),
            rule: "secrets.unattributed".to_string(),
            category: risk::RiskCategory::Secrets,
            severity: Severity::High,
            reason: "Part of the change could not be tied to a file, so it was not scanned for \
                     secrets where it lands"
                .to_string(),
        });
    }
    if raw_truncated {
        risks.push(RiskFlag {
            path: "(whole change)".to_string(),
            rule: "review.truncated".to_string(),
            category: risk::RiskCategory::Secrets,
            severity: Severity::High,
            reason: "The list of changed files was cut off, so not every path was assessed"
                .to_string(),
        });
    }
    risks.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then(a.path.cmp(&b.path))
            .then(a.rule.cmp(&b.rule))
    });

    let mut cut = DISPLAY_DIFF_BYTES.min(patch.len());
    while !patch.is_char_boundary(cut) {
        cut -= 1;
    }
    let files_total = raw.len();
    Ok(SnapshotReview {
        id: entry.id,
        lane: entry.lane,
        quarantine_ref: entry.quarantine_ref,
        manifest,
        merge_base,
        files: raw
            .iter()
            .take(LISTED_FILES)
            .map(|e| ReviewedFile {
                path: e.path.clone(),
                status: e.status.to_string(),
                old_mode: e.old_mode.clone(),
                new_mode: e.new_mode.clone(),
            })
            .collect(),
        files_total,
        files_truncated: raw_truncated || files_total > LISTED_FILES,
        highest_severity: risks.first().map(|r| r.severity),
        risks,
        secrets,
        diff: patch[..cut].to_string(),
        diff_truncated: cut < patch.len() || patch_cut.is_some(),
    })
}

// ------------------------------------------------------------------ decision

fn worktree_branches(repo: &Path) -> Result<Vec<String>, CommandError> {
    let out = git_out(repo, &["worktree", "list", "--porcelain"])?;
    Ok(out
        .lines()
        .filter_map(|line| line.strip_prefix("branch "))
        .map(str::to_string)
        .collect())
}

/// Moves the local branch `branch` to the quarantined tip: created when absent,
/// advanced when it is at the base the snapshot was reviewed against, refused
/// otherwise (a branch behind the base would gain commits no review showed). A branch that is
/// checked out anywhere is refused too, because moving it would leave that
/// working tree looking modified. Never touches a working tree or the index.
pub fn accept(
    repo_path: &str,
    id: &str,
    branch: &str,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<AcceptOutcome, CommandError> {
    require_gate()?;
    let repo = validate_repo(repo_path)?;
    let entry = entry_in(&repo, id)?;
    // Before the dialog, which prints the name: a branch name with a newline in
    // it could otherwise rewrite the text the person is asked to confirm.
    validate_lane(&repo, branch)?;
    // The decision is a person's: an OS dialog drawn from Rust, which script that
    // can reach the IPC bridge cannot click, and which fails closed when it
    // cannot be shown. A snapshot that cannot be reviewed is not accepted.
    let reviewed = review_in(&repo, id)?;
    let highest = reviewed
        .highest_severity
        .map_or("none".to_string(), |s| format!("{s:?}").to_lowercase());
    if !confirm(
        "Accept this snapshot?",
        &format!(
            "Move the branch '{branch}' to the snapshot of lane '{}' ({}).\n\n\
             {} flagged risks, the most severe: {highest}.\n\n\
             Your working tree is not changed. The accepted code is not run.",
            entry.lane,
            short(&entry.tip_oid),
            reviewed.risks.len()
        ),
    ) {
        return Err("Accepting the snapshot was not confirmed".into());
    }
    let attempt = move_branch(&repo, &entry, branch);
    let (outcome, before, after) = match &attempt {
        Ok(done) => (
            Outcome::Ok,
            done.before_oid.clone(),
            Some(done.after_oid.clone()),
        ),
        Err(_) => (Outcome::Blocked, None, Some(entry.tip_oid.clone())),
    };
    record_decision(
        &repo,
        "snapshot.accept",
        &entry.quarantine_ref,
        outcome,
        before.as_deref(),
        after.as_deref(),
        serde_json::json!({
            "id": id,
            "branch": branch,
            "refused": attempt.as_ref().err().map(|e| e.message().to_string()),
        }),
    );
    attempt
}

fn move_branch(
    repo: &Path,
    entry: &QuarantineEntry,
    branch: &str,
) -> Result<AcceptOutcome, CommandError> {
    let full = format!("refs/heads/{branch}");
    let lock = repo_mutation_lock(repo);
    let _held = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let tip = entry.tip_oid.as_str();
    let current = git_out(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{full}^{{commit}}"),
        ],
    )
    .ok()
    .map(|out| out.trim().to_string())
    .filter(|out| !out.is_empty());
    // The base the review diffed against, as the import recorded it.
    let base = git_out(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{BASE_REFS}{}^{{commit}}", entry.id),
        ],
    )
    .map(|out| out.trim().to_string())
    .ok()
    .filter(|out| is_hex_oid(out))
    .ok_or_else(|| CommandError::from("The snapshot's reviewed base is not on record"))?;
    let message = format!("gitpulse: accept snapshot {}", entry.id);
    let created = current.is_none();
    // A branch HEAD names counts whether or not it has a commit yet: creating
    // an unborn checked-out branch would also change that tree's status.
    if current.as_deref() != Some(tip) && worktree_branches(repo)?.contains(&full) {
        return Err(format!(
            "'{branch}' is checked out in a working tree; moving it would change that tree's status. Pick another branch name."
        )
        .into());
    }
    match &current {
        None => {
            let zero = "0".repeat(tip.len());
            git_out(repo, &["update-ref", "-m", &message, &full, tip, &zero])?;
        }
        Some(current) if current == tip => {}
        Some(current) if *current == base => {
            git_out(repo, &["update-ref", "-m", &message, &full, tip, current])?;
        }
        Some(current) => {
            return Err(format!(
                "'{branch}' is at {}, not at {}, the commit this snapshot was reviewed against; moving it would bring in changes the review did not show. Pick another branch name.",
                short(current),
                short(&base)
            )
            .into());
        }
    }
    delete_refs(repo, &entry.id, &entry.quarantine_ref)?;
    Ok(AcceptOutcome {
        branch: branch.to_string(),
        before_oid: current,
        after_oid: tip.to_string(),
        created,
    })
}

/// Deletes the quarantine refs. The objects stay until git collects them.
pub fn reject(repo_path: &str, id: &str) -> Result<(), CommandError> {
    require_gate()?;
    let repo = validate_repo(repo_path)?;
    let entry = entry_in(&repo, id)?;
    let lock = repo_mutation_lock(&repo);
    let _held = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let result = delete_refs(&repo, &entry.id, &entry.quarantine_ref);
    record_decision(
        &repo,
        "snapshot.reject",
        &entry.quarantine_ref,
        if result.is_ok() {
            Outcome::Ok
        } else {
            Outcome::Failed
        },
        Some(&entry.tip_oid),
        None,
        serde_json::json!({ "id": id }),
    );
    result
}

// -------------------------------------------------------------------- ledger

/// Records a snapshot event as a human action. The ledger degrades rather than
/// refusing (see [`ledger::record`]): a repository whose ledger cannot be
/// written is still one the user may import into, and the failure is counted.
fn record_decision(
    repo: &Path,
    action: &str,
    object: &str,
    outcome: Outcome,
    before: Option<&str>,
    after: Option<&str>,
    detail: serde_json::Value,
) {
    let repo_text = repo.to_string_lossy().into_owned();
    let anchor = match ledger::bindings::repository_address(&repo_text) {
        Ok(address) => address.anchor,
        Err(error) => {
            log::warn!("snapshot event not recorded: {error}");
            return;
        }
    };
    ledger::record(Draft {
        repo_path: anchor,
        worktree_path: Some(repo_text),
        actor_kind: Some(ActorKind::Human),
        actor_id: Some("gitpulse-snapshot".to_string()),
        action: action.to_string(),
        object: Some(object.to_string()),
        outcome: Some(outcome),
        before_ref: before.map(str::to_string),
        after_ref: after.map(str::to_string),
        detail_json: serde_json::to_string(&detail).ok(),
        ..Default::default()
    });
}

#[cfg(test)]
mod patch_reader_tests {
    use super::{added_lines, unquote_c};

    /// The scan reads the patch line by line. A line it cannot tie to a file is
    /// counted, never dropped, and a quoted name is read back to the real one.
    #[test]
    fn the_patch_reader_unquotes_names_and_counts_what_it_cannot_place() {
        let placed = added_lines(
            "diff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251.txt\"\n\
             --- /dev/null\n\
             +++ \"b/caf\\303\\251.txt\"\n\
             @@ -0,0 +1,2 @@\n\
             +one\n\
             +two\n\
             diff --git a/sp ace.txt b/sp ace.txt\n\
             --- /dev/null\n\
             +++ b/sp ace.txt\t\n\
             @@ -0,0 +1 @@\n\
             +three\n",
        );
        assert_eq!(placed.sections, 2);
        assert_eq!(placed.unattributed, 0);
        let where_: Vec<(&str, u32)> = placed
            .added
            .iter()
            .map(|a| (a.path.as_str(), a.line))
            .collect();
        assert_eq!(
            where_,
            [("café.txt", 1), ("café.txt", 2), ("sp ace.txt", 1)]
        );

        // A header this reader does not understand leaves its lines unplaced.
        let lost =
            added_lines("diff --git a/x b/x\n--- a/x\n+++ elsewhere/x\n@@ -0,0 +1 @@\n+token\n");
        assert_eq!((lost.added.len(), lost.unattributed), (0, 1));

        assert_eq!(
            unquote_c(r#""q\"u \\ t\tn\n\303\251""#).as_deref(),
            Some("q\"u \\ t\tn\n\u{e9}")
        );
        for bad in [r#""a\q""#, r#""a\3""#, r#""a"b""#, "noquotes", r#""a\"#] {
            assert_eq!(unquote_c(bad), None, "{bad}");
        }
    }
}
