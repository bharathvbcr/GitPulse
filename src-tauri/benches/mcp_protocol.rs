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

use common::fixture::{build_repo, count_git_processes, git, Spec};
use common::{interleave, Case, Report, Sample};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Instant;
use waylode_lib::engine::worktree::{add_worktree_with_devmap, DevmapMode, DevmapOutcome};
use waylode_lib::mcp::{self, Era, JsonRpcRequest};
use waylode_lib::procguard::LockedSpawn;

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

fn checked_tool_call_with_args(tool: &str, arguments: Value) -> (Value, Sample) {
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
    let payload = result["structuredContent"].clone();
    let passed = common::require_no_failed_facets(tool, &payload);
    let sample = Sample::default()
        .counter("facets_ok", passed)
        .metric("bytes", bytes as f64);
    (payload, sample)
}

fn checked_tool_call(tool: &str, repo: &str) -> Sample {
    checked_tool_call_with_args(tool, json!({ "repo_path": repo })).1
}

fn checked_codeintel_call(tool: &str, arguments: Value) -> Sample {
    let (payload, sample) = checked_tool_call_with_args(tool, arguments);
    let available = payload
        .get("available")
        .and_then(Value::as_bool)
        .or_else(|| {
            payload
                .get("response")
                .and_then(|r| r.get("available"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false);
    assert!(
        available,
        "{tool}: codeintel response was unavailable, so this run would time a fallback instead of the store: {payload}"
    );
    sample
}

fn seed_devmap_and_stacked_fixture(main: &Path, stacked_wt: &Path) -> String {
    std::fs::create_dir_all(main.join("src")).expect("mkdir src");
    std::fs::create_dir_all(main.join("tests")).expect("mkdir tests");
    std::fs::write(
        main.join("Cargo.toml"),
        "[package]\nname = \"bench-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(
        main.join("src/core.rs"),
        "pub struct CoreEngine;\nimpl CoreEngine {\n    pub fn compute(&self, x: u32) -> u32 { x + 1 }\n}\npub fn core_helper(x: u32) -> u32 {\n    let engine = CoreEngine;\n    engine.compute(x)\n}\n",
    )
    .expect("write src/core.rs");
    std::fs::write(
        main.join("src/lib.rs"),
        "pub mod core;\npub fn run_service(x: u32) -> u32 {\n    core::core_helper(x) * 2\n}\n",
    )
    .expect("write src/lib.rs");
    std::fs::write(
        main.join("tests/service_test.rs"),
        "#[test]\nfn test_run_service() {\n    assert_eq!(bench_fixture::run_service(2), 6);\n}\n",
    )
    .expect("write tests/service_test.rs");
    git(main, &["add", "-A"]);
    git(
        main,
        &["commit", "-q", "-m", "feat: add rust fixture symbols"],
    );

    // Second commit on src/core.rs so `waylode_codeintel_suspects` with `HEAD~1`
    // has a real commit in the blame window.
    std::fs::write(
        main.join("src/core.rs"),
        "pub struct CoreEngine;\nimpl CoreEngine {\n    pub fn compute(&self, x: u32) -> u32 { x + 2 }\n}\npub fn core_helper(x: u32) -> u32 {\n    let engine = CoreEngine;\n    engine.compute(x)\n}\n",
    )
    .expect("update src/core.rs");
    git(main, &["add", "src/core.rs"]);
    git(
        main,
        &["commit", "-q", "-m", "fix: bump CoreEngine::compute"],
    );

    let devmap = std::env::var("GITPULSE_DEVMAP_BIN").unwrap_or_else(|_| "devmap".to_string());
    let built = std::process::Command::new(&devmap)
        .args(["build", "--manifest"])
        .current_dir(main)
        .output_locked()
        .unwrap_or_else(|e| panic!("cannot run `{devmap} build --manifest`: {e}"));
    assert!(
        built.status.success(),
        "`{devmap} build --manifest` failed ({}): {}",
        built.status,
        String::from_utf8_lossy(&built.stderr)
    );
    assert!(
        devmap_query::paths::store_path(main).is_file(),
        "devmap build left no store in {}",
        main.display()
    );

    let main_str = main.to_str().expect("main path UTF-8");
    let wt_str = stacked_wt.to_str().expect("stacked worktree path UTF-8");
    let created = add_worktree_with_devmap(
        main_str,
        wt_str,
        Some("bench/stacked"),
        None,
        false,
        None,
        false,
        DevmapMode::Stacked,
    )
    .expect("add_worktree_with_devmap Stacked");
    assert_eq!(
        created.devmap,
        DevmapOutcome::Provisioned { zero_copy: true },
        "expected Stacked zero-copy DevMap lease on benchmark worktree"
    );
    let lease = devmap_query::paths::state_dir(stacked_wt).join("codeintel/stack_lease.json");
    assert!(
        lease.is_file(),
        "expected stack_lease.json at {}",
        lease.display()
    );

    // Dirty a file in the stacked worktree and sync its overlay so Layer 2 radar
    // and StackedStore codeintel queries exercise live overlay + base reads.
    std::fs::write(
        stacked_wt.join("src/lib.rs"),
        "pub mod core;\npub fn run_service(x: u32) -> u32 {\n    core::core_helper(x) * 3\n}\n",
    )
    .expect("dirty stacked worktree");
    waylode_lib::codeintel::sync_worktree_overlay(wt_str).expect("sync stacked overlay");

    // Seed Layer 1 file claims and A2A peers so radar and A2A tools run real work.
    let pid = std::process::id();
    checked_tool_call_with_args(
        "waylode_agent_register",
        json!({
            "repo_path": main_str,
            "peer_id": "bench-sender",
            "provider": "claude",
            "surface": "external_cli",
            "branch": "main",
            "pid": pid
        }),
    );
    checked_tool_call_with_args(
        "waylode_agent_register",
        json!({
            "repo_path": main_str,
            "peer_id": "bench-receiver",
            "provider": "codex",
            "surface": "external_cli",
            "branch": "bench/stacked",
            "pid": pid
        }),
    );
    let _ = waylode_lib::engine::agent_bus::register_or_update_lane(
        main_str,
        "bench-sender",
        "main",
        Some(main_str),
        &[],
        &["src/core.rs".to_string()],
        &[],
    );
    let _ = waylode_lib::engine::agent_bus::register_or_update_lane(
        main_str,
        "bench-receiver",
        "bench/stacked",
        Some(wt_str),
        &[],
        &["src/core.rs".to_string()],
        &[],
    );

    wt_str.to_string()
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
    let (repo, stacked_wt, _fixture) = match &explicit {
        Some(path) => {
            common::fixture::trust_repo(Path::new(path));
            report.note(format!(
                "repository rows run on GITPULSE_BENCH_REPO={path} (explicit; not comparable across machines)"
            ));
            (path.clone(), path.clone(), None)
        }
        None => {
            let built = build_repo(temp.path(), &spec);
            let stacked_dir = temp.path().join("wt_stacked");
            let stacked_path = seed_devmap_and_stacked_fixture(&built.main, &stacked_dir);
            report.note(format!(
                "repository rows run on a generated fixture: {} files in {} dirs, {} commits, {} linked worktrees + 1 DevmapMode::Stacked worktree, real devmap build --manifest store, hermetic HOME",
                spec.files,
                spec.dirs,
                spec.extra_commits + 3,
                spec.linked_worktrees
            ));
            (built.path().to_string(), stacked_path, Some(built))
        }
    };
    report.note(format!("protocol: {}", mcp::PROTOCOL_VERSION));

    // ---- Protocol layer: no filesystem, no git. This is the overhead the
    // capability work added, and it has to stay invisible next to a git spawn.
    let trace = mcp::tools()
        .into_iter()
        .find(|t| t["name"] == "waylode_codeintel_trace")
        .expect("waylode_codeintel_trace tool");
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
            json!({ "uri": "gitpulse://server/manifest" }),
        ),
        protocol_case(
            "completion/complete",
            "completion/complete",
            json!({
                "ref": { "type": "ref/prompt", "name": "gitpulse_preflight" },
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
                "name": "gitpulse_active_changes",
                "arguments": { "repo_path": "/tmp", "limit": "500" }
            }),
        ),
    ];
    let warmup = report.opts.warmup(20);
    let mut rows = interleave(cheap, protocol_rounds, warmup);

    // Start the alerts worker on the hermetic config root so `gitpulse_sessions`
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
    let send_seq = std::cell::Cell::new(0u64);
    let merge_seq = std::cell::Cell::new(0u64);
    let main_dir = PathBuf::from(&repo);
    let merge_target_base = git(&main_dir, &["rev-parse", "HEAD"]).trim().to_string();
    git(
        &main_dir,
        &["branch", "-f", "bench/land-target", &merge_target_base],
    );

    let work = vec![
        Case::new("codeintel status", || {
            checked_tool_call("gitpulse_status", &repo)
        }),
        Case::new("tools/call sessions", || {
            checked_tool_call("gitpulse_sessions", &repo)
        }),
        Case::new("tools/call collision_risk", || {
            checked_tool_call("gitpulse_collision_risk", &repo)
        }),
        Case::new("tools/call insights", || {
            checked_tool_call("gitpulse_insights", &repo)
        }),
        Case::new("tools/call waylode_agent_send", || {
            let n = send_seq.get() + 1;
            send_seq.set(n);
            checked_tool_call_with_args(
                "waylode_agent_send",
                json!({
                    "repo_path": repo,
                    "from_peer": "bench-sender",
                    "to_peer": "bench-receiver",
                    "body": format!("bench ping {n}"),
                    "kind": "note"
                }),
            )
            .1
        }),
        Case::new("tools/call waylode_agent_inbox", || {
            checked_tool_call_with_args(
                "waylode_agent_inbox",
                json!({
                    "repo_path": repo,
                    "for_peer": "bench-receiver",
                    "limit": 20
                }),
            )
            .1
        }),
        Case::new("tools/call waylode_worktree_merge_batch", || {
            let n = merge_seq.get() + 1;
            merge_seq.set(n);
            // Reset the dedicated landing target and create a fresh clean lane
            // commit outside the timed window so every sample lands real work.
            git(
                &main_dir,
                &["branch", "-f", "bench/land-target", &merge_target_base],
            );
            let branch = format!("bench/land-lane-{n}");
            let lane_wt = temp.path().join(format!("land_wt_{n}"));
            let lane_wt_str = lane_wt.to_str().expect("lane wt UTF-8");
            git(
                &main_dir,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &branch,
                    lane_wt_str,
                    &merge_target_base,
                ],
            );
            std::fs::write(
                lane_wt.join(format!("bench_land_{n}.txt")),
                format!("land payload {n}\n"),
            )
            .expect("write land file");
            git(&lane_wt, &["add", "."]);
            git(
                &lane_wt,
                &["commit", "-q", "-m", &format!("feat: land {n}")],
            );

            let started = Instant::now();
            let (payload, sample) = checked_tool_call_with_args(
                "waylode_worktree_merge_batch",
                json!({
                    "repo_path": repo,
                    "target_branch": "bench/land-target",
                    "lanes": [{ "branch": branch }]
                }),
            );
            let elapsed = started.elapsed();
            let landed_count = payload["outcomes"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter(|o| o["status"].as_str() == Some("landed"))
                        .count() as u64
                })
                .unwrap_or(0);
            assert_eq!(
                landed_count, 1,
                "waylode_worktree_merge_batch did not land lane: {payload}"
            );

            git(&main_dir, &["worktree", "remove", "--force", lane_wt_str]);
            let _ = std::fs::remove_dir_all(&lane_wt);
            git(&main_dir, &["branch", "-q", "-D", &branch]);
            sample.counter("landed", landed_count).elapsed(elapsed)
        }),
        Case::new("tools/call waylode_worktree_radar", || {
            let (payload, sample) =
                checked_tool_call_with_args("waylode_worktree_radar", json!({ "repo_path": repo }));
            assert!(
                payload["csr_graph_available"].as_bool() == Some(true),
                "waylode_worktree_radar ran without CSR graph: {payload}"
            );
            sample
        }),
        Case::new("tools/call waylode_codeintel_impact_layered", || {
            checked_codeintel_call(
                "devmap_explore",
                json!({
                    "repo_path": stacked_wt,
                    "query": "core_helper",
                    "budget": 2000
                }),
            )
        }),
        Case::new("tools/call waylode_codeintel_affected_tests", || {
            checked_codeintel_call(
                "devmap_affected_tests",
                json!({
                    "repo_path": stacked_wt,
                    "targets": ["core_helper"],
                    "budget": 2000
                }),
            )
        }),
        Case::new("tools/call waylode_codeintel_suspects", || {
            checked_codeintel_call(
                "waylode_codeintel_suspects",
                json!({
                    "repo_path": stacked_wt,
                    "symptom": "run_service",
                    "since": "HEAD~1",
                    "depth": 3
                }),
            )
        }),
    ];
    rows.extend(interleave(work, work_rounds, report.opts.warmup(3)));

    // The spawn gate is lifted, so its report is not the evidence; git's own
    // trace2 is. One insights call, counted in its own untimed pass.
    let (_, processes) = count_git_processes(|| checked_tool_call("gitpulse_insights", &repo));
    if let Some(row) = rows.iter_mut().find(|r| r.name == "tools/call insights") {
        row.counters.insert("git_processes", processes);
    }
    report.note(format!(
        "one insights call starts {processes} git processes (git trace2, counted in a separate untimed pass)"
    ));

    let (_, sessions_processes) =
        count_git_processes(|| checked_tool_call("gitpulse_sessions", &repo));
    assert_eq!(
        sessions_processes, 0,
        "gitpulse_sessions must spawn zero git processes"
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
