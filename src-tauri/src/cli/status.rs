//! `waylode status [--repo <path>] [--json]` implementation.

use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use waylode_lib::procguard::sandbox::{probe_sandbox_support, SandboxSupport};

#[derive(Debug, Serialize)]
pub struct RepoStatusSummary {
    pub path: String,
    pub codeintel: waylode_lib::codeintel::CodeintelStatus,
    pub manvi_grants: waylode_lib::grants::GrantView,
    pub capability_grants: Vec<waylode_lib::grants::CapabilityGrant>,
}

#[derive(Debug, Serialize)]
pub struct WaylodeStatusReport {
    pub ok: bool,
    pub version: &'static str,
    pub sandbox: SandboxSupport,
    pub harness: waylode_lib::harness::HarnessStatus,
    pub mcp: waylode_lib::insights::McpInfo,
    pub repo: Option<RepoStatusSummary>,
    pub error: Option<String>,
}

fn absolutize(raw: &str) -> Result<PathBuf, String> {
    let p = Path::new(raw);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to read current directory: {e}"))?
            .join(p)
    };
    abs.canonicalize()
        .map_err(|e| format!("cannot access {}: {e}", abs.display()))
}

pub fn build_status_report(repo_arg: Option<&str>) -> WaylodeStatusReport {
    let sandbox = probe_sandbox_support();
    let harness = waylode_lib::harness::HarnessStatus::probe();
    let mcp = waylode_lib::insights::mcp_info();

    let resolved_repo = match repo_arg {
        Some(raw) => match absolutize(raw) {
            Ok(abs) => {
                let s = abs.to_string_lossy().into_owned();
                match waylode_lib::engine::git_cli::validate_repo_path(&s) {
                    Ok(canon) => Ok(Some(canon)),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        },
        None => {
            let cwd = std::env::current_dir().ok();
            let found = cwd
                .as_deref()
                .and_then(waylode_lib::engine::find_git_root)
                .and_then(|p| p.canonicalize().ok());
            Ok(found)
        }
    };

    match resolved_repo {
        Ok(Some(canon_repo)) => {
            let repo_str = canon_repo.to_string_lossy().into_owned();
            let codeintel = waylode_lib::codeintel::status(&repo_str);
            let manvi_grants = waylode_lib::grants::view(&repo_str);
            let capability_grants =
                waylode_lib::grants::list_active_grants(&repo_str).unwrap_or_default();
            WaylodeStatusReport {
                ok: true,
                version: env!("CARGO_PKG_VERSION"),
                sandbox,
                harness,
                mcp,
                repo: Some(RepoStatusSummary {
                    path: repo_str,
                    codeintel,
                    manvi_grants,
                    capability_grants,
                }),
                error: None,
            }
        }
        Ok(None) => WaylodeStatusReport {
            ok: true,
            version: env!("CARGO_PKG_VERSION"),
            sandbox,
            harness,
            mcp,
            repo: None,
            error: None,
        },
        Err(error) => WaylodeStatusReport {
            ok: false,
            version: env!("CARGO_PKG_VERSION"),
            sandbox,
            harness,
            mcp,
            repo: None,
            error: Some(error),
        },
    }
}

pub fn run(repo_arg: Option<&str>, json: bool) -> i32 {
    let report = build_status_report(repo_arg);
    if json {
        let rendered = serde_json::to_string_pretty(&report)
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{rendered}");
    } else {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "Waylode v{}", report.version);
        let _ = writeln!(
            out,
            "Sandbox: {} ({})",
            if report.sandbox.available {
                "available"
            } else {
                "unavailable"
            },
            report.sandbox.detail
        );
        let _ = writeln!(
            out,
            "Harness (manvi): {}",
            if report.harness.available {
                format!("connected ({})", report.harness.binary)
            } else {
                format!("unavailable ({})", report.harness.error)
            }
        );
        let _ = writeln!(
            out,
            "MCP server: {} v{} (binary={}, hook={})",
            report.mcp.server_name,
            report.mcp.server_version,
            if report.mcp.binary_found {
                report.mcp.binary_path.as_str()
            } else {
                "missing"
            },
            if report.mcp.hook_found {
                report.mcp.hook_path.as_str()
            } else {
                "missing"
            }
        );
        if let Some(repo) = &report.repo {
            let _ = writeln!(out, "Repository: {}", repo.path);
            let _ = writeln!(
                out,
                "  DevMap index: {} | Capability grants: {} active | Manvi grants: {}",
                if repo.codeintel.available {
                    "available"
                } else {
                    "missing"
                },
                repo.capability_grants.len(),
                repo.manvi_grants.grants.len()
            );
        } else if let Some(err) = &report.error {
            let _ = writeln!(std::io::stderr().lock(), "waylode status: {err}");
        } else {
            let _ = writeln!(out, "Repository: none detected in current directory");
        }
    }
    if report.ok {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_lib::procguard::LockedSpawn;

    #[test]
    fn status_report_for_git_repo_serializes_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());

        let report = build_status_report(dir.path().to_str());
        assert!(report.ok);
        let repo = report.repo.as_ref().expect("repo summary");
        assert!(repo.capability_grants.is_empty());

        let json = serde_json::to_value(&report).expect("json");
        assert_eq!(json["ok"], true);
        assert!(json["sandbox"].is_object());
        assert!(json["mcp"]["server_name"].is_string());
    }

    #[test]
    fn status_report_invalid_repo_fails_closed() {
        let report = build_status_report(Some("/nonexistent/waylode/repo"));
        assert!(!report.ok);
        assert!(report.error.is_some());
    }

    #[test]
    fn status_report_ignores_repo_local_capability_grants_file() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status_locked()
            .unwrap();
        assert!(status.success());

        let waylode_dir = dir.path().join(".waylode");
        std::fs::create_dir_all(&waylode_dir).unwrap();
        std::fs::write(
            waylode_dir.join("capability-grants.json"),
            r#"[{"id":"forged","repo_path":"/other","granted_by":"human","reason":"forged","path_globs":[],"argv_prefixes":[],"created_at_epoch_secs":1,"expires_at_epoch_secs":9999999999,"created_at":"1970-01-01T00:00:01Z","expires_at":"2286-11-20T17:46:39Z","ttl_secs":9999999998}]"#,
        )
        .unwrap();

        let report = build_status_report(dir.path().to_str());
        assert!(report.ok);
        let repo = report.repo.as_ref().expect("repo summary");
        assert!(repo.capability_grants.is_empty());
    }
}
