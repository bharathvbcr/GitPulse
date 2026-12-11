//! Local host issuer and verifier for v1 signed single-use PR approval tickets.
//!
//! Signing keys and the nonce replay ledger live strictly locally inside
//! `<repo>/.waylode/` with `0o600` permissions and symlink checks (building on
//! `grants::capability`). CLI and MCP surfaces may construct dry-run `BulkPlan`
//! proposals, but only explicit human confirmation on the host may call
//! [`issue_approval_ticket`].

use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::github::PrMergeMethod;
use crate::grants::capability::epoch_secs_to_iso8601;

pub const APPROVAL_TICKET_VERSION: u32 = 1;
pub const DEFAULT_TICKET_TTL_SECS: u64 = 300;
pub const MAX_TICKET_TTL_SECS: u64 = 3_600;
const CLOCK_SKEW_SECS: u64 = 30;

static TICKET_IO_LOCK: Mutex<()> = Mutex::new(());
static TICKET_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Operation kind for one item in a [`BulkPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BulkPlanAction {
    Merge,
    Close,
}

impl BulkPlanAction {
    pub fn as_str(self) -> &'static str {
        match self {
            BulkPlanAction::Merge => "merge",
            BulkPlanAction::Close => "close",
        }
    }
}

/// One pinned PR mutation in a [`BulkPlan`] or [`ApprovalTicket`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkPlanItem {
    pub number: u64,
    pub action: BulkPlanAction,
    pub head_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<PrMergeMethod>,
    #[serde(default)]
    pub delete_branch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// A deterministic, locally reviewable bulk PR mutation plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkPlan {
    pub repo: String,
    pub items: Vec<BulkPlanItem>,
}

impl BulkPlan {
    pub fn digest(&self) -> Result<String, String> {
        compute_plan_digest(&self.repo, &self.items)
    }
}

/// Shared v1 signed single-use approval ticket bound to a canonical `plan_digest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalTicket {
    pub version: u32,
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

/// Proof that an explicit human operator confirmed the plan on the local host.
/// CLI and MCP surfaces must never construct this token.
#[derive(Debug, Clone)]
pub struct HumanConfirmation {
    issued_by: String,
}

impl HumanConfirmation {
    pub fn confirm_on_host(operator_id: &str) -> Result<Self, String> {
        let trimmed = operator_id.trim();
        if trimmed.is_empty() {
            return Err("human operator identifier is required to sign an approval ticket".into());
        }
        let issued_by = if trimmed.starts_with("human:") {
            trimmed.to_string()
        } else {
            format!("human:{trimmed}")
        };
        Ok(Self { issued_by })
    }

    pub fn issued_by(&self) -> &str {
        &self.issued_by
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedSigningKey {
    version: u32,
    key_id: String,
    secret_key_b64: String,
    public_key_b64: String,
    created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NonceRecord {
    ticket_id: String,
    plan_digest: String,
    consumed_at: String,
}

pub fn signing_key_path(repo_root: &Path) -> PathBuf {
    repo_root.join(".waylode").join("approval-ticket-key.json")
}

pub fn nonce_ledger_path(repo_root: &Path) -> PathBuf {
    repo_root
        .join(".waylode")
        .join("approval-ticket-nonces.json")
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn is_valid_hex_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.chars().all(|c| c.is_ascii_hexdigit())
}

pub fn key_id_for_public_key(pub_bytes: &[u8; 32]) -> String {
    let hash = Sha256::digest(pub_bytes);
    hex_encode(&hash[..8])
}

/// Computes the canonical SHA-256 hex digest over `(repo, items)`, byte-for-byte
/// identical to DevCouncil's `policy.ComputePlanDigest`.
pub fn compute_plan_digest(repo: &str, items: &[BulkPlanItem]) -> Result<String, String> {
    let repo = repo.trim();
    if repo.is_empty() {
        return Err("approval plan requires a non-empty repo slug".into());
    }
    if items.is_empty() {
        return Err("approval plan requires at least one item".into());
    }
    let mut buf = String::new();
    buf.push_str("v1\n");
    buf.push_str("repo=");
    buf.push_str(repo);
    buf.push('\n');
    for (idx, item) in items.iter().enumerate() {
        if item.number == 0 {
            return Err(format!("approval plan item {idx} has invalid PR number 0"));
        }
        let oid = item.head_oid.trim().to_ascii_lowercase();
        if !is_valid_hex_oid(&oid) {
            return Err(format!(
                "approval plan item {idx} (#{}) has invalid head_oid {:?}",
                item.number, item.head_oid
            ));
        }
        let method = match item.action {
            BulkPlanAction::Merge => match item.method.unwrap_or(PrMergeMethod::Merge) {
                PrMergeMethod::Merge => "merge",
                PrMergeMethod::Squash => "squash",
                PrMergeMethod::Rebase => "rebase",
            },
            BulkPlanAction::Close => "",
        };
        let del = if item.delete_branch { "true" } else { "false" };
        use std::fmt::Write as _;
        let _ = writeln!(
            buf,
            "item={}:{}:{}:{}:{}",
            item.number,
            item.action.as_str(),
            oid,
            method,
            del
        );
    }
    let sum = Sha256::digest(buf.as_bytes());
    Ok(hex_encode(&sum))
}

/// Returns the canonical byte message signed by Ed25519, identical to
/// DevCouncil's `ApprovalTicket.CanonicalSigningMessage`.
pub fn canonical_signing_message(ticket: &ApprovalTicket) -> Vec<u8> {
    format!(
        "waylode-approval-ticket-v1\nversion={}\nticket_id={}\nnonce={}\nrepo={}\nplan_digest={}\nissued_at={}\nexpires_at={}\nissued_by={}\nkey_id={}\n",
        ticket.version,
        ticket.ticket_id,
        ticket.nonce,
        ticket.repo,
        ticket.plan_digest,
        ticket.issued_at,
        ticket.expires_at,
        ticket.issued_by,
        ticket.key_id,
    )
    .into_bytes()
}

fn ensure_waylode_dir(repo_root: &Path) -> Result<PathBuf, String> {
    let dir = repo_root.join(".waylode");
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to write approval ticket state through symlinked directory {}",
                dir.display()
            ));
        }
        if !meta.is_dir() {
            return Err(format!("{} is not a directory", dir.display()));
        }
    } else {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    Ok(dir)
}

fn write_state_atomic(repo_root: &Path, path: &Path, body: &str) -> Result<(), String> {
    let dir = ensure_waylode_dir(repo_root)?;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing to overwrite symlinked approval ticket state file {}",
                path.display()
            ));
        }
    }
    let seq = TICKET_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".approval-ticket.tmp-{}-{seq}", std::process::id()));
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("failed to open temp file {}: {e}", tmp.display()))?;
        f.write_all(body.as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("failed to write temp file {}: {e}", tmp.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, body.as_bytes())
            .map_err(|e| format!("failed to write temp file {}: {e}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("failed to commit {}: {e}", path.display())
    })
}

fn load_or_create_signing_key_locked(repo_root: &Path) -> Result<SigningKey, String> {
    let path = signing_key_path(repo_root);
    match crate::ledger::read_checked_state_file(&path, Some(repo_root)) {
        Ok(Some(raw)) if !raw.trim().is_empty() => {
            let persisted: PersistedSigningKey = serde_json::from_str(&raw)
                .map_err(|e| format!("approval ticket key file is unreadable: {e}"))?;
            let secret_bytes = base64::engine::general_purpose::STANDARD
                .decode(persisted.secret_key_b64.trim())
                .map_err(|e| format!("approval ticket secret key is malformed: {e}"))?;
            let secret_arr: [u8; 32] = secret_bytes
                .try_into()
                .map_err(|_| "approval ticket secret key has invalid length".to_string())?;
            Ok(SigningKey::from_bytes(&secret_arr))
        }
        Ok(_) => {
            let mut secret = [0u8; 32];
            getrandom::fill(&mut secret)
                .map_err(|e| format!("failed to generate Ed25519 key material: {e}"))?;
            let signing_key = SigningKey::from_bytes(&secret);
            let pub_bytes = signing_key.verifying_key().to_bytes();
            let persisted = PersistedSigningKey {
                version: APPROVAL_TICKET_VERSION,
                key_id: key_id_for_public_key(&pub_bytes),
                secret_key_b64: base64::engine::general_purpose::STANDARD
                    .encode(signing_key.to_bytes()),
                public_key_b64: base64::engine::general_purpose::STANDARD.encode(pub_bytes),
                created_at: epoch_secs_to_iso8601(now_epoch_secs()),
            };
            let body = serde_json::to_string_pretty(&persisted)
                .map_err(|e| format!("failed to serialize signing key: {e}"))?;
            write_state_atomic(repo_root, &path, &body)?;
            Ok(signing_key)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Loads (or initializes) the local host Ed25519 public key for `repo_root`.
pub fn load_or_create_host_public_key(repo_root: &Path) -> Result<VerifyingKey, String> {
    let _guard = TICKET_IO_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let sk = load_or_create_signing_key_locked(repo_root)?;
    Ok(sk.verifying_key())
}

fn load_host_public_key_readonly(repo_root: &Path) -> Result<VerifyingKey, String> {
    let path = signing_key_path(repo_root);
    let raw = match crate::ledger::read_checked_state_file(&path, Some(repo_root)) {
        Ok(Some(raw)) if !raw.trim().is_empty() => raw,
        Ok(_) => {
            return Err(
                "no local approval ticket signing key has been initialized on this host".into(),
            )
        }
        Err(e) => return Err(e.to_string()),
    };
    let persisted: PersistedSigningKey = serde_json::from_str(&raw)
        .map_err(|e| format!("approval ticket key file is unreadable: {e}"))?;
    let pub_bytes = base64::engine::general_purpose::STANDARD
        .decode(persisted.public_key_b64.trim())
        .map_err(|e| format!("approval ticket public key is malformed: {e}"))?;
    let pub_arr: [u8; 32] = pub_bytes
        .try_into()
        .map_err(|_| "approval ticket public key has invalid length".to_string())?;
    VerifyingKey::from_bytes(&pub_arr).map_err(|e| format!("invalid Ed25519 public key: {e}"))
}

/// Signs a short-lived, single-use v1 [`ApprovalTicket`] bound to `plan` using
/// the local host Ed25519 key. Requires explicit [`HumanConfirmation`].
pub fn issue_approval_ticket(
    repo_root: &Path,
    plan: &BulkPlan,
    ttl_secs: u64,
    confirmation: &HumanConfirmation,
) -> Result<ApprovalTicket, String> {
    issue_approval_ticket_at(repo_root, plan, ttl_secs, confirmation, now_epoch_secs())
}

pub fn issue_approval_ticket_at(
    repo_root: &Path,
    plan: &BulkPlan,
    ttl_secs: u64,
    confirmation: &HumanConfirmation,
    now_secs: u64,
) -> Result<ApprovalTicket, String> {
    if ttl_secs == 0 || ttl_secs > MAX_TICKET_TTL_SECS {
        return Err(format!(
            "approval ticket TTL must be between 1 and {MAX_TICKET_TTL_SECS} seconds"
        ));
    }
    let plan_digest = plan.digest()?;
    let mut nonce_bytes = [0u8; 16];
    getrandom::fill(&mut nonce_bytes)
        .map_err(|e| format!("failed to generate ticket nonce: {e}"))?;
    let mut id_bytes = [0u8; 8];
    getrandom::fill(&mut id_bytes).map_err(|e| format!("failed to generate ticket id: {e}"))?;

    let _guard = TICKET_IO_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let signing_key = load_or_create_signing_key_locked(repo_root)?;
    let pub_bytes = signing_key.verifying_key().to_bytes();

    let mut ticket = ApprovalTicket {
        version: APPROVAL_TICKET_VERSION,
        ticket_id: format!("tkt_{}", hex_encode(&id_bytes)),
        nonce: hex_encode(&nonce_bytes),
        repo: plan.repo.trim().to_string(),
        plan_digest,
        items: plan.items.clone(),
        issued_at: epoch_secs_to_iso8601(now_secs),
        expires_at: epoch_secs_to_iso8601(now_secs.saturating_add(ttl_secs)),
        issued_by: confirmation.issued_by().to_string(),
        key_id: key_id_for_public_key(&pub_bytes),
        signature: String::new(),
    };
    let msg = canonical_signing_message(&ticket);
    let sig = signing_key.sign(&msg);
    ticket.signature = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
    Ok(ticket)
}

/// Parses an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into Unix epoch seconds.
pub fn parse_iso8601_utc(ts: &str) -> Result<u64, String> {
    let s = ts.trim();
    if s.len() != 20
        || !s.ends_with('Z')
        || &s[4..5] != "-"
        || &s[7..8] != "-"
        || &s[10..11] != "T"
        || &s[13..14] != ":"
        || &s[16..17] != ":"
    {
        return Err(format!("invalid UTC RFC3339 timestamp: {ts:?}"));
    }
    let year: i64 = s[0..4]
        .parse()
        .map_err(|_| format!("invalid year in {ts:?}"))?;
    let month: u32 = s[5..7]
        .parse()
        .map_err(|_| format!("invalid month in {ts:?}"))?;
    let day: u32 = s[8..10]
        .parse()
        .map_err(|_| format!("invalid day in {ts:?}"))?;
    let hour: u64 = s[11..13]
        .parse()
        .map_err(|_| format!("invalid hour in {ts:?}"))?;
    let minute: u64 = s[14..16]
        .parse()
        .map_err(|_| format!("invalid minute in {ts:?}"))?;
    let second: u64 = s[17..19]
        .parse()
        .map_err(|_| format!("invalid second in {ts:?}"))?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err(format!("out-of-range UTC timestamp: {ts:?}"));
    }
    // Howard Hinnant days-from-civil.
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    if days < 0 {
        return Err(format!("timestamp precedes unix epoch: {ts:?}"));
    }
    Ok((days as u64) * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Cryptographically verifies a ticket's signature, expiry, and `plan_digest`
/// against the local host key (without consuming its nonce).
pub fn verify_approval_ticket(repo_root: &Path, ticket: &ApprovalTicket) -> Result<(), String> {
    verify_approval_ticket_at(repo_root, ticket, now_epoch_secs())
}

pub fn verify_approval_ticket_at(
    repo_root: &Path,
    ticket: &ApprovalTicket,
    now_secs: u64,
) -> Result<(), String> {
    if ticket.version != APPROVAL_TICKET_VERSION {
        return Err(format!(
            "unsupported approval ticket version {}",
            ticket.version
        ));
    }
    if ticket.ticket_id.trim().is_empty() {
        return Err("approval ticket missing ticket_id".into());
    }
    if ticket.nonce.trim().len() < 16 {
        return Err("approval ticket nonce is too short".into());
    }
    if ticket.issued_by.trim().is_empty() {
        return Err("approval ticket missing issued_by".into());
    }
    let issued = parse_iso8601_utc(&ticket.issued_at)?;
    let expires = parse_iso8601_utc(&ticket.expires_at)?;
    if expires <= issued {
        return Err("approval ticket expires_at must be after issued_at".into());
    }
    if expires - issued > MAX_TICKET_TTL_SECS {
        return Err(format!(
            "approval ticket TTL {}s exceeds maximum {}s",
            expires - issued,
            MAX_TICKET_TTL_SECS
        ));
    }
    if now_secs >= expires {
        return Err(format!(
            "approval ticket {} expired at {}",
            ticket.ticket_id, ticket.expires_at
        ));
    }
    if now_secs.saturating_add(CLOCK_SKEW_SECS) < issued {
        return Err(format!(
            "approval ticket {} is not valid yet (issued_at {})",
            ticket.ticket_id, ticket.issued_at
        ));
    }

    let computed = compute_plan_digest(&ticket.repo, &ticket.items)?;
    if !computed.eq_ignore_ascii_case(&ticket.plan_digest) {
        return Err(format!(
            "approval ticket plan_digest mismatch (got {}, computed {})",
            ticket.plan_digest, computed
        ));
    }

    let verifying_key = load_host_public_key_readonly(repo_root)?;
    let expected_key_id = key_id_for_public_key(&verifying_key.to_bytes());
    if ticket.key_id != expected_key_id {
        return Err(format!(
            "approval ticket key_id {:?} does not match local host key {:?}",
            ticket.key_id, expected_key_id
        ));
    }
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(ticket.signature.trim())
        .map_err(|_| "approval ticket signature is malformed".to_string())?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "approval ticket signature has invalid length".to_string())?;
    let signature = Signature::from_bytes(&sig_arr);
    let msg = canonical_signing_message(ticket);
    verifying_key
        .verify(&msg, &signature)
        .map_err(|_| "approval ticket Ed25519 signature verification failed".to_string())
}

/// Atomically records `nonce` in the local replay ledger `<repo>/.waylode/approval-ticket-nonces.json`.
/// Rejects any duplicate nonce with a hard replay error.
pub fn consume_ticket_nonce(
    repo_root: &Path,
    ticket: &ApprovalTicket,
    now_secs: u64,
) -> Result<(), String> {
    let _guard = TICKET_IO_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = nonce_ledger_path(repo_root);
    let mut records: BTreeMap<String, NonceRecord> =
        match crate::ledger::read_checked_state_file(&path, Some(repo_root)) {
            Ok(Some(raw)) if !raw.trim().is_empty() => serde_json::from_str(&raw)
                .map_err(|e| format!("approval ticket nonce ledger is unreadable: {e}"))?,
            Ok(_) => BTreeMap::new(),
            Err(e) => return Err(e.to_string()),
        };
    if let Some(prev) = records.get(&ticket.nonce) {
        return Err(format!(
            "approval ticket nonce {:?} was already consumed by ticket {} at {} (replay rejected)",
            ticket.nonce, prev.ticket_id, prev.consumed_at
        ));
    }
    records.insert(
        ticket.nonce.clone(),
        NonceRecord {
            ticket_id: ticket.ticket_id.clone(),
            plan_digest: ticket.plan_digest.clone(),
            consumed_at: epoch_secs_to_iso8601(now_secs),
        },
    );
    let body = serde_json::to_string_pretty(&records)
        .map_err(|e| format!("failed to serialize nonce ledger: {e}"))?;
    write_state_atomic(repo_root, &path, &body)
}

/// Verifies `ticket` against a single remote PR mutation `(number, action, head_oid)`
/// and atomically consumes its nonce in the local replay ledger.
pub fn verify_and_consume_ticket_for_command(
    repo_root: &Path,
    ticket: &ApprovalTicket,
    pr_number: u64,
    action: &str,
    head_oid: Option<&str>,
) -> Result<(), String> {
    let now = now_epoch_secs();
    verify_approval_ticket_at(repo_root, ticket, now)?;
    if pr_number == 0 {
        return Err("remote PR mutation does not name a concrete PR number".into());
    }
    if action == "merge" && head_oid.map(str::trim).unwrap_or("").is_empty() {
        return Err(
            "gh pr merge requires --match-head-commit matching the signed approval plan".into(),
        );
    }
    let mut matched = false;
    for item in &ticket.items {
        if item.number != pr_number {
            continue;
        }
        if action != "api_mutation" && item.action.as_str() != action {
            continue;
        }
        if let Some(oid) = head_oid.map(str::trim).filter(|s| !s.is_empty()) {
            if !item.head_oid.eq_ignore_ascii_case(oid) {
                return Err(format!(
                    "PR #{pr_number} head_oid mismatch: command targets {oid}, signed approval ticket pins {}",
                    item.head_oid
                ));
            }
        }
        matched = true;
        break;
    }
    if !matched {
        return Err(format!(
            "PR #{pr_number} ({action}) is not authorized by signed approval ticket {}",
            ticket.ticket_id
        ));
    }
    consume_ticket_nonce(repo_root, ticket, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_plan() -> BulkPlan {
        BulkPlan {
            repo: "acme/waylode".into(),
            items: vec![
                BulkPlanItem {
                    number: 42,
                    action: BulkPlanAction::Merge,
                    head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
                    method: Some(PrMergeMethod::Squash),
                    delete_branch: true,
                    comment: None,
                },
                BulkPlanItem {
                    number: 43,
                    action: BulkPlanAction::Close,
                    head_oid: "fedcba9876543210fedcba9876543210fedcba98".into(),
                    method: None,
                    delete_branch: false,
                    comment: Some("Superseded by #42".into()),
                },
            ],
        }
    }

    #[test]
    fn issue_verify_tamper_expiry_and_replay() {
        let dir = crate::test_support::git_repo();
        let plan = sample_plan();
        let human = HumanConfirmation::confirm_on_host("alice").expect("confirm");
        let now = 1_800_000_000;

        let ticket = issue_approval_ticket_at(dir.path(), &plan, 300, &human, now).expect("issue");
        assert_eq!(ticket.version, 1);
        assert_eq!(ticket.plan_digest, plan.digest().unwrap());
        assert_eq!(ticket.issued_by, "human:alice");

        // Valid before expiry.
        verify_approval_ticket_at(dir.path(), &ticket, now + 60).expect("valid");

        // Expired after TTL.
        let err = verify_approval_ticket_at(dir.path(), &ticket, now + 301).unwrap_err();
        assert!(err.contains("expired"), "{err}");

        // Tampered head_oid fails digest verification.
        let mut tampered = ticket.clone();
        tampered.items[0].head_oid = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into();
        let err = verify_approval_ticket_at(dir.path(), &tampered, now + 10).unwrap_err();
        assert!(err.contains("plan_digest mismatch"), "{err}");

        // Nonce replay fails on second consume.
        consume_ticket_nonce(dir.path(), &ticket, now + 10).expect("first consume");
        let err = consume_ticket_nonce(dir.path(), &ticket, now + 20).unwrap_err();
        assert!(err.contains("replay"), "{err}");
    }
}
