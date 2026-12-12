//! Mac-side Ed25519 verdict signer and `ssh <host> waylode-gate-proxy` stdio
//! relay (spec 004, T-22).
//!
//! Keeps local-first execution intact: only tool metadata (`session_id`,
//! `tool`, `cwd`) and the SHA-256 hash of raw tool input cross the SSH pipe.
//! Decisions are delegated to [`super::run_command_gate`], signed with the
//! Mac's Ed25519 key over the canonical `waylode-gate-verdict-v1\0` layout,
//! and verified fail-closed by `waylode-gate-proxy` on the remote host.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

use super::{HookInput, HookOutput, PermissionDecision, PRE_TOOL_USE};

/// Largest accepted wire frame body (matches `waylode_gate_proxy::MAX_FRAME`).
pub const MAX_FRAME: usize = 64 * 1024;
/// Canonical Ed25519 signing domain (matches `waylode_gate_proxy::SIGNING_DOMAIN`).
pub const SIGNING_DOMAIN: &[u8] = b"waylode-gate-verdict-v1\0";
/// Default relay deadline, strictly shorter than the 10 s `PreToolUse` hook timeout.
pub const DEFAULT_RELAY_DEADLINE: Duration = Duration::from_secs(8);

/// Hardened SSH flags for the remote gate relay (no TTY, no agent/X11/port
/// forwarding, strict host-key checking, non-interactive batch mode).
pub const SSH_RELAY_OPTIONS: [&str; 17] = [
    "-T",
    "-o",
    "ClearAllForwardings=yes",
    "-o",
    "ForwardAgent=no",
    "-o",
    "ForwardX11=no",
    "-o",
    "PermitLocalCommand=no",
    "-o",
    "BatchMode=yes",
    "-o",
    "StrictHostKeyChecking=yes",
    "-o",
    "ServerAliveInterval=5",
    "-o",
    "ConnectTimeout=5",
];

/// Wire-compatible raw hook metadata sent to `waylode-gate-proxy` so the proxy
/// mints its own fresh random nonce and computes `input_sha256` locally.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawHookRequest {
    pub session_id: String,
    pub tool: String,
    pub cwd: String,
    #[serde(default)]
    pub raw_input: String,
}

/// Wire-compatible `GateRequest` minted by `waylode-gate-proxy` with a fresh
/// random nonce and local SHA-256 input hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateRequest {
    pub session_id: String,
    pub nonce: String,
    pub tool: String,
    pub cwd: String,
    pub input_sha256: String,
}

/// Mac-side verdict decision (deliberately no `allow` variant).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteGateDecision {
    Deny,
    Ask,
    NoOpinion,
}

impl RemoteGateDecision {
    const fn tag(self) -> u8 {
        match self {
            Self::Deny => 1,
            Self::Ask => 2,
            Self::NoOpinion => 3,
        }
    }
}

/// Mac-signed verdict bound to one `(session_id, nonce, input_sha256)` tuple.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedVerdict {
    pub session_id: String,
    pub nonce: String,
    pub input_sha256: String,
    pub decision: RemoteGateDecision,
    pub reason: String,
    #[serde(default)]
    pub sig: String,
}

fn put_field(out: &mut Vec<u8>, field: &str) {
    let len = u32::try_from(field.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(field.as_bytes());
}

impl SignedVerdict {
    /// Canonical signing bytes matching `waylode_gate_proxy::Verdict::signing_bytes`.
    #[must_use]
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            SIGNING_DOMAIN.len()
                + 17
                + self.session_id.len()
                + self.nonce.len()
                + self.input_sha256.len()
                + self.reason.len(),
        );
        out.extend_from_slice(SIGNING_DOMAIN);
        put_field(&mut out, &self.session_id);
        put_field(&mut out, &self.nonce);
        put_field(&mut out, &self.input_sha256);
        out.push(self.decision.tag());
        put_field(&mut out, &self.reason);
        out
    }
}

/// Verified outcome returned by `waylode-gate-proxy` (no `allow` variant).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RemoteGateOutcome {
    Deny { reason: String },
    Ask { reason: String },
    NoDecision,
}

/// Lowercase hex encoding without adding an extra dependency to `src-tauri`.
fn encode_hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

/// Mac-side Ed25519 verdict signer.
pub struct MacVerdictSigner {
    signing_key: SigningKey,
}

impl MacVerdictSigner {
    /// Generates a fresh ephemeral Ed25519 keypair from OS entropy.
    pub fn generate() -> Result<Self, String> {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|e| format!("failed to generate signing key: {e}"))?;
        Ok(Self {
            signing_key: SigningKey::from_bytes(&seed),
        })
    }

    /// Constructs a signer from a 32-byte Ed25519 secret seed.
    #[must_use]
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            signing_key: SigningKey::from_bytes(&seed),
        }
    }

    /// Returns the pinned verifying (public) key.
    #[must_use]
    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    /// Returns the 64-character lowercase hex public key for `--mac-pubkey`.
    #[must_use]
    pub fn public_key_hex(&self) -> String {
        encode_hex(&self.signing_key.verifying_key().to_bytes())
    }

    /// Signs a verdict bound to `req`'s `(session_id, nonce, input_sha256)`.
    #[must_use]
    pub fn sign_verdict(
        &self,
        req: &GateRequest,
        decision: RemoteGateDecision,
        reason: impl Into<String>,
    ) -> SignedVerdict {
        let mut verdict = SignedVerdict {
            session_id: req.session_id.clone(),
            nonce: req.nonce.clone(),
            input_sha256: req.input_sha256.clone(),
            decision,
            reason: reason.into(),
            sig: String::new(),
        };
        let sig = self.signing_key.sign(&verdict.signing_bytes());
        verdict.sig = encode_hex(&sig.to_bytes());
        verdict
    }
}

/// Translates a [`HookOutput`] from [`super::run_command_gate`] into a signed
/// remote [`SignedVerdict`]. Never emits `allow`: silent or notice-only
/// outputs map to [`RemoteGateDecision::NoOpinion`].
#[must_use]
pub fn verdict_from_hook_output(
    req: &GateRequest,
    output: &HookOutput,
    signer: &MacVerdictSigner,
) -> SignedVerdict {
    if let Some(specific) = &output.hook_specific_output {
        let reason = specific
            .permission_decision_reason
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_owned();
        match specific.permission_decision {
            Some(PermissionDecision::Deny) => {
                let msg = if reason.is_empty() {
                    "denied by Waylode command gate".to_owned()
                } else {
                    reason
                };
                return signer.sign_verdict(req, RemoteGateDecision::Deny, msg);
            }
            Some(PermissionDecision::Ask) => {
                let msg = if reason.is_empty() {
                    "confirmation required by Waylode command gate".to_owned()
                } else {
                    reason
                };
                return signer.sign_verdict(req, RemoteGateDecision::Ask, msg);
            }
            _ => {}
        }
    }
    signer.sign_verdict(req, RemoteGateDecision::NoOpinion, "")
}

/// Evaluates `req` via [`super::run_command_gate`] on the Mac and signs the
/// resulting verdict with `signer`.
#[must_use]
pub fn evaluate_and_sign_request(
    req: &GateRequest,
    command_hint: Option<&str>,
    signer: &MacVerdictSigner,
) -> SignedVerdict {
    let input = HookInput {
        hook_event_name: PRE_TOOL_USE.to_owned(),
        session_id: req.session_id.clone(),
        cwd: req.cwd.clone(),
        tool_name: req.tool.clone(),
        command: command_hint.unwrap_or_default().to_owned(),
        ..Default::default()
    };
    let output = super::run_command_gate(&input);
    verdict_from_hook_output(req, &output, signer)
}

fn fill<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<usize, String> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("I/O error: {e}")),
        }
    }
    Ok(got)
}

/// Reads one length-prefixed JSON frame (compatible with `waylode-gate-proxy`).
pub fn read_frame<R: Read>(r: &mut R) -> Result<Vec<u8>, String> {
    let mut header = [0u8; 4];
    match fill(r, &mut header)? {
        0 => return Err("channel closed before a frame arrived".to_owned()),
        4 => {}
        _ => return Err("truncated frame header".to_owned()),
    }
    let declared = u32::from_be_bytes(header) as usize;
    if declared > MAX_FRAME {
        return Err(format!(
            "oversize frame ({declared} bytes, limit {MAX_FRAME})"
        ));
    }
    let mut body = vec![0u8; declared];
    if fill(r, &mut body)? < declared {
        return Err("truncated frame body".to_owned());
    }
    Ok(body)
}

/// Writes one length-prefixed JSON frame (compatible with `waylode-gate-proxy`).
pub fn write_json_frame<W: Write, T: Serialize>(w: &mut W, value: &T) -> Result<(), String> {
    let body = serde_json::to_vec(value).map_err(|e| format!("JSON encode error: {e}"))?;
    if body.len() > MAX_FRAME {
        return Err(format!(
            "oversize frame ({} bytes, limit {MAX_FRAME})",
            body.len()
        ));
    }
    let len = u32::try_from(body.len()).map_err(|_| "frame too large".to_owned())?;
    w.write_all(&len.to_be_bytes())
        .and_then(|()| w.write_all(&body))
        .and_then(|()| w.flush())
        .map_err(|e| format!("I/O error: {e}"))
}

fn valid_ssh_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && !host.starts_with('-')
        && !host.starts_with('@')
        && !host.ends_with('@')
        && host.matches('@').count() <= 1
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@'))
}

/// Builds the hardened `ssh <host> waylode-gate-proxy` command for the Mac-side
/// stdio gate relay.
pub fn build_ssh_gate_command(
    ssh_program: &str,
    host: &str,
    mac_pubkey_hex: &str,
    deadline: Duration,
) -> Result<Command, String> {
    if !valid_ssh_host(host) {
        return Err(format!("invalid SSH host '{host}' for gate relay"));
    }
    let secs = deadline.as_secs().max(1);
    let remote_cmd =
        format!("waylode-gate-proxy --mac-pubkey '{mac_pubkey_hex}' --deadline-secs {secs}");
    let mut cmd = Command::new(ssh_program);
    cmd.args(SSH_RELAY_OPTIONS);
    cmd.arg("--");
    cmd.arg(host);
    cmd.arg(remote_cmd);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Ok(cmd)
}

/// Executes one fail-closed stdio relay exchange with `waylode-gate-proxy`:
/// 1. Sends `raw` ([`RawHookRequest`]) to the proxy.
/// 2. Reads the proxy-minted [`GateRequest`] (fresh nonce + local SHA-256).
/// 3. Evaluates `evaluate` (typically [`evaluate_and_sign_request`]) to produce
///    a Mac-signed [`SignedVerdict`].
/// 4. Sends the signed verdict back to the proxy.
/// 5. Reads and returns the verified [`RemoteGateOutcome`].
///
/// Any transport error, disconnect, or malformed frame fails closed to `Deny`.
pub fn relay_stdio_streams_with<W, R, F>(
    raw: &RawHookRequest,
    to_proxy: &mut W,
    from_proxy: &mut R,
    evaluate: F,
) -> RemoteGateOutcome
where
    W: Write,
    R: Read,
    F: FnOnce(&GateRequest) -> SignedVerdict,
{
    let deny = |reason: String| RemoteGateOutcome::Deny { reason };
    if let Err(e) = write_json_frame(to_proxy, raw) {
        return deny(format!("SSH gate relay failed to send hook request: {e}"));
    }
    let req_bytes = match read_frame(from_proxy) {
        Ok(b) => b,
        Err(e) => {
            return deny(format!(
                "SSH gate relay lost connection awaiting request: {e}"
            ))
        }
    };
    let minted: GateRequest = match serde_json::from_slice(&req_bytes) {
        Ok(req) => req,
        Err(e) => {
            return deny(format!(
                "SSH gate relay received malformed GateRequest: {e}"
            ))
        }
    };
    let verdict = evaluate(&minted);
    if let Err(e) = write_json_frame(to_proxy, &verdict) {
        return deny(format!("SSH gate relay failed to send signed verdict: {e}"));
    }
    let outcome_bytes = match read_frame(from_proxy) {
        Ok(b) => b,
        Err(e) => {
            return deny(format!(
                "SSH gate relay lost connection awaiting outcome: {e}"
            ))
        }
    };
    match serde_json::from_slice::<RemoteGateOutcome>(&outcome_bytes) {
        Ok(outcome) => outcome,
        Err(e) => deny(format!("SSH gate relay received malformed outcome: {e}")),
    }
}

/// Runs `ssh <host> waylode-gate-proxy` over stdio, delegates the gate decision
/// to [`super::run_command_gate`], signs the verdict with `signer`, and returns
/// the verified [`RemoteGateOutcome`] (failing closed on any error).
pub fn relay_ssh_gate(
    host: &str,
    raw: &RawHookRequest,
    command_hint: Option<&str>,
    signer: &MacVerdictSigner,
    deadline: Duration,
) -> RemoteGateOutcome {
    let mut cmd = match build_ssh_gate_command("ssh", host, &signer.public_key_hex(), deadline) {
        Ok(c) => c,
        Err(e) => return RemoteGateOutcome::Deny { reason: e },
    };
    let (mut child, _registration) = match crate::procguard::spawn(
        &mut cmd,
        "ssh-gate-relay",
        crate::procguard::Ownership::Owned,
    ) {
        Ok(c) => c,
        Err(e) => {
            return RemoteGateOutcome::Deny {
                reason: format!("failed to spawn SSH gate relay for '{host}': {e}"),
            }
        }
    };
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return RemoteGateOutcome::Deny {
            reason: "SSH gate relay stdio pipes unavailable".to_owned(),
        };
    };
    let outcome = relay_stdio_streams_with(raw, &mut stdin, &mut stdout, |minted| {
        evaluate_and_sign_request(minted, command_hint, signer)
    });
    drop(stdin);
    drop(stdout);
    let _ = child.wait();
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signature;
    use std::io::Cursor;

    #[test]
    fn canonical_signing_bytes_and_ed25519_signature_verify_strictly() {
        let signer = MacVerdictSigner::from_seed([7u8; 32]);
        let req = GateRequest {
            session_id: "sess-1".into(),
            nonce: "aa".repeat(32),
            tool: "Bash".into(),
            cwd: "/srv/work".into(),
            input_sha256: "bb".repeat(32),
        };
        let verdict = signer.sign_verdict(&req, RemoteGateDecision::Ask, "needs human");
        assert_eq!(verdict.sig.len(), 128);
        assert!(verdict.signing_bytes().starts_with(SIGNING_DOMAIN));

        // Verify with ed25519_dalek strict verification against the signer's verifying key.
        let mut sig_bytes = [0u8; 64];
        for (i, chunk) in verdict.sig.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            let hi = (chunk[0] as char).to_digit(16).unwrap() as u8;
            let lo = (chunk[1] as char).to_digit(16).unwrap() as u8;
            sig_bytes[i] = (hi << 4) | lo;
        }
        signer
            .verifying_key()
            .verify_strict(&verdict.signing_bytes(), &Signature::from_bytes(&sig_bytes))
            .expect("signature must verify strictly");
    }

    #[test]
    fn verdict_from_hook_output_maps_deny_ask_and_silent_without_allow() {
        let signer = MacVerdictSigner::from_seed([9u8; 32]);
        let req = GateRequest {
            session_id: "sess-2".into(),
            nonce: "11".repeat(32),
            tool: "Bash".into(),
            cwd: "/srv/work".into(),
            input_sha256: "22".repeat(32),
        };

        let deny_out = HookOutput {
            hook_specific_output: Some(super::super::HookSpecificOutput {
                hook_event_name: "PreToolUse".into(),
                permission_decision: Some(PermissionDecision::Deny),
                permission_decision_reason: Some("rm -rf blocked".into()),
                additional_context: None,
            }),
            system_message: None,
        };
        let deny_v = verdict_from_hook_output(&req, &deny_out, &signer);
        assert_eq!(deny_v.decision, RemoteGateDecision::Deny);
        assert_eq!(deny_v.reason, "rm -rf blocked");
        assert!(!deny_v.sig.is_empty());

        let ask_out = HookOutput {
            hook_specific_output: Some(super::super::HookSpecificOutput {
                hook_event_name: "PreToolUse".into(),
                permission_decision: Some(PermissionDecision::Ask),
                permission_decision_reason: Some("confirm push".into()),
                additional_context: None,
            }),
            system_message: None,
        };
        let ask_v = verdict_from_hook_output(&req, &ask_out, &signer);
        assert_eq!(ask_v.decision, RemoteGateDecision::Ask);
        assert_eq!(ask_v.reason, "confirm push");

        let silent_v = verdict_from_hook_output(&req, &HookOutput::silent(), &signer);
        assert_eq!(silent_v.decision, RemoteGateDecision::NoOpinion);
        assert_eq!(silent_v.reason, "");
    }

    #[test]
    fn relay_stdio_streams_roundtrips_and_fails_closed_on_disconnect() {
        let signer = MacVerdictSigner::from_seed([13u8; 32]);
        let raw = RawHookRequest {
            session_id: "sess-3".into(),
            tool: "Bash".into(),
            cwd: "/srv/work".into(),
            raw_input: r#"{"command":"git status"}"#.into(),
        };
        let minted = GateRequest {
            session_id: raw.session_id.clone(),
            nonce: "33".repeat(32),
            tool: raw.tool.clone(),
            cwd: raw.cwd.clone(),
            input_sha256: "44".repeat(32),
        };

        // Simulate proxy stdout: frame 1 = GateRequest, frame 2 = Outcome.
        let mut from_proxy = Vec::new();
        write_json_frame(&mut from_proxy, &minted).unwrap();
        write_json_frame(&mut from_proxy, &RemoteGateOutcome::NoDecision).unwrap();
        let mut to_proxy = Vec::new();

        let outcome =
            relay_stdio_streams_with(&raw, &mut to_proxy, &mut Cursor::new(from_proxy), |req| {
                signer.sign_verdict(req, RemoteGateDecision::NoOpinion, "")
            });
        assert_eq!(outcome, RemoteGateOutcome::NoDecision);

        // Verify Mac sent RawHookRequest then SignedVerdict to proxy stdin.
        let mut sent = Cursor::new(to_proxy);
        let sent_raw: RawHookRequest =
            serde_json::from_slice(&read_frame(&mut sent).unwrap()).unwrap();
        assert_eq!(sent_raw, raw);
        let sent_verdict: SignedVerdict =
            serde_json::from_slice(&read_frame(&mut sent).unwrap()).unwrap();
        assert_eq!(sent_verdict.nonce, minted.nonce);
        assert_eq!(sent_verdict.decision, RemoteGateDecision::NoOpinion);

        // Disconnected proxy (empty stream) must fail closed to Deny.
        let disconnected =
            relay_stdio_streams_with(&raw, &mut Vec::new(), &mut Cursor::new(Vec::new()), |req| {
                signer.sign_verdict(req, RemoteGateDecision::NoOpinion, "")
            });
        assert!(matches!(disconnected, RemoteGateOutcome::Deny { .. }));
    }

    #[test]
    fn build_ssh_gate_command_hardens_ssh_and_validates_host() {
        let signer = MacVerdictSigner::from_seed([5u8; 32]);
        let pubkey = signer.public_key_hex();
        assert!(build_ssh_gate_command(
            "ssh",
            "-oProxyCommand=bad",
            &pubkey,
            DEFAULT_RELAY_DEADLINE
        )
        .is_err());
        assert!(build_ssh_gate_command("ssh", "", &pubkey, DEFAULT_RELAY_DEADLINE).is_err());

        let cmd = build_ssh_gate_command("ssh", "devbox", &pubkey, DEFAULT_RELAY_DEADLINE).unwrap();
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "BatchMode=yes"));
        assert!(args.iter().any(|a| a == "ForwardAgent=no"));
        assert!(args.iter().any(|a| a == "StrictHostKeyChecking=yes"));
        assert!(args.iter().any(|a| a == "devbox"));
        let remote = args.last().unwrap();
        assert!(remote.contains("waylode-gate-proxy"));
        assert!(remote.contains(&pubkey));
        assert!(remote.contains("--deadline-secs 8"));
    }
}
