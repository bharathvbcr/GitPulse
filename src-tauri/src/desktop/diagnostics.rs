//! 1-click `dc-redact`-scrubbed Diagnostics Support Bundle exporter.
//!
//! Collects OS/arch, CoW capability, Waylode/DevMap/Manvi binary versions,
//! `host-load` snapshot, active worktree counts & storage hygiene summary,
//! recent sanitized log tail, and MCP health — scrubbing every string through
//! `dc_redact`, Bearer/Basic/URL-credential patterns, and home username/path
//! stripping before emitting JSON or a store-mode `.zip` archive.

use crate::engine::cow_clone::{probe_cow_capability, CowCapabilityReport};
use crate::ipc_error::{CommandError, IpcError};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_LOG_LINES: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiagnosticsBundleReceipt {
    pub generated_at: String,
    pub output_path: Option<String>,
    pub redacted_count: usize,
    pub size_bytes: usize,
    pub bundle_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlatformInfo {
    pub os: String,
    pub arch: String,
    pub family: String,
    pub app_version: String,
    pub cow_capability: CowCapabilityReport,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BinaryVersionInfo {
    pub name: String,
    pub installed: bool,
    pub version: Option<String>,
    pub path: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BinariesSummary {
    pub waylode_version: String,
    pub devmap: BinaryVersionInfo,
    pub manvi: BinaryVersionInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostLoadSummary {
    pub platform: String,
    pub role: String,
    pub sensor_state: String,
    pub pressure: String,
    pub level: Option<String>,
    pub governor_tier: String,
    pub governor_reason: String,
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeSummary {
    pub repo_path: Option<String>,
    pub active_count: usize,
    pub branch_names: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageHygieneSummary {
    pub cleaner_enabled: bool,
    pub max_target_clones: u32,
    pub cache_entries_count: usize,
    pub cache_total_bytes: u64,
    pub cache_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpHealthSummary {
    pub protocol_version: String,
    pub server_name: String,
    pub server_version: String,
    pub binary_found: bool,
    pub binary_on_path: bool,
    pub hook_found: bool,
    pub plugin_found: bool,
    pub tool_count: usize,
    pub binary_error: String,
    pub hook_error: String,
    pub plugin_error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RedactionSummary {
    pub total_redactions: usize,
    pub secret_kinds: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiagnosticsBundle {
    pub schema_version: u32,
    pub generated_at: String,
    pub platform: PlatformInfo,
    pub binaries: BinariesSummary,
    pub host_load: HostLoadSummary,
    pub worktrees: WorktreeSummary,
    pub storage_hygiene: StorageHygieneSummary,
    pub mcp_health: McpHealthSummary,
    pub log_tail: Vec<String>,
    pub persisted_log_degraded: Option<String>,
    pub redaction_summary: RedactionSummary,
}

/// Home-directory and username values stripped from every field of the bundle.
#[derive(Debug, Clone, Default)]
pub struct RedactionContext {
    pub home_dirs: Vec<String>,
    pub usernames: Vec<String>,
}

impl RedactionContext {
    pub fn from_env() -> Self {
        let mut home_dirs = Vec::new();
        for key in ["HOME", "USERPROFILE"] {
            if let Ok(val) = std::env::var(key) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    home_dirs.push(trimmed.to_owned());
                    let slash = trimmed.replace('\\', "/");
                    if slash != trimmed {
                        home_dirs.push(slash);
                    }
                }
            }
        }
        let mut usernames = Vec::new();
        for key in ["USER", "USERNAME", "LOGNAME"] {
            if let Ok(val) = std::env::var(key) {
                let trimmed = val.trim();
                if trimmed.len() >= 2 {
                    usernames.push(trimmed.to_owned());
                }
            }
        }
        // Derive username from HOME/USERPROFILE tail as well.
        for home in &home_dirs {
            if let Some(name) = Path::new(home).file_name().and_then(|n| n.to_str()) {
                if name.len() >= 2 && !usernames.iter().any(|u| u == name) {
                    usernames.push(name.to_owned());
                }
            }
        }
        Self {
            home_dirs,
            usernames,
        }
    }
}

/// Wave-3 IPC entry point (registered in `lib.rs` at Wave-3 integration).
///
/// The webview never supplies a filesystem path. In-memory export is the
/// default (`save_to_disk` omitted or `false`). When `save_to_disk` is `true`,
/// the native save dialog picks the target path and writes only to that
/// user-selected handle without creating parent directories.
#[tauri::command(async)]
pub async fn cmd_export_diagnostics_bundle(
    repo_path: Option<String>,
    save_to_disk: Option<bool>,
) -> Result<DiagnosticsBundleReceipt, IpcError> {
    let (bundle, receipt) = tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_export_diagnostics_bundle"), move || {
            let bundle = build_diagnostics_bundle(repo_path.as_deref());
            let receipt = export_bundle_in_memory(&bundle)?;
            Ok::<_, CommandError>((bundle, receipt))
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("diagnostics export task failed: {e}")))??;

    if !save_to_disk.unwrap_or(false) {
        return Ok(receipt);
    }

    validate_export_size(receipt.bundle_json.len()).map_err(IpcError::from)?;
    let default_name = sanitized_diagnostics_file_name(&bundle.generated_at);
    // Use a single JSON filter matching `default_name` because `rfd::AsyncFileDialog::save_file`
    // only returns the selected path (not the active filter), and GTK/portal dialogs keep the
    // `.json` suffix when switching filters. Users typing a `.zip` filename still get a ZIP archive.
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title("Export diagnostics bundle")
        .set_file_name(&default_name)
        .add_filter("Diagnostics bundle (JSON)", &["json"])
        .save_file()
        .await
    else {
        return Ok(receipt);
    };

    let selected_path = handle.path().to_path_buf();
    let bundle_json = receipt.bundle_json;
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_export_diagnostics_bundle"), move || {
            write_bundle_to_selected_path(&bundle, &bundle_json, &selected_path)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("diagnostics save task failed: {e}")))?
}

/// Collects and redacts a full support diagnostics bundle in memory.
pub fn build_diagnostics_bundle(repo_path: Option<&str>) -> DiagnosticsBundle {
    let inputs = collect_live_inputs(repo_path);
    let ctx = RedactionContext::from_env();
    build_diagnostics_bundle_from_inputs(inputs, &ctx)
}

/// Internal helper for trusted Rust callers (such as `cmd_crash_report_bundle`)
/// that write a redacted diagnostics bundle directly to an app-owned path.
/// Never exposed over IPC.
pub(crate) fn export_diagnostics_bundle(
    repo_path: Option<&str>,
    output_path: Option<&str>,
) -> Result<DiagnosticsBundleReceipt, CommandError> {
    let bundle = build_diagnostics_bundle(repo_path);
    export_bundle_with_target(&bundle, output_path)
}

fn validate_export_size(len: usize) -> Result<(), String> {
    if len > crate::commands::MAX_EXPORT_BYTES {
        return Err(format!(
            "Diagnostics bundle exceeds the {} MiB export size limit.",
            crate::commands::MAX_EXPORT_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

fn sanitized_diagnostics_file_name(generated_at: &str) -> String {
    let cleaned: String = generated_at
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '.' => '-',
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' => c,
            _ => '-',
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    let suffix: String = trimmed.chars().take(64).collect();
    if suffix.is_empty() {
        "waylode-diagnostics.json".to_owned()
    } else {
        format!("waylode-diagnostics-{suffix}.json")
    }
}

fn build_diagnostics_zip(
    bundle: &DiagnosticsBundle,
    bundle_json: &str,
    redacted_count: usize,
) -> Vec<u8> {
    let log_txt = bundle.log_tail.join("\n");
    let readme = format!(
        "Waylode Diagnostics Support Bundle\nGenerated: {}\nRedactions Applied: {}\nFiles: diagnostics.json, log-tail.txt\n",
        bundle.generated_at, redacted_count
    );
    build_zip_archive(&[
        ("diagnostics.json", bundle_json.as_bytes()),
        ("log-tail.txt", log_txt.as_bytes()),
        ("README.txt", readme.as_bytes()),
    ])
}

fn export_bundle_in_memory(
    bundle: &DiagnosticsBundle,
) -> Result<DiagnosticsBundleReceipt, CommandError> {
    let bundle_json = serde_json::to_string_pretty(bundle)
        .map_err(|e| CommandError::plain(format!("serialize diagnostics bundle: {e}")))?;
    let redacted_count = bundle.redaction_summary.total_redactions;
    Ok(DiagnosticsBundleReceipt {
        generated_at: bundle.generated_at.clone(),
        output_path: None,
        redacted_count,
        size_bytes: bundle_json.len(),
        bundle_json,
    })
}

fn write_bundle_to_selected_path(
    bundle: &DiagnosticsBundle,
    bundle_json: &str,
    selected_path: &Path,
) -> Result<DiagnosticsBundleReceipt, CommandError> {
    if selected_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(CommandError::plain(
            "Diagnostics output path must not contain '..' segments",
        ));
    }

    let redacted_count = bundle.redaction_summary.total_redactions;
    let is_zip = selected_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));

    let written_bytes = if is_zip {
        let archive = build_diagnostics_zip(bundle, bundle_json, redacted_count);
        validate_export_size(archive.len()).map_err(CommandError::plain)?;
        crate::commands::write_export(selected_path, &archive).map_err(CommandError::plain)?;
        archive.len()
    } else {
        validate_export_size(bundle_json.len()).map_err(CommandError::plain)?;
        crate::commands::write_export(selected_path, bundle_json.as_bytes())
            .map_err(CommandError::plain)?;
        bundle_json.len()
    };

    Ok(DiagnosticsBundleReceipt {
        generated_at: bundle.generated_at.clone(),
        output_path: Some(selected_path.to_string_lossy().into_owned()),
        redacted_count,
        size_bytes: written_bytes,
        bundle_json: bundle_json.to_owned(),
    })
}

#[cfg(test)]
fn finalize_ipc_export(
    bundle: &DiagnosticsBundle,
    save_to_disk: bool,
    selected_path: Option<&Path>,
) -> Result<DiagnosticsBundleReceipt, CommandError> {
    let receipt = export_bundle_in_memory(bundle)?;
    if !save_to_disk {
        return Ok(receipt);
    }
    validate_export_size(receipt.bundle_json.len()).map_err(CommandError::plain)?;
    let Some(path) = selected_path else {
        return Ok(receipt);
    };
    write_bundle_to_selected_path(bundle, &receipt.bundle_json, path)
}

fn export_bundle_with_target(
    bundle: &DiagnosticsBundle,
    output_path: Option<&str>,
) -> Result<DiagnosticsBundleReceipt, CommandError> {
    let receipt = export_bundle_in_memory(bundle)?;
    let Some(raw_out) = output_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(receipt);
    };
    let bundle_json = receipt.bundle_json;
    let redacted_count = receipt.redacted_count;

    let out = PathBuf::from(raw_out);
    if out
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(CommandError::plain(
            "Diagnostics output path must not contain '..' segments",
        ));
    }
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| {
            CommandError::plain(format!(
                "Could not create diagnostics output directory '{}': {e}",
                parent.display()
            ))
        })?;
    }

    let is_zip = out
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));

    let written_bytes = if is_zip {
        let archive = build_diagnostics_zip(bundle, &bundle_json, redacted_count);
        std::fs::write(&out, &archive).map_err(|e| {
            CommandError::plain(format!(
                "Could not write diagnostics zip '{}': {e}",
                out.display()
            ))
        })?;
        archive.len()
    } else {
        std::fs::write(&out, bundle_json.as_bytes()).map_err(|e| {
            CommandError::plain(format!(
                "Could not write diagnostics json '{}': {e}",
                out.display()
            ))
        })?;
        bundle_json.len()
    };

    Ok(DiagnosticsBundleReceipt {
        generated_at: bundle.generated_at.clone(),
        output_path: Some(out.to_string_lossy().into_owned()),
        redacted_count,
        size_bytes: written_bytes,
        bundle_json,
    })
}

fn collect_live_inputs(repo_path: Option<&str>) -> DiagnosticsBundle {
    let probe_path = repo_path
        .map(Path::new)
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    let cow_capability = probe_cow_capability(&probe_path);
    let tools = crate::tool_install::status_all();
    let binaries = BinariesSummary {
        waylode_version: env!("CARGO_PKG_VERSION").to_owned(),
        devmap: BinaryVersionInfo {
            name: "devmap".to_owned(),
            installed: tools.devmap.installed,
            version: tools.devmap.version,
            path: tools.devmap.path,
            detail: tools.devmap.stale_config.or(tools.devmap.reason),
        },
        manvi: BinaryVersionInfo {
            name: "manvi".to_owned(),
            installed: tools.manvi.installed,
            version: tools.manvi.version,
            path: tools.manvi.path,
            detail: tools.manvi.stale_config.or(tools.manvi.reason),
        },
    };

    let sys = crate::sysload::status();
    let host_load = HostLoadSummary {
        platform: enum_json_str(&sys.platform),
        role: enum_json_str(&sys.role),
        sensor_state: enum_json_str(&sys.sensor.state),
        pressure: enum_json_str(&sys.pressure),
        level: sys.sensor.level.as_ref().map(enum_json_str),
        governor_tier: enum_json_str(&sys.governor.verdict.tier),
        governor_reason: enum_json_str(&sys.governor.verdict.reason),
        problems: sys.problems,
    };

    let worktrees = collect_worktrees(repo_path);
    let storage_hygiene = collect_hygiene();
    let mcp = crate::insights::mcp_info();
    let mcp_health = McpHealthSummary {
        protocol_version: mcp.protocol_version,
        server_name: mcp.server_name,
        server_version: mcp.server_version,
        binary_found: mcp.binary_found,
        binary_on_path: mcp.binary_on_path,
        hook_found: mcp.hook_found,
        plugin_found: mcp.plugin_found,
        tool_count: mcp.tools.len(),
        binary_error: mcp.binary_error,
        hook_error: mcp.hook_error,
        plugin_error: mcp.plugin_error,
    };

    let log_tail = crate::logging::diagnostic_tail(DEFAULT_LOG_LINES);
    let persisted = crate::logging::persisted_log(DEFAULT_LOG_LINES);
    let mut merged_tail = log_tail;
    if merged_tail.is_empty() && !persisted.lines.is_empty() {
        merged_tail = persisted.lines;
    }

    DiagnosticsBundle {
        schema_version: 1,
        generated_at: utc_now_iso8601(),
        platform: PlatformInfo {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            family: std::env::consts::FAMILY.to_owned(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            cow_capability,
        },
        binaries,
        host_load,
        worktrees,
        storage_hygiene,
        mcp_health,
        log_tail: merged_tail,
        persisted_log_degraded: persisted.degraded,
        redaction_summary: RedactionSummary {
            total_redactions: 0,
            secret_kinds: Vec::new(),
        },
    }
}

fn collect_worktrees(repo_path: Option<&str>) -> WorktreeSummary {
    let Some(raw) = repo_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return WorktreeSummary {
            repo_path: None,
            active_count: 0,
            branch_names: Vec::new(),
            error: None,
        };
    };
    match crate::engine::git_cli::validate_repo(raw).and_then(|canonical| {
        crate::engine::worktree::list_worktrees_lite(&canonical.to_string_lossy())
    }) {
        Ok(list) => WorktreeSummary {
            repo_path: Some(raw.to_owned()),
            active_count: list.len(),
            branch_names: list.into_iter().filter_map(|w| w.branch).collect(),
            error: None,
        },
        Err(err) => WorktreeSummary {
            repo_path: Some(raw.to_owned()),
            active_count: 0,
            branch_names: Vec::new(),
            error: Some(err.into_message()),
        },
    }
}

fn collect_hygiene() -> StorageHygieneSummary {
    let cleaner_enabled = crate::storage::hygiene::global::service()
        .and_then(|s| s.state())
        .map(|st| st.config.enabled)
        .unwrap_or(false);
    let budget = crate::storage::hygiene::global::clone_budget();
    match crate::storage::hygiene::cache_inventory() {
        Ok(inv) => {
            let total_bytes: u64 = inv.entries.iter().filter_map(|e| e.bytes).sum();
            StorageHygieneSummary {
                cleaner_enabled,
                max_target_clones: budget.max_target_clones,
                cache_entries_count: inv.entries.len(),
                cache_total_bytes: total_bytes,
                cache_error: None,
            }
        }
        Err(err) => StorageHygieneSummary {
            cleaner_enabled,
            max_target_clones: budget.max_target_clones,
            cache_entries_count: 0,
            cache_total_bytes: 0,
            cache_error: Some(err.into_message()),
        },
    }
}

fn enum_json_str<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

/// Applies full multi-pass redaction (`dc_redact` + Bearer/Basic/URL credentials +
/// home directories and usernames) to every string field in `raw`.
pub fn build_diagnostics_bundle_from_inputs(
    raw: DiagnosticsBundle,
    ctx: &RedactionContext,
) -> DiagnosticsBundle {
    let mut val = serde_json::to_value(&raw).unwrap_or(Value::Null);
    let mut tally = ScrubTally::default();
    scrub_json_value(&mut val, ctx, &mut tally);
    let mut scrubbed: DiagnosticsBundle = serde_json::from_value(val).unwrap_or(raw);
    scrubbed.redaction_summary = RedactionSummary {
        total_redactions: tally.count,
        secret_kinds: tally.kinds.into_iter().collect(),
    };
    scrubbed
}

#[derive(Default)]
struct ScrubTally {
    count: usize,
    kinds: BTreeSet<String>,
}

fn scrub_json_value(val: &mut Value, ctx: &RedactionContext, tally: &mut ScrubTally) {
    match val {
        Value::String(s) => {
            let (clean, count, kinds) = scrub_diagnostics_text(s, ctx);
            tally.count = tally.count.saturating_add(count);
            for k in kinds {
                tally.kinds.insert(k);
            }
            *s = clean;
        }
        Value::Array(arr) => {
            for item in arr {
                scrub_json_value(item, ctx, tally);
            }
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                scrub_json_value(v, ctx, tally);
            }
        }
        _ => {}
    }
}

/// Scrubs a single text string through home-path/username stripping, HTTP auth /
/// URL-credential / query-token regexes, and `dc_redact::redact_secrets_report`.
pub fn scrub_diagnostics_text(input: &str, ctx: &RedactionContext) -> (String, usize, Vec<String>) {
    static PEM_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static BEARER_RE: OnceLock<Regex> = OnceLock::new();
    static AUTH_HEADER_RE: OnceLock<Regex> = OnceLock::new();
    static URL_CRED_RE: OnceLock<Regex> = OnceLock::new();
    static QUERY_SECRET_RE: OnceLock<Regex> = OnceLock::new();
    static UNIX_USER_PATH_RE: OnceLock<Regex> = OnceLock::new();
    static WIN_USER_PATH_RE: OnceLock<Regex> = OnceLock::new();

    let pem_block_re = PEM_BLOCK_RE.get_or_init(|| {
        Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]+-----.*?-----END [A-Z0-9 ]+-----")
            .expect("valid pem block regex")
    });
    let bearer_re = BEARER_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9\-._~+/]+=*").expect("valid bearer regex")
    });
    let auth_header_re = AUTH_HEADER_RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(x-api-key|x-auth-token|x-access-token|authorization)\s*([:=])\s*[^\s,;]+",
        )
        .expect("valid header regex")
    });
    let url_cred_re = URL_CRED_RE.get_or_init(|| {
        Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)([^/\s:@]+):([^/\s@]+)@")
            .expect("valid url cred regex")
    });
    let query_secret_re = QUERY_SECRET_RE.get_or_init(|| {
        Regex::new(r"(?i)([?&](?:token|api_key|apikey|access_token|secret|password|auth)=)[^&#\s]+")
            .expect("valid query regex")
    });
    let unix_user_path_re = UNIX_USER_PATH_RE.get_or_init(|| {
        Regex::new(r"(/(?:Users|home)/)([^/\s:;,]+)").expect("valid unix path regex")
    });
    let win_user_path_re = WIN_USER_PATH_RE.get_or_init(|| {
        Regex::new(r"(?i)([A-Z]:[/\\]Users[/\\])([^/\\\s:;,]+)").expect("valid win path regex")
    });

    let mut text = input.to_owned();
    let mut redactions = 0usize;
    let mut kinds = Vec::new();

    // 1. Strip explicit home directory prefixes first (longest first).
    let mut homes = ctx.home_dirs.clone();
    homes.sort_by_key(|a| std::cmp::Reverse(a.len()));
    for home in &homes {
        if !home.is_empty() && text.contains(home.as_str()) {
            let matches = text.matches(home.as_str()).count();
            redactions += matches;
            text = text.replace(home.as_str(), "<HOME>");
            kinds.push("home_path".to_owned());
        }
    }

    // 2. Strip /Users/<name>, /home/<name>, C:\Users\<name>.
    if unix_user_path_re.is_match(&text) {
        let count = unix_user_path_re.find_iter(&text).count();
        redactions += count;
        text = unix_user_path_re
            .replace_all(&text, "${1}<USER>")
            .into_owned();
        kinds.push("home_username".to_owned());
    }
    if win_user_path_re.is_match(&text) {
        let count = win_user_path_re.find_iter(&text).count();
        redactions += count;
        text = win_user_path_re
            .replace_all(&text, "${1}<USER>")
            .into_owned();
        kinds.push("home_username".to_owned());
    }

    // 3. Strip explicit OS username occurrences on word boundaries.
    for user in &ctx.usernames {
        if user.len() < 2 {
            continue;
        }
        let escaped = regex::escape(user);
        if let Ok(re) = Regex::new(&format!(r"\b{escaped}\b")) {
            if re.is_match(&text) {
                redactions += re.find_iter(&text).count();
                text = re.replace_all(&text, "<USER>").into_owned();
                kinds.push("username".to_owned());
            }
        }
    }

    // 4. Strip multi-line PEM blocks, URL basic-auth credentials, Bearer/Basic headers, auth headers, and query tokens.
    if pem_block_re.is_match(&text) {
        redactions += pem_block_re.find_iter(&text).count();
        text = pem_block_re
            .replace_all(&text, "[REDACTED PRIVATE KEY BLOCK]")
            .into_owned();
        kinds.push("private_key_block".to_owned());
    }
    if url_cred_re.is_match(&text) {
        redactions += url_cred_re.find_iter(&text).count();
        text = url_cred_re
            .replace_all(&text, "${1}[REDACTED]@")
            .into_owned();
        kinds.push("url_credentials".to_owned());
    }
    if bearer_re.is_match(&text) {
        redactions += bearer_re.find_iter(&text).count();
        text = bearer_re.replace_all(&text, "${1} [REDACTED]").into_owned();
        kinds.push("bearer_token".to_owned());
    }
    if auth_header_re.is_match(&text) {
        redactions += auth_header_re.find_iter(&text).count();
        text = auth_header_re
            .replace_all(&text, "${1}${2} [REDACTED]")
            .into_owned();
        kinds.push("auth_header".to_owned());
    }
    if query_secret_re.is_match(&text) {
        redactions += query_secret_re.find_iter(&text).count();
        text = query_secret_re
            .replace_all(&text, "${1}[REDACTED]")
            .into_owned();
        kinds.push("query_token".to_owned());
    }

    // 5. Canonical dc-redact pass over every line.
    let dc_report = dc_redact::redact_secrets_report(&text);
    redactions += dc_report.spans;
    for kind in dc_report.kinds {
        kinds.push(kind.to_owned());
    }

    (dc_report.text, redactions, kinds)
}

fn utc_now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format_unix_secs_utc(secs)
}

fn format_unix_secs_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Builds a valid uncompressed (store-mode) PKZIP archive in pure Rust so
/// `.zip` export requires zero new crate dependencies.
pub fn build_zip_archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central_dir = Vec::new();

    for (name, data) in files {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = data.len() as u32;
        let local_offset = out.len() as u32;

        // Local file header (30 bytes + name)
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        out.extend_from_slice(&0u16.to_le_bytes()); // method: store
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header (46 bytes + name)
        central_dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // method: store
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk number
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central_dir.len() as u32;
    let count = files.len() as u16;
    out.extend_from_slice(&central_dir);

    // End of central directory record (22 bytes)
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adversarial_secret_and_username_redaction_strips_all_tokens_headers_and_paths() {
        let ctx = RedactionContext {
            home_dirs: vec![
                "/Users/alice_dev".to_owned(),
                r"C:\Users\bob_win".to_owned(),
            ],
            usernames: vec!["alice_dev".to_owned(), "bob_win".to_owned()],
        };

        let sample_raw = DiagnosticsBundle {
            schema_version: 1,
            generated_at: "2026-11-28T00:00:00Z".to_owned(),
            platform: PlatformInfo {
                os: "linux".to_owned(),
                arch: "x86_64".to_owned(),
                family: "unix".to_owned(),
                app_version: "0.2.0-beta.1".to_owned(),
                cow_capability: CowCapabilityReport {
                    backend: crate::engine::cow_clone::CowBackend::ByteCopyFallback,
                    supported: false,
                    filesystem: Some("ext4".to_owned()),
                    fallback_reason: Some("ext4 uses bounded copy".to_owned()),
                },
            },
            binaries: BinariesSummary {
                waylode_version: "0.2.0-beta.1".to_owned(),
                devmap: BinaryVersionInfo {
                    name: "devmap".to_owned(),
                    installed: true,
                    version: Some("0.2.5".to_owned()),
                    path: Some("/Users/alice_dev/.local/bin/devmap".to_owned()),
                    detail: None,
                },
                manvi: BinaryVersionInfo {
                    name: "manvi".to_owned(),
                    installed: true,
                    version: Some("0.1.0".to_owned()),
                    path: Some(r"C:\Users\bob_win\bin\manvi.exe".to_owned()),
                    detail: Some("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.secretpayload.sig123".to_owned()),
                },
            },
            host_load: HostLoadSummary {
                platform: "advise".to_owned(),
                role: "writer".to_owned(),
                sensor_state: "fresh".to_owned(),
                pressure: "normal".to_owned(),
                level: Some("normal".to_owned()),
                governor_tier: "clear".to_owned(),
                governor_reason: "healthy".to_owned(),
                problems: vec![
                    "fetch failed for https://alice_dev:superSecretPass99@github.com/org/repo.git?token=tok_secret_987654"
                        .to_owned(),
                ],
            },
            worktrees: WorktreeSummary {
                repo_path: Some("/home/charlie_ops/src/app".to_owned()),
                active_count: 3,
                branch_names: vec!["feat/main".to_owned()],
                error: None,
            },
            storage_hygiene: StorageHygieneSummary {
                cleaner_enabled: true,
                max_target_clones: 4,
                cache_entries_count: 2,
                cache_total_bytes: 1024,
                cache_error: Some("password=mySuperSecretPassword123".to_owned()),
            },
            mcp_health: McpHealthSummary {
                protocol_version: "2024-11-05".to_owned(),
                server_name: "waylode".to_owned(),
                server_version: "0.2.0".to_owned(),
                binary_found: true,
                binary_on_path: true,
                hook_found: true,
                plugin_found: true,
                tool_count: 12,
                binary_error: "OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnop".to_owned(),
                hook_error: "GITHUB=ghp_1234567890ABCDEFGHIJKLMNOPQRSTUVWXYZ".to_owned(),
                plugin_error: "SLACK=xoxb-1234567890-1234567890-abcdefghijklmnop AWS=AKIAIOSFODNN7EXAMPLE"
                    .to_owned(),
            },
            log_tail: vec![
                "ERROR auth header x-api-key: secret_api_header_val_999 failed".to_owned(),
                "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAtest\n-----END RSA PRIVATE KEY-----"
                    .to_owned(),
                "user=/Users/alice_dev/Code/app token=Basic dXNlcjpwYXNz".to_owned(),
            ],
            persisted_log_degraded: None,
            redaction_summary: RedactionSummary {
                total_redactions: 0,
                secret_kinds: Vec::new(),
            },
        };

        let scrubbed = build_diagnostics_bundle_from_inputs(sample_raw, &ctx);
        assert!(scrubbed.redaction_summary.total_redactions >= 10);

        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("support-bundle.zip");
        let receipt =
            export_bundle_with_target(&scrubbed, Some(&zip_path.to_string_lossy())).unwrap();

        let serialized = &receipt.bundle_json;
        for forbidden in [
            "alice_dev",
            "bob_win",
            "charlie_ops",
            "eyJhbGciOiJIUzI1NiJ9",
            "secretpayload",
            "superSecretPass99",
            "tok_secret_987654",
            "mySuperSecretPassword123",
            "1234567890abcdefghijklmnop",
            "ghp_1234567890ABCDEFGHIJKLMNOPQRSTUVWXYZ",
            "xoxb-1234567890-1234567890-abcdefghijklmnop",
            "AKIAIOSFODNN7EXAMPLE",
            "secret_api_header_val_999",
            "dXNlcjpwYXNz",
            "MIIEowIBAAKCAQEAtest",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "bundle leaked sensitive string `{forbidden}` in:\n{serialized}"
            );
        }

        let zip_bytes = std::fs::read(&zip_path).unwrap();
        assert!(
            zip_bytes.starts_with(b"PK\x03\x04"),
            "valid local file header"
        );
        assert!(
            zip_bytes.windows(16).any(|w| w == b"diagnostics.json"),
            "zip contains diagnostics.json"
        );
        assert!(
            zip_bytes.windows(12).any(|w| w == b"log-tail.txt"),
            "zip contains log-tail.txt"
        );
        // Ensure raw secret never reached the zip payload bytes either.
        assert!(!String::from_utf8_lossy(&zip_bytes).contains("eyJhbGciOiJIUzI1NiJ9"));
    }

    #[test]
    fn export_refuses_parent_traversal_paths() {
        let bundle = build_diagnostics_bundle_from_inputs(
            DiagnosticsBundle {
                schema_version: 1,
                generated_at: "2026-11-28T00:00:00Z".to_owned(),
                platform: PlatformInfo {
                    os: "macos".to_owned(),
                    arch: "aarch64".to_owned(),
                    family: "unix".to_owned(),
                    app_version: "0.2.0".to_owned(),
                    cow_capability: CowCapabilityReport {
                        backend: crate::engine::cow_clone::CowBackend::ApfsClonefile,
                        supported: true,
                        filesystem: Some("APFS".to_owned()),
                        fallback_reason: None,
                    },
                },
                binaries: BinariesSummary {
                    waylode_version: "0.2.0".to_owned(),
                    devmap: BinaryVersionInfo {
                        name: "devmap".to_owned(),
                        installed: false,
                        version: None,
                        path: None,
                        detail: None,
                    },
                    manvi: BinaryVersionInfo {
                        name: "manvi".to_owned(),
                        installed: false,
                        version: None,
                        path: None,
                        detail: None,
                    },
                },
                host_load: HostLoadSummary {
                    platform: "governed".to_owned(),
                    role: "not_sampling".to_owned(),
                    sensor_state: "dead".to_owned(),
                    pressure: "unavailable".to_owned(),
                    level: None,
                    governor_tier: "clear".to_owned(),
                    governor_reason: "not_governed".to_owned(),
                    problems: Vec::new(),
                },
                worktrees: WorktreeSummary {
                    repo_path: None,
                    active_count: 0,
                    branch_names: Vec::new(),
                    error: None,
                },
                storage_hygiene: StorageHygieneSummary {
                    cleaner_enabled: false,
                    max_target_clones: 2,
                    cache_entries_count: 0,
                    cache_total_bytes: 0,
                    cache_error: None,
                },
                mcp_health: McpHealthSummary {
                    protocol_version: "2024-11-05".to_owned(),
                    server_name: "waylode".to_owned(),
                    server_version: "0.2.0".to_owned(),
                    binary_found: false,
                    binary_on_path: false,
                    hook_found: false,
                    plugin_found: false,
                    tool_count: 0,
                    binary_error: String::new(),
                    hook_error: String::new(),
                    plugin_error: String::new(),
                },
                log_tail: Vec::new(),
                persisted_log_degraded: None,
                redaction_summary: RedactionSummary {
                    total_redactions: 0,
                    secret_kinds: Vec::new(),
                },
            },
            &RedactionContext::default(),
        );
        assert!(export_bundle_with_target(&bundle, Some("../escape.json")).is_err());
    }

    fn minimal_test_bundle() -> DiagnosticsBundle {
        build_diagnostics_bundle_from_inputs(
            DiagnosticsBundle {
                schema_version: 1,
                generated_at: "2026-11-28T00:00:00Z".to_owned(),
                platform: PlatformInfo {
                    os: "macos".to_owned(),
                    arch: "aarch64".to_owned(),
                    family: "unix".to_owned(),
                    app_version: "0.2.0".to_owned(),
                    cow_capability: CowCapabilityReport {
                        backend: crate::engine::cow_clone::CowBackend::ApfsClonefile,
                        supported: true,
                        filesystem: Some("APFS".to_owned()),
                        fallback_reason: None,
                    },
                },
                binaries: BinariesSummary {
                    waylode_version: "0.2.0".to_owned(),
                    devmap: BinaryVersionInfo {
                        name: "devmap".to_owned(),
                        installed: false,
                        version: None,
                        path: None,
                        detail: None,
                    },
                    manvi: BinaryVersionInfo {
                        name: "manvi".to_owned(),
                        installed: false,
                        version: None,
                        path: None,
                        detail: None,
                    },
                },
                host_load: HostLoadSummary {
                    platform: "governed".to_owned(),
                    role: "not_sampling".to_owned(),
                    sensor_state: "dead".to_owned(),
                    pressure: "unavailable".to_owned(),
                    level: None,
                    governor_tier: "clear".to_owned(),
                    governor_reason: "not_governed".to_owned(),
                    problems: Vec::new(),
                },
                worktrees: WorktreeSummary {
                    repo_path: None,
                    active_count: 0,
                    branch_names: Vec::new(),
                    error: None,
                },
                storage_hygiene: StorageHygieneSummary {
                    cleaner_enabled: false,
                    max_target_clones: 2,
                    cache_entries_count: 0,
                    cache_total_bytes: 0,
                    cache_error: None,
                },
                mcp_health: McpHealthSummary {
                    protocol_version: "2024-11-05".to_owned(),
                    server_name: "waylode".to_owned(),
                    server_version: "0.2.0".to_owned(),
                    binary_found: false,
                    binary_on_path: false,
                    hook_found: false,
                    plugin_found: false,
                    tool_count: 0,
                    binary_error: String::new(),
                    hook_error: String::new(),
                    plugin_error: String::new(),
                },
                log_tail: Vec::new(),
                persisted_log_degraded: None,
                redaction_summary: RedactionSummary {
                    total_redactions: 0,
                    secret_kinds: Vec::new(),
                },
            },
            &RedactionContext::default(),
        )
    }

    #[test]
    fn ipc_export_helper_never_writes_when_save_to_disk_is_false_or_cancelled() {
        let bundle = minimal_test_bundle();
        let dir = tempfile::tempdir().unwrap();
        let unrequested_path = dir.path().join("must-not-be-written.json");

        let in_memory = finalize_ipc_export(&bundle, false, Some(&unrequested_path)).unwrap();
        assert_eq!(in_memory.output_path, None);
        assert!(!unrequested_path.exists());

        let cancelled = finalize_ipc_export(&bundle, true, None).unwrap();
        assert_eq!(cancelled.output_path, None);
        assert!(!unrequested_path.exists());
    }

    #[test]
    fn ipc_save_helper_rejects_missing_parent_without_create_dir_all_and_rejects_parent_dir() {
        let bundle = minimal_test_bundle();
        let dir = tempfile::tempdir().unwrap();
        let missing_parent = dir.path().join("nonexistent-subdir");
        let target = missing_parent.join("diagnostics.json");

        let err = finalize_ipc_export(&bundle, true, Some(&target)).unwrap_err();
        assert!(
            err.message().contains("no longer exists"),
            "expected missing folder error, got: {}",
            err.message()
        );
        assert!(
            !missing_parent.exists(),
            "IPC save helper must not create missing parent directories"
        );
        assert!(!target.exists());

        let traversal = dir.path().join("..").join("escape.json");
        let traversal_err = finalize_ipc_export(&bundle, true, Some(&traversal)).unwrap_err();
        assert!(traversal_err.message().contains("'..'"));
    }

    #[test]
    fn ipc_save_helper_enforces_size_limit_and_writes_selected_file() {
        let bundle = minimal_test_bundle();
        let dir = tempfile::tempdir().unwrap();
        let json_path = dir.path().join("selected.json");

        let receipt = finalize_ipc_export(&bundle, true, Some(&json_path)).unwrap();
        assert_eq!(
            receipt.output_path.as_deref(),
            Some(json_path.to_string_lossy().as_ref())
        );
        assert_eq!(
            std::fs::read_to_string(&json_path).unwrap(),
            receipt.bundle_json
        );

        let zip_path = dir.path().join("selected.zip");
        let zip_receipt = finalize_ipc_export(&bundle, true, Some(&zip_path)).unwrap();
        assert_eq!(
            zip_receipt.output_path.as_deref(),
            Some(zip_path.to_string_lossy().as_ref())
        );
        let zip_bytes = std::fs::read(&zip_path).unwrap();
        assert!(
            zip_bytes.starts_with(b"PK\x03\x04"),
            "expected ZIP local file header for .zip path"
        );
        assert_eq!(zip_receipt.size_bytes, zip_bytes.len());

        let oversized_err =
            validate_export_size(crate::commands::MAX_EXPORT_BYTES + 1).unwrap_err();
        assert!(oversized_err.contains("16 MiB"));

        assert_eq!(
            sanitized_diagnostics_file_name("../2026:11:28T00:00:00Z\\evil"),
            "waylode-diagnostics-2026-11-28T00-00-00Z-evil.json"
        );
    }
}
