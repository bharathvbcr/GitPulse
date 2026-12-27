use super::*;
use crate::schema::MIN_READER_SCHEMA_VERSION;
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
fn min_reader_schema_version_stays_at_30() {
    assert_eq!(MIN_READER_SCHEMA_VERSION, 30);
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
        Store::record_fts_watermark(&raw, Some(&db_path), gen_id, true)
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
            .execute_batch(crate::v45_shape::REDUCE_V47_TO_V45)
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
    Store::record_fts_watermark(&writer, Some(&db_path), gen_id, true).unwrap();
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
    Store::record_fts_watermark(&writer, Some(&db_path), gen_id, true).unwrap();
    let matches = || Store::fts_watermark_matches(&writer, Some(&db_path), gen_id, true).unwrap();
    assert!(published_frame(&writer) > 0, "control: the WAL is in use");
    assert!(matches(), "control: a confirmed position is accepted");
    std::fs::remove_file(crate::seed::sidecar(&db_path, ".fts-watermark")).unwrap();
    assert!(!matches());
}
