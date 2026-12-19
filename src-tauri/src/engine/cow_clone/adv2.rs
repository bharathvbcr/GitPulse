// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use tempfile::tempdir;

fn held(volume: u64) -> usize {
    RESERVED
        .lock()
        .unwrap()
        .iter()
        .filter(|(v, _)| *v == volume)
        .count()
}

#[test]
fn adv2_reservation_returns_to_zero_after_1000_mixed_outcomes() {
    const V: u64 = u64::MAX - 7;
    for i in 0..1000u64 {
        match i % 3 {
            0 => drop(Reservation::take(V, 100, 10)),
            1 => {
                let _ = std::panic::catch_unwind(|| {
                    let _r = Reservation::take(V, 100, 10);
                    panic!("copy panicked");
                });
            }
            _ => {
                let r = Reservation::take(V, 100, 10);
                let out: Result<(), String> = Err("failed".into());
                let _ = (&r, out);
            }
        }
    }
    assert_eq!(held(V), 0);
}

#[test]
fn adv2_reservation_never_blocks_and_starved_gets_zero() {
    const V: u64 = u64::MAX - 8;
    let a = Reservation::take(V, 10, 8);
    let b = Reservation::take(V, 10, 8);
    let c = Reservation::take(V, 10, 8);
    assert_eq!((a.bytes, b.bytes, c.bytes), (8, 2, 0));
    drop((a, b, c));
    assert_eq!(held(V), 0);
}

#[test]
fn adv2_two_volumes_and_nested_do_not_deadlock() {
    const X: u64 = u64::MAX - 9;
    const Y: u64 = u64::MAX - 10;
    let a = Reservation::take(X, 10, 5);
    let b = Reservation::take(Y, 10, 5);
    let c = Reservation::take(X, 10, 5);
    assert_eq!((a.bytes, b.bytes, c.bytes), (5, 5, 5));
}

#[test]
fn adv2_volume_of_missing_path_collapses_to_shared_key_zero() {
    // Re-pointed (round 2, item 7): a missing path takes the volume of its
    // nearest existing ancestor; only a path with no ancestor shares key 0.
    let d = tempdir().unwrap();
    assert_eq!(volume_of(&d.path().join("nope")), volume_of(d.path()));
    // Where the platform reads no volume identity (Windows) every path shares
    // the one key, so concurrent copies are held to one pool of headroom.
    #[cfg(unix)]
    assert_ne!(volume_of(d.path()), 0);
    #[cfg(not(unix))]
    assert_eq!(volume_of(d.path()), 0);
}

fn leftovers(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name() != "src")
        .count()
}

#[test]
fn adv2_one_huge_file_is_rechecked_only_after_it_is_fully_written() {
    use std::sync::atomic::AtomicUsize;
    // 200 MiB against the real 64 MiB interval, scaled to a 1 MiB one: the
    // sparse source is free, the 64 MiB the copy wrote before stopping was not.
    const EVERY: u64 = 1 << 20;
    const HUGE: u64 = 200 * EVERY / 64;
    let parent = tempdir().unwrap();
    let src = parent.path().join("src");
    fs::create_dir_all(&src).unwrap();
    let f = fs::File::create(src.join("huge")).unwrap();
    f.set_len(HUGE).unwrap();
    drop(f);
    let calls = AtomicUsize::new(0);
    let written_at_stop = std::sync::atomic::AtomicU64::new(0);
    let partial = parent.path().to_path_buf();
    let recheck = || {
        calls.fetch_add(1, Ordering::SeqCst);
        let written = fs::read_dir(&partial)
            .unwrap()
            .filter_map(Result::ok)
            .find(|e| e.file_name().to_string_lossy().contains("gitpulse-partial"))
            .and_then(|e| fs::metadata(e.path().join("huge")).ok())
            .map_or(0, |m| m.len());
        written_at_stop.store(written, Ordering::SeqCst);
        Reading::Value(0)
    };
    let r = with_recheck_every(EVERY, || {
        with_forced_byte_copy(|| {
            copy_dir_rechecked(
                &src,
                &parent.path().join("dst"),
                CowCaps::DEFAULT,
                CopyRules::default(),
                Some(&recheck),
            )
        })
    });
    assert!(matches!(r, Err(CopyStop::BelowFloor { free: 0 })), "{r:?}");
    // Re-pointed (round 2, item 4): the check runs between chunks, so the
    // copy stops mid-file, not after the whole file is written.
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let at_stop = written_at_stop.load(Ordering::SeqCst);
    assert!(
        at_stop > 0 && at_stop < HUGE,
        "stopped after {at_stop} bytes of {HUGE}"
    );
    assert_eq!(leftovers(parent.path()), 0);
}

#[test]
fn adv2_unreadable_recheck_continues_silently() {
    // Re-pointed (round 2, item 5): an unreadable reading mid-copy lets the
    // copy continue and sets `disk_unknown`.
    use std::sync::atomic::AtomicUsize;
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    fn readable_once(_: &Path) -> Reading<u64> {
        if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
            Reading::Value(LOW_DISK_FLOOR + (8 << 30))
        } else {
            Reading::Unavailable(Why::Failed)
        }
    }
    let (main, _parent, linked) = crate::test_support::repo_with_worktrees(1);
    fs::create_dir_all(main.path().join(".git/info")).unwrap();
    fs::write(main.path().join(".git/info/exclude"), "node_modules/\n").unwrap();
    let worktree = linked.into_iter().next().unwrap();
    let anchor = main.path().canonicalize().unwrap();
    fs::create_dir_all(anchor.join("node_modules")).unwrap();
    // One byte past one re-check interval is the least that reaches a
    // mid-copy re-check (call 0 is the up-front reading). Three 70 MiB files
    // at the real 64 MiB interval reached the same one and wrote 420 MiB.
    const EVERY: u64 = 1 << 20;
    fs::write(
        anchor.join("node_modules/f0"),
        vec![1u8; EVERY as usize + 1],
    )
    .unwrap();
    let selection = CacheSelection {
        free_space: readable_once,
        ..CacheSelection::default()
    };
    let report = with_recheck_every(EVERY, || {
        with_forced_byte_copy(|| clone_ignored_caches(&anchor, &worktree, &selection))
    })
    .unwrap();
    assert_eq!(report.copied.len(), 1, "{report:?}");
    assert!(report.low_disk.is_none());
    assert!(report.disk_unknown, "an unreadable re-check was not noted");
    assert!(
        CALLS.load(Ordering::SeqCst) >= 2,
        "the copy never re-checked mid-copy"
    );
    assert_eq!(
        fs::metadata(worktree.join("node_modules/f0"))
            .map(|meta| meta.len())
            .ok(),
        Some(EVERY + 1),
        "f0 was not copied whole after the unreadable re-check"
    );
}
