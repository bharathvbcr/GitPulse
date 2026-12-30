// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Single-use Ed25519 approval tickets for human-confirmed pull request writes.
//!
//! Wire format, `compute_plan_digest`, and `canonical_signing_message` mirror
//! `DevCouncil/backend/go_orchestrator/policy/approval_ticket.go` byte-for-byte
//! so tickets signed by the desktop Waylode app verify cleanly in `manvi serve`.
//!
//! Security boundary:
//! - Only the desktop app makes the Ed25519 signing key and signs with it. The
//!   key is a file in the app's config folder with owner-only permissions
//!   (`0o600` on Unix). Waylode's sandbox keeps that folder from the agents it
//!   confines. Any other program running as the same user can read the file, so
//!   a ticket is not proof against an agent that runs without the sandbox.
//! - Only the 32-byte public key is passed to `manvi serve`, via
//!   `--approval-public-key`, and only by a process that has a use for tickets.
//! - Waylode checks no ticket itself. The signature, the expiry and the single
//!   use are Manvi's to check, so a Manvi without the key admits none.
//! - No ticket is signed or sent unless the pinned serve contract declares one
//!   ([`super::protocol::CONTRACT_TAKES_TICKETS`]). The copy of the contract in
//!   `packages/shared-contracts` has to be the running Manvi's: when the two
//!   digests differ, every command is refused.
//!
//! What a ticket names is the repository, the pull request, the action, the head
//! commit, the merge method and whether the branch goes. It does not name the
//! exact command line: a title, a body or a close comment is not covered.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Shared approval ticket schema version (matches `policy.ApprovalTicketVersion`).
pub const APPROVAL_TICKET_VERSION: i32 = 1;

/// Default short lifetime for human-confirmed desktop PR write tickets.
pub const DEFAULT_DESKTOP_TICKET_TTL: Duration = Duration::from_secs(300);

/// Default `issued_by` identity for desktop-confirmed actions.
pub const DESKTOP_ISSUER: &str = "human:waylode-desktop";

/// One pinned PR mutation inside an approval ticket or bulk plan.
/// Mirrors `policy.BulkPlanItem` in DevCouncil.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkPlanItem {
    pub number: u64,
    pub action: String, // "create" | "review" | "api_mutation" | "merge" | "close"
    pub head_oid: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub method: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delete_branch: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
}

/// Shared v1 signed, single-use human approval ticket authorizing remote PR
/// mutations bound to an exact plan SHA-256 digest.
/// Mirrors `policy.ApprovalTicket` in DevCouncil.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalTicket {
    pub version: i32,
    pub ticket_id: String,
    pub nonce: String,
    pub repo: String,
    pub plan_digest: String,
    pub items: Vec<BulkPlanItem>,
    pub issued_at: String,
    pub expires_at: String,
    pub issued_by: String,
    pub key_id: String,
    pub signature: String,
}

/// Canonical 16-hex-char fingerprint of an Ed25519 public key.
/// Mirrors `policy.KeyIDForPublicKey`.
pub fn key_id_for_public_key(pub_bytes: &[u8; 32]) -> String {
    let digest = Sha256::digest(pub_bytes);
    hex_encode(&digest[..8])
}

/// Returns true iff `s` is a 40- or 64-character ASCII hex Git object ID.
/// Mirrors `isHexOID` in DevCouncil.
pub fn is_hex_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Computes the canonical SHA-256 hex digest over a repository slug and ordered
/// list of `BulkPlanItem` mutations. Produces the identical byte sequence as
/// `policy.ComputePlanDigest` in Go.
pub fn compute_plan_digest(repo: &str, items: &[BulkPlanItem]) -> Result<String, String> {
    let repo = repo.trim();
    if repo.is_empty() {
        return Err("approval plan requires a non-empty repo slug".to_string());
    }
    if items.is_empty() {
        return Err("approval plan requires at least one item".to_string());
    }
    let mut buf = String::new();
    buf.push_str("v1\n");
    buf.push_str("repo=");
    buf.push_str(repo);
    buf.push('\n');

    for (i, item) in items.iter().enumerate() {
        let action = item.action.trim().to_ascii_lowercase();
        match action.as_str() {
            "create" | "review" | "api_mutation" | "merge" | "close" => {}
            _ => {
                return Err(format!(
                    "approval plan item {i} has unsupported action {:?}",
                    item.action
                ));
            }
        }
        if action == "create" {
            if item.number != 0 {
                return Err(format!(
                    "approval plan item {i} (create) must have PR number 0, got {}",
                    item.number
                ));
            }
        } else if item.number == 0 {
            return Err(format!("approval plan item {i} has invalid PR number 0"));
        }

        let head_oid = item.head_oid.trim().to_ascii_lowercase();
        if action == "merge" || action == "close" {
            if !is_hex_oid(&head_oid) {
                return Err(format!(
                    "approval plan item {i} (#{}) has invalid head_oid {:?}",
                    item.number, item.head_oid
                ));
            }
        } else if !head_oid.is_empty() && !is_hex_oid(&head_oid) {
            return Err(format!(
                "approval plan item {i} (#{}) has invalid head_oid {:?}",
                item.number, item.head_oid
            ));
        }

        let method = if action == "merge" {
            let m = item.method.trim().to_ascii_lowercase();
            let m = if m.is_empty() { "merge".to_string() } else { m };
            if !matches!(m.as_str(), "merge" | "squash" | "rebase") {
                return Err(format!(
                    "approval plan item {i} (#{}) has invalid merge method {:?}",
                    item.number, item.method
                ));
            }
            m
        } else {
            String::new()
        };

        let del_str = if item.delete_branch { "true" } else { "false" };
        let _ = writeln!(
            buf,
            "item={}:{}:{}:{}:{}",
            item.number, action, head_oid, method, del_str
        );
    }

    let digest = Sha256::digest(buf.as_bytes());
    Ok(hex_encode(&digest))
}

impl ApprovalTicket {
    /// Returns the exact byte sequence signed by Ed25519.
    /// Mirrors `(*policy.ApprovalTicket).CanonicalSigningMessage` in Go.
    pub fn canonical_signing_message(&self) -> Vec<u8> {
        let mut buf = String::new();
        buf.push_str("waylode-approval-ticket-v1\n");
        let _ = writeln!(buf, "version={}", self.version);
        let _ = writeln!(buf, "ticket_id={}", self.ticket_id);
        let _ = writeln!(buf, "nonce={}", self.nonce);
        let _ = writeln!(buf, "repo={}", self.repo);
        let _ = writeln!(buf, "plan_digest={}", self.plan_digest);
        let _ = writeln!(buf, "issued_at={}", self.issued_at);
        let _ = writeln!(buf, "expires_at={}", self.expires_at);
        let _ = writeln!(buf, "issued_by={}", self.issued_by);
        let _ = writeln!(buf, "key_id={}", self.key_id);
        buf.into_bytes()
    }
}

/// Constructs and signs a v1 `ApprovalTicket` using `signing_key`.
pub fn sign_approval_ticket(
    signing_key: &SigningKey,
    repo: &str,
    items: Vec<BulkPlanItem>,
    issued_by: &str,
    now: SystemTime,
    ttl: Duration,
) -> Result<ApprovalTicket, String> {
    if ttl.is_zero() {
        return Err("ticket TTL must be positive".to_string());
    }
    let issued_by = issued_by.trim();
    if issued_by.is_empty() {
        return Err("issued_by is required".to_string());
    }
    // Both are written on lines of their own in what is signed.
    if repo
        .trim()
        .chars()
        .chain(issued_by.chars())
        .any(char::is_control)
    {
        return Err("a ticket's repository and issuer must be plain text on one line".to_string());
    }
    let digest = compute_plan_digest(repo, &items)?;
    let mut nonce_bytes = [0u8; 16];
    getrandom::fill(&mut nonce_bytes).map_err(|e| format!("generate ticket nonce: {e}"))?;
    let mut id_bytes = [0u8; 8];
    getrandom::fill(&mut id_bytes).map_err(|e| format!("generate ticket id: {e}"))?;

    let now_secs = now
        .duration_since(UNIX_EPOCH)
        .map_err(|e| format!("system clock before UNIX epoch: {e}"))?
        .as_secs();
    let exp_secs = now_secs.saturating_add(ttl.as_secs().max(1));

    let pub_bytes = signing_key.verifying_key().to_bytes();
    let mut ticket = ApprovalTicket {
        version: APPROVAL_TICKET_VERSION,
        ticket_id: format!("tkt_{}", hex_encode(&id_bytes)),
        nonce: hex_encode(&nonce_bytes),
        repo: repo.trim().to_string(),
        plan_digest: digest,
        items,
        issued_at: format_rfc3339_utc(now_secs),
        expires_at: format_rfc3339_utc(exp_secs),
        issued_by: issued_by.to_string(),
        key_id: key_id_for_public_key(&pub_bytes),
        signature: String::new(),
    };
    let sig = signing_key.sign(&ticket.canonical_signing_message());
    ticket.signature = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
    Ok(ticket)
}

/// Signs a short-lived single-use approval ticket using the desktop-scoped
/// Ed25519 keypair. Only desktop-confirmed routes (`AppAction`) may call this.
/// `None` when the pinned contract has no tickets.
#[cfg(feature = "gui")]
pub(crate) fn mint_desktop_ticket(
    _app: crate::commands::AppAction,
    repo: &str,
    items: Vec<BulkPlanItem>,
    issued_by: Option<&str>,
) -> Result<Option<ApprovalTicket>, String> {
    if !super::protocol::CONTRACT_TAKES_TICKETS {
        return Ok(None);
    }
    let key = desktop_signing_key()?;
    let issuer = issued_by
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DESKTOP_ISSUER);
    sign_approval_ticket(
        key,
        repo,
        items,
        issuer,
        SystemTime::now(),
        DEFAULT_DESKTOP_TICKET_TTL,
    )
    .map(Some)
}

static FORWARDS_TICKETS: AtomicBool = AtomicBool::new(false);

/// Says that this process passes on tickets its callers hand it, which only the
/// MCP server does. Without this, and outside the app, Manvi is started without
/// a key and so admits no ticket.
pub fn declare_ticket_forwarder() {
    FORWARDS_TICKETS.store(true, Ordering::SeqCst);
}

/// The base64 public key this process gives `manvi serve`, or `None` when it has
/// no use for one. The app makes the key pair if there is none; the MCP server
/// uses only a pair the app already made. A hook has no use for one.
pub(crate) fn public_key_for_manvi() -> Option<String> {
    if !super::protocol::CONTRACT_TAKES_TICKETS {
        return None;
    }
    let key = if super::claude_key::is_desktop_app() {
        #[cfg(feature = "gui")]
        let made = desktop_signing_key().cloned();
        #[cfg(not(feature = "gui"))]
        let made = Err("only the desktop app signs tickets".to_string());
        made
    } else if FORWARDS_TICKETS.load(Ordering::SeqCst) {
        match default_desktop_key_path() {
            Ok(path) if !path.exists() => return None,
            path => path.and_then(|path| read_signing_key(&path)),
        }
    } else {
        return None;
    };
    match key {
        Ok(key) => Some(public_key_base64(&key)),
        Err(why) => {
            log::warn!(target: "harness", "Manvi is started without the approval key: {why}");
            None
        }
    }
}

fn public_key_base64(key: &SigningKey) -> String {
    base64::engine::general_purpose::STANDARD.encode(key.verifying_key().to_bytes())
}

/// The app's key, read or made once. A failure is not remembered.
#[cfg(feature = "gui")]
fn desktop_signing_key() -> Result<&'static SigningKey, String> {
    static DESKTOP_KEY: OnceLock<SigningKey> = OnceLock::new();
    if let Some(key) = DESKTOP_KEY.get() {
        return Ok(key);
    }
    let key = load_or_create_signing_key(&default_desktop_key_path()?)?;
    Ok(DESKTOP_KEY.get_or_init(|| key))
}

fn read_signing_key(path: &Path) -> Result<SigningKey, String> {
    enforce_owner_only_permissions(path)?;
    let raw =
        fs::read_to_string(path).map_err(|e| format!("read desktop approval signing key: {e}"))?;
    Ok(SigningKey::from_bytes(&decode_seed_hex(raw.trim())?))
}

fn default_desktop_key_path() -> Result<PathBuf, String> {
    let base = crate::path_layout::config_dir().ok_or_else(|| {
        "could not determine desktop config directory for approval key".to_string()
    })?;
    Ok(base.join("keys").join("pr_approval_ed25519.key"))
}

/// Loads an existing 32-byte Ed25519 signing key from `path` or generates and
/// persists a fresh one with owner-only file permissions (`0o600` on Unix).
pub(crate) fn load_or_create_signing_key(path: &Path) -> Result<SigningKey, String> {
    if path.exists() {
        return read_signing_key(path);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create desktop approval key dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| format!("generate Ed25519 signing seed: {e}"))?;
    let key = SigningKey::from_bytes(&seed);
    let encoded = format!("{}\n", hex_encode(&seed));

    // Written whole under a name of its own, then linked to the real one, which
    // fails if there is a key already. So nobody can read half a key, and a key
    // that is there is never replaced.
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).map_err(|e| format!("name the new approval key file: {e}"))?;
    let staged = path.with_extension(format!("{}.new", hex_encode(&suffix)));
    crate::engine::agent_bus::write_durable_atomic_0600(&staged, encoded.as_bytes())
        .map_err(|e| format!("write desktop approval signing key: {e}"))?;
    let linked = fs::hard_link(&staged, path);
    if let Err(e) = fs::remove_file(&staged) {
        log::warn!(target: "harness", "a copy of the approval key was left at {}: {e}", staged.display());
    }
    match linked {
        Ok(()) => {
            enforce_owner_only_permissions(path)?;
            Ok(key)
        }
        // Somebody else made the key first.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_signing_key(path),
        Err(e) => Err(format!("create desktop approval signing key: {e}")),
    }
}

fn enforce_owner_only_permissions(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let meta =
            fs::metadata(path).map_err(|e| format!("stat desktop approval signing key: {e}"))?;
        if meta.permissions().mode() & 0o077 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("tighten desktop approval signing key permissions: {e}"))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn decode_seed_hex(s: &str) -> Result<[u8; 32], String> {
    if s.len() != 64 {
        return Err("desktop approval signing key must be 64 hex characters".to_string());
    }
    let mut out = [0u8; 32];
    for (byte, [hi, lo]) in out.iter_mut().zip(s.as_bytes().as_chunks::<2>().0) {
        *byte = (hex_nibble(*hi)? << 4) | hex_nibble(*lo)?;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("desktop approval signing key contains non-hex characters".to_string()),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Formats a UTC Unix timestamp (seconds since 1970-01-01T00:00:00Z) as RFC3339.
fn format_rfc3339_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    // Civil-from-days algorithm (Howard Hinnant).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, Verifier as _};

    #[test]
    fn cross_language_parity_matches_go_golden_vectors() {
        let repo = "acme/gitpulse";
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let other_oid = "fedcba9876543210fedcba9876543210fedcba98";
        let items = vec![
            BulkPlanItem {
                number: 0,
                action: "create".into(),
                head_oid: String::new(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            },
            BulkPlanItem {
                number: 7,
                action: "review".into(),
                head_oid: String::new(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            },
            BulkPlanItem {
                number: 7,
                action: "api_mutation".into(),
                head_oid: oid.into(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            },
            BulkPlanItem {
                number: 42,
                action: "merge".into(),
                head_oid: oid.into(),
                method: "squash".into(),
                delete_branch: true,
                comment: String::new(),
            },
            BulkPlanItem {
                number: 43,
                action: "close".into(),
                head_oid: other_oid.into(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            },
        ];

        let digest = compute_plan_digest(repo, &items).expect("compute_plan_digest");
        // Must match DevCouncil/backend/go_orchestrator/policy/command_remote_pr_test.go
        // TestApprovalTicketGoldenParityVectors byte-for-byte.
        assert_eq!(
            digest,
            "2756d572654802f68690a5891386de1b327a8e4c53b4df1b3cba74952d3a4da3"
        );

        let ticket = ApprovalTicket {
            version: APPROVAL_TICKET_VERSION,
            ticket_id: "tkt_0102030405060708".into(),
            nonce: "00112233445566778899aabbccddeeff".into(),
            repo: repo.into(),
            plan_digest: digest.clone(),
            items,
            issued_at: "2026-12-27T12:00:00Z".into(),
            expires_at: "2026-12-27T12:05:00Z".into(),
            issued_by: DESKTOP_ISSUER.into(),
            key_id: "0123456789abcdef".into(),
            signature: String::new(),
        };
        let want_msg = format!(
            "waylode-approval-ticket-v1\n\
version=1\n\
ticket_id=tkt_0102030405060708\n\
nonce=00112233445566778899aabbccddeeff\n\
repo=acme/gitpulse\n\
plan_digest={digest}\n\
issued_at=2026-12-27T12:00:00Z\n\
expires_at=2026-12-27T12:05:00Z\n\
issued_by=human:waylode-desktop\n\
key_id=0123456789abcdef\n"
        );
        assert_eq!(
            String::from_utf8(ticket.canonical_signing_message()).unwrap(),
            want_msg
        );
    }

    #[test]
    fn sign_and_verify_ed25519_ticket_and_owner_only_key_permissions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key_path = dir.path().join("keys").join("pr_approval_ed25519.key");
        let key1 = load_or_create_signing_key(&key_path).expect("create key");
        let key2 = load_or_create_signing_key(&key_path).expect("reload key");
        assert_eq!(key1.to_bytes(), key2.to_bytes());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o600,
                "private key must have owner-only 0o600 permissions"
            );
        }

        let ticket = sign_approval_ticket(
            &key1,
            "acme/gitpulse",
            vec![BulkPlanItem {
                number: 42,
                action: "merge".into(),
                head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
                method: "squash".into(),
                delete_branch: false,
                comment: String::new(),
            }],
            DESKTOP_ISSUER,
            SystemTime::now(),
            DEFAULT_DESKTOP_TICKET_TTL,
        )
        .expect("sign ticket");

        let sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(&ticket.signature)
            .expect("decode sig");
        let sig = Signature::from_slice(&sig_bytes).expect("signature");
        key1.verifying_key()
            .verify(&ticket.canonical_signing_message(), &sig)
            .expect("verify Ed25519 signature");
    }

    /// The app and the MCP server can start together. Whoever comes second must
    /// find a whole key, not a file that is still being written.
    #[test]
    fn callers_that_make_the_key_at_once_all_get_the_same_one() {
        for round in 0..200 {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("pr_approval_ed25519.key");
            let start = std::sync::Barrier::new(8);
            let keys: Vec<_> = std::thread::scope(|scope| {
                let callers: Vec<_> = (0..8)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            load_or_create_signing_key(&path).map(|key| key.to_bytes())
                        })
                    })
                    .collect();
                callers.into_iter().map(|c| c.join().unwrap()).collect()
            });
            let saved = read_signing_key(&path).expect("saved key").to_bytes();
            for key in keys {
                assert_eq!(key, Ok(saved), "round {round}");
            }
            let left: Vec<_> = fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert_eq!(left, ["pr_approval_ed25519.key"], "round {round}");
        }
    }

    #[test]
    fn a_line_break_cannot_add_a_line_to_what_is_signed() {
        let item = BulkPlanItem {
            number: 0,
            action: "create".into(),
            head_oid: String::new(),
            method: String::new(),
            delete_branch: false,
            comment: String::new(),
        };
        let sign = |repo: &str, issued_by: &str| {
            sign_approval_ticket(
                &SigningKey::from_bytes(&[3u8; 32]),
                repo,
                vec![item.clone()],
                issued_by,
                SystemTime::now(),
                DEFAULT_DESKTOP_TICKET_TTL,
            )
        };
        assert!(sign("acme/gitpulse", "human:someone").is_ok());
        assert!(sign("acme/gitpulse", "human:someone\nkey_id=0").is_err());
        assert!(sign("acme/gitpulse\nitem=1:merge", "human:someone").is_err());
    }

    #[test]
    fn a_process_that_neither_signs_nor_forwards_gives_manvi_no_key() {
        assert_eq!(public_key_for_manvi(), None);
    }

    #[test]
    fn compute_plan_digest_enforces_head_oid_on_merge_and_close() {
        assert!(compute_plan_digest(
            "acme/gitpulse",
            &[BulkPlanItem {
                number: 42,
                action: "merge".into(),
                head_oid: String::new(),
                method: "squash".into(),
                delete_branch: false,
                comment: String::new(),
            }]
        )
        .is_err());

        assert!(compute_plan_digest(
            "acme/gitpulse",
            &[BulkPlanItem {
                number: 43,
                action: "close".into(),
                head_oid: String::new(),
                method: String::new(),
                delete_branch: false,
                comment: String::new(),
            }]
        )
        .is_err());
    }

    #[test]
    #[ignore = "needs WAYLODE_TEST_MANVI_BIN=/path/to/a manvi that takes approval tickets"]
    fn rust_signed_tickets_verify_end_to_end_against_manvi_serve_binary() {
        let manvi_bin = std::env::var("WAYLODE_TEST_MANVI_BIN").expect("WAYLODE_TEST_MANVI_BIN");
        use crate::procguard::LockedSpawn as _;
        use std::io::{BufRead as _, BufReader, Write as _};
        use std::process::{Command, Stdio};

        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo_dir = dir.path().join("repo");
        fs::create_dir_all(&repo_dir).expect("mkdir repo");
        let state_dir = dir.path().join("state");
        fs::create_dir_all(&state_dir).expect("mkdir state");

        let key = load_or_create_signing_key(&dir.path().join("desktop.key")).expect("key");
        let pub_b64 =
            base64::engine::general_purpose::STANDARD.encode(key.verifying_key().to_bytes());

        let mut child = Command::new(&manvi_bin)
            .args([
                "serve",
                "--posture",
                "host",
                "--approval-public-key",
                &pub_b64,
            ])
            .current_dir(dir.path())
            .env("MANVI_HARNESS_INIT_ENABLED", "false")
            .env("MANVI_STATE_DIR", &state_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_locked()
            .expect("spawn manvi serve");

        let mut stdin = child.stdin.take().expect("stdin");
        let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut req_id = 0u64;
        let mut call = |op: &str, params: serde_json::Value| -> serde_json::Value {
            req_id += 1;
            let frame = serde_json::json!({
                "id": format!("req-{req_id}"),
                "op": op,
                "params": params,
            });
            writeln!(stdin, "{frame}").expect("write frame");
            stdin.flush().expect("flush");
            let mut line = String::new();
            stdout.read_line(&mut line).expect("read response");
            serde_json::from_str(&line).expect("parse response json")
        };

        let hello = call("hello", serde_json::json!({ "protocol": 1 }));
        assert_eq!(hello["ok"], true, "hello failed: {hello}");
        assert_eq!(
            hello["result"]["contract_digest"].as_str(),
            Some(crate::harness::protocol::COMPILED_CONTRACT_DIGEST),
            "compiled contract digest must match manvi serve binary"
        );

        let head_a = "0123456789abcdef0123456789abcdef01234567";
        let head_b = "fedcba9876543210fedcba9876543210fedcba98";
        let repo_root = repo_dir.to_string_lossy().to_string();

        // 1. All 5 PR write shapes admitted with Rust-signed tickets.
        let cases = [
            (
                "create",
                "gh pr create --title 'Fix' --body 'Body' --base main --head feat -R acme/gitpulse",
                vec![BulkPlanItem {
                    number: 0,
                    action: "create".into(),
                    head_oid: String::new(),
                    method: String::new(),
                    delete_branch: false,
                    comment: String::new(),
                }],
            ),
            (
                "review",
                "gh pr review 42 --approve --body 'LGTM' -R acme/gitpulse",
                vec![BulkPlanItem {
                    number: 42,
                    action: "review".into(),
                    head_oid: head_a.into(),
                    method: String::new(),
                    delete_branch: false,
                    comment: String::new(),
                }],
            ),
            (
                "api_mutation",
                "gh api --method POST repos/acme/gitpulse/pulls/42/reviews --input -",
                vec![BulkPlanItem {
                    number: 42,
                    action: "api_mutation".into(),
                    head_oid: head_a.into(),
                    method: String::new(),
                    delete_branch: false,
                    comment: String::new(),
                }],
            ),
            (
                "merge",
                "gh pr merge 42 --squash --match-head-commit 0123456789abcdef0123456789abcdef01234567 -R acme/gitpulse",
                vec![BulkPlanItem {
                    number: 42,
                    action: "merge".into(),
                    head_oid: head_a.into(),
                    method: "squash".into(),
                    delete_branch: false,
                    comment: String::new(),
                }],
            ),
        ];

        for (label, cmd, items) in &cases {
            // Ticketless call must remain hard-blocked.
            let denied = call(
                "policy.check.command",
                serde_json::json!({ "root": repo_root, "command": cmd }),
            );
            assert_eq!(
                denied["result"]["action"], "deny",
                "{label} ticketless must deny"
            );
            assert_eq!(
                denied["result"]["severity"], "hard",
                "{label} ticketless must be hard"
            );

            // Signed ticket admits once and records ticket_id + key_id.
            let ticket = sign_approval_ticket(
                &key,
                "acme/gitpulse",
                items.clone(),
                DESKTOP_ISSUER,
                SystemTime::now(),
                DEFAULT_DESKTOP_TICKET_TTL,
            )
            .expect("sign ticket");
            let allowed = call(
                "policy.check.command",
                serde_json::json!({
                    "root": repo_root,
                    "command": cmd,
                    "approval_ticket": ticket,
                }),
            );
            assert_eq!(
                allowed["result"]["action"], "allow",
                "{label} signed must allow: {allowed}"
            );
            assert_eq!(allowed["result"]["ticket_id"], ticket.ticket_id);
            assert_eq!(allowed["result"]["key_id"], ticket.key_id);

            // Replay of the exact same ticket must be denied.
            let replay = call(
                "policy.check.command",
                serde_json::json!({
                    "root": repo_root,
                    "command": cmd,
                    "approval_ticket": ticket,
                }),
            );
            assert_eq!(
                replay["result"]["action"], "deny",
                "{label} replay must deny"
            );
        }

        // 2. Multi-item bulk execute_plan ticket authorizes merge + close once each.
        let bulk_ticket = sign_approval_ticket(
            &key,
            "acme/gitpulse",
            vec![
                BulkPlanItem {
                    number: 42,
                    action: "merge".into(),
                    head_oid: head_a.into(),
                    method: "squash".into(),
                    delete_branch: true,
                    comment: String::new(),
                },
                BulkPlanItem {
                    number: 43,
                    action: "close".into(),
                    head_oid: head_b.into(),
                    method: String::new(),
                    delete_branch: false,
                    comment: String::new(),
                },
            ],
            DESKTOP_ISSUER,
            SystemTime::now(),
            DEFAULT_DESKTOP_TICKET_TTL,
        )
        .expect("bulk ticket");

        let bulk_merge_cmd = "gh pr merge 42 --squash --delete-branch --match-head-commit 0123456789abcdef0123456789abcdef01234567 -R acme/gitpulse";
        let bulk_close_cmd = "gh pr close 43 --comment 'Superseded by #42' -R acme/gitpulse";
        for cmd in [bulk_merge_cmd, bulk_close_cmd] {
            let res = call(
                "policy.check.command",
                serde_json::json!({
                    "root": repo_root,
                    "command": cmd,
                    "approval_ticket": bulk_ticket,
                }),
            );
            assert_eq!(
                res["result"]["action"], "allow",
                "bulk item must allow: {res}"
            );
            assert_eq!(res["result"]["ticket_id"], bulk_ticket.ticket_id);
        }
        // Replay of bulk item must deny.
        let bulk_replay = call(
            "policy.check.command",
            serde_json::json!({
                "root": repo_root,
                "command": bulk_merge_cmd,
                "approval_ticket": bulk_ticket,
            }),
        );
        assert_eq!(
            bulk_replay["result"]["action"], "deny",
            "bulk replay must deny"
        );

        // 3. Unknown key must deny.
        let rogue_key = load_or_create_signing_key(&dir.path().join("rogue.key")).expect("rogue");
        let rogue_ticket = sign_approval_ticket(
            &rogue_key,
            "acme/gitpulse",
            vec![BulkPlanItem {
                number: 42,
                action: "merge".into(),
                head_oid: head_a.into(),
                method: "squash".into(),
                delete_branch: false,
                comment: String::new(),
            }],
            DESKTOP_ISSUER,
            SystemTime::now(),
            DEFAULT_DESKTOP_TICKET_TTL,
        )
        .expect("rogue ticket");
        let rogue_res = call(
            "policy.check.command",
            serde_json::json!({
                "root": repo_root,
                "command": cases[3].1,
                "approval_ticket": rogue_ticket,
            }),
        );
        assert_eq!(
            rogue_res["result"]["action"], "deny",
            "unknown key must deny"
        );

        drop(stdin);
        let _ = child.wait();
    }
}
