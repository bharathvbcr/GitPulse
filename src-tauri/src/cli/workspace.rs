//! `waylode workspace <export|import|rebind>` CLI subcommands.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use waylode_lib::workspace::migrate::{
    export_workspace, import_workspace, rebind_workspace, ExportOptions, ImportOptions,
    RebindOptions,
};

pub const WORKSPACE_USAGE: &str = "\
waylode workspace - Offline workspace archive export, import, and host-path rebinding

USAGE:
    waylode workspace export --output <archive> [--repo <path>] [--config-dir <dir>] [--json]
    waylode workspace import --archive <archive> [--repo <path>] [--config-dir <dir>] [--json]
    waylode workspace rebind --old-root <path> --new-root <path> [--config-dir <dir>] [--json]

SUBCOMMANDS:
    export    Bundle workbench, ledger, terminal sessions, stack lease, devmap, and trust records
    import    Verify archive checksums and SQLite integrity, then stage and install offline
    rebind    Rewrite host paths, recompute fnv1a64 keys, and re-stamp trust & stack leases

OPTIONS:
    --repo <path>        Repository root (defaults to current git checkout)
    --output <archive>   Output archive path for `export`
    --archive <archive>  Input archive path for `import`
    --old-root <path>    Previous absolute repository root path for `rebind`
    --new-root <path>    Destination absolute repository root path for `rebind`
    --config-dir <dir>   Override Waylode profile directory (defaults to host profile dir)
    --json               Emit machine-readable JSON output
    -h, --help           Print this help message
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceCommand {
    Export {
        repo: Option<String>,
        output: String,
        config_dir: Option<String>,
        json: bool,
    },
    Import {
        archive: String,
        repo: Option<String>,
        config_dir: Option<String>,
        json: bool,
    },
    Rebind {
        old_root: String,
        new_root: String,
        config_dir: Option<String>,
        json: bool,
    },
    Help(&'static str),
}

pub fn parse(args: &[OsString]) -> Result<WorkspaceCommand, String> {
    let Some(sub_os) = args.first() else {
        return Ok(WorkspaceCommand::Help(WORKSPACE_USAGE));
    };
    let sub = sub_os
        .to_str()
        .ok_or_else(|| "non-UTF-8 subcommand to `waylode workspace`".to_string())?;
    let rest = &args[1..];
    match sub {
        "-h" | "--help" => Ok(WorkspaceCommand::Help(WORKSPACE_USAGE)),
        "export" => parse_export(rest),
        "import" => parse_import(rest),
        "rebind" => parse_rebind(rest),
        other => Err(format!(
            "unknown subcommand `{other}` for `waylode workspace` (expected export, import, or rebind)"
        )),
    }
}

fn take_value<'a>(args: &'a [OsString], idx: &mut usize, flag: &str) -> Result<String, String> {
    let val = args
        .get(*idx + 1)
        .and_then(|v| v.to_str())
        .ok_or_else(|| format!("`{flag}` requires a value"))?;
    if val.is_empty() {
        return Err(format!("`{flag}` requires a non-empty value"));
    }
    *idx += 1;
    Ok(val.to_string())
}

fn strip_eq_value<'a>(arg: &'a str, prefix: &str) -> Result<Option<String>, String> {
    if let Some(val) = arg.strip_prefix(prefix) {
        if val.is_empty() {
            return Err(format!("`{prefix}` requires a non-empty value"));
        }
        return Ok(Some(val.to_string()));
    }
    Ok(None)
}

fn parse_export(args: &[OsString]) -> Result<WorkspaceCommand, String> {
    let mut repo = None;
    let mut output = None;
    let mut config_dir = None;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode workspace export`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(WorkspaceCommand::Help(WORKSPACE_USAGE));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--output" || arg == "-o" {
            output = Some(take_value(args, &mut i, arg)?);
        } else if let Some(val) = strip_eq_value(arg, "--output=")? {
            output = Some(val);
        } else if arg == "--config-dir" {
            config_dir = Some(take_value(args, &mut i, "--config-dir")?);
        } else if let Some(val) = strip_eq_value(arg, "--config-dir=")? {
            config_dir = Some(val);
        } else {
            return Err(format!(
                "unknown option `{arg}` for `waylode workspace export`"
            ));
        }
        i += 1;
    }
    let output = output
        .ok_or_else(|| "`waylode workspace export` requires `--output <archive>`".to_string())?;
    Ok(WorkspaceCommand::Export {
        repo,
        output,
        config_dir,
        json,
    })
}

fn parse_import(args: &[OsString]) -> Result<WorkspaceCommand, String> {
    let mut archive = None;
    let mut repo = None;
    let mut config_dir = None;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode workspace import`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(WorkspaceCommand::Help(WORKSPACE_USAGE));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--archive" || arg == "-a" {
            archive = Some(take_value(args, &mut i, arg)?);
        } else if let Some(val) = strip_eq_value(arg, "--archive=")? {
            archive = Some(val);
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--config-dir" {
            config_dir = Some(take_value(args, &mut i, "--config-dir")?);
        } else if let Some(val) = strip_eq_value(arg, "--config-dir=")? {
            config_dir = Some(val);
        } else {
            return Err(format!(
                "unknown option `{arg}` for `waylode workspace import`"
            ));
        }
        i += 1;
    }
    let archive = archive
        .ok_or_else(|| "`waylode workspace import` requires `--archive <archive>`".to_string())?;
    Ok(WorkspaceCommand::Import {
        archive,
        repo,
        config_dir,
        json,
    })
}

fn parse_rebind(args: &[OsString]) -> Result<WorkspaceCommand, String> {
    let mut old_root = None;
    let mut new_root = None;
    let mut config_dir = None;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode workspace rebind`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(WorkspaceCommand::Help(WORKSPACE_USAGE));
        } else if arg == "--json" {
            json = true;
        } else if arg == "--old-root" {
            old_root = Some(take_value(args, &mut i, "--old-root")?);
        } else if let Some(val) = strip_eq_value(arg, "--old-root=")? {
            old_root = Some(val);
        } else if arg == "--new-root" {
            new_root = Some(take_value(args, &mut i, "--new-root")?);
        } else if let Some(val) = strip_eq_value(arg, "--new-root=")? {
            new_root = Some(val);
        } else if arg == "--config-dir" {
            config_dir = Some(take_value(args, &mut i, "--config-dir")?);
        } else if let Some(val) = strip_eq_value(arg, "--config-dir=")? {
            config_dir = Some(val);
        } else {
            return Err(format!(
                "unknown option `{arg}` for `waylode workspace rebind`"
            ));
        }
        i += 1;
    }
    let old_root = old_root
        .ok_or_else(|| "`waylode workspace rebind` requires `--old-root <path>`".to_string())?;
    let new_root = new_root
        .ok_or_else(|| "`waylode workspace rebind` requires `--new-root <path>`".to_string())?;
    Ok(WorkspaceCommand::Rebind {
        old_root,
        new_root,
        config_dir,
        json,
    })
}

fn resolve_repo_root(repo: Option<&str>) -> Result<PathBuf, String> {
    if let Some(raw) = repo {
        Ok(PathBuf::from(raw))
    } else {
        let cwd = std::env::current_dir()
            .map_err(|e| format!("failed to read current directory: {e}"))?;
        waylode_lib::engine::find_git_root(&cwd).ok_or_else(|| {
            "not inside a Git repository; pass `--repo <path>` explicitly".to_string()
        })
    }
}

fn resolve_config_dir(override_dir: Option<&str>) -> Result<PathBuf, String> {
    if let Some(raw) = override_dir {
        Ok(PathBuf::from(raw))
    } else {
        waylode_lib::tool_config::default_config_dir().ok_or_else(|| {
            "cannot resolve Waylode profile directory; pass `--config-dir <dir>`".to_string()
        })
    }
}

fn emit_error(json: bool, err: &str) -> i32 {
    if json {
        let payload = serde_json::json!({ "ok": false, "error": err });
        let _ = writeln!(std::io::stdout().lock(), "{payload}");
    } else {
        let _ = writeln!(std::io::stderr().lock(), "waylode workspace: {err}");
    }
    1
}

pub fn run(cmd: WorkspaceCommand) -> i32 {
    match cmd {
        WorkspaceCommand::Help(text) => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            0
        }
        WorkspaceCommand::Export {
            repo,
            output,
            config_dir,
            json,
        } => {
            let repo_root = match resolve_repo_root(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, &e),
            };
            let config_dir = match resolve_config_dir(config_dir.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, &e),
            };
            match export_workspace(&ExportOptions {
                repo_root,
                config_dir,
                output_archive: PathBuf::from(output),
            }) {
                Ok(report) => {
                    if json {
                        let rendered = serde_json::to_string_pretty(&report)
                            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
                        let _ = writeln!(std::io::stdout().lock(), "{rendered}");
                    } else {
                        let mut out = std::io::stdout().lock();
                        let _ = writeln!(
                            out,
                            "Exported {} entries ({} bytes) to {}",
                            report.entries_exported, report.total_bytes, report.archive_path
                        );
                    }
                    0
                }
                Err(e) => emit_error(json, &e),
            }
        }
        WorkspaceCommand::Import {
            archive,
            repo,
            config_dir,
            json,
        } => {
            let repo_root = match resolve_repo_root(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, &e),
            };
            let config_dir = match resolve_config_dir(config_dir.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, &e),
            };
            match import_workspace(&ImportOptions {
                archive_path: PathBuf::from(archive),
                repo_root,
                config_dir,
            }) {
                Ok(report) => {
                    if json {
                        let rendered = serde_json::to_string_pretty(&report)
                            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
                        let _ = writeln!(std::io::stdout().lock(), "{rendered}");
                    } else {
                        let mut out = std::io::stdout().lock();
                        let _ = writeln!(
                            out,
                            "Imported {} entries from {} into {}",
                            report.entries_imported, report.archive_path, report.repo_root
                        );
                    }
                    0
                }
                Err(e) => emit_error(json, &e),
            }
        }
        WorkspaceCommand::Rebind {
            old_root,
            new_root,
            config_dir,
            json,
        } => {
            let config_dir = match resolve_config_dir(config_dir.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, &e),
            };
            match rebind_workspace(&RebindOptions {
                old_root: PathBuf::from(old_root),
                new_root: PathBuf::from(new_root),
                config_dir,
            }) {
                Ok(report) => {
                    if json {
                        let rendered = serde_json::to_string_pretty(&report)
                            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
                        let _ = writeln!(std::io::stdout().lock(), "{rendered}");
                    } else {
                        let mut out = std::io::stdout().lock();
                        let _ = writeln!(
                            out,
                            "Rebound workspace {} -> {} (workbench: {}, ledger events: {}, terminal rows: {}, devmap: {}, stack_lease: {}, trust grants: {})",
                            report.old_root,
                            report.new_root,
                            report.workbench_rows_updated,
                            report.ledger_event_rows_updated,
                            report.terminal_rows_updated,
                            report.devmap_stores_rebound,
                            report.stack_lease_rebound,
                            report.trust_repo_grants_restamped
                                + report.trust_legacy_grants_restamped
                                + report.trust_folder_grants_restamped
                        );
                    }
                    0
                }
                Err(e) => emit_error(json, &e),
            }
        }
    }
}
