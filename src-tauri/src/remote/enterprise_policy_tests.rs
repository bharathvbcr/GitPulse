//! Unit, security, and transport integration tests for Enterprise signed
//! `OrgPolicyBundle` v2 (PKI, mTLS, HTTP CONNECT proxy, relay URL locking),
//! MDM-first key loading, fail-closed expiration handling, and aligned Waylode
//! defaults in `GitPulse`.

use crate::remote::config::{
    evaluate_relay_gate_with_managed_policy, load_pinned_org_key_from_sources,
    resolve_managed_org_policy_from_sources, ManagedOrgPolicyResolution, OrgPolicyBundle,
    OrgPolicyBundleV2Params, PinnedOrgKeySource, RelayGateError, RemoteApprovalPolicy,
    RemoteControlConfig, Tier, DEFAULT_CLOUD_RELAY_URL, DEFAULT_KEYCHAIN_ACCESS_GROUP,
    LEGACY_CLOUD_RELAY_URL, LEGACY_KEYCHAIN_ACCESS_GROUP, MANAGED_ORG_POLICY_BUNDLE_FILE,
    ORG_POLICY_BUNDLE_VERSION_V1, ORG_POLICY_BUNDLE_VERSION_V2, ORG_TRUST_ROOT_FILE,
    WAYLODE_ORG_PUBKEY_HEX_ENV,
};
use crate::remote::revocations::{InMemoryTrustAnchor, RevocationCache};
use crate::remote::run_relay_mode_with_managed_policy;
use crate::remote::transport::{
    build_reqwest_client, build_rustls_client_config, contains_private_key_pem,
    parse_ca_bundle_pem, validate_proxy_url, LocalMtlsIdentity, RelayTransportPolicy,
};
use crate::remote::tunnel::{
    read_remote_approval_state, run_host_tunnel_once, HostNoiseManager, HostTunnelParams,
    StaticInboxSnapshotProvider, TunnelSessionEnd, WS_CLOSE_GOING_AWAY,
};
use crate::test_support::env::{bind_env, env_serial};
use ed25519_dalek::SigningKey;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

struct TestPki {
    ca_cert_pem: String,
    server_cert_pem: String,
    server_key_pem: String,
    client_cert_pem: String,
    client_key_pem: String,
}

fn generate_test_pki() -> TestPki {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();

    let run = |args: &[&str]| {
        let out = Command::new("openssl")
            .args(args)
            .output()
            .expect("openssl CLI must be installed for PKI tests");
        assert!(
            out.status.success(),
            "openssl {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let ca_key = p.join("ca.key");
    let ca_crt = p.join("ca.crt");
    let ca_ext = p.join("ca.ext");
    std::fs::write(
        &ca_ext,
        "basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n",
    )
    .unwrap();
    run(&[
        "req",
        "-x509",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:prime256v1",
        "-nodes",
        "-keyout",
        ca_key.to_str().unwrap(),
        "-out",
        ca_crt.to_str().unwrap(),
        "-days",
        "2",
        "-subj",
        "/CN=Waylode Test Enterprise Root CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-addext",
        "keyUsage=critical,keyCertSign,cRLSign",
    ]);

    let srv_key = p.join("srv.key");
    let srv_csr = p.join("srv.csr");
    let srv_crt = p.join("srv.crt");
    let srv_ext = p.join("srv.ext");
    std::fs::write(
        &srv_ext,
        "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n",
    )
    .unwrap();
    run(&[
        "req",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:prime256v1",
        "-nodes",
        "-keyout",
        srv_key.to_str().unwrap(),
        "-out",
        srv_csr.to_str().unwrap(),
        "-subj",
        "/CN=localhost",
    ]);
    run(&[
        "x509",
        "-req",
        "-in",
        srv_csr.to_str().unwrap(),
        "-CA",
        ca_crt.to_str().unwrap(),
        "-CAkey",
        ca_key.to_str().unwrap(),
        "-CAcreateserial",
        "-out",
        srv_crt.to_str().unwrap(),
        "-days",
        "2",
        "-extfile",
        srv_ext.to_str().unwrap(),
    ]);

    let cli_key = p.join("cli.key");
    let cli_csr = p.join("cli.csr");
    let cli_crt = p.join("cli.crt");
    let cli_ext = p.join("cli.ext");
    std::fs::write(
        &cli_ext,
        "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\n",
    )
    .unwrap();
    run(&[
        "req",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:prime256v1",
        "-nodes",
        "-keyout",
        cli_key.to_str().unwrap(),
        "-out",
        cli_csr.to_str().unwrap(),
        "-subj",
        "/CN=waylode-device-client",
    ]);
    run(&[
        "x509",
        "-req",
        "-in",
        cli_csr.to_str().unwrap(),
        "-CA",
        ca_crt.to_str().unwrap(),
        "-CAkey",
        ca_key.to_str().unwrap(),
        "-CAcreateserial",
        "-out",
        cli_crt.to_str().unwrap(),
        "-days",
        "2",
        "-extfile",
        cli_ext.to_str().unwrap(),
    ]);

    TestPki {
        ca_cert_pem: std::fs::read_to_string(&ca_crt).unwrap(),
        server_cert_pem: std::fs::read_to_string(&srv_crt).unwrap(),
        server_key_pem: std::fs::read_to_string(&srv_key).unwrap(),
        client_cert_pem: std::fs::read_to_string(&cli_crt).unwrap(),
        client_key_pem: std::fs::read_to_string(&cli_key).unwrap(),
    }
}

#[test]
fn defaults_aligned_to_waylode_with_legacy_fallbacks_preserved() {
    assert_eq!(DEFAULT_CLOUD_RELAY_URL, "wss://relay.waylode.dev");
    assert_eq!(DEFAULT_KEYCHAIN_ACCESS_GROUP, "dev.vbcr.waylode.shared");
    assert_eq!(LEGACY_CLOUD_RELAY_URL, "wss://relay.gitpulse.dev");
    assert_eq!(LEGACY_KEYCHAIN_ACCESS_GROUP, "com.gitpulse.desktop.shared");
}

#[test]
fn org_policy_bundle_v2_signs_verifies_and_detects_tampering() {
    let pki = generate_test_pki();
    let sk = SigningKey::from_bytes(&[0x42u8; 32]);
    let vk = sk.verifying_key();
    let now = now_secs();

    let bundle = OrgPolicyBundle::sign_v2(
        &sk,
        OrgPolicyBundleV2Params {
            org_id: "org_acme".into(),
            relay_url: Some("wss://relay.acme.corp".into()),
            remote_approval: RemoteApprovalPolicy::StepUp,
            allow_pty_input: false,
            ca_bundle_pem: Some(pki.ca_cert_pem.clone()),
            require_mtls: true,
            proxy_url: Some("http://proxy.acme.corp:3128".into()),
            lock_relay_url: true,
            issued_at: now - 60,
            expires_at: now + 3600,
            key_id: "k-2026-01".into(),
        },
    );
    assert_eq!(bundle.version, ORG_POLICY_BUNDLE_VERSION_V2);
    bundle
        .verify(&vk, now)
        .expect("valid v2 bundle must verify");

    let mut bad_ca = bundle.clone();
    bad_ca.ca_bundle_pem = Some(format!("{}\n# tamper", pki.ca_cert_pem));
    assert!(bad_ca.verify(&vk, now).is_err());

    let mut bad_mtls = bundle.clone();
    bad_mtls.require_mtls = false;
    assert!(bad_mtls.verify(&vk, now).is_err());

    let mut bad_proxy = bundle.clone();
    bad_proxy.proxy_url = Some("http://evil.proxy:8080".into());
    assert!(bad_proxy.verify(&vk, now).is_err());

    let mut bad_lock = bundle.clone();
    bad_lock.lock_relay_url = false;
    assert!(bad_lock.verify(&vk, now).is_err());

    let bad_priv = OrgPolicyBundle::sign_v2(
        &sk,
        OrgPolicyBundleV2Params {
            org_id: "org_acme".into(),
            relay_url: Some("wss://relay.acme.corp".into()),
            remote_approval: RemoteApprovalPolicy::StepUp,
            allow_pty_input: false,
            ca_bundle_pem: Some(format!("{}\n{}", pki.ca_cert_pem, pki.client_key_pem)),
            require_mtls: true,
            proxy_url: None,
            lock_relay_url: true,
            issued_at: now - 60,
            expires_at: now + 3600,
            key_id: "k-priv".into(),
        },
    );
    let err = bad_priv
        .verify(&vk, now)
        .expect_err("embedded private keys in ca_bundle_pem must be refused");
    assert!(err.contains("private key"), "{err}");
    assert!(contains_private_key_pem(&pki.client_key_pem));
    assert!(parse_ca_bundle_pem(&pki.ca_cert_pem).is_ok());
    assert!(validate_proxy_url("http://proxy.corp:8080").is_ok());
    assert!(validate_proxy_url("socks5://proxy.corp:1080").is_err());
}

#[test]
fn org_policy_bundle_v1_stays_verifiable_and_cannot_relax_mdm_locks() {
    let sk = SigningKey::from_bytes(&[0x31u8; 32]);
    let vk = sk.verifying_key();
    let now = now_secs();

    let v1 = OrgPolicyBundle::sign(
        &sk,
        "org_legacy",
        Some("wss://relay.legacy.corp".into()),
        RemoteApprovalPolicy::StepUp,
        false,
        now - 60,
        now + 3600,
        "k-v1",
    );
    assert_eq!(v1.version, ORG_POLICY_BUNDLE_VERSION_V1);
    v1.verify(&vk, now).expect("v1 bundle must still verify");

    let managed_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        managed_dir.path().join(ORG_TRUST_ROOT_FILE),
        hex_encode(&vk.to_bytes()),
    )
    .unwrap();
    std::fs::write(
        managed_dir.path().join(MANAGED_ORG_POLICY_BUNDLE_FILE),
        serde_json::to_string(&v1).unwrap(),
    )
    .unwrap();

    let resolved = resolve_managed_org_policy_from_sources(
        None,
        None,
        &[managed_dir.path().to_path_buf()],
        false,
        now,
    );
    let ManagedOrgPolicyResolution::Verified(verified) = resolved else {
        panic!("expected Verified, got {resolved:?}");
    };
    assert!(
        verified.transport_policy.lock_relay_url,
        "v1 bundle under MDM must still enforce relay_url lock"
    );

    let mut rogue_cfg = RemoteControlConfig::default();
    rogue_cfg.tier = Tier::Pro;
    rogue_cfg.remote_control_enabled = true;
    rogue_cfg.relay_url = Some("wss://rogue.example".into());
    let eff = evaluate_relay_gate_with_managed_policy(
        &rogue_cfg,
        &ManagedOrgPolicyResolution::Verified(verified),
        None,
        now,
    )
    .unwrap();
    assert_eq!(eff.relay_url, "wss://relay.legacy.corp");
    assert_eq!(eff.tier, Tier::Enterprise);
}

#[test]
fn mdm_key_overrides_env_var_and_missing_managed_bundle_fails_closed() {
    let serial = env_serial();
    let mdm_sk = SigningKey::from_bytes(&[0x11u8; 32]);
    let env_sk = SigningKey::from_bytes(&[0x22u8; 32]);
    let mdm_vk = mdm_sk.verifying_key();
    let env_vk = env_sk.verifying_key();

    let managed_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        managed_dir.path().join(ORG_TRUST_ROOT_FILE),
        hex_encode(&mdm_vk.to_bytes()),
    )
    .unwrap();

    let _env = bind_env(&serial).set(WAYLODE_ORG_PUBKEY_HEX_ENV, &hex_encode(&env_vk.to_bytes()));

    let loaded =
        load_pinned_org_key_from_sources(None, None, &[managed_dir.path().to_path_buf()], false)
            .unwrap()
            .expect("MDM key must load");
    assert_eq!(
        loaded.key, mdm_vk,
        "MDM key must ignore WAYLODE_ORG_PUBKEY_HEX"
    );
    assert!(matches!(loaded.source, PinnedOrgKeySource::ManagedDir(_)));

    let res = resolve_managed_org_policy_from_sources(
        None,
        None,
        &[managed_dir.path().to_path_buf()],
        false,
        now_secs(),
    );
    assert!(
        matches!(res, ManagedOrgPolicyResolution::MdmPinnedInvalid(_)),
        "missing managed bundle under MDM key must fail closed: {res:?}"
    );

    let mut cfg = RemoteControlConfig::default();
    cfg.tier = Tier::Pro;
    cfg.remote_control_enabled = true;
    cfg.relay_url = Some(DEFAULT_CLOUD_RELAY_URL.into());
    let err = evaluate_relay_gate_with_managed_policy(&cfg, &res, None, now_secs())
        .expect_err("must not fall back to default cloud relay when MDM bundle is missing");
    assert!(matches!(err, RelayGateError::InvalidEnterpriseBundle(_)));
}

#[test]
fn expired_bundle_fails_closed_and_writes_released_to_native() {
    let config_dir = tempfile::tempdir().unwrap();
    let sk = SigningKey::from_bytes(&[0x55u8; 32]);
    let vk = sk.verifying_key();
    let now = now_secs();

    let expired = OrgPolicyBundle::sign_v2(
        &sk,
        OrgPolicyBundleV2Params {
            org_id: "org_expired".into(),
            relay_url: Some("wss://relay.expired.corp".into()),
            remote_approval: RemoteApprovalPolicy::StepUp,
            allow_pty_input: false,
            ca_bundle_pem: None,
            require_mtls: false,
            proxy_url: None,
            lock_relay_url: true,
            issued_at: now - 7200,
            expires_at: now - 60,
            key_id: "k-exp".into(),
        },
    );

    let managed_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        managed_dir.path().join(ORG_TRUST_ROOT_FILE),
        hex_encode(&vk.to_bytes()),
    )
    .unwrap();
    std::fs::write(
        managed_dir.path().join(MANAGED_ORG_POLICY_BUNDLE_FILE),
        serde_json::to_string(&expired).unwrap(),
    )
    .unwrap();

    let res = resolve_managed_org_policy_from_sources(
        Some(config_dir.path()),
        None,
        &[managed_dir.path().to_path_buf()],
        false,
        now,
    );
    assert!(matches!(
        res,
        ManagedOrgPolicyResolution::MdmPinnedInvalid(_)
    ));

    let exit_code =
        run_relay_mode_with_managed_policy(config_dir.path(), true, &res, Some(&vk), now);
    assert_eq!(exit_code, 1, "expired bundle must fail closed with exit 1");

    let state = read_remote_approval_state(config_dir.path())
        .expect("expired bundle must persist ReleasedToNative state");
    assert!(
        state.is_released(),
        "expected ReleasedToNative, got {state:?}"
    );
}

async fn spawn_http_connect_proxy() -> (SocketAddr, Arc<AtomicUsize>, watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let count_task = Arc::clone(&count);
    let (stop_tx, mut stop_rx) = watch::channel(false);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                accept = listener.accept() => {
                    let Ok((mut client, _)) = accept else { break };
                    let count_conn = Arc::clone(&count_task);
                    tokio::spawn(async move {
                        let mut req_buf = Vec::with_capacity(512);
                        let mut b = [0u8; 1];
                        while !req_buf.ends_with(b"\r\n\r\n") {
                            if client.read(&mut b).await.unwrap_or(0) == 0 {
                                return;
                            }
                            req_buf.push(b[0]);
                        }
                        let req_str = String::from_utf8_lossy(&req_buf);
                        let first_line = req_str.lines().next().unwrap_or("");
                        let mut parts = first_line.split_whitespace();
                        let method = parts.next().unwrap_or("");
                        let target = parts.next().unwrap_or("");
                        if method != "CONNECT" || target.is_empty() {
                            let _ = client.write_all(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n").await;
                            return;
                        }
                        let Ok(mut upstream) = tokio::net::TcpStream::connect(target).await else {
                            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                            return;
                        };
                        count_conn.fetch_add(1, Ordering::SeqCst);
                        if client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.is_err() {
                            return;
                        }
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                    });
                }
            }
        }
    });

    (addr, count, stop_tx)
}

#[tokio::test]
async fn tunnel_and_reqwest_enforce_custom_ca_mtls_and_http_connect_proxy() {
    let pki = generate_test_pki();
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let mut client_roots = rustls::RootCertStore::empty();
    let ca_certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(pki.ca_cert_pem.as_bytes())
            .map(|r| r.unwrap())
            .collect();
    client_roots.add_parsable_certificates(ca_certs);

    let client_verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(client_roots),
        Arc::clone(&provider),
    )
    .build()
    .unwrap();

    let server_certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(pki.server_cert_pem.as_bytes())
            .map(|r| r.unwrap())
            .collect();
    let server_key = PrivateKeyDer::from_pem_slice(pki.server_key_pem.as_bytes()).unwrap();
    let server_cfg = Arc::new(
        rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(client_verifier)
            .with_single_cert(server_certs, server_key)
            .unwrap(),
    );

    let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
    let relay_addr = listener.local_addr().unwrap();

    let srv_handle = std::thread::spawn(move || {
        // Accept 2 TLS+mTLS connections: 1 HTTPS GET + 1 WSS tunnel.
        for _ in 0..2 {
            let Ok((tcp, _)) = listener.accept() else {
                break;
            };
            let _ = tcp.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = tcp.set_write_timeout(Some(Duration::from_secs(5)));
            let conn = rustls::ServerConnection::new(Arc::clone(&server_cfg)).unwrap();
            let mut tls = rustls::StreamOwned::new(conn, tcp);

            let mut req_buf = Vec::with_capacity(1024);
            let mut tmp = [0u8; 1];
            let mut read_ok = true;
            while !req_buf.ends_with(b"\r\n\r\n") && req_buf.len() < 8192 {
                match tls.read(&mut tmp) {
                    Ok(0) | Err(_) => {
                        read_ok = false;
                        break;
                    }
                    Ok(_) => req_buf.push(tmp[0]),
                }
            }
            if !read_ok {
                continue;
            }
            let req_text = String::from_utf8_lossy(&req_buf);
            let first_line = req_text.lines().next().unwrap_or("");
            let path = first_line.split_whitespace().nth(1).unwrap_or("/");

            if path.starts_with("/v1/tunnel/ws") {
                let ws_key = req_text
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("sec-websocket-key")
                            .then(|| v.trim().to_string())
                    })
                    .unwrap_or_default();
                let accept =
                    tokio_tungstenite::tungstenite::handshake::derive_accept_key(ws_key.as_bytes());
                let resp = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                let _ = tls.write_all(resp.as_bytes());
                let close_code = WS_CLOSE_GOING_AWAY.to_be_bytes();
                let close_frame = [0x88u8, 0x02, close_code[0], close_code[1]];
                let _ = tls.write_all(&close_frame);
                let _ = tls.flush();
            } else {
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = tls.write_all(resp.as_bytes());
                let _ = tls.flush();
            }
        }
    });

    let (proxy_addr, proxy_connects, stop_proxy) = spawn_http_connect_proxy().await;
    let policy = RelayTransportPolicy {
        ca_bundle_pem: Some(pki.ca_cert_pem.clone()),
        require_mtls: true,
        proxy_url: Some(format!("http://{proxy_addr}")),
        lock_relay_url: true,
    };
    let mtls = LocalMtlsIdentity::from_pem(&pki.client_cert_pem, &pki.client_key_pem);

    // Missing mTLS identity must fail closed before opening any socket.
    assert!(build_rustls_client_config(&policy, None).is_err());

    // 1. HTTPS client via custom CA + mTLS + HTTP CONNECT proxy.
    let http_client = build_reqwest_client::<
        fn(reqwest::ClientBuilder) -> Result<reqwest::ClientBuilder, String>,
    >(
        &policy,
        Some(&mtls),
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(5)),
        None,
        None,
    )
    .unwrap();
    let resp = http_client
        .get(format!("https://localhost:{}/health", relay_addr.port()))
        .send()
        .await
        .expect("HTTPS request over custom CA + mTLS + proxy must succeed");
    assert_eq!(resp.status().as_u16(), 200);

    // 2. WSS tunnel via custom CA + mTLS + HTTP CONNECT proxy.
    let now = now_secs();
    let id_seed = [0x66u8; 32];
    let id_pub = waylode_protocol::crypto::ed25519_public_from_secret(&id_seed);
    let srl =
        waylode_protocol::crypto::issue_revocation_list(&id_seed, 1, now - 30, now + 3600, vec![])
            .unwrap();
    let mut rev_cache = RevocationCache::new(id_pub, Duration::from_secs(300));
    rev_cache.update(srl, now).unwrap();
    let rev_arc = Arc::new(Mutex::new(rev_cache));
    let mgr_arc = Arc::new(Mutex::new(HostNoiseManager::new("host-mtls", 1)));
    let snap = StaticInboxSnapshotProvider::default();
    let trust = InMemoryTrustAnchor::unlocked(id_pub, [0x44u8; 32], [0x55u8; 32]);
    let state_dir = tempfile::tempdir().unwrap();
    let (_tx, rx) = watch::channel(false);

    let params = HostTunnelParams {
        relay_url: format!("wss://localhost:{}", relay_addr.port()),
        host_device_id: "host-mtls".into(),
        state_dir: state_dir.path().to_path_buf(),
        after_epoch: 1,
        after_seq: 0,
        transport_policy: policy.clone(),
        mtls_identity: Some(mtls),
    };
    let end =
        run_host_tunnel_once(&params, &trust, &rev_arc, &mgr_arc, &snap, None, None, rx).await;
    assert!(
        matches!(end, TunnelSessionEnd::GoingAway(_)),
        "WSS tunnel over custom CA + mTLS + HTTP CONNECT proxy must succeed: {end:?}"
    );

    srv_handle.join().unwrap();
    let _ = stop_proxy.send(true);
    assert!(
        proxy_connects.load(Ordering::SeqCst) >= 2,
        "both HTTPS and WSS must traverse the HTTP CONNECT proxy"
    );
}

#[test]
fn transport_does_not_log_native_cert_loader_output() {
    let src = include_str!("transport.rs");
    for stmt in src.split("log::").skip(1) {
        let call = stmt.split(';').next().unwrap_or(stmt);
        assert!(
            !call.contains("loaded.errors") && !call.contains("loaded.certs"),
            "transport.rs must not pass load_native_certs() fields into log calls: {call}"
        );
    }
}
