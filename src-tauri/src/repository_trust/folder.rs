// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
//! * The checkout has to be a member of the repository
//!   ([`super::member_of_repository`]), as every other grant requires.
//!   [`covering`] reads that itself, and again when a folder admits, so a
//!   checkout that stops being a member between two reads is refused rather
//!   than admitted on an earlier answer. The read is passed in
//!   ([`super::member_of_repository`] in production) so a test can move the
//!   filesystem at a chosen read.
//!
//! # Where a folder cannot be
//!
//! [`refusal`] says no to the filesystem root, the home folder and every
//! ancestor of it, temporary and world-shared folders (`/tmp`, `/var/tmp`,
//! `/dev/shm`, `/run/user`, `/Users/Shared`), the Trash and downloads folders,
//! and the folders that hold drives (`/Volumes`, `/mnt`, `/media`, `/run/media`)
//! themselves: places where a repository arrives from somewhere else, on
//! someone else's say-so. The set of places is a pure function of the home
//! folder and the roots it is given, so a test states them rather than
//! bypassing the rule; [`Places::here`] fails when the home folder is unknown
//! rather than leaving that rule out.
//!
//! [`ownership_refusal`] adds what the filesystem says: a folder another
//! account owns, or that another account can write (sticky or not), cannot be
//! trusted, and [`covering`] asks the same of the folder and of the repository's
//! own directories every time, so a folder opened up later admits nothing. Group
//! write counts as private only for a group this user alone can be in
//! (`fs_entry::writable_by_this_user_only`). Unix only: the Windows build has no
//! ownership or mode to read.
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
    directory, fnv1a64, publish_locked, stored, with_store_lock, CommandError, DirectoryIdentity,
    GrantSource, Identity, MAX_MIGRATION_ENTRIES,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub(super) const SUFFIX: &str = ".trusted-folder";
pub(super) const KIND: &str = "trusted_folder";
pub(super) const SCHEMA: u32 = 1;
/// How many trusted folders the store holds. A person has a handful.
pub(crate) const MAX_FOLDERS: usize = 32;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Record {
    pub(super) kind: String,
    pub(super) schema: u32,
    pub(super) folder: DirectoryIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) granted_by: Option<GrantSource>,
    /// When the folder was trusted, in Unix seconds. Optional: a record without
    /// it parses and admits exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) granted_at: Option<u64>,
    /// Optional signed portable folder token so a VM rebuild at the same mount
    /// path still honors the folder approval once ownership is verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) portable: Option<super::PortableFolderToken>,
}

pub(super) fn record_path(root: &Path, folder: &Path) -> PathBuf {
    root.join(format!(
        "{:016x}{SUFFIX}",
        fnv1a64(folder.as_os_str().as_encoded_bytes())
    ))
}

/// The places a folder cannot be trusted from, as data.
#[derive(Clone, Debug, Default)]
pub struct Places {
    pub home: Option<PathBuf>,
    /// Canonical temporary and world-shared roots: `/tmp`, `/private/tmp`,
    /// `/var/folders` and `std::env::temp_dir()` (which is `$TMPDIR` where that
    /// is set), plus per platform `/var/tmp`, `/dev/shm` and `/run/user`
    /// (Linux) or `/Users/Shared` (macOS). A folder inside one, or above one,
    /// is refused.
    pub temporary: Vec<PathBuf>,
    /// Places where what lands came from elsewhere (the Trash, the downloads
    /// folder), each with the words that name it. A folder inside one is refused.
    pub sources: Vec<(PathBuf, String)>,
    /// Folders that hold other people's or other drives' folders (`/mnt`,
    /// `/media`, `/run/media`). Only the holder itself is refused: a folder
    /// inside a mounted drive is an ordinary choice.
    pub holders: Vec<PathBuf>,
}

/// This account's home folder from the environment, only when it is a usable
/// one: set, non-empty and absolute. A home that is missing or relative leaves
/// the rule "never the home folder or what contains it" with nothing to compare
/// against, so no folder can be judged and none is accepted.
fn home_from_env() -> Result<PathBuf, String> {
    home_from(std::env::var_os("HOME"), std::env::var_os("USERPROFILE"))
}

/// [`home_from_env`] over stated values, so each way of not having a home is a
/// test rather than an environment edit.
pub(crate) fn home_from(
    home: Option<std::ffi::OsString>,
    profile: Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    let raw = home
        .filter(|value| !value.is_empty())
        .or_else(|| profile.filter(|value| !value.is_empty()))
        .map(PathBuf::from);
    match raw {
        Some(home) if home.is_absolute() => Ok(home.canonicalize().unwrap_or(home)),
        Some(_) => Err("the home folder (HOME) is not an absolute path, so a trusted folder cannot be judged against it".into()),
        None => Err("the home folder is not known (HOME is not set), so a trusted folder cannot be judged against it".into()),
    }
}

/// The folder `XDG_DOWNLOAD_DIR` names in `user-dirs.dirs`, when it says one.
#[cfg(not(target_os = "macos"))]
fn xdg_download_dir(home: &Path) -> Option<PathBuf> {
    use std::io::Read;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let mut text = String::new();
    fs::File::open(config.join("user-dirs.dirs"))
        .ok()?
        .take(64 * 1024)
        .read_to_string(&mut text)
        .ok()?;
    for line in text.lines() {
        let Some(value) = line.trim().strip_prefix("XDG_DOWNLOAD_DIR=") else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        let path = match value.strip_prefix("$HOME/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(value),
        };
        return path.is_absolute().then_some(path);
    }
    None
}

impl Places {
    /// The places of this machine, canonicalised where they exist. An error
    /// when the home folder cannot be known, so the caller refuses before any
    /// prompt rather than quietly dropping the rule that depends on it.
    pub fn here() -> Result<Self, String> {
        let canon = |path: PathBuf| path.canonicalize().unwrap_or(path);
        let home = home_from_env()?;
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
        #[cfg_attr(target_os = "macos", allow(unused_mut))]
        let mut sources = Vec::new();
        #[cfg_attr(target_os = "macos", allow(unused_mut))]
        let mut holders = Vec::new();
        #[cfg(target_os = "macos")]
        {
            // `drwxrwxrwt root wheel`: every account can put a repository here.
            temporary.push(canon(PathBuf::from("/Users/Shared")));
        }
        #[cfg(not(target_os = "macos"))]
        {
            for shared in ["/var/tmp", "/dev/shm", "/run/shm", "/run/user"] {
                temporary.push(canon(PathBuf::from(shared)));
            }
            for holder in ["/mnt", "/media", "/run/media"] {
                holders.push(canon(PathBuf::from(holder)));
            }
            let data = std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".local/share"));
            sources.push((canon(data.join("Trash")), "the Trash".to_owned()));
            if let Some(downloads) = xdg_download_dir(&home) {
                sources.push((canon(downloads), "Downloads".to_owned()));
            }
        }
        temporary.sort();
        temporary.dedup();
        Ok(Self {
            home: Some(home),
            temporary,
            sources,
            holders,
        })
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
    for (source, what) in &places.sources {
        if folder.starts_with(source) {
            return Some(format!(
                "{what} cannot be a trusted folder: what lands there came from elsewhere"
            ));
        }
    }
    for temporary in &places.temporary {
        // Inside one, or above one (trusting `/var` trusts `/var/folders`).
        if folder.starts_with(temporary) || temporary.starts_with(folder) {
            return Some("a temporary or shared folder cannot be a trusted folder".into());
        }
    }
    if folder == Path::new("/Volumes") {
        return Some(
            "/Volumes itself cannot be a trusted folder: it holds every drive that is plugged in"
                .into(),
        );
    }
    if places.holders.iter().any(|holder| folder == holder) {
        return Some(format!(
            "{} itself cannot be a trusted folder: it holds every drive that is mounted",
            folder.display()
        ));
    }
    None
}

/// Why `folder` cannot be trusted by what the filesystem says about it: another
/// account owns it, or another account can write in it (the sticky bit does not
/// help: a sticky folder keeps others from renaming *your* entries, not from
/// adding a repository of theirs). Group write counts as private only for a
/// group this user alone can be in. Unix only: the Windows build has no
/// ownership or mode to read, so it is not judged by them.
#[cfg(unix)]
pub(crate) fn ownership_refusal(
    folder: &Path,
    euid: u32,
    group_holds_only_this_user: &dyn Fn(u32) -> bool,
) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = match fs::metadata(folder) {
        Ok(meta) => meta,
        Err(error) => return Some(format!("the folder cannot be inspected: {error}")),
    };
    if meta.uid() != euid {
        return Some("another account owns this folder".into());
    }
    if !crate::fs_entry::writable_by_this_user_only_with(&meta, group_holds_only_this_user) {
        return Some("other accounts can write in this folder".into());
    }
    None
}

#[cfg(unix)]
pub(super) fn ownership_refusal_here(folder: &Path) -> Option<String> {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    let euid = unsafe { libc::geteuid() };
    ownership_refusal(folder, euid, &crate::fs_entry::user_private_group)
}

#[cfg(not(unix))]
pub(super) fn ownership_refusal_here(_folder: &Path) -> Option<String> {
    None
}

/// The folder above `common_dir`'s repository, when a person could be offered to
/// trust it instead of the one repository: canonical, an allowed place
/// ([`refusal`]), and owned by this user and not writable by anyone else. `None`
/// for a bare repository, for a repository with no parent, and whenever this
/// machine's places cannot be known (no home folder) — never a guess.
pub fn parent_offer(common_dir: &Path) -> Option<PathBuf> {
    let places = Places::here().ok()?;
    parent_offer_with(common_dir, &places, &ownership_refusal_here)
}

/// [`parent_offer`] with the places and the filesystem verdict stated. Derived
/// from the common directory alone, because that is what [`covering`] matches
/// ancestors of: the folder offered is one that would admit this repository.
pub(crate) fn parent_offer_with(
    common_dir: &Path,
    places: &Places,
    ownership: &dyn Fn(&Path) -> Option<String>,
) -> Option<PathBuf> {
    let root = if common_dir.file_name() == Some(std::ffi::OsStr::new(".git")) {
        common_dir.parent()?
    } else {
        common_dir
    };
    let parent = root.parent()?.canonicalize().ok()?;
    (refusal(&parent, places).is_none() && ownership(&parent).is_none()).then_some(parent)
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
    inspect_with(path, &Places::here()?)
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
        refused: refusal(&identity.path, places).or_else(|| ownership_refusal_here(&identity.path)),
        identity: serde_json::to_string(&identity).map_err(|e| e.to_string())?,
        trusted,
    })
}

/// Records a trusted folder after `confirm` says yes, naming the trade.
/// The refusal a declined confirmation produces. The desktop command maps exactly
/// this to "not confirmed" instead of an error, since a person closing the dialog
/// is an answer, not a failure.
pub const NOT_CONFIRMED: &str = "Folder was not trusted: the approval was not confirmed";

pub fn grant_confirmed_as(
    path: &str,
    expected_identity: &str,
    source: GrantSource,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<(), CommandError> {
    grant_confirmed_with(path, expected_identity, source, &Places::here()?, confirm)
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
        return Err(NOT_CONFIRMED.into());
    }
    let identity = snapshot(path)?;
    if serde_json::to_string(&identity).map_err(|e| e.to_string())? != expected_identity {
        return Err(
            "Folder changed while trust was being requested. Inspect and approve it again.".into(),
        );
    }
    let portable = super::sign_portable_folder_token(root, &identity.path).ok();
    let record = Record {
        kind: KIND.into(),
        schema: SCHEMA,
        folder: identity.clone(),
        granted_by: Some(source),
        granted_at: Some(super::now_secs()),
        portable,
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
    })?;
    log::info!(
        target: "trust",
        "trusted folder granted: source={} folder={}",
        source.as_str(),
        identity.path.display()
    );
    Ok(())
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

/// What [`covering`] found for a checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cover {
    /// A trusted folder admits it.
    Folder,
    /// It is a member of its repository, and no trusted folder admits it.
    Uncovered,
    /// It is not a member of the repository it names, or stopped being one
    /// while it was judged. Nothing below this may admit it: the inert test
    /// requires membership as a folder does.
    NotMember,
}

/// Whether a trusted folder contains this repository's common Git directory.
/// Looked up by hashing each ancestor of the common directory, so the cost is
/// the depth of the path, not the size of the store.
///
/// Membership is read here through `member`, on entry and again when a folder
/// admits. Both read the filesystem, which can change between them (a rename
/// of the checkout, a `.git` directory swapped for a gitfile), so the answer is
/// the last read's: a checkout that was a member and is no longer one is
/// [`Cover::NotMember`], in a release build as in a debug one. This used to be
/// a `debug_assert!` on a read the caller had made earlier, which a rename
/// between the two tripped in debug and a release build walked past to admit on
/// the stale answer.
pub(super) fn covering(
    root: &Path,
    current: &Identity,
    member: &dyn Fn(&Identity) -> bool,
) -> Result<Cover, CommandError> {
    if !member(current) {
        return Ok(Cover::NotMember);
    }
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
        // Bound to the directory at that path *now*: path, inode and birth time,
        // or a verified portable folder token when inodes changed after a VM rebuild.
        let Ok(now) = directory(ancestor) else {
            continue;
        };
        let host_match = record.folder.same_persisted_object(&now);
        let portable_match = !host_match
            && record.folder.path == now.path
            && record
                .portable
                .as_ref()
                .is_some_and(|tok| super::verify_portable_folder_token(root, tok, &now.path));
        if host_match && admits(&now.path, current) {
            return Ok(if member(current) {
                Cover::Folder
            } else {
                Cover::NotMember
            });
        }
        if portable_match {
            if !admits(&now.path, current) {
                return Err(format!(
                    "{}: refusing portable folder trust for {} because directory ownership or \
                     permissions are shared with other accounts.",
                    super::SHARED_DIRECTORY,
                    now.path.display()
                )
                .into());
            }
            return Ok(if member(current) {
                Cover::Folder
            } else {
                Cover::NotMember
            });
        }
    }
    Ok(Cover::Uncovered)
}

/// Whether a folder trusted at some point still admits this repository now: the
/// folder, and the repository's own directories, belong to this user and no one
/// else can write them. A folder approved when it was private that has since
/// been opened up, or a repository another account placed inside it, is not
/// covered by the approval. Unix only; the Windows build cannot read ownership,
/// so a folder there admits on the record alone.
#[cfg(unix)]
fn admits(folder: &Path, current: &Identity) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if ownership_refusal(folder, euid, &crate::fs_entry::user_private_group).is_some() {
        return false;
    }
    [
        &current.common_dir.path,
        &current.git_dir.path,
        &current.checkout.path,
    ]
    .into_iter()
    .all(|path| {
        fs::symlink_metadata(path).is_ok_and(|meta| {
            meta.uid() == euid && crate::fs_entry::writable_by_this_user_only(&meta)
        })
    })
}

#[cfg(not(unix))]
fn admits(_folder: &Path, _current: &Identity) -> bool {
    true
}

/// One trusted folder in the store, as the listing shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FolderListing {
    pub folder: PathBuf,
    pub granted_by: GrantSource,
    /// When it was trusted, in Unix seconds, when the record says; `null` for a
    /// record written before the field existed.
    pub granted_at: Option<u64>,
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
                    granted_at: record.granted_at,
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
            let folder_target = resolved.as_deref().unwrap_or(raw.as_path());
            crate::engine::gix_pool::evict_under_folder(folder_target);
            crate::engine::worktree::evict_diff_stamps_under_folder(folder_target);
            log::info!(target: "trust", "trusted folder revoked: folder={path}");
            Ok(())
        } else {
            Err(format!("{path} is not a trusted folder").into())
        }
    })
}
