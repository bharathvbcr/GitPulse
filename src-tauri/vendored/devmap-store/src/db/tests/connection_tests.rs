use super::*;
use crate::schema::declared_index_names;
use rusqlite::params;

fn scratch(label: &str) -> std::path::PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("devmap-{label}-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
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
        // FTS5 owns shadow tables beneath `nodes_fts` and `ask_fts`; their existence
        // follows from the virtual tables and is not this schema's to declare.
        .filter(|name| !name.starts_with("nodes_fts_") || *name == "nodes_fts_map")
        .filter(|name| !name.starts_with("ask_fts_"))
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
/// `MEMORY` journal mode (bypassing the WAL) and restores `WAL` mode
/// immediately after commit, leaving zero WAL bytes behind.
#[cfg(feature = "parse")]
#[test]
fn cold_generation_commit_uses_memory_journal_and_restores_wal_with_zero_wal_bytes() {
    let dir = scratch("cold-memory-journal");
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

/// A cold generation write that errors mid-transaction rolls back cleanly in
/// `MEMORY` journal mode and unconditionally restores `WAL` mode.
#[cfg(feature = "parse")]
#[test]
fn failed_cold_generation_commit_rolls_back_and_restores_wal() {
    let dir = scratch("cold-memory-journal-rollback");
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
/// the cold commit starts, switching to `MEMORY` journal mode falls back to
/// `WAL` rather than failing the build.
#[cfg(feature = "parse")]
#[test]
fn cold_generation_commit_falls_back_to_wal_under_concurrent_reader_lock() {
    let dir = scratch("cold-memory-journal-busy");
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

    assert_eq!(crate::schema::CURRENT_SCHEMA_VERSION, 42);
    assert_eq!(crate::schema::MIN_READER_SCHEMA_VERSION, 30);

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
