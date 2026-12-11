//! Manvi transcript and budget-ledger ingestion.
//!
//! Reads two local artifacts produced by standalone Manvi CLI runs:
//! 1. NDJSON `ui.Event` streams (`manvi/ui/event.go`: `session.start`,
//!    `turn.usage`, `by_model`, `cost_nano_usd`, `unpriced_steps`).
//! 2. Persisted cross-process `budget.Snapshot` files
//!    (`manvi/llm/budget/budget.go`: `spent_nano_usd`, `retained_nano_usd`,
//!    `in_flight`), opened strictly read-only without ever touching Manvi's
//!    `.lock` sidecar file (Manvi commits snapshots atomically via temp-file +
//!    rename, so lock-free reads never block or corrupt concurrent Manvi runs).

use std::collections::HashSet;
use std::io::{BufRead as _, Read as _};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::source::{Parsed, RecordParser, SourceRoot, SourceRoots, TranscriptSource};
use super::transcript::{TokenUsage, ToolCall, USAGE_TOOL};

/// Maximum size of a Manvi `budget.Snapshot` file (`maxLedgerBytes` in `budget.go`).
const MAX_SNAPSHOT_BYTES: u64 = 1 << 20;
/// Maximum bytes read from a single line during `recognises` / `recover`.
const MAX_PROBE_LINE_BYTES: u64 = 64 * 1024;
/// Maximum size of a `ui.Event` JSONL file scanned directly in state-dir fallback.
const MAX_EVENT_LOG_BYTES: u64 = 16 << 20;
/// Supported `budget.Snapshot` schema version (`schemaVersion` in `budget.go`).
pub const MANVI_BUDGET_SCHEMA_VERSION: u32 = 2;

/// Thread-local root override for hermetic tests of [`ManviSource`].
#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod test_manvi_root {
    use std::cell::RefCell;
    use std::path::PathBuf;

    thread_local! {
        static ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(super) fn get() -> Option<PathBuf> {
        ROOT.with(|cell| cell.borrow().clone())
    }

    pub(crate) struct Guard(Option<PathBuf>);

    impl Drop for Guard {
        fn drop(&mut self) {
            ROOT.with(|cell| *cell.borrow_mut() = self.0.take());
        }
    }

    pub(crate) fn set(path: PathBuf) -> Guard {
        let prev = ROOT.with(|cell| cell.borrow_mut().replace(path));
        Guard(prev)
    }
}

/// One in-flight reservation recorded inside Manvi's `budget.Snapshot`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ManviBudgetAttempt {
    pub id: u64,
    pub model: String,
    pub state: String,
    pub reserved_nano_usd: u64,
    #[serde(default)]
    pub pid: i64,
    #[serde(default)]
    pub started_unix: i64,
}

/// Read-only view of Manvi's persisted `budget.Snapshot` (`manvi/llm/budget/budget.go`).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ManviBudgetSnapshot {
    pub schema_version: u32,
    pub spent_nano_usd: u64,
    pub retained_nano_usd: u64,
    #[serde(default)]
    pub settled: u64,
    #[serde(default)]
    pub retained_attempts: u64,
    #[serde(default)]
    pub refused_attempts: u64,
    #[serde(default)]
    pub overruns: u64,
    #[serde(default)]
    pub next_id: u64,
    #[serde(default)]
    pub in_flight: Vec<ManviBudgetAttempt>,
}

impl ManviBudgetSnapshot {
    /// Authoritative settled + retained nanodollar spend persisted in the ledger.
    pub fn total_spent_nano_usd(&self) -> u64 {
        self.spent_nano_usd.saturating_add(self.retained_nano_usd)
    }

    /// Total in-flight reserved nanodollars.
    pub fn in_flight_nano_usd(&self) -> u64 {
        self.in_flight
            .iter()
            .fold(0u64, |acc, a| acc.saturating_add(a.reserved_nano_usd))
    }
}

/// Reads Manvi's `budget.Snapshot` strictly read-only without touching `.lock`.
///
/// Returns `None` if the file does not exist, exceeds `MAX_SNAPSHOT_BYTES`,
/// cannot be parsed, or has an unsupported `schema_version`.
pub fn read_budget_snapshot(path: &Path) -> Option<ManviBudgetSnapshot> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SNAPSHOT_BYTES {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut raw = Vec::new();
    file.take(MAX_SNAPSHOT_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_SNAPSHOT_BYTES {
        return None;
    }
    let snap: ManviBudgetSnapshot = serde_json::from_slice(&raw).ok()?;
    if snap.schema_version != MANVI_BUDGET_SCHEMA_VERSION {
        return None;
    }
    Some(snap)
}

/// Resolves Manvi's default user configuration directory (`<UserConfigDir>/manvi`),
/// honoring `home_hidden` in tests so hermetic canaries stay isolated.
fn manvi_default_config_dir() -> Option<PathBuf> {
    let home = super::dirs_home()?;
    #[cfg(target_os = "macos")]
    {
        Some(
            home.join("Library")
                .join("Application Support")
                .join("manvi"),
        )
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        Some(base.join("manvi"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        Some(base.join("manvi"))
    }
}

/// Resolves Manvi's state directory for a repository, mirroring `grants::grants_path`.
pub fn manvi_state_dir(repo_path: &str) -> PathBuf {
    match std::env::var_os("MANVI_STATE_DIR").filter(|v| !v.is_empty()) {
        Some(dir) if Path::new(&dir).is_absolute() => PathBuf::from(dir),
        Some(dir) => Path::new(repo_path).join(dir),
        None => Path::new(repo_path).join(".devcouncil"),
    }
}

/// Candidate `budget.Snapshot` paths for a repository and optional explicit state dir.
pub fn budget_snapshot_paths(repo_path: &str, state_dir_override: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    if let Some(dir) = state_dir_override {
        push_unique(dir.join("budget").join("anthropic.json"));
        push_unique(dir.join("anthropic.json"));
        return out;
    }
    if let Some(raw) = std::env::var_os("MANVI_ANTHROPIC_BUDGET_LEDGER").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            push_unique(p);
        }
    }
    let state = manvi_state_dir(repo_path);
    push_unique(state.join("budget").join("anthropic.json"));
    push_unique(state.join("anthropic.json"));
    if let Some(cfg) = manvi_default_config_dir() {
        push_unique(cfg.join("budget").join("anthropic.json"));
    }
    out
}

/// Wire shape of `ui.ModelUsage` (`manvi/ui/event.go:L201-L211`).
#[derive(Debug, Clone, Deserialize)]
struct ManviModelUsageWire {
    model: String,
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    reasoning_tokens: u64,
    #[serde(default)]
    cache_read_tokens: u64,
    #[serde(default)]
    cache_write_tokens: u64,
    #[serde(default)]
    cache_write_1h_tokens: u64,
    #[serde(default)]
    web_search_requests: u64,
    #[serde(default)]
    cost_nano_usd: u64,
    #[serde(default)]
    unpriced_steps: u64,
}

/// Wire shape of `ui.Event` (`manvi/ui/event.go:L86-L198`).
#[derive(Debug, Clone, Deserialize)]
struct ManviEventWire {
    kind: String,
    #[serde(default)]
    at: String,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    reasoning_tokens: u64,
    #[serde(default)]
    cache_read_tokens: u64,
    #[serde(default)]
    cache_write_tokens: u64,
    #[serde(default)]
    cache_write_1h_tokens: u64,
    #[serde(default)]
    web_search_requests: u64,
    #[serde(default)]
    cost_nano_usd: u64,
    #[serde(default)]
    unpriced_steps: u64,
    #[serde(default)]
    by_model: Vec<ManviModelUsageWire>,
}

/// Strips a `"provider/"` prefix (e.g. `"anthropic/claude-opus-5-5"` -> `"claude-opus-5-5"`).
pub(crate) fn strip_provider_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.split_once('/') {
        Some((_, model)) if !model.trim().is_empty() => model.trim().to_string(),
        _ => trimmed.to_string(),
    }
}

fn is_manvi_event_kind(kind: &str) -> bool {
    matches!(
        kind,
        "session.start"
            | "turn.start"
            | "assistant.text"
            | "assistant.reasoning"
            | "tool.start"
            | "tool.result"
            | "approval.request"
            | "approval.decided"
            | "policy.decision"
            | "lease.change"
            | "turn.usage"
            | "turn.end"
            | "run.report"
            | "error"
            | "notice"
            | "harness.message"
            | "step.usage"
            | "verify.report"
            | "diagnostic"
    )
}

fn recognises_manvi_jsonl(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader
            .by_ref()
            .take(MAX_PROBE_LINE_BYTES)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => return false,
            Ok(_) if line.iter().all(u8::is_ascii_whitespace) => continue,
            Ok(_) => break,
        }
    }
    let Ok(text) = std::str::from_utf8(&line) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    val.get("kind")
        .and_then(|v| v.as_str())
        .is_some_and(is_manvi_event_kind)
        && val.get("at").and_then(|v| v.as_str()).is_some()
}

/// Stateful line parser for one Manvi `ui.Event` NDJSON stream.
#[derive(Default)]
pub struct ManviParser {
    session_id: String,
    cwd: String,
    model: String,
    turn_seq: u64,
    fallback_session_id: String,
}

impl ManviParser {
    pub fn for_path(path: &Path) -> Self {
        let fallback_session_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(|s| format!("manvi-{s}"))
            .unwrap_or_else(|| "manvi-session".to_string());
        Self {
            fallback_session_id,
            ..Self::default()
        }
    }

    fn recover(&mut self, path: &Path, start: u64) {
        let Ok(file) = std::fs::File::open(path) else {
            return;
        };
        let mut reader = std::io::BufReader::new(file.take(start));
        let mut line = Vec::new();
        let mut read = 0u64;
        while read < start {
            line.clear();
            let Ok(n) = reader
                .by_ref()
                .take(MAX_PROBE_LINE_BYTES)
                .read_until(b'\n', &mut line)
            else {
                break;
            };
            if n == 0 {
                break;
            }
            read += n as u64;
            let Ok(text) = std::str::from_utf8(&line) else {
                continue;
            };
            if text.contains("\"session.start\"") || text.contains("\"turn.usage\"") {
                if let Ok(ev) = serde_json::from_str::<ManviEventWire>(text.trim()) {
                    if ev.kind == "session.start" {
                        self.note_session_start(&ev);
                    } else if ev.kind == "turn.usage" {
                        self.turn_seq += 1;
                    }
                }
            }
        }
    }

    fn note_session_start(&mut self, ev: &ManviEventWire) {
        if !ev.session_id.trim().is_empty() {
            self.session_id = ev.session_id.trim().to_string();
        }
        if !ev.model.trim().is_empty() {
            self.model = strip_provider_prefix(&ev.model);
        }
        let candidate_cwd = if !ev.cwd.trim().is_empty() {
            ev.cwd.trim()
        } else {
            ev.path.trim()
        };
        if !candidate_cwd.is_empty() {
            self.cwd = candidate_cwd.to_string();
        }
    }

    /// Parses one NDJSON line into zero or more [`ToolCall`] (`USAGE_TOOL`) records.
    pub(super) fn parse_event_line(&mut self, line: &str) -> Parsed {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Parsed::nothing();
        }
        let Ok(ev) = serde_json::from_str::<ManviEventWire>(trimmed) else {
            return Parsed::skipped();
        };
        if !is_manvi_event_kind(&ev.kind) {
            return Parsed::skipped();
        }
        match ev.kind.as_str() {
            "session.start" => {
                self.note_session_start(&ev);
                Parsed::nothing()
            }
            // `step.usage` is wire-only and already rolled up into `turn.usage`
            // (see `manvi/ui/event.go:L53-L55`), so ignore it to prevent double-counting.
            "step.usage" => Parsed::nothing(),
            "turn.usage" => {
                self.turn_seq += 1;
                let session_id = if !ev.session_id.trim().is_empty() {
                    ev.session_id.trim().to_string()
                } else if !self.session_id.is_empty() {
                    self.session_id.clone()
                } else {
                    self.fallback_session_id.clone()
                };
                let cwd = if !ev.cwd.trim().is_empty() {
                    ev.cwd.trim().to_string()
                } else if !ev.path.trim().is_empty() {
                    ev.path.trim().to_string()
                } else {
                    self.cwd.clone()
                };
                let ts_utc = if !ev.at.trim().is_empty() {
                    ev.at.trim().to_string()
                } else {
                    crate::ledger::ids::iso8601_utc(crate::ledger::ids::now_millis())
                };
                let mut calls = Vec::new();
                if !ev.by_model.is_empty() {
                    for (idx, m) in ev.by_model.iter().enumerate() {
                        let model = strip_provider_prefix(&m.model);
                        let uncached_input = m
                            .input_tokens
                            .saturating_sub(m.cache_read_tokens)
                            .saturating_sub(m.cache_write_tokens);
                        let has_tokens = m.input_tokens > 0
                            || m.output_tokens > 0
                            || m.cache_read_tokens > 0
                            || m.cache_write_tokens > 0
                            || m.cost_nano_usd > 0
                            || m.unpriced_steps > 0;
                        if !has_tokens {
                            continue;
                        }
                        let cost_opt = (m.cost_nano_usd > 0 || m.unpriced_steps > 0)
                            .then_some(m.cost_nano_usd);
                        calls.push(ToolCall {
                            session_id: session_id.clone(),
                            ts_utc: ts_utc.clone(),
                            version: "manvi-ui-v1".to_string(),
                            cwd: cwd.clone(),
                            tool: USAGE_TOOL.to_string(),
                            message_id: Some(format!(
                                "manvi:{session_id}:turn:{}:model:{idx}",
                                self.turn_seq
                            )),
                            model: (!model.is_empty()).then_some(model),
                            cost_nano_usd: cost_opt,
                            unpriced_steps: m.unpriced_steps,
                            usage: Some(TokenUsage {
                                input: uncached_input,
                                output: m.output_tokens,
                                cache_read: m.cache_read_tokens,
                                cache_creation: m.cache_write_tokens,
                                cache_creation_1h: m.cache_write_1h_tokens,
                                reasoning: m.reasoning_tokens,
                                web_search_requests: m.web_search_requests,
                            }),
                            ..ToolCall::default()
                        });
                    }
                } else {
                    let uncached_input = ev
                        .input_tokens
                        .saturating_sub(ev.cache_read_tokens)
                        .saturating_sub(ev.cache_write_tokens);
                    let has_tokens = ev.input_tokens > 0
                        || ev.output_tokens > 0
                        || ev.cache_read_tokens > 0
                        || ev.cache_write_tokens > 0
                        || ev.cost_nano_usd > 0
                        || ev.unpriced_steps > 0;
                    if has_tokens {
                        let model = if !ev.model.trim().is_empty() {
                            Some(strip_provider_prefix(&ev.model))
                        } else if !self.model.is_empty() {
                            Some(self.model.clone())
                        } else {
                            None
                        };
                        let cost_opt = (ev.cost_nano_usd > 0 || ev.unpriced_steps > 0)
                            .then_some(ev.cost_nano_usd);
                        calls.push(ToolCall {
                            session_id: session_id.clone(),
                            ts_utc,
                            version: "manvi-ui-v1".to_string(),
                            cwd,
                            tool: USAGE_TOOL.to_string(),
                            message_id: Some(format!("manvi:{session_id}:turn:{}", self.turn_seq)),
                            model,
                            cost_nano_usd: cost_opt,
                            unpriced_steps: ev.unpriced_steps,
                            usage: Some(TokenUsage {
                                input: uncached_input,
                                output: ev.output_tokens,
                                cache_read: ev.cache_read_tokens,
                                cache_creation: ev.cache_write_tokens,
                                cache_creation_1h: ev.cache_write_1h_tokens,
                                reasoning: ev.reasoning_tokens,
                                web_search_requests: ev.web_search_requests,
                            }),
                            ..ToolCall::default()
                        });
                    }
                }
                Parsed { calls, skipped: 0 }
            }
            _ => Parsed::nothing(),
        }
    }
}

impl RecordParser for ManviParser {
    fn parse(&mut self, line: &str) -> Parsed {
        self.parse_event_line(line)
    }
}

/// Standalone Manvi CLI `ui.Event` transcript source registered in [`super::source::sources`].
pub(super) struct ManviSource;

impl TranscriptSource for ManviSource {
    fn name(&self) -> &'static str {
        "Manvi"
    }

    fn actor_id(&self) -> &'static str {
        "manvi"
    }

    fn roots(&self) -> SourceRoots {
        #[cfg(test)]
        if let Some(path) = test_manvi_root::get() {
            return SourceRoots::one(Some(SourceRoot {
                path,
                explicit: true,
            }));
        }
        let mut list = Vec::new();
        let mut seen = HashSet::new();
        let mut push_unique = |path: PathBuf, explicit: bool| {
            if seen.insert(path.clone()) {
                list.push(SourceRoot { path, explicit });
            }
        };
        if let Some(raw) = std::env::var_os("MANVI_STATE_DIR").filter(|v| !v.is_empty()) {
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                push_unique(p, true);
            }
        }
        if let Some(raw) =
            std::env::var_os("MANVI_ANTHROPIC_BUDGET_LEDGER").filter(|v| !v.is_empty())
        {
            let p = PathBuf::from(raw);
            if p.is_absolute() {
                if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                    push_unique(parent.to_path_buf(), true);
                }
            }
        }
        drop(push_unique);
        if list.is_empty() {
            if let Some(default_dir) = manvi_default_config_dir() {
                list.push(SourceRoot {
                    path: default_dir,
                    explicit: false,
                });
            }
        }
        SourceRoots { list, gap: None }
    }

    fn legacy_floor(&self) -> bool {
        false
    }

    fn reports_unwalkable_root(&self) -> bool {
        true
    }

    fn optional(&self) -> bool {
        true
    }

    fn recognises(&self, path: &Path) -> bool {
        recognises_manvi_jsonl(path)
    }

    fn open(&self, path: &Path, start: u64, budget: &mut u64) -> Option<Box<dyn RecordParser>> {
        if start > 0 {
            if start > *budget {
                return None;
            }
            *budget -= start;
        }
        let mut parser = ManviParser::for_path(path);
        if start > 0 {
            parser.recover(path, start);
        }
        Some(Box::new(parser))
    }
}

/// One Manvi usage record read directly from Manvi's state directory.
#[derive(Debug, Clone)]
pub struct ManviStateUsageRecord {
    pub session_id: String,
    pub message_id: String,
    pub ts_utc: String,
    pub model: Option<String>,
    pub usage: TokenUsage,
    pub cost_nano_usd: Option<u64>,
    pub unpriced_steps: u64,
    pub attributed_to_repo: bool,
}

/// Read-only spend snapshot gathered from Manvi's persisted state directory.
#[derive(Debug, Default, Clone)]
pub struct ManviStateSpend {
    /// Total settled + retained nanodollars from persisted `budget.Snapshot` files.
    pub snapshot_spent_nano_usd: u64,
    /// Usage events read from Manvi `ui.Event` JSONL logs in the state directory
    /// (covering both repo-matching sessions and sessions with no resolvable repo path).
    pub event_records: Vec<ManviStateUsageRecord>,
}

fn path_has_git_root(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let p = Path::new(trimmed);
    for anc in p.ancestors() {
        if anc.is_dir() && anc.join(".git").exists() {
            return true;
        }
    }
    false
}

/// Reads Manvi's persisted `budget.Snapshot` and `ui.Event` JSONL logs strictly read-only.
///
/// Sessions without a resolvable repository path are preserved with
/// `attributed_to_repo = false` so `spend_summary_in_dir` attributes them to a
/// workspace/global fallback bucket instead of dropping them.
pub fn collect_manvi_state_spend(
    repo_path: &str,
    state_dir_override: Option<&Path>,
) -> ManviStateSpend {
    let mut out = ManviStateSpend::default();
    let mut seen_snaps: HashSet<PathBuf> = HashSet::new();
    for snap_path in budget_snapshot_paths(repo_path, state_dir_override) {
        let key = std::fs::canonicalize(&snap_path).unwrap_or_else(|_| snap_path.clone());
        if !seen_snaps.insert(key) {
            continue;
        }
        if let Some(snap) = read_budget_snapshot(&snap_path) {
            out.snapshot_spent_nano_usd = out
                .snapshot_spent_nano_usd
                .saturating_add(snap.total_spent_nano_usd());
        }
    }

    let mut dirs_to_scan = Vec::new();
    if let Some(dir) = state_dir_override {
        dirs_to_scan.push(dir.to_path_buf());
    } else {
        dirs_to_scan.push(manvi_state_dir(repo_path));
        if let Some(cfg) = manvi_default_config_dir() {
            if !dirs_to_scan.contains(&cfg) {
                dirs_to_scan.push(cfg);
            }
        }
    }

    let canonical_repo = std::fs::canonicalize(repo_path)
        .unwrap_or_else(|_| PathBuf::from(repo_path))
        .to_string_lossy()
        .into_owned();

    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    for dir in dirs_to_scan {
        if !dir.is_dir() {
            continue;
        }
        let mut jsonl_files = Vec::new();
        collect_manvi_jsonl_files(&dir, 0, &mut jsonl_files);
        for file_path in jsonl_files {
            let key = std::fs::canonicalize(&file_path).unwrap_or_else(|_| file_path.clone());
            if !seen_files.insert(key) {
                continue;
            }
            if !recognises_manvi_jsonl(&file_path) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&file_path) else {
                continue;
            };
            if meta.len() > MAX_EVENT_LOG_BYTES {
                continue;
            }
            let Ok(file) = std::fs::File::open(&file_path) else {
                continue;
            };
            let mut parser = ManviParser::for_path(&file_path);
            let reader = std::io::BufReader::new(file);
            for line in reader.lines().map_while(Result::ok) {
                let parsed = parser.parse_event_line(&line);
                for call in parsed.calls {
                    let Some(usage) = call.usage else {
                        continue;
                    };
                    let attributed = if call.cwd.trim().is_empty() {
                        false
                    } else {
                        let call_canon = std::fs::canonicalize(&call.cwd)
                            .unwrap_or_else(|_| PathBuf::from(&call.cwd))
                            .to_string_lossy()
                            .into_owned();
                        call_canon == canonical_repo
                            || call_canon.starts_with(&format!("{canonical_repo}/"))
                            || call_canon.starts_with(&format!("{canonical_repo}\\"))
                    };
                    // Keep records belonging to this repo OR records with no resolvable repo path
                    // (global/workspace fallback bucket). Skip records clearly belonging to another repo.
                    if !attributed && path_has_git_root(&call.cwd) {
                        continue;
                    }
                    out.event_records.push(ManviStateUsageRecord {
                        session_id: call.session_id,
                        message_id: call.message_id.unwrap_or_default(),
                        ts_utc: call.ts_utc,
                        model: call.model,
                        usage,
                        cost_nano_usd: call.cost_nano_usd,
                        unpriced_steps: call.unpriced_steps,
                        attributed_to_repo: attributed,
                    });
                }
            }
        }
    }

    out
}

fn collect_manvi_jsonl_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || out.len() >= 128 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= 128 {
            break;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_manvi_jsonl_files(&path, depth + 1, out);
        } else if ft.is_file()
            && matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("jsonl") | Some("ndjson")
            )
        {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_manvi_budget_snapshot_readonly_without_touching_lock() {
        let dir = tempfile::tempdir().unwrap();
        let snap_path = dir.path().join("anthropic.json");
        let lock_path = dir.path().join("anthropic.json.lock");
        std::fs::write(
            &snap_path,
            serde_json::json!({
                "schema_version": 2,
                "spent_nano_usd": 235_026_800u64,
                "retained_nano_usd": 10_000_000u64,
                "settled": 3,
                "retained_attempts": 1,
                "overruns": 0,
                "next_id": 5,
                "in_flight": [{
                    "id": 4,
                    "model": "claude-opus-5-5",
                    "state": "accepted",
                    "reserved_nano_usd": 50_000_000u64,
                    "pid": 12345,
                    "started_unix": 1700000000
                }]
            })
            .to_string(),
        )
        .unwrap();

        // Simulate an active Manvi cross-process lock file held concurrently.
        let _lock_file = std::fs::File::create(&lock_path).unwrap();

        let snap = read_budget_snapshot(&snap_path).expect("snapshot must parse cleanly");
        assert_eq!(snap.spent_nano_usd, 235_026_800);
        assert_eq!(snap.retained_nano_usd, 10_000_000);
        assert_eq!(snap.total_spent_nano_usd(), 245_026_800);
        assert_eq!(snap.in_flight_nano_usd(), 50_000_000);
    }

    #[test]
    fn parses_manvi_ui_events_with_by_model_and_unpriced_steps() {
        let mut parser = ManviParser::for_path(Path::new("/tmp/manvi-run.jsonl"));
        let start = serde_json::json!({
            "kind": "session.start",
            "at": "2026-11-23T06:00:00Z",
            "session_id": "manvi-sess-1",
            "model": "anthropic/claude-opus-5-5",
            "cwd": "/tmp/my-repo"
        })
        .to_string();
        assert!(parser.parse_event_line(&start).calls.is_empty());

        // step.usage must be ignored so tokens are not double-counted beside turn.usage.
        let step = serde_json::json!({
            "kind": "step.usage",
            "at": "2026-11-23T06:00:05Z",
            "input_tokens": 1000,
            "output_tokens": 100,
            "cost_nano_usd": 9_000_000u64
        })
        .to_string();
        assert!(parser.parse_event_line(&step).calls.is_empty());

        let turn = serde_json::json!({
            "kind": "turn.usage",
            "at": "2026-11-23T06:00:10Z",
            "input_tokens": 2000,
            "output_tokens": 200,
            "cost_nano_usd": 12_000_000u64,
            "unpriced_steps": 1,
            "by_model": [
                {
                    "model": "anthropic/claude-opus-5-5",
                    "input_tokens": 1500,
                    "output_tokens": 150,
                    "cache_read_tokens": 500,
                    "cache_write_tokens": 200,
                    "cost_nano_usd": 12_000_000u64,
                    "unpriced_steps": 0
                },
                {
                    "model": "local/custom-model",
                    "input_tokens": 500,
                    "output_tokens": 50,
                    "cost_nano_usd": 0u64,
                    "unpriced_steps": 1
                }
            ]
        })
        .to_string();
        let parsed = parser.parse_event_line(&turn);
        assert_eq!(parsed.calls.len(), 2);

        let opus = &parsed.calls[0];
        assert_eq!(opus.session_id, "manvi-sess-1");
        assert_eq!(opus.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(opus.cost_nano_usd, Some(12_000_000));
        assert_eq!(opus.unpriced_steps, 0);
        let u0 = opus.usage.unwrap();
        assert_eq!(u0.input, 800); // 1500 - 500 - 200
        assert_eq!(u0.output, 150);
        assert_eq!(u0.cache_read, 500);
        assert_eq!(u0.cache_creation, 200);

        let custom = &parsed.calls[1];
        assert_eq!(custom.model.as_deref(), Some("custom-model"));
        assert_eq!(custom.cost_nano_usd, Some(0));
        assert_eq!(custom.unpriced_steps, 1);
    }

    #[test]
    fn manvi_source_reads_concurrent_temp_rename_snapshot_without_touching_lock() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot_path = dir.path().join("anthropic-budget.json");
        let lock_path = dir.path().join("anthropic-budget.json.lock");
        std::fs::write(&lock_path, "held-by-manvi").unwrap();

        let make_snap = |spent_nano: u64| {
            serde_json::json!({
                "schema_version": MANVI_BUDGET_SCHEMA_VERSION,
                "spent_nano_usd": spent_nano,
                "retained_nano_usd": 0u64,
                "settled": 1u64,
                "in_flight": []
            })
            .to_string()
        };
        std::fs::write(&snapshot_path, make_snap(100_000_000)).unwrap();

        // Spawn a writer performing atomic temp+rename updates like Manvi's budget.Ledger.
        let writer_dir = dir.path().to_path_buf();
        let writer = std::thread::spawn(move || {
            for i in 1..=25u64 {
                let tmp = writer_dir.join(format!("anthropic-budget.json.tmp.{i}"));
                std::fs::write(
                    &tmp,
                    serde_json::json!({
                        "schema_version": MANVI_BUDGET_SCHEMA_VERSION,
                        "spent_nano_usd": 100_000_000 + i * 1_000_000,
                        "retained_nano_usd": 0u64,
                        "settled": 1 + i,
                        "in_flight": []
                    })
                    .to_string(),
                )
                .unwrap();
                std::fs::rename(&tmp, writer_dir.join("anthropic-budget.json")).unwrap();
            }
        });

        for _ in 0..25 {
            let snap = read_budget_snapshot(&snapshot_path).expect("snapshot must remain readable");
            assert!(snap.spent_nano_usd >= 100_000_000);
            assert_eq!(snap.schema_version, MANVI_BUDGET_SCHEMA_VERSION);
        }
        writer.join().unwrap();

        let final_snap = read_budget_snapshot(&snapshot_path).unwrap();
        assert_eq!(final_snap.spent_nano_usd, 125_000_000);
        // Lock file was never modified or removed by our read-only reader.
        assert_eq!(
            std::fs::read_to_string(&lock_path).unwrap(),
            "held-by-manvi"
        );
    }
}
