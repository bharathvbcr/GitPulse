//! Trusted folder: one approval for every repository inside a folder.
//!
//! A person approves a folder once (`~/code`, say) and every repository whose
//! common Git directory is inside it is trusted as if they had approved it
//! themselves, including repositories that appear there later. That is the
//! trade, and the confirmation names it.
//!
//! # What is checked, every time
//!
//! * The record binds the folder by [`DirectoryIdentity`]: path, inode and birth
//!   time, compared against the directory at that path now. A folder deleted and
//!   recreated, or another directory moved into its place, is not the folder
//!   that was approved, and admits nothing.
//! * "Inside" is a component-wise prefix of the repository's canonical common
//!   directory, so `/code2/x` is not inside `/code`, and a symlink is judged by
//!   where it leads: a repository reached through a link into the folder but
//!   living elsewhere is not inside, and one living inside is, however it is
//!   reached.
//! * The caller still has to prove the checkout is a member of the repository
//!   ([`super::member_of_repository`]), as every other grant does.
//!
//! # Where a folder cannot be
//!
//! [`refusal`] says no to the filesystem root, the home folder and every
//! ancestor of it, temporary folders, `~/Downloads`, `~/.Trash` and `/Volumes`
//! itself: places where a repository arrives from somewhere else, on someone
//! else's say-so. The set of places is a pure function of the home folder and the
//! temporary roots it is given, so a test states them rather than bypassing the
//! rule.
//!
//! # Store shape
//!
//! A new kind of record in the same store, through the same writer and lock as
//! every grant ([`super::save_record`]), named `<hash>.trusted-folder`. Its
//! fields (`kind`, `schema`, `folder`, `granted_by`) fail to parse as either of
//! the older record shapes and its name is not `*.json`, so an older build
//! lists, migrates and revokes around it. It admits nothing on an older build,
//! which has no such rule.

use super::{
    directory, fnv1a64, member_of_repository, publish_locked, stored, with_store_lock,
    CommandError, DirectoryIdentity, GrantSource, Identity, MAX_MIGRATION_ENTRIES,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const SUFFIX: &str = ".trusted-folder";
const KIND: &str = "trusted_folder";
const SCHEMA: u32 = 1;
/// How many trusted folders the store holds. A person has a handful.
pub(crate) const MAX_FOLDERS: usize = 32;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Record {
    kind: String,
    schema: u32,
    folder: DirectoryIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    granted_by: Option<GrantSource>,
}

fn record_path(root: &Path, folder: &Path) -> PathBuf {
    root.join(format!(
        "{:016x}{SUFFIX}",
        fnv1a64(folder.as_os_str().as_encoded_bytes())
    ))
}

/// The places a folder cannot be trusted from, as data.
#[derive(Clone, Debug, Default)]
pub struct Places {
    pub home: Option<PathBuf>,
    /// Canonical temporary roots: `/tmp`, `/private/tmp`, `/var/folders`,
    /// `$TMPDIR` and `std::env::temp_dir()`.
    pub temporary: Vec<PathBuf>,
}

impl Places {
    /// The places of this machine, canonicalised where they exist.
    pub fn here() -> Self {
        let canon = |path: PathBuf| path.canonicalize().unwrap_or(path);
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .map(canon);
        let mut temporary: Vec<PathBuf> = [
            "/tmp",
            "/private/tmp",
            "/var/folders",
            "/private/var/folders",
        ]
        .into_iter()
        .map(|p| canon(PathBuf::from(p)))
        .collect();
        temporary.push(canon(std::env::temp_dir()));
        if let Some(tmpdir) = std::env::var_os("TMPDIR") {
            temporary.push(canon(PathBuf::from(tmpdir)));
        }
        temporary.sort();
        temporary.dedup();
        Self { home, temporary }
    }
}

/// Why `folder` (canonical) cannot be a trusted folder, or `None`.
pub fn refusal(folder: &Path, places: &Places) -> Option<String> {
    if folder.parent().is_none() {
        return Some("the filesystem root cannot be a trusted folder".into());
    }
    if let Some(home) = &places.home {
        // The home folder and every folder that contains it: trusting `/Users`
        // trusts every repository of every account on the machine.
        if home.starts_with(folder) {
            return Some(
                "the home folder, and every folder that contains it, cannot be a trusted folder"
                    .into(),
            );
        }
        for (name, what) in [("Downloads", "Downloads"), (".Trash", "the Trash")] {
            if folder.starts_with(home.join(name)) {
                return Some(format!(
                    "{what} cannot be a trusted folder: what lands there came from elsewhere"
                ));
            }
        }
    }
    for temporary in &places.temporary {
        // Inside one, or above one (trusting `/var` trusts `/var/folders`).
        if folder.starts_with(temporary) || temporary.starts_with(folder) {
            return Some("a temporary folder cannot be a trusted folder".into());
        }
    }
    if folder == Path::new("/Volumes") {
        return Some(
            "/Volumes itself cannot be a trusted folder: it holds every drive that is plugged in"
                .into(),
        );
    }
    None
}

/// What the person is shown before they approve a folder.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FolderPreview {
    /// The canonical folder.
    pub path: String,
    /// Opaque snapshot returned to the grant unchanged, as for a repository.
    pub identity: String,
    /// Why this folder cannot be trusted, when it cannot.
    pub refused: Option<String>,
    /// Whether it already is.
    pub trusted: bool,
}

/// The identity of the folder at `path` now, serialised.
fn snapshot(path: &str) -> Result<DirectoryIdentity, CommandError> {
    if path.is_empty() || path.contains('\0') {
        return Err("Invalid folder path".into());
    }
    directory(Path::new(path))
}

pub fn inspect(path: &str) -> Result<FolderPreview, CommandError> {
    inspect_with(path, &Places::here())
}

/// [`inspect`] with the places a folder cannot be stated by the caller: the
/// desktop and the command line pass this machine's; a test passes its own.
pub fn inspect_with(path: &str, places: &Places) -> Result<FolderPreview, CommandError> {
    inspect_in(&super::persistent_root()?, path, places)
}

pub(crate) fn inspect_in(
    root: &Path,
    path: &str,
    places: &Places,
) -> Result<FolderPreview, CommandError> {
    let identity = snapshot(path)?;
    let trusted = matches!(
        stored::<Record>(&record_path(root, &identity.path)),
        Ok(Some(record)) if record.folder.same_persisted_object(&identity)
    );
    Ok(FolderPreview {
        path: identity.path.to_string_lossy().into_owned(),
        refused: refusal(&identity.path, places),
        identity: serde_json::to_string(&identity).map_err(|e| e.to_string())?,
        trusted,
    })
}

/// Records a trusted folder after `confirm` says yes, naming the trade.
pub fn grant_confirmed_as(
    path: &str,
    expected_identity: &str,
    source: GrantSource,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<(), CommandError> {
    grant_confirmed_with(path, expected_identity, source, &Places::here(), confirm)
}

/// [`grant_confirmed_as`] with the person not confirming reported as `Ok(false)`:
/// nothing was granted, which is an answer and not a fault (the desktop shows
/// it as a status, not an error). Only the confirmation's own refusal is mapped.
/// A folder that is refused, or that changed while the dialog was open, is still
/// an error, so a grant still fails closed on everything but a clean "no".
pub fn grant_confirmed_outcome(
    path: &str,
    expected_identity: &str,
    source: GrantSource,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<bool, CommandError> {
    outcome(confirm, |ask| {
        grant_confirmed_as(path, expected_identity, source, ask)
    })
}

pub(super) fn outcome(
    confirm: &dyn Fn(&str, &str) -> bool,
    grant: impl FnOnce(&dyn Fn(&str, &str) -> bool) -> Result<(), CommandError>,
) -> Result<bool, CommandError> {
    let declined = std::cell::Cell::new(false);
    let asked = |title: &str, body: &str| {
        let confirmed = confirm(title, body);
        declined.set(!confirmed);
        confirmed
    };
    match grant(&asked) {
        Ok(()) => Ok(true),
        Err(_) if declined.get() => Ok(false),
        Err(error) => Err(error),
    }
}

/// [`grant_confirmed_as`] with the places a folder cannot be stated by the caller.
pub fn grant_confirmed_with(
    path: &str,
    expected_identity: &str,
    source: GrantSource,
    places: &Places,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<(), CommandError> {
    grant_confirmed_in(
        &super::persistent_root()?,
        super::legacy_persistent_root().as_deref(),
        path,
        expected_identity,
        source,
        places,
        confirm,
    )
}

pub(crate) fn grant_confirmed_in(
    root: &Path,
    legacy: Option<&Path>,
    path: &str,
    expected_identity: &str,
    source: GrantSource,
    places: &Places,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<(), CommandError> {
    if expected_identity.len() as u64 > super::MAX_RECORD {
        return Err("Folder identity is too large".into());
    }
    let preview = inspect_in(root, path, places)?;
    if let Some(reason) = preview.refused {
        return Err(format!("Not trusted: {reason}").into());
    }
    let message = format!(
        "Trust the folder at:\n\n{}\n\nEvery repository inside this folder, including ones added \
         later, can run its hooks, scripts and tools on this computer, and Waylode's agents will \
         be allowed to start in it. Only continue if you trust everyone who can put a repository \
         there.",
        preview.path
    );
    if !confirm("Trust this folder?", &message) {
        return Err("Folder was not trusted: the approval was not confirmed".into());
    }
    let identity = snapshot(path)?;
    if serde_json::to_string(&identity).map_err(|e| e.to_string())? != expected_identity {
        return Err(
            "Folder changed while trust was being requested. Inspect and approve it again.".into(),
        );
    }
    let record = Record {
        kind: KIND.into(),
        schema: SCHEMA,
        folder: identity.clone(),
        granted_by: Some(source),
    };
    // A folder record is the first write that can create `root`. Once `root`
    // exists the pre-rename store is no longer read, so what it holds has to be
    // copied in first or every approval made before the rename would vanish.
    super::materialize_from_legacy_if_needed(root, legacy)?;
    fs::create_dir_all(root).map_err(|e| format!("Cannot create repository trust storage: {e}"))?;
    // The same lock and the same publish as every grant. The cap is counted under
    // the lock, so two grants racing cannot both pass it, and a re-grant of a
    // folder already trusted replaces its record rather than using up a slot.
    with_store_lock(root, || {
        let path = record_path(root, &identity.path);
        let others = records(root)
            .into_iter()
            .filter(|held| *held != path)
            .count();
        if others >= MAX_FOLDERS {
            return Err(format!(
                "Cannot trust another folder: {MAX_FOLDERS} folders are already trusted"
            )
            .into());
        }
        publish_locked(root, &path, &record)
    })
}

/// Every trusted-folder record in `root`, bounded.
fn records(root: &Path) -> Vec<PathBuf> {
    match fs::read_dir(root) {
        Ok(entries) => entries
            .take(MAX_MIGRATION_ENTRIES)
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(SUFFIX))
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// The trusted folder that contains this repository's common Git directory, if
/// there is one. Looked up by hashing each ancestor of the common directory, so
/// the cost is the depth of the path, not the size of the store.
///
/// Membership is the caller's: [`super::resolve`] has already required it.
pub(super) fn covering(
    root: &Path,
    current: &Identity,
) -> Result<Option<DirectoryIdentity>, CommandError> {
    debug_assert!(member_of_repository(current));
    for ancestor in current.common_dir.path.ancestors() {
        // `/` is never a trusted folder, and the `ancestors` walk ends there.
        if ancestor.parent().is_none() {
            break;
        }
        let record = match stored::<Record>(&record_path(root, ancestor)) {
            Ok(Some(record)) => record,
            Ok(None) => continue,
            // A record that cannot be read covers nothing; reading it again
            // fails the same way, so this is not a way to be admitted.
            Err(_) => continue,
        };
        if record.kind != KIND || record.schema != SCHEMA {
            continue;
        }
        // Bound to the directory at that path *now*: path, inode and birth time.
        let Ok(now) = directory(ancestor) else {
            continue;
        };
        if record.folder.same_persisted_object(&now) {
            return Ok(Some(now));
        }
    }
    Ok(None)
}

/// One trusted folder in the store, as the listing shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FolderListing {
    pub folder: PathBuf,
    pub granted_by: GrantSource,
    /// Whether the directory at that path is still the one that was approved.
    /// One that is not admits nothing.
    pub live: bool,
}

/// Every trusted folder and how much of the store that is, for the desktop's
/// settings. Mirrored by `FolderList` in `src/lib/repos/trustedFolders.ts`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct FolderList {
    pub folders: Vec<FolderListing>,
    /// More records exist than were read, so a folder may be missing from `folders`.
    pub truncated: bool,
    /// Trusted-folder records that could not be read. They trust nothing and
    /// cannot be removed from the listing. Only folder records are counted, not
    /// the store-wide figure [`super::GrantList::unreadable`].
    pub unreadable: u32,
}

/// Every trusted folder, for the desktop's settings. Read only.
pub fn list_all() -> Result<FolderList, CommandError> {
    Ok(folder_list(super::list_grants()?))
}

pub(super) fn folder_list(grants: super::GrantList) -> FolderList {
    FolderList {
        folders: grants.folders,
        truncated: grants.truncated,
        unreadable: grants.unreadable_folders,
    }
}

pub(super) fn list(entries: &[PathBuf]) -> (Vec<FolderListing>, u32) {
    let mut found = Vec::new();
    let mut unreadable = 0;
    for path in entries {
        if !path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(SUFFIX))
        {
            continue;
        }
        match stored::<Record>(path) {
            Ok(Some(record)) if record.kind == KIND && record.schema == SCHEMA => {
                let live = directory(&record.folder.path)
                    .is_ok_and(|now| record.folder.same_persisted_object(&now));
                found.push(FolderListing {
                    folder: record.folder.path,
                    granted_by: record.granted_by.unwrap_or(GrantSource::Desktop),
                    live,
                });
            }
            Ok(_) => {}
            Err(_) => unreadable += 1,
        }
    }
    found.sort_by(|a, b| a.folder.cmp(&b.folder));
    (found, unreadable)
}

pub(super) fn is_record(name: &str) -> bool {
    name.ends_with(SUFFIX)
}

/// Removes the trusted folder at `path`. Repositories inside it fall back to
/// whatever else admits them (the inert test, or nothing); an "always ask"
/// recorded for one of them was never touched by the folder and still holds.
pub fn revoke(path: &str) -> Result<(), CommandError> {
    revoke_in(&super::persistent_root()?, path)
}

pub(crate) fn revoke_in(root: &Path, path: &str) -> Result<(), CommandError> {
    if path.is_empty() || path.contains('\0') {
        return Err("Invalid folder path".into());
    }
    // The folder may be gone, which is the reason someone is removing it: match
    // on the recorded path as well as on the one that resolves now.
    let resolved = Path::new(path).canonicalize().ok();
    let raw = PathBuf::from(path);
    with_store_lock(root, || {
        let mut removed = false;
        for record_file in records(root) {
            let Ok(Some(record)) = stored::<Record>(&record_file) else {
                continue;
            };
            if record.folder.path == raw || Some(&record.folder.path) == resolved.as_ref() {
                fs::remove_file(&record_file)
                    .map_err(|e| format!("Cannot revoke trusted folder: {e}"))?;
                removed = true;
            }
        }
        if removed {
            Ok(())
        } else {
            Err(format!("{path} is not a trusted folder").into())
        }
    })
}
