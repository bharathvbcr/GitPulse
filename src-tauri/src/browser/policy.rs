//! Which URLs the browser pane may load: loopback dev servers only, until an
//! any-URL mode is approved (board task M3).

use url::Url;

/// Why a URL was refused, or `Ok` with the parsed URL.
pub fn check_loopback(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|e| format!("{raw:?} is not a URL: {e}"))?;
    if url.as_str() == "about:blank" {
        return Ok(url);
    }
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "{raw:?} uses the {scheme:?} scheme; only http and https to a loopback host are allowed",
            scheme = url.scheme()
        ));
    }
    // `host_str` is the parser's serialized host: IPv4 in dotted form whatever
    // spelling was given (`0x7f.1` becomes `127.0.0.1`), IPv6 in brackets.
    let loopback = match url.host_str() {
        Some(host) if host.eq_ignore_ascii_case("localhost") => true,
        Some(host) => match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            Some(v6) => v6
                .parse::<std::net::Ipv6Addr>()
                .is_ok_and(|ip| ip.is_loopback()),
            None => host
                .parse::<std::net::Ipv4Addr>()
                .is_ok_and(|ip| ip.is_loopback()),
        },
        None => false,
    };
    if !loopback {
        return Err(format!(
            "{raw:?} is not a loopback address; only localhost, 127.0.0.0/8 and ::1 are allowed"
        ));
    }
    Ok(url)
}

/// The navigation handler's verdict: may the pane (any frame) go to `url`?
pub fn allows_navigation(url: &str) -> bool {
    check_loopback(url).is_ok()
}

/// Stable identifier under which the compiled loopback-only `WKContentRuleList`
/// is stored in `WKContentRuleListStore`.
pub const CONTENT_RULE_LIST_ID: &str = "com.waylode.browser.loopback-only.v1";

/// Allowed URL regexes (WebKit ASCII content-blocker subset) applied with
/// `ignore-previous-rules` after the catch-all `.*` block rule.
///
/// Patterns avoid alternation (`|`), bounded quantifiers (`{m,n}`), shorthand
/// classes (`\d`), and non-capturing groups (`(?:...)`) so WebKit's
/// `URLFilterParser` compiles them deterministically on every supported macOS
/// release. Trailing host boundaries (`[/?#]` or `$`, after an optional
/// `:[0-9]+` port) prevent lookalike domains (`localhost.example.com`) and
/// userinfo spoofing (`localhost:80@example.com`).
pub const LOOPBACK_CONTENT_RULE_ALLOW_PATTERNS: &[&str] = &[
    r"^https?://([^/?#@]*@)?localhost(:[0-9]+)?[/?#]",
    r"^https?://([^/?#@]*@)?localhost(:[0-9]+)?$",
    r"^wss?://([^/?#@]*@)?localhost(:[0-9]+)?[/?#]",
    r"^wss?://([^/?#@]*@)?localhost(:[0-9]+)?$",
    r"^https?://([^/?#@]*@)?127\.[0-9]+\.[0-9]+\.[0-9]+(:[0-9]+)?[/?#]",
    r"^https?://([^/?#@]*@)?127\.[0-9]+\.[0-9]+\.[0-9]+(:[0-9]+)?$",
    r"^wss?://([^/?#@]*@)?127\.[0-9]+\.[0-9]+\.[0-9]+(:[0-9]+)?[/?#]",
    r"^wss?://([^/?#@]*@)?127\.[0-9]+\.[0-9]+\.[0-9]+(:[0-9]+)?$",
    r"^https?://([^/?#@]*@)?\[::1\](:[0-9]+)?[/?#]",
    r"^https?://([^/?#@]*@)?\[::1\](:[0-9]+)?$",
    r"^wss?://([^/?#@]*@)?\[::1\](:[0-9]+)?[/?#]",
    r"^wss?://([^/?#@]*@)?\[::1\](:[0-9]+)?$",
    r"^about:blank$",
];

/// Builds the deterministic `WKContentRuleList` JSON ruleset for browser panes:
/// blocks every request (`url-filter: ".*"`) and then re-allows loopback
/// `http`, `https`, `ws`, and `wss` origins (`localhost`, `127.0.0.0/8`,
/// `[::1]`) plus `about:blank` via `ignore-previous-rules`.
pub fn content_rule_list_json() -> String {
    let mut rules = Vec::with_capacity(1 + LOOPBACK_CONTENT_RULE_ALLOW_PATTERNS.len());
    rules.push(serde_json::json!({
        "trigger": {
            "url-filter": ".*"
        },
        "action": {
            "type": "block"
        }
    }));
    for pattern in LOOPBACK_CONTENT_RULE_ALLOW_PATTERNS {
        rules.push(serde_json::json!({
            "trigger": {
                "url-filter": pattern
            },
            "action": {
                "type": "ignore-previous-rules"
            }
        }));
    }
    serde_json::to_string(&rules).expect("static WKContentRuleList rules serialize to JSON")
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex::RegexBuilder;

    #[test]
    fn loopback_dev_servers_are_allowed() {
        for url in [
            "http://localhost:5173/",
            "http://LOCALHOST:3000/app?x=1#y",
            "https://localhost/",
            "http://127.0.0.1:8080/",
            "http://127.1.2.3/",
            "http://0x7f.1/",
            "http://[::1]:4000/",
            "about:blank",
        ] {
            assert!(check_loopback(url).is_ok(), "{url} should be allowed");
        }
    }

    #[test]
    fn everything_else_is_refused() {
        for url in [
            "https://example.com/",
            "http://localhost.example.com/",
            "http://evil.localhost/",
            "http://0.0.0.0:5173/",
            "http://10.0.0.1/",
            "http://[::ffff:7f00:1]/",
            "file:///etc/passwd",
            "ipc://localhost/cmd_list_branches",
            "tauri://localhost/",
            "javascript:alert(1)",
            "data:text/html,hi",
            "about:srcdoc",
            "localhost:5173",
            "",
            "not a url",
        ] {
            assert!(check_loopback(url).is_err(), "{url:?} should be refused");
        }
    }

    #[test]
    fn userinfo_cannot_disguise_a_remote_host() {
        // The host is what follows the `@`.
        assert!(check_loopback("http://localhost@example.com/").is_err());
        assert!(check_loopback("http://example.com@127.0.0.1/").is_ok());
    }

    /// Evaluates the generated `WKContentRuleList` ruleset with WebKit's
    /// semantics: rules are checked in order with case-insensitive ASCII
    /// regexes, and `ignore-previous-rules` clears an earlier `block`.
    fn rule_list_allows(url: &str) -> bool {
        let rules: serde_json::Value =
            serde_json::from_str(&content_rule_list_json()).expect("valid JSON");
        let mut blocked = false;
        for rule in rules.as_array().expect("rules array") {
            let pattern = rule["trigger"]["url-filter"]
                .as_str()
                .expect("url-filter string");
            let re = RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .expect("valid regex");
            if re.is_match(url) {
                match rule["action"]["type"].as_str() {
                    Some("block") => blocked = true,
                    Some("ignore-previous-rules") => blocked = false,
                    other => panic!("unexpected rule action: {other:?}"),
                }
            }
        }
        !blocked
    }

    #[test]
    fn content_rule_list_is_deterministic_and_uses_webkit_ascii_regex_subset() {
        let first = content_rule_list_json();
        let second = content_rule_list_json();
        assert_eq!(first, second);

        let rules: serde_json::Value = serde_json::from_str(&first).expect("valid JSON");
        let array = rules.as_array().expect("top-level JSON array");
        assert_eq!(array.len(), 1 + LOOPBACK_CONTENT_RULE_ALLOW_PATTERNS.len());
        assert_eq!(array[0]["trigger"]["url-filter"], ".*");
        assert_eq!(array[0]["action"]["type"], "block");

        for rule in &array[1..] {
            let pattern = rule["trigger"]["url-filter"]
                .as_str()
                .expect("url-filter string");
            assert_eq!(rule["action"]["type"], "ignore-previous-rules");
            assert!(
                pattern.is_ascii(),
                "pattern must be ASCII-only for WebKit: {pattern}"
            );
            // WebKit's URLFilterParser rejects alternation, `{m,n}`, `\d`, and `(?:...)`.
            for forbidden in ["|", "{", "}", "\\d", "\\w", "(?:"] {
                assert!(
                    !pattern.contains(forbidden),
                    "pattern {pattern:?} uses unsupported WebKit regex token {forbidden:?}"
                );
            }
        }
    }

    #[test]
    fn content_rule_list_allows_loopback_http_https_ws_wss() {
        for url in [
            "http://localhost",
            "http://localhost/",
            "http://localhost:5173/app.js",
            "http://LOCALHOST:3000/api?q=1#top",
            "https://localhost:8443/style.css",
            "ws://localhost:5173/hmr",
            "wss://localhost:5173",
            "http://127.0.0.1",
            "http://127.0.0.1/",
            "http://127.0.0.1:8080/asset.png",
            "https://127.42.0.9/data.json",
            "ws://127.0.0.1:3000/ws",
            "wss://127.1.2.3:9000/socket?token=1",
            "http://[::1]",
            "http://[::1]/",
            "http://[::1]:4000/index.js",
            "https://[::1]:8443/img.png",
            concat!("ws", "://[::1]:5173/ws"),
            "wss://[::1]/ws",
            "http://user:pass@localhost:5173/api",
            "http://example.com@127.0.0.1/",
            "https://token@[::1]:8443/data",
            "about:blank",
        ] {
            assert!(
                rule_list_allows(url),
                "WKContentRuleList should allow loopback URL {url}"
            );
        }
    }

    #[test]
    fn content_rule_list_blocks_external_and_spoofed_urls() {
        for url in [
            "https://example.com/script.js",
            "http://example.com/pixel.png",
            concat!("ws", "://example.com/socket"),
            "wss://echo.websocket.events/",
            "http://192.0.2.1/probe.json",
            "http://10.0.0.1:8080/api",
            "http://0.0.0.0:5173/",
            "http://localhost.example.com/",
            "http://evil.localhost/",
            "http://127.0.0.1.evil.com/",
            "http://localhost@example.com/",
            "http://localhost:80@example.com/",
            "http://127.0.0.1@example.com/",
            "http://127.0.0.1:80@example.com/",
            "http://[::1]@example.com/",
            "http://[::1]:80@example.com/",
            "http://example.com/a@localhost/",
            "http://example.com?a@localhost",
            "http://a@b@127.0.0.1/",
            "http://[::ffff:7f00:1]/",
            "https://example.com/?next=http://localhost:3000/",
            "ipc://localhost/cmd_list_branches",
            "tauri://localhost/",
            "file:///etc/passwd",
            "data:text/html,hi",
        ] {
            assert!(
                !rule_list_allows(url),
                "WKContentRuleList should block non-loopback URL {url}"
            );
        }
    }
}
