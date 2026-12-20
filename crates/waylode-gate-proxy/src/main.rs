// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode-gate-proxy` v1: a stdin to stdout verifier. No sockets, no TLS.
//!
//! stdin carries two frames (see the library docs for the format): the hook's
//! `GateRequest`, then the Mac's `Verdict` as relayed over the SSH pipe.
//! stdout receives one frame holding the `Outcome` JSON.
//!
//! Configuration: `--mac-pubkey <64 hex>` (or `WAYLODE_GATE_MAC_PUBKEY`) and
//! optional `--deadline-secs <n>` (default 30, clamped to 600).
//!
//! Exit status: 0 no decision, 2 deny (every failure, including bad
//! configuration), 3 ask. There is no status for allow.

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use waylode_gate_proxy::{
    decide_stream, parse_public_key_hex, write_json_frame, Outcome, DEFAULT_DEADLINE,
};

fn parse_args() -> Result<(String, Duration), String> {
    let mut key = std::env::var("WAYLODE_GATE_MAC_PUBKEY").ok();
    let mut deadline = DEFAULT_DEADLINE;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mac-pubkey" => key = Some(args.next().ok_or("--mac-pubkey needs a value")?),
            "--deadline-secs" => {
                let raw = args.next().ok_or("--deadline-secs needs a value")?;
                let secs: u64 = raw
                    .parse()
                    .map_err(|_| "--deadline-secs must be a number")?;
                deadline = Duration::from_secs(secs);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let key = key.ok_or("no Mac public key configured")?;
    Ok((key, deadline))
}

fn run() -> Outcome {
    let (key_hex, deadline) = match parse_args() {
        Ok(cfg) => cfg,
        Err(e) => {
            return Outcome::Deny {
                reason: format!("gate proxy misconfigured: {e}"),
            }
        }
    };
    match parse_public_key_hex(&key_hex) {
        Ok(key) => decide_stream(std::io::stdin(), &key, deadline),
        Err(e) => Outcome::Deny {
            reason: format!("gate proxy misconfigured: {e}"),
        },
    }
}

fn main() -> ExitCode {
    let outcome = run();
    let mut stdout = std::io::stdout().lock();
    let wrote = write_json_frame(&mut stdout, &outcome).is_ok() && stdout.flush().is_ok();
    match (&outcome, wrote) {
        (Outcome::NoDecision, true) => ExitCode::from(0),
        (Outcome::Ask { .. }, true) => ExitCode::from(3),
        _ => ExitCode::from(2),
    }
}
