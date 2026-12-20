// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The T-57 private-group rule, against the host's real group database.
//!
//! `fs_entry`'s own tests inject the group verdict, so none of them reaches the
//! system lookup (`getpwuid_r`, `getgrgid_r`, the `/etc/passwd` scan, the
//! verdict cache). The one test that does call it asserts `false`, which a
//! lookup that always answers "shared" satisfies, and it returns silently under
//! root. A lookup bug of that kind refuses every terminal and agent session on
//! a `umask 002` Linux host again, which is the defect the rule exists to end.
//!
//! The live test builds a 775 directory in this user's own primary group, works
//! out independently (a minimal `/etc/passwd` and `/etc/group` read, not the
//! code under test) whether that group can hold anyone else, and requires the
//! real walk to agree. It exists on Linux only, because the group-of-one rule
//! is applied there only: on any other host it is not compiled, so it cannot
//! be counted as passed without having run. The oracle's own tests are
//! unix-wide. On Linux, when the host cannot decide (root, a shared scratch
//! directory, an unreadable group database) the test says so on stderr and
//! returns; set `WAYLODE_REQUIRE_PRIVATE_GROUP_TEST=1` to turn that into a
//! failure, so a run that was supposed to exercise the rule cannot pass without
//! doing so. `scripts/linux-podman.mjs` sets it whenever the container's user is
//! not root (the image's default user is root, which cannot exercise the rule).

#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::path::Path;

/// Set to make "this host cannot exercise the rule" a failure, not a skip.
#[cfg(target_os = "linux")]
const REQUIRE_ENV: &str = "WAYLODE_REQUIRE_PRIVATE_GROUP_TEST";

/// What the host's own files say about one group.
#[derive(Debug, PartialEq, Eq)]
enum Oracle {
    /// Only this user can be in the group.
    Private,
    /// Someone else is, or could be.
    Shared,
    /// The files do not say.
    Undecidable(String),
}

/// Whether `uid`'s primary group holds only that user, from the text of
/// `/etc/passwd` and `/etc/group`. Returns the gid with the verdict.
fn oracle(passwd: &str, group: &str, uid: u32) -> (Option<u32>, Oracle) {
    let fields = |line: &str| -> Vec<String> { line.split(':').map(str::to_owned).collect() };
    let passwd: Vec<Vec<String>> = passwd
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(fields)
        .filter(|f| f.len() >= 4)
        .collect();
    let Some(me) = passwd.iter().find(|f| f[2].parse() == Ok(uid)) else {
        return (
            None,
            Oracle::Undecidable(format!("uid {uid} is not in /etc/passwd")),
        );
    };
    let Ok(gid) = me[3].parse::<u32>() else {
        return (
            None,
            Oracle::Undecidable(format!("{} has no numeric gid", me[0])),
        );
    };
    let name = &me[0];
    // Anyone else whose primary group this is shares it without being listed.
    if passwd
        .iter()
        .any(|f| f[3].parse() == Ok(gid) && f[0] != *name)
    {
        return (Some(gid), Oracle::Shared);
    }
    let Some(entry) = group
        .lines()
        .map(fields)
        .find(|f| f.len() >= 4 && f[2].parse() == Ok(gid))
    else {
        return (
            Some(gid),
            Oracle::Undecidable(format!("gid {gid} has no /etc/group line")),
        );
    };
    let others = entry[3]
        .split(',')
        .map(str::trim)
        .filter(|member| !member.is_empty() && *member != name);
    if others.count() > 0 {
        (Some(gid), Oracle::Shared)
    } else {
        (Some(gid), Oracle::Private)
    }
}

/// Say why a test did not exercise the rule, loudly, or fail if it had to.
#[cfg(target_os = "linux")]
fn skip(reason: &str) {
    eprintln!("SKIPPED (private-group live lookup not exercised): {reason}");
    assert!(
        std::env::var_os(REQUIRE_ENV).is_none_or(|value| value.is_empty() || value == "0"),
        "{REQUIRE_ENV} is set, but this run could not exercise the rule: {reason}"
    );
}

#[test]
fn the_oracle_reads_a_group_of_one() {
    let passwd = "root:x:0:0::/root:/bin/sh\nalice:x:1000:1000::/home/alice:/bin/sh\n";
    let group = "root:x:0:\nalice:x:1000:\nwheel:x:10:alice,bob\n";
    assert_eq!(oracle(passwd, group, 1000), (Some(1000), Oracle::Private));
    // Listing yourself in your own group does not make it shared.
    let group = "alice:x:1000:alice\n";
    assert_eq!(oracle(passwd, group, 1000), (Some(1000), Oracle::Private));
}

#[test]
fn the_oracle_calls_a_group_shared_when_anyone_else_can_be_in_it() {
    let passwd = "alice:x:1000:100::/home/alice:/bin/sh\nbob:x:1001:100::/home/bob:/bin/sh\n";
    // Bob's primary group is the same one, listed or not.
    assert_eq!(
        oracle(passwd, "users:x:100:\n", 1000),
        (Some(100), Oracle::Shared)
    );
    // A listed member other than this user.
    let passwd = "alice:x:1000:1000::/home/alice:/bin/sh\n";
    assert_eq!(
        oracle(passwd, "alice:x:1000:bob\n", 1000),
        (Some(1000), Oracle::Shared)
    );
}

#[test]
fn the_oracle_admits_it_cannot_decide_instead_of_guessing() {
    let passwd = "alice:x:1000:1000::/home/alice:/bin/sh\n";
    assert!(matches!(
        oracle(passwd, "", 1000),
        (Some(1000), Oracle::Undecidable(_))
    ));
    assert!(matches!(
        oracle(passwd, "alice:x:1000:\n", 4242),
        (None, Oracle::Undecidable(_))
    ));
    assert!(matches!(
        oracle("alice:x:1000:nogid::/h:/s\n", "", 1000),
        (None, Oracle::Undecidable(_))
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn a_775_directory_in_this_users_own_group_is_admitted_exactly_when_the_host_says_it_is_private() {
    // SAFETY: `geteuid` reads this process's own credentials and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if uid == 0 {
        return skip("running as root: gid 0 is root's own group and the mode checks never apply");
    }
    let (Ok(passwd), Ok(group)) = (
        std::fs::read_to_string("/etc/passwd"),
        std::fs::read_to_string("/etc/group"),
    ) else {
        return skip("/etc/passwd or /etc/group is unreadable");
    };
    let (gid, verdict) = match oracle(&passwd, &group, uid) {
        (Some(gid), Oracle::Private) => (gid, Oracle::Private),
        (Some(gid), Oracle::Shared) => (gid, Oracle::Shared),
        (_, Oracle::Undecidable(why)) => return skip(&why),
        (None, other) => return skip(&format!("no primary gid: {other:?}")),
    };

    let base = tempfile::tempdir().expect("a scratch directory");
    let base_path = std::fs::canonicalize(base.path()).expect("canonical scratch path");
    // The walk is only about the 775 holder if everything above it is private:
    // an unrelated shared ancestor would fail this for a reason that is not the
    // rule under test.
    let above = crate::fs_entry::pin_dir_nofollow(&base_path).expect("pin the scratch directory");
    if !above.exclusive {
        return skip(&format!(
            "the scratch location is itself shared (at {:?}), so it cannot isolate the 775 holder",
            above.shared_holder
        ));
    }

    let holder = base_path.join("holder");
    let entry = holder.join("entry");
    std::fs::create_dir_all(&entry).expect("create holder/entry");
    std::os::unix::fs::chown(&holder, None, Some(gid))
        .expect("hand the holder to the primary group");
    std::fs::set_permissions(&holder, std::fs::Permissions::from_mode(0o775)).expect("mode 775");

    let pinned = crate::fs_entry::pin_dir_nofollow(&entry).expect("pin the entry");
    match verdict {
        Oracle::Private => {
            assert!(
                pinned.exclusive,
                "the host says group {gid} holds only this user, yet a 775 directory in it was \
                 refused as shared (at {:?}): the live lookup answered \"shared\" for a private group",
                pinned.shared_holder
            );
            assert_eq!(pinned.shared_holder, None);
        }
        Oracle::Shared => {
            assert!(
                !pinned.exclusive,
                "group {gid} can hold someone else, yet a 775 directory in it was admitted as private"
            );
            assert_eq!(pinned.shared_holder.as_deref(), Some(Path::new(&holder)));
            skip(&format!(
                "group {gid} is shared on this host, so only the refusal side ran; the \"private\" side needs a user-private group"
            ));
        }
        Oracle::Undecidable(_) => unreachable!("returned above"),
    }
}
