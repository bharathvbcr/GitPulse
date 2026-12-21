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
