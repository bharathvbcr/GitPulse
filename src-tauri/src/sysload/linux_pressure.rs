#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

//! Cross-platform parsers and pressure scoring for Linux PSI (`/proc/pressure/*`)
//! and cgroup v2 memory limits (`/sys/fs/cgroup/.../memory.{current,high,max}`).
//!
//! Kept outside `#[cfg(target_os = "linux")]` so macOS and Windows test runs
//! exercise every parser edge case and pressure-scoring rule directly.

use super::super::sensor::{Level, Reading, Why};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Parsed metrics from one line (`some` or `full`) of `/proc/pressure/*`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PsiMetric {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    pub total_us: Option<u64>,
}

/// Parsed `some` and optional `full` lines of a single `/proc/pressure/<res>` file.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct PsiResource {
    pub some: Option<PsiMetric>,
    pub full: Option<PsiMetric>,
}

/// Combined PSI readings across memory, CPU, and I/O.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct PsiSnapshot {
    pub memory: Option<PsiResource>,
    pub cpu: Option<PsiResource>,
    pub io: Option<PsiResource>,
}

/// Parsed cgroup v2 memory usage and limits (`memory.current`, `memory.high`, `memory.max`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CgroupV2Memory {
    pub current_bytes: u64,
    pub high_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
}

/// Parses one PSI line (`some avg10=... avg60=... avg300=... total=...`).
pub(crate) fn parse_psi_line(line: &str) -> Option<(&str, PsiMetric)> {
    let mut parts = line.split_whitespace();
    let kind = parts.next()?;
    if kind != "some" && kind != "full" {
        return None;
    }
    let mut avg10 = None;
    let mut avg60 = None;
    let mut avg300 = None;
    let mut total_us = None;

    for token in parts {
        let (key, raw) = token.split_once('=')?;
        match key {
            "avg10" => avg10 = parse_psi_pct(raw),
            "avg60" => avg60 = parse_psi_pct(raw),
            "avg300" => avg300 = parse_psi_pct(raw),
            "total" => total_us = raw.parse::<u64>().ok(),
            _ => {}
        }
    }

    Some((
        kind,
        PsiMetric {
            avg10: avg10?,
            avg60: avg60?,
            avg300: avg300?,
            total_us,
        },
    ))
}

fn parse_psi_pct(raw: &str) -> Option<f64> {
    let val: f64 = raw.parse().ok()?;
    if val.is_finite() && (0.0..=100.0).contains(&val) {
        Some(val)
    } else {
        None
    }
}

/// Parses a complete `/proc/pressure/{memory,cpu,io}` file into a [`PsiResource`].
pub(crate) fn parse_psi_resource(text: &str) -> Option<PsiResource> {
    let mut out = PsiResource::default();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((kind, metric)) = parse_psi_line(trimmed) {
            match kind {
                "some" => out.some = Some(metric),
                "full" => out.full = Some(metric),
                _ => {}
            }
        }
    }
    if out.some.is_none() && out.full.is_none() {
        None
    } else {
        Some(out)
    }
}

/// Resolves the unified cgroup v2 relative path (without leading `/`) from
/// `/proc/self/cgroup` content (looking for the `0::<path>` entry).
pub(crate) fn parse_cgroup_v2_relpath(proc_self_cgroup: &str) -> Option<String> {
    for line in proc_self_cgroup.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("0::") {
            if rest.contains('\0') {
                return None;
            }
            let rel = rest.trim_start_matches('/');
            if rel.split('/').any(|seg| seg == "..") {
                return None;
            }
            return Some(rel.to_string());
        }
    }
    None
}

/// Parses a cgroup v2 `memory.high` or `memory.max` value (`"max"` -> `Some(None)`).
pub(crate) fn parse_cgroup_limit_bytes(text: &str) -> Option<Option<u64>> {
    let trimmed = text.trim();
    if trimmed == "max" {
        Some(None)
    } else if trimmed.is_empty() {
        None
    } else {
        trimmed.parse::<u64>().ok().map(Some)
    }
}

/// Parses cgroup v2 `memory.current`, `memory.high`, and `memory.max` contents.
pub(crate) fn parse_cgroup_memory_files(
    current_text: &str,
    high_text: Option<&str>,
    max_text: Option<&str>,
) -> Option<CgroupV2Memory> {
    let current_bytes: u64 = current_text.trim().parse().ok()?;
    let high_bytes = match high_text {
        Some(raw) => parse_cgroup_limit_bytes(raw)?,
        None => None,
    };
    let max_bytes = match max_text {
        Some(raw) => parse_cgroup_limit_bytes(raw)?,
        None => None,
    };
    Some(CgroupV2Memory {
        current_bytes,
        high_bytes,
        max_bytes,
    })
}

/// Scores memory PSI (`some` + `full` across avg10/avg60/avg300).
pub(crate) fn score_memory_psi(res: &PsiResource) -> Level {
    let some10 = res.some.map_or(0.0, |m| m.avg10);
    let some60 = res.some.map_or(0.0, |m| m.avg60);
    let full10 = res.full.map_or(0.0, |m| m.avg10);
    let full60 = res.full.map_or(0.0, |m| m.avg60);

    if full10 >= 10.0 || full60 >= 5.0 || some10 >= 50.0 {
        Level::Critical
    } else if some10 >= 10.0 || some60 >= 5.0 || full10 >= 2.0 {
        Level::Warn
    } else {
        Level::Normal
    }
}

/// Scores I/O PSI (`some` + `full` across avg10/avg60).
pub(crate) fn score_io_psi(res: &PsiResource) -> Level {
    let some10 = res.some.map_or(0.0, |m| m.avg10);
    let some60 = res.some.map_or(0.0, |m| m.avg60);
    let full10 = res.full.map_or(0.0, |m| m.avg10);
    let full60 = res.full.map_or(0.0, |m| m.avg60);

    if full10 >= 25.0 || full60 >= 15.0 {
        Level::Critical
    } else if some10 >= 20.0 || some60 >= 10.0 || full10 >= 5.0 {
        Level::Warn
    } else {
        Level::Normal
    }
}

/// Scores CPU PSI (`some` + optional `full` across avg10/avg60).
pub(crate) fn score_cpu_psi(res: &PsiResource) -> Level {
    let some10 = res.some.map_or(0.0, |m| m.avg10);
    let some60 = res.some.map_or(0.0, |m| m.avg60);
    let full10 = res.full.map_or(0.0, |m| m.avg10);

    if full10 >= 25.0 || (some10 >= 60.0 && some60 >= 40.0) {
        Level::Critical
    } else if some10 >= 25.0 || some60 >= 15.0 {
        Level::Warn
    } else {
        Level::Normal
    }
}

/// Scores cgroup v2 memory pressure relative to `memory.high` and `memory.max`.
pub(crate) fn score_cgroup_memory(cg: &CgroupV2Memory) -> Level {
    let mut level = Level::Normal;
    if let Some(max) = cg.max_bytes.filter(|&m| m > 0) {
        let ratio = cg.current_bytes as f64 / max as f64;
        if ratio >= 0.95 {
            return Level::Critical;
        }
        if ratio >= 0.85 {
            level = Level::Warn;
        }
    }
    if let Some(high) = cg.high_bytes.filter(|&h| h > 0) {
        if cg.current_bytes >= high {
            level = level.max(Level::Warn);
        }
    }
    level
}

/// Combines all available Linux PSI resources and cgroup v2 memory pressure into
/// a single [`Level`], taking the highest severity across present signals.
pub(crate) fn score_linux_pressure(
    psi: &PsiSnapshot,
    cgroup: Option<&CgroupV2Memory>,
) -> Option<Level> {
    let mut best: Option<Level> = None;
    let mut push = |level: Level| {
        best = Some(best.map_or(level, |prev| prev.max(level)));
    };
    if let Some(mem) = psi.memory.as_ref() {
        push(score_memory_psi(mem));
    }
    if let Some(io) = psi.io.as_ref() {
        push(score_io_psi(io));
    }
    if let Some(cpu) = psi.cpu.as_ref() {
        push(score_cpu_psi(cpu));
    }
    if let Some(cg) = cgroup {
        // Only count cgroup v2 when an actual memory.high or memory.max limit exists;
        // an unlimited root cgroup ("max") shouldn't mask missing PSI on older kernels.
        if cg.high_bytes.is_some() || cg.max_bytes.is_some() {
            push(score_cgroup_memory(cg));
        }
    }
    best
}

fn read_small_file(path: &Path) -> Result<String, Why> {
    let mut text = String::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(64 * 1024).read_to_string(&mut text))
        .map_err(|e| Why::of_errno(e.raw_os_error()))?;
    Ok(text)
}

fn resolve_cgroup_dir(proc_root: &Path, cgroup_root: &Path) -> Option<PathBuf> {
    let text = read_small_file(&proc_root.join("self/cgroup")).ok()?;
    let rel = parse_cgroup_v2_relpath(&text)?;
    if rel.is_empty() {
        Some(cgroup_root.to_path_buf())
    } else {
        Some(cgroup_root.join(rel))
    }
}

/// Reads `/proc/pressure/{memory,cpu,io}` under `proc_root` and cgroup v2 memory
/// limits under `cgroup_root`, scoring the combined pressure level.
pub(crate) fn read_linux_pressure_in(proc_root: &Path, cgroup_root: &Path) -> Reading<Level> {
    let mut saw_unreadable = false;
    let mut saw_failed = false;

    let mut read_psi = |name: &str| -> Option<PsiResource> {
        let path = proc_root.join("pressure").join(name);
        match read_small_file(&path) {
            Ok(text) => match parse_psi_resource(&text) {
                Some(res) => Some(res),
                None => {
                    saw_failed = true;
                    None
                }
            },
            Err(Why::Unreadable) => {
                saw_unreadable = true;
                None
            }
            Err(Why::Unsupported) => None,
            Err(_) => {
                saw_failed = true;
                None
            }
        }
    };

    let psi = PsiSnapshot {
        memory: read_psi("memory"),
        cpu: read_psi("cpu"),
        io: read_psi("io"),
    };

    let cgroup = resolve_cgroup_dir(proc_root, cgroup_root).and_then(|cg_dir| {
        let current = read_small_file(&cg_dir.join("memory.current")).ok()?;
        let high = read_small_file(&cg_dir.join("memory.high")).ok();
        let max = read_small_file(&cg_dir.join("memory.max")).ok();
        parse_cgroup_memory_files(&current, high.as_deref(), max.as_deref())
    });

    match score_linux_pressure(&psi, cgroup.as_ref()) {
        Some(level) => Reading::Value(level),
        None if saw_unreadable => Reading::Unavailable(Why::Unreadable),
        None if saw_failed => Reading::Unavailable(Why::Failed),
        None => Reading::Unavailable(Why::Unsupported),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_psi_memory_cpu_and_io_with_all_windows() {
        let mem_text = "\
some avg10=1.25 avg60=3.50 avg300=2.10 total=456789\n\
full avg10=0.05 avg60=0.01 avg300=0.00 total=123\n";
        let mem = parse_psi_resource(mem_text).expect("memory PSI parses");
        assert_eq!(
            mem.some,
            Some(PsiMetric {
                avg10: 1.25,
                avg60: 3.50,
                avg300: 2.10,
                total_us: Some(456789),
            })
        );
        assert_eq!(
            mem.full,
            Some(PsiMetric {
                avg10: 0.05,
                avg60: 0.01,
                avg300: 0.00,
                total_us: Some(123),
            })
        );

        let cpu_text = "some avg10=28.40 avg60=12.00 avg300=5.50 total=99999\n";
        let cpu = parse_psi_resource(cpu_text).expect("cpu PSI parses without full");
        assert!(cpu.some.is_some());
        assert!(cpu.full.is_none());

        assert_eq!(parse_psi_resource("garbage"), None);
        assert_eq!(
            parse_psi_resource("some avg10=-1.0 avg60=0.0 avg300=0.0"),
            None
        );
        assert_eq!(
            parse_psi_resource("some avg10=NaN avg60=0.0 avg300=0.0"),
            None
        );
        assert_eq!(parse_psi_resource("some avg10=1.0 avg60=2.0"), None);
    }

    #[test]
    fn parses_cgroup_v2_paths_and_memory_limits() {
        let cg = "12:cpuset:/\n0::/user.slice/user-1000.slice/session-1.scope\n";
        assert_eq!(
            parse_cgroup_v2_relpath(cg).as_deref(),
            Some("user.slice/user-1000.slice/session-1.scope")
        );
        assert_eq!(parse_cgroup_v2_relpath("0::/\n").as_deref(), Some(""));
        assert_eq!(parse_cgroup_v2_relpath("0::/../../etc\n"), None);
        assert_eq!(parse_cgroup_v2_relpath("1:name=systemd:/\n"), None);

        let limited =
            parse_cgroup_memory_files("900000000\n", Some("850000000\n"), Some("1000000000\n"))
                .expect("cgroup v2 files");
        assert_eq!(
            limited,
            CgroupV2Memory {
                current_bytes: 900_000_000,
                high_bytes: Some(850_000_000),
                max_bytes: Some(1_000_000_000),
            }
        );

        let unlimited = parse_cgroup_memory_files("12345\n", Some("max\n"), Some("max\n"))
            .expect("max literal parses");
        assert_eq!(unlimited.high_bytes, None);
        assert_eq!(unlimited.max_bytes, None);
        assert_eq!(parse_cgroup_memory_files("not-an-int", None, None), None);
    }

    #[test]
    fn scores_combined_psi_and_cgroup_v2_pressure_tiers() {
        let calm_mem = parse_psi_resource(
            "some avg10=0.50 avg60=0.10 avg300=0.00 total=1\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        );
        let warn_cpu = parse_psi_resource("some avg10=26.00 avg60=10.00 avg300=2.00 total=10\n");
        let hot_io = parse_psi_resource(
            "some avg10=35.00 avg60=25.00 avg300=10.00 total=50\nfull avg10=30.00 avg60=18.00 avg300=5.00 total=20\n",
        );

        assert_eq!(
            score_linux_pressure(
                &PsiSnapshot {
                    memory: calm_mem,
                    cpu: None,
                    io: None,
                },
                None
            ),
            Some(Level::Normal)
        );
        assert_eq!(
            score_linux_pressure(
                &PsiSnapshot {
                    memory: calm_mem,
                    cpu: warn_cpu,
                    io: None,
                },
                None
            ),
            Some(Level::Warn)
        );
        assert_eq!(
            score_linux_pressure(
                &PsiSnapshot {
                    memory: calm_mem,
                    cpu: warn_cpu,
                    io: hot_io,
                },
                None
            ),
            Some(Level::Critical)
        );

        // Cgroup v2 alone escalates calm PSI when near memory.max or over memory.high.
        let cg_warn = CgroupV2Memory {
            current_bytes: 860,
            high_bytes: Some(850),
            max_bytes: Some(1000),
        };
        assert_eq!(
            score_linux_pressure(
                &PsiSnapshot {
                    memory: calm_mem,
                    ..Default::default()
                },
                Some(&cg_warn)
            ),
            Some(Level::Warn)
        );

        let cg_crit = CgroupV2Memory {
            current_bytes: 960,
            high_bytes: Some(850),
            max_bytes: Some(1000),
        };
        assert_eq!(
            score_linux_pressure(
                &PsiSnapshot {
                    memory: calm_mem,
                    ..Default::default()
                },
                Some(&cg_crit)
            ),
            Some(Level::Critical)
        );

        // Unlimited root cgroup with no PSI yields None (no fabricated Normal).
        let cg_unbounded = CgroupV2Memory {
            current_bytes: 512_000_000,
            high_bytes: None,
            max_bytes: None,
        };
        assert_eq!(
            score_linux_pressure(&PsiSnapshot::default(), Some(&cg_unbounded)),
            None
        );
    }

    #[test]
    fn reads_simulated_proc_and_cgroup_v2_tree_on_any_platform() {
        let dir = tempfile::tempdir().unwrap();
        let proc_root = dir.path().join("proc");
        let cg_root = dir.path().join("cgroup");
        std::fs::create_dir_all(proc_root.join("pressure")).unwrap();
        std::fs::create_dir_all(proc_root.join("self")).unwrap();
        std::fs::create_dir_all(cg_root.join("app.slice")).unwrap();

        std::fs::write(
            proc_root.join("pressure/memory"),
            "some avg10=1.00 avg60=0.50 avg300=0.10 total=10\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .unwrap();
        std::fs::write(
            proc_root.join("pressure/cpu"),
            "some avg10=4.00 avg60=2.00 avg300=1.00 total=20\n",
        )
        .unwrap();
        std::fs::write(
            proc_root.join("pressure/io"),
            "some avg10=0.50 avg60=0.10 avg300=0.00 total=1\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .unwrap();
        std::fs::write(proc_root.join("self/cgroup"), "0::/app.slice\n").unwrap();
        std::fs::write(cg_root.join("app.slice/memory.current"), "970000\n").unwrap();
        std::fs::write(cg_root.join("app.slice/memory.high"), "800000\n").unwrap();
        std::fs::write(cg_root.join("app.slice/memory.max"), "1000000\n").unwrap();

        assert_eq!(
            read_linux_pressure_in(&proc_root, &cg_root),
            Reading::Value(Level::Critical)
        );

        let missing = dir.path().join("missing");
        assert_eq!(
            read_linux_pressure_in(&missing, &missing),
            Reading::Unavailable(Why::Unsupported)
        );
    }

    #[test]
    fn calibrates_linux_memory_io_cpu_contention_traces_and_fails_open_without_psi() {
        // Calm multi-resource trace stays Normal.
        let calm = PsiSnapshot {
            memory: parse_psi_resource(
                "some avg10=1.20 avg60=0.80 avg300=0.40 total=100\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
            ),
            cpu: parse_psi_resource("some avg10=8.50 avg60=5.20 avg300=3.10 total=200\n"),
            io: parse_psi_resource(
                "some avg10=4.00 avg60=2.50 avg300=1.00 total=50\nfull avg10=0.50 avg60=0.10 avg300=0.00 total=5\n",
            ),
        };
        assert_eq!(score_linux_pressure(&calm, None), Some(Level::Normal));

        // Memory contention escalation: Warn then Critical.
        let mem_warn = PsiSnapshot {
            memory: parse_psi_resource(
                "some avg10=14.00 avg60=6.00 avg300=2.00 total=1000\nfull avg10=2.50 avg60=1.00 avg300=0.50 total=100\n",
            ),
            ..calm
        };
        assert_eq!(score_linux_pressure(&mem_warn, None), Some(Level::Warn));

        let mem_crit = PsiSnapshot {
            memory: parse_psi_resource(
                "some avg10=55.00 avg60=28.00 avg300=12.00 total=9000\nfull avg10=12.00 avg60=6.50 avg300=2.00 total=3000\n",
            ),
            ..calm
        };
        assert_eq!(score_linux_pressure(&mem_crit, None), Some(Level::Critical));

        // Sustained CPU contention escalates to Critical only when both avg10 and avg60 are hot.
        let cpu_spike_only = PsiSnapshot {
            cpu: parse_psi_resource("some avg10=65.00 avg60=20.00 avg300=5.00 total=400\n"),
            ..calm
        };
        assert_eq!(
            score_linux_pressure(&cpu_spike_only, None),
            Some(Level::Warn)
        );
        let cpu_sustained = PsiSnapshot {
            cpu: parse_psi_resource("some avg10=65.00 avg60=45.00 avg300=20.00 total=800\n"),
            ..calm
        };
        assert_eq!(
            score_linux_pressure(&cpu_sustained, None),
            Some(Level::Critical)
        );

        // I/O contention escalation: Warn then Critical.
        let io_warn = PsiSnapshot {
            io: parse_psi_resource(
                "some avg10=22.00 avg60=11.00 avg300=4.00 total=500\nfull avg10=6.00 avg60=3.00 avg300=1.00 total=100\n",
            ),
            ..calm
        };
        assert_eq!(score_linux_pressure(&io_warn, None), Some(Level::Warn));
        let io_crit = PsiSnapshot {
            io: parse_psi_resource(
                "some avg10=45.00 avg60=30.00 avg300=15.00 total=2000\nfull avg10=28.00 avg60=18.00 avg300=8.00 total=900\n",
            ),
            ..calm
        };
        assert_eq!(score_linux_pressure(&io_crit, None), Some(Level::Critical));

        // Kernel with /proc/pressure disabled and unbounded cgroup v2 fails open (None).
        let dir = tempfile::tempdir().unwrap();
        let proc_root = dir.path().join("proc");
        let cg_root = dir.path().join("cgroup");
        std::fs::create_dir_all(proc_root.join("self")).unwrap();
        std::fs::create_dir_all(&cg_root).unwrap();
        std::fs::write(proc_root.join("self/cgroup"), "0::/\n").unwrap();
        std::fs::write(cg_root.join("memory.current"), "4096000\n").unwrap();
        std::fs::write(cg_root.join("memory.max"), "max\n").unwrap();
        assert_eq!(
            read_linux_pressure_in(&proc_root, &cg_root),
            Reading::Unavailable(Why::Unsupported)
        );
    }
}
