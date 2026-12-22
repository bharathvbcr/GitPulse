// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether the login Keychain may be asked at all.
//!
//! `security` finds the login Keychain under `$HOME`. When `HOME` points
//! anywhere but the account's own home (a hermetic test home, a probe's
//! scratch home), there is no login Keychain there, and macOS does not fail
//! the call: it puts a modal "Keychain Not Found" dialog on the person's
//! screen, once per call, for as long as the caller keeps asking. Every
//! driver of the default Keychain (`claude_key`, `account::keychain`) asks
//! [`refusal`] first and refuses instead of spawning `security`.

use std::path::{Path, PathBuf};

/// Why the default (login) Keychain must not be asked in this process, or
/// `None` when it may.
pub(crate) fn refusal() -> Option<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    default_keychain_refusal(home.as_deref(), account_home().as_deref())
}

/// The decision behind [`refusal`], with its inputs passed in. The default
/// Keychain is used only when `HOME` is the account's home, or unset
/// (`security` then resolves the account's home itself). When the account's
/// home cannot be resolved the answer is a refusal, not a guess.
pub(crate) fn default_keychain_refusal(
    home: Option<&Path>,
    account_home: Option<&Path>,
) -> Option<String> {
    let home = home.filter(|home| !home.as_os_str().is_empty())?;
    let Some(account_home) = account_home else {
        return Some("the account's home directory could not be resolved".to_string());
    };
    let same = |a: &Path, b: &Path| match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a.components().eq(b.components()),
    };
    if same(home, account_home) {
        None
    } else {
        Some(format!(
            "HOME ({}) is not the account's home ({}), so there is no login Keychain to use",
            home.display(),
            account_home.display()
        ))
    }
}

/// The current user's home directory from the password database, independent
/// of `HOME`.
pub(crate) fn account_home() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    const MAX_BUF: usize = 64 * 1024;
    let mut len = 4096;
    loop {
        let mut buf = vec![0u8; len];
        // SAFETY: `passwd` is plain C data; all-zero is a valid value to be
        // overwritten by `getpwuid_r`.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is to a live local, `buf` is `len` bytes, and
        // the strings `pwd` points at live in `buf`, read before it drops.
        let rc = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut pwd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut found,
            )
        };
        if rc == libc::ERANGE && len < MAX_BUF {
            len *= 2;
            continue;
        }
        if rc != 0 || found.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        // SAFETY: `pw_dir` is a NUL-terminated string inside `buf`.
        let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
        let dir = PathBuf::from(OsStr::from_bytes(dir.to_bytes()));
        return (!dir.as_os_str().is_empty()).then_some(dir);
    }
}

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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Lib tests run under the hermetic `HOME` (`test_support::env`), which
    /// has no login Keychain: the very case that must be refused.
    #[test]
    fn the_hermetic_test_home_is_refused() {
        let account = account_home().expect("the password database names this user's home");
        let why = refusal().expect("the hermetic HOME must not reach the login Keychain");
        // The messages name what is missing without echoing `why`, which
        // carries the account's home path, into the test log.
        assert!(
            why.contains("not the account's home"),
            "the refusal does not say the HOME is not the account's home"
        );
        assert!(
            why.contains(&account.display().to_string()),
            "the refusal does not name the account's home"
        );
    }

    #[test]
    fn the_default_keychain_is_allowed_only_for_the_accounts_own_home() {
        let dir = tempfile::TempDir::new().unwrap();
        let account = dir.path().join("me");
        let other = dir.path().join("probe-home");
        std::fs::create_dir_all(&account).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        // The account's own home, also spelled through a symlink and with a
        // trailing separator.
        assert_eq!(
            default_keychain_refusal(Some(&account), Some(&account)),
            None
        );
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&account, &link).unwrap();
        assert_eq!(default_keychain_refusal(Some(&link), Some(&account)), None);
        let trailing = PathBuf::from(format!("{}/", account.display()));
        assert_eq!(
            default_keychain_refusal(Some(&trailing), Some(&account)),
            None
        );
        // HOME unset or empty: `security` resolves the account's home itself.
        assert_eq!(default_keychain_refusal(None, Some(&account)), None);
        assert_eq!(
            default_keychain_refusal(Some(Path::new("")), Some(&account)),
            None
        );
        // A different directory, one that does not exist, or an unknown
        // account home is refused.
        assert!(default_keychain_refusal(Some(&other), Some(&account)).is_some());
        assert!(default_keychain_refusal(Some(&dir.path().join("gone")), Some(&account)).is_some());
        assert!(default_keychain_refusal(Some(&account), None).is_some());
    }
}
