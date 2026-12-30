// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pre-load browser reachability overhead for external vs loopback URLs.
//!
//! Run with `cargo bench --manifest-path src-tauri/Cargo.toml --bench browser_reachability`
//! (or `-- --smoke` for CI). Uses the shared harness in `benches/common/mod.rs`.
//!
//! Rows:
//! * `external https (unreachable_event)`: non-loopback external URL must bypass
//!   DNS and TCP probing and return `None` in sub-millisecond time.
//! * `external unroutable ip (unreachable_event)`: TEST-NET-1 IP that would
//!   previously stall for 900 ms per TCP attempt.
//! * `loopback listening (unreachable_event)`: local `127.0.0.1` listener returns
//!   `None` after a bounded loopback probe.
//! * `loopback closed (unreachable_event)`: closed local `127.0.0.1` port returns
//!   `Some(PageEvent::Unreachable)` within `portless::PROBE_TIMEOUT`.

mod common;

use common::{interleave, Case, Report, Sample};
use std::net::TcpListener;
use waylode_lib::browser::{self, PageEvent};

fn main() {
    let mut report = Report::new("browser_reachability");
    let samples = report.opts.samples(101);
    let warmup = report.opts.warmup(5);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let listening_port = listener.local_addr().expect("listener addr").port();
    let listening_url = format!("http://127.0.0.1:{listening_port}/");

    let closed_listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let closed_port = closed_listener.local_addr().expect("closed addr").port();
    drop(closed_listener);
    let closed_url = format!("http://127.0.0.1:{closed_port}/");

    // Prove each arm before timing.
    assert_eq!(
        browser::unreachable_event("bench", "https://nonexistent.example.invalid/"),
        None,
        "external host must not emit pre-flight Unreachable"
    );
    assert_eq!(
        browser::unreachable_event("bench", "http://192.0.2.1:8443/"),
        None,
        "external IP must not emit pre-flight Unreachable"
    );
    assert_eq!(
        browser::unreachable_event("bench", &listening_url),
        None,
        "listening loopback port must not emit Unreachable"
    );
    assert!(
        matches!(
            browser::unreachable_event("bench", &closed_url),
            Some(ref ev) if matches!(ev.event, PageEvent::Unreachable { .. })
        ),
        "closed loopback port must emit Unreachable"
    );

    let cases = vec![
        Case::new("external https (unreachable_event)", || {
            let res = std::hint::black_box(browser::unreachable_event(
                "bench",
                "https://nonexistent.example.invalid/",
            ));
            assert!(res.is_none());
            Sample::default().counter("unreachable", 0)
        }),
        Case::new("external unroutable ip (unreachable_event)", || {
            let res = std::hint::black_box(browser::unreachable_event(
                "bench",
                "http://192.0.2.1:8443/",
            ));
            assert!(res.is_none());
            Sample::default().counter("unreachable", 0)
        }),
        Case::new("loopback listening (unreachable_event)", move || {
            let res = std::hint::black_box(browser::unreachable_event("bench", &listening_url));
            assert!(res.is_none());
            Sample::default().counter("unreachable", 0)
        }),
        Case::new("loopback closed (unreachable_event)", move || {
            let res = std::hint::black_box(browser::unreachable_event("bench", &closed_url));
            assert!(res.is_some());
            Sample::default().counter("unreachable", 1)
        }),
    ];

    let rows = interleave(cases, samples, warmup);
    drop(listener);
    report.extend(rows);
    report.finish();
}
