// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use std::io::{Read as _, Write as _};

const PORT: u16 = 4000;

fn console(audit: Option<AuditSource>) -> Console {
    Console::new(PORT, IDLE, audit, true)
}

fn request(method: &str, path: &str, token: Option<&str>, body: &str) -> Request {
    let mut headers = vec![("host".to_owned(), format!("127.0.0.1:{PORT}"))];
    if let Some(token) = token {
        headers.push(("authorization".into(), format!("Bearer {token}")));
    }
    Request {
        method: method.into(),
        path: path.into(),
        headers,
        body: body.as_bytes().to_vec(),
        other_account: false,
    }
}

fn code(console: &Console) -> String {
    let address = console.address().unwrap().unwrap();
    address.split_once('#').unwrap().1.to_owned()
}

fn token(console: &Console) -> String {
    console.redeem(&code(console)).unwrap().unwrap()
}

fn body(response: &Response) -> Value {
    serde_json::from_slice(&response.body).unwrap()
}

#[test]
fn a_code_opens_one_session_and_only_its_token_is_admitted() {
    let console = console(None);
    let code = code(&console);
    let open = |code: &str| {
        let body = json!({ "code": code }).to_string();
        console.answer(&request("POST", "/api/session", None, &body))
    };
    assert_eq!(open("guess").status, 401);
    let opened = open(&code);
    assert_eq!(opened.status, 200);
    let token = body(&opened)["token"].as_str().unwrap().to_owned();
    assert_eq!(open(&code).status, 401, "a code works once");

    let state = |token| {
        console
            .answer(&request("GET", "/api/state", token, ""))
            .status
    };
    assert_eq!(state(Some(&token)), 200);
    assert_eq!(state(Some(&code)), 401, "a code is not a token");
    assert_eq!(state(Some("")), 401);
    assert_eq!(state(None), 401);
}

#[test]
fn another_account_cannot_use_a_code_or_use_it_up() {
    let console = console(None);
    let code = code(&console);
    let mut asked = request(
        "POST",
        "/api/session",
        None,
        &json!({ "code": code }).to_string(),
    );
    asked.other_account = true;
    assert_eq!(console.answer(&asked).status, 403);
    asked.other_account = false;
    assert_eq!(console.answer(&asked).status, 200);
}

#[test]
fn an_expired_code_opens_nothing() {
    let console = console(None);
    let code = code(&console);
    console.access().codes[0].1 = Instant::now();
    assert_eq!(console.redeem(&code).unwrap(), None);
}

#[test]
fn every_request_from_another_name_or_site_is_refused() {
    let console = console(None);
    let token = token(&console);
    for path in [
        "/",
        "/console.js",
        "/api/session",
        "/api/state",
        "/api/audit",
    ] {
        for host in [
            vec![],
            vec!["evil.example:4000"],
            vec!["127.0.0.1"],
            vec!["127.0.0.1:4001"],
            vec!["127.0.0.1:4000", "evil.example"],
        ] {
            let mut asked = request("GET", path, Some(&token), "");
            asked.headers.retain(|(name, _)| name != "host");
            asked
                .headers
                .extend(host.iter().map(|host| ("host".into(), (*host).into())));
            assert_eq!(console.answer(&asked).status, 403, "{path} {host:?}");
        }
        for origin in ["https://evil.example", "null", "http://127.0.0.1:4001"] {
            let mut asked = request("GET", path, Some(&token), "");
            asked.headers.push(("origin".into(), origin.into()));
            assert_eq!(console.answer(&asked).status, 403, "{path} {origin}");
        }
    }
}

#[test]
fn it_offers_only_values_a_policy_accepts_and_checks_what_comes_back() {
    let console = console(None);
    let token = token(&console);
    let state = body(&console.answer(&request("GET", "/api/state", Some(&token), "")));
    let mut locked = serde_json::Map::new();
    for setting in state["settings"].as_array().unwrap() {
        let path = setting["path"].as_str().unwrap();
        let choices = setting["choices"].as_array().unwrap();
        let value = if path == "features.disabled" {
            assert!(choices.is_empty());
            state["features"].clone()
        } else {
            choices
                .first()
                .unwrap_or_else(|| panic!("{path} has no choices"))
                .clone()
        };
        match path.split_once('.') {
            Some((block, key)) => {
                locked.entry(block).or_insert_with(|| json!({}))[key] = value;
            }
            None => {
                locked.insert(path.into(), value);
            }
        }
    }
    let check =
        |policy: &str| body(&console.answer(&request("POST", "/api/check", Some(&token), policy)));
    for channel in state["channels"].as_array().unwrap() {
        let checked = check(
            &json!({ "schema_version": 1, "pinned_channel": channel, "locked_tool_config": locked })
                .to_string(),
        );
        assert_eq!(checked["ok"], true, "{checked}");
        assert_eq!(
            checked["locked_settings"].as_array().unwrap().len(),
            state["settings"].as_array().unwrap().len()
        );
    }
    assert!(check("{").get("error").unwrap().is_string());
    assert_eq!(check(r#"{"nope":1}"#)["ok"], false);
    // As the reader has it, so it can be compared with the policy in force.
    let read = check(r#"{"custom_update_base_url":"https://u.example.com"}"#);
    assert_eq!(
        read["policy"]["custom_update_base_url"],
        "https://u.example.com/"
    );
    assert_eq!(read["policy"]["schema_version"], 1);
}

#[test]
fn the_logs_are_read_only_where_there_are_some_and_a_failure_is_said() {
    let ask = |console: &Console| {
        let token = token(console);
        console.answer(&request("GET", "/api/audit", Some(&token), ""))
    };
    assert_eq!(ask(&console(None)).status, 404);
    let failed = ask(&console(Some(Box::new(|_| Err("host is away".into())))));
    assert_eq!(
        (failed.status, body(&failed)),
        (502, json!({ "error": "host is away" }))
    );
    let read = ask(&console(Some(Box::new(|_| Ok(IsolationAudit::default())))));
    assert_eq!(
        (read.status, body(&read)),
        (200, json!({ "egress": [], "signing": [] }))
    );
}

/// Sends raw bytes and returns everything that comes back.
fn exchange(port: u16, bytes: &[u8]) -> String {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream.write_all(bytes).unwrap();
    let mut answer = String::new();
    // A refusal can close the connection before a long request was read whole.
    let _ = stream.read_to_string(&mut answer);
    answer
}

#[test]
fn it_answers_over_a_socket_and_stops_when_unused() {
    let (listener, console) = bind(Duration::from_secs(8), None, true).unwrap();
    let port = console.port;
    let served = console.clone();
    let server = std::thread::spawn(move || run(listener, served));

    let page = exchange(
        port,
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
    assert!(page.contains("frame-ancestors 'none'") && page.ends_with("</html>\n"));

    let code = code(&console);
    let body = json!({ "code": code }).to_string();
    let head = format!(
        "POST /api/session HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    assert!(exchange(port, format!("{head}{body}").as_bytes()).contains("\"token\""));

    for (bad, status) in [
        ("nonsense\r\n\r\n".to_owned(), "400"),
        (
            "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n".to_owned(),
            "400",
        ),
        (
            "POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n".to_owned(),
            "400",
        ),
        (
            "POST / HTTP/1.1\r\nContent-Length: 9999999\r\n\r\n".to_owned(),
            "413",
        ),
    ] {
        let answer = exchange(port, bad.as_bytes());
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status} ")),
            "{bad:?}: {answer}"
        );
    }

    // Connections that say nothing give their places back before long.
    let silent: Vec<_> = (0..MAX_CONNECTIONS)
        .map(|_| std::net::TcpStream::connect(("127.0.0.1", port)).unwrap())
        .collect();
    let asked = Instant::now();
    console.access().last_used = asked; // keeps it from stopping meanwhile
    let page = exchange(
        port,
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
    assert!(asked.elapsed() < READ_TIMEOUT * 2, "{:?}", asked.elapsed());
    drop(silent);

    server.join().unwrap().unwrap();
    assert_eq!(
        console.address().unwrap(),
        None,
        "a stopped console hands out no address"
    );
}
