// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which URLs the browser pane may load: any website, or loopback dev servers
//! only when Settings → Terminal → Browser limits it
//! (`tool_config::BrowserSettings::local_only`).

use url::Url;

/// How far a Browser session reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Any `http` or `https` address.
    AnySite,
    /// This machine's own addresses only.
    LocalOnly,
}

/// The reach in force now, read from the settings each time, so a change
/// applies to the next load without reopening a session.
pub fn reach() -> Reach {
    if crate::tool_config::browser_settings().local_only {
        Reach::LocalOnly
    } else {
        Reach::AnySite
    }
}

/// Why a URL was refused under `reach`, or `Ok` with the parsed URL.
pub fn check_url(raw: &str, reach: Reach) -> Result<Url, String> {
    match reach {
        Reach::LocalOnly => check_loopback(raw).map_err(|why| {
            format!("Browser sessions are limited to local addresses in Settings: {why}")
        }),
        Reach::AnySite => check_web(raw),
    }
}

/// `http`, `https` and `about:blank`; never a file, an app scheme or script.
fn check_web(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|e| format!("{raw:?} is not a URL: {e}"))?;
    if url.as_str() == "about:blank" || matches!(url.scheme(), "http" | "https") {
        return Ok(url);
    }
    Err(format!(
        "{raw:?} uses the {scheme:?} scheme; browser sessions open only http and https addresses",
        scheme = url.scheme()
    ))
}

/// What an agent's request may open: this machine's own addresses, whatever the
/// person's setting is. A string check, with no name looked up and nothing
/// connected to.
pub fn check_agent_url(raw: &str) -> Result<Url, String> {
    check_loopback(raw).map_err(|why| {
        format!(
            "Agents can open local addresses only; the person can open this page themselves in \
             a Browser session in the dock: {why}"
        )
    })
}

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
///
/// Ordinary sites build frames from `about:srcdoc`, `blob:` and `data:`, which
/// carry their content with them and reach nothing on this machine, so they
/// load when any site may.
pub fn allows_navigation(url: &str, reach: Reach) -> bool {
    check_url(url, reach).is_ok()
        || (reach == Reach::AnySite
            && Url::parse(url).is_ok_and(|url| {
                url.as_str() == "about:srcdoc" || matches!(url.scheme(), "blob" | "data")
            }))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn any_site_opens_the_web_and_nothing_else() {
        for url in [
            "https://example.com/",
            "http://example.com:8080/a?b#c",
            "http://10.0.0.1/",
            "http://localhost:5173/",
            "about:blank",
        ] {
            assert!(check_url(url, Reach::AnySite).is_ok(), "{url}");
            assert!(allows_navigation(url, Reach::AnySite), "{url}");
        }
        for url in [
            "file:///etc/passwd",
            "ipc://localhost/cmd_list_branches",
            "tauri://localhost/",
            "waylode://open",
            "javascript:alert(1)",
            "mailto:a@example.com",
            "example.com",
            "",
        ] {
            assert!(check_url(url, Reach::AnySite).is_err(), "{url:?}");
            assert!(!allows_navigation(url, Reach::AnySite), "{url:?}");
        }
    }

    #[test]
    fn inline_frames_load_only_when_any_site_may() {
        for url in [
            "about:srcdoc",
            "blob:https://example.com/1",
            "data:text/html,hi",
        ] {
            assert!(allows_navigation(url, Reach::AnySite), "{url}");
            assert!(!allows_navigation(url, Reach::LocalOnly), "{url}");
            // A frame's address, never one to open a session on.
            assert!(check_url(url, Reach::AnySite).is_err(), "{url}");
        }
    }

    #[test]
    fn the_limit_refuses_the_web_and_names_the_setting() {
        assert!(check_url("http://localhost:5173/", Reach::LocalOnly).is_ok());
        assert!(!allows_navigation("https://example.com/", Reach::LocalOnly));
        let why = check_url("https://example.com/", Reach::LocalOnly).unwrap_err();
        assert!(
            why.contains("limited to local addresses in Settings"),
            "{why}"
        );
        assert!(why.contains("not a loopback address"), "{why}");
    }

    #[test]
    fn an_agent_opens_local_addresses_only() {
        for url in [
            "http://localhost:5173/",
            "http://127.0.0.1:8080/",
            "http://[::1]/",
        ] {
            assert!(check_agent_url(url).is_ok(), "{url}");
        }
        for url in [
            "https://example.com/",
            "http://10.0.0.1/",
            "http://localhost.example.com/",
            "http://localhost@example.com/",
            "file:///etc/passwd",
        ] {
            let why = check_agent_url(url).unwrap_err();
            assert!(why.contains("themselves"), "{url}: {why}");
        }
    }

    #[test]
    fn userinfo_cannot_disguise_a_remote_host() {
        // The host is what follows the `@`.
        assert!(check_loopback("http://localhost@example.com/").is_err());
        assert!(check_loopback("http://example.com@127.0.0.1/").is_ok());
    }
}
