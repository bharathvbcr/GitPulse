// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::secitem::MemGenericPasswords;
use std::os::unix::fs::symlink;
use std::sync::atomic::Ordering;
use tempfile::TempDir;

const PATIENT: Duration = Duration::from_secs(5);

fn key(byte: u8) -> TranscriptKey {
    TranscriptKey::from_bytes([byte; 32])
}

fn only(write: TranscriptKey) -> Keys {
    Keys {
        write,
        also: None,
        missing: None,
        retry: false,
    }
}

/// The output in a segment, or why there is none.
fn open(bytes: &[u8], keys: &Keys) -> Result<Vec<u8>, String> {
    open_segment(bytes, keys)
        .map(|opened| opened.output)
        .map_err(Refused::why)
}

fn segment(keys: &Keys, frames: &[&[u8]]) -> Vec<u8> {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("segment");
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .unwrap();
    let mut writer = SealedWriter::start(file, keys).unwrap();
    for frame in frames {
        writer.append(frame).unwrap();
    }
    std::fs::read(path).unwrap()
}

fn no_keychain() -> Result<SharedKeychain, String> {
    Err("no keychain in this test".to_owned())
}

/// The keys a host starting on `dir` now would have.
fn start(dir: &TempDir, keychain: Option<&Arc<MemGenericPasswords>>) -> Result<Keys, String> {
    let keychain = match keychain {
        Some(items) => Ok(items.clone() as SharedKeychain),
        None => no_keychain(),
    };
    load_keys(dir.path(), keychain, PATIENT)
}

#[test]
fn frames_open_in_order_and_nothing_of_them_is_in_the_file() {
    let keys = only(key(1));
    let bytes = segment(&keys, &[b"first ", b"second ", b"third"]);
    assert!(bytes.starts_with(MAGIC));
    assert!(!bytes.windows(5).any(|w| w == b"first" || w == b"third"));
    assert_eq!(open(&bytes, &keys).unwrap(), b"first second third");
    assert_ne!(bytes, segment(&keys, &[b"first ", b"second ", b"third"]));
}

/// Every truncation is what a crash can leave: it reads up to the last whole
/// frame and is never an error.
#[test]
fn a_segment_cut_at_any_byte_reads_up_to_its_last_whole_frame() {
    let keys = only(key(1));
    let bytes = segment(&keys, &[b"one", b"two", b"three"]);
    let ends = [
        (HEADER_LEN + 23, "one"),
        (HEADER_LEN + 46, "onetwo"),
        (HEADER_LEN + 71, "onetwothree"),
    ];
    assert_eq!(bytes.len(), ends[2].0);
    for cut in MAGIC.len()..=bytes.len() {
        let expected = ends
            .iter()
            .rev()
            .find(|(end, _)| *end <= cut)
            .map_or("", |(_, text)| text);
        assert_eq!(
            open(&bytes[..cut], &keys).unwrap(),
            expected.as_bytes(),
            "cut at {cut}"
        );
        // And says so, unless it ends with a whole frame.
        let whole = cut == HEADER_LEN || ends.iter().any(|(end, _)| *end == cut);
        assert_eq!(
            open_segment(&bytes[..cut], &keys).unwrap().whole,
            whole,
            "cut at {cut}"
        );
    }
}

#[test]
fn a_changed_moved_repeated_or_foreign_frame_is_an_error_and_gives_no_bytes() {
    let keys = only(key(1));
    let bytes = segment(&keys, &[b"one", b"two"]);
    let frame = 23;
    let (first, second) = (HEADER_LEN, HEADER_LEN + frame);
    // Any bit of the salt or of a ciphertext.
    for at in (MAGIC.len()..HEADER_LEN)
        .chain(first + 4..second)
        .chain(second + 4..bytes.len())
    {
        let mut changed = bytes.clone();
        changed[at] ^= 1;
        assert!(open(&changed, &keys).is_err(), "byte {at}");
    }
    let swapped = [&bytes[..first], &bytes[second..], &bytes[first..second]].concat();
    let repeated = [&bytes[..second], &bytes[first..second]].concat();
    let dropped = [&bytes[..first], &bytes[second..]].concat();
    let other = segment(&keys, &[b"one", b"two"]);
    let foreign = [&bytes[..second], &other[second..]].concat();
    for (what, changed) in [
        ("swapped", swapped),
        ("repeated", repeated),
        ("dropped", dropped),
        ("foreign", foreign),
    ] {
        let why = open(&changed, &keys).unwrap_err();
        assert!(why.contains("changed"), "{what}: {why}");
    }
    // Any bit of a length: an error, or a segment that says it stops early.
    for at in (first..first + 4).chain(second..second + 4) {
        for bit in 0..8 {
            let mut changed = bytes.clone();
            changed[at] ^= 1 << bit;
            match open_segment(&changed, &keys) {
                Ok(opened) => {
                    assert!(!opened.whole, "byte {at}, bit {bit}");
                    assert!(b"one".starts_with(&opened.output[..]));
                }
                Err(refused) => assert!(
                    matches!(refused, Refused::Changed(_) | Refused::UnknownKey(_)),
                    "{refused:?}"
                ),
            }
        }
    }
    let mut length = bytes.clone();
    length[first..first + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let why = open(&length, &keys).unwrap_err();
    assert!(why.contains("impossible length"), "{why}");
}

#[test]
fn a_wrong_key_is_an_error_that_says_so() {
    let bytes = segment(&only(key(1)), &[b"output"]);
    let why = open(&bytes, &only(key(2))).unwrap_err();
    assert!(why.contains("a key this host does not have"), "{why}");
    let missing = Keys {
        write: key(2),
        also: None,
        missing: Some("the keychain was not used: locked".to_owned()),
        retry: true,
    };
    let why = open(&bytes, &missing).unwrap_err();
    assert!(why.contains("locked"), "{why}");
}

#[test]
fn a_frame_never_takes_the_file_past_its_limit() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("segment");
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .unwrap();
    let mut writer = SealedWriter::start(file, &only(key(1))).unwrap();
    let room = writer.room(256);
    writer.append(&vec![b'x'; room]).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 256);
    assert_eq!(writer.room(256), 0);
    assert_eq!(writer.room(u64::MAX), FRAME_PLAIN_MAX);
    // A segment is never continued by a later writer, which would reuse nonces.
    let again = OpenOptions::new().append(true).open(&path).unwrap();
    assert!(SealedWriter::start(again, &only(key(1))).is_err());
}

// -- the key ------------------------------------------------------------------

#[test]
fn without_a_keychain_the_key_is_in_a_private_file_and_survives_a_restart() {
    let dir = TempDir::new().unwrap();
    let first = start(&dir, None).unwrap();
    let path = dir.path().join(KEY_FILE);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "the name it was written under is gone"
    );
    let bytes = segment(&first, &[b"kept"]);
    let second = start(&dir, None).unwrap();
    assert_eq!(open(&bytes, &second).unwrap(), b"kept");
    assert!(!format!("{second:?}").contains(&*first.write.to_hex()));
}

#[test]
fn with_a_keychain_the_key_is_there_alone_and_survives_a_restart() {
    let dir = TempDir::new().unwrap();
    let items = Arc::new(MemGenericPasswords::default());
    let first = start(&dir, Some(&items)).unwrap();
    assert!(!dir.path().join(KEY_FILE).exists());
    let bytes = segment(&first, &[b"kept"]);
    let second = start(&dir, Some(&items)).unwrap();
    assert_eq!(open(&bytes, &second).unwrap(), b"kept");
    let ops = items.ops();
    assert_eq!(ops.iter().filter(|op| op.starts_with("add")).count(), 1);
    assert!(!ops.iter().any(|op| op.starts_with("delete")), "{ops:?}");
}

/// A host that could not use the keychain for a while wrote under the file's
/// key; a later one with the keychain reads both.
#[test]
fn output_written_with_and_without_the_keychain_is_all_readable_with_it() {
    let dir = TempDir::new().unwrap();
    let items = Arc::new(MemGenericPasswords::default());
    let with = segment(&start(&dir, Some(&items)).unwrap(), &[b"with"]);
    let without_keys = start(&dir, None).unwrap();
    let without = segment(&without_keys, &[b"without"]);
    let why = open(&with, &without_keys).unwrap_err();
    assert!(why.contains("no keychain in this test"), "{why}");
    let both = start(&dir, Some(&items)).unwrap();
    assert_eq!(open(&with, &both).unwrap(), b"with");
    assert_eq!(open(&without, &both).unwrap(), b"without");
}

#[test]
fn a_stored_key_that_cannot_be_used_is_reported_and_left_as_it_is() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(KEY_FILE);
    let good = key(7).to_hex();
    let refused = |mode: u32, text: &str| {
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let why = start(&dir, None).unwrap_err();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "{why}");
        why
    };
    assert!(refused(0o600, "not a key").contains("32-byte key"));
    assert!(refused(0o600, "").contains("32-byte key"));
    assert!(refused(0o644, &good).contains("open to other users"));
    refused(0o000, &good);

    // The same in the keychain: the file's key is used, the item is kept.
    std::fs::remove_file(&path).unwrap();
    let items = Arc::new(MemGenericPasswords::default());
    items.put(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, "damaged");
    assert!(start(&dir, Some(&items)).is_ok());
    assert!(path.exists());
    assert_eq!(
        items.get(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT).as_deref(),
        Some("damaged")
    );
    assert!(!items.ops().iter().any(|op| !op.starts_with("read")));
}

#[test]
fn a_key_file_that_is_a_link_is_refused() {
    let dir = TempDir::new().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    std::fs::write(&elsewhere, key(7).to_hex().as_bytes()).unwrap();
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&elsewhere, dir.path().join(KEY_FILE)).unwrap();
    assert!(start(&dir, None).is_err());
}

#[test]
fn a_keychain_that_keeps_nothing_or_does_not_answer_leaves_the_key_to_the_file() {
    for (fail, drop_it) in [(true, false), (false, true)] {
        let dir = TempDir::new().unwrap();
        let items = Arc::new(MemGenericPasswords::default());
        items.fail_add.store(fail, Ordering::SeqCst);
        items.drop_add.store(drop_it, Ordering::SeqCst);
        let first = start(&dir, Some(&items)).unwrap();
        let bytes = segment(&first, &[b"kept"]);
        let second = start(&dir, Some(&items)).unwrap();
        assert_eq!(open(&bytes, &second).unwrap(), b"kept");
    }

    struct Stuck(Mutex<std::sync::mpsc::Receiver<()>>);
    impl GenericPasswords for Stuck {
        fn read(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, String> {
            let _ = self.0.lock().unwrap().recv();
            Ok(None)
        }
        fn exists(&self, _: &str, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn add(&self, _: &str, _: &str, _: &[u8]) -> Result<(), String> {
            Err("stuck".to_owned())
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), String> {
            Err("stuck".to_owned())
        }
    }
    let dir = TempDir::new().unwrap();
    let (release, held) = std::sync::mpsc::channel();
    let stuck: SharedKeychain = Arc::new(Stuck(Mutex::new(held)));
    let keys = load_keys(dir.path(), Ok(stuck), Duration::from_millis(50)).unwrap();
    drop(release);
    assert!(keys.missing.unwrap().contains("did not answer"));
    assert!(dir.path().join(KEY_FILE).exists());
}

#[test]
fn hosts_that_make_the_key_at_once_agree_on_it() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(KEY_FILE);
    let keys: Vec<TranscriptKey> = std::thread::scope(|scope| {
        let made: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| make_key_file(&path).unwrap()))
            .collect();
        made.into_iter().map(|made| made.join().unwrap()).collect()
    });
    assert!(keys.iter().all(|key| *key == keys[0]));
    assert!(read_key_file(&path).unwrap().unwrap() == keys[0]);
}

#[test]
fn with_nowhere_to_keep_a_key_there_is_none() {
    let dir = TempDir::new().unwrap();
    let gone = dir.path().join("gone");
    let why = load_keys(&gone, no_keychain(), PATIENT).unwrap_err();
    assert!(why.contains("transcript.key"), "{why}");
    assert!(why.contains("no keychain in this test"), "{why}");
}

/// The Labs app keeps its key under this name, and may be installed beside this
/// one with another signature.
#[test]
fn the_keychain_item_is_not_the_labs_apps() {
    assert_ne!(KEYCHAIN_SERVICE, "dev.vbcr.waylode.transcript-key");
}
