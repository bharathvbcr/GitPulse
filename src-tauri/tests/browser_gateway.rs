//! Cross-platform integration tests for the loopback CSP reverse-proxy gateway
//! (`waylode_lib::browser::gateway`).

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use url::Url;
use waylode_lib::browser::gateway::{build_loopback_csp, Gateway, GATEWAY_PREFIX};
use waylode_lib::browser::{EventSink, PageEvent, PaneEvent};

fn spawn_test_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback test server");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || handle_test_conn(stream));
        }
    });
    port
}

fn handle_test_conn(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut first = head.lines().next().unwrap_or_default().split(' ');
    let _method = first.next().unwrap_or_default();
    let path = first.next().unwrap_or_default();

    if path == "/ws-hmr"
        && head
            .lines()
            .any(|l| l.to_ascii_lowercase().starts_with("upgrade: websocket"))
    {
        let _ = write!(
            stream,
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: test-accept\r\n\r\n"
        );
        let _ = stream.flush();
        let mut payload = [0u8; 64];
        if let Ok(n) = stream.read(&mut payload) {
            let _ = stream.write_all(&payload[..n]);
            let _ = stream.flush();
        }
        return;
    }

    let (status, extra_headers, body): (&str, &str, &[u8]) = match path {
        "/page" => (
            "200 OK",
            "Content-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src * https://evil.example.com\r\nContent-Security-Policy-Report-Only: default-src *\r\n",
            b"<!doctype html><title>Local App</title><script src=\"/app.js\"></script>",
        ),
        "/app.js" => (
            "200 OK",
            "Content-Type: application/javascript\r\n",
            b"window.__ok = true;",
        ),
        "/redirect-external" => (
            "302 Found",
            "Location: https://evil.example.com/steal\r\n",
            b"",
        ),
        "/redirect-local" => ("302 Found", "Location: /page\r\n", b""),
        _ => ("404 Not Found", "Content-Type: text/plain\r\n", b"not found"),
    };

    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(body);
}

fn http_get(port: u16, path: &str, headers: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect gateway");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}Connection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn html_proxy_enforces_loopback_csp_strips_upstream_csp_and_serves_local_assets() {
    let upstream_port = spawn_test_server();
    let gw = Gateway::start().expect("start gateway");

    let target = format!("http://127.0.0.1:{upstream_port}/page");
    let gw_url = gw.register_url("sess-1", &target, None).unwrap();
    assert_eq!(gw.to_display_url(Some("sess-1"), &gw_url), target);

    let parsed = Url::parse(&gw_url).unwrap();
    let resp = http_get(gw.port(), parsed.path(), "");
    assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
    assert!(
        resp.contains("Content-Security-Policy: default-src 'self'"),
        "missing injected CSP: {resp}"
    );
    assert!(
        !resp.contains("evil.example.com"),
        "upstream CSP was not stripped: {resp}"
    );
    assert!(
        !resp.contains("Content-Security-Policy-Report-Only"),
        "report-only CSP was not stripped: {resp}"
    );
    assert!(resp.contains("Set-Cookie: __waylode_gw="), "{resp}");

    // Local subresource loads with the session cookie.
    let cookie = resp
        .lines()
        .find_map(|l| l.strip_prefix("Set-Cookie: "))
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let js_resp = http_get(gw.port(), "/app.js", &format!("Cookie: {cookie}\r\n"));
    assert!(js_resp.starts_with("HTTP/1.1 200 OK"), "{js_resp}");
    assert!(js_resp.ends_with("window.__ok = true;"), "{js_resp}");

    // Requests without a valid session token are refused.
    let unauth = http_get(gw.port(), "/app.js", "");
    assert!(unauth.starts_with("HTTP/1.1 403 Forbidden"), "{unauth}");
}

#[test]
fn redirects_to_external_hosts_are_blocked_and_loopback_redirects_stay_proxied() {
    let upstream_port = spawn_test_server();
    let gw = Gateway::start().expect("start gateway");
    let events: Arc<Mutex<Vec<PaneEvent>>> = Arc::default();
    let captured = events.clone();
    let sink: EventSink = Arc::new(move |ev| captured.lock().unwrap().push(ev));

    let ext_gw = gw
        .register_url(
            "sess-redir",
            &format!("http://127.0.0.1:{upstream_port}/redirect-external"),
            Some(sink),
        )
        .unwrap();
    let ext_resp = http_get(gw.port(), Url::parse(&ext_gw).unwrap().path(), "");
    assert!(ext_resp.starts_with("HTTP/1.1 403 Forbidden"), "{ext_resp}");
    assert!(!ext_resp.contains("Location:"), "{ext_resp}");
    assert!(events.lock().unwrap().iter().any(
        |e| matches!(&e.event, PageEvent::Refused { url } if url.contains("evil.example.com"))
    ));

    let local_gw = gw
        .register_url(
            "sess-redir",
            &format!("http://127.0.0.1:{upstream_port}/redirect-local"),
            None,
        )
        .unwrap();
    let local_resp = http_get(gw.port(), Url::parse(&local_gw).unwrap().path(), "");
    assert!(local_resp.starts_with("HTTP/1.1 302 Found"), "{local_resp}");
    let location = local_resp
        .lines()
        .find_map(|l| l.strip_prefix("Location: "))
        .expect("rewritten Location header");
    assert!(location.starts_with(&format!("http://127.0.0.1:{}{GATEWAY_PREFIX}", gw.port())));
    assert_eq!(
        gw.to_display_url(Some("sess-redir"), location),
        format!("http://127.0.0.1:{upstream_port}/page")
    );
}

#[test]
fn websocket_upgrades_proxy_loopback_hmr_and_reject_external_targets() {
    let upstream_port = spawn_test_server();
    let gw = Gateway::start().expect("start gateway");

    let ws_gw = gw
        .register_url(
            "sess-ws",
            &format!("http://127.0.0.1:{upstream_port}/ws-hmr"),
            None,
        )
        .unwrap();
    let parsed = Url::parse(&ws_gw).unwrap();

    let mut stream = TcpStream::connect(("127.0.0.1", gw.port())).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        parsed.path(),
        gw.port()
    )
    .unwrap();
    let mut head = [0u8; 512];
    let n = stream.read(&mut head).unwrap();
    let head_str = String::from_utf8_lossy(&head[..n]);
    assert!(
        head_str.starts_with("HTTP/1.1 101 Switching Protocols"),
        "{head_str}"
    );
    stream.write_all(b"hmr-update").unwrap();
    stream.flush().unwrap();
    let mut echo = [0u8; 10];
    stream.read_exact(&mut echo).unwrap();
    assert_eq!(&echo, b"hmr-update");

    // Non-loopback CSP policy never allows external origins.
    let csp = build_loopback_csp(None, None);
    assert!(csp.contains("connect-src"));
    assert!(csp.contains("ws://127.0.0.1:*"));
    assert!(!csp.contains("https://example.com"));
}
