use super::*;
#[cfg(feature = "parse")]
use crate::v45_shape;

use crate::schema::declared_index_names;
use rusqlite::params;

fn scratch(label: &str) -> std::path::PathBuf {
    crate::testdir::create(label)
}

/// The reclaim cap is a byte budget, so it means the same at any page size.
///
/// It was `65_536` pages, calibrated when every store had 4 KiB pages. The
/// doc on the constant says the bound exists because incremental vacuum
/// costs time proportional to the pages it moves — and pages are not a
/// fixed amount of work once two page sizes are in play. Left in pages, the
/// same constant licensed 256 MiB of moving on a 4 KiB store and 1 GiB on a
/// 16 KiB one: a time bound that quietly quadrupled.
///
/// 4 KiB reproducing the original 65,536 is the part that pins the budget
/// was carried over rather than re-guessed.
#[test]
fn the_reclaim_cap_is_the_same_budget_at_every_page_size() {
    assert_eq!(
        Store::incremental_vacuum_max_pages(4096),
        65_536,
        "the original calibration, restated in bytes, must come back unchanged"
    );
    assert_eq!(Store::incremental_vacuum_max_pages(16384), 16_384);
    assert_eq!(Store::incremental_vacuum_max_pages(8192), 32_768);
    for page in [4096, 8192, 16384, 32768, 65536] {
        assert_eq!(
            Store::incremental_vacuum_max_pages(page) * page,
            Store::INCREMENTAL_VACUUM_MAX_BYTES,
            "every page size must reclaim the same number of bytes per pass"
        );
    }
}

/// A new store is created with 16 KiB pages.
///
/// The pragma is silently ignored on a database that already has tables, so
/// "it is in `configure_connection`" is not evidence that it took. This
/// reads the page size back off a store the code actually created.
#[test]
fn a_new_store_is_created_with_the_configured_page_size() {
    let dir = scratch("pagesize");
    let store = Store::open(dir.join("devmap.sqlite")).expect("store");
    let size: i64 = lock_conn(&store.conn)
        .expect("connection")
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .expect("page_size");
    assert_eq!(
        size, 16384,
        "a store created by this code should use the configured page size"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `repair --page-size` converts a store the daemon never will.
///
/// The three things that make it safe are asserted together, because any
/// one of them alone would pass on a broken conversion: the page size
/// actually moved, the database came back to WAL (left in DELETE it still
/// works, but every reader blocks behind every writer — a cliff nobody
/// would attribute to a repair), and the rows survived the rewrite.
///
/// The second call pins idempotence and that "already correct" is reported
/// as `converted: false` rather than inferred from `before == after`.
#[test]
fn converting_an_existing_store_moves_it_to_the_current_page_size() {
    let dir = scratch("pagesize-convert");
    let path = dir.join("devmap.sqlite");
    {
        let conn = Connection::open(&path).expect("seed connection");
        conn.pragma_update(None, "page_size", 4096).expect("4 KiB");
        conn.execute_batch("CREATE TABLE seed (x INTEGER); DROP TABLE seed;")
            .expect("fix the page size into the file header");
    }
    let store = Store::open(&path).expect("store");
    {
        let conn = lock_conn(&store.conn).expect("connection");
        conn.execute("INSERT INTO paths (path) VALUES ('survives.py')", [])
            .expect("a row to carry across the rewrite");
    }

    let outcome = store.convert_page_size().expect("conversion");
    assert_eq!(outcome.before, 4096);
    assert_eq!(outcome.after, Store::PAGE_SIZE);
    assert!(outcome.converted, "a 4 KiB store must report as converted");

    let conn = lock_conn(&store.conn).expect("connection");
    let size: i64 = conn
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .expect("page_size");
    assert_eq!(size, Store::PAGE_SIZE);
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(
        mode.to_lowercase(),
        "wal",
        "the rewrite must leave the database back in WAL"
    );
    let kept: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM paths WHERE path = 'survives.py'",
            [],
            |row| row.get(0),
        )
        .expect("row");
    assert_eq!(kept, 1, "the rewrite must not lose rows");
    drop(conn);

    let again = store.convert_page_size().expect("second conversion");
    assert_eq!(again.after, Store::PAGE_SIZE);
    assert!(
        !again.converted,
        "a store already at the target reports converted=false, not a second rewrite"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store written with the old 4 KiB pages still opens, and stays 4 KiB.
///
/// Page size is fixed when a database first gets content, so every store
/// already on disk is 4 KiB and cannot be changed by a pragma. Raising the
/// default is only safe if those stores keep working untouched — the same
/// conversion path `auto_vacuum` already depends on. This creates a 4 KiB
/// file, opens it with the current code, and writes through it.
#[test]
fn an_existing_small_page_store_opens_and_reads() {
    let dir = scratch("pagesize-legacy");
    let path = dir.join("devmap.sqlite");
    {
        let conn = Connection::open(&path).expect("seed connection");
        conn.pragma_update(None, "page_size", 4096).expect("4 KiB");
        conn.execute_batch("CREATE TABLE seed (x INTEGER); DROP TABLE seed;")
            .expect("fix the page size into the file header");
    }

    let store = Store::open(&path).expect("an existing 4 KiB store must still open");
    let size: i64 = lock_conn(&store.conn)
        .expect("connection")
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .expect("page_size");
    assert_eq!(
        size, 4096,
        "an existing store keeps its page size; the pragma is accepted and ignored"
    );
    // Not merely openable: usable. A schema that migrated onto the smaller
    // page is what the next build writes into.
    assert!(
        store.latest_generation_id().expect("query").is_none(),
        "a freshly migrated store has no generation yet"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// S-8: the gate must not drift behind the schema it asserts.
///
/// `REQUIRED_SCHEMA` is hand-written and the schema is not, so the only
/// thing keeping them in step is this test. It fails the moment a
/// migration adds a column the gate does not name — which is exactly how
/// `grammar_version`, `analyzer_version`, `classification` and `receiver`
/// came to be missing, leaving a store that opened clean and failed at its
/// first write.
#[test]
fn the_schema_gate_names_every_column_the_current_schema_creates() {
    let store = Store::open_in_memory().expect("store");
    let conn = lock_conn(&store.conn).expect("connection");
    for (table, required) in REQUIRED_SCHEMA {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info(\"{table}\")"))
            .expect("table_info");
        let actual: Vec<String> = stmt
            .query_map([], |row| row.get(1))
            .expect("columns")
            .collect::<Result<_>>()
            .expect("columns");
        assert!(
            !actual.is_empty(),
            "{table} is required by the gate but a freshly created store does not have it"
        );
        for column in actual {
            assert!(
                required.contains(&column.as_str()),
                "{table}.{column} exists in the current schema but the gate does not \
                     require it; a store missing that column would open clean and fail at \
                     the first write instead of at the gate"
            );
        }
    }
}

/// S-8, the other direction: the gate must name every relation, not just
/// every column of the relations it happens to name.
///
/// `the_schema_gate_names_every_column_the_current_schema_creates` iterates
/// `REQUIRED_SCHEMA` and checks that every *actual* column of each listed
/// table is required — so a table missing from the list is invisible to it
/// by construction, and `file_payloads` and `generation_file_rows` were
/// both missing from v17 onward. They passed only transitively, through the
/// `generation_files` view that joins them.
#[test]
fn the_schema_gate_names_every_relation_the_current_schema_creates() {
    let store = Store::open_in_memory().expect("store");
    let conn = lock_conn(&store.conn).expect("connection");
    let required: std::collections::BTreeSet<&str> =
        REQUIRED_SCHEMA.iter().map(|(table, _)| *table).collect();
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master
                  WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%'
                  ORDER BY name",
        )
        .expect("sqlite_master");
    let actual: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .expect("relations")
        .collect::<Result<_>>()
        .expect("relations");
    let missing: Vec<&String> = actual
        .iter()
        // FTS5 owns shadow tables beneath `nodes_fts`, `ask_fts`, and `ask_body_fts`;
        // their existence follows from the virtual tables and is not this schema's to declare.
        .filter(|name| !name.starts_with("nodes_fts_") || *name == "nodes_fts_map")
        .filter(|name| !name.starts_with("ask_fts_"))
        .filter(|name| !name.starts_with("ask_body_fts_"))
        .filter(|name| !required.contains(name.as_str()))
        // Named, with the reason, beside REQUIRED_SCHEMA — never silently.
        .filter(|name| !crate::db::OPTIONAL_RELATIONS.contains(&name.as_str()))
        .collect();
    for optional in crate::db::OPTIONAL_RELATIONS {
        assert!(
            actual.iter().any(|name| name == optional),
            "{optional} is listed optional but the current schema does not create it; \
             a stale exemption hides nothing until it hides something"
        );
        assert!(
            !required.contains(optional),
            "{optional} cannot be both required and optional"
        );
    }
    assert!(
        missing.is_empty(),
        "{missing:?} exist in the current schema but the gate does not require them; \
             a store missing one would open clean and fail at the first write"
    );
}

/// A scanner that silently found nothing would make
/// `validate_schema`'s index check vacuous — the same "passes for the wrong
/// reason" failure the whole review turns on.
#[test]
fn the_index_gate_reads_every_index_the_schema_creates() {
    let store = Store::open_in_memory().expect("store");
    let conn = lock_conn(&store.conn).expect("connection");
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master
                  WHERE type = 'index' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .expect("indexes");
    let built: std::collections::BTreeSet<String> = stmt
        .query_map([], |row| row.get(0))
        .expect("index names")
        .collect::<Result<_>>()
        .expect("index names");
    let declared: std::collections::BTreeSet<String> = declared_index_names().into_iter().collect();
    assert!(
        !declared.is_empty(),
        "the DDL scan found no indexes at all; the gate would pass vacuously"
    );
    assert_eq!(
        declared, built,
        "the index names parsed out of the schema DDL disagree with the indexes \
             a fresh store actually has"
    );
}

#[test]
fn store_connections_enable_integrity_and_contention_pragmas() {
    let store = Store::open_in_memory().expect("store");
    let conn = lock_conn(&store.conn).expect("connection");
    let foreign_keys: i64 = conn
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .expect("foreign_keys pragma");
    let busy_timeout: i64 = conn
        .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
        .expect("busy_timeout pragma");
    assert_eq!(foreign_keys, 1);
    assert!(busy_timeout >= 5_000, "busy timeout was {busy_timeout} ms");
}

/// The write-path pragmas are a contract, not an incidental default.
///
/// Each of these was measured: leaving `synchronous` at `FULL` and
/// `cache_size` at SQLite's 2 MiB default made `save_generation` the single
/// most expensive phase of a build. A later edit that drops one of them
/// would restore that cost silently — nothing fails, builds just get slower
/// — so the settings are asserted rather than trusted.
///
/// `synchronous` is asserted as exactly 1 (NORMAL). Not `<= 1`: 0 is OFF,
/// which trades corruption-on-crash for speed, and this store must never
/// drift into it.
#[test]
fn write_connections_use_the_tuned_durability_and_cache_pragmas() {
    let store = Store::open_in_memory().expect("store");
    let conn = lock_conn(&store.conn).expect("connection");

    let synchronous: i64 = conn
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .expect("synchronous pragma");
    assert_eq!(
        synchronous, 1,
        "expected synchronous=NORMAL (1), found {synchronous} \
             (0=OFF risks corruption, 2=FULL fsyncs every commit)"
    );

    let cache_size: i64 = conn
        .query_row("PRAGMA cache_size", [], |row| row.get(0))
        .expect("cache_size pragma");
    assert_eq!(
        cache_size,
        Store::CACHE_SIZE_KIB as i64,
        "cache_size should be the tuned {} KiB",
        -Store::CACHE_SIZE_KIB
    );

    let temp_store: i64 = conn
        .query_row("PRAGMA temp_store", [], |row| row.get(0))
        .expect("temp_store pragma");
    assert_eq!(temp_store, 2, "expected temp_store=MEMORY (2)");
}

/// K12: every read path fails closed on a poisoned mutex.
///
/// `lock_conn` exists precisely so a poisoned store mutex becomes an error
/// the caller can report, and five readers bypassed it with
/// `.expect("store mutex poisoned")`. Under the former release profile's
/// `panic = "abort"` those are not recoverable panics — they end the
/// process. A daemon serving IPC would vanish mid-request because one
/// earlier query panicked while holding the lock; the CLI would die with no
/// message a caller could act on.
///
/// The lock is poisoned deliberately here rather than by provoking a real
/// panic: what is under test is the failure *mode* of these five readers,
/// not the cause of the poison.
#[test]
fn poisoned_store_mutex_is_an_error_on_every_reader() {
    let store = Store::open_in_memory().expect("store");

    // Poison the mutex: panic while holding it, catching the unwind so the
    // test process survives. Tests build with the default unwind profile.
    let poisoner = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = store.conn.lock().expect("first lock");
        panic!("deliberate poison");
    }));
    assert!(poisoner.is_err(), "the poisoning panic must have unwound");
    assert!(store.conn.is_poisoned(), "the mutex must now be poisoned");

    // Each of these used `.expect("store mutex poisoned")` and therefore
    // aborted rather than returning. Naming them individually so a
    // regression says which reader regressed.
    assert!(
        store.latest_unresolved(10).is_err(),
        "latest_unresolved must fail closed on a poisoned mutex"
    );
    assert!(
        store.count_unresolved_rows().is_err(),
        "count_unresolved_rows must fail closed on a poisoned mutex"
    );
    assert!(
        store.latest_file_hashes().is_err(),
        "latest_file_hashes must fail closed on a poisoned mutex"
    );
    assert!(
        store.latest_symbol_names_by_file().is_err(),
        "latest_symbol_names_by_file must fail closed on a poisoned mutex"
    );
    assert!(
        store.latest_edges_for_test().is_err(),
        "latest_edges_for_test must fail closed on a poisoned mutex"
    );
}

/// The deterministic guard for [`Store::latest_snapshot`].
///
/// The defect it exists for reproduces only probabilistically — a second
/// process has to commit *and* prune inside the microseconds between a
/// reader's generation lookup and its row read, which took 182,781 reads
/// against a continuously rebuilding writer to hit 31 times. A test that
/// fires at that rate is not a guard: a green run from it says nothing.
///
/// So the guard is stated over the mechanism instead, with the schedule
/// forced rather than raced. A second connection — the same thing a second
/// process is, as far as SQLite's snapshots are concerned — deletes the
/// generation's rows strictly between the pin and the read. Both readers
/// are run over that schedule, and they must disagree:
///
/// * without a snapshot the pinned generation reads back **empty**, which
///   is the defect, verbatim;
/// * with one it reads back its rows.
///
/// Asserting both directions is what keeps this honest. A test that only
/// checked the snapshot would still pass if the delete silently stopped
/// landing, and would then be proving nothing at all.
#[test]
fn a_pinned_generation_keeps_its_rows_when_another_connection_prunes_it() {
    let dir = std::env::temp_dir().join(format!(
        "devmap-snapshot-guard-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let db_path = dir.join("index.sqlite");
    let store = Store::open(&db_path).expect("store");
    {
        let conn = lock_conn(&store.conn).expect("connection");
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json)
                 VALUES (7, 1.0, 'seed', '{}')",
            [],
        )
        .expect("generation");
        conn.execute("INSERT INTO paths (id, path) VALUES (1, 'src/a.py')", [])
            .expect("path");
        conn.execute(
            "INSERT INTO file_payloads
                 (payload_id, file_id, content_hash, language, grammar_version,
                  analyzer_version, parse_outcome_json, engine_json, extraction_json)
                 VALUES (1, 1, 1, 'python', 'g', 'a', '\"Clean\"', '\"TreeSitter\"', '{}')",
            [],
        )
        .expect("payload");
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from) VALUES (1, 1, 7)",
            [],
        )
        .expect("membership");
        conn.execute(
            "INSERT INTO payload_nodes
                 (payload_id, ord_in_file, name, qualified_name, kind,
                  span_start, span_end, is_exported)
                 VALUES (1, 0, 'alpha', 'src/a.py::alpha', 'Function', 0, 1, 0)",
            [],
        )
        .expect("node");
    }

    // What the pruning writer does, from a connection of its own.
    let prune = || {
        let other = Connection::open(&db_path).expect("second connection");
        other
            .busy_timeout(std::time::Duration::from_secs(5))
            .expect("busy timeout");
        other
            .execute("DELETE FROM file_rows WHERE valid_from = 7", [])
            .expect("prune");
        other
            .execute("DELETE FROM generations WHERE id = 7", [])
            .expect("prune");
    };
    let count_rows = |conn: &Connection, generation: u32| -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM generation_nodes WHERE generation_id = ?1",
            params![generation],
            |row| row.get(0),
        )
        .expect("count")
    };

    // Reader A: the pre-fix shape — pin, then read, with no snapshot
    // between them. This is the control, and it must observe the deletion.
    let unpinned = {
        let conn = lock_conn(&store.conn).expect("connection");
        let generation = Store::latest_generation_id_locked(&conn)
            .expect("pin")
            .expect("a generation");
        assert_eq!(generation, 7);
        prune();
        count_rows(&conn, generation)
    };
    assert_eq!(
        unpinned, 0,
        "the control did not actually race: without a snapshot the pinned \
             generation must read back empty, or this test proves nothing"
    );

    // Put the generation back and run the same schedule through the
    // snapshot the fix installs.
    {
        let conn = lock_conn(&store.conn).expect("connection");
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json)
                 VALUES (7, 1.0, 'seed', '{}')",
            [],
        )
        .expect("generation");
        // Only the membership range was pruned; the payload's symbols are
        // still there, and the range is what puts them in generation 7.
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from) VALUES (1, 1, 7)",
            [],
        )
        .expect("membership");
    }
    let pinned = {
        let conn = lock_conn(&store.conn).expect("connection");
        let (snapshot, generation) = Store::latest_snapshot(&conn)
            .expect("pin")
            .expect("a generation");
        assert_eq!(generation, 7);
        prune();
        count_rows(&snapshot, generation)
    };
    assert_eq!(
        pinned, 1,
        "a generation pinned inside a read snapshot lost its rows to a \
             concurrent prune; the reader would answer `[]` for a store that \
             holds data, which is the failure `latest_snapshot` exists to stop"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

fn foreign_keys_pragma(store: &Store) -> i64 {
    let conn = lock_conn(&store.conn).expect("connection");
    conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .expect("foreign_keys pragma")
}

/// `prune_generations_except_latest` switches foreign keys off for its own
/// transaction, so every way out of it has to switch them back on: the store's
/// one connection serves every later write, and a write with the constraint
/// silently off is the integrity loss the pragma exists to prevent.
#[test]
fn a_prune_that_drops_nothing_leaves_foreign_keys_on() {
    let store = Store::open_in_memory().expect("store");
    assert_eq!(foreign_keys_pragma(&store), 1);
    assert_eq!(store.prune_generations_except_latest(1).expect("prune"), 0);
    assert_eq!(
        foreign_keys_pragma(&store),
        1,
        "the early return left them off"
    );
}

#[test]
fn a_prune_that_errors_leaves_foreign_keys_on_and_the_store_unchanged() {
    let store = Store::open_in_memory().expect("store");
    {
        let conn = lock_conn(&store.conn).expect("connection");
        for id in 1..=3 {
            conn.execute(
                "INSERT INTO generations (id, created_at, head_sha, analysis_json)
                 VALUES (?1, 1.0, 'seed', '{}')",
                params![id],
            )
            .expect("generation");
        }
        conn.execute_batch(
            "CREATE TRIGGER refuse_generation_delete BEFORE DELETE ON generations
             BEGIN SELECT RAISE(ABORT, 'injected prune failure'); END;",
        )
        .expect("trigger");
    }
    let error = store
        .prune_generations_except_latest(1)
        .expect_err("the trigger refuses the delete");
    assert!(
        error.to_string().contains("injected prune failure"),
        "{error}"
    );
    assert_eq!(
        foreign_keys_pragma(&store),
        1,
        "the error path left them off"
    );
    let conn = lock_conn(&store.conn).expect("connection");
    let generations: i64 = conn
        .query_row("SELECT count(*) FROM generations", [], |row| row.get(0))
        .expect("count");
    assert_eq!(generations, 3, "a failed prune must roll back whole");
}

#[test]
fn a_prune_that_commits_leaves_foreign_keys_on() {
    let store = Store::open_in_memory().expect("store");
    {
        let conn = lock_conn(&store.conn).expect("connection");
        for id in 1..=3 {
            conn.execute(
                "INSERT INTO generations (id, created_at, head_sha, analysis_json)
                 VALUES (?1, 1.0, 'seed', '{}')",
                params![id],
            )
            .expect("generation");
        }
    }
    assert_eq!(store.prune_generations_except_latest(1).expect("prune"), 2);
    assert_eq!(foreign_keys_pragma(&store), 1);
}

#[test]
fn latest_extractions_until_drops_connection_guard_before_decode_and_honors_stop() {
    let dir = std::env::temp_dir().join(format!(
        "devmap-extractions-drop-lock-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("dir");
    let db = dir.join("devmap.sqlite");
    let store = Store::open(&db).expect("store");

    let json_a = r#"{"file_path":"a.py","language":"python","content_hash":1,"parse_outcome":"Clean","symbols":[],"imports":[],"calls":[]}"#;
    let json_b = r#"{"file_path":"b.py","language":"python","content_hash":2,"parse_outcome":"Clean","symbols":[],"imports":[],"calls":[]}"#;
    let blob_a = crate::payload_codec::compress_document(json_a).expect("zstd a");
    let blob_b = crate::payload_codec::compress_document(json_b).expect("zstd b");
    {
        let conn = lock_conn(&store.conn).expect("writer");
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json)
             VALUES (1, 1.0, 'abc', '{}')",
            [],
        )
        .expect("gen");
        conn.execute(
            "INSERT INTO paths (id, path) VALUES (1, 'a.py'), (2, 'b.py')",
            [],
        )
        .expect("paths");
        conn.execute(
            "INSERT INTO file_payloads (payload_id, file_id, content_hash, language, parse_outcome_json, engine_json, extraction_json)
             VALUES (1, 1, 1, 'python', '\"Ok\"', '\"TreeSitter\"', ?1),
                    (2, 2, 2, 'python', '\"Ok\"', '\"TreeSitter\"', ?2)",
            params![blob_a, blob_b],
        )
        .expect("payloads");
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from)
             VALUES (1, 1, 1), (2, 2, 1)",
            [],
        )
        .expect("refs");
    }

    // 1. The decode phase runs with the connection mutex released: calls 1..=2
    //    of `stop` happen during the 2-row SQLite scan, call 3 just before the
    //    first decode chunk, after the guard has been dropped.
    let mut calls = 0usize;
    let mut checked_during_decode = false;
    let got = store
        .latest_extractions_until(&mut || {
            calls += 1;
            if calls == 3 {
                assert!(
                    store.conn.try_lock().is_ok(),
                    "connection mutex must be free while decoding"
                );
                checked_during_decode = true;
            }
            false
        })
        .expect("latest_extractions_until")
        .expect("not stopped");
    assert!(
        checked_during_decode,
        "must have verified the free connection during decode"
    );
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].file_path, "a.py");
    assert_eq!(got[1].file_path, "b.py");

    // 2. `stop` cancels at the decode boundary, after the scan.
    let mut decode_calls = 0usize;
    let stopped = store
        .latest_extractions_until(&mut || {
            decode_calls += 1;
            decode_calls >= 3
        })
        .expect("stopped cleanly");
    assert!(
        stopped.is_none(),
        "stop callback must abort before decoding"
    );

    // 3. `latest_extraction_for_path` decodes compressed payloads off the lock.
    let single = store
        .latest_extraction_for_path("b.py")
        .expect("single read")
        .expect("present");
    assert_eq!(single.file_path, "b.py");
    assert!(store
        .latest_extraction_for_path("missing.py")
        .expect("single read")
        .is_none());

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

fn seed_compressed_extractions(store: &Store, entries: &[(&str, Vec<u8>)]) {
    let conn = lock_conn(&store.conn).expect("connection");
    let engine_json = serde_json::to_string(&devmap_extract::model::ExtractionEngine::TreeSitter {
        grammar: "python".to_string(),
        grammar_version: 1,
    })
    .expect("engine");
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json)
         VALUES (1, 1.0, 'seed', '{}')",
        [],
    )
    .expect("generation");
    for (idx, (path, blob)) in entries.iter().enumerate() {
        let id = (idx + 1) as i64;
        conn.execute(
            "INSERT INTO paths (id, path) VALUES (?1, ?2)",
            params![id, path],
        )
        .expect("path");
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language, grammar_version, analyzer_version,
                parse_outcome_json, engine_json, extraction_json, entry_wiring_json)
             VALUES (?1, ?1, ?1, 'python', 'g', 'a', '\"Clean\"', ?2, ?3, '[]')",
            params![id, engine_json, blob],
        )
        .expect("payload");
        conn.execute(
            "INSERT INTO file_rows (row_id, file_id, payload_id, valid_from, valid_to)
             VALUES (?1, ?1, ?1, 1, NULL)",
            params![id],
        )
        .expect("file_row");
    }
}

fn minimal_compressed_extraction(path: &str, hash: u64) -> Vec<u8> {
    let json = format!(
        r#"{{"file_path":"{path}","language":"python","content_hash":{hash},"parse_outcome":"Clean","symbols":[],"imports":[],"calls":[]}}"#
    );
    crate::payload_codec::compress_document(&json).expect("compress extraction")
}

/// `latest_extractions_until` must drop `self.conn` after fetching raw rows so
/// concurrent readers can acquire the store while zstd decompression and JSON
/// deserialization run.
#[test]
fn latest_extractions_until_releases_store_mutex_before_decode() {
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    let store = Arc::new(Store::open_in_memory().expect("store"));
    let paths = ["a.py", "b.py", "c.py"];
    let entries: Vec<(&str, Vec<u8>)> = paths
        .iter()
        .enumerate()
        .map(|(i, path)| (*path, minimal_compressed_extraction(path, (i + 1) as u64)))
        .collect();
    seed_compressed_extractions(&store, &entries);

    let mut stop_calls = 0usize;
    let mut concurrent_reader_completed = false;
    let store_for_cb = Arc::clone(&store);

    let extractions = store
        .latest_extractions_until(&mut || {
            stop_calls += 1;
            if stop_calls <= paths.len() {
                assert!(
                    store_for_cb.conn.try_lock().is_err(),
                    "connection mutex should be held during SQLite fetch (call {stop_calls})"
                );
            } else if stop_calls == paths.len() + 1 {
                let (tx, rx) = mpsc::channel();
                let reader_store = Arc::clone(&store_for_cb);
                let handle = std::thread::spawn(move || {
                    let gen = reader_store.latest_generation_id().expect("gen");
                    let file = reader_store.latest_file("a.py").expect("latest_file");
                    let _ = tx.send((gen, file.map(|f| f.path)));
                });
                let (gen, file_path) = rx
                    .recv_timeout(Duration::from_secs(2))
                    .expect("concurrent reader must acquire Store while latest_extractions_until is decoding");
                handle.join().expect("reader thread");
                assert_eq!(gen, Some(1));
                assert_eq!(file_path.as_deref(), Some("a.py"));
                concurrent_reader_completed = true;
            }
            false
        })
        .expect("latest_extractions_until")
        .expect("not cancelled");

    assert!(
        concurrent_reader_completed,
        "decode-phase stop callback must have run and verified concurrent reader access"
    );
    // Decode is chunked (up to 64 rows per rayon chunk), so `stop` is asked
    // once per row during the fetch and once per chunk before decoding.
    assert_eq!(stop_calls, paths.len() + 1);
    let got_paths: Vec<&str> = extractions.iter().map(|e| e.file_path.as_str()).collect();
    assert_eq!(got_paths, paths);
}

/// `stop()` cancellation aborts promptly during both the SQLite fetch phase and
/// the off-lock decode phase without wasting CPU on remaining payloads.
#[test]
fn latest_extractions_until_stops_during_fetch_and_during_decode() {
    let store = Store::open_in_memory().expect("store");
    let entries = vec![
        ("a.py", minimal_compressed_extraction("a.py", 1)),
        ("b.py", minimal_compressed_extraction("b.py", 2)),
        // Corrupt zstd frame: only fails if decode actually reaches c.py.
        ("c.py", vec![0x01, 0x02, 0x03]),
    ];
    seed_compressed_extractions(&store, &entries);

    // Abort during SQLite fetch (before first row).
    let mut fetch_calls = 0usize;
    let res = store
        .latest_extractions_until(&mut || {
            fetch_calls += 1;
            fetch_calls == 1
        })
        .expect("fetch stop should not error");
    assert!(res.is_none());
    assert_eq!(fetch_calls, 1);

    // Abort at the decode boundary (after 3 fetch checks): the corrupt c.py
    // frame is never decompressed, so this stops cleanly instead of erroring.
    let mut decode_first_calls = 0usize;
    let res = store
        .latest_extractions_until(&mut || {
            decode_first_calls += 1;
            decode_first_calls == 4
        })
        .expect("decode stop before first file should not error");
    assert!(res.is_none());
    assert_eq!(decode_first_calls, 4);

    // Without cancellation, the corrupt frame is still refused with its exact message.
    let err = store
        .latest_extractions_until(&mut || false)
        .expect_err("corrupt frame must be refused")
        .to_string();
    assert!(err.contains("c.py"), "{err}");
    assert!(err.contains("not a zstd frame"), "{err}");
}

#[cfg(feature = "parse")]
fn cold_commit_fixture(
    files: &[(&str, &str)],
) -> (
    Vec<devmap_extract::model::Extraction>,
    devmap_resolve::model::ResolutionResult,
    devmap_analyze::model::AnalysisSummary,
) {
    use devmap_analyze::analyze;
    use devmap_extract::extract_file;
    use devmap_resolve::Resolver;

    let extractions: Vec<_> = files
        .iter()
        .map(|(path, src)| extract_file(path, src))
        .collect();
    let mut resolver = Resolver::new();
    resolver.index_extractions(&extractions);
    let resolution = resolver.resolve_all(&extractions).expect("resolve");
    let analysis = analyze(&extractions, &resolution);
    (extractions, resolution, analysis)
}

#[cfg(feature = "parse")]
fn wal_file_bytes(db_path: &std::path::Path) -> u64 {
    let mut wal_name = db_path.as_os_str().to_os_string();
    wal_name.push("-wal");
    let wal_path = std::path::PathBuf::from(wal_name);
    std::fs::metadata(wal_path).map(|m| m.len()).unwrap_or(0)
}

/// An initial cold generation write on an empty file-backed store commits in
/// `DELETE` journal mode (bypassing the WAL) and restores `WAL` mode
/// immediately after commit, leaving zero WAL bytes behind.
#[cfg(feature = "parse")]
#[test]
fn cold_generation_commit_uses_a_rollback_journal_and_restores_wal_with_zero_wal_bytes() {
    let dir = scratch("cold-rollback-journal");
    let db_path = dir.join("devmap.sqlite");
    let store = Store::open(&db_path).expect("store");

    let (extractions, resolution, analysis) =
        cold_commit_fixture(&[("a.py", "def alpha():\n    return 1\n")]);
    let (gen_id, _breakdown) = store
        .save_generation_timed_with_policy(
            &extractions,
            &resolution,
            &analysis,
            GenerationWriteOpts::default(),
            "0000000000000000000000000000000000000001",
            None,
            None,
        )
        .expect("cold generation commit");
    assert_eq!(gen_id, 1);

    let mode: String = lock_conn(&store.conn)
        .expect("connection")
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(
        mode.to_ascii_lowercase(),
        "wal",
        "cold generation commit must restore WAL mode after commit"
    );
    assert_eq!(
        wal_file_bytes(&db_path),
        0,
        "cold generation commit should bypass WAL and leave zero WAL bytes"
    );
    store
        .checkpoint_wal()
        .expect("immediate checkpoint_wal after cold commit must succeed");
    assert_eq!(store.latest_generation_id().expect("gen"), Some(1));
    assert!(store.latest_file("a.py").expect("file").is_some());

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A first build killed while it writes leaves its pages in the main file. The
/// next open of the store, by a writer or a reader, finds the empty store the
/// build began with, never a malformed one that only deleting the file clears.
#[cfg(feature = "parse")]
#[test]
fn a_first_build_killed_while_it_writes_leaves_a_store_the_next_open_repairs() {
    let dir = scratch("cold-rollback-journal-killed");
    let db_path = dir.join("devmap.sqlite");
    let store = Store::open(&db_path).expect("store");
    let conn = lock_conn(&store.conn).expect("connection");
    assert!(Store::try_enter_cold_rollback_journal(&conn).expect("journal mode"));
    // Small enough that pages spill to the main file long before a commit, and
    // a second table so that the first one's root page is among them.
    conn.execute_batch(
        "PRAGMA cache_size = 8; BEGIN IMMEDIATE;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 60000)
         INSERT INTO paths (path) SELECT 'some/long/directory/name/file-' || i || '.rs' FROM n;
         CREATE TABLE next (i INTEGER);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 60000)
         INSERT INTO next SELECT i FROM n;",
    )
    .expect("uncommitted rows");
    // What the disk holds if the process dies here.
    let left_behind = |name: &str| {
        let copy = dir.join(name);
        std::fs::create_dir_all(&copy).expect("copy dir");
        for file in ["devmap.sqlite", "devmap.sqlite-journal"] {
            if dir.join(file).exists() {
                std::fs::copy(dir.join(file), copy.join(file)).expect("copy");
            }
        }
        copy.join("devmap.sqlite")
    };
    let (for_writer, for_reader) = (left_behind("writer"), left_behind("reader"));
    conn.execute_batch("ROLLBACK").expect("rollback");
    drop(conn);
    let empty = std::fs::metadata(&db_path).expect("store").len();
    assert!(
        std::fs::metadata(&for_writer).expect("copy").len() > 2 * empty,
        "nothing reached the main file, so this kills nothing mid-write"
    );

    let paths = |store: &Store| -> i64 {
        lock_conn(&store.conn)
            .expect("connection")
            .query_row("SELECT COUNT(*) FROM paths", [], |row| row.get(0))
            .expect("paths")
    };
    let reader = Store::open_read_only(&for_reader).expect("a reader opens the store");
    assert_eq!(reader.latest_generation_id().expect("generation"), None);
    assert_eq!(paths(&reader), 0);

    let writer = Store::open(&for_writer).expect("a writer opens the store");
    assert_eq!(paths(&writer), 0);
    let (extractions, resolution, analysis) =
        cold_commit_fixture(&[("a.py", "def alpha():\n    return 1\n")]);
    let (generation, _) = writer
        .save_generation_timed_with_policy(
            &extractions,
            &resolution,
            &analysis,
            GenerationWriteOpts::default(),
            "0000000000000000000000000000000000000001",
            None,
            None,
        )
        .expect("the next build");
    assert_eq!(generation, 1);

    drop((reader, writer, store));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cold generation write that errors mid-transaction rolls back cleanly in
/// `DELETE` journal mode and unconditionally restores `WAL` mode.
#[cfg(feature = "parse")]
#[test]
fn failed_cold_generation_commit_rolls_back_and_restores_wal() {
    let dir = scratch("cold-rollback-journal-rollback");
    let db_path = dir.join("devmap.sqlite");
    let store = Store::open(&db_path).expect("store");

    let (extractions, resolution, mut analysis) = cold_commit_fixture(&[(
        "a.py",
        "def callee():\n    return 1\n\ndef caller():\n    return callee()\n",
    )]);
    // Force an in-transaction refusal after rows have already been inserted.
    analysis.total_edges += 1;

    let err = store
        .save_generation_timed_with_policy(
            &extractions,
            &resolution,
            &analysis,
            GenerationWriteOpts::default(),
            "0000000000000000000000000000000000000001",
            None,
            None,
        )
        .expect_err("mismatched analysis edge count must fail mid-transaction");
    assert!(err.to_string().contains("edges"), "unexpected error: {err}");

    let conn = lock_conn(&store.conn).expect("connection");
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(
        mode.to_ascii_lowercase(),
        "wal",
        "failed cold commit must still restore WAL mode"
    );
    let gen_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM generations", [], |row| row.get(0))
        .expect("generations count");
    let path_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM paths", [], |row| row.get(0))
        .expect("paths count");
    assert_eq!(
        gen_count, 0,
        "failed cold commit must roll back generations"
    );
    assert_eq!(path_count, 0, "failed cold commit must roll back paths");
    drop(conn);

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

/// If a concurrent reader already holds a read lock on the empty database when
/// the cold commit starts, switching to `DELETE` journal mode falls back to
/// `WAL` rather than failing the build.
#[cfg(feature = "parse")]
#[test]
fn cold_generation_commit_falls_back_to_wal_under_concurrent_reader_lock() {
    let dir = scratch("cold-rollback-journal-busy");
    let db_path = dir.join("devmap.sqlite");
    let store = Store::open(&db_path).expect("store");

    let reader = Connection::open(&db_path).expect("reader connection");
    reader
        .execute_batch("BEGIN; SELECT COUNT(*) FROM generations;")
        .expect("hold shared read lock on empty WAL database");

    let (extractions, resolution, analysis) =
        cold_commit_fixture(&[("a.py", "def alpha():\n    return 1\n")]);
    let (gen_id, _breakdown) = store
        .save_generation_timed_with_policy(
            &extractions,
            &resolution,
            &analysis,
            GenerationWriteOpts::default(),
            "0000000000000000000000000000000000000001",
            None,
            None,
        )
        .expect("cold commit must fall back to WAL instead of failing on lock contention");
    assert_eq!(gen_id, 1);

    reader.execute_batch("COMMIT;").expect("release reader");
    drop(reader);

    let mode: String = lock_conn(&store.conn)
        .expect("connection")
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    assert_eq!(store.latest_generation_id().expect("gen"), Some(1));

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Incremental generation writes (when at least one generation already exists)
/// keep `WAL` mode unchanged and write through the WAL without disrupting
/// concurrent readers.
#[cfg(feature = "parse")]
#[test]
fn incremental_generation_commit_keeps_wal_unchanged() {
    let dir = scratch("incremental-keeps-wal");
    let db_path = dir.join("devmap.sqlite");
    let store = Store::open(&db_path).expect("store");

    let (ext1, res1, ana1) = cold_commit_fixture(&[("a.py", "def alpha():\n    return 1\n")]);
    let (gen1, _) = store
        .save_generation_timed_with_policy(
            &ext1,
            &res1,
            &ana1,
            GenerationWriteOpts::default(),
            "0000000000000000000000000000000000000001",
            None,
            None,
        )
        .expect("cold commit");
    assert_eq!(gen1, 1);
    assert_eq!(wal_file_bytes(&db_path), 0);

    // Hold a reader snapshot on generation 1 while generation 2 commits.
    let reader = Connection::open(&db_path).expect("reader connection");
    reader
        .execute_batch("BEGIN;")
        .expect("begin reader snapshot");
    let seen_before: i64 = reader
        .query_row("SELECT COUNT(*) FROM generations", [], |row| row.get(0))
        .expect("reader count before");
    assert_eq!(seen_before, 1);

    let (ext2, res2, ana2) = cold_commit_fixture(&[
        ("a.py", "def alpha():\n    return 1\n"),
        ("b.py", "def beta():\n    return 2\n"),
    ]);
    let (gen2, _) = store
        .save_generation_timed_with_policy(
            &ext2,
            &res2,
            &ana2,
            GenerationWriteOpts::default(),
            "0000000000000000000000000000000000000002",
            None,
            None,
        )
        .expect("incremental commit");
    assert_eq!(gen2, 2);

    let mode: String = lock_conn(&store.conn)
        .expect("connection")
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal_mode");
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    assert!(
        wal_file_bytes(&db_path) > 0,
        "incremental write must stay in WAL mode and append frames to the WAL"
    );

    // Reader snapshot remained isolated throughout the incremental write.
    let seen_during: i64 = reader
        .query_row("SELECT COUNT(*) FROM generations", [], |row| row.get(0))
        .expect("reader count during");
    assert_eq!(seen_during, 1);
    reader.execute_batch("COMMIT;").expect("end snapshot");
    drop(reader);

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "parse")]
#[test]
fn v42_generation_dead_symbols_persists_test_reachability_with_min_reader_unchanged() {
    use devmap_analyze::{AnalysisSummary, DeadSymbolReport, TestReachability};

    assert_eq!(crate::schema::CURRENT_SCHEMA_VERSION, 48);
    assert!(crate::schema::SCHEMA_READER_FLOORS.contains(&(42, 30)));

    let store = Store::open_in_memory().expect("store");
    let analysis = AnalysisSummary {
        dead_symbols: vec![
            DeadSymbolReport {
                symbol_name: "tested_helper".to_string(),
                file_path: "src/lib.rs".to_string(),
                confidence: 0.9,
                is_exempt: false,
                exemption_reason: None,
                evidence: None,
                delta_status: None,
                test_reachability: Some(TestReachability::TestedOnly),
                test_caller_count: Some(2),
            },
            DeadSymbolReport {
                symbol_name: "orphan_helper".to_string(),
                file_path: "src/lib.rs".to_string(),
                confidence: 0.9,
                is_exempt: false,
                exemption_reason: None,
                evidence: None,
                delta_status: None,
                test_reachability: Some(TestReachability::Unreferenced),
                test_caller_count: Some(0),
            },
            DeadSymbolReport {
                symbol_name: "tests::builder".to_string(),
                file_path: "src/lib.rs".to_string(),
                confidence: 0.3,
                is_exempt: true,
                exemption_reason: Some(devmap_analyze::TEST_SCOPE_EXEMPT_REASON.to_string()),
                evidence: None,
                delta_status: None,
                test_reachability: None,
                test_caller_count: None,
            },
        ],
        ..Default::default()
    };
    let resolution = devmap_resolve::ResolutionResult {
        edges: Vec::new(),
        unresolved: Vec::new(),
        receiver_types: Default::default(),
        reexport_chains: Default::default(),
    };
    let _gen_id = store
        .save_generation(&[], &resolution, &analysis)
        .expect("save generation");

    let rows = store.latest_dead_symbols().expect("read back dead symbols");
    assert_eq!(rows.len(), 3);
    let tested = rows
        .iter()
        .find(|r| r.symbol_name == "tested_helper")
        .expect("tested_helper");
    assert_eq!(tested.test_reachability, Some(TestReachability::TestedOnly));
    assert_eq!(tested.test_caller_count, Some(2));
    let orphan = rows
        .iter()
        .find(|r| r.symbol_name == "orphan_helper")
        .expect("orphan_helper");
    assert_eq!(
        orphan.test_reachability,
        Some(TestReachability::Unreferenced)
    );
    assert_eq!(orphan.test_caller_count, Some(0));
    let builder = rows
        .iter()
        .find(|r| r.symbol_name == "tests::builder")
        .expect("tests::builder");
    assert_eq!(builder.test_reachability, None);
    assert_eq!(builder.test_caller_count, None);
}

#[cfg(feature = "parse")]
#[test]
fn v44_migrates_to_v45_backfills_ask_body_fts_and_preserves_min_reader_30() {
    assert_eq!(crate::schema::CURRENT_SCHEMA_VERSION, 48);
    assert!(crate::schema::SCHEMA_READER_FLOORS.contains(&(45, 30)));

    let dir = std::env::temp_dir().join(format!(
        "devmap-v44-to-v45-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let src_path = dir.join("config.py");
    let source = "def load_settings():\n    cfg = 'clouds.yaml'\n    return cfg\n";
    std::fs::write(&src_path, source).expect("write source");
    let db_path = dir.join("devmap.sqlite");

    let extraction = devmap_extract::extract_file("config.py", source);
    let mut resolver = devmap_resolve::Resolver::new();
    resolver.index_extractions(std::slice::from_ref(&extraction));
    let resolution = resolver
        .resolve_all(std::slice::from_ref(&extraction))
        .expect("resolve");
    let analysis = devmap_analyze::analyze(std::slice::from_ref(&extraction), &resolution);

    {
        let store = Store::open(&db_path).expect("open store");
        store
            .save_generation_with_opts(
                &[extraction],
                &resolution,
                &analysis,
                crate::GenerationWriteOpts {
                    repo_root: Some(dir.to_string_lossy().into_owned()),
                    ..Default::default()
                },
            )
            .expect("save generation");
    }

    // Simulate a schema v44 store by dropping `ask_body_fts` and downgrading `user_version`.
    {
        let raw = rusqlite::Connection::open(&db_path).expect("raw conn");
        raw.execute_batch(&format!(
            "{} DROP TABLE ask_body_fts; PRAGMA user_version = 44;",
            v45_shape::REDUCE_TO_V45
        ))
        .expect("downgrade to v44");
    }

    // Reopening migrates v44 -> v45 and backfills `ask_body_fts` from disk.
    let migrated = Store::open(&db_path).expect("migrate v44 -> v45");
    {
        let conn = lock_conn(&migrated.conn).expect("conn");
        let uv: i32 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version");
        assert_eq!(uv, 48);
        let floor: i32 = conn
            .query_row(
                "SELECT min_reader_schema FROM reader_compat WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .expect("reader_compat");
        assert_eq!(floor, crate::schema::MIN_READER_SCHEMA_VERSION);
        let integrity = Store::check_full_text_index_integrity(&conn).expect("integrity");
        assert!(integrity.is_none(), "integrity detail: {integrity:?}");
    }

    // Querying for the literal `clouds.yaml` now finds `load_settings` via `ask_body_fts`.
    let terms = crate::ask_fts::tokenize("clouds.yaml");
    let page = migrated
        .ask_fts_candidates(&terms, &terms, 20, crate::AskFtsOptions::default())
        .expect("ask_fts_candidates")
        .expect("generation");
    assert!(
        page.candidates
            .iter()
            .any(|c| c.symbol.name == "load_settings"),
        "migrated ask_body_fts must find literal token clouds.yaml: {:?}",
        page.candidates
    );

    drop(migrated);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "parse")]
#[test]
fn ask_body_fts_repair_prune_and_incremental_edit_keep_payloads_clean() {
    let dir = std::env::temp_dir().join(format!(
        "devmap-body-fts-maint-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let db_path = dir.join("devmap.sqlite");
    let a_v1 = "def alpha():\n    return 'old_alpha_sentinel'\n";
    let a_v2 = "def alpha():\n    return 'new_alpha_sentinel'\n";
    let b_src = "def beta():\n    return 'unchanged_beta_sentinel'\n";
    std::fs::write(dir.join("a.py"), a_v1).expect("write a v1");
    std::fs::write(dir.join("b.py"), b_src).expect("write b");

    let save = |store: &Store, a_text: &str, b_text: &str| {
        let exts = vec![
            devmap_extract::extract_file("a.py", a_text),
            devmap_extract::extract_file("b.py", b_text),
        ];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&exts);
        let res = resolver.resolve_all(&exts).expect("resolve");
        let ana = devmap_analyze::analyze(&exts, &res);
        store
            .save_generation_with_opts(
                &exts,
                &res,
                &ana,
                crate::GenerationWriteOpts {
                    repo_root: Some(dir.to_string_lossy().into_owned()),
                    ..Default::default()
                },
            )
            .expect("save")
    };

    let store = Store::open(&db_path).expect("open store");
    let _g1 = save(&store, a_v1, b_src);

    let beta_payload_before: i64 = {
        let conn = lock_conn(&store.conn).expect("conn");
        conn.query_row(
            "SELECT r.payload_id FROM file_rows r JOIN paths p ON p.id = r.file_id
              WHERE p.path = 'b.py' AND r.valid_to IS NULL",
            [],
            |row| row.get(0),
        )
        .expect("beta payload before")
    };

    // Incremental single-file edit: only `a.py` changes.
    std::fs::write(dir.join("a.py"), a_v2).expect("write a v2");
    let _g2 = save(&store, a_v2, b_src);

    let beta_payload_after: i64 = {
        let conn = lock_conn(&store.conn).expect("conn");
        conn.query_row(
            "SELECT r.payload_id FROM file_rows r JOIN paths p ON p.id = r.file_id
              WHERE p.path = 'b.py' AND r.valid_to IS NULL",
            [],
            |row| row.get(0),
        )
        .expect("beta payload after")
    };
    assert_eq!(
        beta_payload_before, beta_payload_after,
        "unchanged file must reuse its payload_id and leave ask_body_fts untouched"
    );

    // Prune generation 1 and verify zero orphaned rows in ask_body_fts.
    store.prune_generations_keeping(1, &[]).expect("prune");
    {
        let conn = lock_conn(&store.conn).expect("conn");
        let orphans: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ask_body_fts
                  WHERE (rowid >> 24) NOT IN (SELECT payload_id FROM file_payloads)",
                [],
                |row| row.get(0),
            )
            .expect("orphan count");
        assert_eq!(
            orphans, 0,
            "pruning must leave zero orphaned ask_body_fts rows"
        );
        let old_hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ask_body_fts WHERE ask_body_fts MATCH '\"old\"'",
                [],
                |row| row.get(0),
            )
            .expect("old hits");
        assert_eq!(old_hits, 0, "pruned payload tokens must be gone");
    }

    // Maintenance rebuild (`repair_fts`) preserves ask_body_fts integrity and searchability.
    store.repair_fts().expect("repair_fts");
    {
        let conn = lock_conn(&store.conn).expect("conn");
        assert!(Store::check_full_text_index_integrity(&conn)
            .expect("integrity")
            .is_none());
    }
    let terms = crate::ask_fts::tokenize("new_alpha_sentinel");
    let page = store
        .ask_fts_candidates(&terms, &terms, 10, crate::AskFtsOptions::default())
        .expect("query")
        .expect("generation");
    assert!(
        page.candidates.iter().any(|c| c.symbol.name == "alpha"),
        "repaired ask_body_fts must still find updated body token: {:?}",
        page.candidates
    );

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "parse")]
#[test]
fn secret_path_file_contributes_no_ask_body_fts_rows_across_write_backfill_and_scrub() {
    let dir = std::env::temp_dir().join(format!(
        "devmap-secret-ask-body-fts-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("secrets")).expect("secrets dir");
    std::fs::create_dir_all(dir.join("app")).expect("app dir");

    let secret_rel = "secrets/db.py";
    let normal_rel = "app/config.py";
    assert!(
        devmap_extract::secret::is_secret_path(secret_rel),
        "the file under secrets/ must be classified as a secret path"
    );
    assert!(!devmap_extract::secret::is_secret_path(normal_rel));

    let secret_src =
        "def load_prod_db_password():\n    token = 'topsecret_vault_xyzzy_991'\n    return token\n";
    let normal_src =
        "def load_public_config():\n    endpoint = 'public_config_marker_442'\n    return endpoint\n";
    std::fs::write(dir.join(secret_rel), secret_src).expect("write secret file");
    std::fs::write(dir.join(normal_rel), normal_src).expect("write normal file");

    let db_path = dir.join("devmap.sqlite");
    let extractions = vec![
        devmap_extract::extract_file(secret_rel, secret_src),
        devmap_extract::extract_file(normal_rel, normal_src),
    ];
    let mut resolver = devmap_resolve::Resolver::new();
    resolver.index_extractions(&extractions);
    let resolution = resolver.resolve_all(&extractions).expect("resolve");
    let analysis = devmap_analyze::analyze(&extractions, &resolution);

    let store = Store::open(&db_path).expect("open store");
    store
        .save_generation_with_opts(
            &extractions,
            &resolution,
            &analysis,
            crate::GenerationWriteOpts {
                repo_root: Some(dir.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .expect("save gen 1");

    let count_secret_body_rows = |store: &Store| -> (i64, i64) {
        let conn = lock_conn(&store.conn).expect("conn");
        let secret_payload_id: i64 = conn
            .query_row(
                "SELECT fp.payload_id
                   FROM file_payloads fp
                   JOIN paths p ON p.id = fp.file_id
                  WHERE p.path = ?1
                  LIMIT 1",
                [secret_rel],
                |row| row.get(0),
            )
            .expect("secret payload_id");
        let low = secret_payload_id << crate::schema::NODE_ORD_BITS;
        let high = low + i64::from(crate::schema::MAX_NODES_PER_PAYLOAD);
        let secret_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM ask_body_fts WHERE rowid >= ?1 AND rowid < ?2",
                rusqlite::params![low, high],
                |row| row.get(0),
            )
            .expect("count secret ask_body_fts rows");
        (secret_payload_id, secret_rows)
    };

    // 1. Write path: secret-path file contributes zero rows to `ask_body_fts`.
    let (secret_payload_id, secret_rows) = count_secret_body_rows(&store);
    assert_eq!(
        secret_rows, 0,
        "write path must insert zero ask_body_fts rows for secret-path file"
    );

    let secret_terms = crate::ask_fts::tokenize("topsecret_vault_xyzzy_991");
    let secret_page = store
        .ask_fts_candidates(
            &secret_terms,
            &secret_terms,
            10,
            crate::AskFtsOptions::default(),
        )
        .expect("secret query")
        .expect("generation");
    assert_eq!(
        secret_page.candidates.len(),
        0,
        "secret-path body token must not be searchable in ask_body_fts"
    );

    // Normal file body tokens remain indexed and searchable.
    let normal_terms = crate::ask_fts::tokenize("public_config_marker_442");
    let normal_page = store
        .ask_fts_candidates(
            &normal_terms,
            &normal_terms,
            10,
            crate::AskFtsOptions::default(),
        )
        .expect("normal query")
        .expect("generation");
    assert!(
        normal_page
            .candidates
            .iter()
            .any(|c| c.symbol.name == "load_public_config"),
        "normal file body token must remain searchable: {:?}",
        normal_page.candidates
    );

    // 2. Backfill / migration path: even when the secret file is readable on disk
    // under `repo_root`, `backfill_ask_body_fts` (via v44 -> v45 migration and
    // `repair_fts`) contributes zero rows for the secret-path file.
    drop(store);
    {
        let raw = rusqlite::Connection::open(&db_path).expect("raw conn");
        raw.execute_batch(&format!(
            "{} DROP TABLE ask_body_fts; PRAGMA user_version = 44;",
            v45_shape::REDUCE_TO_V45
        ))
        .expect("downgrade to v44");
    }
    let migrated = Store::open(&db_path).expect("migrate v44 -> v45");
    let (_, after_migrate_rows) = count_secret_body_rows(&migrated);
    assert_eq!(
        after_migrate_rows, 0,
        "v44 -> v45 backfill_ask_body_fts must insert zero rows for secret-path file"
    );
    migrated.repair_fts().expect("repair_fts");
    let (_, after_repair_rows) = count_secret_body_rows(&migrated);
    assert_eq!(
        after_repair_rows, 0,
        "repair_fts backfill_ask_body_fts must insert zero rows for secret-path file"
    );

    // 3. Scrub path: if a legacy or tampered store already has `ask_body_fts` rows
    // for a secret-path payload, `scrub_secret_values` during a build clears them.
    {
        let conn = lock_conn(&migrated.conn).expect("conn");
        let planted_rowid = Store::fts_rowid(secret_payload_id, 0).expect("rowid");
        conn.execute(
            "INSERT INTO ask_body_fts (rowid, body) VALUES (?1, ?2)",
            rusqlite::params![planted_rowid, "leaked_body_token_sentinel"],
        )
        .expect("plant secret ask_body_fts row");
    }
    let (_, planted_rows) = count_secret_body_rows(&migrated);
    assert_eq!(planted_rows, 1, "precondition: planted row exists");

    migrated
        .save_generation_with_opts(
            &extractions,
            &resolution,
            &analysis,
            crate::GenerationWriteOpts {
                repo_root: Some(dir.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .expect("save gen 2 triggering scrub_secret_values");

    let (_, after_scrub_rows) = count_secret_body_rows(&migrated);
    assert_eq!(
        after_scrub_rows, 0,
        "scrub_secret_values must clear ask_body_fts rows for secret-path payloads"
    );

    drop(migrated);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A connection that is setting itself up on one store holds the process-wide
/// setup only for that store: an open of an unrelated store does not wait for
/// it. A writer open of a store another connection holds exclusively waits out
/// `BUSY_TIMEOUT` inside its setup; a hook-budgeted read of another lane used
/// to wait behind it for the same five seconds.
#[test]
fn an_open_stalled_on_one_store_does_not_hold_up_opens_of_another() {
    let dir = scratch("setup-scope");
    let locked_path = dir.join("locked.sqlite");
    let free_path = dir.join("free.sqlite");
    drop(Store::open(&locked_path).unwrap());
    drop(Store::open(&free_path).unwrap());

    let holder = rusqlite::Connection::open(&locked_path).unwrap();
    let _: String = holder
        .query_row("PRAGMA locking_mode=EXCLUSIVE", [], |r| r.get(0))
        .unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();

    std::thread::scope(|scope| {
        let stalled = scope.spawn(|| {
            let started = std::time::Instant::now();
            let outcome = Store::open(&locked_path).map(|_| ());
            (outcome, started.elapsed())
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !connection_setup_is_held_for(&locked_path) {
            assert!(
                !stalled.is_finished(),
                "the open of the locked store finished without waiting in its setup"
            );
            assert!(
                std::time::Instant::now() < deadline,
                "the open of the locked store never reached its setup"
            );
            std::thread::yield_now();
        }
        let started = std::time::Instant::now();
        let free = Store::open_read_only(&free_path);
        let took = started.elapsed();
        // Still inside its setup, waiting on the holder: the unrelated open
        // did not wait for it.
        let still_stalled = connection_setup_is_held_for(&locked_path);
        holder.execute_batch("ROLLBACK;").unwrap();
        let (_, stalled_for) = stalled.join().unwrap();
        assert!(free.is_ok(), "{:?}", free.err());
        assert!(
            still_stalled,
            "the unrelated open returned only after the stalled one finished \
             (unrelated open {took:?}, stalled open {stalled_for:?})"
        );
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// An unlocked peek at a store another opener is migrating can read half of the
/// migration's pages and call the store malformed. Only a file that stood still
/// is reported that way.
#[test]
fn a_failed_peek_is_repeated_only_while_the_file_changes() {
    let dir = std::env::temp_dir().join(format!("devmap-still-peek-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("store.sqlite");
    std::fs::write(&db, b"pages").unwrap();
    let calls = std::cell::Cell::new(0_u32);
    let failing_with = |change: &dyn Fn(u32)| {
        calls.set(0);
        Store::peek_a_still_file(&db, || -> Result<u32> {
            calls.set(calls.get() + 1);
            change(calls.get());
            Err(refusal("malformed"))
        })
    };

    assert!(failing_with(&|_| ()).is_err());
    assert_eq!(calls.get(), 1, "a damaged store is read once");

    let grow = |call: u32| std::fs::write(&db, vec![0_u8; 100 + call as usize]).unwrap();
    assert!(failing_with(&grow).is_err());
    assert_eq!(
        calls.get(),
        5,
        "a file that never settles is still an answer"
    );

    // The writer's `-wal` appearing is a change too, before it reaches the store.
    calls.set(0);
    let answer = Store::peek_a_still_file(&db, || {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            std::fs::write(dir.join("store.sqlite-wal"), b"frames").unwrap();
            return Err(refusal("malformed"));
        }
        Ok(calls.get())
    });
    assert_eq!(answer.unwrap(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}
