//! Offline `waylode audit` CLI subcommands (`export` and `verify`) for Waylode Primary.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use waylode_lib::ledger::audit_export::{
    build_audit_export, verify_audit_chain, AuditExportFormat, AuditExportRequest,
};

pub const AUDIT_USAGE: &str = "\
waylode audit — Export and verify tamper-evident local Waylode audit logs

USAGE:
    waylode audit export [--repo <path>] [--format json|csv|ndjson|ocsf|cef] [--since <iso8601>] [--limit <n>] [--output <path>]
    waylode audit verify [--repo <path>] [--json]

OPTIONS:
    -h, --help    Print this help message
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditSubcommand {
    Export {
        repo: Option<String>,
        format: AuditExportFormat,
        since: Option<String>,
        limit: Option<u32>,
        output: Option<PathBuf>,
    },
    Verify {
        repo: Option<String>,
        json: bool,
    },
    Help,
}

fn next_str<'a>(args: &'a [OsString], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    let val = args
        .get(*i + 1)
        .and_then(|v| v.to_str())
        .ok_or_else(|| format!("`{flag}` requires a value"))?;
    *i += 1;
    Ok(val)
}

pub fn parse_audit(args: &[OsString]) -> Result<AuditSubcommand, String> {
    let Some(first) = args.first().and_then(|v| v.to_str()) else {
        return Ok(AuditSubcommand::Help);
    };
    let rest = &args[1..];
    match first {
        "-h" | "--help" => Ok(AuditSubcommand::Help),
        "export" => parse_export(rest),
        "verify" => parse_verify(rest),
        other => Err(format!(
            "unknown `waylode audit` subcommand `{other}` (expected export or verify)"
        )),
    }
}

fn parse_export(args: &[OsString]) -> Result<AuditSubcommand, String> {
    let mut repo = None;
    let mut format = AuditExportFormat::Json;
    let mut since = None;
    let mut limit = None;
    let mut output = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode audit export`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(AuditSubcommand::Help),
            "--repo" => repo = Some(next_str(args, &mut i, "--repo")?.to_string()),
            _ if arg.starts_with("--repo=") => repo = Some(arg["--repo=".len()..].to_string()),
            "--format" => {
                format = AuditExportFormat::parse_str(next_str(args, &mut i, "--format")?)?
            }
            _ if arg.starts_with("--format=") => {
                format = AuditExportFormat::parse_str(&arg["--format=".len()..])?;
            }
            "--since" => since = Some(next_str(args, &mut i, "--since")?.to_string()),
            _ if arg.starts_with("--since=") => since = Some(arg["--since=".len()..].to_string()),
            "--limit" => {
                let raw = next_str(args, &mut i, "--limit")?;
                limit = Some(
                    raw.parse::<u32>()
                        .map_err(|_| format!("invalid `--limit` value `{raw}`"))?,
                );
            }
            _ if arg.starts_with("--limit=") => {
                let raw = &arg["--limit=".len()..];
                limit = Some(
                    raw.parse::<u32>()
                        .map_err(|_| format!("invalid `--limit` value `{raw}`"))?,
                );
            }
            "--output" | "-o" => output = Some(PathBuf::from(next_str(args, &mut i, arg)?)),
            _ if arg.starts_with("--output=") => {
                output = Some(PathBuf::from(&arg["--output=".len()..]));
            }
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode audit export`"
                ))
            }
        }
        i += 1;
    }
    Ok(AuditSubcommand::Export {
        repo,
        format,
        since,
        limit,
        output,
    })
}

fn parse_verify(args: &[OsString]) -> Result<AuditSubcommand, String> {
    let mut repo = None;
    let mut json = false;
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i]
            .to_str()
            .ok_or_else(|| "non-UTF-8 argument to `waylode audit verify`".to_string())?;
        match arg {
            "-h" | "--help" => return Ok(AuditSubcommand::Help),
            "--json" => json = true,
            "--repo" => repo = Some(next_str(args, &mut i, "--repo")?.to_string()),
            _ if arg.starts_with("--repo=") => repo = Some(arg["--repo=".len()..].to_string()),
            other => {
                return Err(format!(
                    "unknown option `{other}` for `waylode audit verify`"
                ))
            }
        }
        i += 1;
    }
    Ok(AuditSubcommand::Verify { repo, json })
}

fn resolve_repo_arg(repo: Option<&str>) -> Result<String, String> {
    match repo {
        Some(r) => Ok(r.to_string()),
        None => std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .map_err(|e| format!("could not resolve current directory: {e}")),
    }
}

fn write_result(output: Option<&PathBuf>, content: &str) -> Result<(), String> {
    match output {
        Some(path) => std::fs::write(path, content)
            .map_err(|e| format!("could not write {}: {e}", path.display())),
        None => {
            let mut out = std::io::stdout().lock();
            out.write_all(content.as_bytes())
                .and_then(|()| out.flush())
                .map_err(|e| format!("could not write stdout: {e}"))
        }
    }
}

pub fn run(cmd: AuditSubcommand) -> i32 {
    match run_inner(cmd) {
        Ok(code) => code,
        Err(msg) => {
            let _ = writeln!(std::io::stderr(), "error: {msg}");
            1
        }
    }
}

fn run_inner(cmd: AuditSubcommand) -> Result<i32, String> {
    match cmd {
        AuditSubcommand::Help => {
            write_result(None, AUDIT_USAGE)?;
            Ok(0)
        }
        AuditSubcommand::Export {
            repo,
            format,
            since,
            limit,
            output,
        } => {
            let repo_path = resolve_repo_arg(repo.as_deref())?;
            let report = build_audit_export(&AuditExportRequest {
                repo_path,
                since_ts: since,
                limit,
                format,
            })
            .map_err(|e| e.into_message())?;
            write_result(output.as_ref(), &report.content)?;
            Ok(0)
        }
        AuditSubcommand::Verify { repo, json } => {
            let repo_path = resolve_repo_arg(repo.as_deref())?;
            let result = verify_audit_chain(&repo_path).map_err(|e| e.into_message())?;
            if json {
                let text = serde_json::to_string_pretty(&result)
                    .map_err(|e| format!("failed encoding verification JSON: {e}"))?;
                write_result(None, &format!("{text}\n"))?;
            } else if result.valid {
                let head_desc = match (&result.head_seq, &result.head_sha256) {
                    (Some(seq), Some(sha)) => format!("head #{seq} ({sha})"),
                    _ => "no chained events yet".to_string(),
                };
                write_result(
                    None,
                    &format!(
                        "OK: verified {} chained events ({} legacy unchained before genesis); {head_desc}\n",
                        result.verified_count, result.legacy_unchained_count
                    ),
                )?;
            } else {
                let reason = result
                    .mismatch_reason
                    .as_deref()
                    .unwrap_or("hash chain mismatch");
                let _ = writeln!(std::io::stderr(), "FAILED: {reason}");
            }
            Ok(if result.valid { 0 } else { 1 })
        }
    }
}
