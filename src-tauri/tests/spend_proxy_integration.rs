//! End-to-end integration tests for the local spend-enforcing HTTP reverse proxy.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use waylode_lib::insights::spend::{save_breaker_config_in_dir, SpendBreakerConfig};
use waylode_lib::insights::spend_proxy::{
    parse_usage_json, prepare_launch_in_dir, LaunchSpec, ProviderWire, SpendProxyServer,
    SseUsageParser, UngatedLaunchWarning,
};
use waylode_lib::insights::spend_store::{SpendStore, SPEND_LIVE_DB_FILE};

async fn start_mock_upstream(
    content_type: &'static str,
    chunks: Vec<Vec<u8>>,
) -> (SocketAddr, Arc<AtomicU64>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicU64::new(0));
    let hits_bg = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            hits_bg.fetch_add(1, Ordering::Relaxed);
            let chunks_clone = chunks.clone();
            tokio::spawn(async move {
                let mut req_buf = vec![0u8; 8192];
                let _ = sock.read(&mut req_buf).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(head.as_bytes()).await;
                for c in chunks_clone {
                    let prefix = format!("{:x}\r\n", c.len());
                    let _ = sock.write_all(prefix.as_bytes()).await;
                    let _ = sock.write_all(&c).await;
                    let _ = sock.write_all(b"\r\n").await;
                    let _ = sock.flush().await;
                }
                let _ = sock.write_all(b"0\r\n\r\n").await;
                let _ = sock.flush().await;
            });
        }
    });
    (addr, hits)
}

#[test]
fn parsers_handle_anthropic_openai_and_gemini_json_and_sse() {
    // Anthropic JSON
    let ant_json = serde_json::json!({
        "model": "claude-sonnet-4-6",
        "usage": {
            "input_tokens": 1000,
            "output_tokens": 500,
            "cache_read_input_tokens": 2000,
            "cache_creation_input_tokens": 300
        }
    });
    let (u, m) = parse_usage_json(
        ProviderWire::Anthropic,
        ant_json.to_string().as_bytes(),
        "/v1/messages",
    )
    .unwrap();
    assert_eq!(m.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!((u.input, u.output, u.cache_read, u.cache_creation), (1000, 500, 2000, 300));

    // OpenAI Responses SSE
    let oai_sse = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"model\":\"gpt-5\"}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"gpt-5\",\"usage\":{\"input_tokens\":2000,\"output_tokens\":800,\"input_tokens_details\":{\"cached_tokens\":500}}}}\n\n",
        "data: [DONE]\n\n",
    );
    let mut oai_parser = SseUsageParser::new(ProviderWire::OpenAi, "/v1/responses");
    for chunk in oai_sse.as_bytes().chunks(19) {
        oai_parser.feed(chunk);
    }
    let (ou, om) = oai_parser.finish().unwrap();
    assert_eq!(om.as_deref(), Some("gpt-5"));
    assert_eq!((ou.input, ou.output, ou.cache_read), (1500, 800, 500));

    // Gemini SSE
    let gem_sse = concat!(
        "data: {\"usageMetadata\":{\"promptTokenCount\":1000,\"candidatesTokenCount\":50,\"cachedContentTokenCount\":200},\"modelVersion\":\"gemini-2.5-pro\"}\n\n",
        "data: {\"usageMetadata\":{\"promptTokenCount\":1000,\"candidatesTokenCount\":300,\"thoughtsTokenCount\":100,\"cachedContentTokenCount\":200},\"modelVersion\":\"gemini-2.5-pro\"}\n\n",
    );
    let mut gem_parser = SseUsageParser::new(
        ProviderWire::Gemini,
        "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
    );
    gem_parser.feed(gem_sse.as_bytes());
    let (gu, gm) = gem_parser.finish().unwrap();
    assert_eq!(gm.as_deref(), Some("gemini-2.5-pro"));
    assert_eq!((gu.input, gu.output, gu.cache_read), (800, 400, 200));
}

#[test]
fn proxy_enforces_multi_provider_daily_and_session_caps_with_live_reload() {
    let dir = tempfile::tempdir().unwrap();
    // $5 per-session cap, $8 global daily cap across all providers & repos.
    save_breaker_config_in_dir(
        dir.path(),
        &SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(8.0),
            session_cap_usd: Some(5.0),
        },
    )
    .unwrap();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // Anthropic SSE response: claude-sonnet-4-6, 1M input ($3) + 200k output ($3) = $6.00.
    let (ant_addr, ant_hits) = rt.block_on(start_mock_upstream(
        "text/event-stream",
        vec![
            b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-4-6\",\"usage\":{\"input_tokens\":1000000,\"output_tokens\":1}}}\n\n".to_vec(),
            b"event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":200000}}\n\n".to_vec(),
        ],
    ));

    // OpenAI JSON response: gpt-5, 1M input ($2) + 250k output ($2) = $4.00.
    let (oai_addr, oai_hits) = rt.block_on(start_mock_upstream(
        "application/json",
        vec![
            br#"{"model":"gpt-5","usage":{"prompt_tokens":1000000,"completion_tokens":250000}}"#.to_vec(),
        ],
    ));

    // Gemini JSON response: gemini-2.5-pro, 1M input ($1.25) + 100k output ($1.00) = $2.25.
    let (gem_addr, _gem_hits) = rt.block_on(start_mock_upstream(
        "application/json",
        vec![
            br#"{"modelVersion":"gemini-2.5-pro","usageMetadata":{"promptTokenCount":1000000,"candidatesTokenCount":100000}}"#.to_vec(),
        ],
    ));

    let proxy = SpendProxyServer::start(dir.path().to_path_buf()).unwrap();
    assert_eq!(proxy.addr().ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));

    let mut overrides = BTreeMap::new();
    overrides.insert("anthropic".to_string(), format!("http://{ant_addr}"));
    overrides.insert("openai".to_string(), format!("http://{oai_addr}"));
    overrides.insert("gemini".to_string(), format!("http://{gem_addr}"));

    let binding_claude = proxy
        .register_launch(LaunchSpec {
            session_id: "sess-claude".to_string(),
            provider: "claude".to_string(),
            repo_path: "/repo-one".to_string(),
            is_remote: false,
            upstream_overrides: overrides.clone(),
        })
        .unwrap();
    let binding_codex = proxy
        .register_launch(LaunchSpec {
            session_id: "sess-codex".to_string(),
            provider: "codex".to_string(),
            repo_path: "/repo-two".to_string(),
            is_remote: false,
            upstream_overrides: overrides.clone(),
        })
        .unwrap();
    let binding_gemini = proxy
        .register_launch(LaunchSpec {
            session_id: "sess-gemini".to_string(),
            provider: "mavi".to_string(),
            repo_path: "/repo-three".to_string(),
            is_remote: false,
            upstream_overrides: overrides,
        })
        .unwrap();

    let ant_url = format!("{}/v1/messages", binding_claude.env["ANTHROPIC_BASE_URL"]);
    let oai_url = format!("{}/chat/completions", binding_codex.env["OPENAI_BASE_URL"]);
    let gem_url = format!(
        "{}/v1beta/models/gemini-2.5-pro:generateContent",
        binding_gemini.env["GOOGLE_GEMINI_BASE_URL"]
    );

    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Unauthorized token rejected with 401.
    let unauth = rt
        .block_on(
            client
                .post(format!("http://{}/p/invalid/anthropic/v1/messages", proxy.addr()))
                .body("{}")
                .send(),
        )
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    // 2. Claude session spends $6.00 (daily = $6, sess-claude = $6 >= $5).
    let r1 = rt
        .block_on(client.post(&ant_url).header("x-api-key", "sk-secret").body("{}").send())
        .unwrap();
    assert_eq!(r1.status().as_u16(), 200);
    let body1 = rt.block_on(r1.text()).unwrap();
    assert!(body1.contains("message_delta"));
    assert_eq!(ant_hits.load(Ordering::Relaxed), 1);

    // 3. Claude session is immediately blocked by $5 per-session cap with HTTP 429.
    let r2 = rt.block_on(client.post(&ant_url).body("{}").send()).unwrap();
    assert_eq!(r2.status().as_u16(), 429);
    let err2 = rt.block_on(r2.text()).unwrap();
    assert!(err2.contains("spend_breaker_tripped"), "{err2}");
    assert!(err2.contains("\"scope\":\"session\""), "{err2}");

    // 4. Codex session (different repo & provider) still succeeds because daily is $6 < $8!
    // Spends $4.00 -> global daily is now $10.00 >= $8.00!
    let r3 = rt.block_on(client.post(&oai_url).body("{}").send()).unwrap();
    assert_eq!(r3.status().as_u16(), 200);
    let _ = rt.block_on(r3.text()).unwrap();
    assert_eq!(oai_hits.load(Ordering::Relaxed), 1);

    // 5. Gemini/Mavi session (third repo!) is immediately blocked by the global $8 daily cap!
    let r4 = rt.block_on(client.post(&gem_url).body("{}").send()).unwrap();
    assert_eq!(r4.status().as_u16(), 429);
    let err4 = rt.block_on(r4.text()).unwrap();
    assert!(err4.contains("spend_breaker_tripped"), "{err4}");
    assert!(err4.contains("\"scope\":\"daily\""), "{err4}");

    // 6. Raising the cap in Settings unblocks immediately WITHOUT restarting the proxy.
    save_breaker_config_in_dir(
        dir.path(),
        &SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(50.0),
            session_cap_usd: Some(20.0),
        },
    )
    .unwrap();
    let r5 = rt.block_on(client.post(&gem_url).body("{}").send()).unwrap();
    assert_eq!(r5.status().as_u16(), 200);
    let _ = rt.block_on(r5.text()).unwrap();

    // 7. Disabling the breaker also unblocks immediately even if caps are tiny.
    save_breaker_config_in_dir(
        dir.path(),
        &SpendBreakerConfig {
            enabled: false,
            daily_cap_usd: Some(0.5),
            session_cap_usd: Some(0.5),
        },
    )
    .unwrap();
    let r6 = rt.block_on(client.post(&ant_url).body("{}").send()).unwrap();
    assert_eq!(r6.status().as_u16(), 200);
    let _ = rt.block_on(r6.text()).unwrap();

    // Verify SpendStore has atomic totals persisted beside spend-breakers.json.
    let store = SpendStore::open_and_verify(dir.path()).unwrap();
    assert!(store.path().ends_with(SPEND_LIVE_DB_FILE));

    proxy.shutdown();
}

#[test]
fn fail_closed_and_ungated_warnings_work_as_specified() {
    let dir = tempfile::tempdir().unwrap();
    save_breaker_config_in_dir(
        dir.path(),
        &SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(25.0),
            session_cap_usd: Some(5.0),
        },
    )
    .unwrap();

    // 1. Fail closed when spend store cannot be opened while breakers are armed.
    let broken_dir = tempfile::tempdir().unwrap();
    save_breaker_config_in_dir(
        broken_dir.path(),
        &SpendBreakerConfig {
            enabled: true,
            daily_cap_usd: Some(25.0),
            session_cap_usd: Some(5.0),
        },
    )
    .unwrap();
    std::fs::create_dir_all(broken_dir.path().join(SPEND_LIVE_DB_FILE)).unwrap();
    let err = prepare_launch_in_dir(
        LaunchSpec {
            session_id: "sess-blocked".to_string(),
            provider: "claude".to_string(),
            repo_path: "/repo".to_string(),
            is_remote: false,
            upstream_overrides: BTreeMap::new(),
        },
        Some(broken_dir.path()),
    )
    .unwrap_err();
    assert!(err.contains("Spend breaker is armed"), "{err}");

    // 2. Known pinned OAuth endpoint warning + zero-traffic detection.
    let proxy = SpendProxyServer::start(dir.path().to_path_buf()).unwrap();
    let seen: Arc<Mutex<Vec<UngatedLaunchWarning>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    proxy.set_warning_emitter(Arc::new(move |w| {
        seen_cb.lock().unwrap().push(w);
    }));

    let agy = proxy
        .register_launch(LaunchSpec {
            session_id: "sess-agy".to_string(),
            provider: "agy".to_string(),
            repo_path: "/repo".to_string(),
            is_remote: false,
            upstream_overrides: BTreeMap::new(),
        })
        .unwrap();
    assert_eq!(agy.ungated_warning.as_ref().unwrap().kind, "pinned_endpoint");

    let _silent = proxy
        .register_launch(LaunchSpec {
            session_id: "sess-silent".to_string(),
            provider: "codex".to_string(),
            repo_path: "/repo".to_string(),
            is_remote: false,
            upstream_overrides: BTreeMap::new(),
        })
        .unwrap();
    let zero_warnings = proxy.check_zero_traffic_launches(Duration::ZERO);
    assert_eq!(zero_warnings.len(), 1);
    assert_eq!(zero_warnings[0].kind, "zero_traffic");
    assert_eq!(zero_warnings[0].session_id, "sess-silent");
    assert!(seen.lock().unwrap().len() >= 2);

    proxy.shutdown();
}
