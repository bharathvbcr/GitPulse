// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The frontend's route into the durable log.
//!
//! A webview's `console` and uncaught errors end with the window; a line sent
//! here is written through the same [`RingLogger`] as the backend's own, so it
//! is redacted, bounded, kept in the ring and appended to the file. The
//! frontend is untrusted input to that logger: a loop in a page must not be able
//! to fill the disk or crowd out the backend's lines, so a call is capped and
//! the whole process shares one rate limit.

use super::{bound_utf8, format_utc, RingLogger, MAX_LOG_ENTRY_BYTES};
use log::Level;
use serde::{Deserialize, Serialize};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Entries one call may carry; the rest are counted as dropped.
const MAX_BATCH: usize = 50;
/// Lines the whole process accepts per window, across every call.
const LINES_PER_WINDOW: usize = 120;
const WINDOW: Duration = Duration::from_secs(60);
const MAX_SOURCE_CHARS: usize = 32;

/// One frontend diagnostic.
#[derive(Debug, Clone, Deserialize)]
pub struct FrontendLogEntry {
    /// `error`, `warn` or `info`; anything else is recorded as `info`.
    pub level: String,
    /// Short origin, written as the target `frontend:<source>`.
    pub source: String,
    pub message: String,
    /// When it happened in the frontend, epoch milliseconds. A float because
    /// that is what a JavaScript number is; a value that is not a plausible
    /// time is written as unknown rather than refused.
    pub at_ms: f64,
}

/// What was done with a batch.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct ForwardOutcome {
    pub accepted: u64,
    /// Not written: over the per-call cap, over the rate limit, or below the
    /// level this process records.
    pub dropped: u64,
}

/// A fixed-window counter. Simple enough to reason about under hostile input:
/// at most [`LINES_PER_WINDOW`] lines per window, and one notice per window
/// that a limit was hit.
#[derive(Debug)]
pub(super) struct RateLimit {
    window_start: Option<Instant>,
    admitted: usize,
    announced: bool,
}

/// How many of a batch were let through, and whether this call is the first to
/// hit the limit in its window (and so should write the one notice).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Admission {
    pub allowed: usize,
    pub first_limit_hit: bool,
}

impl RateLimit {
    pub(super) const fn new() -> Self {
        Self {
            window_start: None,
            admitted: 0,
            announced: false,
        }
    }

    pub(super) fn admit(&mut self, now: Instant, wanted: usize) -> Admission {
        let expired = self
            .window_start
            .is_none_or(|start| now.saturating_duration_since(start) >= WINDOW);
        if expired {
            self.window_start = Some(now);
            self.admitted = 0;
            self.announced = false;
        }
        let room = LINES_PER_WINDOW.saturating_sub(self.admitted);
        let allowed = wanted.min(room);
        self.admitted += allowed;
        let limited = allowed < wanted;
        let first_limit_hit = limited && !self.announced;
        if limited {
            self.announced = true;
        }
        Admission {
            allowed,
            first_limit_hit,
        }
    }
}

static LIMIT: Mutex<RateLimit> = Mutex::new(RateLimit::new());

fn level_of(value: &str) -> Level {
    match value.trim().to_ascii_lowercase().as_str() {
        "error" => Level::Error,
        "warn" | "warning" => Level::Warn,
        _ => Level::Info,
    }
}

/// `[a-z0-9_-]`, at most [`MAX_SOURCE_CHARS`], never empty. Anything else
/// becomes `_`, so a source cannot carry brackets, spaces or newlines into the
/// target field of a log line.
fn sanitize_source(source: &str) -> String {
    let cleaned: String = source
        .chars()
        .take(MAX_SOURCE_CHARS)
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

fn frontend_time(at_ms: f64) -> String {
    // 0 .. year 9999, in whole seconds.
    if at_ms.is_finite() && (0.0..253_402_300_799_000.0).contains(&at_ms) {
        format_utc((at_ms / 1000.0) as u64)
    } else {
        "unknown time".to_string()
    }
}

/// Writes a batch through `logger`, honouring the cap, `limit` and the
/// logger's level. `now` is a parameter so the window can be tested.
pub(super) fn forward_into(
    logger: &RingLogger,
    limit: &mut RateLimit,
    now: Instant,
    entries: Vec<FrontendLogEntry>,
) -> ForwardOutcome {
    let offered = entries.len();
    let capped = offered.min(MAX_BATCH);
    let admission = limit.admit(now, capped);
    if admission.first_limit_hit {
        logger.write_entry(
            Level::Warn,
            "frontend:limit",
            &format!(
                "frontend log forwarding is limited to {LINES_PER_WINDOW} lines per {} s; further lines are dropped until the window resets",
                WINDOW.as_secs()
            ),
        );
    }
    let mut accepted = 0u64;
    for entry in entries.into_iter().take(admission.allowed) {
        let level = level_of(&entry.level);
        if level.to_level_filter() > logger.max_level() {
            continue;
        }
        // Redact before bounding: bounding keeps only a head and a tail, so a
        // token that straddles the cut would be split into two halves that no
        // detector matches, and both halves would then be written verbatim.
        let message = bound_utf8(
            &crate::ledger::redact::text(&entry.message),
            MAX_LOG_ENTRY_BYTES,
        );
        logger.write_entry(
            level,
            &format!("frontend:{}", sanitize_source(&entry.source)),
            &format!("(ui {}) {message}", frontend_time(entry.at_ms)),
        );
        accepted += 1;
    }
    ForwardOutcome {
        accepted,
        dropped: (offered as u64).saturating_sub(accepted),
    }
}

/// [`forward_into`] on the process-wide logger and limit.
pub(super) fn forward(entries: Vec<FrontendLogEntry>) -> ForwardOutcome {
    let logger = super::LOGGER.get_or_init(super::build_logger);
    let mut limit = LIMIT.lock().unwrap_or_else(PoisonError::into_inner);
    forward_into(logger, &mut limit, Instant::now(), entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::FileSink;
    use log::LevelFilter;
    use std::sync::Arc;

    fn entry(level: &str, source: &str, message: &str) -> FrontendLogEntry {
        FrontendLogEntry {
            level: level.into(),
            source: source.into(),
            message: message.into(),
            at_ms: 1_795_000_000_000.0,
        }
    }

    fn many(n: usize) -> Vec<FrontendLogEntry> {
        (0..n)
            .map(|i| entry("info", "ui", &format!("line {i}")))
            .collect()
    }

    #[test]
    fn a_call_is_capped_and_the_excess_is_counted_as_dropped() {
        let logger = RingLogger::new(LevelFilter::Trace);
        let mut limit = RateLimit::new();
        let outcome = forward_into(&logger, &mut limit, Instant::now(), many(80));
        assert_eq!(
            outcome,
            ForwardOutcome {
                accepted: 50,
                dropped: 30
            }
        );
        assert_eq!(logger.snapshot_tail(500).len(), 50);
    }

    #[test]
    fn the_rate_limit_spans_calls_and_announces_itself_once_per_window() {
        let logger = RingLogger::new(LevelFilter::Trace);
        let mut limit = RateLimit::new();
        let t0 = Instant::now();
        let mut accepted = 0;
        let mut dropped = 0;
        for _ in 0..6 {
            let outcome = forward_into(&logger, &mut limit, t0, many(50));
            accepted += outcome.accepted;
            dropped += outcome.dropped;
        }
        assert_eq!(accepted, 120, "one window admits 120 lines");
        assert_eq!(dropped, 180);
        let lines = logger.snapshot_tail(500);
        let notices = lines
            .iter()
            .filter(|l| l.contains("[frontend:limit]"))
            .count();
        assert_eq!(notices, 1, "one summary per window, not one per drop");
        assert_eq!(lines.len(), 121);

        // The next window starts clean and may announce again.
        let later = t0 + WINDOW + Duration::from_secs(1);
        let outcome = forward_into(&logger, &mut limit, later, many(50));
        assert_eq!(outcome.accepted, 50);
        let outcome = forward_into(&logger, &mut limit, later, many(50));
        let outcome2 = forward_into(&logger, &mut limit, later, many(50));
        assert_eq!(outcome.accepted + outcome2.accepted, 70);
        let notices = logger
            .snapshot_tail(500)
            .iter()
            .filter(|l| l.contains("[frontend:limit]"))
            .count();
        assert_eq!(notices, 2);
    }

    #[test]
    fn the_source_is_sanitised_into_the_target_and_the_time_travels_with_the_message() {
        let logger = RingLogger::new(LevelFilter::Trace);
        let mut limit = RateLimit::new();
        let hostile =
            "UI] 2026-01-01T00:00:00Z ERROR [forged\n and a very long tail beyond thirty-two";
        forward_into(
            &logger,
            &mut limit,
            Instant::now(),
            vec![entry("error", hostile, "boom"), entry("info", "", "quiet")],
        );
        let lines = logger.snapshot_tail(10);
        assert_eq!(lines.len(), 2, "one entry, one line: {lines:?}");
        assert!(
            lines[0].contains("[frontend:ui__2026-01-01t00_00_00z_error__] "),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("ERROR"), "{}", lines[0]);
        assert!(
            lines[0].contains("(ui 2026-11-18T11:06:40Z)"),
            "frontend time: {}",
            lines[0]
        );
        assert!(lines[0].ends_with("boom"), "{}", lines[0]);
        assert!(lines[1].contains("[frontend:unknown]"), "{}", lines[1]);
        assert_eq!(sanitize_source(&"x".repeat(100)).len(), 32);
    }

    #[test]
    fn hostile_levels_times_and_sizes_never_panic() {
        let logger = RingLogger::new(LevelFilter::Trace);
        let mut limit = RateLimit::new();
        let mut hostile = entry("DEBUG\u{0}", "ui", &"é".repeat(MAX_LOG_ENTRY_BYTES));
        hostile.at_ms = f64::NAN;
        let mut negative = entry("error", "ui", "x");
        negative.at_ms = -1.0;
        let mut huge = entry("warn", "ui", "y");
        huge.at_ms = f64::INFINITY;
        let outcome = forward_into(
            &logger,
            &mut limit,
            Instant::now(),
            vec![hostile, negative, huge],
        );
        assert_eq!(outcome.accepted, 3);
        let lines = logger.snapshot_tail(10);
        assert!(
            lines.iter().all(|l| l.len() <= MAX_LOG_ENTRY_BYTES + 16),
            "bounded"
        );
        assert!(
            lines[0].contains("(ui unknown time)"),
            "{}",
            lines[0].chars().take(80).collect::<String>()
        );
        assert!(lines[0].contains(" INFO "), "an unknown level is info");
        assert_eq!(
            forward_into(&logger, &mut limit, Instant::now(), Vec::new()),
            ForwardOutcome {
                accepted: 0,
                dropped: 0
            }
        );
    }

    #[test]
    fn a_level_this_process_does_not_record_is_dropped_not_accepted() {
        let logger = RingLogger::new(LevelFilter::Warn);
        let mut limit = RateLimit::new();
        let outcome = forward_into(
            &logger,
            &mut limit,
            Instant::now(),
            vec![
                entry("info", "ui", "chatty"),
                entry("error", "ui", "broken"),
            ],
        );
        assert_eq!(
            outcome,
            ForwardOutcome {
                accepted: 1,
                dropped: 1
            }
        );
        let lines = logger.snapshot_tail(10);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("broken"));
    }

    #[test]
    fn a_token_straddling_the_truncation_cuts_is_redacted_before_bounding() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = RingLogger::new(LevelFilter::Trace);
        logger.sink = Some(Arc::new(FileSink::open_in(dir.path(), "waylode")));
        // Built at runtime so secret scanners do not flag the source.
        let body = "Qm7xZk2VbN4pL9sT1wR6yH3cD8fG5jA0eUiO";
        let token = format!("{}_{}", "ghp", body);
        // A record just over the cap, so the early bound cuts a head and a
        // tail around a marker. The line prefix then pushes the record over
        // the cap again, so which cut survives depends on where the token sits:
        // sweep it across both cuts and require that no placement leaks a
        // prefix or suffix short enough to slip under the detector's floor.
        let len = MAX_LOG_ENTRY_BYTES + 64;
        let budget = MAX_LOG_ENTRY_BYTES - crate::logging::LOG_TRUNCATION_MARKER.len();
        let head_end = budget * 35 / 100;
        let tail_start = len - (budget - head_end);
        for cut in [head_end, tail_start] {
            for start in cut - token.len() - 4..cut + 4 {
                // Delimited, as a detector only matches a token at a word boundary.
                let mut message = "x".repeat(start - 1);
                message.push(' ');
                message.push_str(&token);
                message.push(' ');
                message.push_str(&"y".repeat(len - message.len()));
                let mut limit = RateLimit::new();
                forward_into(
                    &logger,
                    &mut limit,
                    Instant::now(),
                    vec![entry("error", "ui", &message)],
                );
                let ring = logger.snapshot_tail(1).join("\n");
                for w in body.as_bytes().windows(8) {
                    let frag = std::str::from_utf8(w).unwrap();
                    assert!(
                        !ring.contains(frag),
                        "token fragment {frag} leaked at {start}"
                    );
                }
            }
        }
        let disk = std::fs::read_to_string(dir.path().join("waylode.log")).unwrap();
        for w in body.as_bytes().windows(8) {
            assert!(
                !disk.contains(std::str::from_utf8(w).unwrap()),
                "token fragment on disk"
            );
        }
    }

    #[test]
    fn a_forwarded_secret_reaches_neither_the_ring_nor_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut logger = RingLogger::new(LevelFilter::Trace);
        logger.sink = Some(Arc::new(FileSink::open_in(dir.path(), "waylode")));
        let key = "ghp_0123456789abcdefghijklmnopqrstuvwxyzA";
        let mut limit = RateLimit::new();
        forward_into(
            &logger,
            &mut limit,
            Instant::now(),
            vec![entry(
                "error",
                "uncaught",
                &format!("fetch failed\nAuthorization: Bearer {key} https://alice:opaque-password@example.test/"),
            )],
        );
        let disk = std::fs::read_to_string(dir.path().join("waylode.log")).unwrap();
        for text in [disk, logger.snapshot_tail(10).join("\n")] {
            assert!(!text.contains(key), "token leaked: {text}");
            assert!(!text.contains("opaque-password"), "password leaked: {text}");
            assert!(text.contains("[frontend:uncaught]"), "{text}");
        }
    }
}
