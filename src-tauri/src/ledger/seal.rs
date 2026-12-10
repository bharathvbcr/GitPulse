//! Externalized ledger location, per-row SHA-256 hash chaining, SQLite
//! immutability triggers, keychain-backed HMAC checkpoint seals, and
//! export-cursor retention coordination.

use super::{canonical_repo, ids, LedgerError};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// Environment override for the external ledger root directory (tests and
/// custom deployments).
pub const LEDGER_DIR_ENV: &str = "WAYLODE_LEDGER_DIR";
/// Environment override for `audit-upload-cursor.json` (tests and custom
/// deployments).
pub const AUDIT_CURSOR_PATH_ENV: &str = "WAYLODE_AUDIT_CURSOR_PATH";
/// Environment override for the local ledger storage safety cap in bytes.
pub const STORAGE_CAP_BYTES_ENV: &str = "WAYLODE_LEDGER_STORAGE_CAP_BYTES";
/// Default local ledger storage safety cap (512 MiB). When exceeded while
/// Space uploads are stalled, retention refuses to drop unexported rows and
/// surfaces a warning in [`super::LedgerStatus`].
pub const DEFAULT_STORAGE_CAP_BYTES: u64 = 512 * 1024 * 1024;

/// OS Keychain service name for per-repository ledger HMAC seal keys.
pub const SEAL_KEY_SERVICE: &str = "dev.vbcr.waylode.ledger-seal-key";
/// Canonical 64-zero SHA-256 genesis hash preceding the first event row.
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
/// Write an HMAC checkpoint seal every `SEAL_INTERVAL` appended rows (in
/// addition to genesis, migration, and controlled retention pruning).
pub const SEAL_INTERVAL: i64 = 64;

const AUDIT_CURSOR_FILE: &str = "audit-upload-cursor.json";
const MAX_CURSOR_FILE_BYTES: u64 = 64 * 1024;
const META_PRUNED_THROUGH_ID: &str = "pruned_through_id";
const META_PRUNED_HEAD_HASH: &str = "pruned_head_hash";

const TRIGGER_NO_UPDATE: &str = "trg_events_no_update";
const TRIGGER_NO_ADHOC_DELETE: &str = "trg_events_no_adhoc_delete";

pub(super) const TAMPER_EVIDENT_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS ledger_seals (
  id          INTEGER PRIMARY KEY,
  seq_id      INTEGER NOT NULL,
  head_hash   TEXT NOT NULL,
  hmac_sha256 TEXT NOT NULL,
  sealed_at   TEXT NOT NULL,
  key_source  TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS ledger_prune_guard (
  id           INTEGER PRIMARY KEY CHECK (id = 1),
  allow_delete INTEGER NOT NULL DEFAULT 0 CHECK (allow_delete IN (0, 1))
);
INSERT OR IGNORE INTO ledger_prune_guard (id, allow_delete) VALUES (1, 0);
CREATE TABLE IF NOT EXISTS ledger_meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
"#;

const INSTALL_TRIGGERS_SQL: &str = r#"
CREATE TRIGGER IF NOT EXISTS trg_events_no_update
BEFORE UPDATE ON events
BEGIN
  SELECT RAISE(ABORT, 'ledger events are append-only: UPDATE is forbidden');
END;
CREATE TRIGGER IF NOT EXISTS trg_events_no_adhoc_delete
BEFORE DELETE ON events
WHEN (SELECT COALESCE(allow_delete, 0) FROM ledger_prune_guard WHERE id = 1) = 0
BEGIN
  SELECT RAISE(ABORT, 'ledger events are append-only: ad-hoc DELETE is forbidden');
END;
"#;

/// Result of verifying a ledger's SHA-256 hash chain and HMAC checkpoint seal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerVerification {
    pub ok: bool,
    pub checked_events: u64,
    pub head_seq: i64,
    pub head_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_broken_seq: Option<i64>,
    pub seal_valid: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Root directory where Waylode stores externalized repository ledgers.
pub fn ledger_root_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os(LEDGER_DIR_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(override_dir);
    }
    if let Some(config_dir) = crate::tool_config::default_config_dir() {
        return config_dir.join("ledgers");
    }
    std::env::temp_dir().join("waylode-ledgers")
}

/// Stable 64-hex-character SHA-256 fingerprint of a repository's canonical path.
pub fn repo_fingerprint(repo_path: &str) -> String {
    let canonical = canonical_repo(repo_path);
    hex_encode(&Sha256::digest(canonical.as_bytes()))
}

/// Canonical externalized path for a repository's ledger database.
pub fn external_ledger_path(repo_path: &str) -> PathBuf {
    ledger_root_dir()
        .join(repo_fingerprint(repo_path))
        .join("ledger.sqlite")
}

/// Legacy in-repository ledger path (`<repo>/.devcouncil/ledger.sqlite`),
/// consulted for one-time automatic migration and hook deny rules.
pub fn legacy_ledger_path(repo_path: &str) -> PathBuf {
    Path::new(&canonical_repo(repo_path))
        .join(".devcouncil")
        .join("ledger.sqlite")
}

/// Extracts the repository fingerprint directory component from an external
/// ledger path (`<root>/<fingerprint>/ledger.sqlite`), falling back to hashing
/// the path itself for custom test paths.
pub(super) fn fingerprint_from_db_path(db_path: &Path) -> String {
    db_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| hex_encode(&Sha256::digest(db_path.to_string_lossy().as_bytes())))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    let trimmed = hex.trim();
    if trimmed.is_empty() || !trimmed.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    let bytes = trimmed.as_bytes();
    let val = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut i = 0;
    while i < bytes.len() {
        let hi = val(bytes[i])?;
        let lo = val(bytes[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

/// Computes the canonical SHA-256 hash-chain digest matching
/// `audit_export::space_audit_event_hash(prev_sha256, seq, payload_json)`.
pub fn ledger_event_hash(prev_sha256: &str, seq: i64, payload_json: &str) -> String {
    let mut h = Sha256::new();
    h.update(prev_sha256.as_bytes());
    h.update(b"\n");
    h.update(seq.to_string().as_bytes());
    h.update(b"\n");
    h.update(payload_json.as_bytes());
    hex_encode(&h.finalize())
}

/// Pure-Rust HMAC-SHA256 (RFC 2104) using `sha2::Sha256`.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_LEN: usize = 64;
    let mut key_block = [0u8; BLOCK_LEN];
    if key.len() > BLOCK_LEN {
        let digest = Sha256::digest(key);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_LEN];
    let mut opad = [0x5cu8; BLOCK_LEN];
    for i in 0..BLOCK_LEN {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Canonical JSON representation of an immutable event row's fields used as
/// input to [`ledger_event_hash`].
#[allow(clippy::too_many_arguments)]
pub(super) fn canonical_event_payload(
    ulid: &str,
    ts_utc: &str,
    schema_version: i64,
    repo_path: &str,
    worktree_path: Option<&str>,
    actor_kind: &str,
    actor_id: Option<&str>,
    session_id: Option<&str>,
    task_id: Option<&str>,
    action: &str,
    object: Option<&str>,
    argv_json: Option<&str>,
    outcome: &str,
    verdict_json: Option<&str>,
    before_ref: Option<&str>,
    after_ref: Option<&str>,
    duration_ms: Option<i64>,
    detail_json: Option<&str>,
) -> String {
    // Fixed key order serialized via serde_json::json! / array ensures exact
    // reproducibility between write-time hashing and read-time verification.
    serde_json::json!([
        ulid,
        ts_utc,
        schema_version,
        repo_path,
        worktree_path,
        actor_kind,
        actor_id,
        session_id,
        task_id,
        action,
        object,
        argv_json,
        outcome,
        verdict_json,
        before_ref,
        after_ref,
        duration_ms,
        detail_json,
    ])
    .to_string()
}

fn seal_hmac_hex(key: &[u8], repo_fp: &str, seq_id: i64, head_hash: &str) -> String {
    let msg = format!("waylode-ledger-seal-v1\n{repo_fp}\n{seq_id}\n{head_hash}");
    hex_encode(&hmac_sha256(key, msg.as_bytes()))
}

// ── Keychain & fallback key storage ──────────────────────────────────────────

fn fallback_key_path(repo_fp: &str) -> PathBuf {
    ledger_root_dir()
        .join(".keys")
        .join(format!("{repo_fp}.key"))
}

fn try_load_os_keychain(repo_fp: &str) -> Option<Zeroizing<Vec<u8>>> {
    // When tests override WAYLODE_LEDGER_DIR, isolate keys inside that dir so
    // tests never touch or pollute the developer's real OS Keychain.
    if std::env::var_os(LEDGER_DIR_ENV).is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let secret = crate::github::forge::keychain::load_non_interactive(SEAL_KEY_SERVICE, repo_fp)
        .ok()
        .flatten()?;
    let decoded = hex_decode(&secret)?;
    if decoded.len() == 32 {
        Some(Zeroizing::new(decoded))
    } else {
        None
    }
}

fn try_store_os_keychain(repo_fp: &str, key_hex: &str) -> bool {
    if std::env::var_os(LEDGER_DIR_ENV).is_some_and(|v| !v.is_empty()) {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        if crate::harness::login_keychain::refusal().is_some() {
            return false;
        }
        let sec = "/usr/bin/security";
        if !Path::new(sec).is_file() {
            return false;
        }
        let script = format!(
            "add-generic-password -U -s '{}' -a '{}' -w '{}'\n",
            SEAL_KEY_SERVICE, repo_fp, key_hex
        );
        let cmd =
            crate::engine::process::build_capture_command(sec, &["-i"], None, &[], None, None);
        crate::engine::process::run_bounded_capped(
            cmd,
            "security",
            std::time::Duration::from_secs(5),
            Some(script.as_bytes()),
            4096,
        )
        .map(|o| o.success)
        .unwrap_or(false)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(tool) = crate::engine::process::find_external_tool("secret-tool") else {
            return false;
        };
        let cmd = crate::engine::process::build_capture_command(
            &tool,
            &[
                "store",
                "--label=Waylode Ledger Seal Key",
                "service",
                SEAL_KEY_SERVICE,
                "account",
                repo_fp,
            ],
            None,
            &[],
            None,
            None,
        );
        crate::engine::process::run_bounded_capped(
            cmd,
            "secret-tool",
            std::time::Duration::from_secs(5),
            Some(key_hex.as_bytes()),
            4096,
        )
        .map(|o| o.success)
        .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        let _ = (repo_fp, key_hex);
        false
    }
}

fn load_fallback_key(repo_fp: &str) -> Result<Option<Zeroizing<Vec<u8>>>, LedgerError> {
    let path = fallback_key_path(repo_fp);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => Zeroizing::new(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(LedgerError::new(
                "seal_key_unreadable",
                format!("read {}: {e}", path.display()),
            ))
        }
    };
    let Some(decoded) = hex_decode(&raw) else {
        return Err(LedgerError::new(
            "seal_key_invalid",
            format!("seal key {} is malformed", path.display()),
        ));
    };
    if decoded.len() != 32 {
        return Err(LedgerError::new(
            "seal_key_invalid",
            format!("seal key {} has wrong length", path.display()),
        ));
    }
    Ok(Some(Zeroizing::new(decoded)))
}

fn store_fallback_key(repo_fp: &str, key_hex: &str) -> Result<(), LedgerError> {
    let path = fallback_key_path(repo_fp);
    let parent = path
        .parent()
        .ok_or_else(|| LedgerError::new("seal_key_failed", "key path has no parent"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(parent).map_err(|e| {
            LedgerError::new(
                "seal_key_failed",
                format!("mkdir {}: {e}", parent.display()),
            )
        })?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| {
                LedgerError::new("seal_key_failed", format!("create {}: {e}", path.display()))
            })?;
        use std::io::Write as _;
        file.write_all(key_hex.as_bytes()).map_err(|e| {
            LedgerError::new("seal_key_failed", format!("write {}: {e}", path.display()))
        })?;
        let _ = file.sync_all();
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            LedgerError::new(
                "seal_key_failed",
                format!("mkdir {}: {e}", parent.display()),
            )
        })?;
        std::fs::write(&path, key_hex.as_bytes()).map_err(|e| {
            LedgerError::new("seal_key_failed", format!("write {}: {e}", path.display()))
        })?;
    }
    Ok(())
}

/// Loads an existing seal key from OS keychain (or fallback keyfile), or
/// generates and persists a new 256-bit key.
pub(super) fn load_or_create_seal_key(
    repo_fp: &str,
) -> Result<(Zeroizing<Vec<u8>>, &'static str), LedgerError> {
    if let Some(key) = try_load_os_keychain(repo_fp) {
        return Ok((key, "os_keychain"));
    }
    if let Some(key) = load_fallback_key(repo_fp)? {
        return Ok((key, "local_keyfile"));
    }
    let mut raw = Zeroizing::new(vec![0u8; 32]);
    getrandom::fill(&mut raw).map_err(|e| {
        LedgerError::new("seal_key_failed", format!("generate seal key entropy: {e}"))
    })?;
    let hex = Zeroizing::new(hex_encode(&raw));
    if try_store_os_keychain(repo_fp, &hex) {
        return Ok((raw, "os_keychain"));
    }
    store_fallback_key(repo_fp, &hex)?;
    Ok((raw, "local_keyfile"))
}

/// Loads an existing seal key without creating one (for read-only verification).
pub(super) fn load_seal_key_readonly(
    repo_fp: &str,
) -> Result<Option<(Zeroizing<Vec<u8>>, &'static str)>, LedgerError> {
    if let Some(key) = try_load_os_keychain(repo_fp) {
        return Ok(Some((key, "os_keychain")));
    }
    if let Some(key) = load_fallback_key(repo_fp)? {
        return Ok(Some((key, "local_keyfile")));
    }
    Ok(None)
}

// ── Schema, triggers, backfill, and sealing ──────────────────────────────────

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2",
        params![table, column],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn has_trigger(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
        params![name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Checks whether a ledger already has the hash-chain columns, seal/guard/meta
/// tables, immutability triggers, and at least one checkpoint seal.
pub(super) fn has_tamper_evident_schema(conn: &Connection) -> Result<bool, LedgerError> {
    let failed = |e: rusqlite::Error| LedgerError::new("schema_check_failed", e.to_string());
    let ok = has_column(conn, "events", "prev_hash").map_err(failed)?
        && has_column(conn, "events", "row_hash").map_err(failed)?
        && has_table(conn, "ledger_seals").map_err(failed)?
        && has_table(conn, "ledger_prune_guard").map_err(failed)?
        && has_table(conn, "ledger_meta").map_err(failed)?
        && has_trigger(conn, TRIGGER_NO_UPDATE).map_err(failed)?
        && has_trigger(conn, TRIGGER_NO_ADHOC_DELETE).map_err(failed)?;
    if !ok {
        return Ok(false);
    }
    let seal_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM ledger_seals", [], |row| row.get(0))
        .map_err(failed)?;
    Ok(seal_count > 0)
}

/// Upgrades an open transaction with hash-chain columns, backfills any
/// unchained legacy rows, installs the append-only triggers, and ensures a
/// genesis/checkpoint seal exists.
pub(super) fn ensure_tamper_evident_schema(
    conn: &Connection,
    repo_fp: &str,
) -> Result<(), LedgerError> {
    let failed = |e: rusqlite::Error| LedgerError::new("migration_failed", e.to_string());
    conn.execute_batch(TAMPER_EVIDENT_DDL).map_err(failed)?;
    if !has_column(conn, "events", "prev_hash").map_err(failed)? {
        conn.execute_batch("ALTER TABLE events ADD COLUMN prev_hash TEXT")
            .map_err(failed)?;
    }
    if !has_column(conn, "events", "row_hash").map_err(failed)? {
        conn.execute_batch("ALTER TABLE events ADD COLUMN row_hash TEXT")
            .map_err(failed)?;
    }

    // Backfill any pre-existing rows that predate hash chaining. This must run
    // before installing `trg_events_no_update`.
    let unchained: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events WHERE row_hash IS NULL OR prev_hash IS NULL",
            [],
            |row| row.get(0),
        )
        .map_err(failed)?;
    if unchained > 0 {
        // Temporarily drop update trigger if an interrupted migration left it.
        conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {TRIGGER_NO_UPDATE}"))
            .map_err(failed)?;
        let rows: Vec<(i64, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT id, ulid, ts_utc, schema_version, repo_path, worktree_path,
                            actor_kind, actor_id, session_id, task_id, action, object,
                            argv_json, outcome, verdict_json, before_ref, after_ref,
                            duration_ms, detail_json
                     FROM events ORDER BY id ASC",
                )
                .map_err(failed)?;
            let mapped = stmt
                .query_map([], |row| {
                    let id: i64 = row.get(0)?;
                    let payload = canonical_event_payload(
                        &row.get::<_, String>(1)?,
                        &row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        &row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?.as_deref(),
                        &row.get::<_, String>(6)?,
                        row.get::<_, Option<String>>(7)?.as_deref(),
                        row.get::<_, Option<String>>(8)?.as_deref(),
                        row.get::<_, Option<String>>(9)?.as_deref(),
                        &row.get::<_, String>(10)?,
                        row.get::<_, Option<String>>(11)?.as_deref(),
                        row.get::<_, Option<String>>(12)?.as_deref(),
                        &row.get::<_, String>(13)?,
                        row.get::<_, Option<String>>(14)?.as_deref(),
                        row.get::<_, Option<String>>(15)?.as_deref(),
                        row.get::<_, Option<String>>(16)?.as_deref(),
                        row.get::<_, Option<i64>>(17)?,
                        row.get::<_, Option<String>>(18)?.as_deref(),
                    );
                    Ok((id, payload))
                })
                .map_err(failed)?;
            mapped.collect::<Result<Vec<_>, _>>().map_err(failed)?
        };
        let mut prev = GENESIS_HASH.to_string();
        let mut update = conn
            .prepare("UPDATE events SET prev_hash = ?1, row_hash = ?2 WHERE id = ?3")
            .map_err(failed)?;
        for (id, payload) in rows {
            let hash = ledger_event_hash(&prev, id, &payload);
            update.execute(params![prev, hash, id]).map_err(failed)?;
            prev = hash;
        }
    }

    conn.execute_batch(INSTALL_TRIGGERS_SQL).map_err(failed)?;

    let seal_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM ledger_seals", [], |row| row.get(0))
        .map_err(failed)?;
    if seal_count == 0 {
        let (head_seq, head_hash) = current_chain_head(conn)?;
        write_checkpoint_seal(conn, repo_fp, head_seq, &head_hash)?;
    }
    Ok(())
}

fn read_meta(conn: &Connection, key: &str) -> Result<Option<String>, LedgerError> {
    conn.query_row(
        "SELECT value FROM ledger_meta WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .map_err(|e| LedgerError::new("query_failed", e.to_string()))
}

fn write_meta(conn: &Connection, key: &str, value: &str) -> Result<(), LedgerError> {
    conn.execute(
        "INSERT INTO ledger_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|e| LedgerError::new("write_failed", e.to_string()))?;
    Ok(())
}

/// Returns `(head_seq, head_hash)` of the current chain head (or `(0, GENESIS_HASH)`
/// for an empty ledger, or the prune anchor if all rows were pruned).
pub(super) fn current_chain_head(conn: &Connection) -> Result<(i64, String), LedgerError> {
    let last: Option<(i64, Option<String>)> = conn
        .query_row(
            "SELECT id, row_hash FROM events ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| LedgerError::new("query_failed", e.to_string()))?;
    if let Some((id, Some(hash))) = last {
        return Ok((id, hash));
    }
    let pruned_id = read_meta(conn, META_PRUNED_THROUGH_ID)?
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let pruned_hash =
        read_meta(conn, META_PRUNED_HEAD_HASH)?.unwrap_or_else(|| GENESIS_HASH.to_string());
    Ok((pruned_id, pruned_hash))
}

/// Returns `(next_id, prev_hash)` for the next row to insert into `events`.
pub(super) fn next_chain_slot(conn: &Connection) -> Result<(i64, String), LedgerError> {
    let (head_seq, head_hash) = current_chain_head(conn)?;
    Ok((head_seq + 1, head_hash))
}

/// Appends a keychain-backed HMAC checkpoint seal to `ledger_seals`.
pub(super) fn write_checkpoint_seal(
    conn: &Connection,
    repo_fp: &str,
    seq_id: i64,
    head_hash: &str,
) -> Result<(), LedgerError> {
    let (key, source) = load_or_create_seal_key(repo_fp)?;
    let hmac_hex = seal_hmac_hex(&key, repo_fp, seq_id, head_hash);
    let now = ids::iso8601_utc(ids::now_millis());
    conn.execute(
        "INSERT INTO ledger_seals (seq_id, head_hash, hmac_sha256, sealed_at, key_source)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![seq_id, head_hash, hmac_hex, now, source],
    )
    .map_err(|e| LedgerError::new("seal_failed", e.to_string()))?;
    Ok(())
}

/// Records the prune watermark in `ledger_meta` after a controlled retention
/// delete so chain verification knows where the surviving prefix starts.
pub(super) fn record_prune_anchor(
    conn: &Connection,
    pruned_through_id: i64,
    pruned_head_hash: &str,
) -> Result<(), LedgerError> {
    write_meta(conn, META_PRUNED_THROUGH_ID, &pruned_through_id.to_string())?;
    write_meta(conn, META_PRUNED_HEAD_HASH, pruned_head_hash)?;
    Ok(())
}

/// Verifies the full SHA-256 hash chain and the latest HMAC checkpoint seal on
/// `conn`. Detects row edits, middle/tail deletions, truncations, and tampered
/// or missing seals.
pub(super) fn verify_connection(
    conn: &Connection,
    repo_fp: &str,
) -> Result<LedgerVerification, LedgerError> {
    let failed = |e: rusqlite::Error| LedgerError::new("verify_failed", e.to_string());
    if !has_column(conn, "events", "row_hash").map_err(failed)? {
        return Ok(LedgerVerification {
            ok: false,
            checked_events: 0,
            head_seq: 0,
            head_hash: GENESIS_HASH.to_string(),
            first_broken_seq: None,
            seal_valid: false,
            seal_source: None,
            error: Some("ledger predates tamper-evident hash chain schema".to_string()),
        });
    }

    let pruned_hash = if has_table(conn, "ledger_meta").map_err(failed)? {
        read_meta(conn, META_PRUNED_HEAD_HASH)?
    } else {
        None
    };
    let mut expected_prev = pruned_hash.unwrap_or_else(|| GENESIS_HASH.to_string());

    // Fetch latest seal first so we can check both its HMAC and that the chain
    // passes through the sealed (seq_id, head_hash) checkpoint.
    let latest_seal: Option<(i64, String, String, String)> =
        if has_table(conn, "ledger_seals").map_err(failed)? {
            conn.query_row(
                "SELECT seq_id, head_hash, hmac_sha256, key_source
                 FROM ledger_seals ORDER BY id DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(failed)?
        } else {
            None
        };

    let mut stmt = conn
        .prepare(
            "SELECT id, ulid, ts_utc, schema_version, repo_path, worktree_path,
                    actor_kind, actor_id, session_id, task_id, action, object,
                    argv_json, outcome, verdict_json, before_ref, after_ref,
                    duration_ms, detail_json, prev_hash, row_hash
             FROM events ORDER BY id ASC",
        )
        .map_err(failed)?;
    let mut rows = stmt.query([]).map_err(failed)?;

    let mut checked: u64 = 0;
    let mut head_seq: i64 = 0;
    let mut head_hash = expected_prev.clone();
    let mut first_broken_seq: Option<i64> = None;
    let mut error: Option<String> = None;
    let mut observed_seal_hash: Option<String> = None;

    while let Some(row) = rows.next().map_err(failed)? {
        let id: i64 = row.get(0).map_err(failed)?;
        let prev_hash: Option<String> = row.get(19).map_err(failed)?;
        let row_hash: Option<String> = row.get(20).map_err(failed)?;

        let payload = canonical_event_payload(
            &row.get::<_, String>(1).map_err(failed)?,
            &row.get::<_, String>(2).map_err(failed)?,
            row.get::<_, i64>(3).map_err(failed)?,
            &row.get::<_, String>(4).map_err(failed)?,
            row.get::<_, Option<String>>(5).map_err(failed)?.as_deref(),
            &row.get::<_, String>(6).map_err(failed)?,
            row.get::<_, Option<String>>(7).map_err(failed)?.as_deref(),
            row.get::<_, Option<String>>(8).map_err(failed)?.as_deref(),
            row.get::<_, Option<String>>(9).map_err(failed)?.as_deref(),
            &row.get::<_, String>(10).map_err(failed)?,
            row.get::<_, Option<String>>(11).map_err(failed)?.as_deref(),
            row.get::<_, Option<String>>(12).map_err(failed)?.as_deref(),
            &row.get::<_, String>(13).map_err(failed)?,
            row.get::<_, Option<String>>(14).map_err(failed)?.as_deref(),
            row.get::<_, Option<String>>(15).map_err(failed)?.as_deref(),
            row.get::<_, Option<String>>(16).map_err(failed)?.as_deref(),
            row.get::<_, Option<i64>>(17).map_err(failed)?,
            row.get::<_, Option<String>>(18).map_err(failed)?.as_deref(),
        );
        let computed = ledger_event_hash(&expected_prev, id, &payload);

        let prev_ok = prev_hash.as_deref() == Some(expected_prev.as_str());
        let hash_ok = row_hash.as_deref() == Some(computed.as_str());
        if (!prev_ok || !hash_ok) && first_broken_seq.is_none() {
            first_broken_seq = Some(id);
            error = Some(if !prev_ok {
                format!(
                    "hash chain break at seq {id}: prev_hash mismatch (possible deletion or reorder)"
                )
            } else {
                format!("hash chain mismatch at seq {id}: row content modified out of band")
            });
        }

        if let Some((seal_seq, _, _, _)) = &latest_seal {
            if id == *seal_seq {
                observed_seal_hash = row_hash.clone();
            }
        }

        expected_prev = row_hash.unwrap_or(computed);
        head_seq = id;
        head_hash = expected_prev.clone();
        checked += 1;
    }

    // Verify the latest HMAC checkpoint seal.
    let (seal_valid, seal_source) = match latest_seal {
        None => {
            if error.is_none() {
                error = Some("missing checkpoint seal in ledger_seals".to_string());
            }
            (false, None)
        }
        Some((seal_seq, seal_head, seal_hmac, source)) => {
            let key = load_seal_key_readonly(repo_fp)?;
            let hmac_ok = key.as_ref().is_some_and(|(k, _)| {
                let expected = seal_hmac_hex(k, repo_fp, seal_seq, &seal_head);
                constant_time_eq(expected.as_bytes(), seal_hmac.as_bytes())
            });
            let chain_matches_seal = if seal_seq == 0 {
                // Genesis seal on an empty ledger (or before any rows were appended).
                seal_head == GENESIS_HASH
            } else if seal_seq > head_seq {
                // Tail truncation: rows at or before `seal_seq` were deleted!
                if first_broken_seq.is_none() {
                    first_broken_seq = Some(seal_seq);
                }
                if error.is_none() {
                    error = Some(format!(
                        "ledger truncated below sealed checkpoint seq {seal_seq} (current head {head_seq})"
                    ));
                }
                false
            } else {
                match observed_seal_hash.as_deref() {
                    Some(obs) => obs == seal_head.as_str(),
                    None => {
                        // The sealed row itself was deleted or pruned past.
                        let pruned_id = read_meta(conn, META_PRUNED_THROUGH_ID)?
                            .and_then(|v| v.parse::<i64>().ok())
                            .unwrap_or(0);
                        if seal_seq <= pruned_id {
                            true
                        } else {
                            if first_broken_seq.is_none() {
                                first_broken_seq = Some(seal_seq);
                            }
                            if error.is_none() {
                                error = Some(format!(
                                    "sealed checkpoint row seq {seal_seq} is missing from events"
                                ));
                            }
                            false
                        }
                    }
                }
            };
            if !hmac_ok && error.is_none() {
                error = Some(format!(
                    "checkpoint seal HMAC verification failed at seq {seal_seq}"
                ));
                if first_broken_seq.is_none() && seal_seq > 0 {
                    first_broken_seq = Some(seal_seq);
                }
            }
            (hmac_ok && chain_matches_seal, Some(source))
        }
    };

    let ok = first_broken_seq.is_none() && seal_valid && error.is_none();
    Ok(LedgerVerification {
        ok,
        checked_events: checked,
        head_seq,
        head_hash,
        first_broken_seq,
        seal_valid,
        seal_source,
        error,
    })
}

// ── Export-cursor retention coordination & storage cap ───────────────────────

#[derive(Debug, Clone, Default, Deserialize)]
struct AuditSpaceCursor {
    #[serde(default)]
    #[allow(dead_code)]
    last_ulid: Option<String>,
    #[serde(default)]
    last_ts_utc: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct AuditUploadCursorFile {
    #[serde(default)]
    spaces: BTreeMap<String, AuditSpaceCursor>,
}

/// Export watermark derived from `audit-upload-cursor.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SpaceExportWatermark {
    /// No Space export cursors are configured (file absent or empty `spaces`).
    Unconfigured,
    /// At least one configured Space has not uploaded yet (or the cursor file
    /// could not be parsed safely): retention must not delete any rows.
    HoldAll(String),
    /// All configured Spaces have uploaded at least through this UTC timestamp;
    /// retention may only delete rows strictly older than this watermark.
    UploadedThroughTs(String),
}

pub fn audit_upload_cursor_path() -> Option<PathBuf> {
    if let Some(override_path) = std::env::var_os(AUDIT_CURSOR_PATH_ENV).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(override_path));
    }
    crate::tool_config::default_config_dir().map(|d| d.join(AUDIT_CURSOR_FILE))
}

/// Reads `audit-upload-cursor.json` and computes the oldest Space export
/// watermark so automatic retention never deletes unexported rows.
pub(super) fn read_space_export_watermark() -> Result<SpaceExportWatermark, LedgerError> {
    let Some(path) = audit_upload_cursor_path() else {
        return Ok(SpaceExportWatermark::Unconfigured);
    };
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SpaceExportWatermark::Unconfigured);
        }
        Err(e) => {
            return Err(LedgerError::new(
                "cursor_unreadable",
                format!("inspect {}: {e}", path.display()),
            ))
        }
    };
    if !meta.is_file() || meta.len() > MAX_CURSOR_FILE_BYTES {
        return Ok(SpaceExportWatermark::HoldAll(format!(
            "{} is not a regular file under 64 KiB; holding retention",
            path.display()
        )));
    }
    let file = std::fs::File::open(&path).map_err(|e| {
        LedgerError::new("cursor_unreadable", format!("open {}: {e}", path.display()))
    })?;
    let mut buf = Vec::new();
    file.take(MAX_CURSOR_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| {
            LedgerError::new("cursor_unreadable", format!("read {}: {e}", path.display()))
        })?;
    let parsed: AuditUploadCursorFile = match serde_json::from_slice(&buf) {
        Ok(p) => p,
        Err(_) => {
            return Ok(SpaceExportWatermark::HoldAll(format!(
                "{} is malformed; holding retention to protect unexported rows",
                path.display()
            )));
        }
    };
    if parsed.spaces.is_empty() {
        return Ok(SpaceExportWatermark::Unconfigured);
    }
    let mut min_ts: Option<String> = None;
    for (space_id, cursor) in &parsed.spaces {
        let Some(ts) = cursor.last_ts_utc.as_deref().filter(|s| !s.is_empty()) else {
            return Ok(SpaceExportWatermark::HoldAll(format!(
                "space '{space_id}' has not uploaded any audit events yet"
            )));
        };
        if min_ts.as_deref().is_none_or(|cur| ts < cur) {
            min_ts = Some(ts.to_string());
        }
    }
    match min_ts {
        Some(ts) => Ok(SpaceExportWatermark::UploadedThroughTs(ts)),
        None => Ok(SpaceExportWatermark::Unconfigured),
    }
}

pub fn configured_storage_cap_bytes() -> u64 {
    std::env::var(STORAGE_CAP_BYTES_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_STORAGE_CAP_BYTES)
}

/// Computes total disk usage (in bytes) of `ledger.sqlite` + `-wal` + `-shm`.
pub fn ledger_disk_usage_bytes(db_path: &Path) -> u64 {
    super::ledger_files(db_path)
        .iter()
        .filter_map(|p| std::fs::symlink_metadata(p).ok())
        .map(|m| m.len())
        .sum()
}

/// Returns a loud warning message when local ledger disk usage exceeds the
/// configurable safety cap while Space export cursors are holding back pruning.
pub(super) fn check_storage_cap_warning(db_path: &Path) -> Option<String> {
    let cap = configured_storage_cap_bytes();
    let used = ledger_disk_usage_bytes(db_path);
    if used <= cap {
        return None;
    }
    let stalled_note = match read_space_export_watermark() {
        Ok(SpaceExportWatermark::HoldAll(reason)) => {
            format!(
                " Space audit upload is stalled ({reason}); unexported rows are being preserved."
            )
        }
        Ok(SpaceExportWatermark::UploadedThroughTs(ts)) => {
            format!(" Oldest Space export cursor is at {ts}; unexported rows are being preserved.")
        }
        Ok(SpaceExportWatermark::Unconfigured) => String::new(),
        Err(e) => format!(" Audit export cursor could not be read ({}).", e.message),
    };
    Some(format!(
        "Local audit ledger disk usage ({used} bytes) exceeds safety cap ({cap} bytes).{stalled_note}"
    ))
}
