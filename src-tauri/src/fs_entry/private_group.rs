// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Is a directory's group one that only this user can be in?
//!
//! Ubuntu and most Linux distributions give every account a group of its own
//! (a "user private group") and default to `umask 002`, so every directory a
//! user makes is mode 775. Mode bits alone read that as "another principal can
//! write here", and admission refuses terminals and agent sessions anywhere
//! under the home directory. When the group's only possible member is this
//! user, group write grants nobody new, so the directory is as private as a
//! 755 one.
//!
//! The verdict fails closed: any lookup that errors, any record that cannot be
//! parsed, and any platform other than Linux answers "shared". On macOS group
//! membership is resolved by Directory Services, including nested groups and
//! GUID members that neither `getgrgid_r` nor `/etc/passwd` shows, so a "group
//! of one" verdict there could not be proved.
//!
//! What this does not see, so a group that passes can still be wider than it
//! looks: an account served only by a directory service (LDAP, sssd) whose
//! primary group is this one, since only local accounts in `/etc/passwd` are
//! enumerated; a group password in `gshadow` that lets anyone `newgrp` into
//! it; and POSIX ACLs, which the mode-bit check never modelled.

/// The facts the verdict is decided from, gathered from the system or written
/// by a test.
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
pub(super) struct GroupFacts<'a> {
    /// The group in question.
    pub gid: u32,
    /// This process's effective user.
    pub my_uid: u32,
    /// That user's login name.
    pub my_name: &'a str,
    /// That user's primary group.
    pub my_primary_gid: u32,
    /// The group's supplementary members, as `getgrgid_r` lists them.
    pub members: &'a [String],
    /// The text of `/etc/passwd`.
    pub passwd: &'a str,
    /// The text of `/etc/group`.
    pub group: &'a str,
}

/// True only when nobody but this user can hold `facts.gid`.
///
/// Five things must all hold: it is this user's primary group (the shape a
/// user private group has), nobody else is listed as a member, no other local
/// account has it as a primary group, this user is itself a local account with
/// that primary group (a directory-service account's `getpwuid_r` answer says
/// nothing about who else the service puts in the group), and the group is
/// written out in the local `/etc/group`. A `passwd` line that cannot be read,
/// or a NIS compat line (`+`/`-`) that stands for accounts not written out,
/// answers "shared".
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
pub(super) fn holds_only_this_user(facts: &GroupFacts<'_>) -> bool {
    if facts.gid != facts.my_primary_gid {
        return false;
    }
    if facts.members.iter().any(|member| member != facts.my_name) {
        return false;
    }
    let mut local_account = false;
    for line in facts.passwd.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('+') || line.starts_with('-') {
            return false;
        }
        let mut fields = line.split(':');
        let (Some(_name), Some(_password), Some(uid), Some(gid)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return false;
        };
        let (Ok(uid), Ok(gid)) = (uid.parse::<u32>(), gid.parse::<u32>()) else {
            return false;
        };
        if gid == facts.gid && uid != facts.my_uid {
            return false;
        }
        if gid == facts.gid && uid == facts.my_uid {
            local_account = true;
        }
    }
    local_account && local_group_line(facts.group, facts.gid)
}

/// Whether `/etc/group` itself names `gid` and nothing in it can add members
/// this file cannot enumerate. Like the passwd walk, a NIS compat line
/// (`+`/`-`) or a line whose gid field is missing or not a number answers
/// "shared" for the whole file; only then does a local line for `gid` count.
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
fn local_group_line(group: &str, gid: u32) -> bool {
    let mut found = false;
    for line in group.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('+') || line.starts_with('-') {
            return false;
        }
        let Some(Ok(line_gid)) = line.split(':').nth(2).map(str::parse::<u32>) else {
            return false;
        };
        if line_gid == gid {
            found = true;
        }
    }
    found
}

/// The verdict for `gid` on this host, remembered briefly.
///
/// This sits under every `git` spawn and file save that walks a mode-775
/// component, so each answer is kept for [`VERDICT_TTL`]: a group gaining a
/// second member is noticed within that long. Mode-755 paths never get here.
#[cfg(target_os = "linux")]
pub(super) fn is_private(gid: u32) -> bool {
    use std::sync::Mutex;
    use std::time::Instant;

    /// How long one answer stands before the system is asked again.
    const VERDICT_TTL: std::time::Duration = std::time::Duration::from_secs(30);
    /// A host has very few groups a user's own directories carry.
    const CACHED_GROUPS: usize = 8;

    static VERDICTS: Mutex<Vec<(u32, bool, Instant)>> = Mutex::new(Vec::new());

    // A poisoned cache is skipped, not trusted: asking the system again gives
    // the same answer the cache would have, only slower.
    if let Ok(verdicts) = VERDICTS.lock() {
        if let Some(&(_, private, at)) = verdicts.iter().find(|(cached, _, _)| *cached == gid) {
            if at.elapsed() < VERDICT_TTL {
                return private;
            }
        }
    }
    let private = system::verdict(gid);
    if let Ok(mut verdicts) = VERDICTS.lock() {
        verdicts.retain(|(cached, _, at)| *cached != gid && at.elapsed() < VERDICT_TTL);
        if verdicts.len() >= CACHED_GROUPS {
            verdicts.remove(0);
        }
        verdicts.push((gid, private, Instant::now()));
    }
    private
}

/// Every platform but Linux answers "shared"; the module docs say why.
#[cfg(not(target_os = "linux"))]
pub(super) fn is_private(_gid: u32) -> bool {
    false
}

#[cfg(target_os = "linux")]
mod system {
    use std::ffi::CStr;
    use std::io::Read;

    /// `/etc/passwd` or `/etc/group` larger than this is not read, and the group is "shared".
    const PASSWD_LIMIT: u64 = 4 * 1024 * 1024;
    /// The largest buffer `getpwuid_r`/`getgrgid_r` is offered.
    const RECORD_BUFFER_LIMIT: usize = 1024 * 1024;
    /// More listed members than this is not a group of one in any case.
    const MEMBER_LIMIT: usize = 4096;

    pub(super) fn verdict(gid: u32) -> bool {
        // SAFETY: `geteuid` reads this process's own credentials and cannot fail.
        let my_uid = unsafe { libc::geteuid() };
        let Some((my_name, my_primary_gid)) = me(my_uid) else {
            return false;
        };
        let Some(members) = members(gid) else {
            return false;
        };
        let Some(passwd) = read_limited("/etc/passwd") else {
            return false;
        };
        let Some(group) = read_limited("/etc/group") else {
            return false;
        };
        super::holds_only_this_user(&super::GroupFacts {
            gid,
            my_uid,
            my_name: &my_name,
            my_primary_gid,
            members: &members,
            passwd: &passwd,
            group: &group,
        })
    }

    /// Grows the scratch buffer on `ERANGE` up to the limit, the protocol the
    /// reentrant lookups share. `call` returns the lookup's error number and
    /// whether a record was found.
    fn with_buffer<T>(mut call: impl FnMut(&mut [libc::c_char]) -> (i32, Option<T>)) -> Option<T> {
        let mut size = 4096;
        loop {
            let mut buffer = vec![0 as libc::c_char; size];
            match call(&mut buffer) {
                (0, found) => return found,
                (libc::ERANGE, _) if size < RECORD_BUFFER_LIMIT => size *= 2,
                _ => return None,
            }
        }
    }

    fn me(uid: u32) -> Option<(String, u32)> {
        with_buffer(|buffer| {
            // SAFETY: zeroed `passwd` is a valid out-parameter; it is read only
            // when the call reports success and a found record.
            let mut record: libc::passwd = unsafe { std::mem::zeroed() };
            let mut found: *mut libc::passwd = std::ptr::null_mut();
            // SAFETY: every pointer is live for the call and `buffer.len()` is
            // the buffer's true length.
            let rc = unsafe {
                libc::getpwuid_r(
                    uid,
                    &mut record,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut found,
                )
            };
            if rc != 0 || found.is_null() || record.pw_name.is_null() {
                return (rc, None);
            }
            // SAFETY: a found record's `pw_name` is a NUL-terminated string in
            // `buffer`, which outlives this read.
            let name = unsafe { CStr::from_ptr(record.pw_name) };
            (
                0,
                name.to_str()
                    .ok()
                    .map(|name| (name.to_owned(), record.pw_gid)),
            )
        })
    }

    fn members(gid: u32) -> Option<Vec<String>> {
        with_buffer(|buffer| {
            // SAFETY: as in `me`.
            let mut record: libc::group = unsafe { std::mem::zeroed() };
            let mut found: *mut libc::group = std::ptr::null_mut();
            // SAFETY: as in `me`.
            let rc = unsafe {
                libc::getgrgid_r(
                    gid,
                    &mut record,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &mut found,
                )
            };
            if rc != 0 || found.is_null() || record.gr_mem.is_null() {
                return (rc, None);
            }
            let mut listed = Vec::new();
            for index in 0..=MEMBER_LIMIT {
                if index == MEMBER_LIMIT {
                    return (0, None);
                }
                // SAFETY: `gr_mem` is a NULL-terminated array in `buffer`; the
                // walk stops at the terminator or the limit.
                let member = unsafe { *record.gr_mem.add(index) };
                if member.is_null() {
                    break;
                }
                // SAFETY: each entry is a NUL-terminated string in `buffer`.
                let Ok(name) = unsafe { CStr::from_ptr(member) }.to_str() else {
                    return (0, None);
                };
                listed.push(name.to_owned());
            }
            (0, Some(listed))
        })
    }

    fn read_limited(path: &str) -> Option<String> {
        let file = std::fs::File::open(path).ok()?;
        let mut text = String::new();
        let read = file.take(PASSWD_LIMIT + 1).read_to_string(&mut text).ok()?;
        (read as u64 <= PASSWD_LIMIT).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::{holds_only_this_user, GroupFacts};

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
                          daemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n\
                          ana:x:1000:1000:Ana:/home/ana:/bin/bash\n\
                          ben:x:1001:1001:Ben:/home/ben:/bin/bash\n";

    const GROUP: &str = "root:x:0:\nana:x:1000:\nben:x:1001:\n";

    fn facts<'a>(members: &'a [String], passwd: &'a str) -> GroupFacts<'a> {
        GroupFacts {
            group: GROUP,
            gid: 1000,
            my_uid: 1000,
            my_name: "ana",
            my_primary_gid: 1000,
            members,
            passwd,
        }
    }

    #[test]
    fn a_user_private_group_holds_only_its_user() {
        assert!(holds_only_this_user(&facts(&[], PASSWD)));
        assert!(holds_only_this_user(&facts(&["ana".to_owned()], PASSWD)));
    }

    #[test]
    fn a_second_listed_member_makes_the_group_shared() {
        let members = ["ana".to_owned(), "ben".to_owned()];
        assert!(!holds_only_this_user(&facts(&members, PASSWD)));
    }

    #[test]
    fn another_account_with_the_same_primary_group_makes_it_shared() {
        let passwd = format!("{PASSWD}carl:x:1002:1000:Carl:/home/carl:/bin/sh\n");
        assert!(!holds_only_this_user(&facts(&[], &passwd)));
    }

    #[test]
    fn a_second_name_for_this_same_uid_is_still_this_user() {
        let passwd = format!("{PASSWD}ana2:x:1000:1000:alias:/home/ana:/bin/sh\n");
        assert!(holds_only_this_user(&facts(&[], &passwd)));
    }

    #[test]
    fn a_group_that_is_not_this_users_primary_group_is_shared() {
        let mut shared = facts(&[], PASSWD);
        shared.gid = 1001;
        assert!(!holds_only_this_user(&shared));
    }

    #[test]
    fn an_unreadable_or_compat_passwd_line_answers_shared() {
        for bad in [
            "ana:x:1000\n",
            "ana:x:one:1000:Ana:/home/ana:/bin/bash\n",
            "+@netgroup::::::\n",
            "-ben::::::\n",
        ] {
            let passwd = format!("{PASSWD}{bad}");
            assert!(!holds_only_this_user(&facts(&[], &passwd)), "{bad:?}");
        }
    }

    #[test]
    fn comments_and_blank_lines_are_not_accounts() {
        let passwd = format!("# local accounts\n\n{PASSWD}\r\n");
        assert!(holds_only_this_user(&facts(&[], &passwd)));
    }

    #[test]
    fn this_user_must_be_a_local_account_with_that_primary_group() {
        // `getpwuid_r` can answer from a directory service: no local line for
        // this uid means nothing here knows who else the service puts in it.
        let passwd = "root:x:0:0:root:/root:/bin/bash\nben:x:1001:1001:Ben:/home/ben:/bin/bash\n";
        assert!(!holds_only_this_user(&facts(&[], passwd)));
        // A local line for this uid but with another primary group is not it.
        let passwd = PASSWD;
        let mut other = facts(&[], passwd);
        other.my_primary_gid = 1000;
        other.my_uid = 1001;
        assert!(!holds_only_this_user(&other));
    }

    #[test]
    fn the_group_must_be_written_out_in_the_local_group_file() {
        let mut served = facts(&[], PASSWD);
        served.group = "root:x:0:\nben:x:1001:\n";
        assert!(!holds_only_this_user(&served));
        served.group = "+::::\nana:x:1000:\n# 1000\n";
        assert!(
            !holds_only_this_user(&served),
            "a compat line merges directory groups this file cannot enumerate"
        );
        served.group = "ana:x:1000:\nbroken\n";
        assert!(
            !holds_only_this_user(&served),
            "an unparseable line beside a valid one is shared"
        );
        served.group = "ana:x:1000:\n# 1000\n\n";
        assert!(
            holds_only_this_user(&served),
            "comments and blanks are skipped"
        );
        served.group = "+:::\n";
        assert!(!holds_only_this_user(&served));
        served.group = "ana:x:notanumber:\n";
        assert!(!holds_only_this_user(&served));
    }
}
