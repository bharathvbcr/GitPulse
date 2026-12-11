//! Remote control plane host modules for `wayloded --relay`.
//!
//! All Noise `IK` E2EE, 1024-bit sliding replay windows, Ed25519 WS signing,
//! `DeviceCertificate` v2, `SignedRevocationList`, hardware P-256 approval &
//! steering verification, and canonical JSON hashing delegate strictly to the
//! single audited `waylode-protocol` crate (Opus R1/M4/#31).

pub mod codex_app_server;
pub mod config;
pub mod manvi_tickets;
pub mod pty_gate;
pub mod ptyd_handoff;
pub mod revocations;
pub mod tunnel;

#[cfg(test)]
mod tests;

use crate::alerts::approval_broker::TrustedApprovalKeyStore;
use config::{
    acquire_relay_lock, discover_trusted_repositories, evaluate_relay_gate, EffectiveRelayConfig,
    KeychainStatus, RemoteControlConfig, Tier, EXIT_CODE_FREE_OR_DISABLED,
};
use revocations::{
    PlatformTrustAnchor, RevocationCache, TrustAnchorError, TrustAnchorProvider,
    DEFAULT_REVOCATION_STALE_TTL,
};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tunnel::{
    now_unix_ms, now_unix_secs, run_host_tunnel_once_with_lifecycle, sign_relay_request,
    write_remote_approval_state, HostNoiseManager, HostTunnelParams, ReconnectBackoff,
    RemoteApprovalState, StaticInboxSnapshotProvider, TunnelLifecycleOptions, TunnelSessionEnd,
    DEFAULT_TUNNEL_LIFECYCLE_CHECK_INTERVAL,
};
use waylode_protocol::crypto::verify_short_lived_device_certificate;
use waylode_protocol::wire::{DeviceCertificate, SignedRevocationList};

/// Default lead time before a short-lived enterprise OIDC `DeviceCertificate`
/// expires at which the relay host attempts proactive renewal (120 seconds).
pub const DEFAULT_CERT_RENEW_BEFORE_SECS: i64 = 120;

/// Relay HTTP endpoint path for fetching the latest `SignedRevocationList`.
pub const RELAY_REVOCATIONS_PATH: &str = "/v1/identity/revocations";

/// Relay HTTP endpoint path for renewing a short-lived enterprise OIDC `DeviceCertificate` v2.
pub const RELAY_OIDC_CERT_RENEW_PATH: &str = "/v1/enterprise/oidc/device-cert";

/// Request payload for renewing a short-lived OIDC `DeviceCertificate` v2.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcCertRenewalRequest {
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
}

/// Async client abstraction for fetching `SignedRevocationList` updates and
/// renewing short-lived enterprise OIDC `DeviceCertificate`s from `gitpulse-relay`.
pub trait RelayLifecycleClient: Send + Sync {
    fn fetch_revocation_list<'a>(
        &'a self,
        host_device_id: &'a str,
        ed25519_seed: &'a [u8; 32],
    ) -> Pin<Box<dyn Future<Output = Result<SignedRevocationList, String>> + Send + 'a>>;

    fn renew_short_lived_cert<'a>(
        &'a self,
        host_device_id: &'a str,
        org_id: Option<&'a str>,
        ed25519_seed: &'a [u8; 32],
    ) -> Pin<Box<dyn Future<Output = Result<DeviceCertificate, String>> + Send + 'a>>;
}

/// Converts a relay WebSocket URL to its corresponding HTTP(S) origin without
/// embedding cleartext scheme literals.
fn relay_http_base_url(relay_url: &str) -> Result<String, String> {
    let mut parsed =
        url::Url::parse(relay_url.trim()).map_err(|e| format!("invalid relay url: {e}"))?;
    let next_scheme = match parsed.scheme() {
        "wss" | "https" => "https",
        "http" => "http",
        other if other.eq_ignore_ascii_case("ws") => "http",
        other => return Err(format!("unsupported relay scheme '{other}'")),
    };
    parsed
        .set_scheme(next_scheme)
        .map_err(|()| "failed to normalize relay HTTP scheme".to_string())?;
    parsed.set_path("");
    parsed.set_query(None);
    parsed.set_fragment(None);
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Production HTTP client talking to `gitpulse-relay` for SRL refreshes and
/// short-lived enterprise OIDC certificate renewal.
pub struct HttpRelayLifecycleClient {
    http_base: String,
    client: reqwest::Client,
}

impl HttpRelayLifecycleClient {
    pub fn new(relay_url: &str) -> Result<Self, String> {
        let http_base = relay_http_base_url(relay_url)?;
        let tls = tunnel::relay_tls_client_config()?;
        let client = reqwest::Client::builder()
            .use_preconfigured_tls((*tls).clone())
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("build relay http client: {e}"))?;
        Ok(Self { http_base, client })
    }
}

impl RelayLifecycleClient for HttpRelayLifecycleClient {
    fn fetch_revocation_list<'a>(
        &'a self,
        host_device_id: &'a str,
        ed25519_seed: &'a [u8; 32],
    ) -> Pin<Box<dyn Future<Output = Result<SignedRevocationList, String>> + Send + 'a>> {
        Box::pin(async move {
            let headers = sign_relay_request(
                host_device_id,
                ed25519_seed,
                "GET",
                RELAY_REVOCATIONS_PATH,
                now_unix_ms(),
                &[],
            )
            .map_err(|e| format!("sign revocation request: {e}"))?;
            let url = format!("{}{}", self.http_base, RELAY_REVOCATIONS_PATH);
            let mut req = self.client.get(&url);
            for (k, v) in headers.pairs() {
                req = req.header(k, v);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("fetch revocation list: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "revocation list fetch failed with HTTP {}",
                    resp.status()
                ));
            }
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| format!("read revocation list body: {e}"))?;
            serde_json::from_slice(&bytes).map_err(|e| format!("parse revocation list: {e}"))
        })
    }

    fn renew_short_lived_cert<'a>(
        &'a self,
        host_device_id: &'a str,
        org_id: Option<&'a str>,
        ed25519_seed: &'a [u8; 32],
    ) -> Pin<Box<dyn Future<Output = Result<DeviceCertificate, String>> + Send + 'a>> {
        Box::pin(async move {
            let payload = OidcCertRenewalRequest {
                device_id: host_device_id.to_string(),
                org_id: org_id.map(str::to_string),
            };
            let body = serde_json::to_vec(&payload)
                .map_err(|e| format!("serialize renew request: {e}"))?;
            let headers = sign_relay_request(
                host_device_id,
                ed25519_seed,
                "POST",
                RELAY_OIDC_CERT_RENEW_PATH,
                now_unix_ms(),
                &body,
            )
            .map_err(|e| format!("sign cert renewal request: {e}"))?;
            let url = format!("{}{}", self.http_base, RELAY_OIDC_CERT_RENEW_PATH);
            let mut req = self
                .client
                .post(&url)
                .header("Content-Type", "application/json")
                .body(body);
            for (k, v) in headers.pairs() {
                req = req.header(k, v);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("renew short-lived cert: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "short-lived cert renewal denied with HTTP {}",
                    resp.status()
                ));
            }
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| format!("read renewed cert body: {e}"))?;
            serde_json::from_slice(&bytes).map_err(|e| format!("parse renewed cert: {e}"))
        })
    }
}

/// Configuration for [`run_relay_tunnel_loop`].
pub struct RelayLoopConfig {
    pub host_device_id: String,
    pub require_short_lived_cert: bool,
    pub initial_host_cert: Option<DeviceCertificate>,
    pub initial_peer_certs: Vec<DeviceCertificate>,
    pub renew_before_secs: i64,
    pub lifecycle_check_interval: Duration,
}

impl RelayLoopConfig {
    pub fn for_effective(effective: &EffectiveRelayConfig, host_device_id: String) -> Self {
        Self {
            host_device_id,
            require_short_lived_cert: effective.tier == Tier::Enterprise,
            initial_host_cert: None,
            initial_peer_certs: Vec::new(),
            renew_before_secs: DEFAULT_CERT_RENEW_BEFORE_SECS,
            lifecycle_check_interval: DEFAULT_TUNNEL_LIFECYCLE_CHECK_INTERVAL,
        }
    }
}

/// Runs the production live relay tunnel loop:
/// 1. Wires [`TrustedApprovalKeyStore`] (`set_identity_pub_ed25519`,
///    `install_revocation_list`, `enroll_device_cert`).
/// 2. Refreshes `SignedRevocationList` from the relay and installs it into both
///    `RevocationCache` and `TrustedApprovalKeyStore`.
/// 3. Renews short-lived enterprise OIDC `DeviceCertificate`s before expiry and
///    fails closed (`RemoteApprovalState::ReleasedToNative`) if renewal is denied
///    or the certificate expires.
/// 4. Runs [`run_host_tunnel_once_with_lifecycle`], reconnecting with jittered
///    backoff on transient disconnects and immediately releasing holds & stopping
///    on WS close `4003` (`RevokedOrDowngraded`), `CertExpired`, or `KeychainLocked`.
#[allow(clippy::too_many_arguments)]
pub async fn run_relay_tunnel_loop(
    config_dir: &Path,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
    lifecycle_client: &dyn RelayLifecycleClient,
    approval_keys: Arc<TrustedApprovalKeyStore>,
    loop_cfg: RelayLoopConfig,
    mut shutdown: watch::Receiver<bool>,
) -> TunnelSessionEnd {
    let identity_pub = match trust.pinned_identity_key_ed25519() {
        Ok(pk) => pk,
        Err(err) => {
            let reason = format!("trust_anchor_unavailable: {err}");
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: reason.clone(),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return TunnelSessionEnd::KeychainLocked(reason);
        }
    };
    approval_keys.set_identity_pub_ed25519(identity_pub);

    let revocations = Arc::new(Mutex::new(RevocationCache::new(
        identity_pub,
        DEFAULT_REVOCATION_STALE_TTL,
    )));
    let noise_mgr = Arc::new(Mutex::new(HostNoiseManager::new(
        loop_cfg.host_device_id.clone(),
        1,
    )));
    let snapshot_provider = StaticInboxSnapshotProvider::default();
    let mut current_host_cert = loop_cfg.initial_host_cert;
    let mut backoff = ReconnectBackoff::default();

    loop {
        if *shutdown.borrow() {
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: "daemon_stopped".into(),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return TunnelSessionEnd::Shutdown;
        }

        let seed = match trust.host_device_ed25519_seed() {
            Ok(s) => s,
            Err(err) => {
                let reason = format!("keychain_locked: {err}");
                let _ = write_remote_approval_state(
                    config_dir,
                    &RemoteApprovalState::ReleasedToNative {
                        reason: reason.clone(),
                        updated_at_ms: now_unix_ms(),
                    },
                );
                return TunnelSessionEnd::KeychainLocked(reason);
            }
        };

        let now_secs = now_unix_secs();
        // 1. Refresh SignedRevocationList and install into RevocationCache + TrustedApprovalKeyStore.
        match lifecycle_client
            .fetch_revocation_list(&loop_cfg.host_device_id, &seed)
            .await
        {
            Ok(srl) => {
                let update_res = {
                    let mut rev = revocations
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    rev.update(srl.clone(), now_secs)
                };
                if let Err(err) = update_res {
                    log::warn!(target: "wayloded", "rejected revocation list from relay: {err}");
                } else {
                    if let Err(err) = approval_keys.install_revocation_list(srl.clone(), now_secs) {
                        log::warn!(target: "wayloded", "failed to install SRL into approval broker: {err}");
                    }
                    // Enroll known peer device certificates once SRL is verified & installed.
                    for peer_cert in &loop_cfg.initial_peer_certs {
                        let _ = approval_keys.enroll_device_cert(peer_cert.clone(), now_secs);
                    }
                    if srl
                        .revoked_device_ids
                        .iter()
                        .any(|id| id == &loop_cfg.host_device_id)
                    {
                        let _ = write_remote_approval_state(
                            config_dir,
                            &RemoteApprovalState::ReleasedToNative {
                                reason: "host_device_revoked".into(),
                                updated_at_ms: now_unix_ms(),
                            },
                        );
                        return TunnelSessionEnd::RevokedOrDowngraded("host_device_revoked".into());
                    }
                }
            }
            Err(err) => {
                log::warn!(target: "wayloded", "revocation list refresh failed: {err}");
            }
        }

        // 2. Enforce and proactively renew short-lived enterprise OIDC device cert before expiry.
        if loop_cfg.require_short_lived_cert || current_host_cert.is_some() {
            let needs_renewal = match &current_host_cert {
                None => true,
                Some(cert) => {
                    now_secs.saturating_add(loop_cfg.renew_before_secs) >= cert.expires_at
                }
            };
            if needs_renewal {
                match lifecycle_client
                    .renew_short_lived_cert(
                        &loop_cfg.host_device_id,
                        effective.org_id.as_deref(),
                        &seed,
                    )
                    .await
                {
                    Ok(renewed) => {
                        let verify_res = {
                            let rev = revocations
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            rev.enforced_policy(now_secs).and_then(|policy| {
                                verify_short_lived_device_certificate(
                                    &renewed,
                                    &identity_pub,
                                    policy,
                                    now_secs,
                                )
                            })
                        };
                        match verify_res {
                            Ok(()) => {
                                current_host_cert = Some(renewed);
                            }
                            Err(err) => {
                                log::error!(
                                    target: "wayloded",
                                    "renewed short-lived device cert failed verification: {err}"
                                );
                                let _ = write_remote_approval_state(
                                    config_dir,
                                    &RemoteApprovalState::ReleasedToNative {
                                        reason: format!("device_cert_renewal_invalid: {err}"),
                                        updated_at_ms: now_unix_ms(),
                                    },
                                );
                                return TunnelSessionEnd::CertExpired(err.to_string());
                            }
                        }
                    }
                    Err(err) => {
                        let still_valid = current_host_cert
                            .as_ref()
                            .is_some_and(|c| now_secs < c.expires_at);
                        if !still_valid {
                            let reason = format!("device_cert_renewal_denied: {err}");
                            let _ = write_remote_approval_state(
                                config_dir,
                                &RemoteApprovalState::ReleasedToNative {
                                    reason: reason.clone(),
                                    updated_at_ms: now_unix_ms(),
                                },
                            );
                            return TunnelSessionEnd::CertExpired(reason);
                        }
                        log::warn!(
                            target: "wayloded",
                            "proactive short-lived cert renewal failed (will fail closed at expiry): {err}"
                        );
                    }
                }
            }
        }

        let host_cert_expires_at = current_host_cert.as_ref().map(|c| c.expires_at);
        // Compute a deadline to proactively renew before expiry while connected.
        let proactive_renew_at = host_cert_expires_at
            .map(|exp| exp.saturating_sub(loop_cfg.renew_before_secs).max(now_secs));

        let params = HostTunnelParams {
            relay_url: effective.relay_url.clone(),
            host_device_id: loop_cfg.host_device_id.clone(),
            state_dir: config_dir.to_path_buf(),
            after_epoch: noise_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .host_epoch(),
            after_seq: 0,
        };
        let lifecycle_opts = TunnelLifecycleOptions {
            host_cert_expires_at,
            check_interval: loop_cfg.lifecycle_check_interval,
            approval_keys: Some(Arc::clone(&approval_keys)),
        };

        let end = run_host_tunnel_once_with_lifecycle(
            &params,
            trust,
            &revocations,
            &noise_mgr,
            &snapshot_provider,
            &lifecycle_opts,
            None,
            None,
            shutdown.clone(),
        )
        .await;

        match end {
            TunnelSessionEnd::RevokedOrDowngraded(reason) => {
                return TunnelSessionEnd::RevokedOrDowngraded(reason);
            }
            TunnelSessionEnd::KeychainLocked(reason) => {
                return TunnelSessionEnd::KeychainLocked(reason);
            }
            TunnelSessionEnd::Shutdown => {
                return TunnelSessionEnd::Shutdown;
            }
            TunnelSessionEnd::CertExpired(reason) => {
                // Attempt one immediate renewal if we hadn't just failed renewal;
                // if denied, fail closed and exit.
                if proactive_renew_at.is_some_and(|t| now_unix_secs() < t) {
                    continue;
                }
                return TunnelSessionEnd::CertExpired(reason);
            }
            TunnelSessionEnd::RevocationStale => {
                let delay = backoff.next_delay();
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            return TunnelSessionEnd::Shutdown;
                        }
                    }
                }
            }
            TunnelSessionEnd::GoingAway(_) | TunnelSessionEnd::TransportError(_) => {
                let delay = backoff.next_delay();
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            return TunnelSessionEnd::Shutdown;
                        }
                    }
                }
            }
        }
    }
}

/// Derives a stable host device identifier from the pinned host Ed25519 seed
/// when no explicit device ID is configured.
fn derive_host_device_id(trust: &dyn TrustAnchorProvider) -> String {
    match trust.host_device_ed25519_seed() {
        Ok(seed) => {
            let pub_bytes = waylode_protocol::crypto::ed25519_public_from_secret(&seed);
            let hex: String = pub_bytes[..8].iter().map(|b| format!("{b:02x}")).collect();
            format!("host-{hex}")
        }
        Err(_) => "host-local".to_string(),
    }
}

/// Structured NDJSON status report emitted by `wayloded --relay` on startup
/// or `--once` health probe.
#[derive(Debug, Clone, Serialize)]
pub struct RelayStartupReport {
    pub mode: &'static str,
    pub tier: &'static str,
    pub relay_url: String,
    pub org_id: Option<String>,
    pub trusted_repos: usize,
    pub skipped_untrusted_repos: usize,
    pub keychain_status: KeychainStatus,
    pub pty_input_entitled: bool,
    pub status: String,
}

/// Production entrypoint for `wayloded --relay`.
///
/// Always enforces:
/// 1. **Hard Free/Local Invariant:** checks [`evaluate_relay_gate`] BEFORE
///    acquiring any lock or opening any Unix/network socket; exits **`4`** on
///    `free` tier or when `remote_control_enabled == false`.
/// 2. **Production Trust Anchor Invariant (Opus #15 & #31):** loads the
///    OS-backed [`PlatformTrustAnchor`] (macOS Data Protection Keychain Access
///    Group / Linux Secret Service) and NEVER falls back to an in-memory or
///    agent-writable file anchor. If no real platform trust anchor is
///    provisioned or the Keychain is locked, refuses with exit **`4`** and
///    emits `trust_anchor_unavailable` / `keychain_locked`.
pub fn run_relay_mode(
    config_dir: &Path,
    once: bool,
    pinned_org_key: Option<&ed25519_dalek::VerifyingKey>,
) -> i32 {
    let cfg = match RemoteControlConfig::load_from_dir(config_dir) {
        Ok(cfg) => cfg,
        Err(err) => {
            log::error!(target: "wayloded", "failed to load remote-control config: {err}");
            return 1;
        }
    };

    let effective: EffectiveRelayConfig =
        match evaluate_relay_gate(&cfg, pinned_org_key, now_unix_secs()) {
            Ok(effective) => effective,
            Err(refusal) => {
                log::error!(target: "wayloded", "{refusal}");
                return refusal.exit_code();
            }
        };

    // Production trust anchor ONLY — never falls back to an in-memory anchor!
    let platform_trust = PlatformTrustAnchor::new(&effective.keychain_access_group);
    run_relay_with_trust_anchor(config_dir, once, &effective, &platform_trust)
}

/// Core relay lifecycle parameterized over [`TrustAnchorProvider`].
///
/// Production [`run_relay_mode`] always supplies [`PlatformTrustAnchor`]; tests
/// may call this directly with a mock anchor to exercise the post-anchor path
/// without weakening production's fail-closed `PlatformTrustAnchor` requirement.
pub fn run_relay_with_trust_anchor(
    config_dir: &Path,
    once: bool,
    effective: &EffectiveRelayConfig,
    trust: &dyn TrustAnchorProvider,
) -> i32 {
    if let Err(err) = trust.verify_ready() {
        let code_reason = match &err {
            TrustAnchorError::KeychainLocked(reason) => format!("keychain_locked: {reason}"),
            TrustAnchorError::Unavailable(reason) => format!("trust_anchor_unavailable: {reason}"),
            TrustAnchorError::InvalidKeyMaterial(reason) => {
                format!("trust_anchor_unavailable: {reason}")
            }
        };
        log::error!(target: "wayloded", "refusing --relay startup: {code_reason}");
        let _ = write_remote_approval_state(
            config_dir,
            &RemoteApprovalState::ReleasedToNative {
                reason: code_reason,
                updated_at_ms: now_unix_ms(),
            },
        );
        return EXIT_CODE_FREE_OR_DISABLED;
    }

    let lock_dir = config_dir.join("wayloded");
    let _relay_lock = match acquire_relay_lock(&lock_dir, env!("CARGO_PKG_VERSION")) {
        crate::daemon_lock::Acquire::Held(lock) => lock,
        crate::daemon_lock::Acquire::Occupied(owner) => {
            log::error!(
                target: "wayloded",
                "another wayloded --relay already runs for this profile (pid {}, version {}); not starting a second",
                owner.pid.map_or("unknown".into(), |pid| pid.to_string()),
                owner.version.as_deref().unwrap_or("unknown"),
            );
            return 3;
        }
        crate::daemon_lock::Acquire::Unavailable(reason) => {
            log::error!(target: "wayloded", "the relay daemon lock could not be taken: {reason}");
            return 1;
        }
    };

    let keychain_status = trust.keychain_status();
    let discovery = discover_trusted_repositories(&effective.workspace_roots);
    let report = RelayStartupReport {
        mode: "relay",
        tier: effective.tier.as_str(),
        relay_url: effective.relay_url.clone(),
        org_id: effective.org_id.clone(),
        trusted_repos: discovery.trusted.len(),
        skipped_untrusted_repos: discovery.skipped_untrusted.len(),
        keychain_status,
        pty_input_entitled: effective.pty_input_entitled,
        status: "ready".into(),
    };

    if let Ok(line) = serde_json::to_string(&report) {
        println!("{line}");
    }

    if once {
        return 0;
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            log::error!(target: "wayloded", "failed to start relay async runtime: {err}");
            return 1;
        }
    };

    let lifecycle_client = match HttpRelayLifecycleClient::new(&effective.relay_url) {
        Ok(client) => client,
        Err(err) => {
            log::error!(target: "wayloded", "failed to initialize relay lifecycle client: {err}");
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: format!("relay_client_init_failed: {err}"),
                    updated_at_ms: now_unix_ms(),
                },
            );
            return 1;
        }
    };

    let approval_keys = Arc::new(TrustedApprovalKeyStore::new());
    let host_device_id = derive_host_device_id(trust);
    let loop_cfg = RelayLoopConfig::for_effective(effective, host_device_id);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let end = rt.block_on(async move {
        let relay_fut = run_relay_tunnel_loop(
            config_dir,
            effective,
            trust,
            &lifecycle_client,
            approval_keys,
            loop_cfg,
            shutdown_rx,
        );
        tokio::pin!(relay_fut);
        tokio::select! {
            end = &mut relay_fut => end,
            res = tokio::signal::ctrl_c() => {
                match res {
                    Ok(()) => {
                        let _ = shutdown_tx.send(true);
                    }
                    Err(err) => {
                        log::warn!(target: "wayloded", "failed to listen for ctrl_c signal: {err}");
                    }
                }
                relay_fut.await
            }
        }
    });

    match end {
        TunnelSessionEnd::Shutdown => {
            let _ = write_remote_approval_state(
                config_dir,
                &RemoteApprovalState::ReleasedToNative {
                    reason: "daemon_stopped".into(),
                    updated_at_ms: now_unix_ms(),
                },
            );
            0
        }
        TunnelSessionEnd::RevokedOrDowngraded(reason) => {
            log::error!(target: "wayloded", "relay terminated session (4003): {reason}");
            EXIT_CODE_FREE_OR_DISABLED
        }
        TunnelSessionEnd::CertExpired(reason) => {
            log::error!(target: "wayloded", "short-lived device certificate expired: {reason}");
            EXIT_CODE_FREE_OR_DISABLED
        }
        TunnelSessionEnd::KeychainLocked(reason) => {
            log::error!(target: "wayloded", "trust anchor locked or unavailable: {reason}");
            EXIT_CODE_FREE_OR_DISABLED
        }
        TunnelSessionEnd::RevocationStale
        | TunnelSessionEnd::GoingAway(_)
        | TunnelSessionEnd::TransportError(_) => 1,
    }
}
