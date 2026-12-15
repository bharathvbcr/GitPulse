//! `waylode doctor [--fix] [--json]` CLI presenter backed by `waylode_lib::doctor`.

use std::io::Write;
pub use waylode_lib::doctor::build_doctor_report;

pub fn run(fix: bool, json: bool) -> i32 {
    let report = build_doctor_report(fix);
    if json {
        let rendered = serde_json::to_string_pretty(&report)
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{e:?}}}"));
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{rendered}");
    } else {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(
            out,
            "Waylode Doctor ({})",
            if report.ok { "healthy" } else { "issues found" }
        );
        let _ = writeln!(out, "\nCore Tools:");
        for t in &report.core_tools {
            let status = if t.installed { "OK" } else { "MISSING" };
            let detail = t
                .path
                .as_deref()
                .or(t.reason.as_deref())
                .unwrap_or("unavailable");
            let ver = t
                .version
                .as_deref()
                .map(|v| format!(" [{v}]"))
                .unwrap_or_default();
            let _ = writeln!(out, "  [{status:<7}] {:<17} {detail}{ver}", t.id);
        }
        if !report.credentials.is_empty() {
            let _ = writeln!(out, "\nCredentials:");
            for c in &report.credentials {
                let status = c.status.to_ascii_uppercase();
                let fix_hint = c
                    .fix_command
                    .as_deref()
                    .map(|cmd| format!(" (run `{cmd}`)"))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "  [{status:<7}] {:<22} {}{fix_hint}",
                    c.label, c.detail
                );
            }
        }
        let _ = writeln!(out, "\nBinaries:");
        for b in &report.binaries {
            let status = if b.installed { "OK" } else { "MISSING" };
            let detail = b
                .path
                .as_deref()
                .or(b.reason.as_deref())
                .unwrap_or("unavailable");
            let ver = b
                .version
                .as_deref()
                .map(|v| format!(" [{v}]"))
                .unwrap_or_default();
            let _ = writeln!(out, "  [{status:<7}] {:<17} {detail}{ver}", b.id);
        }
        if !report.agent_clis.is_empty() {
            let _ = writeln!(out, "\nAgent CLIs:");
            for a in &report.agent_clis {
                let status = a.status.to_ascii_uppercase();
                let detail = a.path.as_deref().unwrap_or(&a.detail);
                let _ = writeln!(out, "  [{status:<7}] {:<17} {detail}", a.program);
            }
        }
        let _ = writeln!(
            out,
            "\nOS Sandbox: {} ({})",
            if report.sandbox.available {
                "OK"
            } else {
                "UNAVAILABLE"
            },
            report.sandbox.detail
        );
        let _ = writeln!(
            out,
            "\nStale MCP Processes: {}",
            report.stale_processes.len()
        );
        for s in &report.stale_processes {
            let _ = writeln!(
                out,
                "  PID {} ({}) — {}",
                s.pid,
                s.binary_id,
                if s.killed {
                    s.fix_detail.as_deref().unwrap_or("killed")
                } else {
                    "stale (run `waylode doctor --fix` to SIGTERM)"
                }
            );
        }
        if !report.mcp_duplicates.is_empty() {
            let _ = writeln!(out, "\nMCP Registration Checks:");
            for d in &report.mcp_duplicates {
                let _ = writeln!(
                    out,
                    "  [{}] {} ({}): {}",
                    d.status, d.host, d.config_path, d.detail
                );
            }
        }
        if !report.fixes_applied.is_empty() {
            let _ = writeln!(out, "\nFixes Applied:");
            for f in &report.fixes_applied {
                let _ = writeln!(out, "  - {f}");
            }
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
    use waylode_lib::doctor::{CORE_TOOL_BINARIES, REQUIRED_BINARIES};

    #[test]
    fn cli_doctor_uses_shared_report_schema() {
        let report = build_doctor_report(false);
        let ids: Vec<&str> = report.binaries.iter().map(|b| b.id.as_str()).collect();
        for required in REQUIRED_BINARIES {
            assert!(ids.contains(&required), "missing {required} in {ids:?}");
        }
        let core_ids: Vec<&str> = report.core_tools.iter().map(|t| t.id.as_str()).collect();
        for core in CORE_TOOL_BINARIES {
            assert!(core_ids.contains(&core), "missing {core} in {core_ids:?}");
        }
    }
}
