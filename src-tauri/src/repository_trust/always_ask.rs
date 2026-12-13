//! "Always ask": a person's revoke, remembered.
//!
//! Revoking a repository removes its approvals, and that alone would leave it
//! open to the two rules that admit without one: the inert test and a trusted
//! folder. A person who revokes a repository is saying "ask me", and both rules
//! would answer for them the next time anything touched it. This record is what
//! stops that. It is checked after a person's explicit approval and before
//! either rule, so it overrides both, and the only thing that ends it is a later
//! explicit approval of that same repository ([`super::grant`]).
//!
//! It is bound to the repository's common Git directory by identity (path,
//! inode, birth time). A directory recreated at the same path is a different
//! repository and is not asked about on its predecessor's say-so.
//!
//! # Store shape
//!
//! A new kind of record in the same directory, written through the same
//! [`super::save_record`] as every other. Its name ends `.always-ask` and its
//! fields are `kind`, `schema` and `repository`: an older build lists, migrates
//! and revokes only `*.json` and `*.repository.json` names whose bodies carry
//! `version` and `repository`/`approved` or `checkout`, so it reads this as
//! nothing, and (having no such rule) admits nothing on it either.

use super::{
    fnv1a64, publish_locked, stored, CommandError, DirectoryIdentity, Identity,
    MAX_MIGRATION_ENTRIES,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const SUFFIX: &str = ".always-ask";
const KIND: &str = "always_ask";
const SCHEMA: u32 = 1;
/// How many "always ask" records the store holds. Recording one past it fails
/// the revoke, loudly, rather than leaving a repository open.
const MAX_RECORDS: usize = 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Record {
    kind: String,
    schema: u32,
    /// The repository's common Git directory.
    repository: DirectoryIdentity,
    /// When the person revoked it, in Unix seconds. Optional: a record without
    /// it parses and asks exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    granted_at: Option<u64>,
}

fn record_path(root: &Path, repository: &Path) -> PathBuf {
    root.join(format!(
        "{:016x}{SUFFIX}",
        fnv1a64(repository.as_os_str().as_encoded_bytes())
    ))
}

// Read by admission_tests, which is Unix-only.
#[cfg(all(test, unix))]
pub(crate) fn record_path_for_test(root: &Path, repository: &Path) -> PathBuf {
    record_path(root, repository)
}

/// Whether the person revoked this repository and has not approved it since.
///
/// A record that cannot be read answers yes. Not knowing whether someone said
/// "ask me" is not a reason to stop asking.
// Outside tests nothing calls this, and its test callers are Unix-only.
#[cfg_attr(any(not(test), not(unix)), allow(dead_code))]
pub(super) fn recorded(root: &Path, current: &Identity) -> Result<bool, CommandError> {
    recorded_cached(root, super::dir_stamp_if_aged(root), current)
}

pub(super) fn recorded_cached(
    root: &Path,
    root_stamp: Option<super::StoreDirStamp>,
    current: &Identity,
) -> Result<bool, CommandError> {
    match super::stored_always_ask_cached(root_stamp, &record_path(root, &current.common_dir.path))
    {
        Ok(None) => Ok(false),
        Ok(Some(record)) => Ok(record.kind != KIND
            || record.schema != SCHEMA
            || record.repository.same_persisted_object(&current.common_dir)),
        Err(error) => {
            log::warn!(
                target: "trust",
                "unreadable always-ask record for {}: {}; asking",
                current.common_dir.path.display(),
                error.message()
            );
            Ok(true)
        }
    }
}

/// Records "always ask" for `repository`. Holds the store lock already.
pub(super) fn write_locked(
    root: &Path,
    repository: &DirectoryIdentity,
) -> Result<(), CommandError> {
    let path = record_path(root, &repository.path);
    let held = match fs::read_dir(root) {
        Ok(entries) => entries
            .take(MAX_MIGRATION_ENTRIES)
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(SUFFIX))
            .count(),
        Err(_) => 0,
    };
    // Replacing this repository's own record does not grow the set.
    if held >= MAX_RECORDS && !path.exists() {
        return Err(format!(
            "Cannot revoke repository trust: {MAX_RECORDS} repositories are already set to always ask"
        )
        .into());
    }
    publish_locked(
        root,
        &path,
        &Record {
            kind: KIND.into(),
            schema: SCHEMA,
            repository: repository.clone(),
            granted_at: Some(super::now_secs()),
        },
    )
}

/// Ends the "always ask" for `repository`, once a person has approved it. Holds
/// the store lock already.
pub(super) fn clear_locked(root: &Path, repository: &Path) -> Result<(), CommandError> {
    let result = match fs::remove_file(record_path(root, repository)) {
        Ok(()) => {
            log::info!(
                target: "trust",
                "always-ask ended by a new approval: repository={}",
                repository.display()
            );
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Cannot clear the always-ask record: {error}").into()),
    };
    super::invalidate_store_cache();
    super::invalidate_admission_cache_for_repo(repository);
    result
}

/// One "always ask" in the store, as the listing shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlwaysAskListing {
    /// The repository (common Git directory) the person revoked.
    pub repository: PathBuf,
    /// When it was recorded, in Unix seconds, when the record says.
    pub granted_at: Option<u64>,
    /// Whether the directory on disk is still the one the record names. One
    /// that is not constrains nothing.
    pub live: bool,
}

/// Every "always ask" in the store, and how many entries could not be read.
pub(super) fn list(root: &Path, entries: &[PathBuf]) -> (Vec<AlwaysAskListing>, u32) {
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
                let live = super::directory(&record.repository.path)
                    .is_ok_and(|now| record.repository.same_persisted_object(&now));
                found.push(AlwaysAskListing {
                    repository: record.repository.path,
                    granted_at: record.granted_at,
                    live,
                });
            }
            Ok(_) => {}
            Err(_) => unreadable += 1,
        }
    }
    let _ = root;
    found.sort_by(|a, b| a.repository.cmp(&b.repository));
    (found, unreadable)
}

/// Whether a store entry is one of these, so the scans that look at every entry
/// (migration, revocation) leave it alone without calling it foreign.
pub(super) fn is_record(name: &str) -> bool {
    name.ends_with(SUFFIX)
}
