//! Every deny path of the fail-closed gate proxy, plus the happy path.
//!
//! The Mac-side signer lives here only because T-22 (the real signer) is a
//! separate lane; it signs `Verdict::signing_bytes`, the library's canonical
//! encoding.

use std::io::{Cursor, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use waylode_gate_proxy::{
    decide, decide_stream, decode_body, parse_public_key_hex, read_frame, sha256_hex, verify,
    write_frame, write_json_frame, Decision, FrameError, GateRequest, Outcome, RawHookRequest,
    Verdict, DEFAULT_DEADLINE, MAX_FRAME, SIGNING_DOMAIN,
};

const HASH: &str = "11111111111111111111111111111111111111111111111111111111111111aa";
const FAR: Duration = Duration::from_secs(5);

fn signing(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn pinned() -> (SigningKey, VerifyingKey) {
    let sk = signing(7);
    let vk = sk.verifying_key();
    (sk, vk)
}

fn request() -> GateRequest {
    GateRequest::new("sess-1", "Bash", "/srv/work", HASH).expect("request")
}

fn sign(sk: &SigningKey, req: &GateRequest, decision: Decision, reason: &str) -> Verdict {
    let mut v = Verdict {
        session_id: req.session_id.clone(),
        nonce: req.nonce.clone(),
        input_sha256: req.input_sha256.clone(),
        decision,
        reason: reason.to_owned(),
        sig: String::new(),
    };
    v.sig = hex::encode(sk.sign(&v.signing_bytes()).to_bytes());
    v
}

fn frame_of<T: serde::Serialize>(v: &T) -> Vec<u8> {
    let mut out = Vec::new();
    write_json_frame(&mut out, v).expect("encode");
    out
}

fn raw_frame(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    write_frame(&mut out, body).expect("frame");
    out
}

fn denied(o: &Outcome) -> &str {
    match o {
        Outcome::Deny { reason } => reason,
        other => panic!("expected deny, got {other:?}"),
    }
}

// ---- framing ---------------------------------------------------------------

#[test]
fn frame_roundtrip() {
    let wire = raw_frame(b"{\"a\":1}");
    assert_eq!(&wire[..4], &7u32.to_be_bytes());
    assert_eq!(read_frame(&mut Cursor::new(wire)).unwrap(), b"{\"a\":1}");
}

#[test]
fn frame_at_the_limit_passes_and_one_over_is_oversize() {
    let at = vec![b'x'; MAX_FRAME];
    let wire = raw_frame(&at);
    assert_eq!(read_frame(&mut Cursor::new(wire)).unwrap().len(), MAX_FRAME);

    let over = vec![b'x'; MAX_FRAME + 1];
    assert_eq!(
        write_frame(&mut Vec::new(), &over),
        Err(FrameError::Oversize(MAX_FRAME + 1))
    );
}

#[test]
fn oversize_header_is_rejected_without_reading_a_body() {
    // Header claims 4 GiB; nothing follows. Must fail on the header alone.
    let wire = u32::MAX.to_be_bytes().to_vec();
    assert_eq!(
        read_frame(&mut Cursor::new(wire)),
        Err(FrameError::Oversize(u32::MAX as usize))
    );
    let wire = ((MAX_FRAME as u32) + 1).to_be_bytes().to_vec();
    assert!(matches!(
        read_frame(&mut Cursor::new(wire)),
        Err(FrameError::Oversize(_))
    ));
}

#[test]
fn truncated_header_body_and_empty_stream_are_distinct_errors() {
    assert_eq!(
        read_frame(&mut Cursor::new(vec![0u8, 0])),
        Err(FrameError::Truncated)
    );
    let mut wire = 10u32.to_be_bytes().to_vec();
    wire.extend_from_slice(b"short");
    assert_eq!(
        read_frame(&mut Cursor::new(wire)),
        Err(FrameError::Truncated)
    );
    assert_eq!(
        read_frame(&mut Cursor::new(Vec::new())),
        Err(FrameError::Closed)
    );
}

#[test]
fn decode_rejects_invalid_utf8_and_invalid_json() {
    assert_eq!(
        decode_body::<Verdict>(&[0xff, 0xfe, 0x00]),
        Err(FrameError::Utf8)
    );
    assert!(matches!(
        decode_body::<Verdict>(b"{not json"),
        Err(FrameError::Json(_))
    ));
    assert!(matches!(
        decode_body::<Verdict>(b"[]"),
        Err(FrameError::Json(_))
    ));
}

// ---- verify: happy paths ---------------------------------------------------

#[test]
fn verified_deny_ask_and_no_opinion_map_to_outcomes() {
    let (sk, vk) = pinned();
    let req = request();
    assert_eq!(
        verify(
            &req,
            &sign(&sk, &req, Decision::Deny, "policy: rm -rf"),
            &vk
        ),
        Outcome::Deny {
            reason: "policy: rm -rf".into()
        }
    );
    assert_eq!(
        verify(&req, &sign(&sk, &req, Decision::Ask, "needs a human"), &vk),
        Outcome::Ask {
            reason: "needs a human".into()
        }
    );
    assert_eq!(
        verify(&req, &sign(&sk, &req, Decision::NoOpinion, ""), &vk),
        Outcome::NoDecision
    );
    // A verified deny with no reason still carries one.
    assert!(!denied(&verify(&req, &sign(&sk, &req, Decision::Deny, ""), &vk)).is_empty());
}

// ---- verify: every deny path ----------------------------------------------

#[test]
fn unsigned_verdict_is_denied_even_when_it_says_no_opinion() {
    let (sk, vk) = pinned();
    let req = request();
    let mut v = sign(&sk, &req, Decision::NoOpinion, "");
    v.sig.clear();
    assert!(denied(&verify(&req, &v, &vk)).contains("unsigned"));

    // A verdict whose JSON omits `sig` entirely decodes as unsigned.
    let body = format!(
        r#"{{"session_id":"{}","nonce":"{}","input_sha256":"{}","decision":"no_opinion","reason":""}}"#,
        req.session_id, req.nonce, req.input_sha256
    );
    let decoded: Verdict = decode_body(body.as_bytes()).unwrap();
    assert!(denied(&verify(&req, &decoded, &vk)).contains("unsigned"));
}

#[test]
fn flipped_signature_bit_is_denied() {
    let (sk, vk) = pinned();
    let req = request();
    let mut v = sign(&sk, &req, Decision::NoOpinion, "");
    let mut raw = hex::decode(&v.sig).unwrap();
    raw[10] ^= 0x01;
    v.sig = hex::encode(raw);
    assert!(denied(&verify(&req, &v, &vk)).contains("does not verify"));
}

#[test]
fn malformed_signature_encodings_are_denied() {
    let (sk, vk) = pinned();
    let req = request();
    for bad in [
        "zz",
        "ab",
        &"0".repeat(127),
        &"0".repeat(130),
        &"g".repeat(128),
    ] {
        let mut v = sign(&sk, &req, Decision::NoOpinion, "");
        v.sig = bad.to_owned();
        let o = verify(&req, &v, &vk);
        assert!(denied(&o).contains("malformed signature"), "{bad}: {o:?}");
    }
}

#[test]
fn key_substitution_is_denied() {
    // An attacker with the SSH pipe signs a perfectly well-formed no-opinion
    // with their own key. It must not verify against the pinned Mac key.
    let (_mac_sk, mac_vk) = pinned();
    let attacker = signing(99);
    let req = request();
    let forged = sign(&attacker, &req, Decision::NoOpinion, "");
    assert!(denied(&verify(&req, &forged, &mac_vk)).contains("does not verify"));
    // And it would have verified under the attacker's own key, proving the
    // pin (not the verdict) is what rejected it.
    assert_eq!(
        verify(&req, &forged, &attacker.verifying_key()),
        Outcome::NoDecision
    );
}

#[test]
fn replayed_verdict_for_another_nonce_is_denied() {
    let (sk, vk) = pinned();
    let first = request();
    let second = request();
    assert_ne!(first.nonce, second.nonce);
    let captured = sign(&sk, &first, Decision::NoOpinion, "");
    assert_eq!(verify(&first, &captured, &vk), Outcome::NoDecision);
    assert!(denied(&verify(&second, &captured, &vk)).contains("nonce"));
}

#[test]
fn verdict_for_another_session_or_input_is_denied() {
    let (sk, vk) = pinned();
    let req = request();

    let other_session = GateRequest {
        session_id: "sess-2".into(),
        ..req.clone()
    };
    let v = sign(&sk, &other_session, Decision::NoOpinion, "");
    assert!(denied(&verify(&req, &v, &vk)).contains("session_id"));

    let other_input = GateRequest {
        input_sha256: "22222222222222222222222222222222222222222222222222222222222222bb".into(),
        ..req.clone()
    };
    let v = sign(&sk, &other_input, Decision::NoOpinion, "");
    assert!(denied(&verify(&req, &v, &vk)).contains("input hash"));
}

#[test]
fn tampering_with_decision_or_reason_after_signing_is_denied() {
    let (sk, vk) = pinned();
    let req = request();

    let mut v = sign(&sk, &req, Decision::Deny, "no");
    v.decision = Decision::NoOpinion;
    assert!(denied(&verify(&req, &v, &vk)).contains("does not verify"));

    let mut v = sign(&sk, &req, Decision::Ask, "ask a human");
    v.reason = "fine".into();
    assert!(denied(&verify(&req, &v, &vk)).contains("does not verify"));
}

#[test]
fn malformed_request_is_denied_before_any_verdict_is_trusted() {
    let (sk, vk) = pinned();
    let mut req = request();
    let v = sign(&sk, &req, Decision::NoOpinion, "");
    req.nonce = "NOT-HEX".into();
    assert!(denied(&verify(&req, &v, &vk)).contains("invalid gate request"));
}

// ---- decide: deadline, frames ----------------------------------------------

struct Blocked(mpsc::Receiver<()>);

impl Read for Blocked {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        let _ = self.0.recv();
        Ok(0)
    }
}

#[test]
fn no_verdict_before_the_deadline_is_denied() {
    let (_sk, vk) = pinned();
    let (hold, rx) = mpsc::channel::<()>();
    let started = Instant::now();
    let o = decide(&request(), Blocked(rx), &vk, Duration::from_millis(150));
    let took = started.elapsed();
    assert!(denied(&o).contains("deadline"), "{o:?}");
    assert!(
        took >= Duration::from_millis(140),
        "returned early: {took:?}"
    );
    assert!(
        took < Duration::from_secs(3),
        "overran the deadline: {took:?}"
    );
    drop(hold);
}

#[test]
fn zero_deadline_with_nothing_buffered_is_denied() {
    let (_sk, vk) = pinned();
    let (hold, rx) = mpsc::channel::<()>();
    let o = decide(&request(), Blocked(rx), &vk, Duration::ZERO);
    assert!(denied(&o).contains("deadline"));
    drop(hold);
}

#[test]
fn closed_channel_without_a_verdict_is_denied() {
    let (_sk, vk) = pinned();
    let o = decide(&request(), Cursor::new(Vec::new()), &vk, FAR);
    assert!(denied(&o).contains("closed"));
}

#[test]
fn decide_happy_path_returns_the_verified_outcome() {
    let (sk, vk) = pinned();
    let req = request();
    let wire = frame_of(&sign(&sk, &req, Decision::Ask, "confirm"));
    assert_eq!(
        decide(&req, Cursor::new(wire), &vk, FAR),
        Outcome::Ask {
            reason: "confirm".into()
        }
    );
}

#[test]
fn decide_denies_oversize_truncated_utf8_and_json_garbage() {
    let (_sk, vk) = pinned();
    let req = request();

    let oversize = u32::MAX.to_be_bytes().to_vec();
    assert!(denied(&decide(&req, Cursor::new(oversize), &vk, FAR)).contains("oversize"));

    let mut truncated = 500u32.to_be_bytes().to_vec();
    truncated.extend_from_slice(b"{\"session_id\"");
    assert!(denied(&decide(&req, Cursor::new(truncated), &vk, FAR)).contains("truncated"));

    let bad_utf8 = raw_frame(&[0xc3, 0x28, 0xff]);
    assert!(denied(&decide(&req, Cursor::new(bad_utf8), &vk, FAR)).contains("UTF-8"));

    let bad_json = raw_frame(b"{\"decision\":");
    assert!(denied(&decide(&req, Cursor::new(bad_json), &vk, FAR)).contains("malformed verdict"));
}

#[test]
fn decide_denies_an_allow_verdict_and_unknown_fields() {
    let (sk, vk) = pinned();
    let req = request();
    let signed = sign(&sk, &req, Decision::NoOpinion, "");

    for name in ["allow", "Allow", "ALLOW", "approve", ""] {
        let body = serde_json::to_string(&signed)
            .unwrap()
            .replace("no_opinion", name);
        let o = decide(&req, Cursor::new(raw_frame(body.as_bytes())), &vk, FAR);
        assert!(denied(&o).contains("malformed verdict"), "{name}: {o:?}");
    }

    let mut value = serde_json::to_value(&signed).unwrap();
    value["extra"] = serde_json::json!("x");
    let o = decide(&req, Cursor::new(frame_of(&value)), &vk, FAR);
    assert!(denied(&o).contains("malformed verdict"));
}

// ---- decide_stream ---------------------------------------------------------

#[test]
fn stream_happy_path_and_missing_or_malformed_halves() {
    let (sk, vk) = pinned();
    let req = request();
    let mut wire = frame_of(&req);
    wire.extend(frame_of(&sign(&sk, &req, Decision::NoOpinion, "")));
    assert_eq!(
        decide_stream(Cursor::new(wire.clone()), &vk, FAR),
        Outcome::NoDecision
    );

    // Request only: no verdict follows.
    let only_request = frame_of(&req);
    assert!(denied(&decide_stream(Cursor::new(only_request), &vk, FAR)).contains("closed"));

    // Malformed request frame.
    let junk = raw_frame(b"{}");
    assert!(denied(&decide_stream(Cursor::new(junk), &vk, FAR)).contains("malformed gate request"));

    // Valid request, but the verdict answers a different request.
    let other = request();
    let mut wire = frame_of(&req);
    wire.extend(frame_of(&sign(&sk, &other, Decision::NoOpinion, "")));
    assert!(denied(&decide_stream(Cursor::new(wire), &vk, FAR)).contains("nonce"));
}

// ---- properties ------------------------------------------------------------

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[test]
fn no_byte_mutation_or_truncation_of_a_signed_deny_ever_softens_it() {
    let (sk, vk) = pinned();
    let req = request();
    let wire = frame_of(&sign(&sk, &req, Decision::Deny, "blocked by policy"));
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
    for i in 0..3000 {
        let mut m = wire.clone();
        match i % 3 {
            0 => {
                let at = (rng.next() as usize) % m.len();
                m[at] ^= 1 << (rng.next() % 8);
            }
            1 => m.truncate((rng.next() as usize) % m.len()),
            _ => {
                let at = (rng.next() as usize) % m.len();
                m.insert(at, rng.next() as u8);
            }
        }
        let o = decide(&req, Cursor::new(m), &vk, FAR);
        assert!(
            matches!(o, Outcome::Deny { .. }),
            "mutation {i} softened a signed deny: {o:?}"
        );
    }
}

#[test]
fn mutated_no_opinion_is_never_an_ask() {
    let (sk, vk) = pinned();
    let req = request();
    let wire = frame_of(&sign(&sk, &req, Decision::NoOpinion, ""));
    let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
    for i in 0..3000 {
        let mut m = wire.clone();
        let at = (rng.next() as usize) % m.len();
        m[at] ^= 1 << (rng.next() % 8);
        let o = decide(&req, Cursor::new(m), &vk, FAR);
        assert!(
            matches!(o, Outcome::Deny { .. } | Outcome::NoDecision),
            "mutation {i}: {o:?}"
        );
    }
}

#[test]
fn outcome_has_no_allow_and_the_wire_cannot_say_allow() {
    // Exhaustive match: adding an allow-like variant breaks this compile.
    fn classify(o: &Outcome) -> &'static str {
        match o {
            Outcome::Deny { .. } => "deny",
            Outcome::Ask { .. } => "ask",
            Outcome::NoDecision => "no_decision",
        }
    }
    assert_eq!(classify(&Outcome::NoDecision), "no_decision");

    // Every accepted Decision spelling is one of the three; nothing else parses.
    for ok in ["deny", "ask", "no_opinion"] {
        assert!(serde_json::from_str::<Decision>(&format!("\"{ok}\"")).is_ok());
    }
    for bad in ["allow", "approve", "permit", "pass", "no_decision"] {
        assert!(serde_json::from_str::<Decision>(&format!("\"{bad}\"")).is_err());
    }

    // Sweep: every combination of {key match, field match, sig state} either
    // is the single fully-valid case or denies. None can be anything else
    // than Deny/Ask/NoDecision, and only the valid case is not a Deny.
    let (sk, vk) = pinned();
    let other = signing(42);
    let req = request();
    let stale = request();
    let mut non_deny_cases = 0;
    for signer in [&sk, &other] {
        for target in [&req, &stale] {
            for sig_state in 0..3 {
                for decision in [Decision::Deny, Decision::Ask, Decision::NoOpinion] {
                    let mut v = sign(signer, target, decision, "r");
                    match sig_state {
                        1 => v.sig.clear(),
                        2 => v.sig = "00".repeat(64),
                        _ => {}
                    }
                    if !matches!(verify(&req, &v, &vk), Outcome::Deny { .. }) {
                        non_deny_cases += 1;
                        assert!(std::ptr::eq(signer, &sk) && std::ptr::eq(target, &req));
                        assert_eq!(sig_state, 0);
                        assert_ne!(decision, Decision::Deny);
                    }
                }
            }
        }
    }
    assert_eq!(non_deny_cases, 2, "only verified ask and no_opinion pass");
}

// ---- encoding and request construction -------------------------------------

#[test]
fn signing_bytes_are_pinned_and_unambiguous() {
    let v = Verdict {
        session_id: "s".into(),
        nonce: "n".into(),
        input_sha256: "h".into(),
        decision: Decision::Ask,
        reason: "r".into(),
        sig: String::new(),
    };
    let mut expect = SIGNING_DOMAIN.to_vec();
    for f in ["s", "n", "h"] {
        expect.extend_from_slice(&1u32.to_be_bytes());
        expect.extend_from_slice(f.as_bytes());
    }
    expect.push(2);
    expect.extend_from_slice(&1u32.to_be_bytes());
    expect.extend_from_slice(b"r");
    assert_eq!(v.signing_bytes(), expect);

    // Moving a byte across a field boundary changes the encoding.
    let shifted = Verdict {
        session_id: "".into(),
        nonce: "sn".into(),
        ..v.clone()
    };
    assert_ne!(v.signing_bytes(), shifted.signing_bytes());
    // The sig field is not part of what is signed.
    let resigned = Verdict {
        sig: "ff".into(),
        ..v.clone()
    };
    assert_eq!(v.signing_bytes(), resigned.signing_bytes());
}

#[test]
fn nonces_are_fresh_lowercase_hex_and_requests_are_validated() {
    let a = request();
    let b = request();
    assert_ne!(a.nonce, b.nonce);
    assert_eq!(a.nonce.len(), 64);
    assert!(a
        .nonce
        .bytes()
        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
    assert!(GateRequest::new("", "Bash", "/", HASH).is_err());
    assert!(GateRequest::new("s", "", "/", HASH).is_err());
    assert!(GateRequest::new("s", "Bash", "/", "short").is_err());
    assert!(GateRequest::new("s", "Bash", "/", &HASH.to_uppercase()).is_err());
}

#[test]
fn public_key_parsing_rejects_bad_input() {
    let (_sk, vk) = pinned();
    assert_eq!(
        parse_public_key_hex(&hex::encode(vk.to_bytes())).unwrap(),
        vk
    );
    assert!(parse_public_key_hex("zz").is_err());
    assert!(parse_public_key_hex("abcd").is_err());
}

// ---- the binary ------------------------------------------------------------

fn run_bin_raw_error(args: &[&str], stdin_bytes: &[u8]) -> (Option<i32>, serde_json::Value) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_waylode-gate-proxy"))
        .args(args)
        .env_remove("WAYLODE_GATE_MAC_PUBKEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let mut stdin = child.stdin.take().expect("stdin");
    let _ = stdin.write_all(stdin_bytes);
    drop(stdin);
    let out = child.wait_with_output().expect("wait");
    let body = read_frame(&mut Cursor::new(out.stdout)).expect("outcome frame");
    let v: serde_json::Value = serde_json::from_slice(&body).expect("json");
    (out.status.code(), v)
}

fn run_bin_relay(
    args: &[&str],
    initial_stdin: Option<&[u8]>,
    respond: impl FnOnce(&GateRequest) -> Option<Vec<u8>>,
    hold_open: bool,
) -> (Option<i32>, GateRequest, serde_json::Value) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_waylode-gate-proxy"))
        .args(args)
        .env_remove("WAYLODE_GATE_MAC_PUBKEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = child.stdout.take().expect("stdout");
    if let Some(bytes) = initial_stdin {
        stdin.write_all(bytes).expect("write raw hook frame");
        stdin.flush().expect("flush raw hook frame");
    }
    let req_body = read_frame(&mut stdout).expect("proxy-minted GateRequest frame");
    let minted: GateRequest = decode_body(&req_body).expect("decode GateRequest");
    if let Some(verdict_bytes) = respond(&minted) {
        let _ = stdin.write_all(&verdict_bytes);
        let _ = stdin.flush();
    }
    let kept = if hold_open { Some(stdin) } else { None };
    let outcome_body = read_frame(&mut stdout).expect("outcome frame");
    let status = child.wait().expect("wait");
    drop(kept);
    let v: serde_json::Value = serde_json::from_slice(&outcome_body).expect("json");
    (status.code(), minted, v)
}

#[test]
fn proxy_mints_fresh_nonce_hashes_raw_input_and_rejects_replay() {
    let (sk, vk) = pinned();
    let key = hex::encode(vk.to_bytes());
    let raw_input = r#"{"command":"git status"}"#;
    let expected_hash = sha256_hex(raw_input.as_bytes());
    assert_eq!(expected_hash.len(), 64);

    // Default deadline must stay strictly under the 10s hook timeout.
    assert!(DEFAULT_DEADLINE < Duration::from_secs(10));

    // Two runs with identical raw input mint distinct nonces and identical local SHA-256.
    let raw_req = RawHookRequest {
        session_id: "sess-replay".into(),
        tool: "Bash".into(),
        cwd: "/srv/work".into(),
        raw_input: raw_input.into(),
    };
    let (code1, minted1, out1) = run_bin_relay(
        &["--mac-pubkey", &key],
        Some(&frame_of(&raw_req)),
        |minted| Some(frame_of(&sign(&sk, minted, Decision::NoOpinion, ""))),
        false,
    );
    assert_eq!(
        (code1, out1["outcome"].as_str()),
        (Some(0), Some("no_decision"))
    );
    assert_eq!(minted1.input_sha256, expected_hash);

    // Replaying the signed no_opinion verdict from run 1 against run 2 MUST fail closed.
    let captured_verdict = sign(&sk, &minted1, Decision::NoOpinion, "");
    let (code2, minted2, out2) = run_bin_relay(
        &["--mac-pubkey", &key],
        Some(&frame_of(&raw_req)),
        |_minted| Some(frame_of(&captured_verdict)),
        false,
    );
    assert_ne!(minted1.nonce, minted2.nonce);
    assert_eq!(minted2.input_sha256, expected_hash);
    assert_eq!((code2, out2["outcome"].as_str()), (Some(2), Some("deny")));
    assert!(out2["reason"].as_str().unwrap_or("").contains("nonce"));

    // Attempting to inject a caller-supplied nonce/input_sha256 frame is rejected.
    let (code_inject, out_inject) =
        run_bin_raw_error(&["--mac-pubkey", &key], &frame_of(&request()));
    assert_eq!(
        (code_inject, out_inject["outcome"].as_str()),
        (Some(2), Some("deny"))
    );
}

#[test]
fn binary_exit_codes_follow_the_outcome() {
    let (sk, vk) = pinned();
    let key = hex::encode(vk.to_bytes());
    let cli_args = [
        "--mac-pubkey",
        &key,
        "--session-id",
        "sess-1",
        "--tool",
        "Bash",
        "--cwd",
        "/srv/work",
        "--raw-input",
        r#"{"command":"ls"}"#,
    ];

    let (code, minted, out) = run_bin_relay(
        &cli_args,
        None,
        |req| Some(frame_of(&sign(&sk, req, Decision::NoOpinion, "why"))),
        false,
    );
    assert_eq!(minted.input_sha256, sha256_hex(br#"{"command":"ls"}"#));
    assert_eq!(
        (code, out["outcome"].as_str()),
        (Some(0), Some("no_decision"))
    );

    let (code, _, out) = run_bin_relay(
        &cli_args,
        None,
        |req| Some(frame_of(&sign(&sk, req, Decision::Ask, "why"))),
        false,
    );
    assert_eq!((code, out["outcome"].as_str()), (Some(3), Some("ask")));

    let (code, _, out) = run_bin_relay(
        &cli_args,
        None,
        |req| Some(frame_of(&sign(&sk, req, Decision::Deny, "why"))),
        false,
    );
    assert_eq!((code, out["outcome"].as_str()), (Some(2), Some("deny")));
}

#[test]
fn binary_denies_on_bad_config_garbage_and_silence() {
    let (_sk, vk) = pinned();
    let key = hex::encode(vk.to_bytes());

    // No key, bad key, unknown flag: all deny with exit 2.
    for args in [vec![], vec!["--mac-pubkey", "zz"], vec!["--bogus"]] {
        let (code, out) = run_bin_raw_error(&args, b"");
        assert_eq!(
            (code, out["outcome"].as_str()),
            (Some(2), Some("deny")),
            "{args:?}"
        );
    }

    // Garbage on stdin.
    let (code, out) = run_bin_raw_error(&["--mac-pubkey", &key], b"not a frame at all");
    assert_eq!((code, out["outcome"].as_str()), (Some(2), Some("deny")));

    // The Mac never answers and the pipe stays open: deadline fires.
    let started = Instant::now();
    let raw_req = RawHookRequest {
        session_id: "sess-1".into(),
        tool: "Bash".into(),
        cwd: "/srv/work".into(),
        raw_input: "{}".into(),
    };
    let (code, _, out) = run_bin_relay(
        &["--mac-pubkey", &key, "--deadline-secs", "1"],
        Some(&frame_of(&raw_req)),
        |_| None,
        true,
    );
    assert_eq!((code, out["outcome"].as_str()), (Some(2), Some("deny")));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn default_deadline_is_strictly_shorter_than_pretooluse_hook_timeouts() {
    let hooks_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("plugins")
        .join("waylode")
        .join("hooks")
        .join("hooks.json");
    let raw = std::fs::read_to_string(&hooks_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", hooks_path.display()));
    let json: serde_json::Value = serde_json::from_str(&raw).expect("valid hooks.json");
    let pre_tool_use = json["hooks"]["PreToolUse"]
        .as_array()
        .expect("hooks.PreToolUse must be an array");
    let mut checked = 0usize;
    for entry in pre_tool_use {
        let hooks = entry["hooks"]
            .as_array()
            .expect("PreToolUse entry must have hooks array");
        for hook in hooks {
            let timeout_secs = hook["timeout"]
                .as_u64()
                .expect("every PreToolUse hook must declare an integer timeout");
            assert!(
                waylode_gate_proxy::DEFAULT_DEADLINE < Duration::from_secs(timeout_secs),
                "DEFAULT_DEADLINE ({:?}) must be strictly less than PreToolUse hook timeout ({timeout_secs}s) for command {:?}",
                waylode_gate_proxy::DEFAULT_DEADLINE,
                hook["command"]
            );
            checked += 1;
        }
    }
    assert!(
        checked >= 2,
        "expected at least 2 PreToolUse hooks in {}, found {checked}",
        hooks_path.display()
    );
}
