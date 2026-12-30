use super::integrity::{StampStep, StoredSummary, STAMP_INTERLEAVE};
use super::*;
use devmap_analyze::analyze;
use devmap_extract::extract_file;
use devmap_resolve::Resolver;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TestTempDir(PathBuf);

impl TestTempDir {
    fn new(prefix: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("devmap_{prefix}_{}_{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn data_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA data_version", [], |row| row.get(0))
        .expect("data_version")
}

fn build_sample_store(dir: &Path) -> (PathBuf, PathBuf, u32) {
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    let alpha =
        "pub fn alpha_symbol() -> i32 { 41 }\npub fn beta_symbol() -> i32 { alpha_symbol() + 1 }\n";
    let gamma = "pub fn gamma_symbol(x: i32) -> i32 { x * 2 }\n";
    std::fs::write(repo.join("src/alpha.rs"), alpha).expect("write alpha");
    std::fs::write(repo.join("src/gamma.rs"), gamma).expect("write gamma");

    let db_path = dir.join("index.sqlite");
    let store = Store::open(&db_path).expect("open store");
    let extractions = vec![
        extract_file("src/alpha.rs", alpha),
        extract_file("src/gamma.rs", gamma),
    ];
    let mut resolver = Resolver::new();
    resolver.index_extractions(&extractions);
    let resolution = resolver.resolve_all(&extractions).expect("resolve_all");
    let analysis = analyze(&extractions, &resolution);
    let gen_id = store
        .save_generation(&extractions, &resolution, &analysis)
        .expect("save generation");
    (repo, db_path, gen_id)
}

#[test]
fn the_watermark_table_did_not_move_the_reader_floor_of_v45() {
    assert!(crate::schema::SCHEMA_READER_FLOORS.contains(&(45, 30)));
}

#[test]
fn fresh_commit_stamps_watermark_and_skips_deep_fts_scan_on_build_and_status() {
    let dir = TestTempDir::new("fts_wm_fresh");
    let (_repo, db_path, gen_id) = build_sample_store(dir.path());
    let db_str = db_path.to_string_lossy().to_string();

    // Writable reopen: build hot path (`search_index_unreadable`) and `status`
    // must hit the watermark and execute zero deep FTS5 integrity scans.
    let writer = Store::open(&db_path).expect("reopen writer");
    assert_eq!(writer.latest_generation_id().expect("gen"), Some(gen_id));
    assert!(writer
        .search_index_unreadable()
        .expect("unreadable")
        .is_none());
    let status = writer.status(&db_str).expect("status");
    assert!(!status.search_index_damaged);
    assert_eq!(
        writer.fts_deep_check_calls(),
        0,
        "freshly committed store must hit FTS5 watermark and skip deep scan"
    );
    drop(writer);

    // Read-only reopen: must also hit the watermark with zero deep scans and
    // zero writes.
    let reader = Store::open_read_only(&db_path).expect("open read-only");
    assert!(reader
        .search_index_unreadable()
        .expect("unreadable")
        .is_none());
    let status = reader.status(&db_str).expect("status");
    assert!(!status.search_index_damaged);
    assert_eq!(
        reader.fts_deep_check_calls(),
        0,
        "read-only open of freshly committed store must hit FTS5 watermark"
    );
}

#[test]
fn external_wal_write_and_close_invalidates_watermark_and_catches_fts_corruption() {
    let dir = TestTempDir::new("fts_wm_ext_close");
    let (_repo, db_path, _gen_id) = build_sample_store(dir.path());
    let db_str = db_path.to_string_lossy().to_string();

    // Corrupt an `ask_fts_data` segment block (`id > 10`) outside a verified
    // devmap commit using a separate SQLite connection that commits in WAL mode
    // and closes cleanly (checkpointing back into the main DB file). Because
    // the O(1) readability probe only queries `nodes_fts`, ONLY watermark
    // invalidation + deep `check_full_text_index_integrity` can detect this.
    {
        let raw = Connection::open(&db_path).expect("raw open");
        let corrupted = raw
            .execute(
                "UPDATE ask_fts_data SET block = X'DEADBEEFCAFEBABE'
                  WHERE id = (SELECT id FROM ask_fts_data WHERE id > 10 LIMIT 1)",
                [],
            )
            .expect("corrupt segment block");
        assert_eq!(
            corrupted, 1,
            "expected at least one ask_fts segment block row"
        );
    }

    // Read-only open must detect watermark mismatch, run deep FTS5 check, and
    // surface the corruption without attempting any writes.
    let reader = Store::open_read_only(&db_path).expect("open read-only");
    let damage = reader
        .search_index_unreadable()
        .expect("unreadable query succeeds");
    assert!(
        damage.is_some(),
        "external FTS5 segment block corruption must be caught after watermark invalidation"
    );
    assert!(
        reader.fts_deep_check_calls() >= 1,
        "watermark mismatch must trigger deep FTS5 verification"
    );
    let status = reader.status(&db_str).expect("status");
    assert!(
        status.search_index_damaged,
        "status must report search_index_damaged=true on external FTS5 corruption"
    );
    assert!(status.degraded_reason.is_some());
}

#[test]
fn external_active_wal_mutation_invalidates_watermark_on_next_check() {
    let dir = TestTempDir::new("fts_wm_ext_wal");
    let (_repo, db_path, _gen_id) = build_sample_store(dir.path());

    // Hold a reader open so an external WAL write stays in `-wal` rather than
    // being checkpointed away on close.
    let pin = Connection::open(&db_path).expect("pin reader");
    pin.execute_batch("BEGIN DEFERRED; SELECT COUNT(*) FROM generations;")
        .expect("pin snapshot");

    let ext = Connection::open(&db_path).expect("ext writer");
    ext.execute(
        "UPDATE pending_state SET revision = revision + 1 WHERE singleton = 1",
        [],
    )
    .expect("external WAL write");
    drop(ext);

    let reader = Store::open_read_only(&db_path).expect("read-only open");
    assert!(reader.search_index_unreadable().expect("check").is_none());
    assert_eq!(
        reader.fts_deep_check_calls(),
        1,
        "active external WAL frames must invalidate the watermark and trigger deep check"
    );

    let _ = pin.execute_batch("ROLLBACK;");
}

#[test]
fn read_only_and_immutable_connections_never_write_watermark_and_fallback_cleanly() {
    let dir = TestTempDir::new("fts_wm_ro");
    let (_repo, db_path, _gen_id) = build_sample_store(dir.path());
    let db_str = db_path.to_string_lossy().to_string();

    // Simulate a pre-existing v45 store that predates `fts_integrity_watermark`.
    {
        let raw = Connection::open(&db_path).expect("raw open");
        raw.execute_batch("DROP TABLE fts_integrity_watermark;")
            .expect("drop watermark");
    }
    let sidecar = crate::seed::sidecar(&db_path, ".fts-watermark");
    let _ = std::fs::remove_file(&sidecar);

    // Read-only connection must fall back to deep verification and must NOT
    // create the table or sidecar.
    let reader = Store::open_read_only(&db_path).expect("read-only open");
    assert!(reader.search_index_unreadable().expect("check").is_none());
    let status = reader.status(&db_str).expect("status");
    assert!(!status.search_index_damaged);
    assert!(
        reader.fts_deep_check_calls() >= 2,
        "missing watermark on read-only connection must fall back to deep check"
    );
    assert!(
        !sidecar.exists(),
        "read-only connection must never create .fts-watermark sidecar"
    );
    drop(reader);

    // Verify table still absent after read-only checks.
    {
        let raw = Connection::open(&db_path).expect("raw check");
        let exists: i64 = raw
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'fts_integrity_watermark'",
                [],
                |row| row.get(0),
            )
            .expect("check table");
        assert_eq!(
            exists, 0,
            "read-only connection must never create fts_integrity_watermark"
        );
    }

    // Writable open heals the table, runs deep check once, refreshes watermark,
    // and the next open hits the watermark with zero deep checks.
    {
        let writer = Store::open(&db_path).expect("writable open");
        assert!(writer.search_index_unreadable().expect("check").is_none());
        assert_eq!(writer.fts_deep_check_calls(), 1);
    }
    {
        let reader2 = Store::open_read_only(&db_path).expect("read-only reopen");
        assert!(reader2.search_index_unreadable().expect("check").is_none());
        assert_eq!(
            reader2.fts_deep_check_calls(),
            0,
            "refreshed watermark must skip deep check on subsequent read-only open"
        );
    }
}

#[test]
fn analysis_status_reads_additive_metadata_and_falls_back_on_legacy_stores() {
    let dir = TestTempDir::new("fts_wm_meta");
    let (_repo, db_path, gen_id) = build_sample_store(dir.path());

    // Capture expected values from a normal commit.
    let store = Store::open(&db_path).expect("open");
    let expected_status = serde_json::to_value(
        store
            .latest_analysis_status()
            .expect("status")
            .expect("some status"),
    )
    .expect("json");
    let expected_rate =
        serde_json::to_value(store.latest_resolution_rate().expect("rate")).expect("json");
    let expected_stamp = store.latest_generation_resolver_stamp().expect("stamp");
    assert_eq!(expected_stamp, ResolverStamp::Current);
    drop(store);

    // Corrupt `generations.analysis_json` to invalid JSON while keeping
    // `generation_analysis_meta` intact: readers must serve from
    // `generation_analysis_meta` without parsing `generations.analysis_json`.
    let saved_json: String = {
        let raw = Connection::open(&db_path).expect("raw open");
        let original: String = raw
            .query_row(
                "SELECT analysis_json FROM generations WHERE id = ?1",
                rusqlite::params![gen_id],
                |row| row.get(0),
            )
            .expect("read analysis_json");
        raw.execute(
            "UPDATE generations SET analysis_json = 'NOT_JSON' WHERE id = ?1",
            rusqlite::params![gen_id],
        )
        .expect("replace analysis_json");
        Store::record_fts_watermark(
            &raw,
            Some(&db_path),
            gen_id,
            true,
            data_version(&raw),
            StoredSummary::Keep,
        )
        .expect("restamp watermark for meta fast-path proof");
        original
    };

    let reader = Store::open_read_only(&db_path).expect("reopen ro");
    assert_eq!(
        serde_json::to_value(
            reader
                .latest_analysis_status()
                .expect("status from meta")
                .expect("some"),
        )
        .expect("json"),
        expected_status
    );
    assert_eq!(
        serde_json::to_value(reader.latest_resolution_rate().expect("rate from meta"))
            .expect("json"),
        expected_rate
    );
    assert_eq!(
        reader
            .latest_generation_resolver_stamp()
            .expect("stamp from meta"),
        expected_stamp
    );
    drop(reader);

    // Restore `generations.analysis_json` and drop `generation_analysis_meta`
    // to simulate a pre-existing store: fallback must return identical results.
    {
        let raw = Connection::open(&db_path).expect("raw open");
        raw.execute(
            "UPDATE generations SET analysis_json = ?1 WHERE id = ?2",
            rusqlite::params![saved_json, gen_id],
        )
        .expect("restore analysis_json");
        raw.execute_batch("DROP TABLE generation_analysis_meta;")
            .expect("drop meta table");
    }

    let legacy_reader = Store::open_read_only(&db_path).expect("reopen legacy ro");
    assert_eq!(
        serde_json::to_value(
            legacy_reader
                .latest_analysis_status()
                .expect("legacy status fallback")
                .expect("some"),
        )
        .expect("json"),
        expected_status
    );
    assert_eq!(
        serde_json::to_value(
            legacy_reader
                .latest_resolution_rate()
                .expect("legacy rate fallback"),
        )
        .expect("json"),
        expected_rate
    );
    assert_eq!(
        legacy_reader
            .latest_generation_resolver_stamp()
            .expect("legacy stamp fallback"),
        expected_stamp
    );
}

/// Save `gamma` edited, as an incremental build would.
fn save_edit(store: &Store, value: u32) -> u32 {
    let alpha =
        "pub fn alpha_symbol() -> i32 { 41 }\npub fn beta_symbol() -> i32 { alpha_symbol() + 1 }\n";
    let extractions = vec![
        extract_file("src/alpha.rs", alpha),
        extract_file(
            "src/gamma.rs",
            &format!("pub fn gamma_symbol(x: i32) -> i32 {{ x * {value} }}\n"),
        ),
    ];
    let mut resolver = Resolver::new();
    resolver.index_extractions(&extractions);
    let resolution = resolver.resolve_all(&extractions).expect("resolve_all");
    let analysis = analyze(&extractions, &resolution);
    store
        .save_generation_with_opts(
            &extractions,
            &resolution,
            &analysis,
            GenerationWriteOpts {
                affected_paths: vec!["src/gamma.rs".to_string()],
                build_started: Some(std::time::Instant::now()),
                architecture: Some(crate::architecture::derive_generation_architecture(
                    0,
                    &extractions,
                    &resolution,
                    &analysis,
                )),
                ..GenerationWriteOpts::default()
            },
        )
        .expect("save edit")
}

fn corrupt_ask_segment(db_path: &Path) {
    let raw = Connection::open(db_path).expect("raw open");
    let corrupted = raw
        .execute(
            "UPDATE ask_fts_data SET block = X'DEADBEEFCAFEBABE'
              WHERE id = (SELECT id FROM ask_fts_data WHERE id > 10 LIMIT 1)",
            [],
        )
        .expect("corrupt segment block");
    assert_eq!(corrupted, 1);
}

/// `(damage reported, deep checks run)` for a fresh read-only process.
fn read_verdict(db_path: &Path) -> (bool, u64) {
    let reader = Store::open_read_only(db_path).expect("read-only open");
    let damage = reader.search_index_unreadable().expect("check");
    (damage.is_some(), reader.fts_deep_check_calls())
}

/// A build writes after its save: the prunes, the queue, the build time. The
/// stamp names the file's time, so it must be made after the last of them.
#[test]
fn the_stamp_survives_the_writes_a_build_makes_after_its_save() {
    let dir = TestTempDir::new("fts_wm_last");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let store = Store::open(&db_path).expect("open writer");
    let started = std::time::Instant::now();
    let generation = save_edit(&store, 3);
    store.prune_generations_except_latest(1).expect("prune");
    assert!(store.finalize_build_ms(generation, started).expect("close"));
    store.renew_fts_watermark().expect("renew");
    assert_eq!(
        store.fts_deep_check_calls(),
        0,
        "an index already verified is not walked again by the build"
    );
    drop(store);
    assert_eq!(read_verdict(&db_path), (false, 0));
}

/// A save appends to the index and does not read it, so damage it did not
/// touch must not come out stamped as verified.
#[test]
fn a_build_never_vouches_for_damage_that_was_there_before_it() {
    let dir = TestTempDir::new("fts_wm_prior_damage");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    corrupt_ask_segment(&db_path);
    let store = Store::open(&db_path).expect("open writer");
    let generation = save_edit(&store, 3);
    store
        .finalize_build_ms(generation, std::time::Instant::now())
        .expect("close");
    store.renew_fts_watermark().expect("renew");
    drop(store);
    let (damaged, deep_checks) = read_verdict(&db_path);
    assert!(
        damaged,
        "the damage was there before the build and is still there"
    );
    assert!(deep_checks >= 1);
}

/// Another connection's commit between the save and the last write is not this
/// build's to vouch for.
#[test]
fn a_foreign_commit_during_a_build_is_not_vouched_for() {
    let dir = TestTempDir::new("fts_wm_foreign");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let store = Store::open(&db_path).expect("open writer");
    let generation = save_edit(&store, 3);
    corrupt_ask_segment(&db_path);
    store
        .finalize_build_ms(generation, std::time::Instant::now())
        .expect("close");
    store.renew_fts_watermark().expect("renew");
    drop(store);
    assert!(read_verdict(&db_path).0);
}

/// A migration rewrites the file, so its stamp has to be made again, and only
/// over an index that was looked at: `ask_fts` is carried across unread.
#[test]
fn a_migrated_index_is_checked_and_then_stamped() {
    for damaged in [false, true] {
        let dir = TestTempDir::new("fts_wm_migrated");
        let (_repo, db_path, _) = build_sample_store(dir.path());
        Connection::open(&db_path)
            .expect("raw open")
            .execute_batch(crate::v45_shape::REDUCE_TO_V45)
            .expect("reduce to v45");
        if damaged {
            corrupt_ask_segment(&db_path);
        }
        drop(Store::open(&db_path).expect("migrate"));
        let (reported, deep_checks) = read_verdict(&db_path);
        assert_eq!(reported, damaged);
        assert_eq!(deep_checks == 0, !damaged, "damaged: {damaged}");
        let meta: i64 = Connection::open(&db_path)
            .expect("raw open")
            .query_row("SELECT COUNT(*) FROM generation_analysis_meta", [], |row| {
                row.get(0)
            })
            .expect("count");
        assert_eq!(meta == 0, !damaged, "a new stamp must not revive it");
    }
}

/// The first load sets the posting buffer once, in the index itself.
#[test]
fn a_first_load_leaves_each_index_its_posting_buffer() {
    let dir = TestTempDir::new("fts_wm_buffer");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let raw = Connection::open(&db_path).expect("raw open");
    for index in ["nodes_fts", "ask_fts", "ask_body_fts"] {
        let bytes: i64 = raw
            .query_row(
                &format!("SELECT v FROM {index}_config WHERE k = 'hashsize'"),
                [],
                |row| row.get(0),
            )
            .expect("the setting is stored");
        assert_eq!(bytes, 4 << 20, "{index}");
    }
}

/// The watermark takes the last commit from the `-wal` file, because `-shm`, where
/// SQLite publishes it, must not be opened. `wal_checkpoint(NOOP)` reports
/// SQLite's own number and is the oracle.
#[test]
fn the_last_commit_read_from_the_wal_is_the_one_sqlite_reports() {
    for page_size in [512, 4096, 16_384, 65_536] {
        let dir = TestTempDir::new("wal_last_commit");
        let db = dir.path().join("t.sqlite");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA page_size = {page_size}; PRAGMA journal_mode = WAL;
             PRAGMA wal_autocheckpoint = 0; CREATE TABLE t(x);"
        ))
        .unwrap();
        // A handle of its own: the last close of a WAL database deletes the WAL.
        let look = Connection::open(&db).unwrap();
        look.busy_timeout(std::time::Duration::ZERO).unwrap();
        let mut seen = Vec::new();
        let mut agree = |step: &str| {
            let sqlite: i64 = look
                .query_row("PRAGMA wal_checkpoint(NOOP)", [], |row| row.get(1))
                .unwrap();
            let read = |known| {
                super::integrity::StoreFileWalSnapshot::read(&look, &db, Some(known))
                    .unwrap()
                    .wal_mx_frame
            };
            let ours = read(0);
            assert_eq!(i64::from(ours), sqlite, "{step}, {page_size}-byte pages");
            assert_eq!(read(ours), ours, "{step}: from a position that is current");
            if let Some(&earlier) = seen.last() {
                if earlier != 0 && earlier < ours {
                    assert_eq!(read(earlier), ours, "{step}: from an earlier commit");
                }
            }
            assert_eq!(
                read(ours + 1),
                0,
                "{step}: a position past the end is not one"
            );
            seen.push(ours);
            ours
        };
        let fill = "INSERT INTO t SELECT randomblob(900) FROM
                    (WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<400)
                     SELECT i FROM n)";

        conn.execute_batch("INSERT INTO t VALUES (1)").unwrap();
        let first = agree("one small commit");
        conn.execute_batch(fill).unwrap();
        let committed = agree("a commit of many frames");
        assert!(committed > first);

        // A cache this small spills an open transaction's pages into the WAL.
        conn.execute_batch("PRAGMA cache_size = 5; BEGIN").unwrap();
        conn.execute_batch(fill).unwrap();
        assert_eq!(agree("an open transaction that spilled"), committed);
        conn.execute_batch("ROLLBACK").unwrap();
        assert_eq!(agree("after its rollback"), committed);
        conn.execute_batch("INSERT INTO t VALUES (2)").unwrap();
        assert!(agree("a commit over the rolled-back frames") > committed);

        // Fully checkpointed, the next write restarts the log at frame 1 with
        // new salts and leaves the old frames behind it in the file.
        let _: i64 = conn
            .query_row("PRAGMA wal_checkpoint(FULL)", [], |row| row.get(0))
            .unwrap();
        conn.execute_batch("INSERT INTO t VALUES (3)").unwrap();
        assert!(agree("a restarted log with old frames behind it") < committed);
    }
}

/// A connection to the store at `db_path`, and a reader that keeps the WAL from
/// being checkpointed: a watermark written now has to name a WAL position.
fn store_with_a_blocked_checkpoint(db_path: &Path) -> (Connection, Connection) {
    let writer = Connection::open(db_path).unwrap();
    writer.busy_timeout(std::time::Duration::ZERO).unwrap();
    writer
        .execute_batch(
            "PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE later(n); INSERT INTO later VALUES (0)",
        )
        .unwrap();
    let reader = Connection::open(db_path).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    let _: i64 = reader
        .query_row("SELECT n FROM later", [], |row| row.get(0))
        .unwrap();
    writer.execute("UPDATE later SET n = 1", []).unwrap();
    (writer, reader)
}

/// The last frame SQLite has published.
fn published_frame(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA wal_checkpoint(NOOP)", [], |row| row.get(1))
        .unwrap()
}

/// Append a transaction of `frames` frames the way a writer killed between
/// writing its commit frame and publishing it leaves one: this log's salts, and
/// a commit mark on the last frame.
fn leave_an_unpublished_commit(conn: &Connection, db_path: &Path, frames: u64) {
    use std::io::{Read, Seek, SeekFrom, Write};
    let page_size: u64 = conn
        .query_row("PRAGMA page_size", [], |row| row.get::<_, i64>(0))
        .unwrap() as u64;
    let end = published_frame(conn) as u64;
    let mut wal = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(crate::seed::sidecar(db_path, "-wal"))
        .unwrap();
    let mut log_header = [0u8; 32];
    wal.read_exact(&mut log_header).unwrap();
    for frame in 0..frames {
        let mut bytes = vec![0u8; 24 + page_size as usize];
        bytes[3] = 1;
        bytes[7] = u8::from(frame + 1 == frames);
        bytes[8..16].copy_from_slice(&log_header[16..24]);
        wal.seek(SeekFrom::Start(32 + (end + frame) * (24 + page_size)))
            .unwrap();
        wal.write_all(&bytes).unwrap();
    }
}

/// The prediction is then too high. Left in the store, it is met by a later
/// write, and an index changed by that write would pass as verified.
#[test]
fn a_position_that_was_never_confirmed_is_not_met_by_a_later_write() {
    let dir = TestTempDir::new("fts_wm_unpublished");
    let (_repo, db_path, gen_id) = build_sample_store(dir.path());
    let (writer, _reader) = store_with_a_blocked_checkpoint(&db_path);
    leave_an_unpublished_commit(&writer, &db_path, 3);
    let seen = data_version(&writer);
    Store::record_fts_watermark(
        &writer,
        Some(&db_path),
        gen_id,
        true,
        seen,
        StoredSummary::Keep,
    )
    .unwrap();
    let recorded_at = published_frame(&writer);
    for n in 2..10 {
        writer.execute("UPDATE later SET n = ?1", [n]).unwrap();
        assert!(
            !Store::fts_watermark_matches(&writer, Some(&db_path), gen_id, true).unwrap(),
            "recorded at frame {recorded_at}, and frame {} passes as verified",
            published_frame(&writer)
        );
    }
    assert!(
        published_frame(&writer) >= recorded_at + 8,
        "every write must move the log, or this test looks past the position"
    );
}

/// A writer killed before it could confirm its row, or to clear it, leaves the
/// row without its token in the sidecar.
#[test]
fn a_position_without_its_confirmation_is_refused() {
    let dir = TestTempDir::new("fts_wm_unconfirmed");
    let (_repo, db_path, gen_id) = build_sample_store(dir.path());
    let (writer, _reader) = store_with_a_blocked_checkpoint(&db_path);
    let seen = data_version(&writer);
    Store::record_fts_watermark(
        &writer,
        Some(&db_path),
        gen_id,
        true,
        seen,
        StoredSummary::Keep,
    )
    .unwrap();
    let matches = || Store::fts_watermark_matches(&writer, Some(&db_path), gen_id, true).unwrap();
    assert!(published_frame(&writer) > 0, "control: the WAL is in use");
    assert!(matches(), "control: a confirmed position is accepted");
    std::fs::remove_file(crate::seed::sidecar(&db_path, ".fts-watermark")).unwrap();
    assert!(!matches());
}

/// Commit a write that leaves the index alone, from a connection of its own.
fn foreign_unrelated_write(db_path: &Path) {
    let raw = Connection::open(db_path).expect("raw open");
    let moved = raw
        .execute("UPDATE pending_state SET revision = revision + 1", [])
        .expect("unrelated write");
    assert_eq!(moved, 1, "the write must commit a row, or nothing moved");
}

/// Take the last symbol out of the index and leave the rest readable. The first
/// symbol is the one `status` probes for by name, so losing the last is what only
/// a count can see.
const LOSE_THE_LAST_SYMBOL: &str =
    "DELETE FROM nodes_fts WHERE rowid = (SELECT MAX(rowid) FROM nodes_fts)";

fn foreign_partial_loss(db_path: &Path) {
    let raw = Connection::open(db_path).expect("raw open");
    let lost = raw.execute(LOSE_THE_LAST_SYMBOL, []).expect("partial loss");
    assert_eq!(lost, 1, "one symbol must leave the index");
}

/// Why `status` calls the store degraded, if it calls its index damaged.
fn degraded(store: &Store, db_path: &Path) -> Option<String> {
    let status = store.status(&db_path.to_string_lossy()).expect("status");
    status
        .search_index_damaged
        .then(|| status.degraded_reason.expect("damage carries its reason"))
}

/// The reason of a partial loss: the index, how much of it, and the remedy.
fn names_a_partial_loss(reason: Option<&str>) -> bool {
    reason.is_some_and(|reason| {
        reason.contains("full-text index reaches") && reason.contains("devmap repair --fts")
    })
}

/// A long-lived handle (`devmap serve`) counted the index once per generation, so
/// a loss another process caused after that count was reported healthy, and the
/// healthy answer was then stamped into the store for every later process.
#[test]
fn a_partial_loss_by_another_process_is_reported_by_a_handle_that_had_counted() {
    let dir = TestTempDir::new("fts_wm_long_lived");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let daemon = Store::open(&db_path).expect("open daemon");
    foreign_unrelated_write(&db_path);
    assert_eq!(degraded(&daemon, &db_path), None, "control: still whole");

    foreign_partial_loss(&db_path);
    let same_handle = [degraded(&daemon, &db_path), degraded(&daemon, &db_path)];
    let fresh = degraded(&Store::open(&db_path).expect("open fresh"), &db_path);
    let read_only = degraded(
        &Store::open_read_only(&db_path).expect("open read-only"),
        &db_path,
    );
    for (who, reason) in [
        ("the same handle", &same_handle[0]),
        ("the same handle again", &same_handle[1]),
        ("a fresh handle", &fresh),
        ("a fresh read-only handle", &read_only),
    ] {
        assert!(
            names_a_partial_loss(reason.as_deref()),
            "{who} said {reason:?}; all four: {same_handle:?} {fresh:?} {read_only:?}"
        );
    }
}

/// The same through `search_index_damage`, which `build` asks and which stamps
/// through `vouch_for_fts`.
#[test]
fn a_partial_loss_by_another_process_is_reported_by_the_build_probe() {
    let dir = TestTempDir::new("fts_wm_long_lived_build");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let store = Store::open(&db_path).expect("open");
    foreign_unrelated_write(&db_path);
    assert_eq!(store.search_index_damage().expect("check"), None);
    foreign_partial_loss(&db_path);
    let same_handle = store.search_index_damage().expect("check");
    let fresh = degraded(&Store::open(&db_path).expect("open fresh"), &db_path);
    assert!(
        names_a_partial_loss(same_handle.as_deref()) && names_a_partial_loss(fresh.as_deref()),
        "same handle: {same_handle:?}; fresh: {fresh:?}"
    );
}

/// A reader cannot stamp the store, so it is the handle that lives off its memo.
#[test]
fn a_read_only_handle_reports_a_loss_that_follows_its_count() {
    let dir = TestTempDir::new("fts_wm_long_lived_ro");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    foreign_unrelated_write(&db_path);
    let reader = Store::open_read_only(&db_path).expect("open read-only");
    assert_eq!(degraded(&reader, &db_path), None, "control: still whole");
    foreign_partial_loss(&db_path);
    let reason = degraded(&reader, &db_path);
    assert!(names_a_partial_loss(reason.as_deref()), "{reason:?}");
}

/// `data_version` does not move for a connection's own commits.
#[test]
fn a_loss_through_the_handle_itself_is_reported() {
    let dir = TestTempDir::new("fts_wm_own_write");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let store = Store::open(&db_path).expect("open");
    foreign_unrelated_write(&db_path);
    assert_eq!(degraded(&store, &db_path), None, "control: still whole");
    let lost = lock_conn(&store.conn)
        .expect("connection")
        .execute(LOSE_THE_LAST_SYMBOL, [])
        .expect("partial loss");
    assert_eq!(lost, 1);
    let reason = degraded(&store, &db_path);
    assert!(names_a_partial_loss(reason.as_deref()), "{reason:?}");
}

/// An in-memory store has no file to stamp, so its memo is all it has.
#[test]
fn a_loss_in_a_store_without_a_file_is_reported() {
    let store = Store::open_in_memory().expect("open");
    save_edit(&store, 2);
    let damage = |store: &Store| store.search_index_damage().expect("check");
    assert_eq!(damage(&store), None, "control: whole");
    lock_conn(&store.conn)
        .expect("connection")
        .execute(LOSE_THE_LAST_SYMBOL, [])
        .expect("partial loss");
    let reason = damage(&store);
    assert!(names_a_partial_loss(reason.as_deref()), "{reason:?}");
}

thread_local! {
    static LOSE_DURING_CHECK: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

fn lose_a_symbol_once() {
    if let Some(db_path) = LOSE_DURING_CHECK.with(|slot| slot.borrow_mut().take()) {
        foreign_partial_loss(&db_path);
    }
}

/// The check reads one snapshot and the stamp names the file as it is afterwards.
/// A commit between the two was never looked at.
#[test]
fn a_loss_committed_during_the_check_is_not_stamped_as_verified() {
    struct ClearHook;
    impl Drop for ClearHook {
        fn drop(&mut self) {
            set_generation_read_pause(None);
        }
    }
    let dir = TestTempDir::new("fts_wm_during");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let daemon = Store::open(&db_path).expect("open daemon");
    foreign_unrelated_write(&db_path);
    LOSE_DURING_CHECK.with(|slot| *slot.borrow_mut() = Some(db_path.clone()));
    let _clear = ClearHook;
    set_generation_read_pause(Some(lose_a_symbol_once));
    assert_eq!(
        degraded(&daemon, &db_path),
        None,
        "control: the snapshot this status answered from was whole"
    );
    set_generation_read_pause(None);
    assert!(
        LOSE_DURING_CHECK.with(|slot| slot.borrow().is_none()),
        "control: the loss was committed while status ran"
    );
    let fresh = degraded(&Store::open(&db_path).expect("open fresh"), &db_path);
    let same_handle = degraded(&daemon, &db_path);
    assert!(
        names_a_partial_loss(fresh.as_deref()) && names_a_partial_loss(same_handle.as_deref()),
        "fresh: {fresh:?}; same handle: {same_handle:?}"
    );
}

/// The analysis verdict is health too, and `store_health` reads it afresh after
/// another connection's commit: the two must not disagree.
#[test]
fn an_analysis_verdict_rewritten_by_another_connection_is_read_again() {
    let dir = TestTempDir::new("fts_wm_analysis_verdict");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let daemon = Store::open(&db_path).expect("open daemon");
    let verdict = || daemon.latest_analysis_status().expect("read");
    assert!(
        matches!(verdict(), Some(AnalysisStatus::Ok)),
        "control: a complete analysis"
    );
    let changed = Connection::open(&db_path)
        .expect("raw open")
        .execute(
            "UPDATE generations SET analysis_json =
                 json_set(analysis_json, '$.status', json('{\"Partial\":{\"reason\":\"cut\"}}'))",
            [],
        )
        .expect("rewrite the verdict");
    assert_eq!(changed, 1);
    let after = verdict();
    assert!(
        matches!(after, Some(AnalysisStatus::Partial { .. })),
        "{after:?}"
    );
}

/// How many times `ask` counted the whole generation through the index.
fn counts_during(ask: impl FnOnce()) -> usize {
    use super::generation::FTS_REACHABLE_COUNTS;
    let before = FTS_REACHABLE_COUNTS.with(std::cell::Cell::get);
    ask();
    FTS_REACHABLE_COUNTS.with(std::cell::Cell::get) - before
}

/// `status` is polled. A store nobody has written is counted once: a handle that
/// can stamp it reads its own stamp afterwards, and one that cannot holds the
/// count until the store or the clock ends it.
#[test]
fn an_unchanged_store_is_counted_once() {
    struct ResetClock;
    impl Drop for ResetClock {
        fn drop(&mut self) {
            MEMO_CLOCK_SKEW.with(|skew| skew.set(std::time::Duration::ZERO));
        }
    }
    let _reset = ResetClock;
    let dir = TestTempDir::new("fts_wm_counted_once");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let poll = |store: &Store| {
        for _ in 0..5 {
            assert_eq!(degraded(store, &db_path), None);
        }
    };

    foreign_unrelated_write(&db_path);
    let reader = Store::open_read_only(&db_path).expect("open read-only");
    assert_eq!(counts_during(|| poll(&reader)), 1, "a reader");
    assert_eq!(counts_during(|| poll(&reader)), 0, "a reader, polled again");
    foreign_unrelated_write(&db_path);
    assert_eq!(counts_during(|| poll(&reader)), 1, "after a commit");
    MEMO_CLOCK_SKEW.with(|skew| skew.set(GENERATION_CHECK_MAX_AGE));
    assert_eq!(counts_during(|| poll(&reader)), 1, "past the age bound");
    MEMO_CLOCK_SKEW.with(|skew| skew.set(std::time::Duration::ZERO));

    let writer = Store::open(&db_path).expect("open writer");
    let deep_before = writer.fts_deep_check_calls();
    assert_eq!(counts_during(|| poll(&writer)), 1, "a writer");
    assert_eq!(writer.fts_deep_check_calls() - deep_before, 1);
    assert_eq!(counts_during(|| poll(&reader)), 0, "a reader of its stamp");
    assert_eq!(counts_during(|| poll(&writer)), 0, "a writer, polled again");

    let memory = Store::open_in_memory().expect("open");
    save_edit(&memory, 2);
    let ask = || {
        for _ in 0..5 {
            assert_eq!(memory.search_index_damage().expect("check"), None);
        }
    };
    assert_eq!(counts_during(ask), 1, "a store without a file");
}

/// A stamp may only cover what was read, in each of the three ways it is written:
/// over an emptied WAL, over a WAL a reader keeps, and in a rollback journal.
#[test]
fn a_stamp_is_refused_once_another_connection_has_committed() {
    for mode in ["wal", "wal held by a reader", "delete"] {
        let dir = TestTempDir::new("fts_wm_seen");
        let (_repo, db_path, gen_id) = build_sample_store(dir.path());
        let writer = Connection::open(&db_path).expect("raw open");
        writer.busy_timeout(std::time::Duration::ZERO).unwrap();
        if mode == "delete" {
            let now: String = writer
                .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
                .expect("leave WAL");
            assert_eq!(now, "delete");
        }
        let _reader = (mode == "wal held by a reader").then(|| {
            foreign_unrelated_write(&db_path);
            let reader = Connection::open(&db_path).expect("raw open");
            reader.execute_batch("BEGIN").unwrap();
            let _: i64 = reader
                .query_row("SELECT COUNT(*) FROM generations", [], |row| row.get(0))
                .unwrap();
            foreign_unrelated_write(&db_path);
            reader
        });
        let stamp = |seen| {
            Store::record_fts_watermark(
                &writer,
                Some(&db_path),
                gen_id,
                true,
                seen,
                StoredSummary::Keep,
            )
            .unwrap();
            Store::fts_watermark_matches(&writer, Some(&db_path), gen_id, true).unwrap()
        };
        let seen = data_version(&writer);
        assert!(stamp(seen), "{mode}: control: nothing else committed");
        assert_eq!(
            data_version(&writer),
            seen,
            "{mode}: control: stamping is not another connection's commit"
        );
        foreign_partial_loss(&db_path);
        let bystander = Connection::open(&db_path).expect("raw open");
        let on_disk = || {
            let token: i64 = bystander
                .query_row(
                    "SELECT watermark_token FROM fts_integrity_watermark",
                    [],
                    |row| row.get(0),
                )
                .expect("the stamp that stood");
            let sidecar = std::fs::read(crate::seed::sidecar(&db_path, ".fts-watermark"));
            (token, sidecar.expect("sidecar"), data_version(&bystander))
        };
        let before = on_disk();
        assert!(!stamp(seen), "{mode}: the loss was never looked at");
        assert_eq!(on_disk(), before, "{mode}: a refused stamp writes nothing");
    }
}

/// The remedy the reason names works on the handle that reported the loss, and
/// the handle notices a loss that follows the repair.
#[test]
fn a_repair_clears_the_loss_and_does_not_hide_the_next_one() {
    let dir = TestTempDir::new("fts_wm_repair");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let daemon = Store::open(&db_path).expect("open daemon");
    for round in 0..2 {
        foreign_partial_loss(&db_path);
        let reason = degraded(&daemon, &db_path);
        assert!(
            names_a_partial_loss(reason.as_deref()),
            "{round}: {reason:?}"
        );
        daemon.repair_fts().expect("repair");
        assert_eq!(
            deep_checks_for_a_reader(&db_path),
            0,
            "{round}: a repair stamps the index it rebuilt"
        );
        assert_eq!(degraded(&daemon, &db_path), None, "{round}");
    }
}

/// A handle that can stamp counts for itself, whatever count it might be holding:
/// a stamp written from a held one would outlive the handle.
#[test]
fn a_held_count_is_never_what_a_stamp_is_written_from() {
    let dir = TestTempDir::new("fts_wm_held_count");
    let (_repo, db_path, gen_id) = build_sample_store(dir.path());
    let store = Store::open(&db_path).expect("open");
    {
        let conn = lock_conn(&store.conn).expect("connection");
        let symbols: i64 = conn
            .query_row("SELECT COUNT(*) FROM nodes_fts", [], |row| row.get(0))
            .expect("count");
        conn.execute(LOSE_THE_LAST_SYMBOL, [])
            .expect("partial loss");
        let stamp = Store::connection_stamp(&conn).expect("stamp");
        let whole = usize::try_from(symbols).expect("count");
        *store.fts_reachable.lock().expect("memo") = Some(Keyed::new(gen_id, stamp, whole));
    }
    let reason = degraded(&store, &db_path);
    assert!(names_a_partial_loss(reason.as_deref()), "{reason:?}");
    let conn = lock_conn(&store.conn).expect("connection");
    assert!(!Store::fts_watermark_matches(&conn, Some(&db_path), gen_id, true).expect("read"));
}

/// The analysis verdict sits in a document of megabytes, so an unchanged store is
/// not asked for it twice.
#[test]
fn an_unchanged_analysis_verdict_is_answered_from_memory() {
    let store = Store::open_in_memory().expect("open");
    save_edit(&store, 2);
    let ask = || {
        let (verdict, statements) = count_sql_statements(|| store.latest_analysis_status());
        assert!(matches!(verdict.expect("read"), Some(AnalysisStatus::Ok)));
        statements
    };
    let (first, second) = (ask(), ask());
    assert!(second > 0, "control: statements are counted");
    assert!(second < first, "first {first}, second {second}");
}

thread_local! {
    static DURING_CHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Ask `store` for its status, and run `act` once in the middle of it: after the
/// snapshot it answers from is fixed, before it stamps.
fn status_interrupted_by(store: &Store, db_path: &Path, act: impl FnOnce() + 'static) {
    struct ClearHook;
    impl Drop for ClearHook {
        fn drop(&mut self) {
            set_generation_read_pause(None);
            DURING_CHECK.with(|slot| slot.borrow_mut().take());
        }
    }
    fn act_once() {
        if let Some(act) = DURING_CHECK.with(|slot| slot.borrow_mut().take()) {
            act();
        }
    }
    DURING_CHECK.with(|slot| *slot.borrow_mut() = Some(Box::new(act)));
    let _clear = ClearHook;
    set_generation_read_pause(Some(act_once));
    assert_eq!(degraded(store, db_path), None, "control: a whole index");
    assert!(
        DURING_CHECK.with(|slot| slot.borrow().is_none()),
        "control: the interruption ran"
    );
}

/// Deep checks a fresh read-only process needs for one `status`.
fn deep_checks_for_a_reader(db_path: &Path) -> u64 {
    let reader = Store::open_read_only(db_path).expect("open read-only");
    assert_eq!(degraded(&reader, db_path), None);
    reader.fts_deep_check_calls()
}

/// Two handles that check at once: the one that comes second has nothing to add,
/// and must not take the first one's stamp away.
#[test]
fn a_refused_stamp_leaves_the_stamp_of_another_handle() {
    let dir = TestTempDir::new("fts_wm_two_handles");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let first = Store::open(&db_path).expect("open");
    foreign_unrelated_write(&db_path);
    let path = db_path.clone();
    status_interrupted_by(&first, &db_path, move || {
        let second = Store::open(&path).expect("open second");
        assert_eq!(degraded(&second, &path), None);
        assert_eq!(second.fts_deep_check_calls(), 1, "control: it had to check");
    });
    assert_eq!(deep_checks_for_a_reader(&db_path), 0);
    assert_eq!(degraded(&first, &db_path), None);
    assert_eq!(
        first.fts_deep_check_calls(),
        1,
        "the refused handle reads the stamp that stands"
    );
}

/// The summary row is trusted only under a stamp, so a handle that may not stamp
/// may not drop the row either: that is a commit, and it ends the stamp.
#[test]
fn a_refused_stamp_leaves_the_analysis_summary_of_a_build() {
    let dir = TestTempDir::new("fts_wm_refused_meta");
    let (_repo, db_path, gen_id) = build_sample_store(dir.path());
    let daemon = Store::open(&db_path).expect("open");
    foreign_unrelated_write(&db_path);
    let path = db_path.clone();
    status_interrupted_by(&daemon, &db_path, move || {
        // What a no-op build leaves: its stamp, over a summary it knows is current.
        let build = Connection::open(&path).expect("raw open");
        Store::record_fts_watermark(
            &build,
            Some(&path),
            gen_id,
            true,
            data_version(&build),
            StoredSummary::Keep,
        )
        .expect("stamp");
    });
    let summaries: i64 = Connection::open(&db_path)
        .expect("raw open")
        .query_row("SELECT COUNT(*) FROM generation_analysis_meta", [], |row| {
            row.get(0)
        })
        .expect("count");
    assert_eq!((summaries, deep_checks_for_a_reader(&db_path)), (1, 0));
}

/// Polling handles settle: whoever stamps first is the one the rest read.
#[test]
fn handles_polled_in_lockstep_check_an_unchanged_store_once() {
    let dir = TestTempDir::new("fts_wm_lockstep");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    foreign_unrelated_write(&db_path);
    let handles = [(); 3].map(|()| Store::open(&db_path).expect("open"));
    let round = std::sync::Barrier::new(handles.len());
    std::thread::scope(|scope| {
        for store in &handles {
            let (round, db_path) = (&round, &db_path);
            scope.spawn(move || {
                for _ in 0..10 {
                    round.wait();
                    let status = store.status(&db_path.to_string_lossy()).expect("status");
                    assert!(!status.search_index_damaged);
                }
            });
        }
    });
    let checks = handles.each_ref().map(Store::fts_deep_check_calls);
    assert!(checks.iter().all(|&calls| calls <= 1), "{checks:?}");
}

/// The daemon queues an edit and then asks for the verdict, on every drain. Its
/// own queue writes say nothing about a verdict no store method rewrites.
#[test]
fn a_handles_own_queue_writes_do_not_reread_the_analysis_verdict() {
    let dir = TestTempDir::new("fts_wm_verdict_drain");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let daemon = Store::open(&db_path).expect("open");
    let ask = || {
        let (verdict, statements) = count_sql_statements(|| daemon.latest_analysis_status());
        assert!(matches!(verdict.expect("read"), Some(AnalysisStatus::Ok)));
        statements
    };
    let (cold, warm) = (ask(), ask());
    assert!(warm < cold, "control: cold {cold}, warm {warm}");
    daemon
        .enqueue_pending_paths(&["src/alpha.rs".to_string()])
        .expect("queue an edit");
    assert_eq!(ask(), warm, "cold {cold}");
    foreign_unrelated_write(&db_path);
    assert!(
        ask() > warm,
        "control: another connection's commit is looked into"
    );
}

type AtStep = (StampStep, Box<dyn FnOnce()>);

thread_local! {
    static AT_STEP: std::cell::RefCell<Option<AtStep>> = const { std::cell::RefCell::new(None) };
}

/// Run `ask`, and `act` once in the middle of the stamp it makes, at `step`.
fn stamp_interrupted_by<T>(
    step: StampStep,
    act: impl FnOnce() + 'static,
    ask: impl FnOnce() -> T,
) -> T {
    struct ClearHook;
    impl Drop for ClearHook {
        fn drop(&mut self) {
            STAMP_INTERLEAVE.with(|slot| slot.set(None));
            AT_STEP.with(|slot| slot.borrow_mut().take());
        }
    }
    fn act_once(reached: StampStep) {
        let act = AT_STEP.with(|slot| {
            let mut slot = slot.borrow_mut();
            slot.take_if(|(step, _)| *step == reached)
        });
        if let Some((_, act)) = act {
            act();
        }
    }
    AT_STEP.with(|slot| *slot.borrow_mut() = Some((step, Box::new(act))));
    let _clear = ClearHook;
    STAMP_INTERLEAVE.with(|slot| slot.set(Some(act_once)));
    let answer = ask();
    assert!(
        AT_STEP.with(|slot| slot.borrow().is_none()),
        "control: the stamp reached {step:?}"
    );
    answer
}

/// Every route to a stamp hands on the `data_version` its check was made at. One
/// that asked again just before stamping would vouch for this loss.
#[test]
fn a_loss_between_the_check_and_the_stamp_is_never_vouched_for() {
    type Route = (&'static str, fn(&Store));
    let routes: [Route; 5] = [
        ("status", |store| {
            store.status("index.sqlite").expect("status");
        }),
        ("the build probe", |store| {
            assert_eq!(store.search_index_damage().expect("check"), None);
        }),
        ("a save", |store| {
            save_edit(store, 7);
        }),
        ("a repair", |store| store.repair_fts().expect("repair")),
        ("a migration", |store| {
            store.vouch_for_a_migrated_index().expect("vouch");
        }),
    ];
    for (route, ask) in routes {
        let dir = TestTempDir::new("fts_wm_between");
        let (_repo, db_path, _) = build_sample_store(dir.path());
        let store = Store::open(&db_path).expect("open");
        foreign_unrelated_write(&db_path);
        let path = db_path.clone();
        stamp_interrupted_by(
            StampStep::Checked,
            move || foreign_partial_loss(&path),
            || ask(&store),
        );
        let fresh = degraded(
            &Store::open_read_only(&db_path).expect("open fresh"),
            &db_path,
        );
        // The handle would carry what it wrongly learnt into its next stamp.
        store.renew_fts_watermark().expect("renew");
        let renewed = degraded(
            &Store::open_read_only(&db_path).expect("open fresh"),
            &db_path,
        );
        assert!(
            names_a_partial_loss(fresh.as_deref()) && names_a_partial_loss(renewed.as_deref()),
            "{route}: fresh: {fresh:?}; after a renewal: {renewed:?}"
        );
    }
}

/// A commit that follows the row ends the stamp, and only this handle's row goes.
#[test]
fn a_commit_that_follows_the_row_decides_who_stamped() {
    let row = |db_path: &Path| -> i64 {
        Connection::open(db_path)
            .expect("raw open")
            .query_row("SELECT COUNT(*) FROM fts_integrity_watermark", [], |row| {
                row.get(0)
            })
            .expect("count")
    };
    let dir = TestTempDir::new("fts_wm_row_loss");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let store = Store::open(&db_path).expect("open");
    foreign_unrelated_write(&db_path);
    let path = db_path.clone();
    stamp_interrupted_by(
        StampStep::RowWritten,
        move || foreign_partial_loss(&path),
        || assert_eq!(degraded(&store, &db_path), None, "control: it was whole"),
    );
    assert_eq!(row(&db_path), 0, "a row nothing confirmed is taken back");
    let reason = degraded(&store, &db_path);
    assert!(names_a_partial_loss(reason.as_deref()), "{reason:?}");

    let dir = TestTempDir::new("fts_wm_row_stamp");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    let store = Store::open(&db_path).expect("open");
    foreign_unrelated_write(&db_path);
    let path = db_path.clone();
    stamp_interrupted_by(
        StampStep::RowWritten,
        move || {
            let other = Store::open(&path).expect("open other");
            assert_eq!(degraded(&other, &path), None);
        },
        || assert_eq!(degraded(&store, &db_path), None),
    );
    assert_eq!(
        deep_checks_for_a_reader(&db_path),
        0,
        "the later stamp stands"
    );
}

/// A repair rebuilds the index and has not looked at the analysis, so its stamp
/// may not make readers trust a summary that no longer matches the document.
#[test]
fn a_repair_does_not_vouch_for_the_analysis_summary() {
    let dir = TestTempDir::new("fts_wm_repair_summary");
    let (_repo, db_path, _) = build_sample_store(dir.path());
    Connection::open(&db_path)
        .expect("raw open")
        .execute(
            "UPDATE generations SET analysis_json =
                 json_set(analysis_json, '$.status', json('{\"Partial\":{\"reason\":\"cut\"}}'))",
            [],
        )
        .expect("rewrite the verdict");
    Store::open(&db_path)
        .expect("open")
        .repair_fts()
        .expect("repair");
    let verdict = Store::open_read_only(&db_path)
        .expect("open fresh")
        .latest_analysis_status()
        .expect("read");
    assert!(
        matches!(verdict, Some(AnalysisStatus::Partial { .. })),
        "{verdict:?}"
    );
}
