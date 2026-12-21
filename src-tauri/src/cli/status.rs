// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode status [--repo <path>] [--json]` implementation.

use crate::procguard::sandbox::{probe_sandbox_support, SandboxSupport};
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
pub struct RepoStatusSummary {
    pub path: String,
    pub codeintel: crate::codeintel::CodeintelStatus,
    pub manvi_grants: crate::grants::GrantView,
    pub capability_grants: Vec<crate::grants::CapabilityGrant>,
}

#[derive(Debug, Serialize)]
pub struct WaylodeStatusReport {
    pub ok: bool,
    pub version: &'static str,
    pub install_method: &'static str,
    pub sandbox: SandboxSupport,
    pub harness: crate::harness::HarnessStatus,
    pub mcp: crate::insights::McpInfo,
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
    let install_method = crate::desktop::updater::detect_install_method();
    let sandbox = probe_sandbox_support();
    let harness = crate::harness::HarnessStatus::probe();
    let mcp = crate::insights::mcp_info();

    let resolved_repo = match repo_arg {
        Some(raw) => match absolutize(raw) {
            Ok(abs) => {
                let s = abs.to_string_lossy().into_owned();
                match crate::engine::git_cli::validate_repo_path(&s) {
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
                .and_then(crate::engine::find_git_root)
                .and_then(|p| p.canonicalize().ok());
            Ok(found)
        }
    };

    match resolved_repo {
        Ok(Some(canon_repo)) => {
            let repo_str = canon_repo.to_string_lossy().into_owned();
            let codeintel = crate::codeintel::status(&repo_str);
            let manvi_grants = crate::grants::view(&repo_str);
            let capability_grants =
                crate::grants::list_active_grants(&repo_str).unwrap_or_default();
            WaylodeStatusReport {
                ok: true,
                version: env!("CARGO_PKG_VERSION"),
                install_method,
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
            install_method,
            sandbox,
            harness,
            mcp,
            repo: None,
            error: None,
        },
        Err(error) => WaylodeStatusReport {
            ok: false,
            version: env!("CARGO_PKG_VERSION"),
            install_method,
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
        let _ = writeln!(out, "Install method: {}", report.install_method);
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
    use crate::procguard::LockedSpawn;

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
        assert!(json["install_method"].is_string());
        assert!(json["sandbox"].is_object());
        assert!(json["mcp"]["server_name"].is_string());
    }

    #[test]
    fn status_report_invalid_repo_fails_closed() {
        let report = build_status_report(Some("/nonexistent/waylode/repo"));
        assert!(!report.ok);
        assert!(report.error.is_some());
    }
}
