// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where the MCP surface spends its time.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench mcp_protocol`
//! (add `-- --smoke` for 3 samples per row, `-- --json out.json` for the
//! machine-readable report). Deliberately not a Criterion benchmark: Criterion
//! would be a new dependency, and the questions here are coarse — "is the
//! protocol layer free relative to the work it wraps, and did a fix that was
//! supposed to be cheap stay cheap". It runs on the shared harness in
//! `benches/common`: interleaved rounds, min/p50/p95 per row, work counters
//! and the host-load snapshot with every run.
//!
//! `test = false` in Cargo.toml keeps this out of `cargo test`: a wall-clock
//! measurement asserted as a test fails on a loaded machine, and a check that
//! fails for reasons unrelated to the code is worse than no check.
//!
//! # What the repository rows measure
//!
//! * They run on a **generated fixture repository** with linked worktrees,
//!   built once under the hermetic temp `HOME`, so two machines and two days
//!   measure the same bytes. `GITPULSE_BENCH_REPO=<path>` points them at a
//!   real checkout instead, explicitly; the run then says so in its report.
//! * `main` lifts the production spawn rate first
//!   (`run_process_with_unlimited_spawn_rate`, the switch the stress tests
//!   use). Without it the 220 git-spawning samples spent the production gate's
//!   192-spawn burst and then refilled at 8/s, so the rows timed the rate
//!   limiter or a deferred, degraded snapshot rather than the work.
//! * **Every sampled response is checked.** A tool result with `isError`, or
//!   any object in its payload with `"ok": false` (a facet that did not run),
//!   aborts the run naming the tool and the facet path. A degraded answer is
//!   never timed as if it were the work. Facets that report unavailability
//!   without an `ok` flag (`codeintel.available`, `ledger.error`,
//!   `agents.live`) are printed, not gated: on a fixture with no code-graph
//!   store they are expected, and `agents.live` reads the host's real process
//!   table whatever `HOME` is.
//!
//! The two rows that exist because a measurement found a defect:
//!
//! * `codeintel::status` used to call `latest_edges(0.0)` and throw the rows
//!   away through `.len()`, materialising the whole edge table to learn one
//!   integer — 46 MB resident on a 13-file repository, on a call that runs on
//!   every `gitpulse_status` and every `gitpulse_insights`.
//! * `tools/call` carries its payload twice, once as compact JSON in
//!   `content[0].text` and once raw in `structuredContent`. That is what the
//!   spec asks for, so the row exists to keep the cost visible rather than to
//!   argue with it. It used to pretty-print the text, which cost a third again
//!   on the wire, and had no size budget: a payload now has to fit the frame
//!   (the modern text is a bounded mirror past 256 KiB), so the `bytes` metric
//!   falls while the time per call is what the budget's measuring adds.

mod common;

use common::fixture::{build_repo, count_git_processes, Spec};
use common::{interleave, Case, Report, Sample};
use serde_json::{json, Value};
use waylode_lib::mcp::{self, Era, JsonRpcRequest};

/// Rounds for the cheap protocol rows and for the git-spawning rows.
const PROTOCOL_ROUNDS: usize = 200;
const WORK_ROUNDS: usize = 30;

fn modern_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": mcp::PROTOCOL_VERSION,
        "io.modelcontextprotocol/clientInfo": { "name": "gitpulse-bench", "version": "0" },
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

fn request(method: &str, mut params: Value) -> JsonRpcRequest {
    params["_meta"] = modern_meta();
    JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: method.into(),
        params,
    }
}

/// One request through `accept` + `run`, returning the response as a value and
/// the byte length it serializes to on the transport.
fn call(method: &str, params: &Value) -> (Value, usize) {
    let mut era = Era::Unknown;
    let response =
        mcp::process_request(request(method, params.clone()), &mut era).expect("answered");
    let text = serde_json::to_string(&response).expect("serializes");
    let bytes = text.len();
    (
        serde_json::from_str(&text).expect("a response is JSON"),
        bytes,
    )
}

/// A `tools/call` that must be the work, not a refusal: aborts naming the tool
/// and the failing facet otherwise.
struct BenchSnapshotHost;

impl waylode_lib::alerts::Host for BenchSnapshotHost {
    fn submit(&self, _: &str, _: &str, _: &str, _: bool) -> Result<bool, String> {
        Ok(true)
    }

    fn attended(&self, _: &str) -> bool {
        false
    }

    fn state_snapshot_path(&self) -> Option<std::path::PathBuf> {
        waylode_lib::alerts::default_state_snapshot_path()
    }
}

fn checked_tool_call(tool: &str, repo: &str) -> Sample {
    checked_tool_call_with_args(tool, json!({ "repo_path": repo }))
}

fn checked_tool_call_with_args(tool: &str, arguments: Value) -> Sample {
    let params = json!({ "name": tool, "arguments": arguments });
    let (response, bytes) = call("tools/call", &params);
    let result = &response["result"];
    if !response["error"].is_null() || result.is_null() {
        panic!(
            "{tool}: JSON-RPC error instead of a result: {}",
            response["error"]
        );
    }
    if result["isError"] == true {
        panic!(
            "{tool}: the response is isError, so this run would time a refusal, not the work: {}",
            result["content"][0]["text"]
        );
    }
    let payload = &result["structuredContent"];
    let passed = common::require_no_failed_facets(tool, payload);
    Sample::default()
        .counter("facets_ok", passed)
        .metric("bytes", bytes as f64)
}

/// Calls a populated DevMap MCP tool and asserts it answered from a real,
/// non-empty code map (never an unavailable or empty fallback).
fn checked_devmap_call(tool: &str, arguments: Value) -> Sample {
    let params = json!({ "name": tool, "arguments": arguments });
    let (response, bytes) = call("tools/call", &params);
    let result = &response["result"];
    if !response["error"].is_null() || result.is_null() {
        panic!(
            "{tool}: JSON-RPC error instead of a result: {}",
            response["error"]
        );
    }
    if result["isError"] == true {
        panic!(
            "{tool}: the response is isError, so this run would time a refusal, not the work: {}",
            result["content"][0]["text"]
        );
    }
    let payload = &result["structuredContent"];
    let passed = common::require_no_failed_facets(tool, payload);
    assert_eq!(
        payload["available"],
        Value::Bool(true),
        "{tool}: expected populated DevMap store (available=true), got: {payload}"
    );
    let items_count: u64 = match tool {
        "devmap_status" => {
            let files = payload["total_files"]
                .as_u64()
                .or_else(|| payload["files"].as_u64())
                .unwrap_or(0);
            assert!(
                files > 0,
                "devmap_status: expected populated total_files > 0, got: {payload}"
            );
            files
        }
        "devmap_search" => {
            let hits = payload["items"]
                .as_array()
                .or_else(|| payload["results"].as_array())
                .map(|a| a.len() as u64)
                .unwrap_or(0);
            assert!(
                hits > 0,
                "devmap_search: expected non-empty items, got: {payload}"
            );
            hits
        }
        "devmap_neighbors" => {
            let entries = payload["targets"]
                .as_array()
                .or_else(|| payload["neighbors"].as_array())
                .or_else(|| payload["items"].as_array())
                .map(|a| a.len() as u64)
                .unwrap_or(0);
            assert!(
                entries > 0,
                "devmap_neighbors: expected non-empty neighbor entries, got: {payload}"
            );
            entries
        }
        _ => 1,
    };
    Sample::default()
        .counter("facets_ok", passed)
        .counter("items", items_count)
        .metric("bytes", bytes as f64)
}

/// Seeds a populated DevMap SQLite store for the 400-file generated fixture so
/// `devmap_status`, `devmap_search`, and `devmap_neighbors` measure realistic
/// indexed-repository query latency rather than an empty map.
fn seed_devmap_store(repo: &std::path::Path, spec: &Spec) {
    let repo_str = repo.to_str().expect("fixture path is UTF-8");
    let db_path = waylode_lib::codeintel::devmap_db_path(repo_str);
    std::fs::create_dir_all(db_path.parent().expect("db parent")).expect("mkdir devmap dir");
    let store = devmap_store::Store::open(&db_path).expect("open devmap store");
    drop(store);

    let head = common::fixture::git(repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    let mut conn = rusqlite::Connection::open(&db_path).expect("open devmap sqlite");
    let tx = conn.transaction().expect("begin devmap seed tx");

    let total_files = spec.files;
    let total_symbols = total_files * 2;
    let total_edges = total_files * 2;

    let analysis_json = json!({
        "total_files": total_files,
        "total_symbols": total_symbols,
        "total_edges": total_edges,
        "dead_symbols": [],
        "communities": [],
        "status": "Ok",
        "unresolved_calls": 0
    })
    .to_string();

    tx.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (&head, &analysis_json, repo_str),
    )
    .expect("insert generation");

    let dirs = spec.dirs.max(1);
    let exts = ["rs", "ts", "go", "md", "json", "py", "css", "html"];
    let langs = [
        "rust",
        "typescript",
        "go",
        "markdown",
        "json",
        "python",
        "css",
        "html",
    ];

    {
        let mut ins_path = tx
            .prepare("INSERT INTO paths (id, path) VALUES (?1, ?2)")
            .expect("prepare paths");
        let mut ins_payload = tx
            .prepare(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, ?3, '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', 'v1', 'v1')",
            )
            .expect("prepare file_payloads");
        let mut ins_file_row = tx
            .prepare(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
            )
            .expect("prepare file_rows");
        let mut ins_node = tx
            .prepare(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, ?2, ?3, ?4, 'Function', ?5, ?6, 1)",
            )
            .expect("prepare payload_nodes");
        let mut ins_fts = tx
            .prepare(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .expect("prepare nodes_fts");

        for index in 0..total_files {
            let file_id = (index + 1) as i64;
            let ext = exts[index % 8];
            let lang = langs[index % 8];
            let rel = format!("d{:03}/f{index:06}.{ext}", index % dirs);
            let content = std::fs::read_to_string(repo.join(&rel)).unwrap_or_default();
            let hash = devmap_extract::source_identity(&content) as i64;
            let span_end = (content.len().min(120)).max(20) as i64;

            ins_path.execute((file_id, &rel)).expect("insert path");
            ins_payload
                .execute((file_id, hash, lang))
                .expect("insert file_payload");
            ins_file_row.execute([file_id]).expect("insert file_row");

            let primary = format!("bench_sym_{index:06}");
            let helper = format!("bench_helper_{index:06}");
            for (ord, name) in [(0i64, &primary), (1i64, &helper)] {
                let qname = format!("d{:03}::{name}", index % dirs);
                ins_node
                    .execute((file_id, ord, name, &qname, ord * 20, span_end))
                    .expect("insert payload_node");
                let fts_rowid = (file_id << 24) | ord;
                ins_fts
                    .execute((fts_rowid, name, &qname, &rel))
                    .expect("insert fts");
            }
        }
    }

    // Create deterministic call edges across the 400 files (chain + cross-directory fan-out).
    tx.execute_batch(include_str!("../tests/fixtures/devmap_edge_rows.sql"))
        .expect("ensure edge_rows table");
    {
        let mut ins_edge = tx
            .prepare(
                "INSERT INTO edge_rows
                   (edge_id, source_file_id, target_file_id,
                    source_symbol, target_symbol, edge_kind, confidence,
                    valid_from, valid_to)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'Calls', 0.9, 1, NULL)",
            )
            .expect("prepare edge_rows");

        let mut edge_id = 0i64;
        for index in 0..total_files {
            let src_file = (index + 1) as i64;
            let next_idx = (index + 1) % total_files;
            let fan_idx = (index + 17) % total_files;
            let src_sym = format!("bench_sym_{index:06}");
            let next_sym = format!("bench_sym_{next_idx:06}");
            let fan_helper = format!("bench_helper_{fan_idx:06}");

            ins_edge
                .execute((
                    edge_id,
                    src_file,
                    (next_idx + 1) as i64,
                    &src_sym,
                    &next_sym,
                ))
                .expect("insert chain edge");
            edge_id += 1;

            ins_edge
                .execute((
                    edge_id,
                    src_file,
                    (fan_idx + 1) as i64,
                    &src_sym,
                    &fan_helper,
                ))
                .expect("insert fan edge");
            edge_id += 1;
        }
    }

    tx.execute(
        "INSERT INTO build_history
           (generation_id, built_at, head_sha, files, symbols, edges,
            dead_confident, dead_ambiguous, parse_failed, languages_covered,
            build_ms, db_bytes)
         VALUES (1, 0.0, ?1, ?2, ?3, ?4, 0, 0, 0, 8, 100, 0)",
        (
            &head,
            total_files as i64,
            total_symbols as i64,
            total_edges as i64,
        ),
    )
    .expect("insert build_history");

    tx.commit().expect("commit devmap seed tx");
}

fn protocol_case(name: &'static str, method: &'static str, params: Value) -> Case<'static> {
    Case::new(name, move || {
        let (response, bytes) = call(method, &params);
        std::hint::black_box(&response);
        Sample::default().metric("bytes", bytes as f64)
    })
}

fn main() {
    // First statement: the production spawn gate (192-spawn burst, then 8/s)
    // would otherwise be what the git-spawning rows time.
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();

    let mut report = Report::new("mcp_protocol");
    let protocol_rounds = report.opts.samples(PROTOCOL_ROUNDS);
    let work_rounds = report.opts.samples(WORK_ROUNDS);

    // ---- The repository the work rows run on.
    let temp = tempfile::tempdir().expect("temp dir");
    let explicit = std::env::var("GITPULSE_BENCH_REPO").ok();
    let spec = Spec {
        files: 400,
        dirs: 20,
        extra_commits: 30,
        touch: 4,
        linked_worktrees: 3,
    };
    let (repo, _fixture) = match &explicit {
        Some(path) => {
            common::fixture::trust_repo(std::path::Path::new(path));
            report.note(format!(
                "repository rows run on GITPULSE_BENCH_REPO={path} (explicit; not comparable across machines)"
            ));
            (path.clone(), None)
        }
        None => {
            let built = build_repo(temp.path(), &spec);
            seed_devmap_store(&built.main, &spec);
            report.note(format!(
                "repository rows run on a generated fixture: {} files in {} dirs, {} commits, {} linked worktrees, populated DevMap store, hermetic HOME",
                spec.files,
                spec.dirs,
                spec.extra_commits + 1,
                spec.linked_worktrees
            ));
            (built.path().to_string(), Some(built))
        }
    };
    report.note(format!("protocol: {}", mcp::PROTOCOL_VERSION));

    // ---- Protocol layer: no filesystem, no git. This is the overhead the
    // capability work added, and it has to stay invisible next to a git spawn.
    let trace = mcp::tools()
        .into_iter()
        .find(|t| t["name"] == "waylode_codeintel_trace")
        .expect("tool");
    let schema = trace["inputSchema"].clone();
    let good = json!({ "repo_path": "/tmp/x", "from": "a", "to": "b", "budget": 2000 });
    let bad = json!({ "repo_path": "", "from": 7, "to": "b", "budget": -1, "nope": 1 });
    let cheap = vec![
        protocol_case("server/discover", "server/discover", json!({})),
        protocol_case("tools/list", "tools/list", json!({})),
        protocol_case("resources/list", "resources/list", json!({})),
        protocol_case(
            "resources/templates/list",
            "resources/templates/list",
            json!({}),
        ),
        protocol_case("prompts/list", "prompts/list", json!({})),
        protocol_case(
            "resources/read server/manifest",
            "resources/read",
            json!({ "uri": "waylode://server/manifest" }),
        ),
        protocol_case(
            "completion/complete",
            "completion/complete",
            json!({
                "ref": { "type": "ref/prompt", "name": "waylode_preflight" },
                "argument": { "name": "repo_path", "value": "" }
            }),
        ),
        // Argument validation, the per-call tax the spec's "validate all tool
        // inputs" adds, against the largest schema in the catalog.
        Case::new("validate (accepting)", || {
            Sample::default().counter(
                "violations",
                std::hint::black_box(mcp::validate::validate(&good, &schema)).len() as u64,
            )
        }),
        Case::new("validate (rejecting)", || {
            Sample::default().counter(
                "violations",
                std::hint::black_box(mcp::validate::validate(&bad, &schema)).len() as u64,
            )
        }),
        // A rejected call must be cheap: this is the path a confused model
        // retries in a loop, and it must never cost what the real call costs.
        protocol_case(
            "tools/call rejected argument",
            "tools/call",
            json!({
                "name": "waylode_active_changes",
                "arguments": { "repo_path": "/tmp", "limit": "500" }
            }),
        ),
    ];
    let warmup = report.opts.warmup(20);
    let mut rows = interleave(cheap, protocol_rounds, warmup);

    // Start the alerts worker on the hermetic config root so `waylode_sessions`
    // sees a live `app_state` facet (`ok: true`) rather than failing the gate.
    waylode_lib::alerts::start(std::sync::Arc::new(BenchSnapshotHost));
    assert!(
        common::env::wait_until(std::time::Duration::from_secs(2), || matches!(
            waylode_lib::alerts::read_state_snapshot(),
            waylode_lib::alerts::HubStateRead::Ok(_)
        )),
        "alerts snapshot not created inside bench hermetic HOME",
    );

    // ---- Real work. These dominate; the rows above exist to show by how much.
    let mut work = vec![
        Case::new("codeintel status", || {
            checked_tool_call("waylode_status", &repo)
        }),
        Case::new("tools/call sessions", || {
            checked_tool_call("waylode_sessions", &repo)
        }),
        Case::new("tools/call collision_risk", || {
            checked_tool_call("waylode_collision_risk", &repo)
        }),
        Case::new("tools/call insights", || {
            checked_tool_call("waylode_insights", &repo)
        }),
    ];
    if explicit.is_none() {
        work.extend([
            Case::new("devmap_status", || {
                checked_devmap_call("devmap_status", json!({ "repo_path": repo }))
            }),
            Case::new("devmap_search", || {
                checked_devmap_call(
                    "devmap_search",
                    json!({ "repo_path": repo, "query": "bench_sym_0000" }),
                )
            }),
            Case::new("devmap_neighbors", || {
                checked_devmap_call(
                    "devmap_neighbors",
                    json!({ "repo_path": repo, "targets": ["bench_sym_000010"] }),
                )
            }),
        ]);
    }
    rows.extend(interleave(work, work_rounds, report.opts.warmup(3)));

    // The spawn gate is lifted, so its report is not the evidence; git's own
    // trace2 is. One insights call, counted in its own untimed pass.
    let (_, processes) = count_git_processes(|| checked_tool_call("waylode_insights", &repo));
    if let Some(row) = rows.iter_mut().find(|r| r.name == "tools/call insights") {
        row.counters.insert("git_processes", processes);
    }
    report.note(format!(
        "one insights call starts {processes} git processes (git trace2, counted in a separate untimed pass)"
    ));

    let (_, sessions_processes) =
        count_git_processes(|| checked_tool_call("waylode_sessions", &repo));
    assert_eq!(
        sessions_processes, 0,
        "waylode_sessions must spawn zero git processes"
    );
    if let Some(row) = rows.iter_mut().find(|r| r.name == "tools/call sessions") {
        row.counters.insert("git_processes", sessions_processes);
    }
    report.note(format!(
        "one sessions call starts {sessions_processes} git processes (git trace2, counted in a separate untimed pass)"
    ));

    // A protocol-only call has to be negligible against a call that touches
    // git. Reporting the ratio is the point: an absolute number means nothing
    // without knowing what it is being hidden behind.
    let min_of = |name: &str| rows.iter().find(|r| r.name == name).map(|r| r.min());
    if let (Some(protocol), Some(work)) = (min_of("tools/list"), min_of("tools/call insights")) {
        if !protocol.is_zero() && !work.is_zero() {
            report.note(format!(
                "tools/list is {:.0}x cheaper than one insights call (min {:.1?} vs {:.1?})",
                work.as_secs_f64() / protocol.as_secs_f64(),
                protocol,
                work
            ));
        }
    }
    report.note(
        "tools/call emits its payload twice (compact content[0].text and raw \
         structuredContent) as the spec asks, fitted to the frame budget; the `bytes` \
         metric counts both"
            .to_string(),
    );
    report.extend(rows);
    report.finish();
}
