//! Standalone research CLI binary for the async Wink drift supervisor.
//!
//! Compiled strictly behind `--features research-loop-drift-guard`.
//! Subcommands:
//!   * `watch`  — tails a Claude Code JSONL transcript via `ingest::transcript::Reader`,
//!                classifies sliding windows against a local HTTP model endpoint,
//!                and deposits recovery nudges into `agent_mailbox` (consumed by
//!                `hooks::run_peer_inbox`).
//!   * `replay` — benchmarks offline precision, recall, FPR, latency, and token cost
//!                per 100 tool calls against `SpendBreakerConfig`, `load_gate::LOOP_AT`,
//!                OpenHands `StuckDetector`, `manvi/agent/progress.go`, and a
//!                deterministic loop baseline.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use waylode_lib::research_drift_guard::baselines::{
    eval_deterministic_loop_baseline, eval_load_gate_loop, eval_manvi_progress,
    eval_openhands_stuck_detector, eval_spend_breaker, DetectorResult,
};
use waylode_lib::research_drift_guard::classifier::HttpLoopbackClassifier;
use waylode_lib::research_drift_guard::supervisor::DriftSupervisor;
use waylode_lib::research_drift_guard::window::{
    SlidingWindow, TranscriptWindowTailer, WindowEvent,
};
use waylode_lib::research_drift_guard::{
    is_runtime_enabled, DriftGuardConfig, ALLOW_REMOTE_ENV, CLASSIFIER_MODEL_ENV,
    CLASSIFIER_URL_ENV, RUNTIME_ENABLE_ENV,
};

#[derive(Deserialize)]
struct CorpusManifest {
    cases: Vec<CorpusCase>,
}

#[derive(Deserialize)]
struct CorpusCase {
    id: String,
    category: String,
    is_drift: bool,
    prompt_summary: String,
    transcript_path: String,
}

#[derive(Serialize)]
struct DetectorSummary {
    detector: String,
    tp: usize,
    fp: usize,
    tn: usize,
    fn_count: usize,
    precision: f64,
    recall: f64,
    f1: f64,
    false_positive_rate: f64,
    silent_drift_recall: f64,
    mean_latency_ms: f64,
    p95_latency_ms: u64,
    supervisor_tokens_per_100_tool_calls: f64,
}

#[derive(Serialize)]
struct CaseReplayRow {
    id: String,
    category: String,
    is_drift: bool,
    tool_calls: usize,
    results: BTreeMap<String, DetectorResult>,
}

#[derive(Serialize)]
struct ReplayReport {
    total_cases: usize,
    total_tool_calls: usize,
    summaries: Vec<DetectorSummary>,
    cases: Vec<CaseReplayRow>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        print_usage();
        return;
    }

    let code = match args[0].as_str() {
        "watch" => run_watch(&args[1..]),
        "replay" => run_replay(&args[1..]),
        other => {
            eprintln!("unknown subcommand `{other}`");
            print_usage();
            2
        }
    };
    std::process::exit(code);
}

fn print_usage() {
    eprintln!(
        "waylode-drift-supervisor (research-loop-drift-guard)\n\n\
         USAGE:\n\
           waylode-drift-supervisor watch --transcript <PATH> --prompt <TEXT> [OPTIONS]\n\
           waylode-drift-supervisor replay --corpus <MANIFEST.json> [OPTIONS]\n\n\
         OPTIONS:\n\
           --endpoint <URL>       Loopback classifier HTTP URL (or {CLASSIFIER_URL_ENV})\n\
           --model <NAME>         Classifier model name (or {CLASSIFIER_MODEL_ENV})\n\
           --mailbox-dir <DIR>    Override agent_mailbox root directory\n\
           --repo-root <DIR>      Repository root for SystemSteward provenance\n\
           --window-size <N>      Sliding window size (default 12)\n\
           --once                 Run one poll pass and exit (watch mode)\n\
           --interval-ms <MS>     Poll interval in ms (default 1000)\n\n\
         ENV:\n\
           {RUNTIME_ENABLE_ENV}=1 Required to activate watch mode\n\
           {ALLOW_REMOTE_ENV}=1   Explicitly opt in to non-loopback endpoints"
    );
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn run_watch(args: &[String]) -> i32 {
    if !is_runtime_enabled() {
        eprintln!("drift supervisor disabled: set {RUNTIME_ENABLE_ENV}=1 to opt in");
        return 0;
    }
    let Some(transcript) = flag_value(args, "--transcript") else {
        eprintln!("--transcript <PATH> is required");
        return 2;
    };
    let prompt = flag_value(args, "--prompt").unwrap_or_default();
    let endpoint = flag_value(args, "--endpoint")
        .or_else(|| std::env::var(CLASSIFIER_URL_ENV).ok())
        .unwrap_or_else(|| "http://127.0.0.1:11434/api/chat".to_string());

    let mut cfg = DriftGuardConfig::default();
    if let Some(model) = flag_value(args, "--model") {
        cfg.model = model;
    }
    if let Some(repo_root) = flag_value(args, "--repo-root") {
        cfg.repo_root = repo_root;
    }
    if let Some(ws) = flag_value(args, "--window-size").and_then(|s| s.parse().ok()) {
        cfg.window_size = ws;
    }
    let once = has_flag(args, "--once");
    let interval_ms: u64 = flag_value(args, "--interval-ms")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1000);

    let classifier = match HttpLoopbackClassifier::new(
        endpoint,
        cfg.model.clone(),
        cfg.classifier_timeout,
        cfg.allow_remote_endpoint,
    ) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("classifier config refused: {e}");
            return 2;
        }
    };

    let mailbox = if let Some(dir) = flag_value(args, "--mailbox-dir") {
        Some(waylode_lib::research_drift_guard::MailboxSink::at_dir(
            PathBuf::from(dir),
        ))
    } else {
        waylode_lib::research_drift_guard::MailboxSink::at_default()
    };

    let mut tailer =
        TranscriptWindowTailer::new(PathBuf::from(transcript), cfg.window_size, prompt);
    let mut supervisor = DriftSupervisor::new(cfg, classifier, mailbox).with_runtime_enabled(true);

    loop {
        match tailer.poll_file(once) {
            Ok(updated) => {
                for sid in updated {
                    if let Some(win) = tailer.window(&sid) {
                        if let Some(report) = supervisor.evaluate_window(win) {
                            if let Ok(line) = serde_json::to_string(&report.telemetry) {
                                println!("{line}");
                            }
                        }
                    }
                }
            }
            Err(err) => {
                eprintln!("poll error (degrading silently): {err}");
            }
        }
        if once {
            break;
        }
        std::thread::sleep(Duration::from_millis(interval_ms));
    }
    0
}

fn run_replay(args: &[String]) -> i32 {
    let Some(corpus_path) = flag_value(args, "--corpus") else {
        eprintln!("--corpus <MANIFEST.json> is required");
        return 2;
    };
    let endpoint = flag_value(args, "--endpoint")
        .or_else(|| std::env::var(CLASSIFIER_URL_ENV).ok())
        .unwrap_or_else(|| "http://127.0.0.1:11434/api/chat".to_string());

    let mut cfg = DriftGuardConfig::default();
    cfg.min_events_between_checks = 4;
    cfg.min_classify_interval = Duration::ZERO;
    cfg.nudge_cooldown = Duration::ZERO;
    cfg.nudge_cooldown_events = 6;
    if let Some(model) = flag_value(args, "--model") {
        cfg.model = model;
    }
    if let Some(ws) = flag_value(args, "--window-size").and_then(|s| s.parse().ok()) {
        cfg.window_size = ws;
    }

    let raw = match std::fs::read_to_string(&corpus_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to read corpus manifest `{corpus_path}`: {e}");
            return 1;
        }
    };
    let manifest: CorpusManifest = match serde_json::from_str(&raw) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("invalid corpus manifest JSON: {e}");
            return 1;
        }
    };

    let classifier = match HttpLoopbackClassifier::new(
        endpoint,
        cfg.model.clone(),
        cfg.classifier_timeout,
        cfg.allow_remote_endpoint,
    ) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("classifier config refused: {e}");
            return 2;
        }
    };

    let manifest_dir = PathBuf::from(&corpus_path)
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let detector_names = [
        "spend_breaker",
        "load_gate_loop",
        "openhands_stuck",
        "manvi_progress",
        "deterministic_loop",
        "wink_drift_supervisor",
    ];

    let mut rows = Vec::with_capacity(manifest.cases.len());
    let mut total_tool_calls = 0usize;
    let mut latencies: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    let mut sup_tokens: BTreeMap<&str, u64> = BTreeMap::new();

    for case in &manifest.cases {
        let tpath = if PathBuf::from(&case.transcript_path).is_absolute() {
            PathBuf::from(&case.transcript_path)
        } else {
            manifest_dir.join(&case.transcript_path)
        };
        let mut tailer = TranscriptWindowTailer::new(tpath, 1024, &case.prompt_summary);
        if let Err(e) = tailer.poll_file(true) {
            eprintln!("failed to read transcript for {}: {e}", case.id);
            return 1;
        }
        let events: Vec<WindowEvent> = tailer
            .windows()
            .values()
            .flat_map(|w| w.events.iter().cloned())
            .collect();
        let case_tool_calls = events
            .iter()
            .filter(|e| e.action == "session.edit" || e.action == "session.command")
            .count();
        total_tool_calls += case_tool_calls;

        let mut results = BTreeMap::new();
        results.insert(
            "spend_breaker".to_string(),
            eval_spend_breaker(&events, 5.0),
        );
        results.insert("load_gate_loop".to_string(), eval_load_gate_loop(&events));
        results.insert(
            "openhands_stuck".to_string(),
            eval_openhands_stuck_detector(&events),
        );
        results.insert("manvi_progress".to_string(), eval_manvi_progress(&events));
        results.insert(
            "deterministic_loop".to_string(),
            eval_deterministic_loop_baseline(&events),
        );

        // Evaluate async Wink supervisor incrementally over sliding windows.
        let wink_res = eval_wink_supervisor(&events, &case.prompt_summary, &cfg, &classifier);
        results.insert("wink_drift_supervisor".to_string(), wink_res);

        for name in detector_names {
            if let Some(r) = results.get(name) {
                latencies.entry(name).or_default().push(r.latency_ms);
                *sup_tokens.entry(name).or_default() += r.supervisor_tokens;
            }
        }

        rows.push(CaseReplayRow {
            id: case.id.clone(),
            category: case.category.clone(),
            is_drift: case.is_drift,
            tool_calls: case_tool_calls,
            results,
        });
    }

    let mut summaries = Vec::new();
    for name in detector_names {
        let mut tp = 0usize;
        let mut fp = 0usize;
        let mut tn = 0usize;
        let mut fn_count = 0usize;
        let mut silent_total = 0usize;
        let mut silent_caught = 0usize;

        for row in &rows {
            let triggered = row.results.get(name).map(|r| r.triggered).unwrap_or(false);
            match (row.is_drift, triggered) {
                (true, true) => tp += 1,
                (false, true) => fp += 1,
                (false, false) => tn += 1,
                (true, false) => fn_count += 1,
            }
            if row.category == "silent_semantic_drift" || row.category == "specification_drift" {
                silent_total += 1;
                if triggered {
                    silent_caught += 1;
                }
            }
        }

        let precision = if tp + fp > 0 {
            tp as f64 / (tp + fp) as f64
        } else {
            0.0
        };
        let recall = if tp + fn_count > 0 {
            tp as f64 / (tp + fn_count) as f64
        } else {
            0.0
        };
        let f1 = if precision + recall > 0.0 {
            2.0 * precision * recall / (precision + recall)
        } else {
            0.0
        };
        let fpr = if fp + tn > 0 {
            fp as f64 / (fp + tn) as f64
        } else {
            0.0
        };
        let silent_drift_recall = if silent_total > 0 {
            silent_caught as f64 / silent_total as f64
        } else {
            0.0
        };

        let mut lats = latencies.remove(name).unwrap_or_default();
        lats.sort_unstable();
        let mean_lat = if lats.is_empty() {
            0.0
        } else {
            lats.iter().sum::<u64>() as f64 / lats.len() as f64
        };
        let p95_lat = if lats.is_empty() {
            0
        } else {
            let idx = ((lats.len() as f64 * 0.95).ceil() as usize)
                .saturating_sub(1)
                .min(lats.len() - 1);
            lats[idx]
        };
        let tokens = sup_tokens.remove(name).unwrap_or(0);
        let tokens_per_100 = if total_tool_calls > 0 {
            (tokens as f64) * 100.0 / (total_tool_calls as f64)
        } else {
            0.0
        };

        summaries.push(DetectorSummary {
            detector: name.to_string(),
            tp,
            fp,
            tn,
            fn_count,
            precision,
            recall,
            f1,
            false_positive_rate: fpr,
            silent_drift_recall,
            mean_latency_ms: mean_lat,
            p95_latency_ms: p95_lat,
            supervisor_tokens_per_100_tool_calls: tokens_per_100,
        });
    }

    let report = ReplayReport {
        total_cases: rows.len(),
        total_tool_calls,
        summaries,
        cases: rows,
    };
    match serde_json::to_string_pretty(&report) {
        Ok(json) => {
            println!("{json}");
            0
        }
        Err(e) => {
            eprintln!("failed to serialize replay report: {e}");
            1
        }
    }
}

fn eval_wink_supervisor(
    events: &[WindowEvent],
    prompt_summary: &str,
    cfg: &DriftGuardConfig,
    classifier: &HttpLoopbackClassifier,
) -> DetectorResult {
    let mut supervisor =
        DriftSupervisor::new(cfg.clone(), classifier.clone(), None).with_runtime_enabled(true);
    let sid = events
        .first()
        .map(|e| e.session_id.clone())
        .unwrap_or_else(|| "replay-session".to_string());
    let mut win = SlidingWindow::new(sid, prompt_summary, cfg.window_size);
    let now_mono = Instant::now();
    let now_wall = SystemTime::now();

    let mut triggered = false;
    let mut trigger_seq = None;
    let mut trigger_reason = String::new();
    let mut total_latency_ms = 0u64;
    let mut checks = 0u64;
    let mut total_tokens = 0u64;

    for ev in events {
        win.total_events += 1;
        win.cumulative_usage.input = win.cumulative_usage.input.saturating_add(ev.input_tokens);
        win.cumulative_usage.output = win.cumulative_usage.output.saturating_add(ev.output_tokens);
        win.cumulative_usage.cache_read = win
            .cumulative_usage
            .cache_read
            .saturating_add(ev.cache_read_tokens);
        win.cumulative_usage.cache_creation = win
            .cumulative_usage
            .cache_creation
            .saturating_add(ev.cache_creation_tokens);
        if win.events.len() >= win.max_len {
            win.events.pop_front();
        }
        win.events.push_back(ev.clone());

        if let Some(rep) = supervisor.evaluate_window_at(&win, now_mono, now_wall) {
            checks += 1;
            total_latency_ms = total_latency_ms.saturating_add(rep.telemetry.classifier_latency_ms);
            total_tokens = rep.telemetry.cumulative_supervisor_tokens;
            if rep.telemetry.nudge_enqueued && !triggered {
                triggered = true;
                trigger_seq = Some(ev.seq);
                trigger_reason = format!(
                    "{}: {}",
                    rep.telemetry.verdict.as_str(),
                    rep.telemetry.trigger_reason
                );
            }
        }
    }

    DetectorResult {
        triggered,
        trigger_seq,
        reason: trigger_reason,
        latency_ms: if checks > 0 {
            total_latency_ms / checks
        } else {
            0
        },
        supervisor_tokens: total_tokens,
    }
}
