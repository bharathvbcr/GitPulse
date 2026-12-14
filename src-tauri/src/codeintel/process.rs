//! Version-negotiated DevMap process-module adapter.
//!
//! Implements the process seam documented in `DevCouncil/docs/devmap/HOST_INTEGRATION.md`:
//! - Probes `(cd <root> && devmap --json status)` before issuing query commands.
//! - Requires `host_contract_version == 2`, `reader_ready == true`, and for queries
//!   `query_ready == true`, a positive integer `generation_id`, a nonblank `db_path`,
//!   and `capabilities.<op> == true`.
//! - Obtains `db_path` strictly from the probed `status` payload instead of guessing
//!   `.devmap` or `.devcouncil` paths.
//! - Enforces killable wall-clock deadlines and bounded stdout/stderr capture via
//!   [`crate::engine::process::run_bounded_capped`].
//! - Preserves `shown`, `total`, `hidden`, `truncated`, `tokens_used`, `resolution`,
//!   `walk_incomplete`, and `source_freshness` on every query response.

use crate::codeintel::{
    CodeintelEdge, CodeintelResponse, CodeintelRungHistogram, CodeintelStatus, CodeintelSymbolHit,
    NameQueryOptions, DEFAULT_CODEINTEL_BUDGET,
};
use crate::devmap::cli as devmap_cli;
use crate::engine::process::{self, Incomplete};
use devmap_query::{ResolutionAvailability, ScopeReport, SourceFreshness};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// Expected DevMap process-module host contract version.
pub const REQUIRED_HOST_CONTRACT_VERSION: u32 = 2;

/// Default per-command wall-clock deadline for `devmap` process-module calls.
pub const DEFAULT_PROCESS_TIMEOUT: Duration = Duration::from_secs(30);

/// Default stdout/stderr capture ceiling (8 MiB) for `devmap` process-module calls.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = devmap_cli::STDOUT_CAP;

/// Default traversal depth for query invocations.
pub const DEFAULT_QUERY_DEPTH: usize = 3;

/// Runtime configuration for the DevMap process-module adapter.
#[derive(Debug, Clone)]
pub struct ProcessModuleConfig {
    /// Optional explicit binary path override. When `None`, resolves via
    /// [`crate::devmap::cli::resolve_binary`] (which honours `WAYLODE_DEVMAP_BIN`,
    /// `tools.json`, and GUI-safe cross-platform `PATH` fallback dirs).
    pub binary: Option<String>,
    /// Killable wall-clock deadline enforced on every subprocess invocation.
    pub timeout: Duration,
    /// Hard byte cap on captured stdout and stderr per invocation.
    pub max_output_bytes: usize,
    /// Default token budget when a caller does not specify one.
    pub budget: u32,
    /// Default traversal depth when a caller does not specify one.
    pub depth: usize,
}

impl Default for ProcessModuleConfig {
    fn default() -> Self {
        Self {
            binary: None,
            timeout: DEFAULT_PROCESS_TIMEOUT,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            budget: DEFAULT_CODEINTEL_BUDGET,
            depth: DEFAULT_QUERY_DEPTH,
        }
    }
}

/// Boxed detail payload for [`ProcessUnavailable::NotReaderReady`] to keep
/// the error enum compact on the stack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotReaderReadyDetail {
    pub binary: String,
    pub db_path: String,
    pub schema_relation: Option<String>,
    pub schema_version: Option<i64>,
    pub expected_schema_version: Option<i64>,
    pub degraded_reason: Option<String>,
}

/// Structured unavailability reason returned when the DevMap process seam cannot
/// answer a status probe or query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProcessUnavailable {
    BinaryNotFound {
        detail: String,
    },
    IncompatibleContract {
        binary: String,
        binary_version: Option<String>,
        found: Option<u64>,
        expected: u32,
    },
    NotReaderReady(Box<NotReaderReadyDetail>),
    NotQueryReady {
        binary: String,
        db_path: String,
        reason: String,
    },
    MissingCapability {
        binary: String,
        capability: String,
    },
    Timeout {
        binary: String,
        timeout_ms: u64,
        command: String,
    },
    OutputLimitExceeded {
        binary: String,
        max_bytes: usize,
        command: String,
    },
    ExecutionFailed {
        binary: String,
        command: String,
        detail: String,
    },
    MalformedResponse {
        binary: String,
        command: String,
        detail: String,
    },
}

impl ProcessUnavailable {
    /// True only when no `devmap` executable could be resolved on this host.
    pub fn is_binary_missing(&self) -> bool {
        matches!(self, Self::BinaryNotFound { .. })
    }

    /// The `db_path` if the probe already obtained one before failing readiness.
    pub fn db_path(&self) -> String {
        match self {
            Self::NotReaderReady(detail) => detail.db_path.clone(),
            Self::NotQueryReady { db_path, .. } => db_path.clone(),
            _ => String::new(),
        }
    }

    /// Actionable human-readable diagnostic explaining the failure and remedy.
    pub fn diagnostic(&self) -> String {
        match self {
            Self::BinaryNotFound { detail } => format!(
                "devmap binary not found ({detail}); install devmap-cli from DevCouncil to query code maps"
            ),
            Self::IncompatibleContract {
                binary,
                binary_version,
                found,
                expected,
            } => {
                let ver = binary_version
                    .as_deref()
                    .map(|v| format!(" (version {v})"))
                    .unwrap_or_default();
                let reported = found
                    .map(|v| format!("host_contract_version {v}"))
                    .unwrap_or_else(|| "no host_contract_version".to_string());
                format!(
                    "installed devmap at {binary}{ver} reported {reported}, but Waylode requires host_contract_version {expected}; update devmap-cli"
                )
            }
            Self::NotReaderReady(detail) => {
                let NotReaderReadyDetail {
                    db_path,
                    schema_relation,
                    schema_version,
                    expected_schema_version,
                    degraded_reason,
                    ..
                } = detail.as_ref();
                let rel = schema_relation.as_deref().unwrap_or("unknown");
                match rel {
                    "missing" => format!("No devmap database at {db_path}; run `devmap build`"),
                    "upgradeable" => format!(
                        "devmap store at {db_path} is upgradeable (schema {:?} -> {:?}); run `devmap build` to migrate",
                        schema_version, expected_schema_version
                    ),
                    "newer" | "foreign" | "unsupported" => format!(
                        "devmap store at {db_path} has schema_relation `{rel}` (store {:?}, binary expects {:?}); update devmap-cli or rebuild",
                        schema_version, expected_schema_version
                    ),
                    _ => degraded_reason.clone().unwrap_or_else(|| {
                        format!(
                            "devmap store at {db_path} is not reader_ready (schema_relation: {rel})"
                        )
                    }),
                }
            }
            Self::NotQueryReady { reason, .. } => reason.clone(),
            Self::MissingCapability { binary, capability } => format!(
                "installed devmap at {binary} does not advertise required capability `{capability}`; update devmap-cli"
            ),
            Self::Timeout {
                command,
                timeout_ms,
                ..
            } => format!("devmap {command} timed out after {timeout_ms} ms"),
            Self::OutputLimitExceeded {
                command, max_bytes, ..
            } => format!("devmap {command} exceeded output capture limit of {max_bytes} bytes"),
            Self::ExecutionFailed {
                command, detail, ..
            } => format!("devmap {command} failed: {detail}"),
            Self::MalformedResponse {
                command, detail, ..
            } => format!("devmap {command} returned malformed JSON: {detail}"),
        }
    }
}

/// Validated `devmap --json status` payload under Host Contract v2.
#[derive(Debug, Clone)]
pub struct ProbedStatus {
    pub binary: String,
    pub host_contract_version: u32,
    pub binary_version: Option<String>,
    pub schema_version: Option<i64>,
    pub expected_schema_version: Option<i64>,
    pub schema_relation: Option<String>,
    pub reader_ready: bool,
    pub query_ready: bool,
    pub generation_id: Option<u32>,
    pub db_path: String,
    pub is_fresh: Option<bool>,
    pub source_freshness: Option<SourceFreshness>,
    pub source_freshness_verified: Option<bool>,
    pub analyzer_freshness: Option<bool>,
    pub degraded_reason: Option<String>,
    pub pending_count: Option<usize>,
    pub total_files: Option<u32>,
    pub total_symbols: Option<u32>,
    pub total_edges: Option<u32>,
    pub capabilities: HashMap<String, bool>,
}

/// Validated target returned by [`ProbedStatus::require_query_ready`].
#[derive(Debug, Clone)]
pub struct QueryTarget {
    pub binary: String,
    pub db_path: String,
    pub generation_id: u32,
    pub source_freshness: Option<SourceFreshness>,
}

impl ProbedStatus {
    /// Checks all Host Contract v2 query preconditions from `HOST_INTEGRATION.md:L137-L142`.
    pub fn require_query_ready(&self, capability: &str) -> Result<QueryTarget, ProcessUnavailable> {
        if !self.reader_ready {
            return Err(ProcessUnavailable::NotReaderReady(Box::new(
                NotReaderReadyDetail {
                    binary: self.binary.clone(),
                    db_path: self.db_path.clone(),
                    schema_relation: self.schema_relation.clone(),
                    schema_version: self.schema_version,
                    expected_schema_version: self.expected_schema_version,
                    degraded_reason: self.degraded_reason.clone(),
                },
            )));
        }
        if self.capabilities.get(capability) != Some(&true) {
            return Err(ProcessUnavailable::MissingCapability {
                binary: self.binary.clone(),
                capability: capability.to_string(),
            });
        }
        if !self.query_ready {
            let reason = self.degraded_reason.clone().unwrap_or_else(|| {
                format!(
                    "devmap store at {} is not query_ready (no committed generation or damaged search index)",
                    self.db_path
                )
            });
            return Err(ProcessUnavailable::NotQueryReady {
                binary: self.binary.clone(),
                db_path: self.db_path.clone(),
                reason,
            });
        }
        let Some(generation_id) = self.generation_id.filter(|&id| id > 0) else {
            return Err(ProcessUnavailable::NotQueryReady {
                binary: self.binary.clone(),
                db_path: self.db_path.clone(),
                reason: "devmap status reported query_ready=true without a positive generation_id"
                    .to_string(),
            });
        };
        if self.db_path.trim().is_empty() {
            return Err(ProcessUnavailable::NotQueryReady {
                binary: self.binary.clone(),
                db_path: String::new(),
                reason: "devmap status reported query_ready=true without a nonblank db_path"
                    .to_string(),
            });
        }
        Ok(QueryTarget {
            binary: self.binary.clone(),
            db_path: self.db_path.clone(),
            generation_id,
            source_freshness: self.source_freshness.clone(),
        })
    }

    /// Converts a reader-ready [`ProbedStatus`] into Waylode's [`CodeintelStatus`].
    pub fn into_codeintel_status(self) -> CodeintelStatus {
        let Some(gen_id) = self.generation_id.filter(|&id| id > 0) else {
            return CodeintelStatus {
                available: false,
                is_fresh: self.is_fresh,
                freshness_reason: self
                    .degraded_reason
                    .clone()
                    .or_else(|| Some("No generation indexed in database".to_string())),
                source_freshness: self.source_freshness,
                source_freshness_verified: self.source_freshness_verified,
                analyzer_freshness: self.analyzer_freshness,
                pending_count: self.pending_count,
                db_path: self.db_path,
                generation_id: None,
                total_files: self.total_files,
                total_symbols: self.total_symbols,
                total_edges: self.total_edges,
                reason: self
                    .degraded_reason
                    .or_else(|| Some("No generation indexed in database".to_string())),
            };
        };
        CodeintelStatus {
            available: self.reader_ready && self.query_ready,
            is_fresh: self.is_fresh,
            freshness_reason: self.degraded_reason.clone(),
            source_freshness: self.source_freshness,
            source_freshness_verified: self.source_freshness_verified,
            analyzer_freshness: self.analyzer_freshness,
            pending_count: self.pending_count,
            db_path: self.db_path,
            generation_id: Some(gen_id),
            total_files: self.total_files,
            total_symbols: self.total_symbols,
            total_edges: self.total_edges,
            reason: if self.query_ready {
                None
            } else {
                self.degraded_reason
                    .or_else(|| Some("devmap store is not query_ready".to_string()))
            },
        }
    }
}

/// Preserved envelope metadata from a `devmap --json` query subprocess.
///
/// Retains every field required by `DevCouncil/docs/devmap/HOST_INTEGRATION.md:L157-L159`:
/// `shown`, `total`, `hidden`, `truncated`, `tokens_used`, `resolution`, and `walk_incomplete`.
#[derive(Debug, Clone)]
pub struct ProcessQueryEnvelope<T> {
    pub items: Vec<T>,
    pub shown: u32,
    pub total: u32,
    pub hidden: u32,
    pub truncated: bool,
    pub tokens_used: u32,
    pub resolution: ResolutionAvailability,
    pub walk_incomplete: Option<String>,
    pub source_freshness: SourceFreshness,
    pub rungs: Option<CodeintelRungHistogram>,
    pub scope: Option<ScopeReport>,
}

impl<T> ProcessQueryEnvelope<T> {
    pub fn into_codeintel_response(self) -> CodeintelResponse<T> {
        let mut out = match self.resolution {
            ResolutionAvailability::Unavailable { reason } => {
                CodeintelResponse::unavailable(reason)
            }
            ResolutionAvailability::Available => {
                CodeintelResponse::ok(self.items, self.total, self.shown, self.truncated)
            }
        };
        out.hidden = Some(self.hidden);
        out.tokens_used = Some(self.tokens_used);
        out.walk_incomplete = self.walk_incomplete;
        out.source_freshness = self.source_freshness;
        out.rungs = self.rungs;
        out.scope = self.scope;
        out
    }
}

fn resolve_binary_path(config: &ProcessModuleConfig) -> Result<String, ProcessUnavailable> {
    if let Some(ref explicit) = config.binary {
        let trimmed = explicit.trim();
        if trimmed.is_empty() {
            return Err(ProcessUnavailable::BinaryNotFound {
                detail: "configured devmap binary path is empty".to_string(),
            });
        }
        return Ok(trimmed.to_string());
    }
    devmap_cli::resolve_binary()
        .map(|resolved| resolved.path)
        .map_err(|detail| ProcessUnavailable::BinaryNotFound { detail })
}

/// Executes `devmap` with a killable wall-clock deadline and bounded stdout/stderr capture.
fn invoke_devmap_json(
    binary: &str,
    repo: &Path,
    command_label: &str,
    args: &[String],
    config: &ProcessModuleConfig,
) -> Result<Value, ProcessUnavailable> {
    let mut cmd = Command::new(binary);
    cmd.current_dir(repo);
    cmd.args(args);
    let run =
        process::run_bounded_capped(cmd, "devmap", config.timeout, None, config.max_output_bytes)
            .map_err(|err| {
            let msg = err.into_message();
            if process::is_run_timeout(&msg) {
                ProcessUnavailable::Timeout {
                    binary: binary.to_string(),
                    timeout_ms: u64::try_from(config.timeout.as_millis()).unwrap_or(u64::MAX),
                    command: command_label.to_string(),
                }
            } else {
                ProcessUnavailable::ExecutionFailed {
                    binary: binary.to_string(),
                    command: command_label.to_string(),
                    detail: msg,
                }
            }
        })?;

    if let Some(inc) = run.incomplete.or(run.stderr_incomplete) {
        return Err(match inc {
            Incomplete::Deadline {
                over_cap: Some(cap),
                ..
            }
            | Incomplete::OverCap(cap) => ProcessUnavailable::OutputLimitExceeded {
                binary: binary.to_string(),
                max_bytes: cap,
                command: command_label.to_string(),
            },
            Incomplete::Deadline { over_cap: None, .. } => ProcessUnavailable::Timeout {
                binary: binary.to_string(),
                timeout_ms: u64::try_from(config.timeout.as_millis()).unwrap_or(u64::MAX),
                command: command_label.to_string(),
            },
            Incomplete::Unread(why) => ProcessUnavailable::ExecutionFailed {
                binary: binary.to_string(),
                command: command_label.to_string(),
                detail: format!("output stream incomplete: {why}"),
            },
        });
    }

    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    let parsed: Option<Value> = serde_json::from_str(stdout.trim()).ok();

    if !run.success {
        let detail = parsed
            .as_ref()
            .and_then(|v| v.get("error").and_then(Value::as_str))
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                let s = stderr.trim();
                (!s.is_empty()).then(|| s.chars().take(512).collect())
            })
            .unwrap_or_else(|| format!("exited with status {}", run.status_code));
        return Err(ProcessUnavailable::ExecutionFailed {
            binary: binary.to_string(),
            command: command_label.to_string(),
            detail,
        });
    }

    let value = parsed.ok_or_else(|| ProcessUnavailable::MalformedResponse {
        binary: binary.to_string(),
        command: command_label.to_string(),
        detail: "stdout did not contain a valid JSON object".to_string(),
    })?;

    if !value.is_object() {
        return Err(ProcessUnavailable::MalformedResponse {
            binary: binary.to_string(),
            command: command_label.to_string(),
            detail: "expected a JSON object on stdout".to_string(),
        });
    }

    if let Some(err) = value
        .get("error")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return Err(ProcessUnavailable::ExecutionFailed {
            binary: binary.to_string(),
            command: command_label.to_string(),
            detail: err.to_string(),
        });
    }

    Ok(value)
}

/// Parses Host Contract v2 `source_freshness` object, with transitional fallback
/// to `source_freshness_verified` or legacy boolean `source_freshness`.
pub(crate) fn parse_status_source_freshness(
    value: &Value,
    generation_id: Option<u32>,
    degraded_reason: Option<&str>,
) -> (Option<SourceFreshness>, Option<bool>) {
    let verified_alias = value
        .get("source_freshness_verified")
        .and_then(Value::as_bool);

    match value.get("source_freshness") {
        Some(Value::Object(obj)) => {
            let fresh = obj.get("fresh").and_then(Value::as_bool);
            let gen = obj
                .get("generation_id")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .or(generation_id);
            let reason = obj
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_string);
            let verified_age_ms = obj.get("verified_age_ms").and_then(Value::as_u64);
            let sf = SourceFreshness {
                fresh,
                generation_id: gen,
                reason,
                verified_age_ms,
            };
            (Some(sf), verified_alias.or(fresh))
        }
        Some(Value::Bool(b)) => {
            let sf = SourceFreshness {
                fresh: Some(*b),
                generation_id,
                reason: if *b {
                    None
                } else {
                    degraded_reason.map(str::to_string)
                },
                verified_age_ms: None,
            };
            (Some(sf), verified_alias.or(Some(*b)))
        }
        _ => {
            if let Some(b) = verified_alias {
                let sf = SourceFreshness {
                    fresh: Some(b),
                    generation_id,
                    reason: if b {
                        None
                    } else {
                        degraded_reason.map(str::to_string)
                    },
                    verified_age_ms: None,
                };
                (Some(sf), Some(b))
            } else {
                (None, None)
            }
        }
    }
}

/// Probes `(cd <root> && devmap --json status)` and validates Host Contract v2 compatibility.
pub fn probe_status(
    repo: &Path,
    config: &ProcessModuleConfig,
) -> Result<ProbedStatus, ProcessUnavailable> {
    let binary = resolve_binary_path(config)?;
    let args = vec![
        "--json".to_string(),
        "--progress".to_string(),
        "never".to_string(),
        "status".to_string(),
    ];
    let value = invoke_devmap_json(&binary, repo, "status", &args, config)?;
    parse_probed_status(&binary, &value)
}

/// Pure parser for a `devmap --json status` payload, validating Host Contract v2.
pub fn parse_probed_status(
    binary: &str,
    value: &Value,
) -> Result<ProbedStatus, ProcessUnavailable> {
    let binary_version = value
        .get("binary_version")
        .and_then(Value::as_str)
        .map(str::to_string);
    let contract_version = value.get("host_contract_version").and_then(Value::as_u64);
    if contract_version != Some(u64::from(REQUIRED_HOST_CONTRACT_VERSION)) {
        return Err(ProcessUnavailable::IncompatibleContract {
            binary: binary.to_string(),
            binary_version,
            found: contract_version,
            expected: REQUIRED_HOST_CONTRACT_VERSION,
        });
    }

    let db_path = value
        .get("db_path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let schema_relation = value
        .get("schema_relation")
        .and_then(Value::as_str)
        .map(str::to_string);
    let schema_version = value.get("schema_version").and_then(Value::as_i64);
    let expected_schema_version = value.get("expected_schema_version").and_then(Value::as_i64);
    let degraded_reason = value
        .get("degraded_reason")
        .and_then(Value::as_str)
        .map(str::to_string);
    let reader_ready = value
        .get("reader_ready")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !reader_ready {
        return Err(ProcessUnavailable::NotReaderReady(Box::new(
            NotReaderReadyDetail {
                binary: binary.to_string(),
                db_path,
                schema_relation,
                schema_version,
                expected_schema_version,
                degraded_reason,
            },
        )));
    }

    let query_ready = value
        .get("query_ready")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let generation_id = value
        .get("generation_id")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok());
    let (source_freshness, source_freshness_verified) =
        parse_status_source_freshness(value, generation_id, degraded_reason.as_deref());

    let mut capabilities = HashMap::new();
    if let Some(caps) = value.get("capabilities").and_then(Value::as_object) {
        for (k, v) in caps {
            if let Some(b) = v.as_bool() {
                capabilities.insert(k.clone(), b);
            }
        }
    }

    Ok(ProbedStatus {
        binary: binary.to_string(),
        host_contract_version: REQUIRED_HOST_CONTRACT_VERSION,
        binary_version,
        schema_version,
        expected_schema_version,
        schema_relation,
        reader_ready,
        query_ready,
        generation_id,
        db_path,
        is_fresh: value.get("is_fresh").and_then(Value::as_bool),
        source_freshness,
        source_freshness_verified,
        analyzer_freshness: value.get("analyzer_freshness").and_then(Value::as_bool),
        degraded_reason,
        pending_count: value
            .get("pending_count")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok()),
        total_files: value
            .get("total_files")
            .or_else(|| value.get("file_count"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        total_symbols: value
            .get("node_count")
            .or_else(|| value.get("total_symbols"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        total_edges: value
            .get("edge_count")
            .or_else(|| value.get("total_edges"))
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        capabilities,
    })
}

fn parse_resolution(value: &Value) -> ResolutionAvailability {
    match value.get("resolution") {
        Some(Value::String(s)) if s.eq_ignore_ascii_case("available") => {
            ResolutionAvailability::Available
        }
        Some(Value::Object(obj)) => {
            if let Some(reason) = obj.get("reason").and_then(Value::as_str) {
                return ResolutionAvailability::Unavailable {
                    reason: reason.to_string(),
                };
            }
            if let Some(unavail) = obj.get("unavailable").and_then(Value::as_object) {
                if let Some(reason) = unavail.get("reason").and_then(Value::as_str) {
                    return ResolutionAvailability::Unavailable {
                        reason: reason.to_string(),
                    };
                }
            }
            if obj.get("status").and_then(Value::as_str) == Some("unavailable") {
                return ResolutionAvailability::Unavailable {
                    reason: obj
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("resolution unavailable")
                        .to_string(),
                };
            }
            ResolutionAvailability::Available
        }
        Some(raw) => {
            serde_json::from_value(raw.clone()).unwrap_or(ResolutionAvailability::Available)
        }
        None => ResolutionAvailability::Available,
    }
}

fn parse_envelope<T>(
    binary: &str,
    command: &str,
    value: &Value,
    parse_item: impl Fn(&Value) -> Option<T>,
) -> Result<ProcessQueryEnvelope<T>, ProcessUnavailable> {
    let raw_items = value
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| ProcessUnavailable::MalformedResponse {
            binary: binary.to_string(),
            command: command.to_string(),
            detail: "missing `items` array".to_string(),
        })?;
    let mut items = Vec::with_capacity(raw_items.len());
    for entry in raw_items {
        if let Some(mapped) = parse_item(entry) {
            items.push(mapped);
        }
    }
    let shown = value
        .get("shown")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(items.len() as u32);
    let total = value
        .get("total")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(shown);
    let hidden = value
        .get("hidden")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or_else(|| total.saturating_sub(shown));
    let truncated = value
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let tokens_used = value
        .get("tokens_used")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
    let resolution = parse_resolution(value);
    let walk_incomplete = value
        .get("walk_incomplete")
        .and_then(Value::as_str)
        .map(str::to_string);
    let (sf_opt, _) = parse_status_source_freshness(value, None, None);
    let source_freshness = sf_opt.unwrap_or_else(|| {
        SourceFreshness::unverified(
            "this query did not verify whole-tree freshness; ask status for a live check",
        )
    });
    let rungs = value
        .get("rungs")
        .and_then(|v| serde_json::from_value::<CodeintelRungHistogram>(v.clone()).ok());
    let scope = value
        .get("scope")
        .and_then(|v| serde_json::from_value::<ScopeReport>(v.clone()).ok());

    Ok(ProcessQueryEnvelope {
        items,
        shown,
        total,
        hidden,
        truncated,
        tokens_used,
        resolution,
        walk_incomplete,
        source_freshness,
        rungs,
        scope,
    })
}

fn parse_symbol_hit(v: &Value) -> Option<CodeintelSymbolHit> {
    let span = v.get("span").and_then(Value::as_array);
    let span_start_line = v
        .get("span_start_line")
        .and_then(Value::as_u64)
        .or_else(|| span.and_then(|a| a.first()).and_then(Value::as_u64))
        .unwrap_or(0) as u32;
    let span_end_line = v
        .get("span_end_line")
        .and_then(Value::as_u64)
        .or_else(|| span.and_then(|a| a.get(1)).and_then(Value::as_u64))
        .unwrap_or(span_start_line as u64) as u32;
    Some(CodeintelSymbolHit {
        symbol_name: v.get("symbol_name")?.as_str()?.to_string(),
        file_path: v.get("file_path")?.as_str()?.to_string(),
        kind: v
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("symbol")
            .to_string(),
        span_start_line,
        span_end_line,
        source_span: v
            .get("source_span")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        source_unavailable_reason: v
            .get("source_unavailable_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        source_span_omitted_bytes: v
            .get("source_span_omitted_bytes")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        score: v.get("score").and_then(Value::as_f64).unwrap_or(0.0) as f32,
    })
}

fn parse_edge(v: &Value) -> Option<CodeintelEdge> {
    Some(CodeintelEdge {
        source_file: v.get("source_file")?.as_str()?.to_string(),
        target_file: v.get("target_file")?.as_str()?.to_string(),
        source_symbol: v.get("source_symbol")?.as_str()?.to_string(),
        target_symbol: v.get("target_symbol")?.as_str()?.to_string(),
        confidence: v.get("confidence").and_then(Value::as_f64).unwrap_or(0.0) as f32,
    })
}

/// Runs `devmap --json --db <db> search <query> --budget <tokens> ...` after probing status.
pub fn search(
    repo: &Path,
    query: &str,
    token_budget: Option<u32>,
    options: &NameQueryOptions,
    config: &ProcessModuleConfig,
) -> Result<ProcessQueryEnvelope<CodeintelSymbolHit>, ProcessUnavailable> {
    let target = probe_status(repo, config)?.require_query_ready("search")?;
    let budget = token_budget.unwrap_or(config.budget);
    let mut args = vec![
        "--json".to_string(),
        "--progress".to_string(),
        "never".to_string(),
        "--db".to_string(),
        target.db_path,
        "search".to_string(),
        query.to_string(),
        "--budget".to_string(),
        budget.to_string(),
    ];
    for path in &options.paths {
        args.push("--path".to_string());
        args.push(path.clone());
    }
    for lang in &options.languages {
        args.push("--language".to_string());
        args.push(lang.clone());
    }
    for kind in &options.kinds {
        args.push("--kind".to_string());
        args.push(kind.clone());
    }
    let value = invoke_devmap_json(&target.binary, repo, "search", &args, config)?;
    parse_envelope(&target.binary, "search", &value, parse_symbol_hit)
}

/// Runs `devmap --json --db <db> impact <target> --budget <tokens> --depth <n> ...` after probing status.
pub fn impact(
    repo: &Path,
    target_sym: &str,
    token_budget: Option<u32>,
    depth: Option<usize>,
    min_rung: Option<&str>,
    config: &ProcessModuleConfig,
) -> Result<ProcessQueryEnvelope<CodeintelEdge>, ProcessUnavailable> {
    let probed = probe_status(repo, config)?.require_query_ready("impact")?;
    let budget = token_budget.unwrap_or(config.budget);
    let depth = depth.unwrap_or(config.depth);
    let mut args = vec![
        "--json".to_string(),
        "--progress".to_string(),
        "never".to_string(),
        "--db".to_string(),
        probed.db_path,
        "impact".to_string(),
        target_sym.to_string(),
        "--budget".to_string(),
        budget.to_string(),
        "--depth".to_string(),
        depth.to_string(),
    ];
    if let Some(rung) = min_rung.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--min-rung".to_string());
        args.push(rung.to_string());
    }
    let value = invoke_devmap_json(&probed.binary, repo, "impact", &args, config)?;
    parse_envelope(&probed.binary, "impact", &value, parse_edge)
}

/// Runs `devmap --json --db <db> trace <from> [to] --budget <tokens> --depth <n> ...` after probing status.
pub fn trace(
    repo: &Path,
    from: &str,
    to: Option<&str>,
    token_budget: Option<u32>,
    depth: Option<usize>,
    min_rung: Option<&str>,
    config: &ProcessModuleConfig,
) -> Result<ProcessQueryEnvelope<CodeintelEdge>, ProcessUnavailable> {
    let probed = probe_status(repo, config)?.require_query_ready("trace")?;
    let budget = token_budget.unwrap_or(config.budget);
    let depth = depth.unwrap_or(config.depth);
    let mut args = vec![
        "--json".to_string(),
        "--progress".to_string(),
        "never".to_string(),
        "--db".to_string(),
        probed.db_path,
        "trace".to_string(),
        from.to_string(),
    ];
    if let Some(dest) = to.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(dest.to_string());
    }
    args.push("--budget".to_string());
    args.push(budget.to_string());
    args.push("--depth".to_string());
    args.push(depth.to_string());
    if let Some(rung) = min_rung.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--min-rung".to_string());
        args.push(rung.to_string());
    }
    let value = invoke_devmap_json(&probed.binary, repo, "trace", &args, config)?;
    parse_envelope(&probed.binary, "trace", &value, parse_edge)
}

/// Runs `devmap --json --db <db> explore <query> --limit <n> --budget <tokens> --depth <n> --min-confidence <0..1>`
/// after probing status and returns the validated raw JSON report preserving all envelope metadata.
#[allow(clippy::too_many_arguments)]
pub fn explore_raw(
    repo: &Path,
    query: &str,
    limit: usize,
    token_budget: Option<u32>,
    depth: Option<usize>,
    min_confidence: f32,
    options: &NameQueryOptions,
    config: &ProcessModuleConfig,
) -> Result<Value, ProcessUnavailable> {
    let probed = probe_status(repo, config)?.require_query_ready("explore")?;
    let budget = token_budget.unwrap_or(config.budget);
    let depth = depth.unwrap_or(config.depth);
    let mut args = vec![
        "--json".to_string(),
        "--progress".to_string(),
        "never".to_string(),
        "--db".to_string(),
        probed.db_path,
        "explore".to_string(),
        query.to_string(),
        "--limit".to_string(),
        limit.to_string(),
        "--budget".to_string(),
        budget.to_string(),
        "--depth".to_string(),
        depth.to_string(),
        "--min-confidence".to_string(),
        min_confidence.to_string(),
    ];
    for path in &options.paths {
        args.push("--path".to_string());
        args.push(path.clone());
    }
    for lang in &options.languages {
        args.push("--language".to_string());
        args.push(lang.clone());
    }
    for kind in &options.kinds {
        args.push("--kind".to_string());
        args.push(kind.clone());
    }
    invoke_devmap_json(&probed.binary, repo, "explore", &args, config)
}

/// Runs `devmap --json --db <db> affected <target>... --budget <tokens> --depth <n> --min-confidence <0..1>`
/// after probing status and returns the validated raw JSON report preserving all envelope metadata.
pub fn affected_raw(
    repo: &Path,
    targets: &[String],
    token_budget: Option<u32>,
    depth: Option<usize>,
    min_confidence: f32,
    config: &ProcessModuleConfig,
) -> Result<Value, ProcessUnavailable> {
    let probed = probe_status(repo, config)?.require_query_ready("affected")?;
    let budget = token_budget.unwrap_or(config.budget);
    let depth = depth.unwrap_or(config.depth);
    let mut args = vec![
        "--json".to_string(),
        "--progress".to_string(),
        "never".to_string(),
        "--db".to_string(),
        probed.db_path,
        "affected".to_string(),
    ];
    args.extend(targets.iter().cloned());
    args.push("--budget".to_string());
    args.push(budget.to_string());
    args.push("--depth".to_string());
    args.push(depth.to_string());
    args.push("--min-confidence".to_string());
    args.push(min_confidence.to_string());
    invoke_devmap_json(&probed.binary, repo, "affected", &args, config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v2_status_json() -> Value {
        json!({
            "host_contract_version": 2,
            "binary_version": "0.2.5",
            "schema_version": 34,
            "expected_schema_version": 34,
            "schema_relation": "current",
            "reader_ready": true,
            "query_ready": true,
            "generation_id": 12,
            "db_path": "/repo/.devmap/devmap.sqlite",
            "is_fresh": true,
            "source_freshness": {
                "fresh": true,
                "generation_id": 12,
                "reason": null,
                "verified_age_ms": 42
            },
            "source_freshness_verified": true,
            "analyzer_freshness": true,
            "degraded_reason": null,
            "pending_count": 0,
            "node_count": 150,
            "edge_count": 420,
            "capabilities": {
                "status": true,
                "search": true,
                "explore": true,
                "impact": true,
                "trace": true,
                "affected": true
            }
        })
    }

    #[test]
    fn parses_host_contract_v2_status_and_source_freshness_object() {
        let probed = parse_probed_status("/bin/devmap", &v2_status_json()).unwrap();
        assert_eq!(probed.host_contract_version, 2);
        assert_eq!(probed.schema_version, Some(34));
        assert!(probed.reader_ready);
        assert!(probed.query_ready);
        assert_eq!(probed.generation_id, Some(12));
        assert_eq!(probed.db_path, "/repo/.devmap/devmap.sqlite");
        let sf = probed.source_freshness.as_ref().unwrap();
        assert_eq!(sf.fresh, Some(true));
        assert_eq!(sf.generation_id, Some(12));
        assert_eq!(sf.verified_age_ms, Some(42));
        assert_eq!(probed.source_freshness_verified, Some(true));

        let target = probed.require_query_ready("search").unwrap();
        assert_eq!(target.db_path, "/repo/.devmap/devmap.sqlite");
        assert_eq!(target.generation_id, 12);
    }

    #[test]
    fn rejects_v1_or_missing_host_contract_version() {
        let mut v1 = v2_status_json();
        v1["host_contract_version"] = json!(1);
        let err = parse_probed_status("/bin/devmap", &v1).unwrap_err();
        assert!(matches!(
            err,
            ProcessUnavailable::IncompatibleContract {
                found: Some(1),
                expected: 2,
                ..
            }
        ));
        assert!(err.diagnostic().contains("host_contract_version 2"));

        let mut missing = v2_status_json();
        missing
            .as_object_mut()
            .unwrap()
            .remove("host_contract_version");
        let err = parse_probed_status("/bin/devmap", &missing).unwrap_err();
        assert!(matches!(
            err,
            ProcessUnavailable::IncompatibleContract {
                found: None,
                expected: 2,
                ..
            }
        ));
    }

    #[test]
    fn rejects_not_reader_ready_and_not_query_ready_and_missing_capability() {
        let mut newer = v2_status_json();
        newer["reader_ready"] = json!(false);
        newer["schema_relation"] = json!("newer");
        let err = parse_probed_status("/bin/devmap", &newer).unwrap_err();
        assert!(matches!(err, ProcessUnavailable::NotReaderReady(_)));
        assert!(err.diagnostic().contains("newer"));

        let mut no_gen = v2_status_json();
        no_gen["generation_id"] = json!(0);
        let probed = parse_probed_status("/bin/devmap", &no_gen).unwrap();
        let err = probed.require_query_ready("search").unwrap_err();
        assert!(matches!(err, ProcessUnavailable::NotQueryReady { .. }));

        let mut blank_db = v2_status_json();
        blank_db["db_path"] = json!("   ");
        let probed = parse_probed_status("/bin/devmap", &blank_db).unwrap();
        let err = probed.require_query_ready("search").unwrap_err();
        assert!(matches!(err, ProcessUnavailable::NotQueryReady { .. }));

        let mut no_cap = v2_status_json();
        no_cap["capabilities"]["trace"] = json!(false);
        let probed = parse_probed_status("/bin/devmap", &no_cap).unwrap();
        let err = probed.require_query_ready("trace").unwrap_err();
        assert!(matches!(err, ProcessUnavailable::MissingCapability { .. }));
    }

    #[test]
    fn falls_back_to_source_freshness_verified_during_transition() {
        let mut v = v2_status_json();
        v.as_object_mut().unwrap().remove("source_freshness");
        v["source_freshness_verified"] = json!(false);
        v["degraded_reason"] = json!("2 file(s) modified");
        let probed = parse_probed_status("/bin/devmap", &v).unwrap();
        let sf = probed.source_freshness.unwrap();
        assert_eq!(sf.fresh, Some(false));
        assert_eq!(sf.reason.as_deref(), Some("2 file(s) modified"));
        assert_eq!(probed.source_freshness_verified, Some(false));
    }

    #[test]
    fn preserves_all_host_integration_envelope_fields() {
        let payload = json!({
            "items": [{
                "symbol_name": "run_query",
                "file_path": "src/lib.rs",
                "kind": "function",
                "span": [10, 25],
                "source_span": "fn run_query() {}",
                "score": 0.95
            }],
            "shown": 1,
            "total": 14,
            "hidden": 13,
            "truncated": true,
            "tokens_used": 412,
            "resolution": "Available",
            "walk_incomplete": "depth cap reached",
            "source_freshness": {
                "fresh": true,
                "generation_id": 12,
                "verified_age_ms": 15
            }
        });
        let env = parse_envelope("/bin/devmap", "search", &payload, parse_symbol_hit).unwrap();
        assert_eq!(env.shown, 1);
        assert_eq!(env.total, 14);
        assert_eq!(env.hidden, 13);
        assert!(env.truncated);
        assert_eq!(env.tokens_used, 412);
        assert_eq!(env.resolution, ResolutionAvailability::Available);
        assert_eq!(env.walk_incomplete.as_deref(), Some("depth cap reached"));
        assert_eq!(env.source_freshness.fresh, Some(true));

        let resp = env.into_codeintel_response();
        assert!(resp.available);
        assert_eq!(resp.shown, 1);
        assert_eq!(resp.total, 14);
        assert_eq!(resp.hidden, Some(13));
        assert_eq!(resp.tokens_used, Some(412));
        assert!(resp.truncated);
        assert_eq!(resp.walk_incomplete.as_deref(), Some("depth cap reached"));
    }

    #[cfg(unix)]
    #[test]
    fn enforces_timeout_and_output_byte_caps_on_subprocesses() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        // 1. Timeout enforcement
        let slow_bin = dir.path().join("slow-devmap");
        std::fs::write(&slow_bin, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&slow_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = ProcessModuleConfig {
            binary: Some(slow_bin.to_string_lossy().into_owned()),
            timeout: Duration::from_millis(150),
            ..Default::default()
        };
        let err = probe_status(dir.path(), &cfg).unwrap_err();
        assert!(
            matches!(err, ProcessUnavailable::Timeout { .. }),
            "expected Timeout, got {err:?}"
        );

        // 2. Output byte cap enforcement
        let loud_bin = dir.path().join("loud-devmap");
        std::fs::write(
            &loud_bin,
            "#!/bin/sh\nhead -c 65536 /dev/zero | tr '\\0' 'a'\n",
        )
        .unwrap();
        std::fs::set_permissions(&loud_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = ProcessModuleConfig {
            binary: Some(loud_bin.to_string_lossy().into_owned()),
            timeout: Duration::from_secs(5),
            max_output_bytes: 1024,
            ..Default::default()
        };
        let err = probe_status(dir.path(), &cfg).unwrap_err();
        assert!(
            matches!(err, ProcessUnavailable::OutputLimitExceeded { .. }),
            "expected OutputLimitExceeded, got {err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn queries_using_probed_db_path_end_to_end() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("fake-devmap");
        let script = r#"#!/bin/sh
case "$*" in
  *" status"*)
    printf '%s\n' '{"host_contract_version":2,"binary_version":"0.2.5","schema_version":34,"expected_schema_version":34,"schema_relation":"current","reader_ready":true,"query_ready":true,"generation_id":7,"db_path":"/custom/probed/devmap.sqlite","is_fresh":true,"source_freshness":{"fresh":true,"generation_id":7,"reason":null,"verified_age_ms":5},"source_freshness_verified":true,"analyzer_freshness":true,"degraded_reason":null,"pending_count":0,"node_count":42,"edge_count":99,"capabilities":{"status":true,"search":true,"explore":true,"impact":true,"trace":true,"affected":true}}'
    ;;
  *"--db /custom/probed/devmap.sqlite search"*)
    printf '%s\n' '{"items":[{"symbol_name":"alpha","file_path":"src/a.rs","kind":"Function","span":[1,5],"source_span":"fn alpha() {}","score":1.0}],"shown":1,"total":3,"hidden":2,"truncated":true,"tokens_used":88,"resolution":"Available","walk_incomplete":null,"source_freshness":{"fresh":true,"generation_id":7,"verified_age_ms":5}}'
    ;;
  *)
    printf '{"error":"unexpected args: %s"}\n' "$*"
    exit 1
    ;;
esac
"#;
        std::fs::write(&fake_bin, script).unwrap();
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = ProcessModuleConfig {
            binary: Some(fake_bin.to_string_lossy().into_owned()),
            timeout: Duration::from_secs(5),
            ..Default::default()
        };
        let env = search(
            dir.path(),
            "alpha",
            Some(500),
            &NameQueryOptions::default(),
            &cfg,
        )
        .unwrap();
        assert_eq!(env.items.len(), 1);
        assert_eq!(env.items[0].symbol_name, "alpha");
        assert_eq!(env.shown, 1);
        assert_eq!(env.total, 3);
        assert_eq!(env.hidden, 2);
        assert!(env.truncated);
        assert_eq!(env.tokens_used, 88);
    }
}
