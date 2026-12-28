// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The fixtures are databases Chromium 159 wrote for a `file://` page that made
//! GitHub Desktop's tables and filled them with invented rows. `unflushed` was
//! copied while the page was open, with everything still in the write log.
//! `compacted` was reopened twice, so its rows are spread over two sorted tables
//! and a log, with rows deleted, moved and added on the way. `000003.log` is
//! kept as `000003_log.bin`, because the repository ignores logs.

use super::*;

/// Lays a fixture out under its own file names.
pub(crate) fn unpack(fixture: &str, to: &Path) {
    let from = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/workspace/fixtures/github_desktop")
        .join(fixture);
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_stem().unwrap().to_str().unwrap();
        std::fs::copy(&path, to.join(name.replace('_', "."))).unwrap();
    }
}

fn unpacked(fixture: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    unpack(fixture, dir.path());
    dir
}

fn read(dir: &Path) -> Result<StoreRows, String> {
    read_store(dir, "Database", "repositories")
}

fn paths(found: &StoreRows) -> BTreeSet<&str> {
    found.rows.iter().map(|row| row["path"].as_str()).collect()
}

fn contents(dir: &Path) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.clone(), std::fs::read(path).unwrap()))
        .collect()
}

#[test]
fn reads_rows_that_are_still_in_the_write_log() {
    let dir = unpacked("unflushed");
    let before = contents(dir.path());
    let found = read(dir.path()).unwrap();
    // Not the row of the same table name in another database, nor a row of
    // another table, nor the `path` inside a nested object.
    assert_eq!(
        paths(&found),
        BTreeSet::from([
            "/code/api",
            "/code/café",
            "/code/日本語",
            "/code/old-place",
            "/code/removed",
            r"C:\code\win"
        ])
    );
    let alias = |path: &str| {
        let row = found.rows.iter().find(|row| row["path"] == path).unwrap();
        row.get("alias").map(String::as_str)
    };
    assert_eq!(alias("/code/api"), Some("API service"));
    assert_eq!(alias("/code/日本語"), Some("語"));
    assert_eq!(alias("/code/café"), None, "null is not text");
    assert_eq!(found.unreadable, 0);
    assert_eq!(contents(dir.path()), before, "a read changed the database");
}

#[test]
fn the_newest_version_of_a_row_wins_across_tables_and_log() {
    let dir = unpacked("compacted");
    let found = read(dir.path()).unwrap();
    let paths = paths(&found);
    assert_eq!(found.unreadable, 0);
    assert_eq!((found.rows.len(), paths.len()), (45, 45), "{paths:?}");
    assert!(paths.contains("/code/new-place"), "the row was updated");
    for gone in [
        "/code/old-place",
        "/code/removed",
        "/code/many/repository-0",
    ] {
        assert!(!paths.contains(gone), "{gone} is back");
    }
    assert!(paths.contains("/code/last"), "only the log has this one");
}

#[test]
fn a_replaced_table_left_in_the_folder_is_not_read() {
    let dir = unpacked("compacted");
    let expected = read(dir.path()).unwrap();
    std::fs::write(dir.path().join("000004.ldb"), b"not in the manifest").unwrap();
    std::fs::write(dir.path().join("000001.log"), b"already in a table").unwrap();
    assert_eq!(read(dir.path()).unwrap(), expected);
}

#[test]
fn a_write_in_progress_leaves_the_rows_before_it() {
    let dir = unpacked("compacted");
    let log = dir.path().join("000009.log");
    let whole = std::fs::read(&log).unwrap();
    std::fs::write(&log, &whole[..whole.len() - 1]).unwrap();
    let found = read(dir.path()).unwrap();
    assert!(paths(&found).contains("/code/new-place"));
}

#[test]
fn a_missing_table_is_an_error_and_not_a_shorter_list() {
    let dir = unpacked("compacted");
    std::fs::remove_file(dir.path().join("000005.ldb")).unwrap();
    assert!(read(dir.path()).unwrap_err().contains("000005"));
}

/// The app writes a full log into a new table and deletes it. Reading between
/// the two would otherwise lose every row the log had.
#[test]
fn a_missing_log_is_an_error_and_not_a_shorter_list() {
    for (fixture, log) in [("unflushed", "000003.log"), ("compacted", "000009.log")] {
        let dir = unpacked(fixture);
        std::fs::remove_file(dir.path().join(log)).unwrap();
        assert!(read(dir.path()).unwrap_err().contains("log is missing"));
        // A newer log does not stand in for the one the manifest names.
        if fixture == "compacted" {
            std::fs::write(dir.path().join("000010.log"), b"").unwrap();
            assert!(read(dir.path()).unwrap_err().contains("log is missing"));
        }
    }
}

#[cfg(unix)]
#[test]
fn a_named_pipe_is_refused_and_not_waited_for() {
    for name in ["CURRENT", "MANIFEST-000007", "000009.log"] {
        let dir = unpacked("compacted");
        let path = dir.path().join(name);
        std::fs::remove_file(&path).unwrap();
        let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: valid NUL-terminated path passed to mkfifo.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        assert!(read(dir.path()).unwrap_err().contains("is not a file"));
    }
}

fn varint(mut value: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value >= 0x80 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}

/// A table with one data block, which its index names `times` times.
fn table(entries: &[(usize, &[u8], &[u8])], times: usize) -> Vec<u8> {
    fn add_block(table: &mut Vec<u8>, entries: &[(usize, &[u8], &[u8])]) -> Vec<u8> {
        let start = table.len();
        for (shared, own, value) in entries {
            for length in [*shared, own.len(), value.len()] {
                table.extend(varint(length));
            }
            table.extend_from_slice(own);
            table.extend_from_slice(value);
        }
        table.extend([0; 4]); // No restart points.
        let length = table.len() - start;
        table.push(0); // Not compressed.
        let checksum = crc32c(&table[start..]).rotate_right(15);
        table.extend(checksum.wrapping_add(0xa282_ead8).to_le_bytes());
        [varint(start), varint(length)].concat()
    }
    let mut table = Vec::new();
    let data = add_block(&mut table, entries);
    let index = vec![(0, &b"k"[..], &data[..]); times];
    let mut footer = [vec![0, 0], add_block(&mut table, &index)].concat();
    footer.resize(40, 0);
    table.extend(footer);
    table.extend(TABLE_MAGIC.to_le_bytes());
    table
}

#[test]
fn a_small_table_cannot_unpack_without_end() {
    let trailer = 0x101_u64.to_le_bytes();
    let value = vec![0; 1024 * 1024];
    let honest = table(&[(0, &trailer, &value)], 3);
    let mut seen = 0;
    let mut decoded = MAX_DECODED_BYTES;
    visit_table(&honest, &mut decoded, &mut |_, _, _| seen += 1).unwrap();
    assert_eq!(seen, 3);

    let mut decoded = 4 * 1024 * 1024;
    let error = visit_table(&honest, &mut decoded, &mut |_, _, _| {}).unwrap_err();
    assert_eq!(error, TOO_LARGE);
}

#[test]
fn many_long_keys_are_refused_before_they_fill_the_memory() {
    // Each key is the one before, less its trailer, and a few bytes more.
    let start = [&[0, 0, 0, 0, DATABASE_NAME][..], &[b'k'; 1024 * 1024]].concat();
    let trailer = 0x101_u64.to_le_bytes();
    let first = [&start[..], &trailer].concat();
    let own: Vec<Vec<u8>> = (0..100_u32)
        .map(|n| [&n.to_le_bytes()[..], &trailer].concat())
        .collect();
    let mut entries: Vec<(usize, &[u8], &[u8])> = vec![(0, &first, b"")];
    entries.extend(own.iter().map(|own| (start.len(), &own[..], &b""[..])));

    let dir = unpacked("compacted");
    std::fs::write(dir.path().join("000005.ldb"), table(&entries, 1)).unwrap();
    assert_eq!(read(dir.path()).unwrap_err(), TOO_LARGE);
}

#[test]
fn an_absent_store_is_empty_and_another_format_is_refused() {
    let dir = unpacked("unflushed");
    let absent = read_store(dir.path(), "Database", "nothing").unwrap();
    assert_eq!(absent, StoreRows::default());

    let empty = tempfile::tempdir().unwrap();
    assert!(read(empty.path()).is_err());
    std::fs::write(empty.path().join("CURRENT"), "../elsewhere\n").unwrap();
    assert_eq!(
        read(empty.path()).unwrap_err(),
        "CURRENT names no manifest",
        "a name that leaves the folder is not followed"
    );
}

/// Checksums cover every table block and log record, so a changed byte there is
/// refused, never read as a different path. The rest must at least not panic.
#[test]
fn damage_never_invents_a_path() {
    // A cut-off log can show the version of a row from before its last write.
    let both = ["unflushed", "compacted"].map(|fixture| read(unpacked(fixture).path()).unwrap());
    let mut known: BTreeSet<&str> = both.iter().flat_map(paths).collect();
    known.insert("/code/many/repository-0");
    for fixture in ["unflushed", "compacted"] {
        let dir = unpacked(fixture);
        for (path, bytes) in contents(dir.path()) {
            for at in (0..bytes.len()).step_by(bytes.len() / 60 + 1) {
                let mut changed = bytes.clone();
                changed[at] ^= 0x41;
                for damaged in [&changed[..], &bytes[..at]] {
                    std::fs::write(&path, damaged).unwrap();
                    if let Ok(found) = read(dir.path()) {
                        let unknown: Vec<_> = paths(&found).difference(&known).copied().collect();
                        assert!(unknown.is_empty(), "{unknown:?}");
                    }
                }
            }
            std::fs::write(&path, bytes).unwrap();
        }
    }
}

#[test]
fn snappy_reads_every_kind_of_copy_and_refuses_bad_ones() {
    // A literal, then copies with one-, two- and four-byte offsets. The first
    // overlaps its own output.
    let packed = [
        15, 0b1000, b'a', b'b', b'c', 0b1_0001, 3, 0b110, 3, 0, 0b11, 3, 0, 0, 0, 0, b'!',
    ];
    assert_eq!(unsnappy(&packed).unwrap(), b"abcabcabcabcab!");
    for bad in [
        &[][..],
        &[3, 0b1000, b'a'],              // Ends inside a literal.
        &[8, 0, b'a', 0b1_0001, 2],      // Copies from before the start.
        &[8, 0, b'a', 0b1_0001, 0],      // Copies from nowhere.
        &[2, 0, b'a', 0b1_0001, 1],      // Runs past the stated length.
        &[9, 0, b'a'],                   // Falls short of it.
        &[0xff, 0xff, 0xff, 0xff, 0x0f], // Claims four gigabytes.
    ] {
        assert!(unsnappy(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn values_are_read_in_each_envelope_and_refused_when_strange() {
    let object = b"\xff\x10o\"\x04path\"\x02/a{\x01";
    let row = BTreeMap::from([("path".to_owned(), "/a".to_owned())]);
    let stored = |parts: &[&[u8]]| [&[1_u8][..], &parts.concat()].concat();

    // An older Blink version without a trailer, and none at all.
    assert_eq!(
        text_fields(&stored(&[b"\xff\x14", object])),
        Some(row.clone())
    );
    assert_eq!(text_fields(&stored(&[object])), Some(row.clone()));

    // Chromium can compress a value as one Snappy literal like this.
    let length = object.len() as u8;
    let packed = [&[length, (length - 1) << 2][..], object].concat();
    assert_eq!(text_fields(&stored(&[b"\xff\x11\x02", &packed])), Some(row));

    // Moved to a file of its own, not an object, an unknown kind of value.
    for bad in [
        &b"\xff\x11\x01\x05\x00"[..],
        b"\xff\x10\"\x01a",
        b"\xff\x10o\"\x01a\\",
    ] {
        assert_eq!(text_fields(&stored(&[bad])), None, "{bad:?}");
    }
    let deep = [&b"\xff\x10"[..], &b"o\"\x01a".repeat(100_000)].concat();
    assert_eq!(text_fields(&stored(&[&deep])), None);
}

#[test]
fn checksums_match_the_published_vectors() {
    // RFC 3720, appendix B.4.
    assert_eq!(crc32c(&[0; 32]), 0x8a91_36aa);
    assert_eq!(crc32c(&[0xff; 32]), 0x62a8_ab43);
}
