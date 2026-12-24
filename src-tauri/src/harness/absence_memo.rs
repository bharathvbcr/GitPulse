//! Which Keychain items `security` recently said are not there.
//!
//! Built on every platform, unlike `login_keychain`: `claude_key` holds
//! a memo wherever it is compiled.

use std::path::{Path, PathBuf};

/// Exit status of `security find-generic-password` / `delete-generic-password`
/// when no item matches.
pub(crate) const SECURITY_NOT_FOUND: i32 = 44;

/// How long a "no such item" answer from `security` is trusted.
///
/// Every presence check for a saved key falls through to `security` for each
/// item name it was once kept under, and with no key saved anywhere every one
/// of them answers "not found". Asked from status probes and pollers, that was
/// a `security` spawn several times a second (26k in one session), each drawing
/// on the shared spawn budget that git needs. Only `security` itself writes
/// those items now, so an item appearing behind the app's back is a person
/// running an old build or the tool by hand; it is seen within this long.
pub(crate) const ABSENCE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// Entries one memo keeps. The key space is a handful of item names times the
/// accounts asked about; past this the oldest answers are dropped first.
const ABSENCE_CAP: usize = 64;

/// Remembers which `(program, service, account)` items `security` answered
/// "not found" for, so a repeat question inside [`ABSENCE_TTL`] is answered
/// without a spawn.
///
/// Only absence is remembered, and only a complete run's exit status 44: a
/// timeout, a refused or deferred spawn, or any other failure is never turned
/// into "no item". A found item is never remembered, so no secret and no
/// "present" answer is ever served from here. The program is part of the key
/// so that two `security` stand-ins (tests) never share answers.
pub(crate) struct AbsenceMemo {
    ttl: std::time::Duration,
    seen:
        std::sync::Mutex<std::collections::HashMap<(PathBuf, String, String), std::time::Instant>>,
}

impl AbsenceMemo {
    pub(crate) fn new(ttl: std::time::Duration) -> Self {
        Self {
            ttl,
            seen: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// The process-wide memo every driver of the login Keychain shares.
    pub(crate) fn shared() -> std::sync::Arc<AbsenceMemo> {
        static SHARED: std::sync::OnceLock<std::sync::Arc<AbsenceMemo>> =
            std::sync::OnceLock::new();
        SHARED
            .get_or_init(|| std::sync::Arc::new(AbsenceMemo::new(ABSENCE_TTL)))
            .clone()
    }

    fn key(program: &Path, service: &str, account: &str) -> (PathBuf, String, String) {
        (
            program.to_path_buf(),
            service.to_owned(),
            account.to_owned(),
        )
    }

    /// Whether `security` said "not found" for this item less than the TTL
    /// before `now`.
    pub(crate) fn is_absent(
        &self,
        program: &Path,
        service: &str,
        account: &str,
        now: std::time::Instant,
    ) -> bool {
        let seen = crate::supervisor::lock_or_recover(&self.seen);
        seen.get(&Self::key(program, service, account))
            .is_some_and(|at| now.saturating_duration_since(*at) < self.ttl)
    }

    /// Records that `security` answered "not found" for this item at `now`.
    pub(crate) fn record_absent(
        &self,
        program: &Path,
        service: &str,
        account: &str,
        now: std::time::Instant,
    ) {
        let mut seen = crate::supervisor::lock_or_recover(&self.seen);
        if seen.len() >= ABSENCE_CAP {
            let ttl = self.ttl;
            seen.retain(|_, at| now.saturating_duration_since(*at) < ttl);
            while seen.len() >= ABSENCE_CAP {
                let Some(oldest) = seen
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                seen.remove(&oldest);
            }
        }
        seen.insert(Self::key(program, service, account), now);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        crate::supervisor::lock_or_recover(&self.seen).len()
    }
}

#[cfg(test)]
mod absence_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn absence_is_trusted_for_the_ttl_and_only_for_that_item() {
        let memo = AbsenceMemo::new(Duration::from_secs(10));
        let program = Path::new("/usr/bin/security");
        let t0 = Instant::now();
        assert!(!memo.is_absent(program, "svc", "acct", t0));
        memo.record_absent(program, "svc", "acct", t0);
        assert!(memo.is_absent(program, "svc", "acct", t0 + Duration::from_secs(9)));
        assert!(
            !memo.is_absent(program, "svc", "acct", t0 + Duration::from_secs(10)),
            "an answer as old as the TTL must be asked again"
        );
        assert!(!memo.is_absent(program, "svc", "other", t0));
        assert!(!memo.is_absent(program, "other", "acct", t0));
        assert!(
            !memo.is_absent(Path::new("/tmp/fake/security"), "svc", "acct", t0),
            "another program's answers are not this one's"
        );
    }

    #[test]
    fn the_memo_stays_bounded() {
        let memo = AbsenceMemo::new(Duration::from_secs(10));
        let program = Path::new("/usr/bin/security");
        let t0 = Instant::now();
        for i in 0..(ABSENCE_CAP * 3) {
            memo.record_absent(
                program,
                &format!("svc-{i}"),
                "acct",
                t0 + Duration::from_millis(i as u64),
            );
            assert!(memo.len() <= ABSENCE_CAP, "{} entries", memo.len());
        }
        let newest = format!("svc-{}", ABSENCE_CAP * 3 - 1);
        assert!(memo.is_absent(program, &newest, "acct", t0 + Duration::from_secs(1)));
    }
}
