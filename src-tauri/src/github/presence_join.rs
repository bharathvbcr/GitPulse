//! Zero-knowledge relay presence joining for pull request collision checks.
//!
//! Computes HMAC-SHA256 digests matching `GitPulse-labs`'s presence protocol
//! (`"gitpulse-repo-v1\0"`, `"gitpulse-file-v1\0"`, `"gitpulse-symbol-v1\0"`)
//! so PR touched symbols can be matched against active cross-machine agent
//! heartbeats without ever sending plaintext paths or symbol names to the
//! relay server.

use crate::insights::ref_collision::RefTouchedSymbols;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use zeroize::Zeroizing;

const HMAC_BLOCK: usize = 64;
const MAX_RELAY_RESPONSE_BYTES: usize = 1024 * 1024;
const RELAY_TIMEOUT: Duration = Duration::from_secs(10);

/// RFC 2104 HMAC-SHA256 (identical to `GitPulse-labs::sync::presence::hmac_sha256`).
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = Zeroizing::new([0u8; HMAC_BLOCK]);
    if key.len() > HMAC_BLOCK {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = Zeroizing::new([0x36u8; HMAC_BLOCK]);
    let mut opad = Zeroizing::new([0x5cu8; HMAC_BLOCK]);
    for i in 0..HMAC_BLOCK {
        ipad[i] ^= block[i];
        opad[i] ^= block[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad[..]);
    inner.update(message);
    let inner = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad[..]);
    outer.update(inner);
    outer.finalize().into()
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

/// Canonical repository identity matching `GitPulse-labs::sync::presence::canonical_repo_fingerprint`
/// for a GitHub repository (`remote:github.com/<owner>/<repo>`).
pub fn github_repo_identity(host: &str, owner: &str, repo: &str) -> String {
    let host_lower = host.trim().to_ascii_lowercase();
    let owner_clean = owner.trim().trim_matches('/');
    let repo_clean = repo
        .trim()
        .trim_matches('/')
        .strip_suffix(".git")
        .unwrap_or(repo.trim().trim_matches('/'));
    format!("remote:{host_lower}/{owner_clean}/{repo_clean}")
}

/// Anonymized repository hash:
/// `HMAC-SHA256(space_key, "gitpulse-repo-v1\0" || repo_identity)`.
pub fn repo_hash_bytes(space_key: &[u8], repo_identity: &str) -> Result<String, String> {
    if space_key.is_empty() {
        return Err("space key cannot be empty".into());
    }
    if repo_identity.trim().is_empty() {
        return Err("repository identity cannot be empty".into());
    }
    let mut msg = Vec::with_capacity(17 + repo_identity.len());
    msg.extend_from_slice(b"gitpulse-repo-v1\0");
    msg.extend_from_slice(repo_identity.as_bytes());
    Ok(hex_encode(&hmac_sha256(space_key, &msg)))
}

/// Repo-scoped, salted file path hash:
/// `HMAC-SHA256(space_key, "gitpulse-file-v1\0" || repo_hash || "\0" || repo_relative_path)`.
pub fn scoped_path_hash_bytes(
    space_key: &[u8],
    repo_hash: &str,
    repo_relative_path: &str,
) -> Result<String, String> {
    validate_rel_path(repo_relative_path)?;
    if space_key.is_empty() || repo_hash.is_empty() || repo_hash.contains('\0') {
        return Err("invalid space key or repo hash".into());
    }
    let mut msg = Vec::with_capacity(18 + repo_hash.len() + repo_relative_path.len());
    msg.extend_from_slice(b"gitpulse-file-v1\0");
    msg.extend_from_slice(repo_hash.as_bytes());
    msg.push(0);
    msg.extend_from_slice(repo_relative_path.as_bytes());
    Ok(hex_encode(&hmac_sha256(space_key, &msg)))
}

/// Repo-scoped, salted symbol digest:
/// `HMAC-SHA256(space_key, "gitpulse-symbol-v1\0" || repo_hash || "\0" || repo_relative_path || "\0" || symbol_key)`.
///
/// Matches `GitPulse-labs::sync::presence::scoped_symbol_hash_bytes` byte-for-byte.
pub fn scoped_symbol_hash_bytes(
    space_key: &[u8],
    repo_hash: &str,
    repo_relative_path: &str,
    symbol_key: &str,
) -> Result<String, String> {
    validate_rel_path(repo_relative_path)?;
    let sym = symbol_key.trim();
    if space_key.is_empty()
        || repo_hash.is_empty()
        || repo_hash.contains('\0')
        || sym.is_empty()
        || sym.contains('\0')
    {
        return Err("invalid symbol hash inputs".into());
    }
    let mut msg = Vec::with_capacity(21 + repo_hash.len() + repo_relative_path.len() + sym.len());
    msg.extend_from_slice(b"gitpulse-symbol-v1\0");
    msg.extend_from_slice(repo_hash.as_bytes());
    msg.push(0);
    msg.extend_from_slice(repo_relative_path.as_bytes());
    msg.push(0);
    msg.extend_from_slice(sym.as_bytes());
    Ok(hex_encode(&hmac_sha256(space_key, &msg)))
}

fn validate_rel_path(path: &str) -> Result<(), String> {
    let bad = path.is_empty()
        || path.contains('\\')
        || path.contains('\0')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if bad {
        return Err(format!("invalid repository-relative path: {path:?}"));
    }
    Ok(())
}

/// One active lane returned by `GET /v1/spaces/{space_id}/presence`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayLaneSnapshot {
    pub lane: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_hash: Option<String>,
    #[serde(default)]
    pub files_touched_hashes: Vec<String>,
    #[serde(default)]
    pub symbols_touched_hashes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
}

/// One active member in a team relay space snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayMemberSnapshot {
    #[serde(default)]
    pub account: String,
    pub login: String,
    pub device_id: String,
    #[serde(default)]
    pub lanes: Vec<RelayLaneSnapshot>,
    #[serde(default)]
    pub at: String,
}

/// Snapshot returned by `GET /v1/spaces/{space_id}/presence`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayPresenceSnapshot {
    #[serde(default)]
    pub members: Vec<RelayMemberSnapshot>,
    #[serde(default)]
    pub ttl_seconds: u64,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// Granularity of a matched PR-to-live-agent overlap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveAgentOverlapKind {
    /// Confirmed match on an HMAC symbol digest (`scoped_symbol_hash_bytes`).
    SharedSymbol,
    /// Degraded match on an HMAC file path digest (`scoped_path_hash_bytes`)
    /// because either the PR or the live agent lacked symbol hashes.
    FileLevelFallback,
}

/// One resolved overlap between a PR and a live cross-machine agent session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LiveAgentOverlap {
    pub path: String,
    pub kind: LiveAgentOverlapKind,
    pub symbol: Option<String>,
    pub teammate_login: String,
    pub device_id: String,
    pub lane: String,
    pub branch: Option<String>,
    pub agent_base_sha: Option<String>,
    /// True when the agent's `base_sha` matches the PR's merge-base OID.
    pub base_sha_matches: Option<bool>,
    pub line_start: u32,
    pub line_end: u32,
}

/// Outcome of joining a PR's touched symbols against the team relay space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PresenceJoinReport {
    /// Relay presence was queried and matched.
    Available {
        space_id: String,
        overlaps: Vec<LiveAgentOverlap>,
    },
    /// Relay presence was not configured or could not be queried.
    /// Surfaced explicitly in the Check Run summary so teams know live-agent
    /// coverage was degraded.
    Unavailable { reason: String },
}

impl PresenceJoinReport {
    pub fn has_symbol_overlap(&self) -> bool {
        match self {
            Self::Available { overlaps, .. } => overlaps
                .iter()
                .any(|o| o.kind == LiveAgentOverlapKind::SharedSymbol),
            Self::Unavailable { .. } => false,
        }
    }

    pub fn has_file_fallback_overlap(&self) -> bool {
        match self {
            Self::Available { overlaps, .. } => overlaps
                .iter()
                .any(|o| o.kind == LiveAgentOverlapKind::FileLevelFallback),
            Self::Unavailable { .. } => false,
        }
    }

    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable { .. })
    }
}

/// Space configuration binding a GitHub repository to a zero-knowledge relay
/// space. The space key stays strictly inside the webhook service and is never
/// sent to the relay.
#[derive(Clone)]
pub struct RepoSpaceBinding {
    pub space_id: String,
    pub space_key: Zeroizing<Vec<u8>>,
}

/// Trait for fetching active relay presence snapshots (real HTTP or test fake).
pub trait RelayPresenceProvider: Send + Sync {
    fn fetch_snapshot<'a>(
        &'a self,
        space_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<RelayPresenceSnapshot, CommandError>> + Send + 'a>>;
}

/// HTTP client for fetching `GET /v1/spaces/{space_id}/presence` from a relay.
pub struct HttpRelayPresenceProvider {
    base_url: url::Url,
    bearer_token: Option<Zeroizing<String>>,
    client: reqwest::Client,
}

impl HttpRelayPresenceProvider {
    pub fn new(
        base_url: url::Url,
        bearer_token: Option<Zeroizing<String>>,
        allow_insecure_loopback: bool,
    ) -> Result<Self, CommandError> {
        let is_https = base_url.scheme() == "https";
        let is_loopback = matches!(base_url.host_str(), Some("127.0.0.1" | "localhost" | "::1"));
        if !is_https && !(allow_insecure_loopback && is_loopback) {
            return Err("Relay URL must use https://".into());
        }
        let tls = crate::remote::tunnel::relay_tls_client_config()
            .map_err(|e| CommandError::from(format!("Relay TLS init failed: {e}")))?;
        let mut builder = reqwest::Client::builder()
            .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(RELAY_TIMEOUT)
            .user_agent(concat!("Waylode-GitHubApp/", env!("CARGO_PKG_VERSION")));
        if !allow_insecure_loopback {
            builder = builder.https_only(true);
        }
        let client = builder
            .build()
            .map_err(|e| CommandError::from(format!("Failed to build relay client: {e}")))?;
        Ok(Self {
            base_url,
            bearer_token,
            client,
        })
    }
}

impl RelayPresenceProvider for HttpRelayPresenceProvider {
    fn fetch_snapshot<'a>(
        &'a self,
        space_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<RelayPresenceSnapshot, CommandError>> + Send + 'a>>
    {
        Box::pin(async move {
            let mut url = self.base_url.clone();
            url.set_path(&format!(
                "{}/v1/spaces/{space_id}/presence",
                self.base_url.path().trim_end_matches('/')
            ));
            let mut req = self.client.get(url).header("Accept", "application/json");
            if let Some(ref tok) = self.bearer_token {
                req = req.header("Authorization", format!("Bearer {}", tok.as_str()));
            }
            let mut resp = req
                .send()
                .await
                .map_err(|e| CommandError::from(format!("Relay presence request failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(
                    format!("Relay presence returned HTTP {}", resp.status().as_u16()).into(),
                );
            }
            let mut buf = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| CommandError::from(format!("Relay read failed: {e}")))?
            {
                if buf.len().saturating_add(chunk.len()) > MAX_RELAY_RESPONSE_BYTES {
                    return Err("Relay presence snapshot exceeded 1 MiB cap".into());
                }
                buf.extend_from_slice(&chunk);
            }
            serde_json::from_slice::<RelayPresenceSnapshot>(&buf)
                .map_err(|e| CommandError::from(format!("Invalid relay presence JSON: {e}")))
        })
    }
}

/// Joins a PR's touched files & symbols against a zero-knowledge relay presence
/// snapshot for the same repository space.
///
/// - When both the PR and a teammate's live lane carry symbol digests, matches
///   on `scoped_symbol_hash_bytes` (`LiveAgentOverlapKind::SharedSymbol`).
/// - When either side lacks symbol digests for an overlapping file, falls back
///   explicitly to `scoped_path_hash_bytes` (`LiveAgentOverlapKind::FileLevelFallback`).
/// - Plaintext file paths and symbol names never leave this function.
pub fn join_pr_with_relay_snapshot(
    space_id: &str,
    space_key: &[u8],
    repo_identity: &str,
    pr_touched: &RefTouchedSymbols,
    snapshot: &RelayPresenceSnapshot,
) -> PresenceJoinReport {
    let Ok(repo_hash) = repo_hash_bytes(space_key, repo_identity) else {
        return PresenceJoinReport::Unavailable {
            reason: "invalid space key or repository identity for relay presence".into(),
        };
    };

    #[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
    struct LaneParty {
        login: String,
        device_id: String,
        lane: String,
        branch: Option<String>,
        base_sha: Option<String>,
        has_symbol_hashes: bool,
    }

    let mut by_symbol_hash: BTreeMap<String, BTreeSet<LaneParty>> = BTreeMap::new();
    let mut by_file_hash: BTreeMap<String, BTreeSet<LaneParty>> = BTreeMap::new();

    for member in &snapshot.members {
        let login = sanitize_label(&member.login, 64);
        if login.is_empty() {
            continue;
        }
        let device_id = sanitize_label(&member.device_id, 128);
        for lane in &member.lanes {
            if let Some(ref rh) = lane.repo_hash {
                if rh != &repo_hash {
                    continue;
                }
            }
            let lane_label = sanitize_label(&lane.lane, 64);
            let branch = non_empty_label(&lane.branch, 64);
            let base_sha = lane
                .base_sha
                .as_deref()
                .map(str::trim)
                .filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_string);
            let party = LaneParty {
                login: login.clone(),
                device_id: device_id.clone(),
                lane: lane_label,
                branch,
                base_sha,
                has_symbol_hashes: !lane.symbols_touched_hashes.is_empty(),
            };
            for sh in &lane.symbols_touched_hashes {
                by_symbol_hash
                    .entry(sh.clone())
                    .or_default()
                    .insert(party.clone());
            }
            for fh in &lane.files_touched_hashes {
                by_file_hash
                    .entry(fh.clone())
                    .or_default()
                    .insert(party.clone());
            }
        }
    }

    let mut overlaps = BTreeSet::new();

    for path in &pr_touched.changed_paths {
        let (line_start, line_end) = pr_touched
            .annotation_lines_by_path
            .get(path)
            .copied()
            .unwrap_or((1, 1));

        let mut symbol_matched_parties: BTreeSet<(String, String, String)> = BTreeSet::new();

        if let Some(symbols) = pr_touched.symbols_by_path.get(path) {
            for sym in symbols {
                if let Ok(sh) = scoped_symbol_hash_bytes(space_key, &repo_hash, path, sym) {
                    if let Some(parties) = by_symbol_hash.get(&sh) {
                        for p in parties {
                            symbol_matched_parties.insert((
                                p.login.clone(),
                                p.device_id.clone(),
                                p.lane.clone(),
                            ));
                            let base_sha_matches = p
                                .base_sha
                                .as_deref()
                                .filter(|_| !pr_touched.base_oid.is_empty())
                                .map(|b| b.eq_ignore_ascii_case(&pr_touched.base_oid));
                            overlaps.insert(LiveAgentOverlap {
                                path: path.clone(),
                                kind: LiveAgentOverlapKind::SharedSymbol,
                                symbol: Some(sym.clone()),
                                teammate_login: p.login.clone(),
                                device_id: p.device_id.clone(),
                                lane: p.lane.clone(),
                                branch: p.branch.clone(),
                                agent_base_sha: p.base_sha.clone(),
                                base_sha_matches,
                                line_start,
                                line_end,
                            });
                        }
                    }
                }
            }
        }

        // File-level fallback: report when either the PR lacks symbol extraction
        // for this path OR the live agent only published file-level hashes.
        let pr_has_symbols = pr_touched
            .symbols_by_path
            .get(path)
            .is_some_and(|v| !v.is_empty());
        if let Ok(fh) = scoped_path_hash_bytes(space_key, &repo_hash, path) {
            if let Some(parties) = by_file_hash.get(&fh) {
                for p in parties {
                    let key = (p.login.clone(), p.device_id.clone(), p.lane.clone());
                    if symbol_matched_parties.contains(&key) {
                        continue;
                    }
                    // If both sides had symbol hashes and none matched, they touched
                    // disjoint symbols in the same file — skip false-positive file warning
                    // unless base SHAs diverged.
                    let base_sha_matches = p
                        .base_sha
                        .as_deref()
                        .filter(|_| !pr_touched.base_oid.is_empty())
                        .map(|b| b.eq_ignore_ascii_case(&pr_touched.base_oid));
                    if pr_has_symbols && p.has_symbol_hashes && base_sha_matches != Some(false) {
                        continue;
                    }
                    overlaps.insert(LiveAgentOverlap {
                        path: path.clone(),
                        kind: LiveAgentOverlapKind::FileLevelFallback,
                        symbol: None,
                        teammate_login: p.login.clone(),
                        device_id: p.device_id.clone(),
                        lane: p.lane.clone(),
                        branch: p.branch.clone(),
                        agent_base_sha: p.base_sha.clone(),
                        base_sha_matches,
                        line_start,
                        line_end,
                    });
                }
            }
        }
    }

    PresenceJoinReport::Available {
        space_id: space_id.to_string(),
        overlaps: overlaps.into_iter().collect(),
    }
}

fn sanitize_label(raw: &str, max_len: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_len)
        .collect()
}

fn non_empty_label(raw: &str, max_len: usize) -> Option<String> {
    let s = sanitize_label(raw, max_len);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_digest_matches_zero_knowledge_and_isolates_spaces_and_repos() {
        let key_a = b"space-key-alpha-0123456789abcdef";
        let key_b = b"space-key-bravo-0123456789abcdef";
        let repo_id = github_repo_identity("github.com", "Acme", "App.git");
        assert_eq!(repo_id, "remote:github.com/Acme/App");

        let r_a = repo_hash_bytes(key_a, &repo_id).unwrap();
        let r_b = repo_hash_bytes(key_b, &repo_id).unwrap();
        assert_eq!(r_a.len(), 64);
        assert_ne!(r_a, r_b);

        let s1 = scoped_symbol_hash_bytes(key_a, &r_a, "src/auth.rs", "login").unwrap();
        let s2 = scoped_symbol_hash_bytes(key_a, &r_a, "src/auth.rs", "logout").unwrap();
        let s3 = scoped_symbol_hash_bytes(key_b, &r_b, "src/auth.rs", "login").unwrap();
        assert_eq!(s1.len(), 64);
        assert_ne!(s1, s2);
        assert_ne!(s1, s3);
    }

    #[test]
    fn join_matches_symbol_overlaps_and_degrades_for_file_only_agents() {
        let key = b"space-key-shared-0123456789abcde";
        let repo_id = github_repo_identity("github.com", "acme", "repo");
        let repo_hash = repo_hash_bytes(key, &repo_id).unwrap();
        let base_sha = "1111111111111111111111111111111111111111".to_string();

        let sym_login = scoped_symbol_hash_bytes(key, &repo_hash, "src/auth.rs", "login").unwrap();
        let file_auth = scoped_path_hash_bytes(key, &repo_hash, "src/auth.rs").unwrap();
        let file_cfg = scoped_path_hash_bytes(key, &repo_hash, "config.toml").unwrap();

        let snapshot = RelayPresenceSnapshot {
            ttl_seconds: 120,
            capabilities: vec!["symbol_presence".into()],
            members: vec![
                RelayMemberSnapshot {
                    account: "acct_alice".into(),
                    login: "alice".into(),
                    device_id: "dev_alice_mbp".into(),
                    at: "2026-12-09T10:00:00Z".into(),
                    lanes: vec![RelayLaneSnapshot {
                        lane: "l-0123456789abcdef".into(),
                        branch: "feat/oauth".into(),
                        repo_hash: Some(repo_hash.clone()),
                        files_touched_hashes: vec![file_auth.clone()],
                        symbols_touched_hashes: vec![sym_login],
                        base_sha: Some(base_sha.clone()),
                    }],
                },
                RelayMemberSnapshot {
                    account: "acct_bob".into(),
                    login: "bob".into(),
                    device_id: "dev_bob_linux".into(),
                    at: "2026-12-09T10:00:00Z".into(),
                    lanes: vec![RelayLaneSnapshot {
                        lane: "l-fedcba9876543210".into(),
                        branch: String::new(),
                        repo_hash: Some(repo_hash),
                        files_touched_hashes: vec![file_cfg],
                        symbols_touched_hashes: Vec::new(),
                        base_sha: None,
                    }],
                },
            ],
        };

        let mut pr_touched = RefTouchedSymbols {
            base_oid: base_sha.clone(),
            head_oid: "2222222222222222222222222222222222222222".into(),
            changed_paths: vec!["src/auth.rs".into(), "config.toml".into()],
            ..RefTouchedSymbols::default()
        };
        pr_touched
            .symbols_by_path
            .insert("src/auth.rs".into(), vec!["login".into()]);
        pr_touched
            .file_only_paths
            .insert("config.toml".into(), "unsupported language".into());
        pr_touched
            .annotation_lines_by_path
            .insert("src/auth.rs".into(), (12, 18));
        pr_touched
            .annotation_lines_by_path
            .insert("config.toml".into(), (4, 5));

        let report = join_pr_with_relay_snapshot("sp_1", key, &repo_id, &pr_touched, &snapshot);
        assert!(report.has_symbol_overlap());
        assert!(report.has_file_fallback_overlap());
        let PresenceJoinReport::Available { overlaps, .. } = report else {
            panic!("expected Available");
        };
        assert_eq!(overlaps.len(), 2);
        let sym_hit = overlaps
            .iter()
            .find(|o| o.path == "src/auth.rs")
            .expect("symbol overlap");
        assert_eq!(sym_hit.kind, LiveAgentOverlapKind::SharedSymbol);
        assert_eq!(sym_hit.symbol.as_deref(), Some("login"));
        assert_eq!(sym_hit.teammate_login, "alice");
        assert_eq!(sym_hit.base_sha_matches, Some(true));
        assert_eq!((sym_hit.line_start, sym_hit.line_end), (12, 18));

        let file_hit = overlaps
            .iter()
            .find(|o| o.path == "config.toml")
            .expect("file fallback overlap");
        assert_eq!(file_hit.kind, LiveAgentOverlapKind::FileLevelFallback);
        assert_eq!(file_hit.symbol, None);
        assert_eq!(file_hit.teammate_login, "bob");
    }
}
