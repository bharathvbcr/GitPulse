// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode workspace <pack|unpack|export|import|rebind>` CLI subcommands.

use crate::workspace::migrate::{
    export_workspace, import_workspace, rebind_workspace, ExportOptions, ImportOptions,
    RebindOptions,
};
use crate::workspace_pack::{pack_workspace, unpack_workspace, PackOptions, UnpackOptions};
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

pub const WORKSPACE_USAGE: &str = "\
waylode workspace - Offline portable workspace pack/unpack and archive export, import, and rebinding

USAGE:
    waylode workspace pack --out <archive> [--repo <path>] [--profile-dir <dir>] [--include-refs] [--json]
    waylode workspace unpack --in <archive> [--repo <path>] [--profile-dir <dir>] [--force] [--json]
    waylode workspace export --output <archive> [--repo <path>] [--config-dir <dir>] [--no-index] [--json]
    waylode workspace import --archive <archive> [--repo <path>] [--config-dir <dir>] [--no-replace] [--json]
    waylode workspace rebind --old-root <path> --new-root <path> [--old-common-git-dir <path>] [--config-dir <dir>] [--json]

SUBCOMMANDS:
    pack      Pack a portable offline workspace archive keyed by portable repository ID
    unpack    Verify and unpack a portable workspace archive into a checkout (never trusts it)
    export    Bundle workbench, ledger, terminal sessions, stack lease, and devmap (no approvals)
    import    Verify archive checksums and SQLite integrity, then stage and install offline
    rebind    Rewrite host paths, recompute fnv1a64 keys, and re-stamp stack leases

Approvals are never moved: after any of these, approve the repository again in Waylode.

OPTIONS:
    --repo <path>        Repository root (defaults to current working directory / git checkout)
    --out <archive>      Destination archive path for `pack`
    --in <archive>       Source archive path for `unpack`
    --profile-dir <dir>  Override Waylode profile directory for `pack`/`unpack`
    --include-refs       Include local Git ref OIDs metadata in `pack` (never bundles raw Git objects)
    --force              Allow overwriting an existing live workspace during `unpack`
    --output <archive>   Output archive path for `export`
    --no-index           Leave the code index out of `export`; it can be rebuilt
    --archive <archive>  Input archive path for `import`
    --no-replace         Refuse `import` when the profile has tasks or terminal history,
                         or a store it would write already exists
    --old-root <path>    Previous absolute repository root path for `rebind`
    --new-root <path>    Destination absolute repository root path for `rebind`
    --old-common-git-dir <path>
                         Previous absolute common Git directory path for `rebind`
    --config-dir <dir>   Override Waylode profile directory (defaults to host profile dir)
    --json               Emit machine-readable JSON output
    -h, --help           Print this help message
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceCommand {
    Pack {
        repo: Option<String>,
        out: String,
        profile_dir: Option<String>,
        include_refs: bool,
        json: bool,
    },
    Unpack {
        archive: String,
        repo: Option<String>,
        profile_dir: Option<String>,
        force: bool,
        json: bool,
    },
    Export {
        repo: Option<String>,
        output: String,
        config_dir: Option<String>,
        include_index: bool,
        json: bool,
    },
    Import {
        archive: String,
        repo: Option<String>,
        config_dir: Option<String>,
        no_replace: bool,
        json: bool,
    },
    Rebind {
        old_root: String,
        new_root: String,
        old_common_git_dir: Option<String>,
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
        "pack" => parse_pack(rest),
        "unpack" => parse_unpack(rest),
        "export" => parse_export(rest),
        "import" => parse_import(rest),
        "rebind" => parse_rebind(rest),
        other => Err(format!(
            "unknown subcommand `{other}` for `waylode workspace` (expected pack, unpack, export, import, or rebind)"
        )),
    }
}

fn take_value(args: &[OsString], idx: &mut usize, flag: &str) -> Result<String, String> {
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

fn strip_eq_value(arg: &str, prefix: &str) -> Result<Option<String>, String> {
    if let Some(val) = arg.strip_prefix(prefix) {
        if val.is_empty() {
            return Err(format!("`{prefix}` requires a non-empty value"));
        }
        return Ok(Some(val.to_string()));
    }
    Ok(None)
}

fn parse_pack(args: &[OsString]) -> Result<WorkspaceCommand, String> {
    let mut repo: Option<String> = None;
    let mut out: Option<String> = None;
    let mut profile_dir: Option<String> = None;
    let mut include_refs = false;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode workspace pack`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(WorkspaceCommand::Help(WORKSPACE_USAGE));
        } else if arg == "--include-refs" {
            include_refs = true;
        } else if arg == "--json" {
            json = true;
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--out" {
            out = Some(take_value(args, &mut i, "--out")?);
        } else if let Some(val) = strip_eq_value(arg, "--out=")? {
            out = Some(val);
        } else if arg == "--profile-dir" {
            profile_dir = Some(take_value(args, &mut i, "--profile-dir")?);
        } else if let Some(val) = strip_eq_value(arg, "--profile-dir=")? {
            profile_dir = Some(val);
        } else {
            return Err(format!(
                "unknown option `{arg}` for `waylode workspace pack`"
            ));
        }
        i += 1;
    }
    let out = out
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "`waylode workspace pack` requires `--out <archive>`".to_string())?;
    Ok(WorkspaceCommand::Pack {
        repo,
        out,
        profile_dir,
        include_refs,
        json,
    })
}

fn parse_unpack(args: &[OsString]) -> Result<WorkspaceCommand, String> {
    let mut archive: Option<String> = None;
    let mut repo: Option<String> = None;
    let mut profile_dir: Option<String> = None;
    let mut force = false;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode workspace unpack`".to_string())?;
        if matches!(arg, "-h" | "--help") {
            return Ok(WorkspaceCommand::Help(WORKSPACE_USAGE));
        } else if arg == "--force" {
            force = true;
        } else if arg == "--json" {
            json = true;
        } else if arg == "--in" {
            archive = Some(take_value(args, &mut i, "--in")?);
        } else if let Some(val) = strip_eq_value(arg, "--in=")? {
            archive = Some(val);
        } else if arg == "--repo" {
            repo = Some(take_value(args, &mut i, "--repo")?);
        } else if let Some(val) = strip_eq_value(arg, "--repo=")? {
            repo = Some(val);
        } else if arg == "--profile-dir" {
            profile_dir = Some(take_value(args, &mut i, "--profile-dir")?);
        } else if let Some(val) = strip_eq_value(arg, "--profile-dir=")? {
            profile_dir = Some(val);
        } else {
            return Err(format!(
                "unknown option `{arg}` for `waylode workspace unpack`"
            ));
        }
        i += 1;
    }
    let archive = archive
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "`waylode workspace unpack` requires `--in <archive>`".to_string())?;
    Ok(WorkspaceCommand::Unpack {
        archive,
        repo,
        profile_dir,
        force,
        json,
    })
}

fn parse_export(args: &[OsString]) -> Result<WorkspaceCommand, String> {
    let mut repo = None;
    let mut output = None;
    let mut config_dir = None;
    let mut include_index = true;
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
        } else if arg == "--no-index" {
            include_index = false;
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
        include_index,
        json,
    })
}

fn parse_import(args: &[OsString]) -> Result<WorkspaceCommand, String> {
    let mut archive = None;
    let mut repo = None;
    let mut config_dir = None;
    let mut no_replace = false;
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
        } else if arg == "--no-replace" {
            no_replace = true;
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
        no_replace,
        json,
    })
}

fn parse_rebind(args: &[OsString]) -> Result<WorkspaceCommand, String> {
    let mut old_root = None;
    let mut new_root = None;
    let mut old_common_git_dir = None;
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
        } else if arg == "--old-common-git-dir" {
            old_common_git_dir = Some(take_value(args, &mut i, "--old-common-git-dir")?);
        } else if let Some(val) = strip_eq_value(arg, "--old-common-git-dir=")? {
            old_common_git_dir = Some(val);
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
        old_common_git_dir,
        config_dir,
        json,
    })
}

fn resolve_pack_repo(repo: Option<&str>) -> Result<PathBuf, String> {
    match repo {
        Some(path) => Ok(PathBuf::from(path)),
        None => {
            std::env::current_dir().map_err(|e| format!("cannot determine current directory: {e}"))
        }
    }
}

/// The profile's state folder: the one that holds the task board and the
/// terminal history, which on Linux is not the settings folder.
fn resolve_profile_dir(explicit: Option<&str>) -> Result<PathBuf, String> {
    match explicit {
        Some(path) => Ok(PathBuf::from(path)),
        None => {
            // An earlier build's board that still waits for the app is an
            // error here, not an archive without a board.
            crate::workbench::intake::default_profile_path().map_err(|error| error.message)?;
            crate::path_layout::state_dir()
                .ok_or_else(|| "cannot resolve Waylode profile directory".to_owned())
        }
    }
}

fn resolve_repo_root(repo: Option<&str>) -> Result<PathBuf, String> {
    if let Some(raw) = repo {
        Ok(PathBuf::from(raw))
    } else {
        let cwd = std::env::current_dir()
            .map_err(|e| format!("failed to read current directory: {e}"))?;
        crate::engine::find_git_root(&cwd).ok_or_else(|| {
            "not inside a Git repository; pass `--repo <path>` explicitly".to_string()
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

/// Said after an unpack, an import and a rebind alike.
const APPROVE_AGAIN: &str =
    "Approvals are not moved. If this repository has not been approved at this path on this computer, approve it in Waylode.";

pub fn run(cmd: WorkspaceCommand) -> i32 {
    match cmd {
        WorkspaceCommand::Help(text) => {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
            0
        }
        WorkspaceCommand::Pack {
            repo,
            out,
            profile_dir,
            include_refs,
            json,
        } => {
            let result = (|| {
                let repo_path = resolve_pack_repo(repo.as_deref())?;
                let profile_dir = resolve_profile_dir(profile_dir.as_deref())?;
                pack_workspace(&PackOptions {
                    repo_path,
                    out_path: PathBuf::from(out),
                    profile_dir,
                    include_refs,
                })
            })();
            match result {
                Ok(report) => {
                    let mut stdout = std::io::stdout().lock();
                    if json {
                        let line = serde_json::to_string_pretty(&report)
                            .unwrap_or_else(|_| "{}".to_owned());
                        let _ = writeln!(stdout, "{line}");
                    } else {
                        let _ = writeln!(
                            stdout,
                            "Packed workspace {} ({} entries, {} bytes) -> {}",
                            report.repo_id,
                            report.entry_count,
                            report.total_bytes,
                            report.archive_path
                        );
                    }
                    0
                }
                Err(err) => {
                    let _ = writeln!(std::io::stderr().lock(), "waylode workspace pack: {err}");
                    1
                }
            }
        }
        WorkspaceCommand::Unpack {
            archive,
            repo,
            profile_dir,
            force,
            json,
        } => {
            let result = (|| {
                let dest_repo_path = resolve_pack_repo(repo.as_deref())?;
                let profile_dir = resolve_profile_dir(profile_dir.as_deref())?;
                unpack_workspace(&UnpackOptions {
                    archive_path: PathBuf::from(archive),
                    dest_repo_path,
                    profile_dir,
                    force,
                })
            })();
            match result {
                Ok(report) => {
                    let mut stdout = std::io::stdout().lock();
                    if json {
                        let line = serde_json::to_string_pretty(&report)
                            .unwrap_or_else(|_| "{}".to_owned());
                        let _ = writeln!(stdout, "{line}");
                    } else {
                        let _ = writeln!(
                            stdout,
                            "Unpacked workspace {} into {} ({} entries restored, {} terminal rows rebound)",
                            report.repo_id,
                            report.dest_repo_path,
                            report.restored_entries.len(),
                            report.rebound_terminal_rows
                        );
                        let _ = writeln!(stdout, "{APPROVE_AGAIN}");
                    }
                    0
                }
                Err(err) => {
                    let _ = writeln!(std::io::stderr().lock(), "waylode workspace unpack: {err}");
                    1
                }
            }
        }
        WorkspaceCommand::Export {
            repo,
            output,
            config_dir,
            include_index,
            json,
        } => {
            let repo_root = match resolve_repo_root(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, &e),
            };
            let config_dir = match resolve_profile_dir(config_dir.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, &e),
            };
            match export_workspace(&ExportOptions {
                repo_root,
                config_dir,
                output_archive: PathBuf::from(output),
                include_index,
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
            no_replace,
            json,
        } => {
            let repo_root = match resolve_repo_root(repo.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, &e),
            };
            let config_dir = match resolve_profile_dir(config_dir.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, &e),
            };
            match import_workspace(&ImportOptions {
                archive_path: PathBuf::from(archive),
                repo_root,
                config_dir,
                no_replace,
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
                            "Imported {} entries from {} into {}\n{APPROVE_AGAIN}",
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
            old_common_git_dir,
            config_dir,
            json,
        } => {
            let config_dir = match resolve_profile_dir(config_dir.as_deref()) {
                Ok(p) => p,
                Err(e) => return emit_error(json, &e),
            };
            let options = RebindOptions {
                old_root: PathBuf::from(old_root),
                new_root: PathBuf::from(new_root),
                config_dir,
                old_common_git_dir: old_common_git_dir.map(PathBuf::from),
            };
            match rebind_workspace(&options) {
                Ok(report) => {
                    if json {
                        let rendered = serde_json::to_string_pretty(&report)
                            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
                        let _ = writeln!(std::io::stdout().lock(), "{rendered}");
                    } else {
                        let mut out = std::io::stdout().lock();
                        let _ = writeln!(
                            out,
                            "Rebound workspace {} -> {} (workbench: {}, ledger events: {}, terminal rows: {}, devmap: {}, stack_lease: {}, campaigns: {}, restacks: {})\n{APPROVE_AGAIN}",
                            report.old_root,
                            report.new_root,
                            report.workbench_rows_updated,
                            report.ledger_event_rows_updated,
                            report.terminal_rows_updated,
                            report.devmap_stores_rebound,
                            report.stack_lease_rebound,
                            report.campaign_rows_updated + report.campaigns_rebound,
                            report.restacks_rebound,
                        );
                        if report.records_left_at_old_root > 0 {
                            let _ = writeln!(
                                out,
                                "Left {} campaign and restack files of {} in place: a repository is still there.",
                                report.records_left_at_old_root, report.old_root
                            );
                        }
                    }
                    0
                }
                Err(e) => emit_error(json, &e),
            }
        }
    }
}
