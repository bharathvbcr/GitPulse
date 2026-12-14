//! Version-negotiated `dcstore` CLI process seam for shared workbench profiles.
//!
//! Routes workbench profile upgrades and `work` requests through the installed
//! `dcstore` executable after validating `dcstore --version` compatibility, so
//! Waylode can open, upgrade (with backup), read, and mutate newer workbench
//! schemas (such as DevCouncil schema 18) without failing on the vendored
//! SQLite reader's `schema_unsupported` check.
//!
//! Every subprocess invocation enforces a killable wall-clock deadline and
//! bounded stdout/stderr capture via [`crate::engine::process::run_bounded_capped`].

use crate::engine::process::{self, Incomplete};
use crate::workbench::{WorkbenchError, WORKBENCH_SCHEMA};
use serde_json::Value;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// Default wall-clock deadline for one `dcstore` subprocess invocation.
pub const DEFAULT_DCSTORE_TIMEOUT: Duration = Duration::from_secs(30);

/// Default stdout/stderr capture ceiling (8 MiB) for `dcstore` invocations.
pub const DEFAULT_DCSTORE_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// Environment variable overrides checked before GUI-safe `PATH` lookup.
pub const WAYLODE_DCSTORE_BIN_ENV: &str = "WAYLODE_DCSTORE_BIN";
pub const MANVI_STORE_BINARY_ENV: &str = "MANVI_STORE_BINARY";

/// Runtime configuration for `dcstore` subprocess invocations.
#[derive(Debug, Clone)]
pub struct DcstoreConfig {
    /// Explicit binary override. When `None`, resolves via `WAYLODE_DCSTORE_BIN`,
    /// `MANVI_STORE_BINARY`, or [`crate::engine::process::find_external_tool`]
    /// (which searches GUI-safe fallback dirs such as `~/.cargo/bin` on macOS,
    /// Linux, and Windows).
    pub binary: Option<String>,
    /// Killable wall-clock deadline enforced on every subprocess invocation.
    pub timeout: Duration,
    /// Hard byte cap on captured stdout and stderr per invocation.
    pub max_output_bytes: usize,
}

impl Default for DcstoreConfig {
    fn default() -> Self {
        Self {
            binary: None,
            timeout: DEFAULT_DCSTORE_TIMEOUT,
            max_output_bytes: DEFAULT_DCSTORE_MAX_OUTPUT_BYTES,
        }
    }
}

/// Validated identity and schema metadata reported by `dcstore --version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DcstoreVersion {
    pub binary: String,
    pub version: String,
    pub schema_version: Option<i64>,
    pub workbench_schema: i64,
}

/// Outcome of `dcstore --db <profile> work --method store.upgrade --input {}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DcstoreUpgradeReport {
    pub from: i64,
    pub to: i64,
    pub upgraded: bool,
    pub backup: Option<String>,
}

/// Structured unavailability reason from the `dcstore` process seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DcstoreUnavailable {
    BinaryNotFound {
        detail: String,
    },
    IncompatibleVersion {
        binary: String,
        detail: String,
    },
    Timeout {
        binary: String,
        command: String,
        timeout_ms: u64,
    },
    OutputLimitExceeded {
        binary: String,
        command: String,
        max_bytes: usize,
    },
    ExecutionFailed {
        binary: String,
        command: String,
        detail: String,
    },
}

impl DcstoreUnavailable {
    pub fn is_binary_missing(&self) -> bool {
        matches!(self, Self::BinaryNotFound { .. })
    }

    pub fn into_workbench_error(self) -> WorkbenchError {
        match self {
            Self::BinaryNotFound { detail } => WorkbenchError::new(
                "dcstore_not_found",
                format!(
                    "dcstore binary not found ({detail}); install dcstore from DevCouncil to open newer workbench profiles"
                ),
            ),
            Self::IncompatibleVersion { binary, detail } => WorkbenchError::new(
                "dcstore_incompatible",
                format!(
                    "installed dcstore at {binary} is incompatible: {detail}; update dcstore from DevCouncil"
                ),
            ),
            Self::Timeout {
                command,
                timeout_ms,
                ..
            } => WorkbenchError::new(
                "timeout",
                format!("dcstore {command} timed out after {timeout_ms} ms"),
            ),
            Self::OutputLimitExceeded {
                command, max_bytes, ..
            } => WorkbenchError::new(
                "output_limit_exceeded",
                format!("dcstore {command} exceeded output capture limit of {max_bytes} bytes"),
            ),
            Self::ExecutionFailed {
                command, detail, ..
            } => WorkbenchError::new("store_error", format!("dcstore {command} failed: {detail}")),
        }
    }
}

/// Resolves the `dcstore` binary path across macOS, Linux, and Windows GUI environments.
pub fn resolve_binary(config: &DcstoreConfig) -> Result<String, DcstoreUnavailable> {
    if let Some(ref explicit) = config.binary {
        let trimmed = explicit.trim();
        if trimmed.is_empty() {
            return Err(DcstoreUnavailable::BinaryNotFound {
                detail: "configured dcstore binary path is empty".to_string(),
            });
        }
        return Ok(trimmed.to_string());
    }
    for env_name in [WAYLODE_DCSTORE_BIN_ENV, MANVI_STORE_BINARY_ENV] {
        if let Some(choice) = std::env::var_os(env_name).filter(|v| !v.is_empty()) {
            let as_path = Path::new(&choice);
            if as_path.components().count() > 1 {
                return Ok(choice.to_string_lossy().into_owned());
            }
            let name = choice.to_string_lossy();
            return process::find_external_tool(&name).ok_or_else(|| {
                DcstoreUnavailable::BinaryNotFound {
                    detail: format!("{env_name}={name:?} was not found on PATH"),
                }
            });
        }
    }
    process::find_external_tool("dcstore").ok_or_else(|| DcstoreUnavailable::BinaryNotFound {
        detail: "`dcstore` is not on PATH or standard install directories".to_string(),
    })
}

fn run_dcstore(
    binary: &str,
    command_label: &str,
    args: &[String],
    config: &DcstoreConfig,
) -> Result<(bool, i32, String, String), DcstoreUnavailable> {
    let mut cmd = Command::new(binary);
    cmd.current_dir(std::env::temp_dir());
    cmd.args(args);
    let run = process::run_bounded_capped(
        cmd,
        "dcstore",
        config.timeout,
        None,
        config.max_output_bytes,
    )
    .map_err(|err| {
        let msg = err.into_message();
        if process::is_run_timeout(&msg) {
            DcstoreUnavailable::Timeout {
                binary: binary.to_string(),
                command: command_label.to_string(),
                timeout_ms: u64::try_from(config.timeout.as_millis()).unwrap_or(u64::MAX),
            }
        } else {
            DcstoreUnavailable::ExecutionFailed {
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
            | Incomplete::OverCap(cap) => DcstoreUnavailable::OutputLimitExceeded {
                binary: binary.to_string(),
                command: command_label.to_string(),
                max_bytes: cap,
            },
            Incomplete::Deadline { over_cap: None, .. } => DcstoreUnavailable::Timeout {
                binary: binary.to_string(),
                command: command_label.to_string(),
                timeout_ms: u64::try_from(config.timeout.as_millis()).unwrap_or(u64::MAX),
            },
            Incomplete::Unread(why) => DcstoreUnavailable::ExecutionFailed {
                binary: binary.to_string(),
                command: command_label.to_string(),
                detail: format!("output stream incomplete: {why}"),
            },
        });
    }

    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    Ok((run.success, run.status_code, stdout, stderr))
}

/// Pure parser for `dcstore --version` JSON output.
pub fn parse_version_payload(
    binary: &str,
    payload: &Value,
) -> Result<DcstoreVersion, DcstoreUnavailable> {
    let Some(obj) = payload.as_object() else {
        return Err(DcstoreUnavailable::IncompatibleVersion {
            binary: binary.to_string(),
            detail: "version output was not a JSON object".to_string(),
        });
    };
    if obj.get("ok") != Some(&Value::Bool(true)) {
        return Err(DcstoreUnavailable::IncompatibleVersion {
            binary: binary.to_string(),
            detail: "dcstore --version did not report ok=true".to_string(),
        });
    }
    let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
    let component = obj.get("component").and_then(Value::as_str).unwrap_or("");
    let identity_ok =
        matches!(id, "dcstore" | "dc-store") || matches!(component, "dcstore" | "dc-store");
    if !identity_ok {
        return Err(DcstoreUnavailable::IncompatibleVersion {
            binary: binary.to_string(),
            detail: format!("unexpected component identity (id={id:?}, component={component:?})"),
        });
    }
    let version = obj
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DcstoreUnavailable::IncompatibleVersion {
            binary: binary.to_string(),
            detail: "missing non-empty version field".to_string(),
        })?
        .to_string();
    let workbench_schema = obj
        .get("workbench_schema")
        .and_then(Value::as_i64)
        .ok_or_else(|| DcstoreUnavailable::IncompatibleVersion {
            binary: binary.to_string(),
            detail: format!("missing numeric workbench_schema (requires >= {WORKBENCH_SCHEMA})"),
        })?;
    if workbench_schema < WORKBENCH_SCHEMA {
        return Err(DcstoreUnavailable::IncompatibleVersion {
            binary: binary.to_string(),
            detail: format!(
                "reports workbench_schema {workbench_schema}, older than minimum supported {WORKBENCH_SCHEMA}"
            ),
        });
    }
    let schema_version = obj.get("schema_version").and_then(Value::as_i64);
    Ok(DcstoreVersion {
        binary: binary.to_string(),
        version,
        schema_version,
        workbench_schema,
    })
}

/// Probes `dcstore --version` and validates identity and `workbench_schema >= WORKBENCH_SCHEMA`.
pub fn probe_version(config: &DcstoreConfig) -> Result<DcstoreVersion, DcstoreUnavailable> {
    let binary = resolve_binary(config)?;
    let args = vec!["--version".to_string()];
    let (success, code, stdout, stderr) = run_dcstore(&binary, "--version", &args, config)?;
    if !success {
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().chars().take(512).collect()
        } else if !stdout.trim().is_empty() {
            stdout.trim().chars().take(512).collect()
        } else {
            format!("exited with status {code}")
        };
        return Err(DcstoreUnavailable::IncompatibleVersion { binary, detail });
    }
    let parsed: Value = serde_json::from_str(stdout.trim()).map_err(|e| {
        DcstoreUnavailable::IncompatibleVersion {
            binary: binary.clone(),
            detail: format!("non-JSON --version output: {e}"),
        }
    })?;
    parse_version_payload(&binary, &parsed)
}

/// Executes one workbench method through an already-validated `dcstore` binary:
/// `dcstore --db <profile> work --method <method> --input <input>`.
pub fn work_request_with_binary(
    binary: &str,
    profile: &Path,
    method: &str,
    input: &str,
    config: &DcstoreConfig,
) -> Result<Value, WorkbenchError> {
    let args = vec![
        "--db".to_string(),
        profile.to_string_lossy().into_owned(),
        "work".to_string(),
        "--method".to_string(),
        method.to_string(),
        "--input".to_string(),
        input.to_string(),
    ];
    let (success, code, stdout, stderr) = run_dcstore(binary, method, &args, config)
        .map_err(DcstoreUnavailable::into_workbench_error)?;
    let parsed: Option<Value> = serde_json::from_str(stdout.trim()).ok();

    if let Some(val) = parsed {
        if val.get("ok") == Some(&Value::Bool(false)) {
            let err_code = val
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("store_error");
            let err_msg = val
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("dcstore work request failed");
            return Err(WorkbenchError::new(err_code, err_msg));
        }
        if success {
            return Ok(val);
        }
        let err_msg = val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("dcstore exited non-zero");
        return Err(WorkbenchError::new("store_error", err_msg));
    }

    if !success {
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().chars().take(512).collect::<String>()
        } else {
            format!("dcstore exited with status {code}")
        };
        return Err(WorkbenchError::new("store_error", detail));
    }

    Err(WorkbenchError::new(
        "protocol_error",
        format!("dcstore {method} returned non-JSON stdout"),
    ))
}

/// Runs the desktop-owned backed-up schema upgrade gate through `dcstore`:
/// `dcstore --db <profile> work --method store.upgrade --input {}`.
///
/// DevCouncil's `store.upgrade` takes and verifies an online SQLite backup
/// before applying any schema migration, preserving Waylode's desktop-owned
/// backup guarantee.
pub fn upgrade_profile_with_binary(
    binary: &str,
    profile: &Path,
    config: &DcstoreConfig,
) -> Result<DcstoreUpgradeReport, WorkbenchError> {
    let val = work_request_with_binary(binary, profile, "store.upgrade", "{}", config)?;
    let item = val.get("item").ok_or_else(|| {
        WorkbenchError::new(
            "protocol_error",
            "dcstore store.upgrade response omitted `item`",
        )
    })?;
    Ok(DcstoreUpgradeReport {
        from: item.get("from").and_then(Value::as_i64).unwrap_or(0),
        to: item
            .get("to")
            .or_else(|| item.get("revision"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        upgraded: item
            .get("upgraded")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        backup: item
            .get("backup")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_schema_18_dcstore_version_payload() {
        let payload = json!({
            "ok": true,
            "id": "dcstore",
            "component": "dc-store",
            "version": "0.2.5",
            "schema_version": 4,
            "workbench_schema": 18
        });
        let ver = parse_version_payload("/usr/local/bin/dcstore", &payload).unwrap();
        assert_eq!(ver.version, "0.2.5");
        assert_eq!(ver.schema_version, Some(4));
        assert_eq!(ver.workbench_schema, 18);
    }

    #[test]
    fn rejects_impostor_or_older_dcstore_version() {
        let impostor = json!({
            "ok": true,
            "id": "something-else",
            "component": "other",
            "version": "1.0.0",
            "workbench_schema": 18
        });
        assert!(matches!(
            parse_version_payload("/bin/fake", &impostor),
            Err(DcstoreUnavailable::IncompatibleVersion { .. })
        ));

        let older = json!({
            "ok": true,
            "id": "dcstore",
            "component": "dc-store",
            "version": "0.2.1",
            "workbench_schema": WORKBENCH_SCHEMA - 1
        });
        assert!(matches!(
            parse_version_payload("/bin/old", &older),
            Err(DcstoreUnavailable::IncompatibleVersion { .. })
        ));

        let missing_schema = json!({
            "ok": true,
            "id": "dcstore",
            "component": "dc-store",
            "version": "0.2.2"
        });
        assert!(matches!(
            parse_version_payload("/bin/legacy", &missing_schema),
            Err(DcstoreUnavailable::IncompatibleVersion { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn enforces_timeout_and_output_byte_caps() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let slow = dir.path().join("slow-dcstore");
        std::fs::write(&slow, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = DcstoreConfig {
            binary: Some(slow.to_string_lossy().into_owned()),
            timeout: Duration::from_millis(150),
            ..Default::default()
        };
        let err = probe_version(&cfg).unwrap_err();
        assert!(
            matches!(err, DcstoreUnavailable::Timeout { .. }),
            "expected Timeout, got {err:?}"
        );

        let loud = dir.path().join("loud-dcstore");
        std::fs::write(&loud, "#!/bin/sh\nhead -c 65536 /dev/zero | tr '\\0' 'x'\n").unwrap();
        std::fs::set_permissions(&loud, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = DcstoreConfig {
            binary: Some(loud.to_string_lossy().into_owned()),
            timeout: Duration::from_secs(5),
            max_output_bytes: 1024,
        };
        let err = probe_version(&cfg).unwrap_err();
        assert!(
            matches!(err, DcstoreUnavailable::OutputLimitExceeded { .. }),
            "expected OutputLimitExceeded, got {err:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn upgrades_and_mutates_schema_18_profile_via_dcstore_cli() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("workbench.sqlite");
        let fake = dir.path().join("fake-dcstore");
        let script = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf '%s\n' '{"ok":true,"id":"dcstore","component":"dc-store","version":"0.2.5","schema_version":4,"workbench_schema":18}'
  exit 0
fi
case "$*" in
  *"--method store.upgrade"*)
    printf '%s\n' '{"ok":true,"item":{"id":"schema","revision":18,"from":17,"to":18,"upgraded":true,"backup":"/tmp/workbench.pre-schema-18.bak","pruned_backups":[]}}'
    ;;
  *"--method items.put"*)
    printf '%s\n' '{"ok":true,"sequence":1,"item":{"id":"task-1","title":"Schema 18 task"}}'
    ;;
  *"--method items.list"*)
    printf '%s\n' '{"ok":true,"items":[{"id":"task-1","title":"Schema 18 task"}]}'
    ;;
  *)
    printf '%s\n' '{"ok":false,"code":"unknown_method","error":"unexpected method"}'
    exit 0
    ;;
esac
"#;
        std::fs::write(&fake, script).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = DcstoreConfig {
            binary: Some(fake.to_string_lossy().into_owned()),
            timeout: Duration::from_secs(5),
            ..Default::default()
        };
        let ver = probe_version(&cfg).unwrap();
        assert_eq!(ver.workbench_schema, 18);

        let report = upgrade_profile_with_binary(&ver.binary, &db, &cfg).unwrap();
        assert_eq!(report.from, 17);
        assert_eq!(report.to, 18);
        assert!(report.upgraded);
        assert_eq!(
            report.backup.as_deref(),
            Some("/tmp/workbench.pre-schema-18.bak")
        );

        let put = work_request_with_binary(
            &ver.binary,
            &db,
            "items.put",
            r#"{"id":"task-1","title":"Schema 18 task"}"#,
            &cfg,
        )
        .unwrap();
        assert_eq!(put["item"]["id"], "task-1");

        let list = work_request_with_binary(&ver.binary, &db, "items.list", "{}", &cfg).unwrap();
        assert_eq!(list["items"].as_array().unwrap().len(), 1);
    }
}
