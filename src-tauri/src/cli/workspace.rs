//! `waylode workspace pack` and `waylode workspace unpack` CLI handlers.

use std::io::Write;
use std::path::PathBuf;
use waylode_lib::workspace_pack::{pack_workspace, unpack_workspace, PackOptions, UnpackOptions};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceAction {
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
}

fn resolve_repo(repo: Option<&str>) -> Result<PathBuf, String> {
    match repo {
        Some(path) => Ok(PathBuf::from(path)),
        None => {
            std::env::current_dir().map_err(|e| format!("cannot determine current directory: {e}"))
        }
    }
}

fn resolve_profile_dir(explicit: Option<&str>) -> Result<PathBuf, String> {
    match explicit {
        Some(path) => Ok(PathBuf::from(path)),
        None => waylode_lib::tool_config::default_config_dir()
            .ok_or_else(|| "cannot resolve Waylode profile directory".to_owned()),
    }
}

pub fn run(action: WorkspaceAction) -> i32 {
    match action {
        WorkspaceAction::Pack {
            repo,
            out,
            profile_dir,
            include_refs,
            json,
        } => {
            let result = (|| {
                let repo_path = resolve_repo(repo.as_deref())?;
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
        WorkspaceAction::Unpack {
            archive,
            repo,
            profile_dir,
            force,
            json,
        } => {
            let result = (|| {
                let dest_repo_path = resolve_repo(repo.as_deref())?;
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
                    }
                    0
                }
                Err(err) => {
                    let _ = writeln!(std::io::stderr().lock(), "waylode workspace unpack: {err}");
                    1
                }
            }
        }
    }
}
