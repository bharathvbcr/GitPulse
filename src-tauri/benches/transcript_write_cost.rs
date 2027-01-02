// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Encrypted and redacted PTY transcript writer benchmark (schema v1).
//!
//! Run with:
//!   cargo bench --manifest-path src-tauri/Cargo.toml --locked --bench transcript_write_cost
//!
//! Promotes the workloads from `terminal::host::transcripts::write_cost_tests`
//! into the shared schema-v1 harness (`benches/common/mod.rs`) so Tier 1 and
//! Tier 2 CI gate `StreamRedactor` + `SealedWriter` (ChaCha20-Poly1305)
//! throughput, flood drop behavior, `push_max_us`, spread, and `noise_floor_ns`.

#[cfg(unix)]
mod common;

#[cfg(unix)]
mod imp {
    use super::common::{
        cpu_delta_ms, cpu_snapshot, interleave, measure_null_aa_noise_floor_ns, process_rss_kib,
        Case, Report, Sample,
    };
    use waylode_lib::terminal::host::transcripts::{bench_capacity, bench_flood};

    /// What one read of a macOS PTY returns at most.
    const CHUNK: usize = 1024;
    /// Deterministic fixture size for capacity and flood rows (4 MiB).
    const FIXTURE_BYTES: usize = 4 * 1024 * 1024;
    /// Smaller fixture for null A/A noise floor calibration (256 KiB).
    const NOISE_FLOOR_BYTES: usize = 256 * 1024;

    /// A build, a test run and a diff, in colour, with no secret in them.
    fn log_lines(len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len + 256);
        let mut n = 0usize;
        while out.len() < len {
            let line = match n % 8 {
                0 => format!(
                    "\x1b[1m\x1b[32m   Compiling\x1b[0m crate-{n} v0.{}.1 (/work/app/crates/crate-{n})\r\n",
                    n % 40
                ),
                1 => format!(
                    "test engine::graph::tests::a_case_numbered_{n}_holds ... \x1b[32mok\x1b[0m\r\n"
                ),
                2 => format!("\x1b[31m-    let value_{n} = read(path, {n})?;\x1b[0m\r\n"),
                3 => format!(
                    "\x1b[32m+    let value_{n} = read(path, {n}).map_err(Error::from)?;\x1b[0m\r\n"
                ),
                4 => format!(
                    "2026-12-21T17:{:02}:{:02}Z INFO server: GET /api/items/{n} 200 in {}ms\r\n",
                    n / 60 % 60,
                    n % 60,
                    n % 90
                ),
                5 => "\r\n".to_owned(),
                6 => format!(
                    "-rw-r--r--  1 dev  staff  {:>8} Dec 21 17:02 src/module_{n}.rs\r\n",
                    n * 37 % 99_999
                ),
                _ => format!(
                    "  --> src/module_{n}.rs:{}:{}: warning: unused variable: `value`\r\n",
                    n % 900,
                    n % 80
                ),
            };
            out.extend_from_slice(line.as_bytes());
            n += 1;
        }
        out.truncate(len);
        out
    }

    /// A screen drawn in colour with no newline in it, whose colours' brackets are never closed.
    fn coloured_screen(len: usize) -> Vec<u8> {
        let cell = "\x1b[38;5;120mab\x1b[0m cd \x1b[38;5;12mword";
        let mut out = cell.repeat(len / cell.len() + 1).into_bytes();
        out.truncate(len);
        out
    }

    /// Lines that name credentials and hold none, which take the longest to clear.
    fn suspicious_lines(len: usize) -> Vec<u8> {
        let line = "    let token = parse(key)?; // \x1b[32mok\x1b[0m\r\n";
        let mut out = line.repeat(len / line.len() + 1).into_bytes();
        out.truncate(len);
        out
    }

    fn capacity_sample(output: &[u8], noise_floor_ns: f64) -> Sample {
        let dir = tempfile::tempdir().expect("tempdir for transcript capacity");
        let cpu_before = cpu_snapshot();
        let m = bench_capacity(dir.path(), output, CHUNK).expect("bench_capacity");
        let cpu_after = cpu_snapshot();
        Sample::default()
            .elapsed(m.elapsed)
            .counter("bytes", m.bytes as u64)
            .counter("chunks", m.chunks as u64)
            .metric("mb_per_s", m.mb_per_s)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric_if_measured("cpu_ms", cpu_delta_ms(cpu_before, cpu_after))
            .metric_if_measured("rss_kib", process_rss_kib())
    }

    fn flood_sample(output: &[u8], mb_per_s: f64, noise_floor_ns: f64) -> Sample {
        let dir = tempfile::tempdir().expect("tempdir for transcript flood");
        let cpu_before = cpu_snapshot();
        let m = bench_flood(dir.path(), output, CHUNK, mb_per_s).expect("bench_flood");
        let cpu_after = cpu_snapshot();
        Sample::default()
            .elapsed(m.elapsed)
            .counter("bytes", m.bytes as u64)
            .counter("chunks", m.chunks as u64)
            .metric("asked_mb_per_s", mb_per_s)
            .metric("mb_per_s", m.mb_per_s)
            .metric("dropped_bytes", m.dropped_bytes as f64)
            .metric("push_max_us", m.push_max_us as f64)
            .metric("noise_floor_ns", noise_floor_ns)
            .metric_if_measured("cpu_ms", cpu_delta_ms(cpu_before, cpu_after))
            .metric_if_measured("rss_kib", process_rss_kib())
    }

    pub fn main() {
        let mut report = Report::new("transcript_write_cost");
        let rounds = report.opts.samples(5);
        let warmup = report.opts.warmup(1);

        let logs = log_lines(FIXTURE_BYTES);
        let unbroken = vec![b'x'; FIXTURE_BYTES];
        let coloured = coloured_screen(FIXTURE_BYTES);
        let suspicious = suspicious_lines(FIXTURE_BYTES);
        let calibration = log_lines(NOISE_FLOOR_BYTES);

        let noise_floor_ns = measure_null_aa_noise_floor_ns(
            || {
                let dir = tempfile::tempdir().expect("tempdir for noise floor");
                let m = bench_capacity(dir.path(), &calibration, CHUNK)
                    .expect("bench_capacity noise floor");
                std::hint::black_box(m.bytes);
            },
            rounds,
            warmup,
        );

        report.note(format!(
            "fixture={FIXTURE_BYTES} bytes, chunk={CHUNK} bytes, null A/A noise_floor_ns={noise_floor_ns:.0}"
        ));

        let cases = vec![
            Case::new("capacity: log lines", || {
                capacity_sample(&logs, noise_floor_ns)
            }),
            Case::new("capacity: no newlines", || {
                capacity_sample(&unbroken, noise_floor_ns)
            }),
            Case::new("capacity: coloured no newlines", || {
                capacity_sample(&coloured, noise_floor_ns)
            }),
            Case::new("capacity: credential names", || {
                capacity_sample(&suspicious, noise_floor_ns)
            }),
            Case::new("flood: log lines 50 MB/s", || {
                flood_sample(&logs, 50.0, noise_floor_ns)
            })
            .ungated(),
            Case::new("flood: no newlines 100 MB/s", || {
                flood_sample(&unbroken, 100.0, noise_floor_ns)
            })
            .ungated(),
            Case::new("flood: coloured no newlines 25 MB/s", || {
                flood_sample(&coloured, 25.0, noise_floor_ns)
            })
            .ungated(),
            Case::new("flood: credential names 25 MB/s", || {
                flood_sample(&suspicious, 25.0, noise_floor_ns)
            })
            .ungated(),
        ];

        report.extend(interleave(cases, rounds, warmup));
        report.finish();
    }
}

#[cfg(unix)]
fn main() {
    imp::main();
}

#[cfg(not(unix))]
fn main() {
    eprintln!("transcript_write_cost requires unix host transcripts");
}
