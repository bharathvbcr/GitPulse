//! The approval store against a temporary folder and an injected clock.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;

const RUNNER: &str = "r-0123456789ab";
const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 24 * 60 * 60 * 1000;

fn store() -> (TempDir, Store) {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().join(STORE_DIR));
    (dir, store)
}

fn host_now() -> Current {
    Current {
        host_key_set: vec!["SHA256:aaa".into(), "SHA256:bbb".into()],
        resolved_target_hash: "target-1".into(),
        remote: Some(RemoteStat {
            path: "/home/dev/work".into(),
            inode: 4242,
            birth_ns: Some(1_700_000_000_000_000_000),
        }),
    }
}

fn request(tier: Tier) -> GrantRequest<'static> {
    GrantRequest {
        runner_id: RUNNER,
        display: "mini (Mac mini)",
        tier,
    }
}

fn yes(_: &str, _: &str) -> bool {
    true
}

fn granted(store: &Store) -> RemoteApproval {
    store
        .grant_confirmed(&request(Tier::Folder), &host_now(), NOW, &yes)
        .expect("granted")
}

#[test]
fn a_grant_needs_the_native_confirm_and_writes_nothing_without_it() {
    let (_dir, store) = store();
    let asked = AtomicUsize::new(0);
    let refused =
        store.grant_confirmed(&request(Tier::Folder), &host_now(), NOW, &|title, body| {
            asked.fetch_add(1, Ordering::SeqCst);
            assert!(
                body.contains("/home/dev/work"),
                "the dialog names the folder: {body}"
            );
            assert!(body.contains("SHA256:aaa"), "and the host keys: {body}");
            assert!(title.contains("Approve"));
            false
        });
    assert!(refused.is_err());
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(
        store.list().unwrap().items.is_empty(),
        "nothing was recorded"
    );
    assert!(!store.root.exists() || fs::read_dir(&store.root).unwrap().next().is_none());

    let record = granted(&store);
    assert_eq!(store.list().unwrap().items, vec![record]);
}

#[test]
fn a_grant_that_could_not_be_checked_later_is_refused_before_asking() {
    let (_dir, store) = store();
    let never = |_: &str, _: &str| -> bool { panic!("the person must not be asked") };
    let mut unpinned = host_now();
    unpinned.host_key_set.clear();
    let unpinned_err = store
        .grant_confirmed(&request(Tier::Folder), &unpinned, NOW, &never)
        .unwrap_err();
    assert!(
        unpinned_err
            .to_string()
            .contains("Remove this runner and add it again"),
        "{unpinned_err}"
    );
    let mut unread = host_now();
    unread.remote = None;
    assert!(store
        .grant_confirmed(&request(Tier::Folder), &unread, NOW, &never)
        .is_err());
    let mut relative = host_now();
    relative.remote.as_mut().unwrap().path = "work".into();
    assert!(store
        .grant_confirmed(&request(Tier::Folder), &relative, NOW, &never)
        .is_err());
    let bad = GrantRequest {
        runner_id: "../etc",
        ..request(Tier::Host)
    };
    assert!(store
        .grant_confirmed(&bad, &host_now(), NOW, &never)
        .is_err());
    assert!(store.list().unwrap().items.is_empty());
}

#[test]
fn an_approval_is_valid_until_the_host_or_the_folder_changes() {
    let (_dir, store) = store();
    let record = granted(&store);
    assert_eq!(record.verdict(NOW + DAY, &host_now()), Verdict::Valid);
    assert!(!record.use_mac_signin, "the Mac sign-in is off by default");

    let mut key_changed = host_now();
    key_changed.host_key_set = vec!["SHA256:aaa".into(), "SHA256:ccc".into()];
    assert_eq!(record.verdict(NOW, &key_changed), Verdict::HostKeyChanged);
    let mut key_added = host_now();
    key_added.host_key_set.push("SHA256:zzz".into());
    assert_eq!(
        record.verdict(NOW, &key_added),
        Verdict::HostKeyChanged,
        "any change, a further key included"
    );

    let mut moved = host_now();
    moved.resolved_target_hash = "target-2".into();
    assert_eq!(record.verdict(NOW, &moved), Verdict::TargetChanged);
}

#[test]
fn an_approval_expires_after_ninety_days_unused_by_the_injected_clock() {
    let (_dir, store) = store();
    let record = granted(&store);
    let at = |ms: i64| record.verdict(NOW + ms, &host_now());
    assert_eq!(
        at(APPROVAL_TTL_MS),
        Verdict::Valid,
        "the 90th day is still in"
    );
    assert_eq!(at(APPROVAL_TTL_MS + 1), Verdict::Expired);

    // Using it postpones the end; the clock is the caller's.
    store.touch(&record.id(), NOW + 80 * DAY).unwrap();
    let used = store.list().unwrap().items.remove(0);
    assert_eq!(used.last_used_at, NOW + 80 * DAY);
    assert_eq!(used.verdict(NOW + 120 * DAY, &host_now()), Verdict::Valid);
    // And a clock that runs backwards never shortens it.
    store.touch(&record.id(), NOW).unwrap();
    assert_eq!(store.list().unwrap().items[0].last_used_at, NOW + 80 * DAY);
}

#[test]
fn a_changed_inode_or_birth_time_or_an_unreadable_host_asks_again() {
    let (_dir, store) = store();
    let record = granted(&store);
    let verdict = |edit: &dyn Fn(&mut Current)| {
        let mut current = host_now();
        edit(&mut current);
        record.verdict(NOW, &current)
    };
    assert_eq!(
        verdict(&|c| c.remote.as_mut().unwrap().inode = 4243),
        Verdict::Reask
    );
    assert_eq!(
        verdict(&|c| c.remote.as_mut().unwrap().birth_ns = Some(1)),
        Verdict::Reask
    );
    assert_eq!(
        verdict(&|c| c.remote.as_mut().unwrap().birth_ns = None),
        Verdict::Reask,
        "a birth time that vanished is not a match"
    );
    assert_eq!(
        verdict(&|c| c.remote.as_mut().unwrap().path = "/home/dev/other".into()),
        Verdict::Reask
    );
    assert_eq!(
        verdict(&|c| c.remote = None),
        Verdict::Reask,
        "a host that could not be asked is never treated as a match"
    );
    assert!(!Verdict::Reask.is_gone(), "a re-ask keeps the record");
}

#[test]
fn a_sweep_deletes_what_the_host_invalidated_and_keeps_what_only_needs_a_re_ask() {
    let (_dir, store) = store();
    let record = granted(&store);
    // Nothing changed: nothing goes.
    assert!(store.sweep(RUNNER, NOW, &host_now()).unwrap().is_empty());
    // The folder changed: it is a re-ask, so the record stays.
    let mut folder = host_now();
    folder.remote.as_mut().unwrap().inode = 1;
    assert!(store.sweep(RUNNER, NOW, &folder).unwrap().is_empty());
    assert_eq!(store.list().unwrap().items.len(), 1);
    // The key changed: it goes, and a key that changes back does not bring it back.
    let mut key = host_now();
    key.host_key_set = vec!["SHA256:other".into()];
    let gone = store.sweep(RUNNER, NOW, &key).unwrap();
    assert_eq!(gone.len(), 1);
    assert_eq!(gone[0].1, Verdict::HostKeyChanged);
    assert!(store.list().unwrap().items.is_empty());
    assert_eq!(
        record.verdict(NOW, &host_now()),
        Verdict::Valid,
        "the record value alone would have been valid again"
    );
    assert!(store.sweep(RUNNER, NOW, &host_now()).unwrap().is_empty());
}

#[test]
fn a_revoke_removes_the_approval_and_asks_nothing() {
    let (_dir, store) = store();
    let record = granted(&store);
    assert!(store.revoke(&record.id()).unwrap());
    assert!(!store.revoke(&record.id()).unwrap(), "idempotent");
    assert!(store.list().unwrap().items.is_empty());
    assert!(store.revoke("../../etc/passwd").is_err());
    let second = granted(&store);
    assert_eq!(store.revoke_runner(RUNNER).unwrap(), 1);
    assert!(store.read(&second.id()).unwrap().is_none());
}

#[test]
fn the_mac_sign_in_is_a_confirmed_grant_that_only_a_valid_approval_can_hold() {
    let (_dir, store) = store();
    let record = granted(&store);
    let id = record.id();
    assert!(
        store
            .mac_signin_active(RUNNER, NOW, &host_now())
            .unwrap()
            .is_none(),
        "off by default"
    );

    // Turning it on needs the confirm.
    let declined =
        store.set_mac_signin_confirmed(&id, true, None, NOW, &host_now(), "mini", &|_, _| false);
    assert!(declined.is_err());
    assert!(!store.read(&id).unwrap().unwrap().use_mac_signin);
    let on = store
        .set_mac_signin_confirmed(&id, true, None, NOW, &host_now(), "mini", &|title, body| {
            assert!(title.contains("Mac's Claude sign-in"));
            assert!(
                body.contains("read it from the agent's environment")
                    && body.contains("lasts a year")
                    && body.contains("login-Keychain item"),
                "the risk is stated: {body}"
            );
            assert!(
                body.contains("app-owned") && !body.contains("without a prompt"),
                "the Mac copy is the app-owned item, which another process cannot read silently: {body}"
            );
            assert!(
                !body.contains("hidden") && body.contains("not a guarantee"),
                "the scrub is not oversold: {body}"
            );
            true
        })
        .unwrap();
    assert!(on.use_mac_signin);
    assert_eq!(
        store
            .mac_signin_active(RUNNER, NOW, &host_now())
            .unwrap()
            .map(|r| r.id()),
        Some(id.clone())
    );

    // Each way an approval ends turns it off with nothing to clear.
    let mut key = host_now();
    key.host_key_set.push("SHA256:new".into());
    assert!(store
        .mac_signin_active(RUNNER, NOW, &key)
        .unwrap()
        .is_none());
    let mut target = host_now();
    target.resolved_target_hash = "elsewhere".into();
    assert!(store
        .mac_signin_active(RUNNER, NOW, &target)
        .unwrap()
        .is_none());
    assert!(store
        .mac_signin_active(RUNNER, NOW + APPROVAL_TTL_MS + 1, &host_now())
        .unwrap()
        .is_none());
    assert!(
        store
            .mac_signin_active("r-aaaaaaaaaaaa", NOW, &host_now())
            .unwrap()
            .is_none(),
        "another host"
    );

    // It cannot be turned on for an approval that is not valid, and turning it
    // off asks nothing.
    assert!(store
        .set_mac_signin_confirmed(&id, true, None, NOW, &key, "mini", &|_, _| true)
        .is_err());
    let off = store
        .set_mac_signin_confirmed(&id, false, None, NOW, &key, "mini", &|_, _| {
            panic!("no dialog")
        })
        .unwrap();
    assert!(!off.use_mac_signin);

    // Revoking the approval ends it too.
    store
        .set_mac_signin_confirmed(&id, true, None, NOW, &host_now(), "mini", &yes)
        .unwrap();
    store.revoke(&id).unwrap();
    assert!(store
        .mac_signin_active(RUNNER, NOW, &host_now())
        .unwrap()
        .is_none());

    // A fresh grant of the same folder starts with it off.
    let again = granted(&store);
    assert!(!again.use_mac_signin);
}

/// A named sign-in account is kept with the switch, named in the confirm,
/// forgotten when the switch goes off, and a record naming something that is
/// not an account name is refused. A record that uses no named account is
/// written without the field, so it reads the same as before accounts existed.
#[test]
fn the_mac_signin_account_is_kept_confirmed_and_checked() {
    let (_dir, store) = store();
    let record = granted(&store);
    let id = record.id();
    let on = store
        .set_mac_signin_confirmed(
            &id,
            true,
            Some("work"),
            NOW,
            &host_now(),
            "mini",
            &|_, body| {
                assert!(body.contains("the 'work' account"), "{body}");
                true
            },
        )
        .unwrap();
    assert_eq!(on.mac_signin_account.as_deref(), Some("work"));
    assert_eq!(
        store
            .read(&id)
            .unwrap()
            .unwrap()
            .mac_signin_account
            .as_deref(),
        Some("work")
    );
    assert_eq!(
        store
            .mac_signin_active(RUNNER, NOW, &host_now())
            .unwrap()
            .and_then(|r| r.mac_signin_account),
        Some("work".to_string())
    );

    // Moving to another account is confirmed again.
    let declined = store.set_mac_signin_confirmed(
        &id,
        true,
        Some("alt"),
        NOW,
        &host_now(),
        "mini",
        &|_, _| false,
    );
    assert!(declined.is_err());
    assert_eq!(
        store
            .read(&id)
            .unwrap()
            .unwrap()
            .mac_signin_account
            .as_deref(),
        Some("work"),
        "a declined move keeps the account"
    );

    let off = store
        .set_mac_signin_confirmed(
            &id,
            false,
            Some("work"),
            NOW,
            &host_now(),
            "mini",
            &|_, _| panic!("no dialog"),
        )
        .unwrap();
    assert!(!off.use_mac_signin && off.mac_signin_account.is_none());
    let text = std::fs::read_to_string(store.record_path(&id)).unwrap();
    assert!(!text.contains("mac_signin_account"), "{text}");

    // A record naming something that is not an account name is refused.
    let clean = store.read(&id).unwrap().unwrap();
    for bad in ["Work", " work", "default", "a b"] {
        let mut tampered = clean.clone();
        tampered.use_mac_signin = true;
        tampered.mac_signin_account = Some(bad.to_string());
        std::fs::write(
            store.record_path(&id),
            serde_json::to_string(&tampered).unwrap(),
        )
        .unwrap();
        assert!(store.read(&id).is_err(), "read {bad:?}");
    }
}

#[cfg(unix)]
#[test]
fn records_refuse_symlinks_fifos_and_oversized_files() {
    use std::os::unix::fs::symlink;
    let (dir, store) = store();
    let record = granted(&store);
    let path = store.record_path(&record.id());

    // A symlink in the record's place is not read, and a listing counts it.
    let outside = dir.path().join("outside.json");
    fs::copy(&path, &outside).unwrap();
    fs::remove_file(&path).unwrap();
    symlink(&outside, &path).unwrap();
    assert!(store.read(&record.id()).is_err());
    let listing = store.list().unwrap();
    assert!(listing.items.is_empty());
    assert_eq!(listing.refused, 1);
    assert!(
        store
            .mac_signin_active(RUNNER, NOW, &host_now())
            .unwrap()
            .is_none(),
        "a refused record approves nothing"
    );
    fs::remove_file(&path).unwrap();

    // A file past the bound is refused, however it is shaped.
    fs::write(&path, vec![b' '; MAX_RECORD_BYTES as usize + 1]).unwrap();
    assert!(store.read(&record.id()).is_err());
    assert_eq!(store.list().unwrap().refused, 1);
    fs::remove_file(&path).unwrap();

    // A FIFO neither blocks the reader nor counts as a record.
    let fifo = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(store.read(&record.id()).is_err());
    assert_eq!(store.list().unwrap().refused, 1);
    fs::remove_file(&path).unwrap();

    // A record that names another id than its file is not trusted either.
    let other = granted(&store);
    let moved = store.record_path(&"0".repeat(32));
    fs::rename(store.record_path(&other.id()), &moved).unwrap();
    let listing = store.list().unwrap();
    assert!(listing.items.is_empty());
    assert_eq!(listing.refused, 1);

    // The folder itself must be a plain folder.
    let linked = TempDir::new().unwrap();
    let real = linked.path().join("real");
    fs::create_dir(&real).unwrap();
    let link = linked.path().join("link");
    symlink(&real, &link).unwrap();
    let through_link = Store::at(link);
    assert!(through_link
        .grant_confirmed(&request(Tier::Folder), &host_now(), NOW, &yes)
        .is_err());
}

#[test]
fn a_listing_never_passes_a_capped_sample_off_as_the_whole_store() {
    let (_dir, store) = store();
    store.ensure_root().unwrap();
    for n in 0..(MAX_RECORDS + 3) {
        let id = format!("{n:032x}");
        fs::write(store.record_path(&id), b"not json").unwrap();
    }
    let listing = store.list().unwrap();
    assert!(listing.truncated);
    assert_eq!(listing.items.len() + listing.refused, MAX_RECORDS);
}

#[test]
fn approvals_are_not_grantable_from_mcp() {
    let serial = crate::test_support::env::env_serial();
    let guard = crate::test_support::env::bind_env(&serial);
    // The widest catalogue the server can list: legacy aliases included.
    let _on = guard.set(crate::mcp::EXPOSE_LEGACY_ENV, "1");
    let names: Vec<String> = crate::mcp::tools()
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect();
    assert!(names.len() > 50, "the catalogue was read: {}", names.len());
    for name in &names {
        for word in [
            "approv",
            "grant",
            "signin",
            "sign_in",
            "setup_token",
            "keychain",
            "runner",
        ] {
            assert!(
                !name.contains(word),
                "{name} would let an agent reach the approval store or the Mac's sign-in"
            );
        }
    }
    // And a call by the commands' own names is an unknown tool, not a grant.
    for name in [
        "waylode_runner_approval_grant",
        "waylode_runner_approval_set_mac_signin",
        "cmd_runner_approval_grant",
    ] {
        assert!(!names.iter().any(|n| n == name));
        assert_eq!(crate::mcp::canonical_tool_name(name), name);
    }
}
