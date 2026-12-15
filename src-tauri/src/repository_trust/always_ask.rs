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

/// Why "always ask" was recorded for a repository.
///
/// Existing `.always-ask` records on disk without a `reason` field default to
/// [`AlwaysAskReason::Revoked`] for backward compatibility.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AlwaysAskReason {
    #[default]
    Revoked,
    Cloned,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Record {
    kind: String,
    schema: u32,
    /// The repository's common Git directory.
    repository: DirectoryIdentity,
    /// When the record was written, in Unix seconds. Optional: a record without
    /// it parses and asks exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    granted_at: Option<u64>,
    /// Why this repository requires explicit trust. Absent on older records,
    /// which default to [`AlwaysAskReason::Revoked`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<AlwaysAskReason>,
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

/// Why this repository requires explicit approval, if an "always ask" record
/// applies.
///
/// A record that cannot be read answers `Some(AlwaysAskReason::Revoked)`. Not
/// knowing whether someone said "ask me" is not a reason to stop asking.
pub(super) fn recorded_reason(
    root: &Path,
    current: &Identity,
) -> Result<Option<AlwaysAskReason>, CommandError> {
    match stored::<Record>(&record_path(root, &current.common_dir.path)) {
        Ok(None) => Ok(None),
        Ok(Some(record)) => {
            if record.kind != KIND || record.schema != SCHEMA {
                Ok(Some(AlwaysAskReason::Revoked))
            } else if record.repository.same_persisted_object(&current.common_dir) {
                Ok(Some(record.reason.unwrap_or(AlwaysAskReason::Revoked)))
            } else {
                Ok(None)
            }
        }
        Err(error) => {
            log::warn!(
                target: "trust",
                "unreadable always-ask record for {}: {}; asking",
                current.common_dir.path.display(),
                error.message()
            );
            Ok(Some(AlwaysAskReason::Revoked))
        }
    }
}

/// Whether this repository has an active "always ask" record.
#[cfg(test)]
pub(super) fn recorded(root: &Path, current: &Identity) -> Result<bool, CommandError> {
    Ok(recorded_reason(root, current)?.is_some())
}

/// Records "always ask" for `repository` with `reason`. Holds the store lock already.
pub(super) fn write_locked(
    root: &Path,
    repository: &DirectoryIdentity,
    reason: AlwaysAskReason,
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
            "Cannot record always-ask trust state: {MAX_RECORDS} repositories are already set to always ask"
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
            reason: Some(reason),
        },
    )
}

/// Ends the "always ask" for `repository`, once a person has approved it. Holds
/// the store lock already.
pub(super) fn clear_locked(root: &Path, repository: &Path) -> Result<(), CommandError> {
    match fs::remove_file(record_path(root, repository)) {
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
    }
}

/// One "always ask" in the store, as the listing shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlwaysAskListing {
    /// The repository (common Git directory) the person revoked or cloned.
    pub repository: PathBuf,
    /// When it was recorded, in Unix seconds, when the record says.
    pub granted_at: Option<u64>,
    /// Why it asks (defaults to `Revoked` when absent on older records).
    pub reason: AlwaysAskReason,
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
                    reason: record.reason.unwrap_or(AlwaysAskReason::Revoked),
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
