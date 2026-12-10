//! `waylode-gate-proxy` v2: fail-closed remote gate verifier with proxy-minted
//! nonces and local SHA-256 hashing (spec 004, T-21 & T-22).
//!
//! Protocol over stdio:
//! - Either pass raw hook metadata via CLI (`--session-id`, `--tool`, `--cwd`,
//!   and optional `--raw-input`), OR send frame 1 on stdin as a
//!   [`RawHookRequest`] JSON frame (which has no `nonce` or `input_sha256`
//!   fields, rejecting any caller-supplied nonce/hash).
//! - The proxy mints a fresh 32-byte random nonce via `GateRequest::new`,
//!   computes `input_sha256` locally from the raw hook input, and writes the
//!   resulting `GateRequest` as frame 1 on stdout so the Mac relay can sign it.
//! - The Mac writes the signed `Verdict` as the next frame on stdin.
//! - The proxy verifies the Ed25519 signature, `session_id`, `nonce`, and
//!   `input_sha256` within the deadline and writes the `Outcome` JSON as the
//!   final frame on stdout.
//!
//! Configuration: `--mac-pubkey <64 hex>` (or `WAYLODE_GATE_MAC_PUBKEY`) and
//! optional `--deadline-secs <n>` (default 8, strictly below the 10 s hook
//! timeout, clamped to 600).
//!
//! Exit status: 0 no decision, 2 deny (every failure, including bad
//! configuration), 3 ask. There is no status for allow.

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use waylode_gate_proxy::{
    decide_relay, decode_body, parse_public_key_hex, read_frame, write_json_frame, Outcome,
    RawHookRequest, DEFAULT_DEADLINE,
};

struct Config {
    key_hex: String,
    deadline: Duration,
    cli_request: Option<RawHookRequest>,
}

fn parse_args() -> Result<Config, String> {
    let mut key = std::env::var("WAYLODE_GATE_MAC_PUBKEY").ok();
    let mut deadline = DEFAULT_DEADLINE;
    let mut session_id: Option<String> = None;
    let mut tool: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut raw_input: Option<String> = None;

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
            "--session-id" => session_id = Some(args.next().ok_or("--session-id needs a value")?),
            "--tool" => tool = Some(args.next().ok_or("--tool needs a value")?),
            "--cwd" => cwd = Some(args.next().ok_or("--cwd needs a value")?),
            "--raw-input" => raw_input = Some(args.next().ok_or("--raw-input needs a value")?),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let key_hex = key.ok_or("no Mac public key configured")?;
    let cli_request =
        if session_id.is_some() || tool.is_some() || cwd.is_some() || raw_input.is_some() {
            Some(RawHookRequest {
                session_id: session_id.ok_or("--session-id is required when passing CLI input")?,
                tool: tool.ok_or("--tool is required when passing CLI input")?,
                cwd: cwd.ok_or("--cwd is required when passing CLI input")?,
                raw_input: raw_input.unwrap_or_default(),
            })
        } else {
            None
        };
    Ok(Config {
        key_hex,
        deadline,
        cli_request,
    })
}

fn run(stdout: &mut impl Write) -> Outcome {
    let cfg = match parse_args() {
        Ok(cfg) => cfg,
        Err(e) => {
            return Outcome::Deny {
                reason: format!("gate proxy misconfigured: {e}"),
            }
        }
    };
    let key = match parse_public_key_hex(&cfg.key_hex) {
        Ok(key) => key,
        Err(e) => {
            return Outcome::Deny {
                reason: format!("gate proxy misconfigured: {e}"),
            }
        }
    };
    let raw = match cfg.cli_request {
        Some(raw) => raw,
        None => {
            let mut stdin = std::io::stdin();
            let body = match read_frame(&mut stdin) {
                Ok(body) => body,
                Err(e) => {
                    return Outcome::Deny {
                        reason: format!("bad raw hook request frame: {e}"),
                    }
                }
            };
            match decode_body::<RawHookRequest>(&body) {
                Ok(raw) => raw,
                Err(e) => {
                    return Outcome::Deny {
                        reason: format!("malformed raw hook request: {e}"),
                    }
                }
            }
        }
    };
    decide_relay(&raw, stdout, std::io::stdin(), &key, cfg.deadline)
}

fn main() -> ExitCode {
    let mut stdout = std::io::stdout().lock();
    let outcome = run(&mut stdout);
    let wrote = write_json_frame(&mut stdout, &outcome).is_ok() && stdout.flush().is_ok();
    match (&outcome, wrote) {
        (Outcome::NoDecision, true) => ExitCode::from(0),
        (Outcome::Ask { .. }, true) => ExitCode::from(3),
        _ => ExitCode::from(2),
    }
}
