// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared fixtures for the `waylode-protocol` fuzz targets.
//!
//! Every key is a fixed test value, so a crash reproduces from the input file
//! alone. The fixtures are built once per process and never touch the network,
//! the filesystem or a keychain.

use std::sync::OnceLock;

use p256::ecdsa::SigningKey as P256SigningKey;
use serde_json::json;
use waylode_protocol::canonical::input_sha256_hex;
use waylode_protocol::crypto::{
    ed25519_public_from_secret, issue_device_certificate, issue_revocation_list,
    sign_approval_decision_software, sign_steering_confirm_software, x25519_public_from_secret,
    NoiseHandshake, TunnelSession,
};
use waylode_protocol::wire::{
    ApprovalDecisionKind, DeviceCertificate, DeviceKind, SignedApprovalDecision,
    SignedRevocationList, SignedSteeringConfirm,
};

/// Unix seconds every verifier is run at.
pub const NOW: i64 = 1_800_000_000;
/// Stream id bound into the Noise prologue.
pub const STREAM_ID: &str = "dev_host_01:42";
/// Host epoch bound into the Noise prologue.
pub const HOST_EPOCH: u64 = 42;
/// Seed of the account identity key.
pub const IDENTITY_SEED: [u8; 32] = [0x11; 32];
/// Seed of the host device's Ed25519 key.
pub const HOST_ED_SEED: [u8; 32] = [0x22; 32];
/// The host's static X25519 secret (the responder under test).
pub const HOST_X_SECRET: [u8; 32] = [0x33; 32];
/// Seed of the mobile device's Ed25519 key.
pub const MOBILE_ED_SEED: [u8; 32] = [0x44; 32];
/// The mobile device's static X25519 secret (the initiator peer).
pub const MOBILE_X_SECRET: [u8; 32] = [0x55; 32];
const MOBILE_P256_SECRET: [u8; 32] = [0x66; 32];

/// A fixed, genuine set of signed documents the verify targets mutate.
pub struct Fixture {
    /// Account identity public key pinned by every verifier.
    pub identity_pub: [u8; 32],
    /// Host static X25519 public key.
    pub host_x_pub: [u8; 32],
    /// Mobile static X25519 public key.
    pub mobile_x_pub: [u8; 32],
    /// Mobile device certificate (carries the P-256 approval key).
    pub cert: DeviceCertificate,
    /// Signed revocation list.
    pub revocations: SignedRevocationList,
    /// Signed approval decision for [`Fixture::input_sha256`].
    pub decision: SignedApprovalDecision,
    /// Hash of the approved tool invocation.
    pub input_sha256: String,
    /// Signed steering confirmation for [`Fixture::steering_text`].
    pub steering: SignedSteeringConfirm,
    /// The steering text that was signed.
    pub steering_text: &'static str,
}

impl Fixture {
    /// JSON text of [`Fixture::cert`].
    pub fn cert_json(&self) -> Vec<u8> {
        serde_json::to_vec(&self.cert).expect("cert serializes")
    }
    /// JSON text of [`Fixture::revocations`].
    pub fn revocations_json(&self) -> Vec<u8> {
        serde_json::to_vec(&self.revocations).expect("revocations serialize")
    }
    /// JSON text of [`Fixture::decision`].
    pub fn decision_json(&self) -> Vec<u8> {
        serde_json::to_vec(&self.decision).expect("decision serializes")
    }
    /// JSON text of [`Fixture::steering`].
    pub fn steering_json(&self) -> Vec<u8> {
        serde_json::to_vec(&self.steering).expect("steering serializes")
    }
}

/// The process-wide fixture.
pub fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(build)
}

fn build() -> Fixture {
    let p256_pub = P256SigningKey::from_bytes((&MOBILE_P256_SECRET).into())
        .expect("valid p256 test scalar")
        .verifying_key()
        .to_sec1_point(true)
        .as_bytes()
        .to_vec();
    let mobile_x_pub = x25519_public_from_secret(&MOBILE_X_SECRET);
    let cert = issue_device_certificate(
        &IDENTITY_SEED,
        "dev_mobile_01",
        DeviceKind::Mobile,
        "iPhone",
        &ed25519_public_from_secret(&MOBILE_ED_SEED),
        &mobile_x_pub,
        Some(&p256_pub),
        NOW - 60,
        NOW + 14 * 86_400,
    )
    .expect("mobile cert");
    let revocations = issue_revocation_list(&IDENTITY_SEED, 1, NOW - 30, NOW + 3600, vec![])
        .expect("revocation list");
    let input_sha256 =
        input_sha256_hex("Bash", &json!({"command": "ls"}), "/repo").expect("input digest");
    let decision = sign_approval_decision_software(
        &MOBILE_P256_SECRET,
        "dev_mobile_01",
        "dev_host_01",
        "tkt_1",
        &input_sha256,
        ApprovalDecisionKind::AllowOnce,
        "nonce_1",
        NOW - 5,
        NOW + 120,
    )
    .expect("signed decision");
    let steering_text = "please run the tests";
    let steering = sign_steering_confirm_software(
        &MOBILE_P256_SECRET,
        "dev_mobile_01",
        "dev_host_01",
        "session_1",
        "req_1",
        "route_1",
        steering_text,
        "nonce_2",
        NOW - 5,
        NOW + 120,
    )
    .expect("signed steering");
    Fixture {
        identity_pub: ed25519_public_from_secret(&IDENTITY_SEED),
        host_x_pub: x25519_public_from_secret(&HOST_X_SECRET),
        mobile_x_pub,
        cert,
        revocations,
        decision,
        input_sha256,
        steering,
        steering_text,
    }
}

/// A fresh Noise IK responder (the host) pinned to the mobile device's key.
pub fn responder() -> NoiseHandshake {
    NoiseHandshake::new_responder_pinned(
        &HOST_X_SECRET,
        &fixture().mobile_x_pub,
        STREAM_ID,
        HOST_EPOCH,
    )
    .expect("responder")
}

/// A fresh Noise IK initiator (the mobile peer) pinned to the host's key.
pub fn initiator() -> NoiseHandshake {
    NoiseHandshake::new_initiator_pinned(
        &MOBILE_X_SECRET,
        &fixture().host_x_pub,
        STREAM_ID,
        HOST_EPOCH,
    )
    .expect("initiator")
}

/// A genuine first handshake message, produced once per process.
pub fn genuine_msg1() -> &'static [u8] {
    static MSG1: OnceLock<Vec<u8>> = OnceLock::new();
    MSG1.get_or_init(|| initiator().write_message(&[]).expect("msg1"))
}

/// A completed handshake: `(initiator_session, responder_session)`.
pub fn established() -> (TunnelSession, TunnelSession) {
    let mut i = initiator();
    let mut r = responder();
    let m1 = i.write_message(&[]).expect("msg1");
    r.read_message(&m1).expect("read msg1");
    let m2 = r.write_message(&[]).expect("msg2");
    i.read_message(&m2).expect("read msg2");
    (
        i.into_transport().expect("initiator transport"),
        r.into_transport().expect("responder transport"),
    )
}

/// Applies fuzzer-chosen edits to a genuine document: each three-byte group is
/// `(position, position, xor)`, and a trailing odd byte truncates the result.
/// The fuzzer thereby explores near-valid signed documents that a raw byte
/// stream would almost never produce.
pub fn patch(genuine: &[u8], edits: &[u8]) -> Vec<u8> {
    let mut out = genuine.to_vec();
    if out.is_empty() {
        return out;
    }
    for e in edits.as_chunks::<3>().0.iter().take(16) {
        let at = usize::from(u16::from_le_bytes([e[0], e[1]])) % out.len();
        out[at] ^= e[2];
    }
    if edits.len() % 3 == 1 {
        let keep = usize::from(edits[edits.len() - 1]) % (out.len() + 1);
        out.truncate(keep);
    }
    out
}

/// Splits `data` on NUL into at most `n` lossy-UTF-8 strings (missing ones are empty).
pub fn fields(data: &[u8], n: usize) -> Vec<String> {
    let mut parts: Vec<String> = data
        .splitn(n, |b| *b == 0)
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    parts.resize(n, String::new());
    parts
}
