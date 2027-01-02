// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keyed digests of what an agent ran on.
//!
//! A plain hash of a short prompt can be guessed from a copy of the ledger, so every digest is an
//! HMAC-SHA256 under a random key that stays in the clone's Git folder (0600). Two digests can be
//! compared only when they were made with the same key, which is why each carries its key's id. The
//! key does not hide anything from a program that runs as the same user.

use crate::engine::campaign_formal::{
    create_campaign_key_exclusive, hex_sha256, hmac_sha256, load_verified_campaign_key,
    sha256_digest, CAMPAIGN_KEY_LEN,
};
use crate::engine::git_cli::resolve_git_common_dir;
use std::path::{Path, PathBuf};

/// The key's file, under `<git-common-dir>/gitpulse/`. Apart from `campaign.key`, which
/// authenticates campaign state.
pub const KEY_FILE: &str = "trace.key";
/// Version tag of a digest: HMAC-SHA256 over a domain, the kind and the content.
pub const DIGEST_PREFIX: &str = "h1:";
const DOMAIN: &[u8] = b"waylode-trace-v1\0";

/// A clone's digest key. It has no `Debug` that prints it.
#[derive(Clone)]
pub struct TraceKey {
    key: [u8; CAMPAIGN_KEY_LEN],
}

impl std::fmt::Debug for TraceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TraceKey({})", self.id())
    }
}

/// Where the key of the clone `repo` belongs to is kept.
pub fn key_path(repo: &Path) -> Result<PathBuf, String> {
    Ok(resolve_git_common_dir(repo)
        .map_err(crate::ipc_error::CommandError::into_message)?
        .join("gitpulse")
        .join(KEY_FILE))
}

impl TraceKey {
    /// The clone's key, when it has one. For reads, which never create it.
    pub fn load(repo: &Path) -> Result<Self, String> {
        load_verified_campaign_key(&key_path(repo)?).map(|key| Self { key })
    }

    /// The clone's key, made on first use. For writers only. Of two processes that race to make it,
    /// one wins and the other reads the winner's.
    pub fn load_or_create(repo: &Path) -> Result<Self, String> {
        let path = key_path(repo)?;
        if std::fs::symlink_metadata(&path).is_err() {
            if let Ok(key) = create_campaign_key_exclusive(&path) {
                return Ok(Self { key });
            }
            // The winner of a race creates the file before it has written it.
            for _ in 0..20 {
                if let Ok(key) = load_verified_campaign_key(&path) {
                    return Ok(Self { key });
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        load_verified_campaign_key(&path).map(|key| Self { key })
    }

    /// A key made from fixed bytes, for tests.
    #[cfg(test)]
    pub(crate) fn fixed(byte: u8) -> Self {
        Self {
            key: [byte; CAMPAIGN_KEY_LEN],
        }
    }

    /// Twelve hex digits that name the key without giving it away.
    #[must_use]
    pub fn id(&self) -> String {
        hex_sha256(&sha256_digest(&[b"waylode-trace-key-id\0", &self.key]))[..12].to_string()
    }

    /// The digest of `chunks` as one input of `kind`. The kind and the length of every chunk are
    /// part of it, so one text used as two kinds, or split differently, gives different digests.
    #[must_use]
    pub fn digest(&self, kind: &str, chunks: &[&[u8]]) -> String {
        let lengths: Vec<[u8; 8]> = chunks
            .iter()
            .map(|c| (c.len() as u64).to_be_bytes())
            .collect();
        let kind_length = (kind.len() as u64).to_be_bytes();
        let mut all: Vec<&[u8]> = Vec::with_capacity(3 + 2 * chunks.len());
        all.extend([DOMAIN, kind_length.as_slice(), kind.as_bytes()]);
        for (length, chunk) in lengths.iter().zip(chunks) {
            all.extend([length.as_slice(), *chunk]);
        }
        format!(
            "{DIGEST_PREFIX}{}",
            hex_sha256(&hmac_sha256(&self.key, &all))
        )
    }
}

/// Whether `text` has the form of a digest this module makes.
#[must_use]
pub fn is_digest(text: &str) -> bool {
    text.strip_prefix(DIGEST_PREFIX).is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    #[test]
    fn a_digest_depends_on_key_kind_content_and_split_and_survives_redaction() {
        let key = TraceKey::fixed(7);
        let digest = key.digest("prompt", &[b"ab", b"c"]);
        assert!(is_digest(&digest), "{digest}");
        assert_eq!(digest, key.digest("prompt", &[b"ab", b"c"]));
        assert_ne!(digest, key.digest("prompt", &[b"a", b"bc"]));
        assert_ne!(digest, key.digest("memory", &[b"ab", b"c"]));
        assert_ne!(digest, TraceKey::fixed(8).digest("prompt", &[b"ab", b"c"]));
        assert_eq!(crate::ledger::redact::text(&digest), digest);
        assert!(!format!("{key:?}").contains("[7"));
    }

    #[test]
    fn the_key_is_made_once_and_only_by_a_writer() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo)
            .status_locked()
            .unwrap();
        assert!(init.success());
        assert!(TraceKey::load(repo).is_err(), "a read makes no key");
        assert!(!key_path(repo).unwrap().exists());
        let ids: Vec<String> = std::thread::scope(|scope| {
            let made: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| TraceKey::load_or_create(repo).unwrap().id()))
                .collect();
            made.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let loaded = TraceKey::load(repo).unwrap().id();
        assert!(ids.iter().all(|id| *id == loaded), "{ids:?} {loaded}");
    }
}
