// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Explicit execution authority for a repository, independent of its data.
//!
//! Inspection never starts Git. A grant binds the *repository* — the common
//! Git directory, by canonical path and filesystem identity — and covers every
//! working tree that repository itself vouches for, so a linked worktree is
//! not a second decision. Membership is proved from the approved Git
//! directory's own records, never from what a candidate directory claims about
//! itself. A person grants trust, never the MCP server and never
//! repository-local policy: the desktop grants it on macOS, and on a headless
//! Linux host `waylode-mcp trust` does (`trust_cli`). Every record says which
//! of those wrote it ([`GrantSource`]).
//!
//! # What reaches a checkout, in the order it is asked
//!
//! 1. A person's explicit approval of the repository, in this process or
//!    stored: [`TrustScope::Repository`] (or the older, narrower
//!    [`TrustScope::Checkout`]). It outranks everything below.
//! 2. A person's "always ask" (`always_ask`), recorded by [`revoke`]: nothing
//!    below admits the repository until they approve it again.
//! 3. A trusted folder (`folder`): [`TrustScope::Folder`], the same reach as an
//!    approval, for every repository whose common Git directory is inside it.
//! 4. Inert admission (`inert`): [`TrustScope::Inert`], for a repository whose
//!    own Git files name no program to run. It reaches Git and Waylode's read
//!    tools and **nothing that runs the repository's code**.
//!
//! Steps 3 and 4 require the checkout to be a member of the repository, as an
//! approval does.
//!
//! Two questions, never one: [`require`] asks for a person's approval (steps
//! 1-3) and is the default at every site, including the ones nobody has
//! examined; [`require_git_safe`] also accepts step 4 and is for a site whose
//! every effect is a Git process or a read. At the process seam
//! ([`check_command`]) the program decides: `git` as an absolute path outside
//! the repository is covered by inert admission, every other program needs an
//! approval, and a terminal ([`require_unsubstitutable_dir`]) always does.
//!
//! # Sites that call `require_git_safe` (or `validate_repo_git_safe`)
//!
//! `engine::git_cli`: the git runners (`git_run_inner`, `git_captured_inner`,
//! `git_captured_with_stdin_timeout`, `git_observed`, `git_with_index`,
//! `git_captured_quarantined`, `git_spawn_quarantined_streaming`),
//! `resolve_repo_git_safe` (the default `resolve_repo` is on [`require`]: the task
//! board, an agent's checkout and the rest resolve through it) and
//! `note_tab_activated`; the read views of the agent bus (`list_lanes`, the peer
//! listing) and of the ledger (`*_readonly`, never `bind`, `adopt` or the
//! consolidating status); `engine::ref_cache`'s stamped git
//! read; `engine::git_reader` (every read); `engine::worktree`'s status read,
//! `list_worktrees_scanned`, its listing scan and the two changed-path reads;
//! and the read-only and peek handlers of `insights`. Everything else (the
//! agent-to-agent tools included),
//! including every site that copies a repository's files or starts a script, an
//! install, an agent or a terminal, is on [`require`].

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{hash_map::DefaultHasher, HashMap};
use std::fs::{self, File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

// Record filenames use this so a Rust release that changes
// `std::collections::hash_map::DefaultHasher` cannot orphan approvals.
use crate::ledger::ids::fnv1a64;

pub mod always_ask;
pub mod folder;
mod inert;
/// The inert config allowlist, for writers that must never make a repository
/// non-inert by what they write (tests assert it against their own tables).
#[cfg(all(test, unix))]
pub(crate) use inert::allowed as inert_config_allowed;
pub(crate) use inert::{url_shape, UrlShape};

#[cfg(all(test, unix))]
mod admission_tests;

pub const REQUIRED: &str = "REPOSITORY_TRUST_REQUIRED";
/// The Worktrees-panel control this refusal points at, spelled exactly as the
/// button is labelled.
///
/// A refusal that names a control by a different name than the UI gives it is
/// worse than one that names no control: the reader searches for the words
/// they were handed, does not find them, and concludes the control is gone.
/// This message said "Extend Trust" while the button read "Extend trust to
/// every worktree", and someone following it had to read the source to find
/// a banner that was on screen the whole time.
///
/// `repository-trust-control-contract.test.ts` pins this against the button's
/// own label, because the two live in different languages and nothing else
/// would notice them drifting apart.
pub const EXTEND_TRUST_CONTROL: &str = "Extend trust to every worktree";
/// A refusal that approving the repository cannot fix, so it must not carry
/// [`REQUIRED`]: the desktop reads that marker as "ask for approval and retry"
/// (`repoStore.openRepo`, `externalTools`), and a prompt whose approval
/// changes nothing is a loop, not a diagnosis. This one says the *name* of the
/// directory is writable by other principals, which is a filesystem change to
/// make, not a decision to take.
pub const SHARED_DIRECTORY: &str = "REPOSITORY_DIRECTORY_IS_SHARED";
const MAX_METADATA: u64 = 16 * 1024;
const MAX_RECORD: u64 = 128 * 1024;
const MAX_SESSION_GRANTS: usize = 4096;
/// How many directory entries one migration pass examines. The rest are left
/// in place and logged; dual-read still finds them.
const MAX_MIGRATION_ENTRIES: usize = 4096;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct DirectoryIdentity {
    path: PathBuf,
    created_ns: u128,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(windows)]
    file_identity: (u64, [u8; 16]),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Identity {
    version: u32,
    checkout: DirectoryIdentity,
    git_dir: DirectoryIdentity,
    common_dir: DirectoryIdentity,
}

impl DirectoryIdentity {
    /// Whether a stored approval still names this directory.
    ///
    /// Unix compares the canonical path, the inode, and the birth time.
    /// `device` stays in the serialized record so old files still parse, and
    /// [`pin_and_admit`] still compares `identity.checkout.device` for an
    /// in-process pin. It is not part of this comparison: macOS assigns
    /// `st_dev` when a volume is mounted, and a reboot renumbers it.
    /// Windows compares `file_identity`, whose volume serial stays put across
    /// boots.
    ///
    /// # Security impact
    ///
    /// A same-user attacker who can mount a crafted volume over the exact path
    /// could match an approval. That user can already edit the 0600 trust
    /// store.
    fn same_persisted_object(&self, other: &Self) -> bool {
        self.path == other.path
            && self.created_ns == other.created_ns
            && self.persisted_object_matches(other)
    }

    #[cfg(unix)]
    fn persisted_object_matches(&self, other: &Self) -> bool {
        self.inode == other.inode
    }

    #[cfg(windows)]
    fn persisted_object_matches(&self, other: &Self) -> bool {
        self.file_identity == other.file_identity
    }
}

/// What makes two spellings of a directory one directory, for comparing them
/// inside this process: the device and inode on Unix, the volume serial and file
/// id on Windows. Not persisted, and not a grant: a grant also pins the birth
/// time and the path (`DirectoryIdentity::same_persisted_object`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DirectoryKey {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(windows)]
    file_identity: (u64, [u8; 16]),
}

/// The [`DirectoryKey`] of the directory at `path`, read the way a grant reads
/// it (`directory`), so two paths that resolve to one directory give one key
/// whatever their spelling or case.
pub(crate) fn directory_key(path: &Path) -> Result<DirectoryKey, CommandError> {
    let identity = directory(path)?;
    Ok(DirectoryKey {
        #[cfg(unix)]
        device: identity.device,
        #[cfg(unix)]
        inode: identity.inode,
        #[cfg(windows)]
        file_identity: identity.file_identity,
    })
}

impl Identity {
    /// Persisted match for a pre-repository record. `version` stays with the
    /// caller, because version 1 is what that scheme means.
    fn same_persisted(&self, other: &Self) -> bool {
        self.checkout.same_persisted_object(&other.checkout)
            && self.git_dir.same_persisted_object(&other.git_dir)
            && self.common_dir.same_persisted_object(&other.common_dir)
    }
}

/// What an approval binds.
///
/// The unit is the repository, because that is the unit of everything trust
/// decides about: one `config`, one set of hooks, one object database, shared
/// by every working tree. `approved` is not a second condition — it records
/// which checkout the human was looking at, and keeps that exact checkout
/// covered even in a layout the repository cannot vouch for.
/// A signed, git-anchored portable trust token bound to a repository's
/// portable ID (`<common_git_dir>/waylode-repo-id`) rather than host inodes
/// or filesystem birth times.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PortableTrustToken {
    pub version: u32,
    pub repo_id: String,
    pub issuer_pubkey_hex: String,
    pub signature_hex: String,
    pub issued_at: u64,
}

/// A signed portable trust token for a trusted folder record.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct PortableFolderToken {
    pub version: u32,
    pub folder_path: PathBuf,
    pub issuer_pubkey_hex: String,
    pub signature_hex: String,
    pub issued_at: u64,
}

const PORTABLE_TOKEN_VERSION: u32 = 1;
const PORTABLE_TRUST_KEY_FILE: &str = "portable-trust-key.v1";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Grant {
    version: u32,
    repository: DirectoryIdentity,
    approved: DirectoryIdentity,
    /// Which surface wrote this record. Optional so a record written before
    /// the field existed still parses and still authorizes (it reads as
    /// [`GrantSource::Desktop`], the only writer there was), and so an older
    /// build reading a newer record ignores the field: this struct does not
    /// deny unknown fields. That is why [`GRANT_VERSION`] did not move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    granted_by: Option<GrantSource>,
    /// When the record was written, in seconds since the Unix epoch. Optional
    /// for the same reason as `granted_by`: a record without it still parses
    /// and still authorizes, so [`GRANT_VERSION`] did not move. It is a label
    /// for a person reading `--list`, never an input to whether a grant admits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    granted_at: Option<u64>,
    /// Optional signed portable trust token allowing admission after VM rebuild
    /// or checkout relocation once local directory ownership is verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    portable: Option<PortableTrustToken>,
}

const GRANT_VERSION: u32 = 2;

/// Now, in seconds since the Unix epoch, for the label on a new record. A clock
/// set before 1970 reads as 0 rather than failing a grant over a label.
pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Which surface recorded a grant. A label for the person reading
/// `waylode-mcp trust --list`, never an input to whether a grant admits.
///
/// `CliScripted` is `--yes`: no terminal confirmed it. It is refused under any
/// agent marker, but a marker is an environment variable, so a process that
/// does not carry one could have written it as easily as a person could. The
/// label says how the grant was made, not who made it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GrantSource {
    /// The desktop app's native confirmation.
    Desktop,
    /// `waylode-mcp trust <path>`, confirmed by typing the folder name at a terminal.
    Cli,
    /// `waylode-mcp trust --yes <path>`.
    CliScripted,
    /// A label a newer build wrote that this build does not know. The record
    /// still authorizes (the label is never an input to admission) and still
    /// lists; a reader is told the surface is not one it recognises.
    #[serde(other)]
    Unknown,
}

impl GrantSource {
    pub fn as_str(self) -> &'static str {
        match self {
            GrantSource::Desktop => "desktop",
            GrantSource::Cli => "cli",
            GrantSource::CliScripted => "cli_scripted",
            GrantSource::Unknown => "unknown",
        }
    }
}

/// How far the approval that covers a checkout actually reaches.
///
/// A boolean cannot carry this, and the difference is the whole of what went
/// wrong once already: `Checkout` and `Repository` both mean "this path may
/// run Git", so a caller reading one bit cannot tell a complete approval from
/// a partial one. It then reports "already trusted" for a repository whose
/// every worktree is refused, and the human is never asked the question that
/// would fix it. This is the module's own invariant turned on scope — a check
/// that covers part of something must not report what full coverage reports.
///
/// There is deliberately no `admits()`. "Does anything at all authorize this?"
/// is two questions now, and a caller that had to choose between
/// [`TrustScope::runs_code`] and [`TrustScope::reads_git`] cannot pick the wrong
/// one by default: `Inert` answers yes to the second and no to the first.
///
/// Ordered by reach, so `>=` is a meaningful test rather than a match arm per
/// caller.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum TrustScope {
    /// Nothing stored or derived reaches this checkout.
    None,
    /// No approval, and none needed for Git and Waylode's read tools: the
    /// repository's own Git files name no program to run (`inert`). It reaches
    /// nothing that runs repository code: no script, install, agent or terminal.
    Inert,
    /// An approval recorded before the repository became the unit of trust.
    /// It authorizes exactly the checkout it named — never its siblings — and
    /// is deliberately not widened by reading it. Extending it is a decision
    /// the human still has to take.
    Checkout,
    /// The repository, and every working tree it vouches for.
    Repository,
    /// The same reach as `Repository`, by way of a trusted folder the
    /// repository's Git directory sits in (`folder`).
    Folder,
}

impl TrustScope {
    /// Whether this reaches code the repository names: its scripts, its tools,
    /// its hooks, an agent or a terminal started inside it. Only a person's
    /// approval does ([`Checkout`](Self::Checkout), [`Repository`](Self::Repository),
    /// [`Folder`](Self::Folder)); [`Inert`](Self::Inert) never does.
    pub fn runs_code(self) -> bool {
        matches!(self, Self::Checkout | Self::Repository | Self::Folder)
    }

    /// Whether Git and the read tools may run here: anything but
    /// [`None`](Self::None).
    pub fn reads_git(self) -> bool {
        self != Self::None
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrustPreview {
    pub path: String,
    pub git_dir: String,
    pub common_dir: String,
    /// Opaque snapshot returned to the grant command unchanged.
    pub identity: String,
    /// What the stored approval reaches. Replaces a `trusted` boolean: the UI
    /// has to be able to offer an upgrade, which means it has to be able to
    /// see that one is missing.
    pub scope: TrustScope,
    /// Whether the person revoked this repository, so neither the inert test
    /// nor a trusted folder admits it until they grant it again.
    #[serde(default)]
    pub always_ask: bool,
    /// Why the inert test does not admit this repository, naming the first
    /// thing in its own Git setup that could run a program. `None` when it
    /// admits, or when the question was not asked (an approval already covers
    /// it, or the person revoked it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_inert: Option<String>,
    /// Whether this checkout has any linked worktrees beyond itself, so an
    /// offer to extend is made only where extending changes something.
    /// Metadata only — the registry is counted, never executed.
    pub worktrees: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedRepositoryEntry {
    pub path: String,
    pub identity: String,
    pub scope: String,
    pub exists: Option<bool>,
    pub protected_folder: Option<String>,
}

/// Session grants, keyed by canonical repository (common Git directory) path.
fn sessions() -> &'static Mutex<HashMap<PathBuf, Grant>> {
    static GRANTS: OnceLock<Mutex<HashMap<PathBuf, Grant>>> = OnceLock::new();
    GRANTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drops session grants whose repository directory no longer exists.
///
/// Run only when the table is full, so a long session that opened and then
/// deleted many repositories (or a test process creating thousands of
/// fixtures) is not refused for grants that can never match again: a grant
/// is checked against the directory's identity, and a directory recreated at
/// the same path has a new one. Removing these narrows trust and never widens
/// it. A path whose existence cannot be determined is kept.
fn prune_dead_session_grants(grants: &mut HashMap<PathBuf, Grant>) {
    grants.retain(|path, _| path.try_exists().unwrap_or(true));
}

fn directory(path: &Path) -> Result<DirectoryIdentity, CommandError> {
    let path = path
        .canonicalize()
        .map_err(|e| format!("Cannot resolve {}: {e}", path.display()))?;
    #[cfg(windows)]
    let handle = crate::fs_entry::pin_directory(&path)
        .map_err(|e| format!("Cannot pin repository identity: {e}"))?;
    #[cfg(windows)]
    let metadata = handle.metadata().map_err(|e| e.to_string())?;
    #[cfg(not(windows))]
    let metadata =
        fs::metadata(&path).map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
    if !metadata.is_dir() {
        return Err(format!("Not a directory: {}", path.display()).into());
    }
    // Birth time distinguishes a replacement even when an inode is recycled.
    // Filesystems that cannot supply identity fail closed rather than creating
    // an approval that silently applies to a future replacement.
    let created_ns = metadata
        .created()
        .and_then(|t| t.duration_since(UNIX_EPOCH).map_err(std::io::Error::other))
        .map_err(|e| {
            format!(
                "Cannot establish repository identity for {}: {e}",
                path.display()
            )
        })?
        .as_nanos();
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Ok(DirectoryIdentity {
        path,
        created_ns,
        #[cfg(unix)]
        device: metadata.dev(),
        #[cfg(unix)]
        inode: metadata.ino(),
        #[cfg(windows)]
        file_identity: crate::fs_entry::windows_file_identity(&handle)
            .map_err(|e| format!("Cannot establish repository file identity: {e}"))?,
    })
}

/// Reads a regular file of at most `limit` bytes, refusing a larger one rather
/// than returning a prefix, and refusing anything that is not a regular file.
pub(crate) fn bounded_text(path: &Path, limit: u64) -> Result<String, CommandError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A substituted FIFO must not park the reader indefinitely.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err(format!("Expected a regular file: {}", path.display()).into());
    }
    let mut text = String::new();
    file.take(limit + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if text.len() as u64 > limit {
        return Err(format!("File exceeds {limit} bytes: {}", path.display()).into());
    }
    Ok(text)
}

fn metadata_target(base: &Path, raw: &str) -> Result<PathBuf, CommandError> {
    let raw = raw.trim_end_matches(['\r', '\n']);
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return Err("Invalid Git directory pointer".into());
    }
    let path = Path::new(raw);
    Ok(if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    })
}

const MAX_RELOCATION_CLIMB_DEPTH: usize = 4;

fn lexical_normalize(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    Some(out)
}

fn relative_path_between(from: &Path, to: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let from_norm = lexical_normalize(from)?;
    let to_norm = lexical_normalize(to)?;
    let from_comps: Vec<Component<'_>> = from_norm.components().collect();
    let to_comps: Vec<Component<'_>> = to_norm.components().collect();
    if from_comps.first() != to_comps.first() {
        return None;
    }
    let mut common = 0usize;
    while common < from_comps.len()
        && common < to_comps.len()
        && from_comps[common] == to_comps[common]
    {
        common += 1;
    }
    let mut rel = PathBuf::new();
    for comp in &from_comps[common..] {
        if matches!(comp, Component::Normal(_)) {
            rel.push("..");
        } else {
            return None;
        }
    }
    for comp in &to_comps[common..] {
        rel.push(comp.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        rel.push(".");
    }
    Some(rel)
}

fn rel_climb_depth(rel: &Path) -> usize {
    rel.components()
        .filter(|c| matches!(c, std::path::Component::ParentDir))
        .count()
}

/// Splits a stale absolute `gitdir:` target `<old_common>/worktrees/<name>` into
/// `(old_common, name)`. Fails closed on relative paths, control chars, or
/// unsafe worktree entry names.
fn extract_stale_worktree_admin(raw: &str) -> Option<(PathBuf, String)> {
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let raw_path = Path::new(trimmed);
    if !raw_path.is_absolute() {
        return None;
    }
    let normalized = lexical_normalize(raw_path)?;
    let wt_name = normalized.file_name()?.to_str()?;
    if wt_name.is_empty()
        || wt_name == "."
        || wt_name == ".."
        || wt_name.contains('/')
        || wt_name.contains('\\')
    {
        return None;
    }
    let wt_parent = normalized.parent()?;
    if wt_parent.file_name()? != std::ffi::OsStr::new("worktrees") {
        return None;
    }
    let old_common = wt_parent.parent()?;
    if old_common.as_os_str().is_empty() {
        return None;
    }
    Some((old_common.to_path_buf(), wt_name.to_owned()))
}

fn verify_relocation_boundary(
    checkout: &Path,
    old_common: &Path,
    wt_name: &str,
    candidate_common: &Path,
) -> Option<PathBuf> {
    let common_canon = candidate_common.canonicalize().ok()?;
    if !common_canon.join("objects").is_dir() {
        return None;
    }
    let admin_dir = common_canon.join("worktrees").join(wt_name);
    let admin_meta = fs::symlink_metadata(&admin_dir).ok()?;
    if admin_meta.file_type().is_symlink() || !admin_meta.is_dir() {
        return None;
    }
    let head_meta = fs::symlink_metadata(admin_dir.join("HEAD")).ok()?;
    if head_meta.file_type().is_symlink() || !head_meta.is_file() {
        return None;
    }
    let common_ptr_raw = bounded_text(&admin_dir.join("commondir"), MAX_METADATA).ok()?;
    let resolved_common = metadata_target(&admin_dir, &common_ptr_raw)
        .ok()?
        .canonicalize()
        .ok()?;
    if resolved_common != common_canon {
        return None;
    }

    let back_raw = bounded_text(&admin_dir.join("gitdir"), MAX_METADATA).ok()?;
    let back_trimmed = back_raw.trim_end_matches(['\r', '\n']);
    if back_trimmed.is_empty() || back_trimmed.chars().any(char::is_control) {
        return None;
    }
    let back_path = Path::new(back_trimmed);
    if back_path.file_name() != Some(std::ffi::OsStr::new(".git")) {
        return None;
    }
    if !back_path.is_absolute() {
        let holder = admin_dir.join(back_path).parent()?.canonicalize().ok()?;
        return (holder == checkout).then_some(common_canon);
    }
    // Stale absolute back-pointer must not point at an existing live checkout elsewhere.
    if fs::symlink_metadata(back_path).is_ok() {
        return None;
    }
    let old_checkout = lexical_normalize(back_path.parent()?)?;
    let old_rel = relative_path_between(old_common, &old_checkout)?;
    let new_rel = relative_path_between(&common_canon, checkout)?;
    if old_rel != new_rel || rel_climb_depth(&new_rel) > MAX_RELOCATION_CLIMB_DEPTH {
        return None;
    }
    Some(common_canon)
}

fn discover_candidate_common_dirs(
    checkout: &Path,
    old_common: &Path,
    wt_name: &str,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |cand: PathBuf| {
        if !seen.insert(cand.clone()) {
            return;
        }
        let admin = cand.join("worktrees").join(wt_name);
        if let Ok(meta) = fs::symlink_metadata(&admin) {
            if !meta.file_type().is_symlink() && meta.is_dir() {
                candidates.push(cand);
            }
        }
    };

    let old_is_dot_git = old_common.file_name() == Some(std::ffi::OsStr::new(".git"));
    let old_primary_name = if old_is_dot_git {
        old_common.parent().and_then(Path::file_name)
    } else {
        old_common.file_name()
    };

    let mut cur = checkout.to_path_buf();
    for _ in 0..MAX_RELOCATION_CLIMB_DEPTH {
        let Some(parent) = cur.parent().map(Path::to_path_buf) else {
            break;
        };
        if parent == cur {
            break;
        }
        add(parent.join(".git"));
        if let Some(name) = old_primary_name {
            if old_is_dot_git {
                add(parent.join(name).join(".git"));
            } else {
                add(parent.join(name));
            }
        }
        cur = parent;
    }
    candidates
}

fn run_bounded_worktree_repair(common_canon: &Path, checkout: &Path) -> bool {
    let primary = if common_canon.file_name() == Some(std::ffi::OsStr::new(".git")) {
        common_canon.parent().unwrap_or(common_canon)
    } else {
        common_canon
    };
    let Some(primary_str) = primary.to_str() else {
        return false;
    };
    let Some(checkout_str) = checkout.to_str() else {
        return false;
    };
    let mut argv: Vec<&str> = vec![
        "-C",
        primary_str,
        "-c",
        "core.hooksPath=/dev/null",
        "worktree",
        "repair",
    ];
    if crate::engine::git_cli::git_supports(crate::engine::git_cli::WORKTREE_RELATIVE_PATHS) {
        argv.push("--relative-paths");
    }
    argv.push(checkout_str);
    let empty_cfg = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let env = [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", empty_cfg),
    ];
    crate::engine::git_cli::git_global_observed_with_env(
        &argv,
        crate::engine::process::DEFAULT_TIMEOUT,
        &mut (),
        &env,
    )
    .is_ok_and(|run| run.success && !run.cancelled)
}

fn try_repair_relocated_worktree_inner(worktree: &Path, known_common: Option<&Path>) -> bool {
    let Ok(checkout) = worktree.canonicalize() else {
        return false;
    };
    if !checkout.is_dir() {
        return false;
    }
    let dotgit = checkout.join(".git");
    let Ok(dot_meta) = fs::symlink_metadata(&dotgit) else {
        return false;
    };
    if dot_meta.file_type().is_symlink() || !dot_meta.is_file() {
        return false;
    }
    let Ok(contents) = bounded_text(&dotgit, MAX_METADATA) else {
        return false;
    };
    let Some(raw_target) = contents.strip_prefix("gitdir: ") else {
        return false;
    };
    let Some((old_common, wt_name)) = extract_stale_worktree_admin(raw_target) else {
        return false;
    };
    let stale_target = Path::new(raw_target.trim_end_matches(['\r', '\n']));
    // Only repair when the existing absolute pointer target is actually missing.
    if fs::symlink_metadata(stale_target).is_ok() {
        return false;
    }

    let candidates: Vec<PathBuf> = match known_common {
        Some(common) => vec![common.to_path_buf()],
        None => discover_candidate_common_dirs(&checkout, &old_common, &wt_name),
    };
    let Some(matched_common) = candidates
        .iter()
        .find_map(|cand| verify_relocation_boundary(&checkout, &old_common, &wt_name, cand))
    else {
        return false;
    };
    run_bounded_worktree_repair(&matched_common, &checkout)
}

/// Bounded relocation repair preflight for a linked worktree when the caller
/// already holds an admitted primary repository's common Git directory.
pub(crate) fn try_repair_relocated_worktree_for_repo(
    worktree: &Path,
    primary_common: &Path,
) -> bool {
    try_repair_relocated_worktree_inner(worktree, Some(primary_common))
}

fn identity(repo_path: &str) -> Result<Identity, CommandError> {
    let checkout = directory(&crate::engine::git_cli::validate_repo_path(repo_path)?)?;
    let dotgit = checkout.path.join(".git");
    let read_git_path = |dotgit: &Path| -> Result<PathBuf, CommandError> {
        if dotgit.is_dir() {
            Ok(dotgit.to_path_buf())
        } else if dotgit.is_file() {
            let contents = bounded_text(dotgit, MAX_METADATA)?;
            let raw = contents
                .strip_prefix("gitdir: ")
                .ok_or("Invalid .git file: expected gitdir pointer")?;
            metadata_target(&checkout.path, raw)
        } else {
            Ok(checkout.path.clone())
        }
    };
    let git_path = read_git_path(&dotgit)?;
    let git_dir = match directory(&git_path) {
        Ok(dir) => dir,
        Err(first_err) => {
            if try_repair_relocated_worktree_inner(&checkout.path, None) {
                let repaired_git_path = read_git_path(&dotgit)?;
                directory(&repaired_git_path)?
            } else {
                return Err(first_err);
            }
        }
    };
    let common_pointer = git_dir.path.join("commondir");
    let common_dir = match fs::symlink_metadata(&common_pointer) {
        Ok(_) => directory(&metadata_target(
            &git_dir.path,
            &bounded_text(&common_pointer, MAX_METADATA)?,
        )?)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => git_dir.clone(),
        Err(error) => return Err(format!("Cannot inspect common Git directory: {error}").into()),
    };
    if !git_dir.path.join("HEAD").is_file() || !common_dir.path.join("objects").is_dir() {
        return Err("Incomplete Git repository metadata".into());
    }
    Ok(Identity {
        version: 1,
        checkout,
        git_dir,
        common_dir,
    })
}

/// Whether the repository itself vouches for this checkout.
///
/// Filesystem metadata only, and every fact is read from *inside* the
/// directory the human approved. A checkout that merely names a trusted common
/// directory is making a claim, and a claim must never be its own evidence:
/// forging what is read here costs write access to the approved repository's
/// own Git directory, where a `core.fsmonitor` would already run, so it buys
/// an attacker nothing they did not already have.
///
/// An unreadable or unexpected layout answers "not a member" rather than
/// failing: the caller's next step is to ask the human about this exact
/// checkout, which is a better outcome than an error no approval can clear.
fn member_of_repository(current: &Identity) -> bool {
    // A bare repository is its own single member; there is no work tree to
    // distinguish from it.
    if current.checkout == current.common_dir {
        return true;
    }
    if current.git_dir == current.common_dir {
        // The shape of a main work tree — but *holding* the repository is what
        // makes one, and a gitfile or a symlink names it from outside instead.
        // Only a real directory at `.git` is possession.
        return fs::symlink_metadata(current.checkout.path.join(".git"))
            .map(|meta| meta.is_dir())
            .unwrap_or(false);
    }
    // A linked work tree: its Git directory must live in the approved
    // repository's own registry, and that registry entry must name this
    // checkout back. Containment is what makes the back-pointer mean anything
    // — a Git directory the claimant fabricates elsewhere can say `commondir:
    // <trusted>` and point its `gitdir` wherever it likes.
    let Ok(registry) = current.common_dir.path.join("worktrees").canonicalize() else {
        return false;
    };
    if current.git_dir.path.parent() != Some(registry.as_path()) {
        return false;
    }
    let pointer = current.git_dir.path.join("gitdir");
    let Ok(raw) = bounded_text(&pointer, MAX_METADATA) else {
        return false;
    };
    let Ok(named) = metadata_target(&current.git_dir.path, &raw) else {
        return false;
    };
    // Git registers the work tree's gitfile, so compare that entry rather than
    // what it resolves to.
    if named.file_name() != Some(std::ffi::OsStr::new(".git")) {
        return false;
    }
    named
        .parent()
        .and_then(|holder| holder.canonicalize().ok())
        .is_some_and(|holder| holder == current.checkout.path)
}

/// Resolves `candidate` (absolute, or relative to `base_root`) if it is a
/// registered checkout of the same repository as `base_root`.
///
/// Both checkouts must pass [`member_of_repository`] and share the same
/// persisted common Git directory, with a non-symlink `.git` directory or
/// gitfile directly under the canonical candidate directory. Bare
/// repositories, subdirectories inside a worktree, symlinked `.git` entries,
/// separate repositories, and forged backpointers return `None`.
pub(crate) fn resolve_registered_worktree(base_root: &Path, candidate: &str) -> Option<PathBuf> {
    if candidate.is_empty()
        || candidate.starts_with('~')
        || candidate.chars().any(char::is_control)
        || candidate.contains('$')
        || candidate.contains('`')
    {
        return None;
    }
    let raw_target = if Path::new(candidate).is_absolute() {
        PathBuf::from(candidate)
    } else {
        base_root.join(candidate)
    };
    let canon_target = raw_target.canonicalize().ok()?;
    let dotgit_meta = fs::symlink_metadata(canon_target.join(".git")).ok()?;
    if dotgit_meta.file_type().is_symlink() || (!dotgit_meta.is_dir() && !dotgit_meta.is_file()) {
        return None;
    }
    let base_id = identity(base_root.to_str()?).ok()?;
    let cand_id = identity(canon_target.to_str()?).ok()?;
    if !member_of_repository(&base_id)
        || !member_of_repository(&cand_id)
        || !cand_id
            .common_dir
            .same_persisted_object(&base_id.common_dir)
        || cand_id.checkout == cand_id.common_dir
        || cand_id.checkout.path != canon_target
    {
        return None;
    }
    Some(cand_id.checkout.path)
}

/// Where a repository's approval is stored.
///
/// The filename is FNV-1a 64 over the path's OS bytes. These hashes are only
/// bounded filenames, never authentication checks. A collision cannot grant
/// trust: the stored identity must match below. The suffix keeps this
/// namespace disjoint from [`legacy_record`], so a pre-repository approval
/// can never be read back as a repository one. Lookup also tries the previous
/// `DefaultHasher` name; [`migrate_store`] moves what it finds.
fn repository_record(root: &Path, repository: &Path) -> PathBuf {
    root.join(format!(
        "{:016x}.repository.json",
        fnv1a64(repository.as_os_str().as_encoded_bytes())
    ))
}

/// Persisted grant indexed by portable repository ID (`repo:<uuid>`), so a
/// repository relocated to a new mount path still locates its grant.
pub(crate) fn portable_repository_record(root: &Path, repo_id: &str) -> PathBuf {
    root.join(format!(
        "{:016x}.portable-repo.json",
        fnv1a64(repo_id.as_bytes())
    ))
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_hex<const N: usize>(hex: &str) -> Option<[u8; N]> {
    if hex.len() != N * 2 {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; N];
    for i in 0..N {
        let hi = (bytes[i * 2] as char).to_digit(16)? as u8;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)? as u8;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn load_or_create_signing_key(root: &Path) -> Result<ed25519_dalek::SigningKey, CommandError> {
    let key_path = root.join(PORTABLE_TRUST_KEY_FILE);
    if let Ok(meta) = fs::symlink_metadata(&key_path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("Portable trust key is not a regular file".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.mode() & 0o077 != 0 {
                return Err("Portable trust key has unsafe permissions".into());
            }
        }
        let raw = bounded_text(&key_path, 256)?;
        let secret = decode_hex::<32>(raw.trim())
            .ok_or_else(|| CommandError::from("Portable trust key is malformed"))?;
        return Ok(ed25519_dalek::SigningKey::from_bytes(&secret));
    }
    fs::create_dir_all(root).map_err(|e| format!("Cannot create trust store directory: {e}"))?;
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|e| format!("Cannot generate portable trust key: {e}"))?;
    let key = ed25519_dalek::SigningKey::from_bytes(&secret);
    let tmp = root.join(format!(
        ".{PORTABLE_TRUST_KEY_FILE}.tmp-{}",
        std::process::id()
    ));
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("Cannot create portable trust key: {e}"))?;
    file.write_all(format!("{}\n", encode_hex(&secret)).as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Cannot write portable trust key: {e}")
        })?;
    drop(file);
    fs::rename(&tmp, &key_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Cannot install portable trust key: {e}")
    })?;
    Ok(key)
}

fn load_verifying_key(root: &Path) -> Result<Option<ed25519_dalek::VerifyingKey>, CommandError> {
    let key_path = root.join(PORTABLE_TRUST_KEY_FILE);
    match fs::symlink_metadata(&key_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot inspect portable trust key: {e}").into()),
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Err("Portable trust key is not a regular file".into());
        }
        Ok(_meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if _meta.mode() & 0o077 != 0 {
                    return Err("Portable trust key has unsafe permissions".into());
                }
            }
        }
    }
    let raw = bounded_text(&key_path, 256)?;
    let secret = decode_hex::<32>(raw.trim())
        .ok_or_else(|| CommandError::from("Portable trust key is malformed"))?;
    Ok(Some(
        ed25519_dalek::SigningKey::from_bytes(&secret).verifying_key(),
    ))
}

fn portable_repo_signing_payload(repo_id: &str, issued_at: u64) -> String {
    format!("waylode-portable-trust-v1\n{repo_id}\n{issued_at}")
}

fn sign_portable_repo_token(
    root: &Path,
    repo_id: &str,
) -> Result<PortableTrustToken, CommandError> {
    use ed25519_dalek::Signer;
    let key = load_or_create_signing_key(root)?;
    let issued_at = now_secs();
    let payload = portable_repo_signing_payload(repo_id, issued_at);
    let sig = key.sign(payload.as_bytes());
    Ok(PortableTrustToken {
        version: PORTABLE_TOKEN_VERSION,
        repo_id: repo_id.to_owned(),
        issuer_pubkey_hex: encode_hex(key.verifying_key().as_bytes()),
        signature_hex: encode_hex(&sig.to_bytes()),
        issued_at,
    })
}

fn verify_portable_repo_token(root: &Path, token: &PortableTrustToken, live_repo_id: &str) -> bool {
    use ed25519_dalek::{Signature, Verifier};
    if token.version != PORTABLE_TOKEN_VERSION || token.repo_id != live_repo_id {
        return false;
    }
    let Ok(Some(verifying_key)) = load_verifying_key(root) else {
        return false;
    };
    if encode_hex(verifying_key.as_bytes()) != token.issuer_pubkey_hex {
        return false;
    }
    let Some(sig_bytes) = decode_hex::<64>(&token.signature_hex) else {
        return false;
    };
    let sig = Signature::from_bytes(&sig_bytes);
    let payload = portable_repo_signing_payload(&token.repo_id, token.issued_at);
    verifying_key.verify(payload.as_bytes(), &sig).is_ok()
}

fn portable_folder_signing_payload(folder_path: &Path, issued_at: u64) -> String {
    format!(
        "waylode-portable-folder-v1\n{}\n{issued_at}",
        folder_path.to_string_lossy()
    )
}

pub(super) fn sign_portable_folder_token(
    root: &Path,
    folder_path: &Path,
) -> Result<PortableFolderToken, CommandError> {
    use ed25519_dalek::Signer;
    let key = load_or_create_signing_key(root)?;
    let issued_at = now_secs();
    let payload = portable_folder_signing_payload(folder_path, issued_at);
    let sig = key.sign(payload.as_bytes());
    Ok(PortableFolderToken {
        version: PORTABLE_TOKEN_VERSION,
        folder_path: folder_path.to_path_buf(),
        issuer_pubkey_hex: encode_hex(key.verifying_key().as_bytes()),
        signature_hex: encode_hex(&sig.to_bytes()),
        issued_at,
    })
}

pub(super) fn verify_portable_folder_token(
    root: &Path,
    token: &PortableFolderToken,
    folder_path: &Path,
) -> bool {
    use ed25519_dalek::{Signature, Verifier};
    if token.version != PORTABLE_TOKEN_VERSION || token.folder_path != folder_path {
        return false;
    }
    let Ok(Some(verifying_key)) = load_verifying_key(root) else {
        return false;
    };
    if encode_hex(verifying_key.as_bytes()) != token.issuer_pubkey_hex {
        return false;
    }
    let Some(sig_bytes) = decode_hex::<64>(&token.signature_hex) else {
        return false;
    };
    let sig = Signature::from_bytes(&sig_bytes);
    let payload = portable_folder_signing_payload(&token.folder_path, token.issued_at);
    verifying_key.verify(payload.as_bytes(), &sig).is_ok()
}

/// Enforce local directory ownership and non-shared permissions before honoring
/// any portable trust token so cross-account tampering remains blocked.
fn require_private_directory_ownership(current: &Identity) -> Result<(), CommandError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: `geteuid` takes no arguments and cannot fail.
        let euid = unsafe { libc::geteuid() };
        for path in [
            &current.common_dir.path,
            &current.git_dir.path,
            &current.checkout.path,
        ] {
            let meta = fs::symlink_metadata(path).map_err(|e| {
                CommandError::from(format!(
                    "Cannot inspect repository directory {}: {e}",
                    path.display()
                ))
            })?;
            if meta.uid() != euid || !crate::fs_entry::writable_by_this_user_only(&meta) {
                return Err(format!(
                    "{SHARED_DIRECTORY}: refusing portable repository trust for {} because {} is \
                     owned by another account or writable by other users. Fix directory permissions \
                     so only your account can write to it.",
                    current.checkout.path.display(),
                    path.display()
                )
                .into());
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = current;
    }
    Ok(())
}

/// Where approvals were stored before the unit of trust became the repository:
/// one record per checkout, holding the whole inspected [`Identity`].
///
/// Still honoured, so upgrading does not silently re-prompt for every
/// repository a user already approved. It authorizes exactly the checkout it
/// named and nothing else — the family is only ever extended by a grant made
/// under the current scheme.
fn legacy_record(root: &Path, checkout: &Path) -> PathBuf {
    root.join(format!(
        "{:016x}.json",
        fnv1a64(checkout.as_os_str().as_encoded_bytes())
    ))
}

/// The hermetic store a test process shares, for tests in other modules.
#[cfg(test)]
pub(crate) fn persistent_root_for_test() -> PathBuf {
    persistent_root().expect("the hermetic store")
}

/// Reads a stored record, refusing anything that is not a plain regular file.
fn stored<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, CommandError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot read repository trust: {error}").into()),
        Ok(metadata) if !metadata.is_file() || metadata.file_type().is_symlink() => {
            return Err("Repository trust record is not a regular file".into())
        }
        Ok(_) => {}
    }
    serde_json::from_str(&bounded_text(path, MAX_RECORD)?)
        .map(Some)
        .map_err(|e| format!("Invalid repository trust record: {e}"))
        .map_err(CommandError::from)
}

const MIGRATION_IDLE: u8 = 0;
const MIGRATION_IN_FLIGHT: u8 = 1;
const MIGRATION_DONE: u8 = 2;

static MIGRATION_STATE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(MIGRATION_IDLE);
static MIGRATION_WAIT: OnceLock<(Mutex<u8>, std::sync::Condvar)> = OnceLock::new();

fn migration_wait() -> &'static (Mutex<u8>, std::sync::Condvar) {
    MIGRATION_WAIT.get_or_init(|| (Mutex::new(MIGRATION_IDLE), std::sync::Condvar::new()))
}

struct MigrationGuard;

impl Drop for MigrationGuard {
    fn drop(&mut self) {
        finish_async_migration();
    }
}

/// Arms the in-process migration barrier before window creation without doing
/// any disk I/O. Once armed, every trust read or mutation waits in
/// [`wait_for_migration`] until [`run_async_migration`] finishes.
pub(crate) fn begin_async_migration() {
    let (lock, _) = migration_wait();
    let mut state = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *state = MIGRATION_IN_FLIGHT;
    MIGRATION_STATE.store(MIGRATION_IN_FLIGHT, std::sync::atomic::Ordering::Release);
}

fn finish_async_migration() {
    let (lock, cvar) = migration_wait();
    let mut state = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *state = MIGRATION_DONE;
    MIGRATION_STATE.store(MIGRATION_DONE, std::sync::atomic::Ordering::Release);
    cvar.notify_all();
}

/// Runs [`migrate_store`] against the persistent trust store and releases the
/// once-barrier on completion (even on error or panic) so waiters never hang.
pub(crate) fn run_async_migration() {
    let _guard = MigrationGuard;
    match persistent_root_raw() {
        Ok(root) => {
            if let Err(error) = migrate_store(&root) {
                log::warn!(
                    target: "trust",
                    "repository trust migration failed: {error}",
                    error = error.message()
                );
            }
        }
        Err(error) => {
            log::warn!(
                target: "trust",
                "repository trust migration skipped: {error}",
                error = error.message()
            );
        }
    }
}

/// Blocks until any in-flight desktop startup migration finishes. Headless
/// binaries and tests that never arm the barrier see `MIGRATION_IDLE` on a
/// single atomic load and return immediately with zero lock contention.
pub(crate) fn wait_for_migration() {
    if MIGRATION_STATE.load(std::sync::atomic::Ordering::Acquire) != MIGRATION_IN_FLIGHT {
        return;
    }
    let (lock, cvar) = migration_wait();
    let mut state = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while *state == MIGRATION_IN_FLIGHT {
        state = cvar
            .wait(state)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

#[cfg(test)]
pub(crate) fn reset_migration_barrier_for_test() {
    let (lock, cvar) = migration_wait();
    let mut state = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *state = MIGRATION_IDLE;
    MIGRATION_STATE.store(MIGRATION_IDLE, std::sync::atomic::Ordering::Release);
    cvar.notify_all();
}

#[cfg(test)]
pub(crate) fn finish_migration_barrier_for_test() {
    finish_async_migration();
}

/// Internal root path resolver that does not wait on the migration barrier.
/// Only [`run_async_migration`] calls this directly to avoid self-deadlock.
fn persistent_root_raw() -> Result<PathBuf, CommandError> {
    #[cfg(test)]
    {
        Ok(crate::test_support::hermetic_config_dir().join("repository-trust-v1"))
    }
    #[cfg(not(test))]
    {
        crate::path_layout::resolve_state_entry("repository-trust-v1")
            .ok_or_else(|| "Cannot resolve Waylode repository trust storage".into())
    }
}

/// The `-v1` names the *storage layout* — a directory of per-record JSON files
/// — which has not changed; what a record contains carries its own version.
/// Renaming this would orphan the approvals [`legacy_record`] deliberately
/// still reads, which is the whole of the upgrade path.
pub(crate) fn persistent_root() -> Result<PathBuf, CommandError> {
    wait_for_migration();
    persistent_root_raw()
}

/// Legacy `GitPulse/repository-trust-v1` directory for read-only fallback while
/// `Waylode/repository-trust-v1` has not yet been created or migrated.
///
/// Disabled in tests and whenever an explicit config-dir / tool-config env var
/// is set so hermetic environments never bleed into the user's real profile.
fn legacy_persistent_root() -> Option<PathBuf> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        if crate::path_layout::any_override_active() {
            return None;
        }
        let primary = crate::path_layout::state_dir()?;
        let legacy = crate::tool_config::legacy_config_dir()?;
        (legacy != primary).then(|| legacy.join("repository-trust-v1"))
    }
}

/// Reads persisted trust from `primary`, falling back read-only to `legacy` ONLY
/// while `primary` does not yet exist on disk.
///
/// Once `primary` (`Waylode/repository-trust-v1`) exists — via migration or a
/// Waylode grant/revoke — it is strictly authoritative so revoking a repository
/// in Waylode can never be bypassed by a stale record in `GitPulse/`.
fn read_grant_with_fallback(
    primary: &Path,
    legacy: Option<&Path>,
    current: &Identity,
) -> Result<TrustScope, CommandError> {
    if primary.exists() {
        return read_grant(primary, current);
    }
    if let Some(legacy_root) = legacy.filter(|p| *p != primary && p.is_dir()) {
        return read_grant(legacy_root, current);
    }
    Ok(TrustScope::None)
}

/// Whether `grant` reaches `current`: the same repository, and either the
/// exact checkout that was approved or one that repository vouches for.
fn covers(grant: &Grant, current: &Identity) -> bool {
    grant.version == GRANT_VERSION
        && grant.repository.same_persisted_object(&current.common_dir)
        && (grant.approved.same_persisted_object(&current.checkout)
            || member_of_repository(current))
}

/// Whether `grant` reaches `current` via its signed portable trust token after
/// verifying local directory ownership and repository membership.
fn covers_portable(root: &Path, grant: &Grant, current: &Identity) -> Result<bool, CommandError> {
    let Some(token) = grant.portable.as_ref() else {
        return Ok(false);
    };
    if grant.version != GRANT_VERSION {
        return Ok(false);
    }
    let Some(live_repo_id) = crate::portable_repo_id::read_for_common_dir(&current.common_dir.path)
    else {
        return Ok(false);
    };
    if !verify_portable_repo_token(root, token, &live_repo_id) {
        return Ok(false);
    }
    // Always verify local directory ownership & non-shared permissions before
    // honoring any portable trust token.
    require_private_directory_ownership(current)?;
    Ok(member_of_repository(current))
}

/// What the persisted records reach for `current`.
///
/// The repository namespace is consulted first and wins outright: once a grant
/// under the current scheme covers this checkout, an older record for it is
/// spent history, not a downgrade.
fn record_candidates(stable: PathBuf, previous: PathBuf) -> Vec<PathBuf> {
    if stable == previous {
        vec![stable]
    } else {
        vec![stable, previous]
    }
}

fn repository_records(root: &Path, repository: &Path) -> Vec<PathBuf> {
    record_candidates(
        repository_record(root, repository),
        root.join(format!(
            "{:016x}.repository.json",
            default_hasher_digest(repository)
        )),
    )
}

fn legacy_records(root: &Path, checkout: &Path) -> Vec<PathBuf> {
    record_candidates(
        legacy_record(root, checkout),
        root.join(format!("{:016x}.json", default_hasher_digest(checkout))),
    )
}

/// Reads the stable filename first. A damaged stable record fails closed;
/// the previous `DefaultHasher` name is only used when the stable one is absent.
fn stored_first<T: serde::de::DeserializeOwned>(
    paths: &[PathBuf],
) -> Result<Option<T>, CommandError> {
    for path in paths {
        match stored::<T>(path)? {
            Some(value) => return Ok(Some(value)),
            None => continue,
        }
    }
    Ok(None)
}

fn persisted_difference(saved: &DirectoryIdentity, live: &DirectoryIdentity) -> Option<String> {
    let mut fields = Vec::new();
    if saved.path != live.path {
        fields.push("path");
    }
    if saved.created_ns != live.created_ns {
        fields.push("birth time");
    }
    #[cfg(unix)]
    if saved.inode != live.inode {
        fields.push("inode");
    }
    #[cfg(windows)]
    if saved.file_identity != live.file_identity {
        fields.push("file identity");
    }
    if fields.is_empty() {
        None
    } else {
        Some(fields.join(", "))
    }
}

fn warn_grant_mismatch(grant: &Grant, current: &Identity) {
    let mut reasons = Vec::new();
    if grant.version != GRANT_VERSION {
        reasons.push("version".to_string());
    }
    if let Some(fields) = persisted_difference(&grant.repository, &current.common_dir) {
        reasons.push(format!("repository {fields}"));
    }
    if let Some(fields) = persisted_difference(&grant.approved, &current.checkout) {
        reasons.push(format!("approved checkout {fields}"));
    } else if grant.version == GRANT_VERSION
        && grant.repository.same_persisted_object(&current.common_dir)
        && !member_of_repository(current)
    {
        reasons.push("checkout is not a member of the approved repository".to_string());
    }
    if !reasons.is_empty() {
        log::warn!(
            target: "trust",
            "stored repository approval does not match this checkout: {}",
            reasons.join("; ")
        );
    }
}

fn warn_legacy_mismatch(saved: &Identity, current: &Identity) {
    let mut reasons = Vec::new();
    if saved.version != 1 {
        reasons.push("version".to_string());
    }
    for (label, saved_dir, live_dir) in [
        ("checkout", &saved.checkout, &current.checkout),
        ("git dir", &saved.git_dir, &current.git_dir),
        ("repository", &saved.common_dir, &current.common_dir),
    ] {
        if let Some(fields) = persisted_difference(saved_dir, live_dir) {
            reasons.push(format!("{label} {fields}"));
        }
    }
    if !reasons.is_empty() {
        log::warn!(
            target: "trust",
            "stored checkout approval does not match this checkout: {}",
            reasons.join("; ")
        );
    }
}

fn read_grant(root: &Path, current: &Identity) -> Result<TrustScope, CommandError> {
    if let Some(grant) = stored_first::<Grant>(&repository_records(root, &current.common_dir.path))?
    {
        if covers(&grant, current) {
            return Ok(TrustScope::Repository);
        }
        if covers_portable(root, &grant, current)? {
            return Ok(TrustScope::Repository);
        }
        warn_grant_mismatch(&grant, current);
    }
    if let Some(live_repo_id) =
        crate::portable_repo_id::read_for_common_dir(&current.common_dir.path)
    {
        if let Some(grant) = stored::<Grant>(&portable_repository_record(root, &live_repo_id))? {
            if covers(&grant, current) || covers_portable(root, &grant, current)? {
                return Ok(TrustScope::Repository);
            }
            warn_grant_mismatch(&grant, current);
        }
    }
    let Some(saved) = stored_first::<Identity>(&legacy_records(root, &current.checkout.path))?
    else {
        return Ok(TrustScope::None);
    };
    // Exactly the checkout this record named. Reporting it as `Checkout`
    // widens nothing — it only stops the caller from mistaking a
    // pre-repository approval for family-wide coverage. Device is ignored;
    // inode, birth time, and path are not.
    if saved.version == 1 && saved.same_persisted(current) {
        Ok(TrustScope::Checkout)
    } else {
        warn_legacy_mismatch(&saved, current);
        Ok(TrustScope::None)
    }
}

/// What reaches a checkout, and what the answer was built from.
struct Resolution {
    scope: TrustScope,
    always_ask: bool,
    not_inert: Option<String>,
}

/// The order is the policy. A person's explicit approval, in this process or
/// stored, comes first and is untouched by anything below it. Then a person's
/// "always ask" for this repository, which overrides everything that follows:
/// revoking must mean something even where a rule would admit the repository
/// again. Then a trusted folder, then the inert test. The first two settle the
/// trusted repositories that make up the hot Git path without reading anything
/// else.
///
/// Both of the last two require the checkout to be a member of the repository,
/// as [`covers`] does, so a directory whose `.git` file merely names a folder-
/// trusted or inert common directory is not admitted on its say-so — its own
/// `config.worktree` lives outside anything examined here. Membership is read
/// where each of them admits, not once ahead of both (see [`resolve_in_with`]).
fn resolve(current: &Identity) -> Result<Resolution, CommandError> {
    wait_for_migration();
    let session = sessions()
        .lock()
        .map_err(|_| "Repository trust state is unavailable")?
        .get(&current.common_dir.path)
        .cloned();
    let done = |scope| Resolution {
        scope,
        always_ask: false,
        not_inert: None,
    };
    if session.is_some_and(|grant| covers(&grant, current)) {
        return Ok(done(TrustScope::Repository));
    }
    resolve_in(
        &persistent_root()?,
        legacy_persistent_root().as_deref(),
        current,
    )
}

/// [`resolve`] after the session table: the store under `root`, with the
/// pre-rename `legacy` store read exactly as [`read_grant_with_fallback`] reads
/// it. The folder and always-ask records only ever existed under `root`.
fn resolve_in(
    root: &Path,
    legacy: Option<&Path>,
    current: &Identity,
) -> Result<Resolution, CommandError> {
    resolve_in_with(root, legacy, current, &member_of_repository)
}

/// [`resolve_in`] with the membership read passed in, so a test can move the
/// filesystem between two of its reads.
///
/// Membership is read at each rung that admits on it: by [`folder::covering`]
/// (on entry, and again when a folder admits) and once more after the inert
/// test, whose own reads take time a rename can use. The last read is the
/// answer. A checkout that stops being a member after that last read is outside
/// what this can see; changing it needs write access to the checkout's own
/// `.git`, which a trusted folder requires to be this user's alone
/// (`folder::admits`), and the spawn re-checks against its pinned directory
/// where the path could be substituted by anyone else (`pin_and_admit`).
fn resolve_in_with(
    root: &Path,
    legacy: Option<&Path>,
    current: &Identity,
    member: &dyn Fn(&Identity) -> bool,
) -> Result<Resolution, CommandError> {
    let done = |scope| Resolution {
        scope,
        always_ask: false,
        not_inert: None,
    };
    let granted = match read_grant_with_fallback(root, legacy, current) {
        Ok(granted) => granted,
        // Shared-directory refusals are security blocks that approving the
        // repository cannot fix; propagate them directly so the caller sees
        // `REPOSITORY_DIRECTORY_IS_SHARED`.
        Err(error) if error.message().contains(SHARED_DIRECTORY) => return Err(error),
        // A record that is there and cannot be read is not "no record": reading
        // it again fails the same way, so propagating the error would leave the
        // repository neither grantable (the inspect that precedes a grant is
        // this very call) nor revocable, with no prompt to fix it. It asks
        // instead, and nothing below it (a folder, the inert test, a legacy
        // record) may answer for a record that could not be read. A new grant
        // replaces the unreadable file.
        Err(error) => {
            log::warn!(
                target: "trust",
                "a repository trust record could not be read, so this repository asks: {}",
                error.message()
            );
            return Ok(Resolution {
                scope: TrustScope::None,
                always_ask: true,
                not_inert: None,
            });
        }
    };
    if granted.runs_code() {
        return Ok(done(granted));
    }
    if always_ask::recorded(root, current)? {
        return Ok(Resolution {
            scope: TrustScope::None,
            always_ask: true,
            not_inert: None,
        });
    }
    match folder::covering(root, current, member)? {
        folder::Cover::Folder => return Ok(done(TrustScope::Folder)),
        folder::Cover::NotMember => return Ok(done(TrustScope::None)),
        folder::Cover::Uncovered => {}
    }
    let inert = inert::assess_repository(
        &current.common_dir.path,
        &current.git_dir.path,
        &current.checkout.path,
    );
    // Read again once the inert test's reads are done, whatever it found. A
    // checkout that is no longer a member is refused as a non-member is before
    // the reads: inert or not, it is not admitted, and a failing inert test on
    // the moved tree is not its reason, so none is given as if the repository's
    // own setup were the cause.
    if !member(current) {
        return Ok(done(TrustScope::None));
    }
    match inert {
        Ok(()) => Ok(done(TrustScope::Inert)),
        Err(reason) => Ok(Resolution {
            scope: TrustScope::None,
            always_ask: false,
            not_inert: Some(display_reason(&reason.0)),
        }),
    }
}

/// A reason a repository is not inert, made safe to show a person. It can quote
/// a file name from inside the repository (`hooks/<name>`), and a name is
/// whatever the repository's author made it: an escape sequence or a line break
/// in one would repaint a terminal or forge a line of a log. Control characters
/// are dropped and the length is bounded.
pub(crate) fn display_reason(reason: &str) -> String {
    const MAX_CHARS: usize = 200;
    let mut shown: String = reason.chars().filter(|c| !c.is_control()).collect();
    if shown.chars().count() > MAX_CHARS {
        shown = shown.chars().take(MAX_CHARS).collect();
        shown.push('…');
    }
    shown
}

/// What the trust store under `root` says about `repo_path`, read only. A
/// measurement over real repositories runs in a hermetic test process, whose
/// own store is empty; this mirrors the developer's approvals without writing
/// to their store.
#[cfg(test)]
pub(crate) fn trusted_by_store_at(root: &Path, repo_path: &str) -> Result<bool, CommandError> {
    read_grant(root, &identity(repo_path)?).map(TrustScope::runs_code)
}

/// Enumerates up to 64 existing checkout roots currently covered by persisted
/// (and, outside `#[cfg(test)]`, in-process session) repository trust grants,
/// verified against live directory identity and birth time without spawning Git.
pub(crate) fn approved_checkouts() -> Vec<PathBuf> {
    let Ok((effective, _)) = effective_read_root() else {
        return Vec::new();
    };
    let report = approved_checkouts_report_in(&effective, cfg!(not(test)));
    if report.more || report.store_truncated || report.folders_not_enumerated > 0 {
        // A list cut at its bound must not read as the whole set: the callers
        // go on to act on what they were given (cleanup candidates), and what
        // they were not given is not "clean".
        log::warn!(
            target: "trust",
            "approved repositories are a partial list: {}{}{}",
            if report.more { "more than 64 verifiable approvals exist, the rest were not examined; " } else { "" },
            if report.store_truncated { "the store has more records than were read; " } else { "" },
            if report.folders_not_enumerated > 0 {
                format!(
                    "{} trusted folder(s) are not enumerated, so repositories they cover are not listed",
                    report.folders_not_enumerated
                )
            } else {
                String::new()
            }
        );
    }
    report.checkouts
}

/// What an enumeration of approved checkouts found and what it did not look at.
#[derive(Debug, Default)]
pub(crate) struct ApprovedCheckouts {
    pub(crate) checkouts: Vec<PathBuf>,
    /// More verifiable approvals existed than the bound allows.
    pub(crate) more: bool,
    /// The store has more entries than were read.
    pub(crate) store_truncated: bool,
    /// Trusted folders in the store. A folder covers repositories without a
    /// record of their own, and enumerating those would be a walk of the folder,
    /// which this deliberately does not do.
    pub(crate) folders_not_enumerated: u32,
}

#[cfg(test)]
pub(crate) fn approved_checkouts_in(root: &Path, include_sessions: bool) -> Vec<PathBuf> {
    approved_checkouts_report_in(root, include_sessions).checkouts
}

pub(crate) fn approved_checkouts_report_in(
    root: &Path,
    include_sessions: bool,
) -> ApprovedCheckouts {
    const MAX_APPROVED_CHECKOUTS: usize = 64;
    let mut report = ApprovedCheckouts::default();
    fn push_grant(raw_candidates: &mut std::collections::BTreeSet<PathBuf>, grant: &Grant) {
        if grant.version == GRANT_VERSION {
            raw_candidates.insert(grant.approved.path.clone());
            if grant.repository.path.file_name() == Some(std::ffi::OsStr::new(".git")) {
                if let Some(parent) = grant.repository.path.parent() {
                    raw_candidates.insert(parent.to_path_buf());
                }
            }
        }
    }

    let mut raw_candidates = std::collections::BTreeSet::new();
    if include_sessions {
        if let Ok(guard) = sessions().lock() {
            for grant in guard.values() {
                push_grant(&mut raw_candidates, grant);
            }
        }
    }

    if let Ok(entries) = fs::read_dir(root) {
        for (examined, entry) in entries.flatten().enumerate() {
            if examined >= MAX_MIGRATION_ENTRIES {
                report.store_truncated = true;
                break;
            }
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if folder::is_record(name) {
                report.folders_not_enumerated += 1;
                continue;
            }
            if name.starts_with('.')
                || !name.ends_with(".json")
                || name.ends_with(".portable-repo.json")
            {
                continue;
            }
            if name.ends_with(".repository.json") {
                if let Ok(Some(grant)) = stored::<Grant>(&path) {
                    push_grant(&mut raw_candidates, &grant);
                }
            } else if let Ok(Some(saved)) = stored::<Identity>(&path) {
                if saved.version == 1 {
                    raw_candidates.insert(saved.checkout.path);
                }
            }
        }
    }

    let mut verified = Vec::new();
    let mut seen_common = std::collections::BTreeSet::new();
    for cand in raw_candidates {
        if verified.len() >= MAX_APPROVED_CHECKOUTS {
            report.more = true;
            break;
        }
        let Some(cand_str) = cand.to_str() else {
            continue;
        };
        let Ok(current) = identity(cand_str) else {
            continue;
        };
        if current.checkout == current.common_dir {
            // Bare repository has no working tree to scan for build outputs.
            continue;
        }
        let admitted_by_session = include_sessions
            && sessions()
                .lock()
                .ok()
                .and_then(|g| g.get(&current.common_dir.path).cloned())
                .is_some_and(|grant| covers(&grant, &current));
        let admitted =
            admitted_by_session || read_grant(root, &current).is_ok_and(TrustScope::runs_code);
        if admitted && seen_common.insert(current.common_dir.path) {
            verified.push(current.checkout.path);
        }
    }
    report.checkouts = verified;
    report
}

/// Pure lexical classification of `path` against `$HOME/Desktop`,
/// `$HOME/Documents`, and `$HOME/Downloads`. Never touches the filesystem so
/// listing trusted repositories never triggers a macOS TCC prompt.
pub(crate) fn classify_protected_folder(path: &Path, home: Option<&Path>) -> Option<String> {
    let home = home?;
    for folder in ["Desktop", "Documents", "Downloads"] {
        if path.starts_with(home.join(folder)) {
            return Some(folder.to_string());
        }
    }
    None
}

pub(crate) fn list_trusted_repositories_in(
    root: &Path,
    include_sessions: bool,
    home: Option<&Path>,
) -> Result<Vec<TrustedRepositoryEntry>, CommandError> {
    let mut by_path: std::collections::BTreeMap<String, (String, &'static str)> =
        std::collections::BTreeMap::new();

    let mut insert_entry = |path: &Path, identity: &Path, scope: &'static str| {
        let path_str = path.to_string_lossy().into_owned();
        let identity_str = identity.to_string_lossy().into_owned();
        if path_str.is_empty() {
            return;
        }
        match by_path.get(&path_str) {
            Some((_, existing_scope))
                if *existing_scope == "repository" && scope != "repository" => {}
            _ => {
                by_path.insert(path_str, (identity_str, scope));
            }
        }
    };

    if include_sessions {
        if let Ok(guard) = sessions().lock() {
            for grant in guard.values() {
                if grant.version == GRANT_VERSION {
                    insert_entry(&grant.approved.path, &grant.repository.path, "repository");
                }
            }
        }
    }

    match fs::read_dir(root) {
        Ok(entries) => {
            for entry in entries.take(MAX_MIGRATION_ENTRIES).flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.starts_with('.')
                    || !name.ends_with(".json")
                    || name.ends_with(".portable-repo.json")
                {
                    continue;
                }
                if name.ends_with(".repository.json") {
                    if let Ok(Some(grant)) = stored::<Grant>(&path) {
                        if grant.version == GRANT_VERSION {
                            insert_entry(
                                &grant.approved.path,
                                &grant.repository.path,
                                "repository",
                            );
                        }
                    }
                } else if let Ok(Some(saved)) = stored::<Identity>(&path) {
                    if saved.version == 1 {
                        insert_entry(&saved.checkout.path, &saved.common_dir.path, "checkout");
                    }
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("Cannot list trusted repositories: {error}").into());
        }
    }

    Ok(by_path
        .into_iter()
        .map(|(path, (identity, scope))| {
            let protected_folder = classify_protected_folder(Path::new(&path), home);
            let exists = if protected_folder.is_some() {
                None
            } else {
                Some(Path::new(&path).exists())
            };
            TrustedRepositoryEntry {
                path,
                identity,
                scope: scope.to_string(),
                exists,
                protected_folder,
            }
        })
        .collect())
}

#[cfg_attr(feature = "gui", tauri::command(async))]
pub fn cmd_list_trusted_repositories() -> Result<Vec<TrustedRepositoryEntry>, String> {
    let root = persistent_root().map_err(|e| e.message().to_string())?;
    let effective = if root.exists() {
        root
    } else if let Some(legacy) = legacy_persistent_root().filter(|p| p.is_dir()) {
        legacy
    } else {
        root
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    list_trusted_repositories_in(&effective, cfg!(not(test)), home.as_deref())
        .map_err(|e| e.message().to_string())
}

/// How many working trees this repository has, counted from its own registry.
///
/// Metadata only, and deliberately not `git worktree list`: this is read while
/// deciding whether the repository may run Git at all, so it must not be the
/// thing that runs it. A registry that cannot be listed counts as the one
/// working tree we are looking at, which makes an offer to extend disappear
/// rather than appear on a guess.
fn worktree_count(current: &Identity) -> u32 {
    let registry = current.common_dir.path.join("worktrees");
    let linked = match fs::read_dir(&registry) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|entry| entry.path().join("gitdir").is_file())
            .count(),
        Err(_) => 0,
    };
    // The main working tree is not in the registry; a bare repository has none
    // to add.
    let main = u32::from(current.checkout != current.common_dir);
    linked.try_into().unwrap_or(u32::MAX).saturating_add(main)
}

pub fn inspect(repo_path: &str) -> Result<TrustPreview, CommandError> {
    let current = identity(repo_path)?;
    let resolution = resolve(&current)?;
    Ok(TrustPreview {
        path: current.checkout.path.to_string_lossy().into_owned(),
        git_dir: current.git_dir.path.to_string_lossy().into_owned(),
        common_dir: current.common_dir.path.to_string_lossy().into_owned(),
        identity: serde_json::to_string(&current).map_err(|e| e.to_string())?,
        scope: resolution.scope,
        always_ask: resolution.always_ask,
        not_inert: resolution.not_inert,
        worktrees: worktree_count(&current),
    })
}

/// Metadata-only family resolution must not execute an unapproved sibling's
/// Git configuration merely to discover a shared ledger or watch directory.
pub(crate) fn git_directories(repo: &Path) -> Result<(PathBuf, PathBuf), CommandError> {
    let current = identity(repo.to_str().ok_or("Repository path is not UTF-8")?)?;
    Ok((current.git_dir.path, current.common_dir.path))
}

/// What `core.bare` is for the repository whose common Git directory is
/// `common_dir`, from its own `config` alone: `Some` only when that file decides
/// it (see [`inert::core_bare`] for every way it does not). A metadata read, so
/// it asks no question Git has to be started to answer.
#[cfg(unix)]
pub(crate) fn core_bare_of(common_dir: &Path) -> Option<bool> {
    let text = bounded_text(&common_dir.join("config"), inert::MAX_CONFIG_BYTES).ok()?;
    inert::core_bare(&text)
}

/// Where the config reader does not exist (see [`inert::core_bare`]) the files
/// decide nothing, so Git is always asked.
#[cfg(not(unix))]
pub(crate) fn core_bare_of(_common_dir: &Path) -> Option<bool> {
    None
}

/// Require a person's approval: a stored or session grant, or a trusted folder
/// the repository sits in. Called at admission and again at process spawn.
///
/// This is the default for every site, including the ones nobody has looked at
/// yet. Inert admission ([`require_git_safe`]) is opt-in, one site at a time, for
/// a site that runs Git or reads and nothing else.
pub fn require(repo: &Path) -> Result<(), CommandError> {
    require_identified(repo, false).map(|_| ())
}

/// Proof token that a Git repository checkout root has passed [`require`]
/// (explicit human approval or trusted folder membership — never inert-only
/// admission).
///
/// Because `TrustedRepoRoot` can only be constructed by
/// [`TrustedRepoRoot::require`], downstream launch orchestration
/// ([`crate::preflight_policy::LaunchCoordinator::enforce_launch_gate`]) and
/// collision-gate shim materialization accept `&TrustedRepoRoot` so missing a
/// trust check is a compile error rather than a runtime gap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedRepoRoot {
    root: PathBuf,
    common_dir: PathBuf,
}

impl TrustedRepoRoot {
    /// Verifies repository trust via [`require`] and returns a canonicalized
    /// admission token for `repo`.
    pub fn require(repo: &Path) -> Result<Self, CommandError> {
        let verified = require_identified(repo, false)?;
        Ok(Self {
            root: verified.checkout.path,
            common_dir: verified.common_dir.path,
        })
    }

    /// Returns the canonicalized repository checkout root path.
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Returns the canonicalized repository checkout root as a UTF-8 string.
    pub fn path_str(&self) -> std::borrow::Cow<'_, str> {
        self.root.to_string_lossy()
    }

    /// Returns the canonicalized common Git directory (`<git-common-dir>`).
    pub fn common_dir(&self) -> &Path {
        &self.common_dir
    }
}

/// Require enough for Git and Waylode's read tools: a person's approval, or an
/// inert repository (its own Git files name no program to run).
///
/// Only a site whose every effect is a Git process through `procguard`, a read,
/// or a write inside the Waylode-owned stores may call this. A script, an
/// install, an agent, a terminal, a copy of the repository's caches or
/// `.worktreeinclude` or a DevMap seed all stay on [`require`], which an inert
/// repository does not satisfy.
pub fn require_git_safe(repo: &Path) -> Result<(), CommandError> {
    require_identified(repo, true).map(|_| ())
}

/// The command that trusts `checkout` on a headless host, quoted for a shell and
/// in backticks, so every message that sends a person there spells it the same.
pub(crate) fn trust_command(checkout: &Path) -> String {
    let path = shown(checkout);
    command_text("waylode-mcp trust", &path, terminal_arg(&path))
}

/// The command that trusts a whole folder on a headless host, quoted like
/// [`trust_command`].
pub(crate) fn folder_trust_command(folder: &Path) -> String {
    let path = shown(folder);
    command_text("waylode-mcp trust --folder", &path, terminal_arg(&path))
}

/// `command` with `path` as its argument, as a person reads it in a refusal.
///
/// A trust command is one the person runs to grant trust, so a quoting that a
/// shell would expand could grant it to another repository (PowerShell reads
/// `"C:\src\x$y"` as `C:\src\x`). When no quoting is literal in every shell the
/// person may use (`quoted` is `None`), no runnable line is printed: the text
/// names the command with a `<path>` placeholder and the path beside it, to be
/// quoted by hand.
fn command_text(command: &str, path: &str, quoted: Option<String>) -> String {
    match quoted {
        Some(arg) => format!("`{command} {arg}`"),
        None => format!(
            "`{command} <path>` with <path> set to {path}, quoted by hand for their shell \
             (Waylode prints a runnable line only for a path whose every character \
             cmd.exe and PowerShell are documented to read literally)"
        ),
    }
}

/// A path as a refusal shows it to a person: on Windows without the verbatim
/// `\\?\` prefix [`identity`] resolves to (`plain_path_text`, which keeps it
/// only where no ordinary spelling exists). Display only: what a grant is keyed
/// by is untouched, and `waylode-mcp trust` resolves either spelling of a
/// checkout to the same identity, because [`directory`] canonicalizes first.
fn shown(path: &Path) -> String {
    crate::engine::process::plain_path_text(&path.display().to_string())
}

/// `arg` quoted for the terminal a person types it into, or `None` when no
/// quoting is safe: a POSIX shell's quoting off Windows (always possible), and
/// on Windows [`windows_terminal_arg`], because a POSIX single quote is a
/// literal character to `cmd.exe` (Waylode's own Windows terminal starts
/// `COMSPEC`, which is `cmd.exe`).
fn terminal_arg(arg: &str) -> Option<String> {
    #[cfg(windows)]
    {
        windows_terminal_arg(arg)
    }
    #[cfg(not(windows))]
    {
        Some(crate::harness::policy::shell_quote(arg))
    }
}

/// A Windows path quoted the one way both `cmd.exe` and PowerShell read as the
/// same single argument, or `None` when Waylode cannot show that they do.
///
/// An allowlist, not a denylist: a runnable line is printed only when every
/// character is one both shells are documented to take literally.
/// - Bare when the path is only ASCII letters, digits and `\ / : . - _`.
/// - Otherwise in double quotes when every character is a letter or digit
///   (any script: none is special to either shell) or one of
///   `space ( ) [ ] { } ' & , + = @ # ~`. PowerShell's language specification
///   (chapter 2, `expandable-string-part`) makes only `$`, a backtick and a
///   double-quote-character special inside an expandable string, and its
///   double-quote-characters are `"` and the curly U+201C, U+201D and U+201E, so
///   a path holding `”` would end the string early. `cmd.exe` lists the
///   characters above as the ones quotation marks protect, and still expands
///   `%NAME%` (and `!NAME!` under delayed expansion) inside them.
/// - `None` for anything else, for a path that ends in `\` (before the closing
///   quote the C runtime's argument parsing reads `\"` as a literal quote), and
///   for one that starts with `-` (an option, not a path).
///
/// String logic, so the rules are tested on every host.
#[cfg(any(windows, test))]
fn windows_terminal_arg(arg: &str) -> Option<String> {
    if arg.is_empty() || arg.starts_with('-') {
        return None;
    }
    let bare = arg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '\\' | '/' | ':' | '.' | '-' | '_'));
    if bare {
        return Some(arg.to_owned());
    }
    let literal_in_quotes = |c: char| {
        c.is_alphanumeric()
            || matches!(
                c,
                ' ' | '\\'
                    | '/'
                    | ':'
                    | '.'
                    | '-'
                    | '_'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '\''
                    | '&'
                    | ','
                    | '+'
                    | '='
                    | '@'
                    | '#'
                    | '~'
            )
    };
    (arg.chars().all(literal_in_quotes) && !arg.ends_with('\\')).then(|| format!("\"{arg}\""))
}

/// How a person trusts `checkout` in this build, as the start of a sentence:
/// the app on a desktop build, [`trust_command`] on a headless one. Third
/// person on purpose: this text reaches an agent through an MCP error or a hook
/// note, and what it must say to the agent is that this is not its step.
pub(crate) fn how_to_trust(headless: bool, checkout: &Path) -> String {
    if headless {
        format!(
            "The person who owns this host can run {} in their own terminal (an agent must \
             not run it)",
            trust_command(checkout)
        )
    } else {
        format!("Open {} in Waylode and trust it", shown(checkout))
    }
}

/// True in the build that has no desktop app to grant trust in.
pub(crate) const HEADLESS: bool = cfg!(not(feature = "gui"));

/// The words of a [`REQUIRED`] refusal. A pure function of `headless` so both
/// builds' text is tested in one: the desktop build points at the app, and the
/// headless build (no desktop will ever open) at `waylode-mcp trust`. The
/// marker that callers match on leads both.
///
/// `predates` says the repository's main checkout carries a pre-worktree
/// approval; it is only consulted for a linked worktree.
///
/// `parent` is the folder above the repository when a person could be offered to
/// trust that instead ([`folder::parent_offer`]); only the headless text names
/// it, because the desktop offers it as a second choice in its own prompt.
fn refusal_text(
    headless: bool,
    current: &Identity,
    predates: bool,
    parent: Option<&Path>,
) -> String {
    // Name the repository too when this is a linked worktree. One approval
    // covers the family, and the checkout a user can actually reach for is
    // more often the one the repository lives in than an agent's scratch
    // worktree — so saying only "open this path" sends them the long way
    // round, or nowhere at all when the worktree is gone by the time they read
    // it.
    let mut refusal = if headless {
        format!(
            "{REQUIRED}: Repository commands cannot run here until the person who owns this \
             host trusts it: they run {} in their own terminal. An agent must not run it. \
             There is no Waylode app here to open.",
            trust_command(&current.checkout.path)
        )
    } else {
        format!(
            "{REQUIRED}: Open {} in Waylode and trust it before running repository commands.",
            shown(&current.checkout.path)
        )
    };
    if let Some(parent) = parent.filter(|_| headless) {
        refusal.push_str(&format!(
            " To cover every repository in {} at once, they can run {} instead.",
            shown(parent),
            folder_trust_command(parent)
        ));
    }
    if current.git_dir != current.common_dir {
        refusal.push_str(&format!(
            " This is a linked worktree: approving any working tree of the repository at {} covers all of them.",
            shown(&current.common_dir.path)
        ));
        // The one case where a reader can have done everything right and still
        // be here. Telling someone who already approved this repository to go
        // approve it is advice they have followed and watched fail; naming the
        // older scheme is the difference between a dead end and one click.
        if predates {
            // Why they are being asked again, then the fallback — and nothing
            // else. The sentence above already says approving any working tree
            // covers the family, so the first line's "open this one and trust
            // it" is the cheap path in full; restating it here made the
            // message longer and said the same thing twice.
            //
            // The panel is named for the one case that path cannot serve: this
            // worktree is already gone by the time someone reads this. Naming
            // the button as it is actually labelled, and saying where it is,
            // is the difference between that and a hunt.
            if headless {
                refusal.push_str(
                    " That repository was approved before Waylode covered worktrees, \
                     so the earlier approval reaches only the checkout it named — \
                     which is why you are asked again here. Should this worktree be \
                     gone, run the same command on the repository's own checkout.",
                );
            } else {
                refusal.push_str(&format!(
                    " That repository was approved before Waylode covered worktrees, \
                     so the earlier approval reaches only the checkout it named — \
                     which is why you are asked again here. If this worktree is \
                     already gone, open that repository instead and use \
                     \"{EXTEND_TRUST_CONTROL}\" at the top of the left sidebar."
                ));
            }
        }
    }
    refusal
}

/// [`require`], returning the identity it validated.
///
/// Admission needs the identity itself, not just the verdict: it has to prove
/// that the object this grant was checked against is the same object the child
/// will be anchored to. Re-reading the path for that would be one more lookup a
/// rename could redirect, so the single sample that was approved is the one
/// that gets compared.
fn require_identified(repo: &Path, inert_enough: bool) -> Result<Identity, CommandError> {
    require_identified_with(repo, &|_| inert_enough)
}

/// The parent folder a headless refusal offers to trust, if any. Never offered
/// where a person's always-ask is recorded: a folder grant does not end an
/// always-ask, so the hint would send them to a command that changes nothing.
fn folder_offer(
    headless: bool,
    always_ask: bool,
    offer: &dyn Fn() -> Option<PathBuf>,
) -> Option<PathBuf> {
    if headless && !always_ask {
        offer()
    } else {
        None
    }
}

/// [`require_identified`], with the inert question put per repository: a person's
/// approval always satisfies it, and an inert repository does where
/// `inert_enough` says what is being run is covered. It is asked only for an
/// inert repository, so the hot path of an approved one never evaluates it.
fn require_identified_with(
    repo: &Path,
    inert_enough: &dyn Fn(&Identity) -> bool,
) -> Result<Identity, CommandError> {
    let current = identity(repo.to_str().ok_or("Repository path is not UTF-8")?)?;
    let resolution = resolve(&current)?;
    if resolution.scope.runs_code()
        || (resolution.scope == TrustScope::Inert && inert_enough(&current))
    {
        return Ok(current);
    }
    let predates = current.git_dir != current.common_dir && predates_worktree_coverage(&current);
    let parent = folder_offer(HEADLESS, resolution.always_ask, &|| {
        folder::parent_offer(&current.common_dir.path)
    });
    let mut refusal = refusal_text(HEADLESS, &current, predates, parent.as_deref());
    if resolution.scope == TrustScope::Inert {
        // Not a contradiction to be left for the reader to resolve: Git and the
        // read tools work here already, and this is the thing that does not.
        refusal.push_str(
            " Git and Waylode's read tools already work in this repository without approval, \
             because nothing in its Git setup runs code. What you asked for is neither: it \
             writes Waylode's own state, copies files or starts a program, so it needs your \
             approval.",
        );
    }
    // Typed where it is written: the desktop opens its trust prompt on this
    // kind, so no other text may be able to raise it (see `crate::ipc_error`).
    // The detail names the repository the refusal is about, so a command that
    // touched more than one cannot have the wrong tab flagged: the frontend can
    // compare `detail.path` with the tab it is acting on.
    let kind = crate::ipc_error::IpcErrorKind::RepositoryTrustRequired;
    let detail = serde_json::json!({
        "path": current.checkout.path.display().to_string(),
        "common_dir": current.common_dir.path.display().to_string(),
    });
    Err(CommandError::typed_with_detail(kind, refusal, detail))
}

/// Whether this repository's own main checkout carries a pre-repository
/// approval — the state in which a human has approved this repository and is
/// being refused anyway.
///
/// Best effort by construction: it answers a question about wording, never
/// about authority, so every way of not knowing is `false` and the caller
/// falls back to the generic message. The main working tree is the one that
/// holds the common directory, so it is `commondir`'s parent; that candidate
/// is then put through the same identity and membership proofs as any other
/// checkout rather than trusted for its shape.
fn predates_worktree_coverage(current: &Identity) -> bool {
    let Ok((effective, _)) = effective_read_root() else {
        return false;
    };
    approval_predates_worktree_coverage(&effective, current)
}

/// [`predates_worktree_coverage`] over a given store.
///
/// Split so the layout guard below can be exercised against a record that
/// actually exists. Tested through the real store it is unreachable: every
/// fixture repository is absent from it, so the final lookup answers `None`
/// whatever the guard did, and a test of the guard passes by accident. That
/// tautology survived a mutation that deleted the guard outright.
fn approval_predates_worktree_coverage(root: &Path, current: &Identity) -> bool {
    let Some(main) = current.common_dir.path.parent() else {
        return false;
    };
    let Some(main) = main.to_str() else {
        return false;
    };
    let Ok(main) = identity(main) else {
        return false;
    };
    // The candidate has to be *this* repository's main working tree: same
    // common directory, and holding it directly rather than pointing at it.
    // Without both, a neighbouring repository's approval would be offered as
    // the explanation for this refusal.
    if main.common_dir != current.common_dir || main.git_dir != main.common_dir {
        return false;
    }
    read_grant(root, &main) == Ok(TrustScope::Checkout)
}

/// Whether `message` is — or carries, once a caller has wrapped it — the
/// refusal [`require`] returns.
///
/// A refusal is not a verdict about the repository. It says this process was
/// never allowed to look, so nothing was examined and nothing was found
/// wanting. Callers that turn an error string into a category must ask here
/// rather than matching [`REQUIRED`] themselves: the one classifier that did
/// not ask fell through to its "we looked, and it is broken" arm and told
/// users that six perfectly valid checkouts were `[invalid_worktree]`.
///
/// A substring rather than a prefix test because the marker travels inside
/// whatever context its caller wrapped around it.
pub fn refused(message: &str) -> bool {
    message.contains(REQUIRED)
}

/// Runs `f` holding the trust directory's write lock.
///
/// Granting, revoking and migrating all rewrite the same directory, and each
/// is a check followed by an act: migration checks that a stable name is free
/// and then renames onto it, revocation walks a listing and deletes what names
/// the repository. Interleaved, a record renamed behind a revoke's listing
/// survives it and the repository is trusted again. One lock around each whole
/// act makes them take turns. It is an `flock` on a hidden file inside the
/// directory, so another process (a second app instance) takes turns too.
fn with_store_lock<T>(
    root: &Path,
    f: impl FnOnce() -> Result<T, CommandError>,
) -> Result<T, CommandError> {
    // Windows has no `flock` here, so threads of one process take turns on a
    // process-wide mutex instead; Unix needs only the file lock, which already
    // separates two descriptors in one process, and must not serialise
    // unrelated trust directories behind each other.
    #[cfg(not(unix))]
    let _local = {
        static LOCAL: Mutex<()> = Mutex::new(());
        LOCAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    let _file = lock_directory(root)?;
    f()
}

#[cfg(unix)]
fn lock_directory(root: &Path) -> Result<Option<File>, CommandError> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let lock = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(root.join(STORE_LOCK))
    {
        Ok(file) => file,
        // A directory that is not there holds no records to race over.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot lock repository trust storage: {error}").into()),
    };
    loop {
        // SAFETY: the descriptor is open for the duration of the call.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(Some(lock));
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("Cannot lock repository trust storage: {error}").into());
        }
    }
}

#[cfg(not(unix))]
fn lock_directory(root: &Path) -> Result<Option<File>, CommandError> {
    let lock_path = root.join(STORE_LOCK);
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
    {
        Ok(file) => file,
        // A directory that is not there holds no records to race over.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot lock repository trust storage: {error}").into()),
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(error) => {
                return Err(format!("Cannot lock repository trust storage: {error}").into());
            }
        }
    }
}

/// The lock file's name. A leading dot keeps it out of migration and listing.
const STORE_LOCK: &str = ".store.lock";

/// Renames `source` to `dest` and never replaces an existing `dest`: the
/// kernel refuses with `AlreadyExists` when the name is taken. `fs::rename`
/// replaces silently, which is how a grant saved between a free-name check and
/// the move would be overwritten.
#[cfg(target_os = "macos")]
fn rename_no_replace(source: &Path, dest: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    };
    let (from, to) = (c(source)?, c(dest)?);
    // SAFETY: both pointers are NUL-terminated strings that outlive the call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn rename_no_replace(source: &Path, dest: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    };
    let (from, to) = (c(source)?, c(dest)?);
    // SAFETY: both pointers are NUL-terminated strings that outlive the call.
    let done = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Elsewhere: a hard link fails when the name is taken, and the source is
/// removed only after it succeeded.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn rename_no_replace(source: &Path, dest: &Path) -> std::io::Result<()> {
    fs::hard_link(source, dest)?;
    fs::remove_file(source)
}

fn save_grant(root: &Path, current: &Grant) -> Result<(), CommandError> {
    save_record(
        root,
        &repository_record(root, &current.repository.path),
        current,
        |root| {
            if let Some(token) = current.portable.as_ref() {
                publish_locked(
                    root,
                    &portable_repository_record(root, &token.repo_id),
                    current,
                )?;
            }
            // An explicit grant of this repository is what ends an "always ask" for
            // it. Under the same lock as the write, so no reader sees the grant
            // gone and the ask back, or the other way round.
            always_ask::clear_locked(root, &current.repository.path)
        },
    )
}

/// Ensure a persisted trust grant for `repo_path` in `trust_root` carries a
/// signed portable trust token and is indexed by its portable repository ID.
/// Used by `workspace_pack` to upgrade legacy grants before archiving.
pub(crate) fn ensure_portable_grant_in(
    trust_root: &Path,
    repo_path: &Path,
) -> Result<Option<(PathBuf, PathBuf)>, CommandError> {
    let Some(repo_str) = repo_path.to_str() else {
        return Ok(None);
    };
    let current = identity(repo_str)?;
    let existing =
        stored_first::<Grant>(&repository_records(trust_root, &current.common_dir.path))?;
    let is_legacy_trusted = existing.is_none()
        && stored_first::<Identity>(&legacy_records(trust_root, &current.checkout.path))?
            .is_some_and(|saved| saved.version == 1 && saved.same_persisted(&current));
    if existing.is_none() && !is_legacy_trusted {
        return Ok(None);
    }
    let repo_id = crate::portable_repo_id::ensure_for_common_dir(&current.common_dir.path)
        .map_err(CommandError::from)?;
    let token = sign_portable_repo_token(trust_root, &repo_id)?;
    let grant = match existing {
        Some(mut g) if g.portable.is_some() => {
            if g.portable.as_ref().is_none_or(|t| t.repo_id != repo_id) {
                g.portable = Some(token);
            }
            g
        }
        Some(mut g) => {
            g.portable = Some(token);
            g
        }
        None => Grant {
            version: GRANT_VERSION,
            repository: current.common_dir.clone(),
            approved: current.checkout.clone(),
            granted_by: Some(GrantSource::Desktop),
            granted_at: Some(now_secs()),
            portable: Some(token),
        },
    };
    save_grant(trust_root, &grant)?;
    Ok(Some((
        trust_root.join(PORTABLE_TRUST_KEY_FILE),
        portable_repository_record(trust_root, &repo_id),
    )))
}

/// The one writer of the trust store. A grant, a trusted folder and an "always
/// ask" are different records in the same directory, so they share its lock, its
/// temporary-file-and-rename publish and its fsyncs rather than each growing a
/// second way to write. `then` runs under the lock, after the record is down.
fn save_record<T: Serialize>(
    root: &Path,
    path: &Path,
    record: &T,
    then: impl FnOnce(&Path) -> Result<(), CommandError>,
) -> Result<(), CommandError> {
    fs::create_dir_all(root).map_err(|e| format!("Cannot create repository trust storage: {e}"))?;
    with_store_lock(root, || {
        publish_locked(root, path, record)?;
        then(root)
    })
}

fn publish_locked<T: Serialize>(root: &Path, path: &Path, current: &T) -> Result<(), CommandError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temporary = root.join(format!(
        ".grant-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|e| format!("Cannot prepare repository trust: {e}"))?;
    let result = (|| {
        let data = serde_json::to_vec(current).map_err(|e| e.to_string())?;
        file.write_all(&data)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("Cannot save repository trust: {e}"))?;
        drop(file);
        fs::rename(&temporary, path)
            .map_err(|e| format!("Cannot publish repository trust: {e}"))?;
        // The file was synced above. The directory entry is what a crash
        // between rename and power loss drops, so the parent has to be synced
        // too. Windows commits the rename through the file's sync.
        #[cfg(unix)]
        {
            fs::File::open(root)
                .and_then(|dir| dir.sync_all())
                .map_err(|e| format!("Cannot persist repository trust directory: {e}"))?;
        }
        Ok(())
    })();
    if result.is_err() {
        if let Err(error) = fs::remove_file(&temporary) {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Cannot remove incomplete trust record: {error}");
            }
        }
    }
    result
}

/// The exact inspected identity must accompany a deliberate approval. A
/// session grant is useful to callers with an in-process approval UI and tests;
/// it uses the same identity checks and never grants another process authority.
pub fn grant(repo_path: &str, expected_identity: &str, remember: bool) -> Result<(), CommandError> {
    grant_as(repo_path, expected_identity, remember, GrantSource::Desktop)
}

/// [`grant`], recording which surface took the decision. `grant` is the
/// desktop's, so every caller that predates [`GrantSource`] records `Desktop`.
fn grant_as(
    repo_path: &str,
    expected_identity: &str,
    remember: bool,
    source: GrantSource,
) -> Result<(), CommandError> {
    if expected_identity.len() as u64 > MAX_RECORD {
        return Err("Repository identity is too large".into());
    }
    let current = identity(repo_path)?;
    if serde_json::to_string(&current).map_err(|e| e.to_string())? != expected_identity {
        return Err(
            "Repository changed while trust was being requested. Inspect and approve it again."
                .into(),
        );
    }
    let portable = if remember {
        let root = persistent_root()?;
        crate::portable_repo_id::ensure_for_common_dir(&current.common_dir.path)
            .ok()
            .and_then(|repo_id| sign_portable_repo_token(&root, &repo_id).ok())
    } else {
        None
    };
    let granted = Grant {
        version: GRANT_VERSION,
        repository: current.common_dir,
        approved: current.checkout,
        granted_by: Some(source),
        granted_at: Some(now_secs()),
        portable,
    };
    let (source_label, repository_path) = (source.as_str(), granted.repository.path.clone());
    let result = if remember {
        save_grant_with_fallback(
            &persistent_root()?,
            legacy_persistent_root().as_deref(),
            &granted,
        )
    } else {
        let mut grants = sessions()
            .lock()
            .map_err(|_| "Repository trust state is unavailable")?;
        admit_session_grant(&mut grants, granted)
    };
    if result.is_ok() {
        // After the write, so a grant that did not land is not logged as one.
        log::info!(
            target: "trust",
            "repository trust granted: source={source_label} remembered={remember} repository={}",
            repository_path.display()
        );
    }
    result
}

/// Records a session grant, within [`MAX_SESSION_GRANTS`].
///
/// A full table first sheds grants for directories that no longer exist
/// ([`prune_dead_session_grants`]); only a table full of live grants refuses.
fn admit_session_grant(
    grants: &mut HashMap<PathBuf, Grant>,
    granted: Grant,
) -> Result<(), CommandError> {
    if grants.len() >= MAX_SESSION_GRANTS && !grants.contains_key(&granted.repository.path) {
        prune_dead_session_grants(grants);
        if grants.len() >= MAX_SESSION_GRANTS {
            return Err("Too many session repository grants".into());
        }
    }
    grants.insert(granted.repository.path.clone(), granted);
    Ok(())
}

/// [`grant`] with `remember`, for a request that came from the webview.
///
/// Trust is what lets a repository's hooks, filters and tools run, so the
/// approval cannot be an in-page modal alone: script that reaches the IPC
/// bridge could skip it. `confirm` (the OS dialog in production) names the
/// exact directory and must say yes before anything is recorded.
pub fn grant_confirmed(
    repo_path: &str,
    expected_identity: &str,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<(), CommandError> {
    grant_confirmed_as(repo_path, expected_identity, GrantSource::Desktop, confirm)
}

/// [`grant_confirmed`] for a surface other than the desktop's dialog. The
/// confirmation still has to say yes before anything is recorded, and the
/// record names `source`.
pub fn grant_confirmed_as(
    repo_path: &str,
    expected_identity: &str,
    source: GrantSource,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<(), CommandError> {
    let preview = inspect(repo_path)?;
    let message = format!(
        "Trust the repository at:\n\n{}\n\nWaylode and its agents will be allowed to run \
         this repository's Git hooks, filters and tools on this computer. Only continue if you \
         trust everyone who can change it.",
        preview.path
    );
    if !confirm("Trust this repository?", &message) {
        return Err("Repository was not trusted: the approval was not confirmed".into());
    }
    grant_as(repo_path, expected_identity, true, source)
}

/// One stored approval, as `waylode-mcp trust --list` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantListing {
    /// The repository (common Git directory) the approval binds.
    pub repository: PathBuf,
    /// The checkout the person was looking at when they approved.
    pub approved: PathBuf,
    /// Who recorded it. A record without the field, and every pre-repository
    /// record, was written by the desktop, so it reads as `Desktop`.
    pub granted_by: GrantSource,
    /// When it was recorded, in Unix seconds. `None` for a record written
    /// before the field existed.
    pub granted_at: Option<u64>,
    /// Whether the directories on disk are still the ones the record names. A
    /// record that is not is history: it authorizes nothing.
    pub live: bool,
}

impl GrantListing {
    pub fn status(&self) -> &'static str {
        if self.live {
            "trusted"
        } else {
            "stale"
        }
    }
}

/// Every approval in the store, and how much of the store that is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrantList {
    pub grants: Vec<GrantListing>,
    /// Folders a person trusted: every repository inside one is trusted.
    pub folders: Vec<folder::FolderListing>,
    /// Repositories a person revoked, which neither the inert test nor a
    /// trusted folder admits until they approve them again.
    pub always_ask: Vec<always_ask::AlwaysAskListing>,
    /// More records exist than were read ([`MAX_MIGRATION_ENTRIES`]).
    pub truncated: bool,
    /// Records that are named like approvals but could not be read, so they
    /// authorize nothing and cannot be shown.
    pub unreadable: u32,
    /// How many of [`Self::unreadable`] are trusted-folder records, for a
    /// listing that shows folders alone.
    pub unreadable_folders: u32,
    /// The records came from the pre-rename store, which is read only while the
    /// current one does not exist. Say so, so a list is not taken for the
    /// current store's.
    pub from_legacy_store: bool,
}

/// The store a read looks at: the current one, or the pre-rename one while the
/// current does not exist yet. The one answer every reader shares, so a list, a
/// checkout enumeration and a wording check cannot each look somewhere else.
pub(crate) fn effective_read_root() -> Result<(PathBuf, bool), CommandError> {
    Ok(effective_root_of(
        persistent_root()?,
        legacy_persistent_root(),
    ))
}

/// [`effective_read_root`] over stated stores. `true` when it is the legacy one.
fn effective_root_of(primary: PathBuf, legacy: Option<PathBuf>) -> (PathBuf, bool) {
    if primary.exists() {
        return (primary, false);
    }
    match legacy.filter(|path| *path != primary && path.is_dir()) {
        Some(legacy) => (legacy, true),
        None => (primary, false),
    }
}

/// Lists the persisted approvals. Read only: it takes no lock and writes
/// nothing, and session grants (this process's own memory) are not in it.
pub fn list_grants() -> Result<GrantList, CommandError> {
    let (root, legacy) = effective_read_root()?;
    let mut list = list_grants_in(&root)?;
    list.from_legacy_store = legacy;
    Ok(list)
}

fn list_grants_in(root: &Path) -> Result<GrantList, CommandError> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(GrantList::default())
        }
        Err(error) => return Err(format!("Cannot list repository trust: {error}").into()),
    };
    let mut list = GrantList::default();
    let mut seen = std::collections::BTreeSet::new();
    let mut others = Vec::new();
    for (examined, entry) in entries.enumerate() {
        if examined >= MAX_MIGRATION_ENTRIES {
            list.truncated = true;
            break;
        }
        let Ok(entry) = entry else {
            list.unreadable += 1;
            continue;
        };
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        // Records of the kinds an older build does not know. They are read by
        // their own modules, which decide what they mean.
        if folder::is_record(name) || always_ask::is_record(name) {
            others.push(path);
            continue;
        }
        if !name.ends_with(".json") || name.ends_with(".portable-repo.json") {
            continue;
        }
        let listing = if name.ends_with(".repository.json") {
            match stored::<Grant>(&path) {
                Ok(Some(grant)) if grant.version == GRANT_VERSION => {
                    let live = approved_str(&grant.approved)
                        .and_then(|approved| identity(approved).ok())
                        .is_some_and(|current| covers(&grant, &current));
                    GrantListing {
                        repository: grant.repository.path,
                        approved: grant.approved.path,
                        granted_by: grant.granted_by.unwrap_or(GrantSource::Desktop),
                        granted_at: grant.granted_at,
                        live,
                    }
                }
                // An approval of another scheme version authorizes nothing here.
                Ok(_) => continue,
                Err(_) => {
                    list.unreadable += 1;
                    continue;
                }
            }
        } else {
            match stored::<Identity>(&path) {
                Ok(Some(saved)) if saved.version == 1 => {
                    let live = approved_str(&saved.checkout)
                        .and_then(|checkout| identity(checkout).ok())
                        .is_some_and(|current| saved.same_persisted(&current));
                    GrantListing {
                        repository: saved.common_dir.path,
                        approved: saved.checkout.path,
                        granted_by: GrantSource::Desktop,
                        granted_at: None,
                        live,
                    }
                }
                Ok(_) => continue,
                Err(_) => {
                    list.unreadable += 1;
                    continue;
                }
            }
        };
        if seen.insert((listing.repository.clone(), listing.approved.clone())) {
            list.grants.push(listing);
        }
    }
    list.grants
        .sort_by(|a, b| (&a.repository, &a.approved).cmp(&(&b.repository, &b.approved)));
    let (folders, unreadable_folders) = folder::list(&others);
    let (asks, unreadable_asks) = always_ask::list(root, &others);
    list.folders = folders;
    list.always_ask = asks;
    list.unreadable += unreadable_folders + unreadable_asks;
    list.unreadable_folders = unreadable_folders;
    Ok(list)
}

fn approved_str(directory: &DirectoryIdentity) -> Option<&str> {
    directory.path.to_str()
}

/// Filename digest written before record names moved to [`fnv1a64`].
///
/// Lookup still accepts it. New records and [`migrate_store`] do not.
fn default_hasher_digest(path: &Path) -> u64 {
    let mut key = DefaultHasher::new();
    path.hash(&mut key);
    key.finish()
}

/// Moves stored approvals onto the stable filenames [`repository_record`] and
/// [`legacy_record`] now derive, using the path stored inside each record.
///
/// At most [`MAX_MIGRATION_ENTRIES`] directory entries are examined. Symlinks,
/// fifos, corrupt files, oversized files, and anything that is not a trust
/// record stay where they are. A stable name that already holds a different
/// repository's record is not replaced. The desktop calls this once, off the
/// main thread. MCP and `gitpulsed` stay read-only and must not call it.
pub fn migrate_store(root: &Path) -> Result<(), CommandError> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Cannot migrate repository trust: {error}").into()),
    };
    // Snapshot first. Renaming while `read_dir` is still yielding is
    // unspecified, and a migrated name would otherwise be visited twice or
    // push a later record past the cap.
    let mut paths = Vec::new();
    let mut stopped_early = false;
    for entry in entries {
        let entry = entry.map_err(|error| format!("Cannot migrate repository trust: {error}"))?;
        if paths.len() == MAX_MIGRATION_ENTRIES {
            stopped_early = true;
            break;
        }
        paths.push(entry.path());
    }
    // One lock hold for the whole pass (a few hundred milliseconds for the
    // 4096-entry cap), so a revoke waits for it rather than interleaving with
    // it, and the lock is not re-taken per record.
    if let Err(error) = with_store_lock(root, || {
        for path in &paths {
            migrate_entry(root, path);
        }
        Ok(())
    }) {
        log::warn!(target: "trust", "repository trust migration did not run: {error}", error = error.message());
    }
    if stopped_early {
        log::warn!(
            target: "trust",
            "repository trust migration stopped after {MAX_MIGRATION_ENTRIES} entries; later records were left unchanged"
        );
    }
    Ok(())
}

fn migrate_entry(root: &Path, path: &Path) {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        log::warn!(target: "trust", "skipping repository trust entry with a non-UTF-8 name");
        return;
    };
    // `save_grant` publishes through a `.grant-*` temporary. Migration must
    // not rename that out from under the writer.
    if name.starts_with('.') {
        return;
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            log::warn!(
                target: "trust",
                "skipping repository trust entry {}: {error}",
                path.display()
            );
            return;
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        log::warn!(
            target: "trust",
            "skipping non-regular repository trust entry {}",
            path.display()
        );
        return;
    }
    // A trusted folder or an "always ask": named by the hash of the path it
    // binds, so there is nothing to move.
    if folder::is_record(name) || always_ask::is_record(name) {
        return;
    }
    if !name.ends_with(".json") {
        log::warn!(
            target: "trust",
            "skipping foreign repository trust entry {}",
            path.display()
        );
        return;
    }
    match stored::<Grant>(path) {
        Ok(Some(grant)) => {
            relocate_record(path, &repository_record(root, &grant.repository.path));
            return;
        }
        Ok(None) => return,
        Err(_) => {}
    }
    match stored::<Identity>(path) {
        Ok(Some(saved)) => relocate_record(path, &legacy_record(root, &saved.checkout.path)),
        Ok(None) => {}
        Err(error) => {
            log::warn!(
                target: "trust",
                "skipping unreadable repository trust entry {}: {error}",
                path.display(), error = error.message()
            );
        }
    }
}

fn relocate_record(source: &Path, dest: &Path) {
    if source == dest {
        return;
    }
    match rename_no_replace(source, dest) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => log::warn!(
            target: "trust",
            "leaving {} in place; stable record {} already exists",
            source.display(),
            dest.display()
        ),
        Err(error) => log::warn!(
            target: "trust",
            "cannot rename trust record {} to {}: {error}",
            source.display(),
            dest.display()
        ),
    }
}

/// Revocation blocks subsequent operations; already-started processes retain
/// the authority granted when they started and must be stopped separately.
///
/// It reaches the whole repository, because the grant did. Leaving one working
/// tree approved because it was approved under an older scheme, or before its
/// siblings, would make "revoked" mean "revoked except where you forgot" —
/// so every record naming this repository goes, not only the one keyed by it.
pub fn revoke(repo_path: &str) -> Result<(), CommandError> {
    revoke_with_fallback(
        &persistent_root()?,
        legacy_persistent_root().as_deref(),
        repo_path,
    )
}

/// Parent-level lock file serializing first-time legacy trust materialization
/// so concurrent `grant` / `revoke` calls cannot race on creating `primary`.
const MATERIALIZE_LOCK: &str = ".repository-trust-v1.materialize.lock";

fn with_materialize_lock<T>(
    parent: &Path,
    f: impl FnOnce() -> Result<T, CommandError>,
) -> Result<T, CommandError> {
    #[cfg(not(unix))]
    let _local = {
        static LOCAL: Mutex<()> = Mutex::new(());
        LOCAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    let lock_path = parent.join(MATERIALIZE_LOCK);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&lock_path)
        .map_err(|e| format!("Cannot lock repository trust materialization: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        loop {
            // SAFETY: descriptor is open for the duration of the call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                break;
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(
                    format!("Cannot lock repository trust materialization: {error}").into(),
                );
            }
        }
    }
    #[cfg(not(unix))]
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => {
                    return Err(
                        format!("Cannot lock repository trust materialization: {error}").into(),
                    );
                }
            }
        }
    }
    let _guard = file;
    f()
}

fn save_grant_with_fallback(
    primary: &Path,
    legacy: Option<&Path>,
    current: &Grant,
) -> Result<(), CommandError> {
    materialize_from_legacy_if_needed(primary, legacy)?;
    save_grant(primary, current)
}

/// Materializes `primary` from `legacy` when `primary` does not exist yet and
/// `legacy` holds records, so subsequent mutations (`grant` or `revoke`) make
/// `primary` strictly authoritative without hiding legacy approvals.
fn materialize_from_legacy_if_needed(
    primary: &Path,
    legacy: Option<&Path>,
) -> Result<(), CommandError> {
    if primary.exists() {
        return Ok(());
    }
    let Some(legacy_root) = legacy.filter(|p| *p != primary && p.is_dir()) else {
        return Ok(());
    };
    let parent = primary
        .parent()
        .ok_or("Cannot resolve repository trust parent directory")?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Cannot create repository trust parent directory: {e}"))?;
    with_materialize_lock(parent, || {
        if primary.exists() {
            return Ok(());
        }
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let staging = parent.join(format!(
            ".repository-trust-materialize-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let result = (|| -> Result<(), CommandError> {
            fs::create_dir_all(&staging)
                .map_err(|e| format!("Cannot stage repository trust migration: {e}"))?;
            let entries = fs::read_dir(legacy_root)
                .map_err(|e| format!("Cannot read legacy repository trust: {e}"))?;
            for entry in entries.take(MAX_MIGRATION_ENTRIES) {
                let entry =
                    entry.map_err(|e| format!("Cannot read legacy repository trust entry: {e}"))?;
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.starts_with('.')
                    || !name.ends_with(".json")
                    || name.ends_with(".portable-repo.json")
                {
                    continue;
                }
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.file_type().is_symlink() || !meta.is_file() {
                    continue;
                }
                let dst = staging.join(name);
                fs::copy(&path, &dst)
                    .map_err(|e| format!("Cannot copy legacy trust record {name}: {e}"))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&dst, fs::Permissions::from_mode(0o600));
                }
            }
            match fs::rename(&staging, primary) {
                Ok(()) => Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::DirectoryNotEmpty
                    ) || primary.exists() =>
                {
                    let _ = fs::remove_dir_all(&staging);
                    Ok(())
                }
                Err(error) => {
                    Err(format!("Cannot publish materialized trust store: {error}").into())
                }
            }
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    })
}

fn revoke_with_fallback(
    primary: &Path,
    legacy: Option<&Path>,
    repo_path: &str,
) -> Result<(), CommandError> {
    materialize_from_legacy_if_needed(primary, legacy)?;
    revoke_at(primary, repo_path)
}

fn revoke_at(root: &Path, repo_path: &str) -> Result<(), CommandError> {
    let repo = crate::engine::git_cli::validate_repo_path(repo_path)?;
    // A checkout that has already been removed cannot name its family any
    // more; revoking then falls back to the path itself, which is all that is
    // left to identify.
    let resolved = identity(repo_path).ok();
    let repository = resolved.as_ref().map(|id| id.common_dir.path.clone());
    // "Revoked" means "ask me", not "ask me unless a rule would admit it". The
    // record goes down first, before anything is removed, so a revoke that
    // cannot record it fails with the approvals still in place rather than
    // leaving a repository that nothing asks about.
    if let Some(resolved) = &resolved {
        fs::create_dir_all(root)
            .map_err(|e| format!("Cannot create repository trust storage: {e}"))?;
        with_store_lock(root, || {
            always_ask::write_locked(root, &resolved.common_dir)
        })?;
    }
    sessions()
        .lock()
        .map_err(|_| "Repository trust state is unavailable")?
        .retain(|key, grant| {
            Some(key.as_path()) != repository.as_deref() && grant.approved.path != repo
        });
    with_store_lock(root, || {
        forget_records(root, repository.as_deref(), &repo)?;
        forget_unreadable_named(root, repository.as_deref(), &repo)
    })?;
    crate::engine::gix_pool::evict_repository_family(&repo);
    crate::engine::worktree::evict_diff_stamps_for_repository(&repo);
    if let Some(common) = repository.as_deref() {
        crate::engine::gix_pool::evict_repository_family(common);
        crate::engine::worktree::evict_diff_stamps_for_repository(common);
    }
    log::info!(
        target: "trust",
        "repository trust revoked (now always asks): repository={}",
        repository.as_deref().unwrap_or(&repo).display()
    );
    Ok(())
}

/// Removes a record that is at one of the exact names this repository's or
/// checkout's record would have, and cannot be read. [`forget_records`] has to
/// leave an unreadable file alone because it cannot tell whose it is, but a file
/// at a name derived from this path is this path's: leaving it would keep the
/// repository wedged on a record nothing can parse (see `resolve_in`).
fn forget_unreadable_named(
    root: &Path,
    repository: Option<&Path>,
    checkout: &Path,
) -> Result<(), CommandError> {
    let mut names = legacy_records(root, checkout);
    if let Some(repository) = repository {
        names.extend(repository_records(root, repository));
    }
    for path in names {
        if stored::<serde_json::Value>(&path).is_err() {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("Cannot revoke repository trust: {error}").into()),
            }
        }
    }
    Ok(())
}

/// Deletes every stored approval that names this repository or this checkout.
///
/// Unreadable entries are left alone deliberately: a record this cannot parse
/// is one [`read_grant`] cannot parse either, so it authorizes nothing and
/// removing it would only be tidying. A directory that cannot be listed is a
/// different matter — the revocation would be silently partial, so it fails.
fn forget_records(
    root: &Path,
    repository: Option<&Path>,
    checkout: &Path,
) -> Result<(), CommandError> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Cannot revoke repository trust: {error}").into()),
    };
    for entry in entries {
        let path = entry
            .map_err(|error| format!("Cannot revoke repository trust: {error}"))?
            .path();
        let named = match stored::<Grant>(&path) {
            Ok(Some(grant)) => {
                Some(grant.repository.path.as_path()) == repository
                    || grant.approved.path == checkout
            }
            // Not a repository record, or not readable as one. A pre-repository
            // record still authorizes the single checkout it names.
            _ => matches!(
                stored::<Identity>(&path),
                Ok(Some(saved))
                    if Some(saved.common_dir.path.as_path()) == repository
                        || saved.checkout.path == checkout
            ),
        };
        if !named {
            continue;
        }
        if let Err(error) = fs::remove_file(&path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("Cannot revoke repository trust: {error}").into());
            }
        }
    }
    Ok(())
}

/// Whatever must outlive admission for the spawn to land where it was
/// admitted, so callers hold it across `spawn` on every platform.
///
/// What that amounts to differs, and the empty Unix shape is not an oversight:
/// there the guarantee travels inside the `Command` itself, as a `pre_exec`
/// closure owning the pinned descriptor, so nothing is left for the caller to
/// keep alive. On Windows it is these directory handles, whose share mode is
/// the only thing stopping a component of the path from being renamed while
/// the child starts.
pub(crate) struct AdmittedCwd {
    #[cfg(windows)]
    _pinned: Vec<std::fs::File>,
}

/// All bounded child processes share this last admission check. Global probes
/// get the executable volume's root, never an inherited repository directory.
/// A project tool's explicit directory is checked against its nearest repo.
///
/// How much trust that takes depends on the program: see [`covers_inert`]. Git
/// is covered by inert admission and nothing else is, so `npm`, `cargo`, `sh`,
/// an agent CLI or any other program started in an inert repository is refused
/// until a person approves it.
///
/// The directory is *pinned*, not merely inspected. `Command::current_dir`
/// stores a path and the operating system resolves it again at spawn, so
/// admitting the object a path names and then letting the spawn re-walk that
/// path authorizes one directory and runs in another: renaming any component
/// and leaving a symlink in its place redirects the child into a checkout that
/// was never approved, whose `core.fsmonitor` and aliases then execute. Every
/// directory is pinned, not only one already inside a repository — otherwise
/// the same substitution turns an unremarkable working directory into a
/// repository after the point where admission decided none was involved.
pub(crate) fn check_command(cmd: &mut std::process::Command) -> Result<AdmittedCwd, CommandError> {
    if cmd.get_current_dir().is_none() {
        let executable = std::env::current_exe()
            .and_then(|path| path.canonicalize())
            .map_err(|error| format!("Cannot resolve a neutral process directory: {error}"))?;
        let root = executable
            .ancestors()
            .last()
            .ok_or("Missing executable volume root")?;
        cmd.current_dir(root);
    }
    let cwd = cmd
        .get_current_dir()
        .ok_or("Missing process directory")?
        .to_path_buf();
    admit_directory(cmd, &cwd)
}

/// Resolve a directory, pin it, prove the pinned object is still the one the
/// path names, and require trust for whatever repository holds it.
///
/// One owner for that sequence: both the process seam and the PTY seam need
/// exactly it, and they differ only in what they can do about a path that
/// another principal could still substitute afterwards.
#[cfg(unix)]
fn pin_and_admit(
    cwd: &Path,
    program: Option<&std::ffi::OsStr>,
) -> Result<crate::fs_entry::PinnedDir, CommandError> {
    use std::os::unix::fs::MetadataExt;
    // Canonicalize first. A canonical path holds no symlink by construction,
    // so the no-follow walk below accepts every legitimate location — macOS
    // temporary directories under `/var`, a symlinked home — and refuses only
    // a component substituted *after* this resolution, which is the attack.
    let resolved = cwd
        .canonicalize()
        .map_err(|error| format!("Cannot resolve {}: {error}", cwd.display()))?;
    let pinned = crate::fs_entry::pin_dir_nofollow(&resolved)
        .map_err(|error| format!("Cannot pin process directory {}: {error}", cwd.display()))?;
    let held = pinned.dir.metadata().map_err(|e| e.to_string())?;
    let named = fs::metadata(&resolved).map_err(|e| e.to_string())?;
    if (held.dev(), held.ino()) != (named.dev(), named.ino()) {
        return Err("Process directory changed while it was being admitted".into());
    }
    let approved = match crate::engine::git_cli::find_git_root(&resolved) {
        Some(repo) => Some(require_identified_with(&repo, &|identity| {
            program.is_some_and(|program| covers_inert(program, identity))
        })?),
        None => None,
    };
    if !pinned.exclusive {
        // The child will be anchored to the pinned descriptor rather than to
        // the path, so the repository that was trusted has to be the pinned
        // object's OWN repository. `find_git_root` answers about the path, and
        // between the pin and that walk a rename can make the two describe
        // different trees — a swap that is reverted before the walk leaves the
        // descriptor inside an untrusted checkout while the path shows a
        // trusted one, or none at all. Reading it back through the descriptor
        // is the only answer a rename cannot reach.
        //
        // Paid only on this path, like the re-anchor itself: where every
        // component is beyond other users' reach the two walks cannot diverge,
        // and the ancestor walk would cost the hot `git` seam for nothing.
        let anchored = crate::fs_entry::repository_identity_of_pin(&pinned.dir)
            .map_err(|error| format!("Cannot identify the pinned repository: {error}"))?;
        let trusted = approved
            .as_ref()
            .map(|identity| (identity.checkout.device, identity.checkout.inode));
        if anchored != trusted {
            return Err(
                "Process directory changed while it was being admitted: the approved repository \
                 is not the one this process would run in"
                    .into(),
            );
        }
    }
    Ok(pinned)
}

/// The programs inert admission covers: Git, and nothing else.
///
/// An allowlist by program, because the decision is about what a child can do,
/// and a program's name is the one thing every caller states. Waylode's own
/// read-only binaries (`devmap`, `waylode-mcp`) are not here: none is spawned
/// in a repository's directory by an inert-covered path today, and one that
/// starts to be adds its name here with the call site that needs it.
///
/// Git is covered only as an absolute path that resolves to somewhere outside
/// the repository. A bare `git` is resolved through `PATH` by the child, and a
/// relative `PATH` entry (which `git_command` keeps rather than resolve) is
/// resolved against the repository directory it runs in, so a `git` the
/// repository carries could be the one that starts.
#[cfg(unix)]
const INERT_PROGRAMS: &[&str] = &["git"];

#[cfg(unix)]
fn is_inert_program_name(path: &Path) -> bool {
    let named = path.file_name().and_then(|name| name.to_str());
    let named = named.map(|name| name.strip_suffix(".exe").unwrap_or(name));
    named.is_some_and(|name| INERT_PROGRAMS.contains(&name))
}

/// The name is checked twice: on the path as given, and on the file it
/// resolves to. A link named `git` that points at another program is that
/// program, and the program is what runs.
#[cfg(unix)]
fn covers_inert(program: &std::ffi::OsStr, identity: &Identity) -> bool {
    let path = Path::new(program);
    if !path.is_absolute() || !is_inert_program_name(path) {
        return false;
    }
    match path.canonicalize() {
        Ok(real) => {
            is_inert_program_name(&real)
                && !real.starts_with(&identity.checkout.path)
                && !real.starts_with(&identity.common_dir.path)
        }
        Err(_) => false,
    }
}

/// Admit a directory for an interface that cannot re-anchor its own child.
///
/// A `std::process::Command` can be handed the pinned descriptor and corrected
/// after the fact; a PTY cannot. `portable_pty` builds the command itself,
/// owns the only `pre_exec` hook on it, and exposes no slave descriptor, so
/// the child's working directory comes from resolving the path and nothing can
/// fix it afterwards. Where the path is provably beyond another principal's
/// reach that resolution is safe. Where it is not, this refuses: starting a
/// long-lived interactive session in a directory that may have been swapped
/// between approval and launch is the one outcome the gate exists to prevent,
/// and there is no correcting hook to fall back on.
pub(crate) fn require_unsubstitutable_dir(dir: &Path) -> Result<AdmittedCwd, CommandError> {
    #[cfg(unix)]
    {
        // No program: a terminal runs whatever the person or an agent types, so
        // it needs a person's approval whatever the repository's own files say.
        let pinned = pin_and_admit(dir, None)?;
        if let Some(holder) = pinned.shared_holder {
            return Err(format!(
                "{SHARED_DIRECTORY}: cannot start a session in {} because {} is writable by other \
                 users, so that path can be pointed at a different directory after this checkout \
                 is approved. Approving the repository again will not change this — remove group \
                 and other write access from that directory, or set its sticky bit.",
                dir.display(),
                holder.display()
            )
            .into());
        }
        Ok(AdmittedCwd {})
    }
    #[cfg(windows)]
    {
        // Windows holds the path open instead: the pinned chain omits
        // FILE_SHARE_DELETE, so no component can be renamed while the caller
        // keeps this guard alive across the spawn.
        admit_directory_windows(dir)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = dir;
        Err("Process admission cannot pin a directory on this platform".into())
    }
}

/// The pinned descriptor and the path must name the same object, or a
/// component moved between the two resolutions and neither answer describes
/// what would run.
#[cfg(unix)]
fn admit_directory(
    cmd: &mut std::process::Command,
    cwd: &Path,
) -> Result<AdmittedCwd, CommandError> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let pinned = pin_and_admit(cwd, Some(cmd.get_program()))?;
    if pinned.exclusive {
        // Nobody outside this user can rename a component of this path, so the
        // spawn's own resolution reaches the object just admitted. Re-anchoring
        // anyway would buy nothing and cost the `posix_spawn` fast path: a
        // `pre_exec` closure forces `fork` + `exec` of a process holding the
        // parent's whole address space, measured at +123% per spawn by
        // `benches/process_spawn.rs`, on the seam every `git` call goes through.
        return Ok(AdmittedCwd {});
    }
    // A shared ancestor can be substituted by someone else between here and the
    // spawn, so stop trusting the path and hand the child the descriptor.
    let dir = pinned.dir;
    // SAFETY: `fchdir` is async-signal-safe and the closure allocates nothing,
    // takes no lock, and touches no other state — the only requirements between
    // `fork` and `exec`. The descriptor stays open until exec closes it.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fchdir(dir.as_raw_fd()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(AdmittedCwd {})
}

#[cfg(windows)]
fn admit_directory(
    _cmd: &mut std::process::Command,
    cwd: &Path,
) -> Result<AdmittedCwd, CommandError> {
    admit_directory_windows(cwd)
}

#[cfg(windows)]
fn admit_directory_windows(cwd: &Path) -> Result<AdmittedCwd, CommandError> {
    // Canonical first, for the reason the Unix arm gives: `pin_directory`
    // refuses a reparse point, and a junction anywhere in the caller's spelling
    // is ordinary, not hostile.
    let resolved = cwd
        .canonicalize()
        .map_err(|error| format!("Cannot resolve {}: {error}", cwd.display()))?;
    let pinned = crate::fs_entry::pin_dir_chain(&resolved, false)
        .map_err(|error| format!("Cannot pin process directory {}: {error}", cwd.display()))?;
    let leaf = pinned.last().ok_or("Missing pinned process directory")?;
    let held = crate::fs_entry::windows_file_identity(leaf)
        .map_err(|error| format!("Cannot identify process directory: {error}"))?;
    let named = crate::fs_entry::pin_directory(&resolved)
        .and_then(|handle| crate::fs_entry::windows_file_identity(&handle))
        .map_err(|error| format!("Cannot identify process directory: {error}"))?;
    if held != named {
        return Err("Process directory changed while it was being admitted".into());
    }
    if let Some(repo) = crate::engine::git_cli::find_git_root(&resolved) {
        require(&repo)?;
    }
    // The handles stay open across the spawn: without FILE_SHARE_DELETE no
    // component of this path can be renamed or removed while the child starts.
    // That also removes the reason the Unix arm reads the repository back
    // through the pinned descriptor: the pin is taken before this trust check,
    // and nothing can rename a component while it is held, so the path cannot
    // come to mean something else between the two reads.
    Ok(AdmittedCwd { _pinned: pinned })
}

#[cfg(not(any(unix, windows)))]
fn admit_directory(
    _cmd: &mut std::process::Command,
    _cwd: &Path,
) -> Result<AdmittedCwd, CommandError> {
    Err("Process admission cannot pin a directory on this platform".into())
}

// ---------------------------------------------------------------------------
// Offline workspace migration helpers (`workspace::migrate`)
// ---------------------------------------------------------------------------

/// One staged trust-record update ready for atomic publication.
#[derive(Clone, Debug)]
pub(crate) struct StagedTrustRecord {
    pub old_path: PathBuf,
    pub new_path: PathBuf,
    pub payload: Vec<u8>,
}

/// Complete, validated set of trust-record rewrites produced by
/// [`stage_rebind_trust_store`] before any live file is modified.
#[derive(Clone, Debug, Default)]
pub(crate) struct StagedTrustRebind {
    pub updates: Vec<StagedTrustRecord>,
    pub repo_grants_restamped: usize,
    pub legacy_grants_restamped: usize,
    pub folder_grants_restamped: usize,
}

/// Component-wise path prefix rewrite: if `path` equals `old_root` or lies
/// beneath it, returns `new_root` joined with the relative tail.
fn rewrite_path_prefix(path: &Path, old_root: &Path, new_root: &Path) -> Option<PathBuf> {
    let tail = path.strip_prefix(old_root).ok()?;
    if tail.as_os_str().is_empty() {
        Some(new_root.to_path_buf())
    } else {
        Some(new_root.join(tail))
    }
}

/// Refuses to re-stamp any directory owned by another user or writable by
/// other local principals (shared directory).
fn require_private_rebind_dir(dir: &Path) -> Result<(), String> {
    if let Some(reason) = folder::ownership_refusal_here(dir) {
        return Err(format!(
            "{SHARED_DIRECTORY}: refusing to re-stamp trust for {}: {reason}",
            dir.display()
        ));
    }
    Ok(())
}

/// Validates a single trust-store record's JSON and schema version during
/// offline archive import before any live file is touched.
pub(crate) fn validate_trust_record_bytes(file_name: &str, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() as u64 > MAX_RECORD {
        return Err(format!(
            "trust record {file_name} exceeds maximum size ({MAX_RECORD} bytes)"
        ));
    }
    if file_name.ends_with(".repository.json") {
        let grant: Grant = serde_json::from_slice(bytes)
            .map_err(|e| format!("invalid repository trust record {file_name}: {e}"))?;
        if grant.version != GRANT_VERSION {
            return Err(format!(
                "unsupported repository trust record version {} in {file_name} (expected {GRANT_VERSION})",
                grant.version
            ));
        }
        Ok(())
    } else if file_name.ends_with(folder::SUFFIX) {
        let record: folder::Record = serde_json::from_slice(bytes)
            .map_err(|e| format!("invalid trusted-folder record {file_name}: {e}"))?;
        if record.kind != folder::KIND || record.schema != folder::SCHEMA {
            return Err(format!(
                "unsupported trusted-folder record kind={:?} schema={} in {file_name}",
                record.kind, record.schema
            ));
        }
        Ok(())
    } else if file_name.ends_with(".json") {
        let legacy: Identity = serde_json::from_slice(bytes)
            .map_err(|e| format!("invalid legacy checkout trust record {file_name}: {e}"))?;
        if legacy.version != 1 {
            return Err(format!(
                "unsupported legacy trust record version {} in {file_name} (expected 1)",
                legacy.version
            ));
        }
        Ok(())
    } else if file_name.ends_with(".always-ask") {
        let _: serde_json::Value = serde_json::from_slice(bytes)
            .map_err(|e| format!("invalid always-ask trust record {file_name}: {e}"))?;
        Ok(())
    } else {
        Err(format!("unrecognized trust record file name {file_name:?}"))
    }
}

/// Reads `trust_root`, validates every matching repository, legacy, and folder
/// trust record, checks destination ownership and private permissions, and
/// produces staged payloads without mutating any live file on disk.
pub(crate) fn stage_rebind_trust_store(
    trust_root: &Path,
    old_root: &Path,
    new_root: &Path,
) -> Result<StagedTrustRebind, String> {
    if !trust_root.exists() {
        return Ok(StagedTrustRebind::default());
    }
    let dir_meta = fs::symlink_metadata(trust_root)
        .map_err(|e| format!("cannot inspect trust store {}: {e}", trust_root.display()))?;
    if !dir_meta.is_dir() || dir_meta.file_type().is_symlink() {
        return Err(format!(
            "trust store {} is not a regular directory",
            trust_root.display()
        ));
    }

    let same_path_rebuild = old_root == new_root;
    let mut staged = StagedTrustRebind::default();
    let entries = fs::read_dir(trust_root)
        .map_err(|e| format!("cannot read trust store {}: {e}", trust_root.display()))?;

    for (idx, entry_res) in entries.enumerate() {
        if idx >= MAX_MIGRATION_ENTRIES {
            return Err(format!(
                "trust store {} exceeds maximum entry cap ({MAX_MIGRATION_ENTRIES})",
                trust_root.display()
            ));
        }
        let entry = entry_res.map_err(|e| format!("cannot read trust store entry: {e}"))?;
        let file_name_os = entry.file_name();
        let Some(file_name) = file_name_os.to_str() else {
            continue;
        };
        if file_name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| format!("cannot inspect trust record {}: {e}", path.display()))?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(format!(
                "refusing non-regular trust record {}",
                path.display()
            ));
        }

        if file_name.ends_with(".repository.json") {
            let mut grant: Grant = stored(&path)
                .map_err(CommandError::into_message)?
                .ok_or_else(|| format!("trust record {} disappeared", path.display()))?;
            if grant.version != GRANT_VERSION {
                return Err(format!(
                    "unsupported repository trust record version {} in {} (expected {GRANT_VERSION})",
                    grant.version,
                    path.display()
                ));
            }
            let new_repo = rewrite_path_prefix(&grant.repository.path, old_root, new_root);
            let new_approved = rewrite_path_prefix(&grant.approved.path, old_root, new_root);
            if new_repo.is_none() && new_approved.is_none() {
                continue;
            }
            let repo_target = new_repo.unwrap_or_else(|| grant.repository.path.clone());
            let approved_target = new_approved.unwrap_or_else(|| grant.approved.path.clone());
            require_private_rebind_dir(&repo_target)?;
            require_private_rebind_dir(&approved_target)?;
            grant.repository = directory(&repo_target).map_err(CommandError::into_message)?;
            grant.approved = directory(&approved_target).map_err(CommandError::into_message)?;
            let new_path = repository_record(trust_root, &grant.repository.path);
            let payload = serde_json::to_vec(&grant)
                .map_err(|e| format!("failed to serialize repository trust grant: {e}"))?;
            staged.updates.push(StagedTrustRecord {
                old_path: path,
                new_path,
                payload,
            });
            staged.repo_grants_restamped += 1;
        } else if file_name.ends_with(folder::SUFFIX) {
            let mut record: folder::Record = stored(&path)
                .map_err(CommandError::into_message)?
                .ok_or_else(|| format!("trusted-folder record {} disappeared", path.display()))?;
            if record.kind != folder::KIND || record.schema != folder::SCHEMA {
                return Err(format!(
                    "unsupported trusted-folder record kind={:?} schema={} in {}",
                    record.kind,
                    record.schema,
                    path.display()
                ));
            }
            let target_folder = if let Some(rewritten) =
                rewrite_path_prefix(&record.folder.path, old_root, new_root)
            {
                rewritten
            } else if same_path_rebuild && old_root.starts_with(&record.folder.path) {
                record.folder.path.clone()
            } else {
                continue;
            };
            require_private_rebind_dir(&target_folder)?;
            record.folder = directory(&target_folder).map_err(CommandError::into_message)?;
            let new_path = folder::record_path(trust_root, &record.folder.path);
            let payload = serde_json::to_vec(&record)
                .map_err(|e| format!("failed to serialize trusted-folder record: {e}"))?;
            staged.updates.push(StagedTrustRecord {
                old_path: path,
                new_path,
                payload,
            });
            staged.folder_grants_restamped += 1;
        } else if file_name.ends_with(".json") {
            let mut legacy: Identity = stored(&path)
                .map_err(CommandError::into_message)?
                .ok_or_else(|| format!("legacy trust record {} disappeared", path.display()))?;
            if legacy.version != 1 {
                return Err(format!(
                    "unsupported legacy trust record version {} in {} (expected 1)",
                    legacy.version,
                    path.display()
                ));
            }
            let new_checkout = rewrite_path_prefix(&legacy.checkout.path, old_root, new_root);
            let new_git = rewrite_path_prefix(&legacy.git_dir.path, old_root, new_root);
            let new_common = rewrite_path_prefix(&legacy.common_dir.path, old_root, new_root);
            if new_checkout.is_none() && new_git.is_none() && new_common.is_none() {
                continue;
            }
            let checkout_target = new_checkout.unwrap_or_else(|| legacy.checkout.path.clone());
            let git_target = new_git.unwrap_or_else(|| legacy.git_dir.path.clone());
            let common_target = new_common.unwrap_or_else(|| legacy.common_dir.path.clone());
            require_private_rebind_dir(&checkout_target)?;
            require_private_rebind_dir(&git_target)?;
            require_private_rebind_dir(&common_target)?;
            legacy.checkout = directory(&checkout_target).map_err(CommandError::into_message)?;
            legacy.git_dir = directory(&git_target).map_err(CommandError::into_message)?;
            legacy.common_dir = directory(&common_target).map_err(CommandError::into_message)?;
            let new_path = legacy_record(trust_root, &legacy.checkout.path);
            let payload = serde_json::to_vec(&legacy)
                .map_err(|e| format!("failed to serialize legacy trust record: {e}"))?;
            staged.updates.push(StagedTrustRecord {
                old_path: path,
                new_path,
                payload,
            });
            staged.legacy_grants_restamped += 1;
        }
    }

    Ok(staged)
}

/// Atomically publishes every staged trust record under the trust store lock,
/// removing superseded hash filenames only after the replacement is synced.
pub(crate) fn commit_staged_trust_rebind(
    trust_root: &Path,
    staged: &StagedTrustRebind,
) -> Result<(), String> {
    if staged.updates.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(trust_root)
        .map_err(|e| format!("cannot create trust store {}: {e}", trust_root.display()))?;
    with_store_lock(trust_root, || {
        for update in &staged.updates {
            let value: serde_json::Value = serde_json::from_slice(&update.payload)
                .map_err(|e| format!("invalid staged trust payload: {e}"))?;
            publish_locked(trust_root, &update.new_path, &value)?;
        }
        for update in &staged.updates {
            if update.old_path != update.new_path {
                if let Err(err) = fs::remove_file(&update.old_path) {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        return Err(format!(
                            "cannot remove superseded trust record {}: {err}",
                            update.old_path.display()
                        )
                        .into());
                    }
                }
            }
        }
        Ok(())
    })
    .map_err(CommandError::into_message)
}

/// Helper for tests and CLI diagnostics to check whether `trust_root` admits
/// `repo_path` via a repository grant or trusted folder without consulting
/// process-global session state.
pub(crate) fn check_persisted_trust_at(
    trust_root: &Path,
    repo_path: &Path,
) -> Result<TrustScope, String> {
    let repo_str = repo_path
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 repository path {}", repo_path.display()))?;
    let current = identity(repo_str).map_err(CommandError::into_message)?;
    let direct = read_grant(trust_root, &current).map_err(CommandError::into_message)?;
    if direct.runs_code() {
        return Ok(direct);
    }
    match folder::covering(trust_root, &current, &member_of_repository)
        .map_err(CommandError::into_message)?
    {
        folder::Cover::Folder => Ok(TrustScope::Folder),
        folder::Cover::Uncovered | folder::Cover::NotMember => Ok(TrustScope::None),
    }
}

#[cfg(test)]
pub(crate) fn grant_in_store_for_test(root: &Path, repo_path: &Path) -> Result<(), CommandError> {
    let repo_str = repo_path
        .to_str()
        .ok_or_else(|| CommandError::plain("non-utf8 repo path"))?;
    let id = identity(repo_str)?;
    save_grant(
        root,
        &Grant {
            version: GRANT_VERSION,
            repository: id.common_dir.clone(),
            approved: id.checkout.clone(),
            granted_by: Some(GrantSource::Desktop),
            granted_at: Some(now_secs()),
            portable: None,
        },
    )?;
    ensure_portable_grant_in(root, repo_path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    /// A grant for `path`'s real identity, under `path` as its key.
    fn grant_at(identity: &DirectoryIdentity, path: PathBuf) -> Grant {
        let mut repository = identity.clone();
        repository.path = path;
        Grant {
            version: GRANT_VERSION,
            repository: repository.clone(),
            approved: repository,
            granted_by: None,
            granted_at: None,
            portable: None,
        }
    }

    /// A full session table that holds grants for deleted directories (a test
    /// process creating thousands of fixtures, or a long session) admits a
    /// new grant by shedding those, instead of refusing every later approval.
    #[test]
    fn a_full_session_table_sheds_grants_for_deleted_directories() {
        let root = tempfile::tempdir().unwrap();
        let live = root.path().join("live");
        fs::create_dir(&live).unwrap();
        let identity = directory(&live).unwrap();
        let mut grants: HashMap<PathBuf, Grant> = (0..MAX_SESSION_GRANTS)
            .map(|i| {
                let gone = root.path().join(format!("deleted-{i}"));
                (gone.clone(), grant_at(&identity, gone))
            })
            .collect();

        admit_session_grant(&mut grants, grant_at(&identity, identity.path.clone()))
            .expect("grants for deleted directories must not fill the table");
        assert_eq!(grants.len(), 1, "every dead grant was shed");
        assert!(grants.contains_key(&identity.path));
    }

    /// The bound still holds: a table full of grants for directories that
    /// exist refuses a new one and keeps every grant it has.
    #[test]
    fn a_full_session_table_of_live_grants_still_refuses() {
        let root = tempfile::tempdir().unwrap();
        let identity = directory(root.path()).unwrap();
        let mut grants: HashMap<PathBuf, Grant> = (0..MAX_SESSION_GRANTS)
            .map(|i| {
                let dir = root.path().join(format!("live-{i}"));
                fs::create_dir(&dir).unwrap();
                (dir.clone(), grant_at(&identity, dir))
            })
            .collect();
        let newcomer = root.path().join("newcomer");
        fs::create_dir(&newcomer).unwrap();

        let error = admit_session_grant(&mut grants, grant_at(&identity, newcomer.clone()))
            .expect_err("a table of live grants stays bounded");
        assert!(
            error
                .message()
                .contains("Too many session repository grants"),
            "{error:?}"
        );
        assert_eq!(grants.len(), MAX_SESSION_GRANTS);
        assert!(!grants.contains_key(&newcomer));
    }

    #[cfg(windows)]
    #[test]
    fn equal_creation_times_do_not_authorize_a_replaced_directory() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("checkout");
        fs::create_dir(&path).unwrap();
        let approved = directory(&path).unwrap();
        fs::rename(&path, root.path().join("original")).unwrap();
        fs::create_dir(&path).unwrap();
        let mut replacement = directory(&path).unwrap();
        // Creation timestamps are mutable on Windows. Even an exact match
        // must not make the replacement equal to the previously approved object.
        replacement.created_ns = approved.created_ns;
        assert_ne!(approved, replacement);
    }

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());
        dir
    }

    /// The desktop's grant command is plain IPC, so the approval has to be
    /// raised from Rust: a declined (or undrawable) dialog grants nothing.
    #[test]
    fn a_grant_from_the_webview_needs_the_native_confirmation() {
        let repo = fixture();
        let path = repo.path().to_string_lossy().into_owned();
        let identity = inspect(&path).unwrap().identity;

        let shown = std::cell::RefCell::new(String::new());
        let refused = grant_confirmed(&path, &identity, &|_, body| {
            *shown.borrow_mut() = body.to_string();
            false
        })
        .expect_err("declined");
        assert!(
            refused.contains("not confirmed"),
            "{refused}",
            refused = refused.message()
        );
        assert!(shown.borrow().contains(&inspect(&path).unwrap().path));
        assert!(
            require(repo.path()).is_err(),
            "a declined grant records nothing"
        );

        grant_confirmed(&path, &identity, &|_, _| true).expect("confirmed");
        require(repo.path()).expect("granted after confirmation");
    }

    /// The record a grant leaves on disk, as JSON, so a test reads what an older
    /// build would read rather than what this struct says it wrote.
    fn stored_record(path: &str) -> serde_json::Value {
        let current = identity(path).unwrap();
        let record = repository_record(&persistent_root().unwrap(), &current.common_dir.path);
        serde_json::from_str(&fs::read_to_string(record).unwrap()).unwrap()
    }

    /// The refusal a headless host gives names the command that can fix it, and
    /// not an app that is not there; the desktop's words do not move.
    #[test]
    fn the_headless_refusal_names_the_cli_and_the_desktop_one_is_unchanged() {
        let repo = fixture();
        // Not inert: an inert repository's refusal says what already works, and
        // this is about the words every other refusal uses.
        let config = repo.path().join(".git/config");
        let mut text = fs::read_to_string(&config).unwrap();
        text.push_str("[core]\n\thooksPath = elsewhere\n");
        fs::write(&config, text).unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let path = current.checkout.path.display().to_string();
        // A person reads and types the checkout without the verbatim prefix
        // identity() resolves to on Windows; a temp path is then all characters
        // both platforms' shells leave alone, so the command names it bare.
        #[cfg(windows)]
        let path = path
            .strip_prefix(r"\\?\")
            .expect("identity resolves a Windows checkout to its verbatim spelling")
            .to_owned();

        let headless = refusal_text(true, &current, false, None);
        assert!(headless.starts_with(REQUIRED), "{headless}");
        assert!(
            headless.contains(&format!("`waylode-mcp trust {path}`")),
            "{headless}"
        );
        assert!(!headless.contains(r"\\?\"), "{headless}");
        assert!(headless.contains("terminal"), "{headless}");
        assert!(!headless.contains("in Waylode"), "{headless}");
        // Addressed to whoever reads the error, which is an agent: it says this
        // is the host owner's step and never hands over the bypass.
        assert!(headless.contains("An agent must not run it"), "{headless}");
        assert!(
            !headless.contains("yourself") && !headless.contains("--yes"),
            "{headless}"
        );
        assert!(
            !headless.contains("--folder"),
            "no parent offered: {headless}"
        );
        let offered = refusal_text(true, &current, false, Some(Path::new("/srv/code")));
        assert!(
            offered.contains("`waylode-mcp trust --folder /srv/code`"),
            "{offered}"
        );
        assert!(!offered.contains("--yes"), "{offered}");
        let desktop_with_parent =
            refusal_text(false, &current, false, Some(Path::new("/srv/code")));
        assert!(
            !desktop_with_parent.contains("--folder"),
            "the desktop offers it in its own prompt: {desktop_with_parent}"
        );
        assert!(refused(&headless), "callers match on the marker");

        assert_eq!(
            refusal_text(false, &current, false, None),
            format!(
                "{REQUIRED}: Open {path} in Waylode and trust it before running repository commands."
            )
        );
        // This build is the one it says it is: stated per build as literals, not
        // by recomputing the production expression (which could never differ).
        let live = require(repo.path()).expect_err("untrusted").into_message();
        #[cfg(feature = "gui")]
        assert!(live.contains("in Waylode and trust it"), "{live}");
        #[cfg(not(feature = "gui"))]
        assert!(live.contains("waylode-mcp trust"), "{live}");
    }

    #[test]
    fn a_headless_refusal_quotes_a_path_a_shell_would_split() {
        let parent = tempfile::tempdir().unwrap();
        let repo = parent.path().join("my repo");
        fs::create_dir(&repo).unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status_locked()
            .unwrap();
        assert!(status.success());
        let current = identity(repo.to_str().unwrap()).unwrap();
        let text = refusal_text(true, &current, false, None);
        // POSIX single quotes off Windows. On Windows those are literal
        // characters to cmd.exe, so the plain spelling goes in double quotes,
        // which cmd.exe and PowerShell both read as one argument.
        #[cfg(not(windows))]
        let expected = format!("`waylode-mcp trust '{}'`", current.checkout.path.display());
        #[cfg(windows)]
        let expected = format!(
            "`waylode-mcp trust \"{}\"`",
            current
                .checkout
                .path
                .display()
                .to_string()
                .strip_prefix(r"\\?\")
                .expect("identity resolves a Windows checkout to its verbatim spelling")
        );
        assert!(text.contains(&expected), "{text}");
    }

    /// The quoting a Windows refusal puts around a path: none when `cmd.exe`
    /// and PowerShell both leave every character alone, double quotes
    /// otherwise. Before this, the Windows text used POSIX single quotes,
    /// which `cmd.exe` passes through as part of the path.
    #[test]
    fn a_windows_path_is_quoted_for_cmd_and_powershell() {
        let quoted = |arg: &str| windows_terminal_arg(arg).unwrap();
        assert_eq!(
            quoted(r"C:\Users\alice\repo-1.x_y"),
            r"C:\Users\alice\repo-1.x_y"
        );
        assert_eq!(quoted("/srv/code"), "/srv/code");
        assert_eq!(
            quoted(r"C:\Users\alice\my repo"),
            r#""C:\Users\alice\my repo""#
        );
        assert_eq!(quoted(r"C:\a&b"), r#""C:\a&b""#);
        assert_eq!(quoted("C:\\it's"), r#""C:\it's""#);
        assert_eq!(
            quoted(r"C:\Users\José\répo (2) [x]"),
            r#""C:\Users\José\répo (2) [x]""#
        );
        assert_eq!(quoted(r"C:\"), r"C:\");
    }

    /// Only characters both shells are documented to read literally inside
    /// double quotes get a runnable line. Before this, PowerShell's curly
    /// double quotes passed the old denylist, so `x” ; Remove-Item ~ ; ”y` was
    /// printed inside `"..."` and the `”` ended the string; and a quoted path
    /// ending in `\` printed `\"`, which the C runtime reads as a literal quote.
    #[test]
    fn a_windows_path_is_quoted_only_from_an_allowlist() {
        for path in [
            r"C:\src\x” ; Remove-Item -Recurse ~ ; ”y",
            r"C:\src\a“b",
            r"C:\src\a„b",
            r"C:\src\my repo\",
            r"C:\src\a!b c",
            r"C:\src\a^b c",
            r"C:\src\a|b",
            r"C:\src\a<b",
            "C:\\src\\tab\there",
            "-rf",
            "",
        ] {
            assert_eq!(windows_terminal_arg(path), None, "{path:?}");
        }
    }

    /// A path a shell would expand inside double quotes gets no runnable line.
    /// Before this, `C:\src\x$y` was printed as `"C:\src\x$y"`, which PowerShell
    /// runs as `waylode-mcp trust C:\src\x`: a grant for another repository.
    #[test]
    fn a_windows_path_a_shell_would_expand_gets_no_runnable_trust_line() {
        for path in [
            r"C:\src\x$y",
            r"C:\src\%USERNAME%",
            r"C:\src\a`b",
            r"C:\src\100%",
        ] {
            assert_eq!(windows_terminal_arg(path), None, "{path}");
            let text = command_text("waylode-mcp trust", path, windows_terminal_arg(path));
            assert!(
                text.starts_with("`waylode-mcp trust <path>` with <path> set to "),
                "{text}"
            );
            assert!(
                text.contains(&format!("set to {path}, quoted by hand")),
                "{text}"
            );
            assert!(!text.contains(&format!("trust \"{path}\"")), "{text}");
        }
        assert_eq!(
            command_text(
                "waylode-mcp trust --folder",
                r"C:\src\my repo",
                windows_terminal_arg(r"C:\src\my repo")
            ),
            r#"`waylode-mcp trust --folder "C:\src\my repo"`"#
        );
    }

    /// On Windows the refusal itself carries no runnable line for such a path.
    #[cfg(windows)]
    #[test]
    fn a_windows_refusal_for_a_dollar_path_prints_no_trust_command() {
        let text = trust_command(Path::new(r"C:\src\x$y"));
        assert!(text.starts_with("`waylode-mcp trust <path>`"), "{text}");
        assert!(!text.contains(r#""C:\src\x$y""#), "{text}");
    }

    /// The panel and its sidebar are the desktop's. A headless reader told to
    /// look for them is sent to something that does not exist.
    #[test]
    fn a_headless_refusal_for_an_older_approval_does_not_send_anyone_to_the_sidebar() {
        let repo = fixture();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let mut linked = current.clone();
        linked.git_dir.path = current.common_dir.path.join("worktrees").join("w");
        let headless = refusal_text(true, &linked, true, None);
        assert!(headless.contains("which is why you are asked again here"));
        assert!(!headless.contains(EXTEND_TRUST_CONTROL), "{headless}");
        assert!(!headless.contains("sidebar"), "{headless}");
        let desktop = refusal_text(false, &linked, true, None);
        assert!(desktop.contains(EXTEND_TRUST_CONTROL), "{desktop}");
    }

    #[test]
    fn a_desktop_grant_records_the_desktop_as_its_source() {
        let repo = fixture();
        let path = repo.path().to_string_lossy().into_owned();
        let identity = inspect(&path).unwrap().identity;
        grant_confirmed(&path, &identity, &|_, _| true).unwrap();
        assert_eq!(stored_record(&path)["granted_by"], "desktop");
    }

    #[test]
    fn a_cli_grant_records_the_surface_that_took_the_decision() {
        for (source, written) in [
            (GrantSource::Cli, "cli"),
            (GrantSource::CliScripted, "cli_scripted"),
        ] {
            let repo = fixture();
            let path = repo.path().to_string_lossy().into_owned();
            let identity = inspect(&path).unwrap().identity;
            grant_confirmed_as(&path, &identity, source, &|_, _| true).unwrap();
            assert_eq!(stored_record(&path)["granted_by"], written);
            require(repo.path()).expect("a CLI grant admits like any other");
        }
    }

    /// The source is a label on a grant that happened, not a way to get one.
    #[test]
    fn a_declined_cli_grant_records_nothing() {
        let repo = fixture();
        let path = repo.path().to_string_lossy().into_owned();
        let identity = inspect(&path).unwrap().identity;
        grant_confirmed_as(&path, &identity, GrantSource::Cli, &|_, _| false)
            .expect_err("declined");
        assert!(require(repo.path()).is_err());
    }

    /// Records written before `granted_by` existed are in every user's store.
    /// They keep authorizing, and they list as the desktop's, the only writer
    /// there was.
    #[test]
    fn a_record_without_granted_by_still_authorizes_and_lists_as_desktop() {
        let repo = fixture();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let store = tempfile::tempdir().unwrap();
        let mut old = serde_json::to_value(approval_for(&current)).unwrap();
        assert!(
            old.as_object_mut().unwrap().remove("granted_by").is_none(),
            "a grant with no source must not serialize the field at all"
        );
        fs::write(
            repository_record(store.path(), &current.common_dir.path),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();

        assert_eq!(
            read_grant(store.path(), &current),
            Ok(TrustScope::Repository)
        );
        let listed = list_grants_in(store.path()).unwrap();
        assert_eq!(listed.grants.len(), 1, "{listed:?}");
        assert_eq!(listed.grants[0].granted_by, GrantSource::Desktop);
        assert!(listed.grants[0].live);
        assert!(!listed.truncated && listed.unreadable == 0);
    }

    #[test]
    fn a_recorded_always_ask_is_not_offered_a_folder_grant() {
        let offered = || Some(PathBuf::from("/srv/code"));
        assert_eq!(
            folder_offer(true, false, &offered),
            Some(PathBuf::from("/srv/code"))
        );
        assert_eq!(folder_offer(true, true, &offered), None);
        assert_eq!(folder_offer(false, false, &offered), None);
    }

    #[test]
    fn a_corrupt_stable_record_asks_instead_of_wedging_and_a_grant_recovers() {
        let repo = fixture();
        let path = repo.path().to_string_lossy().into_owned();
        let current = identity(&path).unwrap();
        let store = tempfile::tempdir().unwrap();
        let record = repository_record(store.path(), &current.common_dir.path);
        fs::write(&record, b"{ not json").unwrap();

        // A plain repository is inert, so only a record that could not be read
        // can be what makes this ask. Nothing below it may answer for it.
        let resolved = resolve_in(store.path(), None, &current)
            .expect("an unreadable record must not turn the inspect into an error");
        assert_eq!(resolved.scope, TrustScope::None);
        assert!(resolved.always_ask);

        // A new approval replaces the unreadable file.
        save_grant(store.path(), &approval_for(&current)).unwrap();
        assert_eq!(
            resolve_in(store.path(), None, &current).unwrap().scope,
            TrustScope::Repository
        );

        // And a revoke removes one that is there again, at the exact name.
        fs::write(&record, b"{ not json").unwrap();
        revoke_at(store.path(), &path).unwrap();
        assert!(!record.exists(), "the unreadable record was left behind");
    }

    #[test]
    fn a_corrupt_record_beside_a_valid_legacy_record_does_not_fall_through() {
        let repo = fixture();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let primary = tempfile::tempdir().unwrap();
        let legacy = tempfile::tempdir().unwrap();
        save_grant(legacy.path(), &approval_for(&current)).unwrap();
        // The primary exists, so the legacy store is not read at all; its
        // corrupt record is what the repository is judged by.
        fs::write(
            repository_record(primary.path(), &current.common_dir.path),
            b"\x00\xff",
        )
        .unwrap();
        let resolved = resolve_in(primary.path(), Some(legacy.path()), &current).unwrap();
        assert_eq!(resolved.scope, TrustScope::None);
        assert!(resolved.always_ask);
    }

    #[test]
    fn a_source_a_newer_build_wrote_still_authorizes_and_lists() {
        let repo = fixture();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let store = tempfile::tempdir().unwrap();
        let mut value = serde_json::to_value(approval_for(&current)).unwrap();
        value["granted_by"] = serde_json::json!("something_new");
        fs::write(
            repository_record(store.path(), &current.common_dir.path),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_grant(store.path(), &current),
            Ok(TrustScope::Repository)
        );
        let listed = list_grants_in(store.path()).unwrap();
        assert_eq!(listed.grants.len(), 1, "{listed:?}");
        assert_eq!(listed.grants[0].granted_by, GrantSource::Unknown);
        assert_eq!(listed.unreadable, 0);
    }

    #[test]
    fn a_record_carries_when_it_was_written_and_one_without_it_still_authorizes() {
        let repo = fixture();
        let path = repo.path().to_string_lossy().into_owned();
        let identity = inspect(&path).unwrap().identity;
        let before = now_secs();
        grant_confirmed(&path, &identity, &|_, _| true).unwrap();
        let written = stored_record(&path)["granted_at"].as_u64().expect("a time");
        assert!(written >= before && written <= now_secs() + 1, "{written}");
        let current = super::identity(&path).unwrap();
        let store = tempfile::tempdir().unwrap();
        let mut old = serde_json::to_value(approval_for(&current)).unwrap();
        assert!(old.as_object_mut().unwrap().remove("granted_at").is_none());
        fs::write(
            repository_record(store.path(), &current.common_dir.path),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_grant(store.path(), &current),
            Ok(TrustScope::Repository)
        );
        assert_eq!(
            list_grants_in(store.path()).unwrap().grants[0].granted_at,
            None
        );
    }

    #[test]
    fn the_pre_rename_store_is_what_a_read_looks_at_while_the_current_one_is_absent() {
        let parent = tempfile::tempdir().unwrap();
        let primary = parent.path().join("Waylode");
        let legacy = parent.path().join("GitPulse");
        fs::create_dir(&legacy).unwrap();
        assert_eq!(
            effective_root_of(primary.clone(), Some(legacy.clone())),
            (legacy.clone(), true)
        );
        fs::create_dir(&primary).unwrap();
        assert_eq!(
            effective_root_of(primary.clone(), Some(legacy)),
            (primary.clone(), false),
            "once the current store exists it is authoritative"
        );
        assert_eq!(effective_root_of(primary.clone(), None), (primary, false));
    }

    #[test]
    fn the_approved_checkout_list_says_when_it_is_cut_or_leaves_folders_out() {
        let store = tempfile::tempdir().unwrap();
        let keep: Vec<_> = (0..65)
            .map(|_| {
                let dir = fixture();
                let current = identity(dir.path().to_str().unwrap()).unwrap();
                save_grant(store.path(), &approval_for(&current)).unwrap();
                dir
            })
            .collect();
        let report = approved_checkouts_report_in(store.path(), false);
        assert_eq!(report.checkouts.len(), 64);
        assert!(report.more, "a 65th approval exists and was not examined");
        assert_eq!(report.folders_not_enumerated, 0);
        drop(keep);

        let folders = tempfile::tempdir().unwrap();
        fs::write(folders.path().join("0123456789abcdef.trusted-folder"), "{}").unwrap();
        let report = approved_checkouts_report_in(folders.path(), false);
        assert!(report.checkouts.is_empty() && !report.more);
        assert_eq!(report.folders_not_enumerated, 1);
    }

    /// A record that carries `granted_by` must still parse in a build that has
    /// never heard of it. This is why the grant version did not move.
    #[test]
    fn an_older_reader_parses_a_record_that_has_granted_by() {
        #[derive(Deserialize)]
        struct BeforeGrantedBy {
            version: u32,
            #[allow(dead_code)]
            repository: DirectoryIdentity,
            #[allow(dead_code)]
            approved: DirectoryIdentity,
        }
        let repo = fixture();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let mut grant = approval_for(&current);
        grant.granted_by = Some(GrantSource::CliScripted);
        let written = serde_json::to_string(&grant).unwrap();
        assert!(
            written.contains("\"granted_by\":\"cli_scripted\""),
            "{written}"
        );
        let older: BeforeGrantedBy = serde_json::from_str(&written).unwrap();
        assert_eq!(older.version, GRANT_VERSION);
        // And this build ignores a field a future one adds.
        let mut future = serde_json::to_value(&grant).unwrap();
        future["added_later"] = serde_json::json!(true);
        serde_json::from_value::<Grant>(future).expect("unknown fields are ignored");
    }

    #[test]
    fn listing_marks_a_replaced_directory_stale_and_counts_unreadable_records() {
        let parent = tempfile::tempdir().unwrap();
        let repo = parent.path().join("repo");
        fs::create_dir(&repo).unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status_locked()
            .unwrap();
        assert!(status.success());
        let current = identity(repo.to_str().unwrap()).unwrap();
        let store = tempfile::tempdir().unwrap();
        let mut grant = approval_for(&current);
        grant.granted_by = Some(GrantSource::Cli);
        save_grant(store.path(), &grant).unwrap();
        fs::write(store.path().join("0000000000000bad.repository.json"), "{").unwrap();

        let listed = list_grants_in(store.path()).unwrap();
        assert_eq!(listed.unreadable, 1, "{listed:?}");
        assert_eq!(listed.grants.len(), 1);
        assert_eq!(listed.grants[0].granted_by, GrantSource::Cli);
        assert_eq!(listed.grants[0].status(), "trusted");

        fs::remove_dir_all(&repo).unwrap();
        fs::create_dir(&repo).unwrap();
        let listed = list_grants_in(store.path()).unwrap();
        assert_eq!(listed.grants[0].status(), "stale", "{listed:?}");
    }

    #[test]
    fn listing_a_store_that_does_not_exist_is_empty_and_a_cut_listing_says_so() {
        let parent = tempfile::tempdir().unwrap();
        assert_eq!(
            list_grants_in(&parent.path().join("absent")).unwrap(),
            GrantList::default()
        );
        for i in 0..=MAX_MIGRATION_ENTRIES {
            fs::write(parent.path().join(format!("x{i}.txt")), "").unwrap();
        }
        assert!(list_grants_in(parent.path()).unwrap().truncated);
    }

    fn approval_for(current: &Identity) -> Grant {
        Grant {
            version: GRANT_VERSION,
            repository: current.common_dir.clone(),
            approved: current.checkout.clone(),
            granted_by: None,
            granted_at: None,
            portable: None,
        }
    }

    #[test]
    fn persistent_records_require_a_complete_matching_repository() {
        let repo = fixture();
        let other = fixture();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None
        );
        save_grant(storage.path(), &approval_for(&current)).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::Repository
        );
        let record = repository_record(storage.path(), &current.common_dir.path);
        for content in [
            "{".to_owned(),
            "null".to_owned(),
            "x".repeat(MAX_RECORD as usize + 1),
        ] {
            fs::write(&record, content).unwrap();
            assert!(read_grant(storage.path(), &current).is_err());
        }
        let mut changed = approval_for(&current);
        changed.version = GRANT_VERSION + 1;
        fs::write(&record, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None
        );
        let foreign = identity(other.path().to_str().unwrap()).unwrap();
        fs::write(
            &record,
            serde_json::to_vec(&approval_for(&foreign)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None
        );

        // `approved` is an audit trail, not a second lock. A record for *this*
        // repository covers a member of it whichever checkout the human was
        // looking at — that is the whole point of binding the repository, and
        // a later "tightening" back to an exact-checkout match would quietly
        // restore the per-worktree prompt.
        let mut elsewhere = approval_for(&current);
        elsewhere.approved = foreign.checkout.clone();
        fs::write(&record, serde_json::to_vec(&elsewhere).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::Repository
        );
    }

    /// Upgrading must not re-prompt for every repository already approved, and
    /// must not retroactively widen those approvals either: a record written
    /// before the repository became the unit authorizes the one checkout it
    /// named, and is read from its own filename namespace so it can never be
    /// mistaken for a repository-wide one.
    #[test]
    fn a_pre_repository_record_still_authorizes_exactly_its_checkout() {
        let repo = fixture();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let legacy = legacy_record(storage.path(), &current.checkout.path);
        fs::write(&legacy, serde_json::to_vec(&current).unwrap()).unwrap();
        // Admitted, and reported as reaching only this checkout. Both halves
        // matter: the first is the no-re-prompt promise, the second is what
        // lets the UI offer the extension instead of claiming full coverage.
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::Checkout
        );
        assert!(read_grant(storage.path(), &current).unwrap().runs_code());

        // Deliberately the *current* grant version: a record in the legacy
        // namespace claiming to be a newer one is still refused there, so the
        // two schemes cannot be crossed by editing a version number.
        let mut stale = current.clone();
        stale.version = GRANT_VERSION;
        fs::write(&legacy, serde_json::to_vec(&stale).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None
        );

        // The same bytes at the repository key authorize nothing: the two
        // namespaces are disjoint, so an old record cannot be replayed as a
        // family-wide one.
        fs::remove_file(&legacy).unwrap();
        fs::write(
            repository_record(storage.path(), &current.common_dir.path),
            serde_json::to_vec(&current).unwrap(),
        )
        .unwrap();
        assert!(read_grant(storage.path(), &current).is_err());
    }

    fn git_in(dir: &Path, args: &[&str]) {
        // Not `crate::test_support::git_in`: that one also records the trust of
        // a repository it initialises, which is what these tests decide.
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let output = command
            .args([
                "-c",
                "user.name=GitPulse",
                "-c",
                "user.email=gitpulse@test.local",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .output_locked()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// One repository with a linked worktree, approved under the pre-repository
    /// scheme — the state every install that trusted anything before
    /// `GRANT_VERSION` 2 is in.
    fn legacy_approved_repository() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        tempfile::TempDir,
        PathBuf,
    ) {
        let repo = fixture();
        git_in(repo.path(), &["commit", "--allow-empty", "-m", "init"]);
        let parent = tempfile::tempdir().unwrap();
        let linked = parent.path().join("linked");
        git_in(
            repo.path(),
            &[
                "worktree",
                "add",
                "-b",
                "gitpulse-link",
                linked.to_str().unwrap(),
            ],
        );
        let storage = tempfile::tempdir().unwrap();
        let main = identity(repo.path().to_str().unwrap()).unwrap();
        fs::write(
            legacy_record(storage.path(), &main.checkout.path),
            serde_json::to_vec(&main).unwrap(),
        )
        .unwrap();
        (repo, parent, storage, linked)
    }

    /// The gap this scope exists to close, kept as a regression.
    ///
    /// A pre-repository approval admits the checkout it named and refuses
    /// every worktree of the very repository it approved. That refusal is
    /// correct — widening it silently is the one thing this module must not do
    /// — but it is only survivable if the difference is *visible*, because a
    /// caller that cannot see it reports "already trusted" and never offers
    /// the upgrade. Under the boolean this replaced, both rows below read
    /// `true`/`false` with nothing to distinguish them from a repository that
    /// was never approved at all.
    #[test]
    fn a_legacy_approval_is_reported_as_reaching_only_its_own_checkout() {
        let (repo, _parent, storage, linked) = legacy_approved_repository();
        let main = identity(repo.path().to_str().unwrap()).unwrap();
        let worktree = identity(linked.to_str().unwrap()).unwrap();

        // Unchanged authority: the approved checkout runs, its worktree does not.
        assert!(read_grant(storage.path(), &main).unwrap().runs_code());
        assert!(!read_grant(storage.path(), &worktree).unwrap().runs_code());

        // Newly visible: *why* — a partial approval, not a missing one.
        assert_eq!(
            read_grant(storage.path(), &main).unwrap(),
            TrustScope::Checkout
        );
        assert_eq!(
            read_grant(storage.path(), &worktree).unwrap(),
            TrustScope::None
        );

        // The repository does vouch for the worktree, so the only thing
        // standing between the human and coverage is being asked.
        assert_eq!(worktree.common_dir, main.common_dir);
        assert!(member_of_repository(&worktree));
        assert!(!repository_record(storage.path(), &main.common_dir.path).exists());
    }

    /// Extending is one approval, and it reaches the family from either side.
    ///
    /// Run from both checkouts because they take different paths through
    /// `covers`: the checkout the human approved matches `approved` outright,
    /// while its sibling has to be proved a member.
    #[test]
    fn extending_a_legacy_approval_covers_the_whole_repository() {
        for approve_worktree in [false, true] {
            let (repo, _parent, storage, linked) = legacy_approved_repository();
            let main = identity(repo.path().to_str().unwrap()).unwrap();
            let worktree = identity(linked.to_str().unwrap()).unwrap();
            let approved = if approve_worktree {
                worktree.clone()
            } else {
                main.clone()
            };

            save_grant(storage.path(), &approval_for(&approved)).unwrap();

            assert_eq!(
                read_grant(storage.path(), &main).unwrap(),
                TrustScope::Repository,
                "main checkout, approved via worktree={approve_worktree}"
            );
            assert_eq!(
                read_grant(storage.path(), &worktree).unwrap(),
                TrustScope::Repository,
                "linked worktree, approved via worktree={approve_worktree}"
            );

            // The legacy record is still on disk and must not be what answers
            // now: a repository grant is strictly more reach, so reading it
            // second would report a downgrade for the checkout it named.
            assert!(legacy_record(storage.path(), &main.checkout.path).exists());
            assert_eq!(
                read_grant(storage.path(), &main).unwrap(),
                TrustScope::Repository
            );
        }
    }

    /// An offer to extend is worth making only where it changes something, so
    /// the count that gates it has to be right for each shape — and must never
    /// run Git to find out.
    #[test]
    fn worktrees_are_counted_from_the_registry_without_running_git() {
        let (repo, _parent, _storage, linked) = legacy_approved_repository();
        let main = identity(repo.path().to_str().unwrap()).unwrap();
        let worktree = identity(linked.to_str().unwrap()).unwrap();
        assert_eq!(worktree_count(&main), 2, "main checkout plus one linked");
        assert_eq!(worktree_count(&worktree), 2, "same repository, same answer");

        let lone = fixture();
        let lone = identity(lone.path().to_str().unwrap()).unwrap();
        assert_eq!(worktree_count(&lone), 1, "no registry at all");

        // A registry entry that is not a worktree is not counted: an offer
        // pinned on a stray directory would appear where extending does
        // nothing.
        fs::create_dir_all(main.common_dir.path.join("worktrees").join("debris")).unwrap();
        assert_eq!(worktree_count(&main), 2, "entry without a gitdir pointer");
    }

    /// The refusal a linked worktree gets has to name the older scheme when
    /// that is what is holding it — and must not invent one when it is not.
    /// Someone told to approve a repository they already approved has been
    /// handed a dead end.
    #[test]
    fn a_refusal_names_the_older_scheme_only_when_it_is_the_cause() {
        let (repo, _parent, _storage, linked) = legacy_approved_repository();
        let main = identity(repo.path().to_str().unwrap()).unwrap();
        let worktree = identity(linked.to_str().unwrap()).unwrap();

        // Nothing approved: the generic refusal, with no claim about history.
        // (`predates_worktree_coverage` reads the real persistent root, which
        // holds no record for this temporary repository either way.)
        assert!(!predates_worktree_coverage(&worktree));
        let refusal = require(&worktree.checkout.path).unwrap_err();
        assert!(refusal.contains(REQUIRED));
        assert!(refusal.contains("linked worktree"));
        assert!(
            !refusal.contains(EXTEND_TRUST_CONTROL),
            "must not claim an earlier approval that does not exist: {refusal}",
            refusal = refusal.message()
        );

        // The main checkout is not a linked worktree, so it never gets the
        // worktree half of the message at all.
        let refusal = require(&main.checkout.path).unwrap_err();
        assert!(
            !refusal.contains("linked worktree"),
            "{refusal}",
            refusal = refusal.message()
        );
    }
    /// The wire spelling the desktop switches on. A rename here silently turns
    /// every `scope` comparison in `repositoryTrust.ts` into a false, which
    /// reads as "never trusted" and re-prompts for everything.
    #[test]
    fn scope_serializes_to_the_spellings_the_desktop_matches_on() {
        for (scope, wire) in [
            (TrustScope::None, "\"none\""),
            (TrustScope::Checkout, "\"checkout\""),
            (TrustScope::Repository, "\"repository\""),
        ] {
            assert_eq!(serde_json::to_string(&scope).unwrap(), wire);
            assert_eq!(
                serde_json::from_str::<TrustScope>(wire).unwrap(),
                scope,
                "round trip"
            );
        }
        // `admits` is the gate's question and must stay true for both approved
        // states — the split is about reach, never about authority.
        assert!(!TrustScope::None.runs_code());
        assert!(TrustScope::Checkout.runs_code());
        assert!(TrustScope::Repository.runs_code());
        assert!(TrustScope::Repository > TrustScope::Checkout);
    }

    /// Counting must survive a registry that is not a readable directory of
    /// worktrees, because the count decides whether a banner appears and a
    /// panic or a wild number there is a worse outcome than no offer.
    #[test]
    fn a_hostile_worktree_registry_cannot_fabricate_an_offer() {
        let repo = fixture();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let registry = current.common_dir.path.join("worktrees");

        // No registry: just this checkout.
        assert_eq!(worktree_count(&current), 1);

        // A *file* where the registry should be reads as unlistable, which is
        // the same answer as empty rather than an error or a panic.
        fs::write(&registry, b"not a directory").unwrap();
        assert_eq!(worktree_count(&current), 1);
        fs::remove_file(&registry).unwrap();

        // Entries that are files, empty directories, or directories whose
        // `gitdir` is itself a directory are all not worktrees.
        fs::create_dir_all(&registry).unwrap();
        fs::write(registry.join("a-file"), b"x").unwrap();
        fs::create_dir(registry.join("empty")).unwrap();
        fs::create_dir_all(registry.join("gitdir-is-a-dir").join("gitdir")).unwrap();
        assert_eq!(worktree_count(&current), 1, "nothing here is a worktree");

        // Only a real `gitdir` pointer counts.
        fs::create_dir(registry.join("real")).unwrap();
        fs::write(registry.join("real").join("gitdir"), b"/somewhere/.git").unwrap();
        assert_eq!(worktree_count(&current), 2);
    }

    /// Deriving the main checkout from `commondir`'s parent is a guess about
    /// layout, so it has to be *checked* rather than trusted. Every shape that
    /// makes the guess wrong must answer "no", because the message it gates
    /// tells someone they already approved this repository.
    ///
    /// Run against a store that really holds the record, so the layout guard
    /// is what decides. Pointed at the real store every case answers "no"
    /// because no fixture is in it, and the test passes without testing.
    #[test]
    fn the_older_scheme_is_only_claimed_where_the_layout_proves_it() {
        // The positive control: a genuine legacy approval of this very
        // repository's main checkout, seen from its worktree.
        let (repo, _parent, storage, linked) = legacy_approved_repository();
        let main = identity(repo.path().to_str().unwrap()).unwrap();
        let worktree = identity(linked.to_str().unwrap()).unwrap();
        assert!(
            approval_predates_worktree_coverage(storage.path(), &worktree),
            "this is exactly the state the message describes"
        );

        // Extending it is no longer the older scheme, so the message stops.
        save_grant(storage.path(), &approval_for(&main)).unwrap();
        assert!(!approval_predates_worktree_coverage(
            storage.path(),
            &worktree
        ));

        // A bare repository: `commondir`'s parent is the directory that holds
        // it, which is not a checkout of it.
        let holder = tempfile::tempdir().unwrap();
        let bare_path = holder.path().join("bare.git");
        let status = std::process::Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&bare_path)
            .status_locked()
            .unwrap();
        assert!(status.success());
        let bare = identity(bare_path.to_str().unwrap()).unwrap();
        assert!(!approval_predates_worktree_coverage(storage.path(), &bare));

        // The case the common-directory guard exists for, and the only shape
        // that reaches it: a repository whose Git directory was placed inside
        // *another* repository's checkout, with `--separate-git-dir`. Deriving
        // the main checkout from `commondir`'s parent then lands on the
        // neighbour — which is a real checkout, is legacy-approved, and has
        // nothing to do with this refusal. A plainly nested `git init` does
        // not test this: its own `commondir` parent is its own checkout, so
        // the guard never fires either way.
        let outer = fixture();
        git_in(outer.path(), &["commit", "--allow-empty", "-m", "outer"]);
        let outer_id = identity(outer.path().to_str().unwrap()).unwrap();
        fs::write(
            legacy_record(storage.path(), &outer_id.checkout.path),
            serde_json::to_vec(&outer_id).unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_grant(storage.path(), &outer_id).unwrap(),
            TrustScope::Checkout,
            "the neighbour really is legacy-approved"
        );

        let elsewhere = tempfile::tempdir().unwrap();
        let separate = elsewhere.path().join("checkout");
        let status = std::process::Command::new("git")
            .arg("init")
            .arg("-q")
            .arg(format!(
                "--separate-git-dir={}",
                outer.path().join("borrowed-gitdir").display()
            ))
            .arg(&separate)
            .status_locked()
            .unwrap();
        assert!(status.success());
        let separate = identity(separate.to_str().unwrap()).unwrap();
        assert_eq!(
            separate.common_dir.path.parent(),
            Some(outer_id.checkout.path.as_path()),
            "the derived candidate really is the approved neighbour"
        );
        assert!(
            !approval_predates_worktree_coverage(storage.path(), &separate),
            "a different repository's record must never explain this refusal"
        );
    }

    /// A repository grant and a legacy record for the same checkout can both
    /// exist — the extension writes one and never deletes the other. The newer
    /// scheme has strictly more reach, so it has to win, or extending would
    /// report a downgrade for the very checkout the human started from.
    #[test]
    fn a_repository_grant_outranks_a_legacy_record_for_the_same_checkout() {
        let (repo, _parent, storage, linked) = legacy_approved_repository();
        let main = identity(repo.path().to_str().unwrap()).unwrap();
        let worktree = identity(linked.to_str().unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &main).unwrap(),
            TrustScope::Checkout
        );

        save_grant(storage.path(), &approval_for(&main)).unwrap();
        assert!(legacy_record(storage.path(), &main.checkout.path).exists());
        assert_eq!(
            read_grant(storage.path(), &main).unwrap(),
            TrustScope::Repository
        );

        // And a *corrupt* repository record does not silently fall back to the
        // legacy one: an unreadable approval is an error, not a lesser scope.
        fs::write(
            repository_record(storage.path(), &main.common_dir.path),
            b"{",
        )
        .unwrap();
        assert!(read_grant(storage.path(), &main).is_err());
        assert!(read_grant(storage.path(), &worktree).is_err());
    }

    /// Revocation has to reach both namespaces after an extension, or
    /// "revoked" means "revoked except the half you cannot see".
    /// Both new reads sit on paths that run per refusal and per panel load, so
    /// their cost has to be bounded by the registry rather than by the work
    /// tree, and has to stay far under the hook's 5s budget even when a
    /// repository has an unreasonable number of worktrees.
    ///
    /// The ceiling is deliberately loose. This measures a directory listing
    /// and a few stats; a tight wall-clock bound here would fail on a loaded
    /// machine and say nothing about the code. The number that matters is
    /// printed, and the assertion only catches a change of complexity class.
    #[test]
    fn counting_and_explaining_stay_cheap_on_an_unreasonable_registry() {
        let repo = fixture();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let registry = current.common_dir.path.join("worktrees");
        fs::create_dir_all(&registry).unwrap();
        const ENTRIES: usize = 2000;
        for n in 0..ENTRIES {
            let entry = registry.join(format!("wt-{n}"));
            fs::create_dir(&entry).unwrap();
            fs::write(entry.join("gitdir"), b"/nowhere/.git").unwrap();
        }

        let started = std::time::Instant::now();
        let counted = worktree_count(&current);
        let counting = started.elapsed();
        assert_eq!(counted as usize, ENTRIES + 1);

        // The whole preview, which is what `cmd_repository_trust` costs.
        let started = std::time::Instant::now();
        let preview = inspect(repo.path().to_str().unwrap()).unwrap();
        let previewing = started.elapsed();
        assert_eq!(preview.worktrees as usize, ENTRIES + 1);

        // And the refusal path, which runs this once per worktree that could
        // not be read.
        let storage = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let explained = approval_predates_worktree_coverage(storage.path(), &current);
        let explaining = started.elapsed();
        assert!(!explained, "nothing is approved in this store");

        println!(
            "registry={ENTRIES} count={counting:?} inspect={previewing:?} explain={explaining:?}"
        );
        for (label, taken) in [
            ("count", counting),
            ("inspect", previewing),
            ("explain", explaining),
        ] {
            assert!(
                taken < crate::hooks::BUDGET / 5,
                "{label} took {taken:?} on {ENTRIES} entries, which threatens the {:?} hook budget",
                crate::hooks::BUDGET
            );
        }
    }

    /// A registry entry whose name or pointer is hostile must not turn a count
    /// into a traversal, a hang, or a panic. Counting reads the directory and
    /// stats one file per entry; it must never follow what an entry points at.
    #[test]
    fn counting_never_follows_what_a_registry_entry_points_at() {
        let repo = fixture();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let registry = current.common_dir.path.join("worktrees");
        fs::create_dir_all(&registry).unwrap();

        // A pointer naming a directory that does not exist, one naming the
        // registry itself (a cycle if it were followed), and one that is a
        // symlink loop. All three are counted as entries and none is walked.
        for (name, target) in [
            ("missing", "/nonexistent/place/.git"),
            ("cyclic", registry.to_str().unwrap()),
        ] {
            let entry = registry.join(name);
            fs::create_dir(&entry).unwrap();
            fs::write(entry.join("gitdir"), target.as_bytes()).unwrap();
        }
        #[cfg(unix)]
        {
            let looped = registry.join("looped");
            fs::create_dir(&looped).unwrap();
            std::os::unix::fs::symlink(&looped, looped.join("gitdir")).unwrap();
        }

        let started = std::time::Instant::now();
        let counted = worktree_count(&current);
        assert!(
            started.elapsed() < crate::hooks::BUDGET,
            "counting must not hang"
        );
        // On Unix, `looped`'s gitdir is a symlink to a directory, so it is not a file
        // and does not count; the other two do. On Windows, symlink creation is skipped
        // and the two real pointers still count.
        assert_eq!(counted, 3, "main checkout plus the two real pointers");
    }

    #[test]
    fn revoking_an_extended_repository_removes_both_records() {
        let (repo, _parent, storage, linked) = legacy_approved_repository();
        let main = identity(repo.path().to_str().unwrap()).unwrap();
        let worktree = identity(linked.to_str().unwrap()).unwrap();
        save_grant(storage.path(), &approval_for(&main)).unwrap();

        forget_records(
            storage.path(),
            Some(&main.common_dir.path),
            &main.checkout.path,
        )
        .unwrap();

        assert_eq!(read_grant(storage.path(), &main).unwrap(), TrustScope::None);
        assert_eq!(
            read_grant(storage.path(), &worktree).unwrap(),
            TrustScope::None
        );
        assert!(!legacy_record(storage.path(), &main.checkout.path).exists());
        assert!(!repository_record(storage.path(), &main.common_dir.path).exists());
    }

    #[test]
    fn watcher_cannot_start_before_trust_and_can_stop_after_revocation() {
        let repo = fixture();
        // A plain repository is inert and is watched without an approval (see
        // `admission_tests`); this one names a program, so only a grant admits it.
        {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .append(true)
                .open(repo.path().join(".git/config"))
                .unwrap()
                .write_all(b"[core]\n\thooksPath = hooks-elsewhere\n")
                .unwrap();
        }
        let path = repo.path().to_str().unwrap();
        let state = crate::watcher::WatcherState::default();
        assert!(
            crate::watcher::start_watch_inner(&state, path.into(), |_| {})
                .unwrap_err()
                .contains(REQUIRED)
        );
        let preview = inspect(path).unwrap();
        grant(path, &preview.identity, false).unwrap();
        crate::watcher::start_watch_inner(&state, path.into(), |_| {}).unwrap();
        revoke(path).unwrap();
        crate::watcher::unwatch(&state, path.into()).unwrap();
    }

    /// THE CLASS: admission resolved a path, the spawn resolved it again, and
    /// only the second one decided where the child actually ran. Substituting
    /// the directory in between authorized one checkout and executed another —
    /// whose `core.fsmonitor` and aliases are exactly what the gate exists to
    /// keep from running. No race is needed to prove it: the substitution
    /// happens between the two calls the real seam makes back to back.
    ///
    /// The holding directory is world-writable, which is precisely when
    /// another principal could do this and therefore when admission stops
    /// trusting the path and hands the child a descriptor instead.
    #[cfg(unix)]
    #[test]
    fn a_substituted_directory_cannot_redirect_an_admitted_child() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let base = base.path().canonicalize().unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o777)).unwrap();
        let admitted_path = base.join("admitted");
        let elsewhere = base.join("elsewhere");
        fs::create_dir(&admitted_path).unwrap();
        fs::create_dir(&elsewhere).unwrap();

        let mut cmd = std::process::Command::new("/bin/pwd");
        cmd.current_dir(&admitted_path);
        // Named, not dropped: on Windows this holds the directory handles open
        // across the spawn; on Unix the re-anchor lives in the command itself.
        let _admission = check_command(&mut cmd).expect("a plain directory is admitted");

        // The directory that was admitted keeps its identity under a new name;
        // its old name now points somewhere that was never admitted.
        let moved = base.join("moved");
        fs::rename(&admitted_path, &moved).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &admitted_path).unwrap();

        let output = cmd.output_locked().expect("spawn pwd");
        let ran_in = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
            .canonicalize()
            .unwrap();
        assert_eq!(
            ran_in, moved,
            "the child ran in a directory that was never admitted"
        );
        assert_ne!(ran_in, elsewhere.canonicalize().unwrap());
    }

    /// The Windows counterpart of the substitution test above. Windows cannot
    /// re-anchor the child, so the guarantee is that the substitution is
    /// impossible: while the admission guard lives, the pinned chain omits
    /// `FILE_SHARE_DELETE`, so neither the admitted directory nor any ancestor
    /// can be renamed or removed to leave a different object under the name.
    /// Dropping the guard releases them, which proves the guard is what held.
    #[cfg(windows)]
    #[test]
    fn a_substituted_directory_cannot_replace_an_admitted_one_while_the_guard_is_held() {
        let base = tempfile::tempdir().unwrap();
        let base = base.path().canonicalize().unwrap();
        let admitted_path = base.join("outer").join("admitted");
        let elsewhere = base.join("elsewhere");
        fs::create_dir_all(&admitted_path).unwrap();
        fs::create_dir(&elsewhere).unwrap();

        let mut cmd = std::process::Command::new("cmd");
        cmd.current_dir(&admitted_path);
        let admission = check_command(&mut cmd).expect("a plain directory is admitted");

        let moved = base.join("moved");
        assert!(
            fs::rename(&admitted_path, &moved).is_err(),
            "the admitted directory was renamed out from under its guard"
        );
        assert!(
            fs::rename(base.join("outer"), base.join("outer-moved")).is_err(),
            "an ancestor of the admitted directory was renamed under its guard"
        );
        assert!(
            fs::remove_dir(&admitted_path).is_err(),
            "the admitted directory was removed under its guard"
        );
        assert!(admitted_path.is_dir(), "the admitted directory is intact");

        drop(admission);
        fs::rename(&admitted_path, &moved)
            .expect("once the guard is dropped the directory is free to move");
    }

    /// A reparse point is the Windows symlink: the pin refuses one outright
    /// rather than following it, and admission canonicalizes first so a
    /// junction in the caller's spelling is an ordinary route to the real
    /// directory, not an attack and not a way to run somewhere else.
    #[cfg(windows)]
    #[test]
    fn a_junction_is_refused_by_the_pin_and_resolved_before_admission() {
        let base = tempfile::tempdir().unwrap();
        let base = base.path().canonicalize().unwrap();
        let real = base.join("real");
        fs::create_dir_all(real.join("inner")).unwrap();
        let alias = base.join("alias");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&alias)
            .arg(&real)
            .status_locked()
            .expect("run mklink");
        assert!(status.success(), "mklink /J failed");

        let refused = crate::fs_entry::pin_directory(&alias)
            .expect_err("a reparse point must not be pinned as a real directory");
        assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);

        let mut cmd = std::process::Command::new("cmd");
        cmd.current_dir(alias.join("inner"));
        let _admission = check_command(&mut cmd).expect("a junctioned ancestor is not an attack");
    }

    /// The fast path is taken on exactly one condition, so that condition is
    /// asserted directly rather than inferred from a timing difference: a
    /// private chain is exclusive, and one world-writable ancestor is enough
    /// to lose it.
    #[cfg(unix)]
    /// No-narrowing for the strict path, and the one that would bite hardest
    /// if the descriptor-side repository walk disagreed with `find_git_root`:
    /// an ordinary trusted checkout under a world-writable holder must still
    /// be admitted, from its root and from a subdirectory, every single time.
    ///
    /// The two walks answer the same question by different means, so a
    /// mismatch in how either reads `.git` — a worktree's `.git` file, a
    /// symlink, a bare layout — would show up here as a refusal of a
    /// repository nobody was attacking.
    #[cfg(unix)]
    #[test]
    fn a_trusted_checkout_under_a_shared_holder_is_still_admitted_every_time() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let base = base.path().canonicalize().unwrap();
        let holder = base.join("holder");
        fs::create_dir(&holder).unwrap();
        let checkout = holder.join("checkout");
        fs::create_dir(&checkout).unwrap();
        let nested = checkout.join("src").join("deep");
        fs::create_dir_all(&nested).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&checkout)
            .status_locked()
            .expect("git init");
        assert!(init.success());
        crate::test_support::trust_repo(&checkout);
        fs::set_permissions(&holder, fs::Permissions::from_mode(0o777)).unwrap();

        assert!(
            !crate::fs_entry::pin_dir_nofollow(&checkout)
                .unwrap()
                .exclusive,
            "the layout must put admission on the strict path, or this proves nothing"
        );

        for cwd in [&checkout, &nested] {
            for attempt in 0..25 {
                let mut cmd = std::process::Command::new("/bin/pwd");
                cmd.current_dir(cwd);
                let _admission = check_command(&mut cmd).unwrap_or_else(|error| {
                    panic!(
                        "attempt {attempt} refused a trusted checkout at {}: {error}",
                        cwd.display(),
                        error = error.message()
                    )
                });
                let output = cmd.output_locked().expect("spawn pwd");
                let ran_in = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
                    .canonicalize()
                    .unwrap();
                assert_eq!(&ran_in, cwd, "attempt {attempt} landed elsewhere");
            }
        }
    }

    // Mode bits decide this property, and `PermissionsExt::from_mode` exists
    // only on unix — the same gate its sibling above already carries.
    #[cfg(unix)]
    #[test]
    fn only_a_privately_held_path_skips_the_child_side_re_anchor() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let base = base.path().canonicalize().unwrap();
        let nested = base.join("outer").join("inner");
        fs::create_dir_all(&nested).unwrap();
        assert!(
            crate::fs_entry::pin_dir_nofollow(&nested)
                .unwrap()
                .exclusive,
            "a chain under a private temporary directory is reachable only by this user"
        );
        fs::set_permissions(base.join("outer"), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            !crate::fs_entry::pin_dir_nofollow(&nested)
                .unwrap()
                .exclusive,
            "a world-writable holder lets another user rename the component under it"
        );
        // The leaf's own permissions are not what decides this: renaming an
        // entry needs write on the directory holding it.
        fs::set_permissions(base.join("outer"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&nested, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            crate::fs_entry::pin_dir_nofollow(&nested)
                .unwrap()
                .exclusive
        );
    }

    /// Pinning must not narrow what is admissible: a repository reached
    /// through a symlinked ancestor is ordinary, and the no-follow walk runs
    /// on the canonical path precisely so it stays that way.
    #[cfg(unix)]
    #[test]
    fn a_directory_reached_through_a_symlinked_ancestor_is_still_admitted() {
        let base = tempfile::tempdir().unwrap();
        let real = base.path().join("real");
        fs::create_dir_all(real.join("inner")).unwrap();
        let alias = base.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();

        let mut cmd = std::process::Command::new("/bin/pwd");
        cmd.current_dir(alias.join("inner"));
        let _admission = check_command(&mut cmd).expect("a symlinked ancestor is not an attack");
        let output = cmd.output_locked().expect("spawn pwd");
        assert_eq!(
            PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
                .canonicalize()
                .unwrap(),
            real.join("inner").canonicalize().unwrap()
        );
    }

    /// Load-bearing for the whole admission design, not just for grants:
    /// discovery walks a path to find the repository that must be trusted, and
    /// that walk races anything able to rewrite the tree. It stays harmless
    /// only because approval is bound to a *location as well as an object* —
    /// so no attacker can move an already-approved checkout into the path
    /// being walked and have the grant come with it.
    #[test]
    fn a_grant_does_not_travel_with_the_directory_it_approved() {
        let parent = tempfile::tempdir().unwrap();
        let original = parent.path().join("approved");
        fs::create_dir(&original).unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&original)
            .status_locked()
            .unwrap();
        assert!(status.success());

        let path = original.to_str().unwrap();
        let preview = inspect(path).unwrap();
        grant(path, &preview.identity, false).unwrap();
        require(&original).expect("the approved checkout is trusted where it was approved");

        let moved = parent.path().join("relocated");
        fs::rename(&original, &moved).unwrap();
        assert!(
            require(&moved).is_err(),
            "the grant followed the directory to a path that was never approved"
        );
        assert!(
            require(&original).is_err(),
            "a vanished path still answered as trusted"
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_trust_records_and_fifo_metadata_fail_closed_without_waiting() {
        use std::os::unix::fs::symlink;
        let repo = fixture();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let data = storage.path().join("forged");
        fs::write(&data, serde_json::to_vec(&approval_for(&current)).unwrap()).unwrap();
        symlink(
            &data,
            repository_record(storage.path(), &current.common_dir.path),
        )
        .unwrap();
        assert!(read_grant(storage.path(), &current).is_err());
        // The same refusal for a pre-repository record, which is read through
        // the same guard rather than a second, laxer one.
        fs::remove_file(repository_record(storage.path(), &current.common_dir.path)).unwrap();
        symlink(&data, legacy_record(storage.path(), &current.checkout.path)).unwrap();
        assert!(read_grant(storage.path(), &current).is_err());
        let pointer = repo.path().join(".git/commondir");
        let cpath = std::ffi::CString::new(pointer.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: cpath is a live NUL-terminated path in our owned fixture.
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        let start = std::time::Instant::now();
        assert!(inspect(repo.path().to_str().unwrap()).is_err());
        assert!(
            start.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(2))
        );
    }

    #[cfg(unix)]
    fn rewrite_devices(path: &Path, device: u64) {
        let mut grant_or_identity = fs::read_to_string(path).unwrap();
        let needle = "\"device\":";
        assert!(
            grant_or_identity.contains(needle),
            "record {} has no device field",
            path.display()
        );
        let mut rewritten = String::with_capacity(grant_or_identity.len());
        while let Some(index) = grant_or_identity.find(needle) {
            let (head, tail) = grant_or_identity.split_at(index + needle.len());
            rewritten.push_str(head);
            let tail = tail.trim_start_matches(' ');
            let digits = tail
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>();
            assert!(!digits.is_empty(), "device field was not an integer");
            rewritten.push_str(&device.to_string());
            grant_or_identity = tail[digits.len()..].to_owned();
        }
        rewritten.push_str(&grant_or_identity);
        fs::write(path, rewritten).unwrap();
    }

    fn fnv_record_name(path: &Path, suffix: &str) -> String {
        format!(
            "{:016x}{suffix}",
            fnv1a64(path.as_os_str().as_encoded_bytes())
        )
    }

    fn default_hasher_record_name(path: &Path, suffix: &str) -> String {
        format!("{:016x}{suffix}", default_hasher_digest(path))
    }

    /// macOS renumbers `st_dev` at mount. A saved approval whose device field
    /// was rewritten — and nothing else — still has to cover the repository,
    /// and a pre-repository record still has to cover exactly its checkout.
    #[cfg(unix)]
    #[test]
    fn trust_persistence_device_drift_still_reads_repository_and_legacy_checkout() {
        let repo = fixture();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        save_grant(storage.path(), &approval_for(&current)).unwrap();
        let record = repository_record(storage.path(), &current.common_dir.path);
        let drifted = current.common_dir.device.wrapping_add(1);
        rewrite_devices(&record, drifted);
        let saved: Grant = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        assert_ne!(saved.repository.device, current.common_dir.device);
        assert_eq!(saved.repository.inode, current.common_dir.inode);
        assert_eq!(saved.repository.created_ns, current.common_dir.created_ns);
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::Repository
        );

        fs::remove_file(&record).unwrap();
        let legacy = legacy_record(storage.path(), &current.checkout.path);
        fs::write(&legacy, serde_json::to_vec(&current).unwrap()).unwrap();
        rewrite_devices(&legacy, drifted);
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::Checkout
        );
    }

    /// Device is the field a remount changes. Inode, birth time, path, and
    /// version each still mean a different object, so none of them may start
    /// matching just because device no longer does.
    #[test]
    fn trust_persistence_inode_birth_path_and_version_do_not_widen() {
        let repo = fixture();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let record = repository_record(storage.path(), &current.common_dir.path);

        let mut changed = approval_for(&current);
        #[cfg(unix)]
        {
            changed.repository.inode = changed.repository.inode.wrapping_add(1);
        }
        #[cfg(windows)]
        {
            changed.repository.file_identity.1[0] ^= 0x5a;
        }
        fs::write(&record, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None,
            "inode or file identity"
        );

        let mut changed = approval_for(&current);
        changed.repository.created_ns = changed.repository.created_ns.wrapping_add(1);
        fs::write(&record, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None,
            "birth time"
        );

        let mut changed = approval_for(&current);
        changed.repository.path.push("replaced");
        fs::write(&record, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None,
            "path"
        );

        let mut changed = approval_for(&current);
        changed.version = GRANT_VERSION + 1;
        fs::write(&record, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None,
            "version"
        );

        let legacy = legacy_record(storage.path(), &current.checkout.path);
        fs::remove_file(&record).unwrap();

        let mut saved = current.clone();
        #[cfg(unix)]
        {
            saved.checkout.inode = saved.checkout.inode.wrapping_add(1);
        }
        #[cfg(windows)]
        {
            saved.checkout.file_identity.1[0] ^= 0x5a;
        }
        fs::write(&legacy, serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None,
            "legacy inode or file identity"
        );

        let mut saved = current.clone();
        saved.checkout.created_ns = saved.checkout.created_ns.wrapping_add(1);
        fs::write(&legacy, serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None,
            "legacy birth time"
        );

        let mut saved = current.clone();
        saved.checkout.path.push("replaced");
        fs::write(&legacy, serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None,
            "legacy path"
        );

        let mut saved = current.clone();
        saved.version = GRANT_VERSION;
        fs::write(&legacy, serde_json::to_vec(&saved).unwrap()).unwrap();
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None,
            "legacy version"
        );
    }

    /// Published FNV-1a 64 vectors, plus the filename a fixed path must produce.
    #[test]
    fn trust_persistence_stable_name_matches_fnv1a64_vector() {
        assert_eq!(fnv1a64(b"a"), 0xaf63dc4c8601ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x85944171f73967e8);
        let path = Path::new("/var/empty");
        assert_eq!(
            fnv1a64(b"/var/empty"),
            0x2772b6406d1afbdd,
            "pinned vector for the bytes of /var/empty"
        );
        assert_eq!(
            fnv1a64(path.as_os_str().as_encoded_bytes()),
            0x2772b6406d1afbdd
        );
        assert_eq!(
            repository_record(Path::new("store"), path)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
            "2772b6406d1afbdd.repository.json"
        );
        assert_eq!(
            legacy_record(Path::new("store"), path)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
            "2772b6406d1afbdd.json"
        );
    }

    #[test]
    fn trust_persistence_stable_name_record_is_found() {
        let repo = fixture();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let stable = storage.path().join(fnv_record_name(
            &current.common_dir.path,
            ".repository.json",
        ));
        let previous = storage.path().join(default_hasher_record_name(
            &current.common_dir.path,
            ".repository.json",
        ));
        assert_ne!(
            stable, previous,
            "this path must distinguish FNV-1a from DefaultHasher"
        );
        fs::write(
            &stable,
            serde_json::to_vec(&approval_for(&current)).unwrap(),
        )
        .unwrap();
        assert!(
            !previous.exists(),
            "the lookup must find the stable name with no DefaultHasher sibling"
        );
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::Repository
        );
    }

    #[test]
    fn trust_persistence_default_hasher_name_is_still_found() {
        let repo = fixture();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let previous = storage.path().join(default_hasher_record_name(
            &current.common_dir.path,
            ".repository.json",
        ));
        fs::write(
            &previous,
            serde_json::to_vec(&approval_for(&current)).unwrap(),
        )
        .unwrap();
        let stable = repository_record(storage.path(), &current.common_dir.path);
        assert_ne!(
            stable, previous,
            "stable filenames must not stay on DefaultHasher"
        );
        assert!(!stable.exists());
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::Repository
        );

        fs::remove_file(&previous).unwrap();
        let previous_legacy = storage
            .path()
            .join(default_hasher_record_name(&current.checkout.path, ".json"));
        fs::write(&previous_legacy, serde_json::to_vec(&current).unwrap()).unwrap();
        let stable_legacy = legacy_record(storage.path(), &current.checkout.path);
        assert_ne!(stable_legacy, previous_legacy);
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::Checkout
        );
    }

    #[cfg(unix)]
    #[test]
    fn trust_persistence_migrate_store_is_idempotent_and_skips_unsafe_entries() {
        use std::os::unix::fs::symlink;
        let repo = fixture();
        let other = fixture();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let foreign = identity(other.path().to_str().unwrap()).unwrap();

        let previous = storage.path().join(default_hasher_record_name(
            &current.common_dir.path,
            ".repository.json",
        ));
        fs::write(
            &previous,
            serde_json::to_vec(&approval_for(&current)).unwrap(),
        )
        .unwrap();
        let previous_legacy = storage
            .path()
            .join(default_hasher_record_name(&current.checkout.path, ".json"));
        fs::write(&previous_legacy, serde_json::to_vec(&current).unwrap()).unwrap();

        migrate_store(storage.path()).unwrap();
        let stable = repository_record(storage.path(), &current.common_dir.path);
        let stable_legacy = legacy_record(storage.path(), &current.checkout.path);
        assert!(stable.exists());
        assert!(stable_legacy.exists());
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::Repository,
            "the repository record outranks the legacy one that migrated beside it"
        );
        if previous != stable {
            assert!(
                !previous.exists(),
                "the old repository name was not retired"
            );
        }
        let once = fs::read_dir(storage.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        migrate_store(storage.path()).unwrap();
        let twice = fs::read_dir(storage.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(
            once.len(),
            twice.len(),
            "a second migration must not move files"
        );
        for name in &once {
            assert!(twice.contains(name), "second migration lost {name:?}");
        }

        let payload = storage.path().join("payload");
        fs::write(&payload, b"not-a-record").unwrap();
        let link = storage.path().join("linked.json");
        symlink(&payload, &link).unwrap();
        let corrupt = storage.path().join("corrupt.json");
        fs::write(&corrupt, b"{").unwrap();
        let oversized = storage.path().join("oversized.json");
        fs::write(&oversized, vec![b'x'; MAX_RECORD as usize + 1]).unwrap();
        let fifo = storage.path().join("pending.json");
        let cpath = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        migrate_store(storage.path()).unwrap();
        assert!(
            started.elapsed()
                < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(2)),
            "migration blocked on a fifo"
        );
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&corrupt).unwrap(), b"{");
        assert_eq!(fs::metadata(&oversized).unwrap().len(), MAX_RECORD + 1);
        assert!(fifo.exists());

        let occupied = repository_record(storage.path(), &foreign.common_dir.path);
        fs::write(
            &occupied,
            serde_json::to_vec(&approval_for(&current)).unwrap(),
        )
        .unwrap();
        let incoming = storage.path().join(default_hasher_record_name(
            &foreign.common_dir.path,
            ".repository.json",
        ));
        if incoming != occupied {
            fs::write(
                &incoming,
                serde_json::to_vec(&approval_for(&foreign)).unwrap(),
            )
            .unwrap();
            let kept = fs::read(&occupied).unwrap();
            migrate_store(storage.path()).unwrap();
            assert_eq!(
                fs::read(&occupied).unwrap(),
                kept,
                "migration renamed over a different repository's record"
            );
            assert!(incoming.exists());
        }
    }

    #[test]
    fn trust_persistence_migrate_store_stops_after_4096_entries() {
        assert_eq!(MAX_MIGRATION_ENTRIES, 4096);
        let storage = tempfile::tempdir().unwrap();
        let repo = fixture();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let mut grant = approval_for(&current);
        for n in 0..(MAX_MIGRATION_ENTRIES + 1) {
            grant.repository.path = PathBuf::from(format!("/synthetic/repo-{n}"));
            let path = storage.path().join(default_hasher_record_name(
                &grant.repository.path,
                ".repository.json",
            ));
            fs::write(&path, serde_json::to_vec(&grant).unwrap()).unwrap();
        }
        migrate_store(storage.path()).unwrap();
        let mut renamed = 0usize;
        let mut left = 0usize;
        for n in 0..(MAX_MIGRATION_ENTRIES + 1) {
            let repository = PathBuf::from(format!("/synthetic/repo-{n}"));
            let previous = storage
                .path()
                .join(default_hasher_record_name(&repository, ".repository.json"));
            let stable = storage
                .path()
                .join(fnv_record_name(&repository, ".repository.json"));
            if previous == stable {
                continue;
            }
            if stable.exists() {
                renamed += 1;
            }
            if previous.exists() {
                left += 1;
            }
        }
        assert_eq!(renamed, MAX_MIGRATION_ENTRIES);
        assert_eq!(left, 1);
    }

    /// How many times the cost of reading every record once a pass over the
    /// store may take, and the least it is ever held to (a pass faster than
    /// this cannot have scanned a store anything like this size).
    const RELATIVE_COST: u32 = 60;
    const MIN_ALLOWANCE: std::time::Duration = std::time::Duration::from_millis(50);

    #[test]
    fn trust_persistence_two_thousand_records_stay_under_budget() {
        let repo = fixture();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let mut grant = approval_for(&current);
        const RECORDS: usize = 2000;
        for n in 0..RECORDS {
            grant.repository.path = PathBuf::from(format!("/mix/{n}"));
            let (name, bytes) = if n % 3 == 2 {
                (format!("notes-{n}.txt"), b"{".to_vec())
            } else if n % 3 == 1 {
                let mut legacy = current.clone();
                legacy.checkout.path = grant.repository.path.clone();
                (
                    default_hasher_record_name(&legacy.checkout.path, ".json"),
                    serde_json::to_vec(&legacy).unwrap(),
                )
            } else {
                (
                    default_hasher_record_name(&grant.repository.path, ".repository.json"),
                    serde_json::to_vec(&grant).unwrap(),
                )
            };
            fs::write(storage.path().join(name), bytes).unwrap();
        }
        fs::write(
            storage.path().join(default_hasher_record_name(
                &current.common_dir.path,
                ".repository.json",
            )),
            serde_json::to_vec(&approval_for(&current)).unwrap(),
        )
        .unwrap();

        // The unit of work any pass over the store needs: reading every record
        // once. Measured here, beside the passes it is compared with, so a
        // slow or contended machine slows the yardstick as much as the passes.
        let started = std::time::Instant::now();
        for entry in fs::read_dir(storage.path()).unwrap() {
            std::hint::black_box(fs::read(entry.unwrap().path()).unwrap());
        }
        let yardstick = started.elapsed();

        let started = std::time::Instant::now();
        migrate_store(storage.path()).unwrap();
        let migrating = started.elapsed();
        let started = std::time::Instant::now();
        let scope = read_grant(storage.path(), &current).unwrap();
        let reading = started.elapsed();
        assert_eq!(scope, TrustScope::Repository);
        println!(
            "records={RECORDS} read_all={yardstick:?} migrate={migrating:?} read_grant={reading:?}"
        );
        // What matters is how the passes scale with the store: a per-record
        // rescan costs many reads of every record, which no clock speed hides.
        // A fixed wall-clock fraction of the hook budget also measured the
        // machine's load, so it could fail under contention with the code
        // unchanged.
        for (label, taken) in [("migrate", migrating), ("read_grant", reading)] {
            assert!(
                taken <= yardstick.saturating_mul(RELATIVE_COST).max(MIN_ALLOWANCE),
                "{label} took {taken:?} on {RECORDS} records; reading them all once takes {yardstick:?}"
            );
        }
        // And the hook's own budget is a ceiling whatever the yardstick says,
        // scaled for the machine like every wall-clock limit in the suite.
        for (label, taken) in [("migrate", migrating), ("read_grant", reading)] {
            assert!(
                taken < crate::test_support::coverage_relaxed(crate::hooks::BUDGET),
                "{label} took {taken:?} on {RECORDS} records, which threatens the {:?} hook budget",
                crate::hooks::BUDGET
            );
        }
    }

    #[test]
    fn trust_persistence_randomized_mutations_never_cross_authorize() {
        let repo = fixture();
        let other = fixture();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(repo.path().to_str().unwrap()).unwrap();
        let foreign = identity(other.path().to_str().unwrap()).unwrap();
        let record = repository_record(storage.path(), &current.common_dir.path);
        let foreign_record = repository_record(storage.path(), &foreign.common_dir.path);
        let original = serde_json::to_vec(&approval_for(&current)).unwrap();
        fs::write(&record, &original).unwrap();

        #[cfg(unix)]
        {
            let mut drifted = approval_for(&current);
            drifted.repository.device = drifted.repository.device.wrapping_add(1);
            drifted.approved.device = drifted.approved.device.wrapping_add(1);
            fs::write(&record, serde_json::to_vec(&drifted).unwrap()).unwrap();
            assert_eq!(
                read_grant(storage.path(), &current).unwrap(),
                TrustScope::Repository,
                "device drift of the approved repository"
            );
            assert!(!read_grant(storage.path(), &foreign).unwrap().runs_code());
            fs::write(&record, &original).unwrap();
        }

        let mut state = 0xdec0_de01_u64;
        for case in 0..48u64 {
            let mut bytes = original.clone();
            let start = (state as usize) % bytes.len();
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let len = (state as usize % 24) + 1;
            for offset in 0..len {
                let index = (start + offset) % bytes.len();
                bytes[index] ^= state.wrapping_add(case).rotate_left((offset as u32) % 8) as u8;
            }
            fs::write(&record, &bytes).unwrap();
            let own = std::panic::catch_unwind(|| read_grant(storage.path(), &current));
            let theirs = std::panic::catch_unwind(|| read_grant(storage.path(), &foreign));
            assert!(
                own.is_ok(),
                "case {case} panicked reading the mutated record"
            );
            assert!(
                theirs.is_ok(),
                "case {case} panicked reading the other repository"
            );
            let theirs = theirs.unwrap().unwrap_or(TrustScope::None);
            assert!(
                !theirs.runs_code(),
                "case {case} authorized a different repository: {theirs:?}"
            );
        }

        fs::write(&record, &original).unwrap();
        let mut toward = approval_for(&current);
        toward.repository.path = foreign.common_dir.path.clone();
        fs::write(&foreign_record, serde_json::to_vec(&toward).unwrap()).unwrap();
        assert!(
            !read_grant(storage.path(), &foreign).unwrap().runs_code(),
            "another repository's path with this repository's inode"
        );
        #[cfg(unix)]
        {
            let mut toward = approval_for(&foreign);
            toward.repository.inode = current.common_dir.inode;
            fs::write(&foreign_record, serde_json::to_vec(&toward).unwrap()).unwrap();
            assert!(!read_grant(storage.path(), &foreign).unwrap().runs_code());
            let mut toward = approval_for(&foreign);
            toward.repository.created_ns = current.common_dir.created_ns;
            fs::write(&foreign_record, serde_json::to_vec(&toward).unwrap()).unwrap();
            assert!(!read_grant(storage.path(), &foreign).unwrap().runs_code());
        }
        #[cfg(windows)]
        {
            let mut toward = approval_for(&foreign);
            toward.repository.file_identity = current.common_dir.file_identity;
            fs::write(&foreign_record, serde_json::to_vec(&toward).unwrap()).unwrap();
            assert!(
                !read_grant(storage.path(), &foreign).unwrap().runs_code(),
                "another repository's path with this file identity"
            );
        }
    }

    #[test]
    fn trust_persistence_concurrent_migrate_and_read_never_cross_authorize() {
        let first = fixture();
        let second = fixture();
        let storage = tempfile::tempdir().unwrap();
        let approved = identity(first.path().to_str().unwrap()).unwrap();
        let other = identity(second.path().to_str().unwrap()).unwrap();
        save_grant(storage.path(), &approval_for(&approved)).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let storage = storage.path();
                let approved = approved.clone();
                let other = other.clone();
                scope.spawn(move || {
                    for _ in 0..32 {
                        save_grant(storage, &approval_for(&approved)).unwrap();
                        migrate_store(storage).unwrap();
                        let own = read_grant(storage, &approved).unwrap();
                        let foreign = read_grant(storage, &other).unwrap();
                        assert_eq!(own, TrustScope::Repository);
                        assert!(!foreign.runs_code());
                    }
                });
            }
        });
    }

    /// A revoke and a migration each check and then act on the same directory.
    /// Held apart by one lock, the revoke can neither list a record the
    /// migration is about to move behind it nor leave the moved copy trusted.
    #[test]
    fn a_revoke_waits_for_a_migration_that_holds_the_store_lock() {
        let repo = fixture();
        let path = repo.path().to_str().unwrap().to_owned();
        let storage = tempfile::tempdir().unwrap();
        let current = identity(&path).unwrap();
        save_grant(storage.path(), &approval_for(&current)).unwrap();

        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let root = storage.path();
            scope.spawn(move || {
                with_store_lock(root, || {
                    held_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .unwrap();
            });
            held_rx.recv().unwrap();
            let path = &path;
            scope.spawn(move || {
                done_tx.send(revoke_at(root, path)).unwrap();
            });
            let waited = done_rx
                .recv_timeout(std::time::Duration::from_millis(400))
                .is_err();
            // Released before asserting, so a failure cannot leave the holder
            // thread blocked and hang the scope.
            let released = release_tx.send(());
            assert!(waited, "a revoke ran while a migration held the store lock");
            released.unwrap();
            done_rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the revoke finishes once the lock is free")
                .unwrap();
        });
        assert_eq!(
            read_grant(storage.path(), &current).unwrap(),
            TrustScope::None
        );
    }

    /// Whatever the interleaving, a revoke leaves no record that trusts the
    /// repository, whether the record sat under its old or its stable name.
    #[test]
    fn a_revoke_racing_a_migration_leaves_no_grant() {
        let repo = fixture();
        let path = repo.path().to_str().unwrap().to_owned();
        let current = identity(&path).unwrap();
        for _ in 0..40 {
            let storage = tempfile::tempdir().unwrap();
            let previous = storage.path().join(default_hasher_record_name(
                &current.common_dir.path,
                ".repository.json",
            ));
            fs::write(
                &previous,
                serde_json::to_vec(&approval_for(&current)).unwrap(),
            )
            .unwrap();
            std::thread::scope(|scope| {
                let root = storage.path();
                scope.spawn(move || migrate_store(root).unwrap());
                scope.spawn(|| revoke_at(root, &path).unwrap());
            });
            assert_eq!(
                read_grant(storage.path(), &current).unwrap(),
                TrustScope::None,
                "a migration undid a revoke"
            );
        }
    }

    #[test]
    fn a_free_name_is_not_replaced_by_a_migration_or_a_late_grant() {
        let source = tempfile::tempdir().unwrap();
        let from = source.path().join("from.json");
        let to = source.path().join("to.json");
        fs::write(&from, b"old").unwrap();
        fs::write(&to, b"newer grant").unwrap();
        let error = rename_no_replace(&from, &to).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"newer grant");
        assert!(from.exists(), "the source stays when the name is taken");
    }

    #[test]
    fn registered_sibling_worktree_resolves_and_rejects_subdirs_links_and_forgeries() {
        let base = tempfile::tempdir().unwrap();
        let main = base.path().join("main");
        let wt_b = base.path().join("wt-b");
        let other = base.path().join("other");
        let plain = base.path().join("plain");
        let bare = base.path().join("bare.git");
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(&plain).unwrap();
        fs::create_dir_all(&bare).unwrap();

        let git = |dir: &Path, args: &[&str]| {
            let mut cmd = std::process::Command::new("git");
            cmd.arg("-C")
                .arg(dir)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args);
            let out = cmd.output_locked().expect("run git");
            assert!(
                out.status.success(),
                "git {args:?} in {}: {}",
                dir.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        };

        git(&main, &["init", "-b", "main"]);
        fs::write(main.join("README.md"), "main\n").unwrap();
        git(&main, &["add", "README.md"]);
        git(&main, &["commit", "-m", "init"]);
        git(
            &main,
            &["worktree", "add", "-b", "feat", wt_b.to_str().unwrap()],
        );
        fs::create_dir_all(wt_b.join("sub")).unwrap();

        git(&other, &["init", "-b", "main"]);
        git(&bare, &["init", "--bare"]);

        let canon_main = main.canonicalize().unwrap();
        let canon_wt_b = wt_b.canonicalize().unwrap();

        assert_eq!(
            resolve_registered_worktree(&canon_main, "../wt-b"),
            Some(canon_wt_b.clone())
        );
        assert_eq!(
            resolve_registered_worktree(&canon_main, wt_b.to_str().unwrap()),
            Some(canon_wt_b.clone())
        );
        assert_eq!(
            resolve_registered_worktree(&canon_wt_b, "../main"),
            Some(canon_main.clone())
        );
        assert_eq!(
            resolve_registered_worktree(&canon_main, "../wt-b/sub"),
            None
        );
        assert_eq!(resolve_registered_worktree(&canon_main, "../plain"), None);
        assert_eq!(resolve_registered_worktree(&canon_main, "../other"), None);
        assert_eq!(
            resolve_registered_worktree(&canon_main, "../bare.git"),
            None
        );
        assert_eq!(resolve_registered_worktree(&canon_main, ".git"), None);
        assert_eq!(resolve_registered_worktree(&canon_main, "$HOME"), None);
        assert_eq!(resolve_registered_worktree(&canon_main, "~/wt-b"), None);

        let forged_no_backptr = base.path().join("forged-no-backptr");
        fs::create_dir_all(&forged_no_backptr).unwrap();
        fs::write(
            forged_no_backptr.join(".git"),
            format!(
                "gitdir: {}\n",
                canon_main.join(".git/worktrees/wt-b").display()
            ),
        )
        .unwrap();
        assert_eq!(
            resolve_registered_worktree(&canon_main, "../forged-no-backptr"),
            None
        );

        let forged_external = base.path().join("forged-external");
        let forged_gitdir = base.path().join("forged-external-gitdir");
        fs::create_dir_all(&forged_external).unwrap();
        fs::create_dir_all(&forged_gitdir).unwrap();
        fs::write(forged_gitdir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            forged_gitdir.join("commondir"),
            format!("{}\n", canon_main.join(".git").display()),
        )
        .unwrap();
        fs::write(
            forged_gitdir.join("gitdir"),
            format!("{}\n", forged_external.join(".git").display()),
        )
        .unwrap();
        fs::write(
            forged_external.join(".git"),
            format!("gitdir: {}\n", forged_gitdir.display()),
        )
        .unwrap();
        assert_eq!(
            resolve_registered_worktree(&canon_main, "../forged-external"),
            None
        );

        #[cfg(unix)]
        {
            let symlinked = base.path().join("symlinked-wt");
            fs::create_dir_all(&symlinked).unwrap();
            std::os::unix::fs::symlink(canon_main.join(".git"), symlinked.join(".git")).unwrap();
            assert_eq!(
                resolve_registered_worktree(&canon_main, "../symlinked-wt"),
                None
            );
        }
    }

    #[test]
    fn approved_checkouts_in_enumerates_live_repository_and_legacy_grants_and_skips_recreated_or_bare(
    ) {
        let base = tempfile::tempdir().unwrap();
        let store = base.path().join("trust-store");
        fs::create_dir_all(&store).unwrap();

        let repo_a = base.path().join("repo-a");
        let repo_legacy = base.path().join("repo-legacy");
        let repo_replaced = base.path().join("repo-replaced");
        let bare = base.path().join("bare.git");

        let git = |dir: &Path, args: &[&str]| {
            fs::create_dir_all(dir).unwrap();
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output_locked()
                .unwrap();
            assert!(out.status.success());
        };
        git(&repo_a, &["init", "-b", "main"]);
        git(&repo_legacy, &["init", "-b", "main"]);
        git(&repo_replaced, &["init", "-b", "main"]);
        git(&bare, &["init", "--bare"]);

        let id_a = identity(repo_a.to_str().unwrap()).unwrap();
        let grant_a = Grant {
            version: GRANT_VERSION,
            repository: id_a.common_dir.clone(),
            approved: id_a.checkout.clone(),
            granted_by: None,
            granted_at: None,
            portable: None,
        };
        fs::write(
            repository_record(&store, &id_a.common_dir.path),
            serde_json::to_vec(&grant_a).unwrap(),
        )
        .unwrap();

        let id_legacy = identity(repo_legacy.to_str().unwrap()).unwrap();
        fs::write(
            legacy_record(&store, &id_legacy.checkout.path),
            serde_json::to_vec(&id_legacy).unwrap(),
        )
        .unwrap();

        let id_replaced = identity(repo_replaced.to_str().unwrap()).unwrap();
        let grant_replaced = Grant {
            version: GRANT_VERSION,
            repository: id_replaced.common_dir.clone(),
            approved: id_replaced.checkout.clone(),
            granted_by: None,
            granted_at: None,
            portable: None,
        };
        fs::write(
            repository_record(&store, &id_replaced.common_dir.path),
            serde_json::to_vec(&grant_replaced).unwrap(),
        )
        .unwrap();
        // Recreate `repo_replaced` (new inode/birth time): stored grant must NOT admit it!
        fs::remove_dir_all(&repo_replaced).unwrap();
        git(&repo_replaced, &["init", "-b", "main"]);

        let id_bare = identity(bare.to_str().unwrap()).unwrap();
        let grant_bare = Grant {
            version: GRANT_VERSION,
            repository: id_bare.common_dir.clone(),
            approved: id_bare.checkout.clone(),
            granted_by: None,
            granted_at: None,
            portable: None,
        };
        fs::write(
            repository_record(&store, &id_bare.common_dir.path),
            serde_json::to_vec(&grant_bare).unwrap(),
        )
        .unwrap();

        let found = approved_checkouts_in(&store, false);
        assert!(found.contains(&id_a.checkout.path), "{found:?}");
        assert!(found.contains(&id_legacy.checkout.path), "{found:?}");
        assert!(
            !found.contains(&repo_replaced.canonicalize().unwrap()),
            "recreated repository with different inode/birth time must not be enumerated: {found:?}"
        );
        assert!(
            !found.contains(&id_bare.checkout.path),
            "bare repository has no working tree and must be skipped: {found:?}"
        );
    }

    #[test]
    fn read_grant_with_fallback_reads_legacy_only_while_primary_absent() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);

        let primary = dir.path().join("Waylode/repository-trust-v1");
        let legacy = dir.path().join("GitPulse/repository-trust-v1");
        fs::create_dir_all(&legacy).unwrap();

        let current = identity(repo.to_str().unwrap()).unwrap();
        let grant = Grant {
            version: GRANT_VERSION,
            repository: current.common_dir.clone(),
            approved: current.checkout.clone(),
            granted_by: None,
            granted_at: None,
            portable: None,
        };
        fs::write(
            repository_record(&legacy, &current.common_dir.path),
            serde_json::to_vec(&grant).unwrap(),
        )
        .unwrap();

        // 1. Primary absent, legacy has valid grant -> falls back read-only and admits.
        assert_eq!(
            read_grant_with_fallback(&primary, Some(&legacy), &current).unwrap(),
            TrustScope::Repository
        );

        // 2. Explicit hermetic override (legacy = None) -> does NOT fall back.
        assert_eq!(
            read_grant_with_fallback(&primary, None, &current).unwrap(),
            TrustScope::None
        );

        // 3. Once primary dir exists (migrated or Waylode revoked), legacy is never consulted.
        fs::create_dir_all(&primary).unwrap();
        assert_eq!(
            read_grant_with_fallback(&primary, Some(&legacy), &current).unwrap(),
            TrustScope::None
        );
    }

    #[test]
    fn list_trusted_repositories_classifies_protected_folders_lexically_and_dedupes() {
        let base = tempfile::tempdir().unwrap();
        let store = base.path().join("trust-store");
        fs::create_dir_all(&store).unwrap();

        let home = base.path().join("home");
        let desktop_repo = home.join("Desktop").join("my-desktop-repo");
        let docs_repo = home.join("Documents").join("my-docs-repo");
        let downloads_repo = home.join("Downloads").join("my-dl-repo");
        let code_repo = home.join("Code").join("my-code-repo");
        let missing_code_repo = home.join("Code").join("removed-repo");

        // Do not create Desktop/Documents/Downloads on disk: lexical classification
        // must work without touching them and must report `exists: None`.
        let fake_identity = |checkout: &Path| {
            let dir_id = |p: PathBuf| DirectoryIdentity {
                path: p,
                created_ns: 42,
                #[cfg(unix)]
                device: 1,
                #[cfg(unix)]
                inode: 1,
                #[cfg(windows)]
                file_identity: (1, [0; 16]),
            };
            let git_dir = checkout.join(".git");
            Identity {
                version: 1,
                checkout: dir_id(checkout.to_path_buf()),
                git_dir: dir_id(git_dir.clone()),
                common_dir: dir_id(git_dir),
            }
        };

        // Desktop: repository grant
        let id_desktop = fake_identity(&desktop_repo);
        let grant_desktop = Grant {
            version: GRANT_VERSION,
            repository: id_desktop.common_dir.clone(),
            approved: id_desktop.checkout.clone(),
            granted_by: None,
            granted_at: None,
            portable: None,
        };
        fs::write(
            repository_record(&store, &id_desktop.common_dir.path),
            serde_json::to_vec(&grant_desktop).unwrap(),
        )
        .unwrap();

        // Documents: legacy checkout grant
        let id_docs = fake_identity(&docs_repo);
        fs::write(
            legacy_record(&store, &id_docs.checkout.path),
            serde_json::to_vec(&id_docs).unwrap(),
        )
        .unwrap();

        // Downloads: legacy + upgraded repository grant -> must dedupe to "repository"
        let id_downloads = fake_identity(&downloads_repo);
        fs::write(
            legacy_record(&store, &id_downloads.checkout.path),
            serde_json::to_vec(&id_downloads).unwrap(),
        )
        .unwrap();
        let grant_downloads = Grant {
            version: GRANT_VERSION,
            repository: id_downloads.common_dir.clone(),
            approved: id_downloads.checkout.clone(),
            granted_by: None,
            granted_at: None,
            portable: None,
        };
        fs::write(
            repository_record(&store, &id_downloads.common_dir.path),
            serde_json::to_vec(&grant_downloads).unwrap(),
        )
        .unwrap();

        // Non-protected existing repo under Code
        fs::create_dir_all(&code_repo).unwrap();
        crate::test_support::git_in(&code_repo, &["init", "-b", "main"]);
        let id_code = identity(code_repo.to_str().unwrap()).unwrap();
        let grant_code = Grant {
            version: GRANT_VERSION,
            repository: id_code.common_dir.clone(),
            approved: id_code.checkout.clone(),
            granted_by: None,
            granted_at: None,
            portable: None,
        };
        fs::write(
            repository_record(&store, &id_code.common_dir.path),
            serde_json::to_vec(&grant_code).unwrap(),
        )
        .unwrap();

        // Non-protected missing repo under Code -> exists: Some(false)
        let id_missing = fake_identity(&missing_code_repo);
        let grant_missing = Grant {
            version: GRANT_VERSION,
            repository: id_missing.common_dir.clone(),
            approved: id_missing.checkout.clone(),
            granted_by: None,
            granted_at: None,
            portable: None,
        };
        fs::write(
            repository_record(&store, &id_missing.common_dir.path),
            serde_json::to_vec(&grant_missing).unwrap(),
        )
        .unwrap();

        let entries = list_trusted_repositories_in(&store, false, Some(&home)).unwrap();
        let by_path: HashMap<&str, &TrustedRepositoryEntry> =
            entries.iter().map(|e| (e.path.as_str(), e)).collect();

        let d_entry = by_path[desktop_repo.to_str().unwrap()];
        assert_eq!(d_entry.scope, "repository");
        assert_eq!(d_entry.protected_folder.as_deref(), Some("Desktop"));
        assert_eq!(d_entry.exists, None);

        let docs_entry = by_path[docs_repo.to_str().unwrap()];
        assert_eq!(docs_entry.scope, "checkout");
        assert_eq!(docs_entry.protected_folder.as_deref(), Some("Documents"));
        assert_eq!(docs_entry.exists, None);

        let dl_entry = by_path[downloads_repo.to_str().unwrap()];
        assert_eq!(dl_entry.scope, "repository");
        assert_eq!(dl_entry.protected_folder.as_deref(), Some("Downloads"));
        assert_eq!(dl_entry.exists, None);

        let code_entry = by_path[id_code.checkout.path.to_str().unwrap()];
        assert_eq!(code_entry.scope, "repository");
        assert_eq!(code_entry.protected_folder, None);
        assert_eq!(code_entry.exists, Some(true));

        let missing_entry = by_path[missing_code_repo.to_str().unwrap()];
        assert_eq!(missing_entry.scope, "repository");
        assert_eq!(missing_entry.protected_folder, None);
        assert_eq!(missing_entry.exists, Some(false));
    }

    #[test]
    fn revoking_when_only_legacy_store_exists_materializes_primary_and_blocks_revoked_repo() {
        let base = tempfile::tempdir().unwrap();
        let legacy = base.path().join("GitPulse/repository-trust-v1");
        let primary = base.path().join("Waylode/repository-trust-v1");
        let repo_a = base.path().join("repo-a");
        let repo_b = base.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        crate::test_support::git_in(&repo_a, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo_b, &["init", "-b", "main"]);

        let id_a = identity(repo_a.to_str().unwrap()).unwrap();
        let id_b = identity(repo_b.to_str().unwrap()).unwrap();
        save_grant(
            &legacy,
            &Grant {
                version: GRANT_VERSION,
                repository: id_a.common_dir.clone(),
                approved: id_a.checkout.clone(),
                granted_by: None,
                granted_at: None,
                portable: None,
            },
        )
        .unwrap();
        save_grant(
            &legacy,
            &Grant {
                version: GRANT_VERSION,
                repository: id_b.common_dir.clone(),
                approved: id_b.checkout.clone(),
                granted_by: None,
                granted_at: None,
                portable: None,
            },
        )
        .unwrap();

        assert!(!primary.exists());
        assert_eq!(
            read_grant_with_fallback(&primary, Some(&legacy), &id_a).unwrap(),
            TrustScope::Repository
        );
        assert_eq!(
            read_grant_with_fallback(&primary, Some(&legacy), &id_b).unwrap(),
            TrustScope::Repository
        );

        // Revoking repo_a must materialize `primary`, remove repo_a from it,
        // keep repo_b trusted, and never fall back to `legacy` again.
        revoke_with_fallback(&primary, Some(&legacy), repo_a.to_str().unwrap()).unwrap();
        assert!(primary.is_dir());
        assert_eq!(
            read_grant_with_fallback(&primary, Some(&legacy), &id_a).unwrap(),
            TrustScope::None
        );
        assert_eq!(
            read_grant_with_fallback(&primary, Some(&legacy), &id_b).unwrap(),
            TrustScope::Repository
        );
        // Legacy store remains intact for rollback.
        assert_eq!(read_grant(&legacy, &id_a).unwrap(), TrustScope::Repository);

        // Revoking the last remaining repo leaves an authoritative empty primary.
        revoke_with_fallback(&primary, Some(&legacy), repo_b.to_str().unwrap()).unwrap();
        assert_eq!(
            read_grant_with_fallback(&primary, Some(&legacy), &id_b).unwrap(),
            TrustScope::None
        );
    }

    #[test]
    fn grant_with_remember_materializes_legacy_records_before_saving_primary() {
        let base = tempfile::tempdir().unwrap();
        let legacy = base.path().join("GitPulse/repository-trust-v1");
        let primary = base.path().join("Waylode/repository-trust-v1");
        let repo_a = base.path().join("repo-a");
        let repo_b = base.path().join("repo-b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        crate::test_support::git_in(&repo_a, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo_b, &["init", "-b", "main"]);

        let id_a = identity(repo_a.to_str().unwrap()).unwrap();
        let id_b = identity(repo_b.to_str().unwrap()).unwrap();
        save_grant(
            &legacy,
            &Grant {
                version: GRANT_VERSION,
                repository: id_a.common_dir.clone(),
                approved: id_a.checkout.clone(),
                granted_by: None,
                granted_at: None,
                portable: None,
            },
        )
        .unwrap();

        assert!(!primary.exists());
        // Granting repo_b while only legacy exists must materialize repo_a into
        // `primary` first so repo_a does not disappear once `primary` is created.
        save_grant_with_fallback(
            &primary,
            Some(&legacy),
            &Grant {
                version: GRANT_VERSION,
                repository: id_b.common_dir.clone(),
                approved: id_b.checkout.clone(),
                granted_by: None,
                granted_at: None,
                portable: None,
            },
        )
        .unwrap();

        assert!(primary.is_dir());
        assert_eq!(read_grant(&primary, &id_a).unwrap(), TrustScope::Repository);
        assert_eq!(read_grant(&primary, &id_b).unwrap(), TrustScope::Repository);
        assert_eq!(
            read_grant_with_fallback(&primary, Some(&legacy), &id_a).unwrap(),
            TrustScope::Repository
        );
        assert_eq!(
            read_grant_with_fallback(&primary, Some(&legacy), &id_b).unwrap(),
            TrustScope::Repository
        );
        // Materialization lock file was created in parent dir.
        assert!(base.path().join("Waylode").join(MATERIALIZE_LOCK).exists());
    }

    /// Two plain repositories (a plain `git init` is inert, not approved) and
    /// a pre-rename store that approves both of them.
    fn legacy_store_approving_two_repositories() -> (
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        tempfile::TempDir,
        tempfile::TempDir,
        Identity,
        Identity,
    ) {
        let base = tempfile::tempdir().unwrap();
        let legacy = base.path().join("GitPulse/repository-trust-v1");
        let primary = base.path().join("Waylode/repository-trust-v1");
        let repo_a = fixture();
        let repo_b = fixture();
        let id_a = identity(repo_a.path().to_str().unwrap()).unwrap();
        let id_b = identity(repo_b.path().to_str().unwrap()).unwrap();
        for id in [&id_a, &id_b] {
            save_grant(
                &legacy,
                &Grant {
                    version: GRANT_VERSION,
                    repository: id.common_dir.clone(),
                    approved: id.checkout.clone(),
                    granted_by: None,
                    granted_at: None,
                    portable: None,
                },
            )
            .unwrap();
        }
        (base, primary, legacy, repo_a, repo_b, id_a, id_b)
    }

    #[test]
    fn a_grant_only_the_pre_rename_store_holds_still_admits_through_resolve() {
        let (_base, primary, legacy, _a, _b, id_a, _id_b) =
            legacy_store_approving_two_repositories();
        assert!(!primary.exists());
        assert_eq!(
            resolve_in(&primary, Some(&legacy), &id_a).unwrap().scope,
            TrustScope::Repository,
            "an approval made before the rename is still an approval"
        );
        // Without the legacy store the same repository is only inert, where
        // inert admission exists (`inert::assess` is Unix-only); elsewhere it
        // is not approved at all.
        #[cfg(unix)]
        assert_eq!(
            resolve_in(&primary, None, &id_a).unwrap().scope,
            TrustScope::Inert
        );
        #[cfg(not(unix))]
        assert_eq!(
            resolve_in(&primary, None, &id_a).unwrap().scope,
            TrustScope::None
        );
    }

    #[test]
    fn trusting_a_folder_keeps_the_approvals_only_the_pre_rename_store_holds() {
        let (base, primary, legacy, _a, _b, id_a, id_b) = legacy_store_approving_two_repositories();
        let folder_dir = base.path().join("elsewhere");
        fs::create_dir_all(&folder_dir).unwrap();
        let places = folder::Places::default();
        let path = folder_dir.to_str().unwrap();
        let preview = folder::inspect_in(&primary, path, &places).unwrap();
        folder::grant_confirmed_in(
            &primary,
            Some(&legacy),
            path,
            &preview.identity,
            GrantSource::Cli,
            &places,
            &|_, _| true,
        )
        .unwrap();
        assert!(primary.is_dir(), "the folder record created the store");
        for id in [&id_a, &id_b] {
            assert_eq!(
                resolve_in(&primary, Some(&legacy), id).unwrap().scope,
                TrustScope::Repository,
                "a folder grant must not hide an approval from before the rename"
            );
        }
    }

    #[test]
    fn revoking_a_pre_rename_approval_asks_again_and_leaves_the_others() {
        let (_base, primary, legacy, repo_a, _b, id_a, id_b) =
            legacy_store_approving_two_repositories();
        revoke_with_fallback(&primary, Some(&legacy), repo_a.path().to_str().unwrap()).unwrap();
        let revoked = resolve_in(&primary, Some(&legacy), &id_a).unwrap();
        assert!(revoked.always_ask, "the revoke records an always-ask");
        assert_eq!(revoked.scope, TrustScope::None);
        assert_eq!(
            resolve_in(&primary, Some(&legacy), &id_b).unwrap().scope,
            TrustScope::Repository,
            "revoking one repository must not hide the other pre-rename approval"
        );
    }

    #[cfg(unix)]
    #[test]
    fn portable_trust_token_admits_moved_repo_with_fresh_inode_and_refuses_shared_dir() {
        use std::os::unix::fs::PermissionsExt;

        let base = tempfile::tempdir().unwrap();
        let store = base.path().join("trust-store");
        fs::create_dir_all(&store).unwrap();

        // Create repo A and grant repository trust (which also writes a signed portable token).
        let repo_a = base.path().join("mount-a").join("proj");
        fs::create_dir_all(repo_a.join(".git/objects")).unwrap();
        fs::create_dir_all(repo_a.join(".git/refs")).unwrap();
        fs::write(repo_a.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::set_permissions(&repo_a, fs::Permissions::from_mode(0o700)).unwrap();
        let id_a = identity(repo_a.to_str().unwrap()).unwrap();
        save_grant(
            &store,
            &Grant {
                version: GRANT_VERSION,
                repository: id_a.common_dir.clone(),
                approved: id_a.checkout.clone(),
                granted_by: Some(GrantSource::Desktop),
                granted_at: Some(now_secs()),
                portable: None,
            },
        )
        .unwrap();
        ensure_portable_grant_in(&store, &repo_a).unwrap();
        assert_eq!(
            resolve_in(&store, None, &id_a).unwrap().scope,
            TrustScope::Repository
        );

        // Read the portable repo ID anchored in repo A's .git/waylode-repo-id.
        let portable_id = crate::portable_repo_id::read_for_common_dir(&repo_a.join(".git"))
            .expect("grant must anchor portable repo ID");

        // Create repo B at a different mount path with a fresh inode and the same portable ID.
        let repo_b = base.path().join("mount-b").join("proj");
        fs::create_dir_all(repo_b.join(".git/objects")).unwrap();
        fs::create_dir_all(repo_b.join(".git/refs")).unwrap();
        fs::write(repo_b.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::set_permissions(&repo_b, fs::Permissions::from_mode(0o700)).unwrap();
        crate::portable_repo_id::write_for_common_dir(&repo_b.join(".git"), &portable_id).unwrap();

        let id_b = identity(repo_b.to_str().unwrap()).unwrap();
        assert_ne!(id_a.common_dir, id_b.common_dir);
        assert_eq!(
            resolve_in(&store, None, &id_b).unwrap().scope,
            TrustScope::Repository,
            "signed portable trust token must admit moved repository with fresh inode"
        );

        // Making the directory group/world-writable must fail closed with REPOSITORY_DIRECTORY_IS_SHARED.
        fs::set_permissions(&repo_b, fs::Permissions::from_mode(0o777)).unwrap();
        let err = match resolve_in(&store, None, &id_b) {
            Ok(res) => panic!(
                "expected shared-directory refusal, got scope {:?}",
                res.scope
            ),
            Err(e) => e,
        };
        assert!(
            format!("{err:?}").contains(SHARED_DIRECTORY),
            "expected shared-directory refusal, got: {:?}",
            err
        );
        // Restore private permissions so tempdir cleanup always succeeds.
        fs::set_permissions(&repo_b, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
