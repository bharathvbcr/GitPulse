// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The web page of a file as of a commit.

use crate::wire::Remote;

/// Only for the hosts whose address shape is known: a guessed address would be
/// a dead link.
pub fn web_file_page(remote_url: &str, commit: &str, path: &str) -> Option<String> {
    let (host, repo) = host_and_path(remote_url.trim())?;
    let host = host.to_lowercase();
    let repo = repo.trim_end_matches('/');
    let bare = repo
        .len()
        .checked_sub(4)
        .filter(|at| repo.is_char_boundary(*at) && repo[*at..].eq_ignore_ascii_case(".git"));
    let repo = &repo[..bare.unwrap_or(repo.len())];
    if !repo.contains('/') {
        return None;
    }
    let between = match host.as_str() {
        "github.com" => "blob",
        "gitlab.com" => "-/blob",
        "bitbucket.org" => "src",
        "codeberg.org" => "src/commit",
        _ => return None,
    };
    let (repo, path) = (encode(repo), encode(path));
    Some(format!("https://{host}/{repo}/{between}/{commit}/{path}"))
}

/// The host and the path of a URL, or of `user@host:path`.
fn host_and_path(url: &str) -> Option<(&str, &str)> {
    if let Some((scheme, rest)) = url.split_once("://") {
        let known = ["http", "https", "ssh", "git"];
        if !known.iter().any(|it| scheme.eq_ignore_ascii_case(it)) {
            return None;
        }
        let (place, path) = rest.split_once('/')?;
        let host = place.rsplit_once('@').map_or(place, |it| it.1);
        let host = match host.split_once(':') {
            Some((host, port)) if port.bytes().all(|it| it.is_ascii_digit()) => host,
            Some(_) => return None,
            None => host,
        };
        return (!host.is_empty() && !path.is_empty()).then_some((host, path));
    }
    let (place, path) = url.split_once(':')?;
    let host = place.rsplit_once('@').map_or(place, |it| it.1);
    let odd = |it: char| it == '/' || it.is_whitespace();
    (!host.is_empty() && !place.contains(odd) && !path.is_empty()).then_some((host, path))
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The default remote's page, or the first remote that has one.
pub fn file_page_of(remotes: &[Remote], commit: &str, path: &str) -> Option<String> {
    let (default, others): (Vec<&Remote>, _) = remotes.iter().partition(|it| it.is_default);
    let mut urls = default.into_iter().chain(others);
    urls.find_map(|it| web_file_page(it.fetch_url.as_deref()?, commit, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hosts_have_a_page() {
        let cases = [
            (
                "https://github.com/o/r.git",
                "https://github.com/o/r/blob/abc/",
            ),
            ("git@github.com:o/r.git", "https://github.com/o/r/blob/abc/"),
            (
                "ssh://git@github.com:22/o/r",
                "https://github.com/o/r/blob/abc/",
            ),
            (
                "https://user@gitlab.com/g/sub/r/",
                "https://gitlab.com/g/sub/r/-/blob/abc/",
            ),
            (
                "git@bitbucket.org:o/r.git",
                "https://bitbucket.org/o/r/src/abc/",
            ),
            (
                "https://codeberg.org/o/r",
                "https://codeberg.org/o/r/src/commit/abc/",
            ),
        ];
        for (url, page) in cases {
            let wanted = format!("{page}src/a%20b%23.ts");
            assert_eq!(
                web_file_page(url, "abc", "src/a b#.ts"),
                Some(wanted),
                "{url}"
            );
        }
    }

    #[test]
    fn no_address_is_guessed() {
        let urls = [
            "https://git.example.com/o/r.git",
            "/srv/repo.git",
            "../repo",
            "C:\\repo",
            "https://github.com.evil.test/o/r",
            "https://github.com/o",
            "",
        ];
        for url in urls {
            assert_eq!(web_file_page(url, "abc", "a.ts"), None, "{url}");
        }
    }

    #[test]
    fn the_default_remote_comes_first() {
        let remote = |url: Option<&str>, is_default| Remote {
            fetch_url: url.map(str::to_string),
            is_default,
            ..Default::default()
        };
        let fork = remote(Some("https://github.com/fork/r"), false);
        let all = [fork.clone(), remote(Some("https://github.com/o/r"), true)];
        let page = file_page_of(&all, "c", "a.ts");
        assert_eq!(page.as_deref(), Some("https://github.com/o/r/blob/c/a.ts"));
        let page = file_page_of(&[remote(None, true), fork], "c", "a.ts");
        assert!(page.unwrap().contains("/fork/"));
        assert_eq!(file_page_of(&[], "c", "a.ts"), None);
    }
}
