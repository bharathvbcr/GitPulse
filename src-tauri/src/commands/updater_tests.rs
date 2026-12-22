//! What the updater commands send, seen from the other end: a local TLS server
//! stands in for the entitlement broker (and for an enterprise update mirror)
//! and records every connection and request it gets.

use super::*;
use crate::desktop::updater::{
    download_and_extract_verified_suite_asset_async, fetch_and_verify_headless_suite_asset_async,
    SuiteLockAsset,
};
use crate::enterprise_policy::EnterprisePolicy;
use ed25519_dalek::{Signer, SigningKey};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex, OnceLock};

const SESSION_TOKEN: &str = "fixture-session";
/// An explicit entitlement token that verifies as nothing, so no test falls
/// through to the token stored on this machine.
const NO_ENTITLEMENT: Option<&str> = Some("not-a-token");

fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let mut out = vec![tag];
    match body.len() {
        n if n < 0x80 => out.push(n as u8),
        n if n < 0x100 => out.extend([0x81, n as u8]),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend(body);
    out
}

/// A self-signed certificate for 127.0.0.1, made in memory and trusted by this
/// test process alone (`tls::TEST_ROOTS`).
fn server_config() -> Arc<rustls::ServerConfig> {
    static CONFIG: OnceLock<Arc<rustls::ServerConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let seed = [7u8; 32];
            let key = SigningKey::from_bytes(&seed);
            let algorithm = der(0x30, &[&[0x06, 0x03, 0x2b, 0x65, 0x70]]);
            let name = der(
                0x30,
                &[&der(
                    0x31,
                    &[&der(
                        0x30,
                        &[
                            &[0x06, 0x03, 0x55, 0x04, 0x03],
                            &der(0x0c, &[b"fake broker"]),
                        ],
                    )],
                )],
            );
            let validity = der(
                0x30,
                &[
                    &der(0x17, &[b"200101000000Z"]),
                    &der(0x17, &[b"491231235959Z"]),
                ],
            );
            let public = der(
                0x30,
                &[
                    &algorithm,
                    &der(0x03, &[&[0], key.verifying_key().as_bytes()]),
                ],
            );
            let san = der(0x04, &[&der(0x30, &[&der(0x87, &[&[127, 0, 0, 1]])])]);
            let extensions = der(
                0xa3,
                &[&der(
                    0x30,
                    &[&der(0x30, &[&[0x06, 0x03, 0x55, 0x1d, 0x11], &san])],
                )],
            );
            let tbs = der(
                0x30,
                &[
                    &[0xa0, 0x03, 0x02, 0x01, 0x02, 0x02, 0x01, 0x01],
                    &algorithm,
                    &name,
                    &validity,
                    &name,
                    &public,
                    &extensions,
                ],
            );
            let signature = key.sign(&tbs).to_bytes();
            let cert = CertificateDer::from(der(
                0x30,
                &[&tbs, &algorithm, &der(0x03, &[&[0], &signature])],
            ));
            let pkcs8 = der(
                0x30,
                &[
                    &[0x02, 0x01, 0x00],
                    &algorithm,
                    &der(0x04, &[&der(0x04, &[&seed])]),
                ],
            );
            crate::tls::TEST_ROOTS.lock().unwrap().push(cert.clone());
            Arc::new(
                rustls::ServerConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![cert],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8)),
                )
                .expect("the fixture certificate matches its key"),
            )
        })
        .clone()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Seen {
    /// Every accepted connection, whether or not a request followed.
    connections: usize,
    /// `(path, Authorization header)` of each request.
    requests: Vec<(String, Option<String>)>,
}

struct FakeServer {
    base_url: String,
    seen: Arc<Mutex<Seen>>,
}

impl FakeServer {
    /// Answers each path with `respond`: a status line with any extra headers,
    /// and a body.
    fn start(respond: impl Fn(&str) -> (String, String) + Send + 'static) -> Self {
        let config = server_config();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("https://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Seen::default()));
        let recorded = Arc::clone(&seen);
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let Ok(socket) = socket else { return };
                recorded.lock().unwrap().connections += 1;
                let limit = Some(std::time::Duration::from_secs(10));
                socket.set_read_timeout(limit).unwrap();
                let session = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
                let mut stream = rustls::StreamOwned::new(session, socket);
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => break,
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let Some(path) = head.split_whitespace().nth(1).map(str::to_string) else {
                    continue;
                };
                let authorization = head.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("authorization")
                        .then(|| value.trim().to_string())
                });
                let (status, body) = respond(&path);
                recorded
                    .lock()
                    .unwrap()
                    .requests
                    .push((path, authorization));
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.conn.send_close_notify();
                let _ = stream.flush();
            }
        });
        Self { base_url, seen }
    }

    /// A broker that grants, denies or revokes, and has no manifest or payload.
    fn broker(entitlement: LabsEntitlementState) -> Self {
        let body = serde_json::to_string(&entitlement).unwrap();
        Self::start(move |path| match path {
            "/v1/entitlement" => ("200 OK".into(), body.clone()),
            _ => ("404 Not Found".into(), String::new()),
        })
    }

    fn seen(&self) -> Seen {
        self.seen.lock().unwrap().clone()
    }
}

fn entitled() -> LabsEntitlementState {
    LabsEntitlementState::Entitled {
        subject: None,
        expires_at_unix: None,
    }
}

fn authorized(path: &str) -> (String, Option<String>) {
    (path.to_string(), Some(format!("Bearer {SESSION_TOKEN}")))
}

fn policy(edit: impl FnOnce(&mut EnterprisePolicy)) -> PolicyLoadOutcome {
    let mut policy = EnterprisePolicy::default();
    edit(&mut policy);
    PolicyLoadOutcome::Loaded {
        policy,
        path: "policy.json".into(),
    }
}

struct Fixture {
    context: UpdaterContext,
    dir: tempfile::TempDir,
}

/// An install on `current` with `broker` and its session token configured.
fn install(broker: &FakeServer, current: ReleaseChannel, policy: PolicyLoadOutcome) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let channel_path = dir.path().join("channel.json");
    crate::desktop::updater::save_channel_to(&channel_path, current).unwrap();
    let broker = UpdaterBrokerConfig::new(&broker.base_url, SESSION_TOKEN).unwrap();
    Fixture {
        context: UpdaterContext {
            policy,
            broker: Some(broker),
            channel_path,
        },
        dir,
    }
}

impl Fixture {
    fn saved(&self) -> ReleaseChannel {
        crate::desktop::updater::load_channel_from(&self.context.channel_path).unwrap()
    }

    async fn check(
        &self,
        channel: Option<ReleaseChannel>,
        manual: bool,
    ) -> (UpdateCheck, UpdaterSessionState) {
        let session = UpdaterSessionState::new();
        let check = check_in(
            &self.context,
            &session,
            |_| {},
            channel,
            manual,
            false,
            NO_ENTITLEMENT,
        )
        .await;
        (check, session)
    }

    async fn download(&self, channel: ReleaseChannel, url: String) -> UpdaterError {
        let target = VerifiedUpdaterTarget {
            version: "99.0.0".into(),
            channel,
            platform: "fixture".into(),
            url,
            signature: String::new(),
            sha256: "0".repeat(64),
            file_name: "payload".into(),
            notes_url: String::new(),
            critical: false,
        };
        download_and_stage_in(
            &self.context,
            &self.dir.path().join("staging"),
            &target,
            false,
            NO_ENTITLEMENT,
        )
        .await
        .expect_err("the fixture serves no payload")
    }
}

#[tokio::test]
async fn choosing_an_oss_channel_sends_nothing() {
    let broker = FakeServer::broker(entitled());
    for current in [ReleaseChannel::OssStable, ReleaseChannel::LabsStable] {
        let install = install(&broker, current, PolicyLoadOutcome::Absent);
        set_channel_in(&install.context, ReleaseChannel::OssBeta, NO_ENTITLEMENT)
            .await
            .unwrap();
        assert_eq!(install.saved(), ReleaseChannel::OssBeta);
    }
    assert_eq!(broker.seen(), Seen::default());
}

#[tokio::test]
async fn an_oss_check_and_download_send_no_token_and_never_reach_the_broker() {
    let broker = FakeServer::broker(entitled());
    // The enterprise mirror is where these two do go, so what they send is seen.
    let mirror = FakeServer::start(|_| ("404 Not Found".into(), String::new()));
    let install = install(
        &broker,
        ReleaseChannel::OssStable,
        policy(|p| p.custom_update_base_url = Some(format!("{}/", mirror.base_url))),
    );
    for channel in [None, Some(ReleaseChannel::OssBeta)] {
        install.check(channel, true).await;
    }
    let payload = format!("{}/payload", mirror.base_url);
    let refused = install.download(ReleaseChannel::OssStable, payload).await;
    assert!(refused.to_string().contains("404"), "{refused}");

    let seen = mirror.seen();
    assert_eq!(seen.requests.len(), 3, "{seen:?}");
    for (path, authorization) in &seen.requests {
        assert_eq!(authorization, &None, "{path} carried a token");
    }
    assert_eq!(broker.seen(), Seen::default());
}

#[tokio::test]
async fn a_policy_that_disables_updates_sends_nothing_on_any_channel() {
    let broker = FakeServer::broker(entitled());
    let rejected = PolicyLoadOutcome::Rejected {
        path: "policy.json".into(),
        reason: "updates policy is not admin-owned".into(),
    };
    for outcome in [policy(|p| p.updates_disabled = Some(true)), rejected] {
        for channel in [ReleaseChannel::LabsStable, ReleaseChannel::OssStable] {
            let install = install(&broker, ReleaseChannel::LabsStable, outcome.clone());
            let set = set_channel_in(&install.context, channel, NO_ENTITLEMENT).await;
            assert!(
                matches!(set, Err(UpdaterError::UpdatesDisabledByPolicy(_))),
                "{set:?}"
            );
            // A manual check, then the background one startup makes.
            for manual in [true, false] {
                let (check, session) = install.check(Some(channel), manual).await;
                assert!(!check.checked, "{check:?}");
                assert!(session.cached_verified_target().is_none());
                let status = session.last_status().expect("the refusal is reported");
                assert_eq!(status.phase, UpdaterSessionPhase::Error);
            }
            let url = format!("{}/v1/updates/download/payload", broker.base_url);
            let download = install.download(channel, url).await;
            assert!(
                matches!(download, UpdaterError::UpdatesDisabledByPolicy(_)),
                "{download:?}"
            );
            assert_eq!(install.saved(), ReleaseChannel::LabsStable);
        }
    }
    assert_eq!(broker.seen(), Seen::default());
}

#[tokio::test]
async fn a_labs_channel_sends_the_token_to_the_broker_once_per_question() {
    let broker = FakeServer::broker(entitled());
    let install = install(
        &broker,
        ReleaseChannel::OssStable,
        PolicyLoadOutcome::Absent,
    );
    set_channel_in(&install.context, ReleaseChannel::LabsStable, NO_ENTITLEMENT)
        .await
        .unwrap();
    assert_eq!(install.saved(), ReleaseChannel::LabsStable);
    assert_eq!(broker.seen().requests, [authorized("/v1/entitlement")]);

    // On Labs a check asks again, then fetches the manifest from the broker.
    install.check(None, true).await;
    assert_eq!(
        broker.seen().requests[1..],
        [
            authorized("/v1/entitlement"),
            authorized("/v1/updates/channels/labs-stable.json"),
        ]
    );

    // The payload itself is fetched without the token, even from the broker's
    // own address (allowed here by policy: the download otherwise allowlists
    // the broker named in this process's environment, which a test leaves alone).
    let install = self::install(
        &broker,
        ReleaseChannel::LabsStable,
        policy(|p| p.custom_update_base_url = Some(format!("{}/", broker.base_url))),
    );
    let url = format!("{}/v1/updates/download/payload", broker.base_url);
    install.download(ReleaseChannel::LabsStable, url).await;
    assert_eq!(
        broker.seen().requests[3..],
        [
            authorized("/v1/entitlement"),
            ("/v1/updates/download/payload".to_string(), None),
        ]
    );
}

#[tokio::test]
async fn leaving_labs_asks_the_broker_so_a_revoked_account_can_go_back() {
    let broker = FakeServer::broker(LabsEntitlementState::Revoked {
        reason: "fixture".into(),
    });
    let mirror = FakeServer::start(|_| ("404 Not Found".into(), String::new()));
    let install = install(
        &broker,
        ReleaseChannel::LabsStable,
        policy(|p| p.custom_update_base_url = Some(format!("{}/", mirror.base_url))),
    );
    let oss = Some(ReleaseChannel::OssStable);
    install.check(oss, true).await;
    assert_eq!(broker.seen().requests, [authorized("/v1/entitlement")]);
    let mirrored = mirror.seen().requests;
    assert_eq!(mirrored.len(), 1, "{mirrored:?}");
    assert_eq!(mirrored[0].1, None, "the mirror got the token");
}

#[tokio::test]
async fn a_redirecting_broker_cannot_pass_the_token_to_another_host() {
    let other = FakeServer::start(|_| ("200 OK".into(), "{}".into()));
    let location = other.base_url.clone();
    let broker = FakeServer::start(move |_| {
        (
            format!("302 Found\r\nLocation: {location}/taken"),
            String::new(),
        )
    });
    let config = UpdaterBrokerConfig::new(&broker.base_url, SESSION_TOKEN).unwrap();
    let state = query_broker_entitlement(&config).await;
    assert!(matches!(state, LabsEntitlementState::NotEntitled { .. }));
    assert_eq!(broker.seen().requests, [authorized("/v1/entitlement")]);
    assert_eq!(other.seen().requests, [("/taken".to_string(), None)]);
}

#[tokio::test]
async fn a_headless_suite_sends_the_token_for_the_labs_lockfile_only() {
    let broker = FakeServer::broker(entitled());
    let mirror = FakeServer::start(|_| ("404 Not Found".into(), String::new()));
    let config = UpdaterBrokerConfig::new(&broker.base_url, SESSION_TOKEN).unwrap();
    let mirror_base = format!("{}/", mirror.base_url);
    for (channel, base) in [
        (ReleaseChannel::OssStable, Some(mirror_base.as_str())),
        (ReleaseChannel::LabsStable, Some(mirror_base.as_str())),
        (ReleaseChannel::LabsStable, None),
    ] {
        fetch_and_verify_headless_suite_asset_async(
            "99.0.0",
            "x86_64",
            channel,
            base,
            Some(&config),
        )
        .await
        .expect_err("the fixture serves no lockfile");
    }
    let lock = "/v1/updates/download/v99.0.0/suite-lock.json";
    assert_eq!(broker.seen().requests, [authorized(lock)]);
    let mirrored = mirror.seen().requests;
    assert_eq!(mirrored.len(), 2, "{mirrored:?}");
    for (path, authorization) in &mirrored {
        assert_eq!(authorization, &None, "{path} carried a token");
    }

    // The archive is a payload: no token, even from the broker's own address.
    let dir = tempfile::tempdir().unwrap();
    let asset = SuiteLockAsset {
        name: "suite.tar.gz".into(),
        url: format!("{}/v1/updates/download/suite.tar.gz", broker.base_url),
        sha256: "0".repeat(64),
        format: "tar.gz".into(),
        binaries: Vec::new(),
    };
    download_and_extract_verified_suite_asset_async(
        dir.path(),
        &asset,
        ReleaseChannel::LabsStable,
        None,
        Some(&config),
    )
    .await
    .expect_err("the fixture serves no archive");
    assert_eq!(
        broker.seen().requests[1..],
        [("/v1/updates/download/suite.tar.gz".to_string(), None)]
    );
}
