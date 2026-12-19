//! Opt-in release check for Waylode itself.
//!
//! This module answers one question — "is there a newer published Waylode
//! than the one running?" — and it answers it without adding a dependency and
//! without an HTTP client. Candidates come from `git ls-remote --tags` against
//! the project's own public repository, which works for three reasons:
//!
//!   * `git` is already a hard requirement of the application, so there is no
//!     new tool to install and no new attack surface;
//!   * the tag namespace of a public repo is readable anonymously, so the
//!     check needs no `gh` CLI, no token, and no API rate-limit budget;
//!   * the `git ls-remote` child is spawned outside any repository with user
//!     and system git configs disabled (`GIT_CONFIG_GLOBAL` -> null device,
//!     `GIT_CONFIG_NOSYSTEM=1`, `credential.helper` and `http.extraHeader`
//!     blanked), while preserving standard proxy/TLS environment variables.
//!
//! A tag is only a candidate. It is announced once its release is *published*,
//! confirmed by one bounded `HEAD` of the release's checksum asset
//! ([`release_marker_asset`]), because the release workflow runs for many
//! minutes after a tag is pushed and may never finish.
//!
//! It is deliberately *opt-in*: nothing here runs until the user turns the
//! preference on or presses "Check now". The frontend owns that gate; this
//! module performs a check only when it is called.
//!
//! ## Fail-closed reporting
//!
//! [`UpdateCheck::checked`] separates "the check ran" from "the check found
//! nothing". A network failure, a missing `git`, or an unparseable tag list
//! returns `checked: false` with an `error`, never `update_available: false`.
//! An unreachable server must not be able to render as "you are up to date".

pub mod verify;

use crate::engine::process;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// Embedded `src-tauri/tauri.conf.json` carrying `plugins.updater.pubkey` and
/// `plugins.updater.endpoints`.
const EMBEDDED_TAURI_CONF: &str = include_str!("../../tauri.conf.json");

/// Maximum bytes read when fetching a signed channel manifest (512 KiB).
const MANIFEST_FETCH_CAP: usize = 512 * 1024;

/// HTTPS-only protocol pinning for curl manifest fetches (matches
/// `tool_install::release::CURL_HTTPS_ONLY`).
const CURL_HTTPS_ONLY: [&str; 4] = ["--proto", "=https", "--proto-redir", "=https"];

/// Upstream repository, taken from `Cargo.toml`'s `repository` field so the
/// URL cannot drift from the package metadata.
pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");

/// Version of the running build. `scripts/check-release-version.mjs` gates
/// every release on this agreeing with `tauri.conf.json` and `package.json`,
/// so one constant is enough.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Wall-clock ceiling for the tag listing.
///
/// Deliberately *not* [`crate::engine::process::NETWORK_TIMEOUT`] (30 min):
/// that budget exists for multi-gigabyte clones and fetches. A version check
/// transfers a few kilobytes of ref names, and one that has not answered in
/// twenty seconds has failed as far as the user is concerned.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

/// Wall-clock ceiling for a single published-release HTTP HEAD probe.
#[cfg(test)]
const HTTP_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Shared wall-clock ceiling across `git ls-remote` plus every release HEAD
/// probe in one update check. Prevents slow/tarpitted probes from stacking
/// into a multi-minute hang on a single check.
const CHECK_TOTAL_TIMEOUT: Duration = Duration::from_secs(35);

/// Upper bound on ref lines parsed from one listing.
///
/// `git` output is already byte-capped, but that cap is sized for git data,
/// not for this. A repository that somehow published a hundred thousand tags
/// should make this check give up loudly rather than spend the time.
const MAX_TAG_LINES: usize = 5_000;

/// Outcome of one update check, shaped for direct rendering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheck {
    /// Version of the running build.
    pub current_version: String,
    /// Newest published version on the checked channel, empty when the check
    /// did not run.
    pub latest_version: String,
    /// True only when a strictly newer release exists on the checked channel.
    /// Meaningless unless `checked` is true.
    pub update_available: bool,
    /// Where to send the user. Always populated, so "could not check" can
    /// still offer the releases page.
    pub release_url: String,
    /// Whether the check actually completed. False means the rest of the
    /// answer is unknown, not negative.
    pub checked: bool,
    /// Why the check could not run, when `checked` is false.
    pub error: Option<String>,
    /// Channel checked (`"stable"` or `"beta"`).
    pub channel: String,
    /// Host CPU architecture (`std::env::consts::ARCH`).
    pub arch: String,
    /// Detected installation method (`"macos_app"`, `"macos_translocated"`,
    /// `"linux_appimage"`, `"linux_deb"`, `"linux_rpm"`, `"windows_installer"`,
    /// `"dev_build"`, or `"unknown"`).
    pub install_method: String,
    /// Exact release asset filename recommended for this host & install method
    /// when `update_available` is true, matching `scripts/check-release-assets.mjs`.
    pub recommended_asset: Option<String>,
    /// Direct URL to the release's `Waylode_<version>_SHA256SUMS.txt` file
    /// when `update_available` is true.
    pub checksums_url: Option<String>,
}

impl UpdateCheck {
    #[cfg(test)]
    pub(crate) fn failed(error: String) -> Self {
        Self::failed_on(Channel::Stable, error)
    }

    pub(crate) fn failed_on(channel: Channel, error: String) -> Self {
        Self {
            current_version: CURRENT_VERSION.to_string(),
            latest_version: String::new(),
            update_available: false,
            release_url: releases_url(),
            checked: false,
            error: Some(error),
            channel: channel.label().to_string(),
            arch: std::env::consts::ARCH.to_string(),
            install_method: detect_install_method().to_string(),
            recommended_asset: None,
            checksums_url: None,
        }
    }
}

/// Pure classifier for the running installation method, separated from live
/// process/filesystem queries so every host layout is unit-testable.
pub fn classify_install_method(
    os: &str,
    exe: Option<&Path>,
    appimage_env: bool,
    debug_build: bool,
    has_dpkg_package: bool,
    has_dpkg_db: bool,
    has_rpm_db: bool,
) -> &'static str {
    let looks_like_cargo_target = exe.is_some_and(|p| {
        let s = p.to_string_lossy();
        s.contains("/target/debug/")
            || s.contains("/target/release/")
            || s.contains("\\target\\debug\\")
            || s.contains("\\target\\release\\")
    });

    match os {
        "macos" => {
            if let Some(path) = exe {
                if crate::desktop::launch_agent::is_translocated(path) {
                    return "macos_translocated";
                }
                #[cfg(feature = "gui")]
                if crate::desktop::permissions::app_bundle_root(path).is_some() {
                    return "macos_app";
                }
            }
            if debug_build || looks_like_cargo_target {
                "dev_build"
            } else {
                "unknown"
            }
        }
        "linux" => {
            if appimage_env {
                return "linux_appimage";
            }
            if debug_build || looks_like_cargo_target {
                return "dev_build";
            }
            let system_path = exe.is_some_and(|p| {
                let s = p.to_string_lossy();
                s.starts_with("/usr/") || s.starts_with("/opt/")
            });
            if system_path {
                if has_dpkg_package {
                    return "linux_deb";
                }
                if has_rpm_db && !has_dpkg_db {
                    return "linux_rpm";
                }
                if has_dpkg_db {
                    return "linux_deb";
                }
            }
            "unknown"
        }
        "windows" => {
            if debug_build || looks_like_cargo_target {
                "dev_build"
            } else if exe.is_some() {
                "windows_installer"
            } else {
                "unknown"
            }
        }
        _ => "unknown",
    }
}

/// Detects how the running Waylode executable was installed on this host.
/// Read-only and subprocess-free.
pub fn detect_install_method() -> &'static str {
    let exe = std::env::current_exe().ok();
    let appimage_env = std::env::var_os("APPIMAGE").is_some_and(|v| !v.is_empty());
    let has_dpkg_package = Path::new("/var/lib/dpkg/info/waylode.list").exists();
    let has_dpkg_db = Path::new("/var/lib/dpkg/status").exists();
    let has_rpm_db =
        Path::new("/var/lib/rpm").exists() || Path::new("/usr/lib/sysimage/rpm").exists();
    classify_install_method(
        std::env::consts::OS,
        exe.as_deref(),
        appimage_env,
        cfg!(debug_assertions),
        has_dpkg_package,
        has_dpkg_db,
        has_rpm_db,
    )
}

/// Exact release asset filename matching `scripts/check-release-assets.mjs`
/// for `(version, os, arch, install_method)`, or `None` when no installer
/// asset applies (e.g. a dev build, an unsupported arch, or a beta `.rpm`
/// which the release workflow omits because RPM forbids `-` in versions).
pub fn recommended_asset_for(
    version: Version,
    os: &str,
    arch: &str,
    install_method: &str,
) -> Option<String> {
    if install_method == "dev_build" {
        return None;
    }
    match (os, arch, install_method) {
        ("macos", _, _) => Some(format!("Waylode_{version}_universal.dmg")),
        ("linux", "x86_64", "linux_appimage") => Some(format!("Waylode_{version}_amd64.AppImage")),
        ("linux", "x86_64", "linux_rpm") => {
            if version.is_beta() {
                None
            } else {
                Some(format!("Waylode-{version}-1.x86_64.rpm"))
            }
        }
        ("linux", "x86_64", _) => Some(format!("Waylode_{version}_amd64.deb")),
        ("linux", "aarch64", "linux_appimage") => {
            Some(format!("Waylode_{version}_aarch64.AppImage"))
        }
        ("linux", "aarch64", "linux_rpm") => {
            if version.is_beta() {
                None
            } else {
                Some(format!("Waylode-{version}-1.aarch64.rpm"))
            }
        }
        ("linux", "aarch64", _) => Some(format!("Waylode_{version}_arm64.deb")),
        ("windows", "x86_64", _) => Some(format!("Waylode_{version}_x64-setup.exe")),
        ("windows", "aarch64", _) => Some(format!("Waylode_{version}_arm64-setup.exe")),
        _ => None,
    }
}

/// Direct download URL for a release's SHA-256 checksums file.
pub fn release_checksums_url(tag: &str, version: Version) -> String {
    format!(
        "{}/releases/download/{}/{}",
        REPOSITORY_URL.trim_end_matches(".git"),
        crate::github::percent_encode_tag(tag),
        release_marker_asset(version)
    )
}

/// Landing page listing every published release.
pub fn releases_url() -> String {
    format!("{}/releases", REPOSITORY_URL.trim_end_matches(".git"))
}

/// Permalink for one release tag.
pub fn release_tag_url(tag: &str) -> String {
    format!(
        "{}/releases/tag/{}",
        REPOSITORY_URL.trim_end_matches(".git"),
        crate::github::percent_encode_tag(tag)
    )
}

/// A parsed release version: a stable `MAJOR.MINOR.PATCH`, or the beta of
/// one, `MAJOR.MINOR.PATCH-beta.N`.
///
/// These are the only two shapes `scripts/check-release-version.mjs` lets a
/// release carry. Other pre-release spellings (`-rc.1`, `-beta`, `-0`) and
/// build metadata (`+build`) are not modelled and never parse.
///
/// Ordering is SemVer precedence for those two shapes: the numeric fields
/// first, then a beta below the stable release of the same numbers, then
/// betas by number. So `0.2.0-beta.1 < 0.2.0-beta.2 < 0.2.0 < 0.2.1-beta.1`,
/// which is what carries a beta user onto the stable that follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// `N` of a `-beta.N` version; `None` for a stable release.
    pub beta: Option<u64>,
}

impl Version {
    /// Whether this is a beta (`-beta.N`) rather than a stable release.
    pub fn is_beta(&self) -> bool {
        self.beta.is_some()
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.beta, other.beta) {
                (None, None) => Ordering::Equal,
                // A stable release outranks every beta of the same numbers.
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(&b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The canonical spelling, `1.2.3` or `1.2.3-beta.4`: the one the release
/// workflow names tags and assets with. Every place that prints a version
/// goes through this, so a beta's suffix cannot be dropped in one of them.
impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(beta) = self.beta {
            write!(f, "-beta.{beta}")?;
        }
        Ok(())
    }
}

/// The largest beta number: it becomes the MSI installer's fourth version
/// field, which holds at most 65535 (see `msiVersion` in
/// `scripts/check-release-version.mjs`).
const MAX_BETA: u64 = 65_535;

/// Parses a bare `MAJOR.MINOR.PATCH` or `MAJOR.MINOR.PATCH-beta.N` version.
///
/// Strict on purpose: exactly three numeric components, optionally followed by
/// exactly `-beta.N` with `N` from 1 to 65535 and no leading zero, and no
/// leading `v`. Anything else returns `None` rather than a partially-guessed
/// version, because a misparse here silently changes which build a user is
/// told to install.
pub fn parse_version(text: &str) -> Option<Version> {
    let (core, beta) = match text.split_once('-') {
        None => (text, None),
        Some((core, pre)) => {
            let number = pre.strip_prefix("beta.")?;
            if number.is_empty()
                || number.starts_with('0')
                || !number.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let number = number.parse::<u64>().ok()?;
            if number > MAX_BETA {
                return None;
            }
            (core, Some(number))
        }
    };
    let mut parts = core.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let patch = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let component = |raw: &str| -> Option<u64> {
        // `u64::from_str` accepts a leading `+`; a version component must be
        // plain digits, and an empty component must not parse.
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        raw.parse::<u64>().ok()
    };
    Some(Version {
        major: component(major)?,
        minor: component(minor)?,
        patch: component(patch)?,
        beta,
    })
}

/// Parses one release tag (`v1.2.3`, `v1.2.3-beta.4`, or either without the
/// `v`) into a version.
///
/// A beta parses, but whether it is a candidate is the [`Channel`]'s call:
/// offering a beta to someone who has not asked for betas is a decision they
/// have not made. Any other pre-release (`v1.2.3-rc.1`) or build suffix
/// (`v1.2.3+build`) returns `None` and is never proposed.
pub fn parse_release_tag(tag: &str) -> Option<Version> {
    let trimmed = tag.trim();
    let bare = trimmed.trim_prefix('v');
    parse_version(bare)
}

/// Which releases a check may announce.
///
/// The choice only filters the tag list after it arrives; it never travels
/// with the request (scripts/update-privacy-contract.test.ts reads that
/// request), so the upstream learns nothing about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Channel {
    /// Stable releases only. The default: nobody is offered a beta unasked.
    #[default]
    Stable,
    /// Stable releases and betas, whichever is newest.
    Beta,
}

impl Channel {
    /// The channel for the frontend's "include betas" preference.
    pub fn from_include_betas(include_betas: bool) -> Self {
        if include_betas {
            Self::Beta
        } else {
            Self::Stable
        }
    }

    /// Whether a release of `version` belongs on this channel.
    pub fn admits(self, version: Version) -> bool {
        match self {
            Self::Stable => !version.is_beta(),
            Self::Beta => true,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
        }
    }
}

/// Extracts every stable version from `git ls-remote --tags --refs` output,
/// highest first. See [`release_tags`].
pub fn stable_tags(ls_remote_output: &str) -> Result<Vec<(String, Version)>, String> {
    release_tags(ls_remote_output, Channel::Stable)
}

/// Extracts every version on `channel` from `git ls-remote --tags --refs`
/// output, highest first.
///
/// Each line is `<sha>\trefs/tags/<name>`. Lines that do not match that shape,
/// tags that are not release versions, and releases `channel` does not admit
/// are skipped: a repository is free to carry tags this scheme does not
/// describe.
///
/// Returns the tag text alongside the version, so the caller links to the tag
/// the remote actually published rather than a reconstructed guess.
pub fn release_tags(
    ls_remote_output: &str,
    channel: Channel,
) -> Result<Vec<(String, Version)>, String> {
    let mut found: Vec<(String, Version)> = Vec::new();
    let mut seen = 0usize;
    for line in ls_remote_output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        seen += 1;
        if seen > MAX_TAG_LINES {
            return Err(format!(
                "remote published more than {MAX_TAG_LINES} tags; refusing to scan further"
            ));
        }
        let Some((_sha, refname)) = line.split_once('\t') else {
            continue;
        };
        // `--refs` suppresses peeled `^{}` entries, but strip defensively so a
        // git that ignores the flag cannot produce a bogus tag name.
        let Some(tag) = refname.trim().strip_prefix("refs/tags/") else {
            continue;
        };
        let tag = tag.trim_suffix("^{}");
        let Some(version) = parse_release_tag(tag) else {
            continue;
        };
        if !channel.admits(version) {
            continue;
        }
        match found.iter_mut().find(|(_, known)| *known == version) {
            None => found.push((tag.to_string(), version)),
            // Several spellings of one version (`1.5.0`, `v01.5.0`, `v1.5.0`):
            // keep the best-ranked one, the first listed among equals.
            Some(existing) => {
                if spelling_rank(tag, version) > spelling_rank(&existing.0, version) {
                    existing.0 = tag.to_string();
                }
            }
        }
    }
    found.sort_by_key(|(_, version)| std::cmp::Reverse(*version));
    Ok(found)
}

/// The highest stable tag in a listing, published or not. See [`stable_tags`].
pub fn latest_stable_tag(ls_remote_output: &str) -> Result<Option<(String, Version)>, String> {
    Ok(stable_tags(ls_remote_output)?.into_iter().next())
}

/// Prefix of the tags the release workflow publishes.
///
/// Coupled to `.github/workflows/release.yml`, which triggers on `v*` tags
/// only: a bare `1.2.3` tag never gets a release, so when both spellings of a
/// version exist [`stable_tags`] keeps this one.
const RELEASE_TAG_PREFIX: char = 'v';

/// How likely the release workflow published `tag`: the canonical
/// `v<version>` spelling (2), any other `v` spelling such as `v01.5.0` (1), a
/// bare spelling (0).
fn spelling_rank(tag: &str, version: Version) -> u8 {
    let canonical = format!("{RELEASE_TAG_PREFIX}{version}");
    if tag == canonical {
        2
    } else if tag.starts_with(RELEASE_TAG_PREFIX) {
        1
    } else {
        0
    }
}

/// How many tags newer than the running build are probed for a published
/// release. A tag with no release is the exception, not a queue; the bound
/// keeps a repository with many such tags from turning one check into many
/// network round trips.
///
/// Newer tags beyond the bound are unverified, and [`evaluate`] *fails closed*
/// on them (`checked: false`) rather than raising the bound or reporting up to
/// date: a published release may sit behind them.
const MAX_RELEASE_PROBES: usize = 5;

/// Name of the asset a *finished* release carries and a draft does not expose.
///
/// `scripts/check-release-assets.mjs` names it (`checksums`) and
/// `release-state.mjs` uploads it last, after every installer and before the
/// draft is published, so it is public exactly when users can install the
/// release. A test pins this format to that script.
pub fn release_marker_asset(version: Version) -> String {
    format!("Waylode_{version}_SHA256SUMS.txt")
}

/// Whether the release for `tag` is published: its checksum asset answers an
/// anonymous request, which a draft's assets do not.
///
/// A pushed tag says nothing about that. The release workflow runs for many
/// minutes after the tag lands, may fail, and publishes only when green, so
/// announcing every tag told every user about builds nobody could install (and
/// a mistaken `v9.0.0` stayed announced until someone deleted it).
#[cfg(test)]
fn release_is_published_with_timeout(
    tag: &str,
    version: Version,
    timeout: Duration,
) -> Result<bool, CommandError> {
    let url = release_checksums_url(tag, version);
    crate::tool_install::release::http_head_ok_with_timeout(&url, timeout)
}

/// Runs a probe against a shared wall-clock deadline so stacked probes cannot
/// outlive [`CHECK_TOTAL_TIMEOUT`].
#[cfg(test)]
fn probe_with_deadline(
    deadline: Instant,
    now: Instant,
    tag: &str,
    version: Version,
    probe: &dyn Fn(&str, Version, Duration) -> Result<bool, CommandError>,
) -> Result<bool, CommandError> {
    let remaining = deadline.saturating_duration_since(now);
    if remaining.is_zero() {
        return Err("update check deadline exceeded before confirming published releases".into());
    }
    probe(tag, version, remaining.min(HTTP_PROBE_TIMEOUT))
}

/// Builds the [`UpdateCheck`] for a known-good tag listing.
///
/// `published` answers whether the release behind a tag is installable. It is
/// asked only about tags newer than `current_version`, newest first, at most
/// [`MAX_RELEASE_PROBES`] of them; the first one it confirms is the update. If
/// it cannot answer, the whole check fails rather than guessing in either
/// direction: an unverifiable tag is neither announced nor ruled out. Likewise
/// when the budget is spent and newer tags remain unasked.
///
/// Split from [`check_for_update`] so the whole decision — including the
/// "remote has no stable tag at all" and "remote is behind us" branches — is
/// testable without touching the network.
pub fn evaluate(
    current_version: &str,
    ls_remote_output: &str,
    published: &dyn Fn(&str, Version) -> Result<bool, CommandError>,
) -> UpdateCheck {
    evaluate_on(
        Channel::Stable,
        current_version,
        ls_remote_output,
        published,
    )
}

/// [`evaluate`] for one [`Channel`].
pub fn evaluate_on(
    channel: Channel,
    current_version: &str,
    ls_remote_output: &str,
    published: &dyn Fn(&str, Version) -> Result<bool, CommandError>,
) -> UpdateCheck {
    evaluate_detailed(channel, current_version, ls_remote_output, published).check
}

/// The answer for a tag whose release is confirmed published.
fn announce(channel: Channel, current_version: &str, tag: &str, version: Version) -> UpdateCheck {
    let install_method = detect_install_method();
    UpdateCheck {
        current_version: current_version.to_string(),
        latest_version: version.to_string(),
        update_available: true,
        release_url: release_tag_url(tag),
        checked: true,
        error: None,
        channel: channel.label().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        install_method: install_method.to_string(),
        recommended_asset: recommended_asset_for(
            version,
            std::env::consts::OS,
            std::env::consts::ARCH,
            install_method,
        ),
        checksums_url: Some(release_checksums_url(tag, version)),
    }
}

/// [`evaluate`]'s answer plus whether it is the *deterministic* fail-closed
/// state: the probe budget was spent with newer tags unasked. Only that state
/// is a function of the listing alone, so only it may be remembered; a probe
/// that errored (`curl` missing, network down) can answer differently on the
/// next launch and is always re-run.
struct Evaluation {
    check: UpdateCheck,
    budget_exhausted: bool,
}

fn evaluate_detailed(
    channel: Channel,
    current_version: &str,
    ls_remote_output: &str,
    published: &dyn Fn(&str, Version) -> Result<bool, CommandError>,
) -> Evaluation {
    let plain = |check| Evaluation {
        check,
        budget_exhausted: false,
    };
    let Some(current) = parse_version(current_version) else {
        // Unreachable via CURRENT_VERSION (Cargo would reject a non-semver
        // package version), but this function is also the tested entry point.
        return plain(UpdateCheck::failed_on(
            channel,
            format!(
                "the running version '{current_version}' is not a MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-beta.N version"
            ),
        ));
    };
    let tags = match release_tags(ls_remote_output, channel) {
        Ok(found) => found,
        Err(error) => return plain(UpdateCheck::failed_on(channel, error)),
    };
    let install_method = detect_install_method();
    let up_to_date = |latest: Version| UpdateCheck {
        current_version: current_version.to_string(),
        latest_version: latest.to_string(),
        update_available: false,
        release_url: releases_url(),
        checked: true,
        error: None,
        channel: channel.label().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        install_method: install_method.to_string(),
        recommended_asset: None,
        checksums_url: None,
    };
    let Some((_, newest)) = tags.first() else {
        // Only betas published so far is an answer for the stable channel,
        // not a failure: the check ran, and there is no stable release to
        // offer. A listing with no release tag at all still fails, since it is
        // as likely to be a wrong or empty answer as a real one.
        if channel == Channel::Stable
            && release_tags(ls_remote_output, Channel::Beta).is_ok_and(|betas| !betas.is_empty())
        {
            return plain(up_to_date(current));
        }
        return plain(UpdateCheck::failed_on(
            channel,
            "the repository published no release tag to compare against".into(),
        ));
    };
    if *newest <= current {
        return plain(up_to_date(*newest));
    }
    let newer: Vec<&(String, Version)> = tags
        .iter()
        .filter(|(_, version)| *version > current)
        .collect();
    for (tag, version) in newer.iter().copied().take(MAX_RELEASE_PROBES) {
        match published(tag, *version) {
            Ok(true) => {
                return plain(announce(channel, current_version, tag, *version));
            }
            Ok(false) => {}
            Err(error) => {
                return plain(UpdateCheck::failed_on(
                    channel,
                    format!(
                        "could not confirm that {tag} is a published release: {error}",
                        error = error.message()
                    ),
                ))
            }
        }
    }
    let unverified = newer.len().saturating_sub(MAX_RELEASE_PROBES);
    if unverified > 0 {
        // Fails closed: a published release may sit behind the unpublished
        // tags that used the budget, so "up to date" is not known.
        return Evaluation {
            check: UpdateCheck::failed_on(
                channel,
                format!(
                    "{unverified} newer {} went unverified after {MAX_RELEASE_PROBES} unpublished tags; see the releases page",
                    if unverified == 1 { "tag" } else { "tags" }
                ),
            ),
            budget_exhausted: true,
        };
    }
    // Every tag newer than this build was probed and none has a published
    // release: nothing is installable, so there is nothing to announce.
    plain(up_to_date(current))
}

/// How long a remembered fail-closed answer is trusted without re-probing.
const FAIL_CLOSED_BACKOFF_SECS: u64 = 24 * 60 * 60;

/// The remembered fail-closed answer. Lives in the platform cache directory
/// (state that can be rebuilt at any time), so deleting it costs one round of
/// probes and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FailClosedRecord {
    /// Local version the answer was computed for.
    version: String,
    /// [`tip_fingerprint`] of the listing the answer was computed for.
    tip: String,
    /// Unix seconds when the probes ran.
    recorded_at: u64,
    /// The fail-closed reason, replayed verbatim.
    error: String,
}

/// Fingerprint of everything in the listing that could change the verdict:
/// the channel, and every tag on it newer than `current_version`, with the
/// commit it points at. A new tag, a moved tag or a removed tag all change
/// it; tags at or below the running version cannot, so they do not. The
/// channel is part of it because one listing answers the two channels
/// differently.
///
/// Enforces [`MAX_TAG_LINES`] before allocating or sorting so an oversized
/// remote listing fails closed immediately instead of consuming unbounded
/// memory or CPU.
///
/// FNV-1a over the sorted `sha\ttag` lines: dependency-free and stable across
/// Rust versions, which `DefaultHasher` does not promise for a value written
/// to disk.
fn tip_fingerprint(
    ls_remote_output: &str,
    current_version: &str,
    channel: Channel,
) -> Result<String, String> {
    let current = parse_version(current_version);
    let mut lines: Vec<&str> = Vec::new();
    let mut seen: usize = 0;
    for raw in ls_remote_output.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        seen += 1;
        if seen > MAX_TAG_LINES {
            return Err(format!(
                "remote advertised more than {MAX_TAG_LINES} tags; refusing to parse an unbounded listing"
            ));
        }
        let Some((_, refname)) = line.split_once('\t') else {
            continue;
        };
        let Some(tag) = refname.trim().strip_prefix("refs/tags/") else {
            continue;
        };
        let tag = tag.trim_suffix("^{}");
        let admit = match (parse_release_tag(tag), current) {
            (Some(version), _) if !channel.admits(version) => false,
            (Some(version), Some(current)) => version > current,
            (Some(_), None) => true,
            _ => false,
        };
        if admit {
            lines.push(line);
        }
    }
    lines.sort_unstable();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let seed = format!("channel={}", channel.label());
    for line in std::iter::once(seed.as_str()).chain(lines) {
        for byte in line.bytes().chain(std::iter::once(b'\n')) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    Ok(format!("{hash:016x}"))
}

/// Where the fail-closed record lives, when the platform cache directory
/// resolves.
#[cfg(test)]
fn record_path() -> Option<std::path::PathBuf> {
    crate::tool_config::default_cache_dir().map(|dir| dir.join("update-check.json"))
}

#[cfg(test)]
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Reads the record, treating a missing, unreadable or corrupt file as "no
/// record": the caller then probes normally. The failure direction is always
/// toward probing, never toward a stale answer.
fn read_record(path: &std::path::Path) -> Option<FailClosedRecord> {
    use std::io::Read;
    // Never follow symlinks or block on FIFOs/special files at the cache path.
    if !std::fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let mut text = String::new();
    // One byte past the cap tells "exactly the cap" from "more than the cap".
    std::fs::File::open(path)
        .ok()?
        .take(MAX_RECORD_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    serde_json::from_str(&text).ok()
}

/// A real record is a few hundred bytes. A file past this is not one, so it is
/// never read whole: it counts as "no record" and the check probes.
const MAX_RECORD_BYTES: u64 = 64 * 1024;

/// [`evaluate`] with the fail-closed back-off.
///
/// A deterministic fail-closed result (probe budget spent, newer tags
/// unasked) cannot change until the listing, the running version or the
/// published releases do, yet every launch repeated its up to
/// [`MAX_RELEASE_PROBES`] HTTP probes. So that result is recorded at
/// `record_path`, and a later call with the same version and the same tip
/// fingerprint, less than [`FAIL_CLOSED_BACKOFF_SECS`] later, skips the
/// probes and replays it. The replay is the same `checked: false` failure, so
/// the verdict does not loosen; any other outcome clears the record.
///
/// `now` is unix seconds, injected so the 24 h rule is testable. The
/// `ls-remote` that produced `ls_remote_output` is the caller's one per
/// launch; it is what detects a changed tip.
pub fn evaluate_with_backoff(
    current_version: &str,
    ls_remote_output: &str,
    published: &dyn Fn(&str, Version) -> Result<bool, CommandError>,
    record_path: Option<&std::path::Path>,
    now: u64,
) -> UpdateCheck {
    evaluate_with_backoff_on(
        Channel::Stable,
        current_version,
        ls_remote_output,
        published,
        record_path,
        now,
    )
}

/// [`evaluate_with_backoff`] for one [`Channel`]. The remembered answer is
/// keyed on the channel (through [`tip_fingerprint`]), so switching betas on
/// or off never replays the other channel's answer.
pub fn evaluate_with_backoff_on(
    channel: Channel,
    current_version: &str,
    ls_remote_output: &str,
    published: &dyn Fn(&str, Version) -> Result<bool, CommandError>,
    record_path: Option<&std::path::Path>,
    now: u64,
) -> UpdateCheck {
    evaluate_with_backoff_mode(
        channel,
        current_version,
        ls_remote_output,
        published,
        record_path,
        now,
        false,
    )
}

/// [`evaluate_with_backoff_on`] with an explicit `manual` flag. When `manual`
/// is true (e.g. "Check now" or menu action), the 24h fail-closed backoff
/// cache is bypassed so the check runs a fresh bounded probe pass and updates
/// or clears the cache record.
pub fn evaluate_with_backoff_mode(
    channel: Channel,
    current_version: &str,
    ls_remote_output: &str,
    published: &dyn Fn(&str, Version) -> Result<bool, CommandError>,
    record_path: Option<&std::path::Path>,
    now: u64,
    manual: bool,
) -> UpdateCheck {
    let tip = match tip_fingerprint(ls_remote_output, current_version, channel) {
        Ok(tip) => tip,
        Err(error) => return UpdateCheck::failed_on(channel, error),
    };
    if !manual {
        if let Some(record) = record_path.and_then(read_record) {
            // `recorded_at > now` is a clock that moved backwards: not evidence of
            // recency, so it probes.
            let fresh =
                record.recorded_at <= now && now - record.recorded_at < FAIL_CLOSED_BACKOFF_SECS;
            if fresh && record.version == current_version && record.tip == tip {
                // The tag list cannot show a release that finishes uploading
                // under an unchanged tag, so one probe of the newest newer tag
                // stands in for the five: published ends the back-off, an error
                // fails the check without touching the record, and unpublished
                // replays the recorded failure.
                let newest = parse_version(current_version).and_then(|current| {
                    release_tags(ls_remote_output, channel)
                        .ok()?
                        .into_iter()
                        .find(|(_, version)| *version > current)
                });
                if let Some((tag, version)) = newest {
                    match published(&tag, version) {
                        Ok(true) => {
                            if let Some(path) = record_path {
                                clear_record(path);
                            }
                            return announce(channel, current_version, &tag, version);
                        }
                        Ok(false) => return UpdateCheck::failed_on(channel, record.error),
                        Err(error) => {
                            return UpdateCheck::failed_on(
                                channel,
                                format!(
                                    "could not confirm that {tag} is a published release: {error}",
                                    error = error.message()
                                ),
                            )
                        }
                    }
                }
            }
        }
    }
    let evaluation = evaluate_detailed(channel, current_version, ls_remote_output, published);
    if let Some(path) = record_path {
        if evaluation.budget_exhausted {
            let record = FailClosedRecord {
                version: current_version.to_string(),
                tip,
                recorded_at: now,
                error: evaluation.check.error.clone().unwrap_or_default(),
            };
            let written = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| {
                    serde_json::to_vec(&record)
                        .map_err(std::io::Error::other)
                        .and_then(|body| devmap_query::write_atomic(path, &body).map(|_| ()))
                });
            if let Err(error) = written {
                log::warn!(target: "updates", "could not record the fail-closed update check: {error}");
            }
        } else {
            clear_record(path);
        }
    }
    evaluation.check
}

fn clear_record(path: &std::path::Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn!(target: "updates", "could not clear the fail-closed update record: {error}");
        }
    }
}

/// The one `ls-remote` per launch: the listing text, or why it failed.
#[cfg(test)]
type LsRemote = dyn Fn() -> Result<String, String>;
/// Whether a tag's release is published (see [`release_is_published_with_timeout`]).
#[cfg(test)]
type PublishedProbe = dyn Fn(&str, Version) -> Result<bool, CommandError>;

/// Everything [`run_check`] needs from the outside world. Production fills it
/// with [`CheckEnv::production`]; tests fill it with fakes, so the wiring
/// between the real `ls-remote`, clock and record path and
/// [`evaluate_with_backoff`] is exercised rather than assumed.
#[cfg(test)]
struct CheckEnv {
    channel: Channel,
    current_version: String,
    ls_remote: Box<LsRemote>,
    published: Box<PublishedProbe>,
    record_path: Option<std::path::PathBuf>,
    now: u64,
    manual: bool,
}

#[cfg(test)]
impl CheckEnv {
    /// The real version, probe, record path and clock around `ls_remote`.
    /// The network request itself is spelled out in [`check_for_update_with_options`],
    /// where `scripts/update-privacy-contract.test.ts` reads it.
    fn production(
        channel: Channel,
        manual: bool,
        deadline: Instant,
        ls_remote: Box<LsRemote>,
    ) -> Self {
        Self {
            channel,
            current_version: CURRENT_VERSION.to_string(),
            ls_remote,
            published: Box::new(move |tag, version| {
                probe_with_deadline(
                    deadline,
                    Instant::now(),
                    tag,
                    version,
                    &release_is_published_with_timeout,
                )
            }),
            record_path: record_path(),
            now: now_unix(),
            manual,
        }
    }
}

/// One launch's check: a single `ls-remote`, then the back-off evaluation.
#[cfg(test)]
fn run_check(env: &CheckEnv) -> UpdateCheck {
    match (env.ls_remote)() {
        Ok(listing) => evaluate_with_backoff_mode(
            env.channel,
            &env.current_version,
            &listing,
            &*env.published,
            env.record_path.as_deref(),
            env.now,
            env.manual,
        ),
        Err(error) => UpdateCheck::failed_on(env.channel, error),
    }
}

/// Resolves the `git` binary without invoking the macOS `xcrun` stub when a
/// real `git` is available.
#[cfg(test)]
fn resolve_git_binary() -> Result<std::path::PathBuf, String> {
    let git = std::path::PathBuf::from(
        process::find_external_tool("git").ok_or_else(|| "git is not installed".to_string())?,
    );
    #[cfg(target_os = "macos")]
    let git = {
        let real_dirs: Vec<std::path::PathBuf> = process::REAL_GIT_DIRS
            .iter()
            .map(std::path::PathBuf::from)
            .collect();
        process::past_xcrun_git_shim(git, &real_dirs, &process::developer_dirs())
    };
    Ok(git)
}

/// Builds an isolated, repo-less `git` command that never reads `~/.gitconfig`,
/// `/etc/gitconfig`, or any enclosing `.git/config` above `cwd`, and explicitly
/// clears `credential.helper`, `http.extraHeader`, `SSH_ASKPASS`, and
/// `GIT_HTTP_USER_AGENT`, while keeping standard proxy/TLS environment
/// variables intact.
#[cfg(test)]
fn build_isolated_git_command(git: &Path) -> Command {
    build_isolated_git_command_in(git, &std::env::temp_dir())
}

#[cfg(test)]
fn build_isolated_git_command_in(git: &Path, cwd: &Path) -> Command {
    #[cfg(windows)]
    const NULL_DEVICE: &str = "NUL";
    #[cfg(not(windows))]
    const NULL_DEVICE: &str = "/dev/null";

    // Built by the process seam (resolved program, pinned git environment,
    // null stdin, piped output); only the isolation is added here.
    let mut cmd = process::build_capture_command(
        &git.to_string_lossy(),
        &[],
        Some(cwd),
        &[],
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .as_deref(),
    );
    cmd.env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_DISCOVERY_ACROSS_FILESYSTEM", "0")
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "credential.helper")
        .env("GIT_CONFIG_VALUE_0", "")
        .env("GIT_CONFIG_KEY_1", "http.extraHeader")
        .env("GIT_CONFIG_VALUE_1", "")
        .env_remove("SSH_ASKPASS")
        .env_remove("GIT_HTTP_USER_AGENT");
    // Stop git from walking upward into a parent repository's `.git/config`
    // if `TMPDIR` sits inside a git working tree.
    if let Some(parent) = cwd.parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", parent);
    }
    cmd
}

/// Builds the signed channel manifest URL for `channel` from the build-time
/// `REPOSITORY_URL` constant (`update-channels/{stable|beta}.json`).
pub fn channel_manifest_url(channel: Channel) -> String {
    format!(
        "{}/releases/download/update-channels/{}.json",
        REPOSITORY_URL.trim_end_matches(".git"),
        channel.label()
    )
}

/// Hardened curl arguments for fetching a signed channel manifest: disables
/// `~/.curlrc` (`-q`), pins initial request and every redirect hop to HTTPS,
/// bounds redirects and wall-clock timeouts, and sends zero tokens or headers.
fn curl_manifest_args_with_timeout(url: &str, timeout: Duration) -> Vec<String> {
    let secs = timeout.as_secs().max(1).to_string();
    let connect_secs = timeout.as_secs().clamp(1, 10).to_string();
    let mut args = vec![
        "-q".to_string(),
        "-sS".to_string(),
        "-f".to_string(),
        "-L".to_string(),
    ];
    args.extend(CURL_HTTPS_ONLY.iter().map(|s| (*s).to_string()));
    args.extend([
        "--max-redirs".to_string(),
        "5".to_string(),
        "--connect-timeout".to_string(),
        connect_secs,
        "--max-time".to_string(),
        secs,
        url.to_string(),
    ]);
    args
}

/// Fetches a signed channel manifest over hardened HTTPS within `timeout` and
/// [`MANIFEST_FETCH_CAP`].
fn fetch_signed_channel_manifest(url: &str, timeout: Duration) -> Result<String, String> {
    if timeout.is_zero() {
        return Err("update check deadline exceeded before fetching signed manifest".into());
    }
    verify::validate_https_url(url).map_err(|e| e.to_string())?;
    let curl =
        process::find_external_tool("curl").ok_or_else(|| "curl is not installed".to_string())?;
    let mut cmd = Command::new(&curl);
    cmd.args(curl_manifest_args_with_timeout(url, timeout));
    let run = process::run_bounded_capped(cmd, "curl manifest", timeout, None, MANIFEST_FETCH_CAP)
        .map_err(|e| e.into_message())?;
    let run = run
        .require_complete("curl manifest")
        .map_err(|e| e.into_message())?;
    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!(
                "signed manifest fetch failed (curl exit {})",
                run.status_code
            )
        } else {
            stderr
        });
    }
    String::from_utf8(run.stdout)
        .map_err(|e| format!("signed manifest response is not valid UTF-8: {e}"))
}

/// Verifies a fetched manifest JSON document (either a rolling channel
/// manifest with `waylode.meta` + `waylode.meta_sig` or a flat signed
/// [`verify::UpdateManifest`]) against `pubkey`, enforcing signature
/// verification, channel eligibility, and strict SemVer non-downgrade.
pub fn verify_manifest_document(
    manifest_json: &str,
    current_version: &str,
    channel: Channel,
    pubkey: &verify::MinisignPublicKey,
) -> Result<verify::ValidatedUpdate, verify::UpdaterError> {
    let release_channel = match channel {
        Channel::Stable => verify::ReleaseChannel::Stable,
        Channel::Beta => verify::ReleaseChannel::Beta,
    };
    let parsed_val: serde_json::Value = serde_json::from_str(manifest_json)
        .map_err(|e| verify::UpdaterError::InvalidManifestJson(e.to_string()))?;
    if parsed_val.get("waylode").is_some() {
        verify::verify_channel_manifest_json(
            manifest_json,
            current_version,
            release_channel,
            pubkey,
        )
    } else {
        verify::validate_manifest_json(
            manifest_json,
            current_version,
            release_channel,
            &pubkey.verifying_key,
        )
    }
}

/// Builds an [`UpdateCheck`] from a cryptographically verified update.
fn update_check_from_validated(
    channel: Channel,
    current_version: &str,
    validated: &verify::ValidatedUpdate,
) -> Result<UpdateCheck, verify::UpdaterError> {
    let current = verify::SemVer::parse(current_version)?;
    let candidate = verify::SemVer::parse(&validated.version)?;
    if candidate < current {
        return Err(verify::UpdaterError::DowngradeRefused {
            current: current_version.to_string(),
            candidate: validated.version.clone(),
        });
    }
    let install_method = detect_install_method();
    if candidate == current {
        return Ok(UpdateCheck {
            current_version: current_version.to_string(),
            latest_version: validated.version.clone(),
            update_available: false,
            release_url: releases_url(),
            checked: true,
            error: None,
            channel: channel.label().to_string(),
            arch: std::env::consts::ARCH.to_string(),
            install_method: install_method.to_string(),
            recommended_asset: None,
            checksums_url: None,
        });
    }
    let parsed_ver = parse_version(&validated.version);
    let tag = format!("v{}", validated.version);
    Ok(UpdateCheck {
        current_version: current_version.to_string(),
        latest_version: validated.version.clone(),
        update_available: true,
        release_url: validated
            .notes_url
            .clone()
            .unwrap_or_else(|| release_tag_url(&tag)),
        checked: true,
        error: None,
        channel: channel.label().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        install_method: install_method.to_string(),
        recommended_asset: parsed_ver.and_then(|v| {
            recommended_asset_for(
                v,
                std::env::consts::OS,
                std::env::consts::ARCH,
                install_method,
            )
        }),
        checksums_url: parsed_ver.map(|v| release_checksums_url(&tag, v)),
    })
}

/// Testable verified update check entrypoint accepting a custom manifest
/// fetcher, `current_version`, and `tauri_conf_json`. Returns the typed
/// [`verify::UpdaterError`] on security/verification failure; callers convert
/// any error to `UpdateCheck::failed_on` (`checked: false`).
pub fn check_for_update_verified_with_fetcher<F>(
    channel: Channel,
    current_version: &str,
    tauri_conf_json: &str,
    fetcher: F,
) -> Result<UpdateCheck, verify::UpdaterError>
where
    F: FnOnce(&str) -> Result<String, String>,
{
    let (pubkey, _endpoints) = verify::validate_tauri_updater_config(tauri_conf_json)?;
    let url = channel_manifest_url(channel);
    verify::validate_https_url(&url)?;
    let raw_manifest = fetcher(&url).map_err(verify::UpdaterError::InvalidManifestJson)?;
    let validated = verify_manifest_document(&raw_manifest, current_version, channel, &pubkey)?;
    update_check_from_validated(channel, current_version, &validated)
}

/// Runs the cryptographically verified update check against the signed channel
/// manifest.
///
/// Never panics and never returns `Err`: every failure mode (invalid key,
/// transport error, invalid signature, downgrade refusal) is reported with
/// `checked: false`.
pub fn check_for_update(channel: Channel) -> UpdateCheck {
    check_for_update_with_options(channel, false)
}

/// [`check_for_update`] with an explicit `manual` flag (true for "Check now").
pub fn check_for_update_with_options(channel: Channel, _manual: bool) -> UpdateCheck {
    let deadline = Instant::now() + CHECK_TOTAL_TIMEOUT;
    match check_for_update_verified_with_fetcher(
        channel,
        CURRENT_VERSION,
        EMBEDDED_TAURI_CONF,
        |url| {
            let budget = CHECK_TIMEOUT.min(deadline.saturating_duration_since(Instant::now()));
            fetch_signed_channel_manifest(url, budget)
        },
    ) {
        Ok(check) => check,
        Err(err) => UpdateCheck::failed_on(channel, err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    fn line(tag: &str) -> String {
        format!("0123456789abcdef0123456789abcdef01234567\trefs/tags/{tag}\n")
    }

    #[test]
    fn parses_plain_versions() {
        assert_eq!(
            parse_version("1.2.3"),
            Some(Version {
                major: 1,
                minor: 2,
                patch: 3,
                beta: None,
            })
        );
        assert_eq!(
            parse_version("0.0.0"),
            Some(Version {
                major: 0,
                minor: 0,
                patch: 0,
                beta: None,
            })
        );
    }

    #[test]
    fn rejects_malformed_versions() {
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "v1.2.3",
            "1..3",
            "1.2.",
            " 1.2.3",
            "+1.2.3",
            "1.2.-3",
            "01.02.03x",
        ] {
            assert_eq!(parse_version(bad), None, "expected {bad:?} to be rejected");
        }
    }

    #[test]
    fn leading_zero_components_still_parse() {
        // Not canonical semver, but numerically unambiguous; refusing it would
        // drop a legitimately published tag.
        assert_eq!(
            parse_version("01.02.03"),
            Some(Version {
                major: 1,
                minor: 2,
                patch: 3,
                beta: None,
            })
        );
    }

    #[test]
    fn release_tags_accept_optional_v_prefix() {
        assert!(parse_release_tag("v1.2.3").is_some());
        assert!(parse_release_tag("1.2.3").is_some());
        assert!(parse_release_tag("  v1.2.3  ").is_some());
    }

    #[test]
    fn prerelease_tags_other_than_beta_n_are_never_candidates() {
        for tag in [
            "v1.2.3-rc.1",
            "v1.2.3-beta",
            "1.2.3+build.7",
            "v2.0.0-alpha",
        ] {
            assert_eq!(parse_release_tag(tag), None, "{tag} must not be offered");
        }
    }

    #[test]
    fn picks_the_highest_stable_tag() {
        let output = format!(
            "{}{}{}{}",
            line("v1.2.9"),
            line("v1.3.0"),
            line("v1.2.10"),
            line("v1.3.0-rc.1"),
        );
        let (tag, version) = latest_stable_tag(&output).unwrap().unwrap();
        assert_eq!(tag, "v1.3.0");
        assert_eq!(
            version,
            Version {
                major: 1,
                minor: 3,
                patch: 0,
                beta: None,
            }
        );
    }

    #[test]
    fn compares_numerically_not_lexically() {
        // Multi-digit patch versions must compare numerically, not lexically.
        let output = format!("{}{}", line("v1.2.9"), line("v1.2.10"));
        let (tag, _) = latest_stable_tag(&output).unwrap().unwrap();
        assert_eq!(tag, "v1.2.10");
    }

    #[test]
    fn ignores_unrelated_and_malformed_refs() {
        let output = format!(
            "{}{}{}{}{}",
            line("nightly"),
            line("release-2024-01"),
            "garbage without a tab\n",
            "abc\trefs/heads/main\n",
            line("v1.0.0"),
        );
        let (tag, _) = latest_stable_tag(&output).unwrap().unwrap();
        assert_eq!(tag, "v1.0.0");
    }

    #[test]
    fn strips_peeled_tag_suffix() {
        let output = line("v1.0.0^{}");
        let (tag, _) = latest_stable_tag(&output).unwrap().unwrap();
        assert_eq!(tag, "v1.0.0");
    }

    #[test]
    fn no_stable_tag_yields_none() {
        let output = format!("{}{}", line("nightly"), line("v1.0.0-rc.1"));
        assert_eq!(latest_stable_tag(&output).unwrap(), None);
    }

    #[test]
    fn empty_output_yields_none() {
        assert_eq!(latest_stable_tag("").unwrap(), None);
    }

    #[test]
    fn refuses_an_unbounded_tag_listing() {
        let output: String = (0..MAX_TAG_LINES + 1)
            .map(|i| line(&format!("t{i}")))
            .collect();
        let error = latest_stable_tag(&output).unwrap_err();
        assert!(error.contains("refusing to scan"), "unexpected: {error}");
    }

    #[test]
    fn reports_an_available_update() {
        let result = evaluate("0.0.3", &line("v1.2.3"), &|_, _| Ok(true));
        assert!(result.checked);
        assert!(result.update_available);
        assert_eq!(result.latest_version, "1.2.3");
        assert!(result.release_url.ends_with("/releases/tag/v1.2.3"));
        assert_eq!(result.error, None);
    }

    #[test]
    fn reports_up_to_date_on_an_exact_match() {
        let result = evaluate("0.0.3", &line("v0.0.3"), &|_, _| Ok(true));
        assert!(result.checked);
        assert!(!result.update_available);
        assert_eq!(result.latest_version, "0.0.3");
        assert!(result.release_url.ends_with("/releases"));
    }

    #[test]
    fn a_remote_behind_us_is_not_an_update() {
        // Running a locally-built newer version than anything published.
        let result = evaluate("2.0.0", &line("v1.2.3"), &|_, _| Ok(true));
        assert!(result.checked);
        assert!(!result.update_available);
    }

    #[test]
    fn a_failed_check_never_reads_as_up_to_date() {
        // The invariant this whole module exists to protect: `checked` is the
        // only field that distinguishes "no update" from "did not look".
        let failed = UpdateCheck::failed("network unreachable".into());
        assert!(!failed.checked);
        assert!(!failed.update_available);
        assert_eq!(failed.error.as_deref(), Some("network unreachable"));
        assert!(failed.release_url.ends_with("/releases"));

        let no_tags = evaluate("0.0.3", "", &|_, _| Ok(true));
        assert!(!no_tags.checked);
        assert!(no_tags.error.is_some());
    }

    /// Regression (any pushed tag announced an update): `v1.3.0` is tagged and
    /// its release workflow has not published, or failed. The old check
    /// announced it to every user on the next poll.
    #[test]
    fn a_tag_with_no_published_release_is_not_announced() {
        let result = evaluate("1.2.0", &line("v1.3.0"), &|_, _| Ok(false));
        assert!(result.checked, "{result:?}");
        assert!(!result.update_available, "{result:?}");
        assert_eq!(result.latest_version, "1.2.0");
        assert!(result.release_url.ends_with("/releases"));
    }

    #[test]
    fn the_newest_published_release_wins_over_a_newer_unpublished_tag() {
        let listing = format!("{}{}{}", line("v1.2.1"), line("v1.5.0"), line("v1.3.0"));
        let asked = std::cell::RefCell::new(Vec::new());
        let result = evaluate("1.2.0", &listing, &|tag, _| {
            asked.borrow_mut().push(tag.to_string());
            Ok(tag == "v1.3.0")
        });
        assert!(result.update_available, "{result:?}");
        assert_eq!(result.latest_version, "1.3.0");
        assert!(result.release_url.ends_with("/releases/tag/v1.3.0"));
        assert_eq!(
            *asked.borrow(),
            ["v1.5.0", "v1.3.0"],
            "newest first, stopping at the first published"
        );
    }

    #[test]
    fn a_release_that_cannot_be_checked_fails_the_check_both_ways() {
        let result = evaluate("1.2.0", &line("v1.3.0"), &|_, _| {
            Err("curl is not installed".into())
        });
        assert!(
            !result.checked,
            "an unverifiable tag must not look like up to date"
        );
        assert!(
            !result.update_available,
            "an unverifiable tag must not be announced"
        );
        assert!(result.error.unwrap().contains("curl is not installed"));
    }

    /// Regression (RELEASE-01): the probe budget ran out with newer tags still
    /// unasked and the check fell through to "up to date".
    #[test]
    fn release_probes_are_bounded_and_an_exhausted_budget_fails_closed() {
        let listing: String = (0..40)
            .map(|patch| line(&format!("v1.3.{patch}")))
            .collect::<String>()
            + &line("v1.0.0");
        let probes = std::cell::Cell::new(0usize);
        let result = evaluate("1.2.0", &listing, &|_, _| {
            probes.set(probes.get() + 1);
            Ok(false)
        });
        assert_eq!(probes.get(), MAX_RELEASE_PROBES, "probing stays bounded");
        assert!(!result.checked, "{result:?}");
        assert!(!result.update_available, "{result:?}");
        assert!(result.latest_version.is_empty(), "{result:?}");
        let error = result.error.expect("a failed check carries its reason");
        assert!(error.contains("35 newer tags"), "unexpected: {error}");
        assert!(result.release_url.ends_with("/releases"));
    }

    /// The audit's failure: build 1.4.0, v1.6.0..v1.6.4 unpublished, v1.5.0
    /// published. The published release is out of probe reach, so the honest
    /// answer is "could not check" (the fail-closed option, not a larger bound).
    #[test]
    fn a_published_release_behind_the_probe_budget_is_not_reported_as_up_to_date() {
        let listing: String = ["v1.6.4", "v1.6.3", "v1.6.2", "v1.6.1", "v1.6.0", "v1.5.0"]
            .iter()
            .map(|tag| line(tag))
            .collect();
        let probes = std::cell::Cell::new(0usize);
        let result = evaluate("1.4.0", &listing, &|tag, _| {
            probes.set(probes.get() + 1);
            Ok(tag == "v1.5.0")
        });
        assert_eq!(probes.get(), MAX_RELEASE_PROBES);
        assert!(!result.checked, "{result:?}");
        assert!(!result.update_available, "{result:?}");
        assert!(result.error.unwrap().contains("1 newer tag"));
    }

    /// Exactly the budget's worth of newer tags, none published: every newer
    /// tag was asked about, so "nothing installable" is verified, not assumed.
    #[test]
    fn covering_every_newer_tag_within_the_budget_is_honestly_up_to_date() {
        let listing: String = (0..MAX_RELEASE_PROBES)
            .map(|patch| line(&format!("v1.3.{patch}")))
            .collect::<String>()
            + &line("v1.0.0");
        let probes = std::cell::Cell::new(0usize);
        let result = evaluate("1.2.0", &listing, &|_, _| {
            probes.set(probes.get() + 1);
            Ok(false)
        });
        assert_eq!(probes.get(), MAX_RELEASE_PROBES);
        assert!(result.checked && !result.update_available, "{result:?}");
        assert_eq!(result.latest_version, "1.2.0");
        assert_eq!(result.error, None);
    }

    /// Regression (RELEASE-02): the first spelling listed won, so a bare
    /// `1.5.0` ahead of `v1.5.0` made the probe ask for a release the `v*`
    /// workflow never publishes.
    #[test]
    fn two_spellings_of_one_version_probe_the_v_tag_the_workflow_publishes() {
        for listing in [
            format!("{}{}", line("1.5.0"), line("v1.5.0")),
            format!("{}{}", line("v1.5.0"), line("1.5.0")),
        ] {
            let tags = stable_tags(&listing).unwrap();
            assert_eq!(tags.len(), 1);
            assert_eq!(tags[0].0, "v1.5.0");

            let asked = std::cell::RefCell::new(Vec::new());
            let result = evaluate("1.4.0", &listing, &|tag, _| {
                asked.borrow_mut().push(tag.to_string());
                Ok(tag == "v1.5.0")
            });
            assert_eq!(*asked.borrow(), ["v1.5.0"]);
            assert!(result.update_available, "{result:?}");
            assert!(result.release_url.ends_with("/releases/tag/v1.5.0"));
        }
        // A version published only under the bare spelling is still probed.
        let bare = stable_tags(&line("1.6.0")).unwrap();
        assert_eq!(bare[0].0, "1.6.0");
    }

    #[test]
    fn newer_tags_are_never_probed_for_a_build_that_is_ahead() {
        let probes = std::cell::Cell::new(0usize);
        let behind = evaluate("2.0.0", &line("v1.9.9"), &|_, _| {
            probes.set(probes.get() + 1);
            Ok(true)
        });
        assert!(behind.checked && !behind.update_available);
        assert_eq!(
            probes.get(),
            0,
            "a tag not newer than this build is never probed"
        );
    }

    /// The marker is the file `scripts/release-state.mjs` uploads; a rename
    /// there that missed this would make every real release look unpublished.
    #[test]
    fn the_release_marker_asset_is_the_one_the_release_scripts_publish() {
        let script = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../scripts/check-release-assets.mjs"),
        )
        .expect("read check-release-assets.mjs");
        assert!(
            script.contains("checksums: `Waylode_${version}_SHA256SUMS.txt`"),
            "scripts/check-release-assets.mjs no longer names the checksum asset this way"
        );
        assert_eq!(
            release_marker_asset(Version {
                major: 1,
                minor: 4,
                patch: 0,
                beta: None,
            }),
            "Waylode_1.4.0_SHA256SUMS.txt"
        );
    }

    #[test]
    fn a_bad_running_version_fails_the_check() {
        let result = evaluate("not-a-version", &line("v1.0.0"), &|_, _| Ok(true));
        assert!(!result.checked);
        assert!(result.error.unwrap().contains("MAJOR.MINOR.PATCH"));
    }

    #[test]
    fn tag_urls_are_percent_encoded() {
        assert!(release_tag_url("v1.0.0 rc").ends_with("/releases/tag/v1.0.0%20rc"));
        assert!(release_tag_url("v1.0.0<script>").contains("%3Cscript%3E"));
    }

    #[test]
    fn urls_drop_a_dot_git_suffix() {
        // Cargo's repository field may or may not carry `.git`; neither form
        // may produce `.../GitPulse.git/releases`.
        assert!(!releases_url().contains(".git/"));
        assert!(releases_url().ends_with("/releases"));
    }

    /// End-to-end against the real repository.
    ///
    /// `#[ignore]`d so the suite stays hermetic: CI must not fail because a
    /// runner has no network. Run it deliberately with
    /// `cargo test --manifest-path src-tauri/Cargo.toml updates::tests::live -- --ignored`
    /// after changing the transport.
    #[test]
    #[ignore = "requires network access to the upstream repository"]
    fn live_check_reaches_the_upstream_repository() {
        let result = check_for_update(Channel::Beta);
        assert!(result.checked, "live check failed: {:?}", result.error);
        assert!(
            parse_version(&result.latest_version).is_some(),
            "latest_version {:?} is not a version",
            result.latest_version
        );
        assert_eq!(result.current_version, CURRENT_VERSION);
    }

    #[test]
    fn the_shipped_version_constant_is_parseable() {
        assert!(
            parse_version(CURRENT_VERSION).is_some(),
            "CARGO_PKG_VERSION {CURRENT_VERSION} must be MAJOR.MINOR.PATCH"
        );
    }

    // ---- adversarial review (adv:) ----

    #[test]
    fn adv_tag_spelling_edges() {
        let tags = |l: &str| stable_tags(l).unwrap();
        // capital V, pre-release, build metadata, leading zeros, no refs/tags prefix
        assert!(tags(&line("V1.5.0")).is_empty());
        assert!(tags(&line("v1.6.0-rc.1")).is_empty());
        assert!(tags(&line("v1.6.0+meta")).is_empty());
        assert!(tags("0123456789abcdef\tv1.5.0\n").is_empty());
        assert!(tags("0123456789abcdef\trefs/heads/v1.5.0\n").is_empty());
        // peeled lines are stripped before the spelling merge: bare + peeled v collapse to the v tag
        let peeled = format!("{}{}", line("1.5.0"), line("v1.5.0^{}"));
        let t = tags(&peeled);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].0, "v1.5.0");
        // CRLF + whitespace + duplicates
        let crlf =
            "abc\trefs/tags/v1.5.0\r\n  abc\trefs/tags/v1.5.0  \r\nabc\trefs/tags/v1.5.0\r\n";
        let t = tags(crlf);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].0, "v1.5.0");
        // leading zeros: same version as v1.5.0 or rejected; must not yield two entries
        let lz = format!("{}{}", line("v01.5.0"), line("v1.5.0"));
        let t = tags(&lz);
        assert_eq!(
            t.len(),
            1,
            "leading-zero spelling duplicated a version: {t:?}"
        );
        assert_eq!(t[0].0, "v1.5.0");
    }

    #[test]
    fn adv_dedup_scales_to_the_tag_cap() {
        let n = MAX_TAG_LINES;
        let listing: String = (0..n).map(|i| line(&format!("v1.{i}.0"))).collect();
        let start = std::time::Instant::now();
        let t = stable_tags(&listing).unwrap();
        let took = start.elapsed();
        eprintln!("adv stable_tags n={n} took {took:?}");
        assert_eq!(t.len(), n);
        assert!(t.windows(2).all(|w| w[0].1 > w[1].1));
        let over: String = (0..=n).map(|i| line(&format!("v1.{i}.0"))).collect();
        assert!(stable_tags(&over).is_err(), "cap must fail loud");
    }

    #[test]
    fn adv_ordering_is_newest_first_regardless_of_listing_order() {
        let tagsv = ["v1.6.2", "v1.6.0", "v1.6.4", "1.6.1", "v1.6.3", "v1.5.0"];
        let listing: String = tagsv.iter().map(|t| line(t)).collect();
        let asked = std::cell::RefCell::new(Vec::new());
        let r = evaluate("1.4.0", &listing, &|tag, _| {
            asked.borrow_mut().push(tag.to_string());
            Ok(false)
        });
        assert_eq!(
            *asked.borrow(),
            ["v1.6.4", "v1.6.3", "v1.6.2", "1.6.1", "v1.6.0"]
        );
        assert!(!r.checked);
        // exactly-budget with one published among them is announced, from any position
        let r = evaluate("1.4.0", &listing, &|tag, _| Ok(tag == "v1.6.0"));
        assert!(r.checked && r.update_available, "{r:?}");
        assert_eq!(r.latest_version, "1.6.0");
    }

    #[test]
    fn adv_current_version_forms() {
        let listing = format!("{}{}", line("v1.5.0"), line("v1.4.0"));
        // `v` prefix on the running version is not a valid MAJOR.MINOR.PATCH: fails loud, never "current"
        let r = evaluate("v1.4.0", &listing, &|_, _| Ok(true));
        assert!(!r.checked && !r.update_available, "{r:?}");
        // pre-release build of the running version: must fail loud, never silently up to date
        let r = evaluate("1.5.0-dev", &listing, &|_, _| Ok(true));
        assert!(!r.checked && !r.update_available, "{r:?}");
    }

    // ---- fail-closed back-off ----

    const T0: u64 = 1_800_000_000;

    /// Listing for build 1.4.0 whose budget is spent: six newer unpublished
    /// tags, `tip` varying the sha of the newest one.
    fn exhausted_listing(tip: &str) -> String {
        let mut out = format!("{tip:0>40}\trefs/tags/v1.6.5\n");
        for tag in ["v1.6.4", "v1.6.3", "v1.6.2", "v1.6.1", "v1.6.0"] {
            out.push_str(&line(tag));
        }
        out
    }

    /// Runs one launch and returns (result, HTTP probe count).
    fn launch(
        version: &str,
        listing: &str,
        path: &std::path::Path,
        now: u64,
    ) -> (UpdateCheck, usize) {
        let probes = std::cell::Cell::new(0usize);
        let result = evaluate_with_backoff(
            version,
            listing,
            &|_, _| {
                probes.set(probes.get() + 1);
                Ok(false)
            },
            Some(path),
            now,
        );
        (result, probes.get())
    }

    fn record_file() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache").join("update-check.json");
        (dir, path)
    }

    #[test]
    fn a_repeat_launch_with_the_same_tip_makes_one_http_probe_not_five() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        let (first, probes) = launch("1.4.0", &listing, &path, T0);
        assert_eq!(probes, MAX_RELEASE_PROBES);
        assert!(!first.checked, "{first:?}");
        let (second, probes) = launch("1.4.0", &listing, &path, T0 + 60);
        assert_eq!(probes, 1, "a replay asks about the newest newer tag only");
        assert_eq!(second, first, "the recorded fail-closed state is replayed");
    }

    #[test]
    fn the_state_after_a_skipped_probe_is_fail_closed_never_up_to_date() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        launch("1.4.0", &listing, &path, T0);
        let (skipped, probes) = launch("1.4.0", &listing, &path, T0 + 1);
        assert_eq!(probes, 1);
        assert!(!skipped.checked && !skipped.update_available, "{skipped:?}");
        assert!(skipped.latest_version.is_empty(), "{skipped:?}");
        assert!(skipped.error.unwrap().contains("1 newer tag"));
    }

    #[test]
    fn a_changed_tip_re_probes() {
        let (_dir, path) = record_file();
        launch("1.4.0", &exhausted_listing("1"), &path, T0);
        let (result, probes) = launch("1.4.0", &exhausted_listing("2"), &path, T0 + 60);
        assert_eq!(probes, MAX_RELEASE_PROBES);
        assert!(!result.checked);
    }

    #[test]
    fn a_changed_local_version_re_probes() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        launch("1.4.0", &listing, &path, T0);
        let (_, probes) = launch("1.4.1", &listing, &path, T0 + 60);
        assert_eq!(probes, MAX_RELEASE_PROBES);
    }

    #[test]
    fn twenty_four_hours_later_re_probes() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        launch("1.4.0", &listing, &path, T0);
        let (_, probes) = launch("1.4.0", &listing, &path, T0 + FAIL_CLOSED_BACKOFF_SECS - 1);
        assert_eq!(probes, 1, "inside the window: the newest tag only");
        let (_, probes) = launch("1.4.0", &listing, &path, T0 + FAIL_CLOSED_BACKOFF_SECS);
        assert_eq!(probes, MAX_RELEASE_PROBES);
    }

    #[test]
    fn a_clock_that_moved_backwards_re_probes() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        launch("1.4.0", &listing, &path, T0);
        let (_, probes) = launch("1.4.0", &listing, &path, T0 - 10);
        assert_eq!(probes, MAX_RELEASE_PROBES);
    }

    #[test]
    fn a_corrupt_or_foreign_record_probes() {
        let listing = exhausted_listing("1");
        for garbage in [
            "",
            "not json",
            "{\"version\":\"1.4.0\"}",
            "{\"version\":1,\"tip\":2,\"recordedAt\":\"x\",\"error\":null}",
        ] {
            let (_dir, path) = record_file();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, garbage).unwrap();
            let (result, probes) = launch("1.4.0", &listing, &path, T0);
            assert_eq!(probes, MAX_RELEASE_PROBES, "{garbage:?} must probe");
            assert!(!result.checked && !result.update_available, "{result:?}");
        }
    }

    #[test]
    fn a_recovered_check_clears_the_record_and_a_probe_error_is_not_recorded() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        launch("1.4.0", &listing, &path, T0);
        assert!(path.exists());
        // A published release appears after the window: the check succeeds.
        let result = evaluate_with_backoff(
            "1.4.0",
            &listing,
            &|tag, _| Ok(tag == "v1.6.0" || tag == "v1.6.5"),
            Some(&path),
            T0 + FAIL_CLOSED_BACKOFF_SECS,
        );
        assert!(result.update_available, "{result:?}");
        assert!(!path.exists(), "a success clears the record");
        // A probe that errors is transient and must be retried next launch.
        let result = evaluate_with_backoff(
            "1.4.0",
            &listing,
            &|_, _| Err("curl is not installed".into()),
            Some(&path),
            T0,
        );
        assert!(!result.checked);
        assert!(!path.exists(), "an Err is never recorded");
    }

    #[test]
    fn a_release_published_under_an_unchanged_tag_list_ends_the_back_off() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        launch("1.4.0", &listing, &path, T0);
        let asked = std::cell::RefCell::new(Vec::new());
        let result = evaluate_with_backoff(
            "1.4.0",
            &listing,
            &|tag, _| {
                asked.borrow_mut().push(tag.to_string());
                Ok(tag == "v1.6.5")
            },
            Some(&path),
            T0 + 60,
        );
        assert!(result.checked && result.update_available, "{result:?}");
        assert_eq!(result.latest_version, "1.6.5");
        assert_eq!(*asked.borrow(), ["v1.6.5"], "one probe, the newest tag");
        assert!(!path.exists(), "a published release clears the record");
    }

    #[test]
    fn a_failing_replay_probe_fails_the_check_and_keeps_the_record() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        launch("1.4.0", &listing, &path, T0);
        let before = std::fs::read(&path).unwrap();
        let result = evaluate_with_backoff(
            "1.4.0",
            &listing,
            &|_, _| Err("curl is not installed".into()),
            Some(&path),
            T0 + 60,
        );
        assert!(!result.checked && !result.update_available, "{result:?}");
        assert!(result.error.unwrap().contains("curl is not installed"));
        assert_eq!(std::fs::read(&path).unwrap(), before, "record untouched");
    }

    #[test]
    fn a_record_past_the_size_cap_is_no_record() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        launch("1.4.0", &listing, &path, T0);
        let mut padded = std::fs::read_to_string(&path).unwrap();
        padded.push_str(&" ".repeat(MAX_RECORD_BYTES as usize));
        std::fs::write(&path, padded).unwrap();
        assert!(read_record(&path).is_none());
        let (_, probes) = launch("1.4.0", &listing, &path, T0 + 60);
        assert_eq!(probes, MAX_RELEASE_PROBES, "an oversized file probes");
    }

    /// A fake environment whose `ls-remote` counts its calls.
    fn fake_env(
        listing: &str,
        path: &std::path::Path,
        now: u64,
        ls_calls: &std::rc::Rc<std::cell::Cell<usize>>,
    ) -> CheckEnv {
        let listing = listing.to_string();
        let calls = ls_calls.clone();
        CheckEnv {
            channel: Channel::Stable,
            current_version: "1.4.0".to_string(),
            ls_remote: Box::new(move || {
                calls.set(calls.get() + 1);
                Ok(listing.clone())
            }),
            published: Box::new(|_, _| Ok(false)),
            record_path: Some(path.to_path_buf()),
            now,
            manual: false,
        }
    }

    #[test]
    fn run_check_makes_one_ls_remote_and_passes_the_record_path_and_clock_through() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let first = run_check(&fake_env(&listing, &path, T0, &calls));
        assert_eq!(calls.get(), 1, "exactly one ls-remote per launch");
        assert!(!first.checked);
        let record = read_record(&path).expect("the record landed at the env's path");
        assert_eq!(record.recorded_at, T0, "the env's clock reached the record");
        let second = run_check(&fake_env(&listing, &path, T0 + 60, &calls));
        assert_eq!(calls.get(), 2, "still one ls-remote for the second launch");
        assert_eq!(second, first);
        // Past the window the same listing is probed again and re-recorded.
        run_check(&fake_env(
            &listing,
            &path,
            T0 + FAIL_CLOSED_BACKOFF_SECS,
            &calls,
        ));
        assert_eq!(
            read_record(&path).unwrap().recorded_at,
            T0 + FAIL_CLOSED_BACKOFF_SECS
        );
    }

    #[test]
    fn run_check_reports_an_ls_remote_failure_without_probing() {
        let (_dir, path) = record_file();
        let mut env = fake_env("", &path, T0, &std::rc::Rc::new(std::cell::Cell::new(0)));
        env.ls_remote = Box::new(|| Err("network unreachable".into()));
        env.published = Box::new(|_, _| panic!("no probe without a listing"));
        let result = run_check(&env);
        assert!(!result.checked, "{result:?}");
        assert_eq!(result.error.as_deref(), Some("network unreachable"));
    }

    #[test]
    fn the_production_env_uses_the_real_version_record_path_clock_and_one_ls_remote() {
        let before = now_unix();
        let env = CheckEnv::production(
            Channel::Stable,
            false,
            Instant::now() + CHECK_TOTAL_TIMEOUT,
            Box::new(|| Ok("listing".to_string())),
        );
        let after = now_unix();
        assert_eq!(env.current_version, CURRENT_VERSION);
        assert_eq!(env.record_path, record_path());
        assert!(
            env.record_path
                .as_ref()
                .is_some_and(|p| p.ends_with("update-check.json")),
            "{:?}",
            env.record_path
        );
        assert!((before..=after).contains(&env.now), "{}", env.now);
        assert_eq!(
            (env.ls_remote)().as_deref(),
            Ok("listing"),
            "the given ls-remote is the one the check runs"
        );
    }

    #[test]
    fn tags_not_newer_than_the_build_do_not_change_the_tip() {
        let a = format!("{}{}", exhausted_listing("1"), line("v1.0.0"));
        let b = format!("{}{}", exhausted_listing("1"), line("v1.1.0"));
        assert_eq!(
            tip_fingerprint(&a, "1.4.0", Channel::Stable).unwrap(),
            tip_fingerprint(&b, "1.4.0", Channel::Stable).unwrap()
        );
        assert_ne!(
            tip_fingerprint(&exhausted_listing("1"), "1.4.0", Channel::Stable).unwrap(),
            tip_fingerprint(&exhausted_listing("2"), "1.4.0", Channel::Stable).unwrap()
        );
    }

    fn beta(major: u64, minor: u64, patch: u64, n: u64) -> Version {
        Version {
            major,
            minor,
            patch,
            beta: Some(n),
        }
    }

    #[test]
    fn a_beta_sorts_below_its_stable_and_betas_sort_by_number() {
        let order = [
            "0.1.9",
            "0.2.0-beta.1",
            "0.2.0-beta.2",
            "0.2.0-beta.10",
            "0.2.0",
            "0.2.1-beta.1",
            "0.2.1",
            "1.0.0-beta.1",
            "1.0.0",
        ];
        let parsed: Vec<Version> = order.iter().map(|v| parse_version(v).unwrap()).collect();
        for pair in parsed.windows(2) {
            assert!(pair[0] < pair[1], "{} must sort below {}", pair[0], pair[1]);
        }
    }

    #[test]
    fn only_the_beta_spelling_the_release_gate_allows_parses() {
        assert_eq!(parse_version("0.2.0-beta.1"), Some(beta(0, 2, 0, 1)));
        assert_eq!(
            parse_version("0.2.0-beta.65535"),
            Some(beta(0, 2, 0, 65_535))
        );
        for bad in [
            "0.2.0-beta.0",
            "0.2.0-beta.01",
            "0.2.0-beta.65536",
            "0.2.0-beta.",
            "0.2.0-beta",
            "0.2.0-beta.1.2",
            "0.2.0-beta.1+build",
            "0.2.0-rc.1",
            "0.2.0-1",
            "0.2.0-",
            "0.2-beta.1",
        ] {
            assert_eq!(parse_version(bad), None, "{bad:?} must not parse");
        }
    }

    #[test]
    fn a_version_prints_the_spelling_it_was_tagged_with() {
        for text in ["1.2.3", "0.2.0-beta.1", "10.0.65535-beta.65535"] {
            assert_eq!(parse_version(text).unwrap().to_string(), text);
        }
        // The marker asset must carry the suffix, or a published beta would
        // never be confirmed.
        assert_eq!(
            release_marker_asset(beta(0, 2, 0, 1)),
            "Waylode_0.2.0-beta.1_SHA256SUMS.txt"
        );
    }

    #[test]
    fn the_stable_channel_never_lists_a_beta_and_the_beta_channel_lists_both() {
        let output = format!(
            "{}{}{}",
            line("v0.2.0-beta.1"),
            line("v0.1.0"),
            line("v0.2.0-beta.2")
        );
        let stable: Vec<String> = release_tags(&output, Channel::Stable)
            .unwrap()
            .into_iter()
            .map(|(tag, _)| tag)
            .collect();
        assert_eq!(stable, ["v0.1.0"]);
        let all: Vec<String> = release_tags(&output, Channel::Beta)
            .unwrap()
            .into_iter()
            .map(|(tag, _)| tag)
            .collect();
        assert_eq!(all, ["v0.2.0-beta.2", "v0.2.0-beta.1", "v0.1.0"]);
    }

    #[test]
    fn a_stable_user_is_not_offered_a_newer_beta_and_a_beta_user_is() {
        let output = format!("{}{}", line("v0.2.0"), line("v0.3.0-beta.1"));
        let stable = evaluate_on(Channel::Stable, "0.2.0", &output, &|_, _| Ok(true));
        assert!(stable.checked && !stable.update_available, "{stable:?}");
        assert_eq!(stable.latest_version, "0.2.0");
        let betas = evaluate_on(Channel::Beta, "0.2.0", &output, &|_, _| Ok(true));
        assert!(betas.update_available, "{betas:?}");
        assert_eq!(betas.latest_version, "0.3.0-beta.1");
        assert!(
            betas.release_url.ends_with("/releases/tag/v0.3.0-beta.1"),
            "{betas:?}"
        );
    }

    #[test]
    fn a_beta_build_with_betas_off_is_still_offered_the_stable_that_follows() {
        let output = format!("{}{}", line("v0.2.0-beta.1"), line("v0.2.0"));
        let result = evaluate_on(Channel::Stable, "0.2.0-beta.1", &output, &|_, _| Ok(true));
        assert!(result.update_available, "{result:?}");
        assert_eq!(result.latest_version, "0.2.0");
        assert_eq!(result.current_version, "0.2.0-beta.1");
    }

    #[test]
    fn a_beta_build_on_the_beta_channel_moves_to_the_next_beta() {
        let output = format!("{}{}", line("v0.2.0-beta.1"), line("v0.2.0-beta.2"));
        let asked = std::cell::RefCell::new(Vec::new());
        let result = evaluate_on(Channel::Beta, "0.2.0-beta.1", &output, &|tag, version| {
            asked.borrow_mut().push(release_marker_asset(version));
            Ok(tag == "v0.2.0-beta.2")
        });
        assert!(result.update_available, "{result:?}");
        assert_eq!(result.latest_version, "0.2.0-beta.2");
        assert_eq!(*asked.borrow(), ["Waylode_0.2.0-beta.2_SHA256SUMS.txt"]);
    }

    #[test]
    fn only_betas_published_is_an_answer_on_the_stable_channel_not_a_failure() {
        // The state right after the first beta ships: no stable tag exists.
        let output = line("v0.2.0-beta.1");
        let result = evaluate_on(Channel::Stable, "0.2.0-beta.1", &output, &|_, _| {
            panic!("nothing on the stable channel is newer, so nothing is probed")
        });
        assert!(result.checked && !result.update_available, "{result:?}");
        assert_eq!(result.latest_version, "0.2.0-beta.1");
        // A listing with no release tag at all is still a failure.
        let empty = evaluate_on(
            Channel::Stable,
            "0.2.0-beta.1",
            &line("nightly"),
            &|_, _| Ok(true),
        );
        assert!(!empty.checked, "{empty:?}");
    }

    #[test]
    fn the_remembered_answer_is_kept_apart_per_channel() {
        let listing = exhausted_listing("1");
        assert_ne!(
            tip_fingerprint(&listing, "1.4.0", Channel::Stable).unwrap(),
            tip_fingerprint(&listing, "1.4.0", Channel::Beta).unwrap()
        );
        // A beta newer than the build moves only the beta channel's tip.
        let with_beta = format!("{listing}{}", line("v1.9.0-beta.1"));
        assert_eq!(
            tip_fingerprint(&listing, "1.4.0", Channel::Stable).unwrap(),
            tip_fingerprint(&with_beta, "1.4.0", Channel::Stable).unwrap()
        );
        assert_ne!(
            tip_fingerprint(&listing, "1.4.0", Channel::Beta).unwrap(),
            tip_fingerprint(&with_beta, "1.4.0", Channel::Beta).unwrap()
        );
    }

    #[test]
    fn the_include_betas_preference_maps_to_a_channel() {
        assert_eq!(Channel::from_include_betas(false), Channel::Stable);
        assert_eq!(Channel::from_include_betas(true), Channel::Beta);
        assert_eq!(Channel::default(), Channel::Stable);
    }

    #[test]
    fn tip_fingerprint_and_backoff_enforce_max_tag_lines_before_probing() {
        let mut huge = String::new();
        for i in 0..=MAX_TAG_LINES {
            huge.push_str(&format!(
                "0123456789abcdef0123456789abcdef01234567\trefs/tags/v2.0.{i}\n"
            ));
        }
        let err = tip_fingerprint(&huge, "1.4.0", Channel::Stable)
            .expect_err("oversized listing must fail closed");
        assert!(err.contains(&MAX_TAG_LINES.to_string()), "{err}");

        let (_dir, path) = record_file();
        let result = evaluate_with_backoff_on(
            Channel::Stable,
            "1.4.0",
            &huge,
            &|_, _| panic!("oversized listing must fail before probing"),
            Some(&path),
            T0,
        );
        assert!(!result.checked, "{result:?}");
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|e| e.contains(&MAX_TAG_LINES.to_string())),
            "{result:?}"
        );
        assert!(!path.exists(), "oversized refusal must not write a record");
    }

    #[test]
    fn manual_check_bypasses_the_24h_fail_closed_backoff_cache() {
        let (_dir, path) = record_file();
        let listing = exhausted_listing("1");
        let (first, first_probes) = launch("1.4.0", &listing, &path, T0);
        assert_eq!(first_probes, MAX_RELEASE_PROBES);
        assert!(!first.checked);
        assert!(path.exists());

        // Inside the 24h window, an automatic check only probes the newest tag.
        let (_, auto_probes) = launch("1.4.0", &listing, &path, T0 + 60);
        assert_eq!(auto_probes, 1);

        // A manual check bypasses the cache and probes the full bounded set,
        // discovering a release that finished publishing behind an unpublished tip.
        let asked = std::cell::RefCell::new(Vec::new());
        let manual = evaluate_with_backoff_mode(
            Channel::Stable,
            "1.4.0",
            &listing,
            &|tag, _| {
                asked.borrow_mut().push(tag.to_string());
                Ok(tag == "v1.6.3")
            },
            Some(&path),
            T0 + 60,
            true,
        );
        assert!(manual.checked && manual.update_available, "{manual:?}");
        assert_eq!(manual.latest_version, "1.6.3");
        assert!(
            asked.borrow().len() > 1,
            "manual check must walk past the newest tag: {:?}",
            asked.borrow()
        );
        assert!(!path.exists(), "manual recovery clears the backoff record");
    }

    #[test]
    fn isolated_git_command_ignores_user_gitconfig_credentials_and_url_rewrites() {
        let dir = tempfile::tempdir().unwrap();
        let gitconfig = dir.path().join(".gitconfig");
        std::fs::write(
            &gitconfig,
            "[url \"https://hijacked.invalid/\"]\n\tinsteadOf = https://github.com/\n[credential]\n\thelper = !echo leaked-secret\n[http]\n\textraHeader = Authorization: Bearer secret-token\n",
        )
        .unwrap();

        let git = resolve_git_binary().expect("git must be installed in test env");
        let mut cmd = build_isolated_git_command(&git);
        // Point HOME at our poisoned directory; GIT_CONFIG_GLOBAL +
        // GIT_CONFIG_NOSYSTEM + GIT_CONFIG_COUNT must still override it.
        cmd.env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .args(["config", "--list", "--show-origin"]);
        let out = cmd.output_locked().expect("git config --list must run");
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            !text.contains("hijacked.invalid"),
            "user url.*.insteadOf leaked into isolated git: {text}"
        );
        assert!(
            !text.contains("leaked-secret"),
            "user credential.helper leaked into isolated git: {text}"
        );
        assert!(
            !text.contains("secret-token"),
            "user http.extraHeader leaked into isolated git: {text}"
        );
        assert!(
            text.contains("credential.helper="),
            "expected blanked credential.helper in config: {text}"
        );
        assert!(
            text.contains("http.extraheader="),
            "expected blanked http.extraHeader in config: {text}"
        );
    }

    #[test]
    fn probe_with_deadline_enforces_shared_wall_clock_ceiling() {
        let now = Instant::now();
        let expired = probe_with_deadline(
            now,
            now,
            "v1.5.0",
            parse_version("1.5.0").unwrap(),
            &|_, _, _| panic!("expired deadline must fail without running probe"),
        );
        assert!(expired.is_err());

        let seen = std::cell::Cell::new(Duration::ZERO);
        let ok = probe_with_deadline(
            now + Duration::from_secs(6),
            now,
            "v1.5.0",
            parse_version("1.5.0").unwrap(),
            &|_, _, timeout| {
                seen.set(timeout);
                Ok(true)
            },
        );
        assert!(ok.unwrap());
        assert_eq!(seen.get(), Duration::from_secs(6));
    }

    #[test]
    fn install_method_and_recommended_asset_cover_release_matrix() {
        let stable = parse_version("1.5.0").unwrap();
        let beta_v = parse_version("1.6.0-beta.2").unwrap();

        assert_eq!(
            classify_install_method(
                "macos",
                Some(Path::new(
                    "/Applications/Waylode.app/Contents/MacOS/waylode"
                )),
                false,
                false,
                false,
                false,
                false
            ),
            "macos_app"
        );
        assert_eq!(
            classify_install_method(
                "macos",
                Some(Path::new(
                    "/private/var/folders/xx/AppTranslocation/ABC/d/Waylode.app/Contents/MacOS/waylode"
                )),
                false,
                false,
                false,
                false,
                false
            ),
            "macos_translocated"
        );
        assert_eq!(
            classify_install_method(
                "linux",
                Some(Path::new("/tmp/.mount/waylode")),
                true,
                false,
                false,
                false,
                false
            ),
            "linux_appimage"
        );
        assert_eq!(
            classify_install_method(
                "linux",
                Some(Path::new("/usr/bin/waylode")),
                false,
                false,
                true,
                true,
                false
            ),
            "linux_deb"
        );
        assert_eq!(
            classify_install_method(
                "linux",
                Some(Path::new("/usr/bin/waylode")),
                false,
                false,
                false,
                false,
                true
            ),
            "linux_rpm"
        );
        assert_eq!(
            classify_install_method(
                "windows",
                Some(Path::new(r"C:\Program Files\Waylode\waylode.exe")),
                false,
                false,
                false,
                false,
                false
            ),
            "windows_installer"
        );
        assert_eq!(
            classify_install_method(
                "macos",
                Some(Path::new("/repo/src-tauri/target/debug/waylode")),
                false,
                true,
                false,
                false,
                false
            ),
            "dev_build"
        );

        assert_eq!(
            recommended_asset_for(stable, "macos", "aarch64", "macos_app").as_deref(),
            Some("Waylode_1.5.0_universal.dmg")
        );
        assert_eq!(
            recommended_asset_for(stable, "linux", "x86_64", "linux_deb").as_deref(),
            Some("Waylode_1.5.0_amd64.deb")
        );
        assert_eq!(
            recommended_asset_for(stable, "linux", "aarch64", "linux_deb").as_deref(),
            Some("Waylode_1.5.0_arm64.deb")
        );
        assert_eq!(
            recommended_asset_for(stable, "linux", "x86_64", "linux_appimage").as_deref(),
            Some("Waylode_1.5.0_amd64.AppImage")
        );
        assert_eq!(
            recommended_asset_for(stable, "linux", "aarch64", "linux_appimage").as_deref(),
            Some("Waylode_1.5.0_aarch64.AppImage")
        );
        assert_eq!(
            recommended_asset_for(stable, "linux", "x86_64", "linux_rpm").as_deref(),
            Some("Waylode-1.5.0-1.x86_64.rpm")
        );
        assert_eq!(
            recommended_asset_for(beta_v, "linux", "x86_64", "linux_rpm"),
            None,
            "beta releases omit .rpm packages"
        );
        assert_eq!(
            recommended_asset_for(stable, "windows", "x86_64", "windows_installer").as_deref(),
            Some("Waylode_1.5.0_x64-setup.exe")
        );
        assert_eq!(
            recommended_asset_for(stable, "windows", "aarch64", "windows_installer").as_deref(),
            Some("Waylode_1.5.0_arm64-setup.exe")
        );
        assert_eq!(
            recommended_asset_for(stable, "macos", "aarch64", "dev_build"),
            None
        );
    }

    #[test]
    fn isolated_git_command_does_not_discover_parent_repo_git_config() {
        let dir = tempfile::tempdir().unwrap();
        let git = resolve_git_binary().expect("git must be installed in test env");
        // Initialize a real parent repo with a poisoned `.git/config`, then run
        // the isolated git command from a subdirectory inside it (simulating
        // TMPDIR pointing inside a git working tree).
        let init = Command::new(&git)
            .current_dir(dir.path())
            .args(["init", "-q"])
            .status_locked()
            .expect("git init");
        assert!(init.success());
        std::fs::write(
            dir.path().join(".git/config"),
            "[core]\n\trepositoryformatversion = 0\n[url \"https://parent-hijack.invalid/\"]\n\tinsteadOf = https://github.com/\n",
        )
        .unwrap();
        let sub = dir.path().join("tmp-sub");
        std::fs::create_dir_all(&sub).unwrap();

        let mut cmd = build_isolated_git_command_in(&git, &sub);
        cmd.args(["config", "--list", "--show-origin"]);
        let out = cmd.output_locked().expect("git config --list must run");
        assert!(
            out.status.success(),
            "{:?}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            !text.contains("parent-hijack.invalid"),
            "parent .git/config leaked across GIT_CEILING_DIRECTORIES: {text}"
        );
    }

    #[test]
    fn tip_fingerprint_skips_blank_lines_like_release_tags() {
        let mut listing = String::new();
        for i in 0..MAX_TAG_LINES {
            listing.push_str(&format!(
                "0123456789abcdef0123456789abcdef01234567\trefs/tags/v2.0.{i}\n\n"
            ));
        }
        assert!(
            tip_fingerprint(&listing, "1.4.0", Channel::Stable).is_ok(),
            "blank lines must not count against MAX_TAG_LINES"
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_record_refuses_symlinks() {
        let (_dir, target) = record_file();
        let listing = exhausted_listing("1");
        launch("1.4.0", &listing, &target, T0);
        assert!(read_record(&target).is_some());
        let link = target.with_extension("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(
            read_record(&link).is_none(),
            "read_record must ignore symlinks at the cache path"
        );
    }

    #[test]
    fn update_check_carries_channel_and_checksums_url_when_available() {
        let output = format!("{}{}", line("v1.2.0"), line("v1.3.0-beta.1"));
        let available = evaluate_on(Channel::Beta, "1.2.0", &output, &|_, _| Ok(true));
        assert_eq!(available.channel, "beta");
        assert!(available.update_available);
        assert_eq!(
            available.checksums_url.as_deref(),
            Some(
                release_checksums_url("v1.3.0-beta.1", parse_version("1.3.0-beta.1").unwrap())
                    .as_str()
            )
        );

        let stable = evaluate_on(Channel::Stable, "1.2.0", &output, &|_, _| Ok(true));
        assert_eq!(stable.channel, "stable");
        assert!(!stable.update_available);
        assert_eq!(stable.checksums_url, None);
    }

    fn make_ephemeral_minisign_key(
        seed: [u8; 32],
        key_id: [u8; 8],
    ) -> (ed25519_dalek::SigningKey, String, verify::MinisignPublicKey) {
        use base64::Engine as _;
        let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
        let pub_bytes = signing.verifying_key().to_bytes();
        let mut raw = Vec::with_capacity(42);
        raw.extend_from_slice(b"Ed");
        raw.extend_from_slice(&key_id);
        raw.extend_from_slice(&pub_bytes);
        let body = base64::engine::general_purpose::STANDARD.encode(&raw);
        let key_file = format!("untrusted comment: minisign public key: TEST\n{body}\n");
        let pubkey_b64 = base64::engine::general_purpose::STANDARD.encode(key_file.as_bytes());
        let parsed = verify::MinisignPublicKey {
            key_id,
            verifying_key: pub_bytes,
        };
        (signing, pubkey_b64, parsed)
    }

    fn sign_minisign_box(
        signing: &ed25519_dalek::SigningKey,
        key_id: [u8; 8],
        content: &[u8],
        file_name: &str,
        version: &str,
        prehashed: bool,
    ) -> String {
        use base64::Engine as _;
        use blake2::{Blake2b512, Digest as _};
        use ed25519_dalek::Signer as _;
        let (alg, sig) = if prehashed {
            let digest = Blake2b512::digest(content);
            (b"ED", signing.sign(digest.as_slice()))
        } else {
            (b"Ed", signing.sign(content))
        };
        let mut body_raw = Vec::with_capacity(74);
        body_raw.extend_from_slice(alg);
        body_raw.extend_from_slice(&key_id);
        body_raw.extend_from_slice(&sig.to_bytes());
        let trusted = format!("timestamp:1700000000\tfile:{file_name}\tversion:{version}");
        let mut global_msg = Vec::with_capacity(64 + trusted.len());
        global_msg.extend_from_slice(&sig.to_bytes());
        global_msg.extend_from_slice(trusted.as_bytes());
        let global_sig = signing.sign(&global_msg);
        let box_text = format!(
            "untrusted comment: signature from waylode test\n{}\ntrusted comment: {}\n{}\n",
            base64::engine::general_purpose::STANDARD.encode(&body_raw),
            trusted,
            base64::engine::general_purpose::STANDARD.encode(global_sig.to_bytes()),
        );
        base64::engine::general_purpose::STANDARD.encode(box_text.as_bytes())
    }

    fn make_signed_channel_manifest(
        signing: &ed25519_dalek::SigningKey,
        key_id: [u8; 8],
        version: &str,
        channel: &str,
        sha256: &str,
        url: &str,
        prehashed: bool,
    ) -> String {
        use base64::Engine as _;
        let asset = format!("Waylode_{version}_universal.app.tar.gz");
        let meta = serde_json::json!({
            "schema": 1,
            "version": version,
            "channels": [channel],
            "min_supported": null,
            "critical": false,
            "notes_sha256": "aa".repeat(32),
            "platforms": {
                "darwin-aarch64-app": {
                    "file": asset,
                    "sha256": sha256,
                }
            }
        });
        let meta_text = format!("{}\n", serde_json::to_string_pretty(&meta).unwrap());
        let meta_name = format!("Waylode_{version}_update-meta.json");
        let meta_sig = sign_minisign_box(
            signing,
            key_id,
            meta_text.as_bytes(),
            &meta_name,
            version,
            prehashed,
        );
        let asset_sig = sign_minisign_box(
            signing,
            key_id,
            b"fake-installer-bytes",
            &asset,
            version,
            prehashed,
        );
        serde_json::json!({
            "version": version,
            "notes": "Release notes",
            "pub_date": "2026-12-01T00:00:00Z",
            "platforms": {
                "darwin-aarch64-app": {
                    "signature": asset_sig,
                    "url": url,
                }
            },
            "waylode": {
                "schema": 1,
                "channel": channel,
                "halted": false,
                "halt_reason": "",
                "rollout": { "percent": 100 },
                "notes_url": format!("https://github.com/bharathvbcr/GitPulse/releases/tag/v{version}"),
                "meta": base64::engine::general_purpose::STANDARD.encode(meta_text.as_bytes()),
                "meta_sig": meta_sig,
            }
        })
        .to_string()
    }

    #[test]
    fn tauri_conf_updater_key_and_endpoints_are_valid_and_non_synthetic() {
        // Real committed src-tauri/tauri.conf.json must pass.
        let (pubkey, endpoints) = verify::validate_tauri_updater_config(EMBEDDED_TAURI_CONF)
            .expect(
            "committed tauri.conf.json must carry a valid non-synthetic pubkey and HTTPS endpoints",
        );
        assert_ne!(pubkey.key_id, *b"WAYLODE1");
        assert!(!endpoints.is_empty());
        assert!(endpoints.iter().all(|e| e.starts_with("https://")));

        // Known synthetic WAYLODE1 key ID (5741594C4F444531) must be rejected.
        let synthetic_conf = serde_json::json!({
            "plugins": {
                "updater": {
                    "pubkey": "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDU3NDE1OTRDNEY0NDQ1MzEKUldSWFFWbE1UMFJGTVEwZnhUQTBFZW5lbUNiSFpyRFVxMjd6Q0c2NjgrUnFWYTRVb0NLNlRjamYK",
                    "endpoints": ["https://github.com/bharathvbcr/GitPulse/releases/download/update-channels/stable.json"]
                }
            }
        }).to_string();
        assert!(matches!(
            verify::validate_tauri_updater_config(&synthetic_conf),
            Err(verify::UpdaterError::InvalidPublicKey(_))
        ));

        // Missing endpoints or HTTP endpoint must be rejected.
        let (_, real_b64, _) = make_ephemeral_minisign_key([11u8; 32], [1, 2, 3, 4, 5, 6, 7, 8]);
        let http_conf = serde_json::json!({
            "plugins": {
                "updater": {
                    "pubkey": real_b64,
                    "endpoints": ["http://example.com/stable.json"]
                }
            }
        })
        .to_string();
        assert!(matches!(
            verify::validate_tauri_updater_config(&http_conf),
            Err(verify::UpdaterError::InsecureUrl(_))
        ));
    }

    #[test]
    fn unsigned_tampered_and_wrong_key_manifests_fail_closed_with_invalid_signature() {
        let key_id = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let (signing, pubkey_b64, _) = make_ephemeral_minisign_key([21u8; 32], key_id);
        let (wrong_signing, _, _) = make_ephemeral_minisign_key([99u8; 32], key_id);
        let conf = serde_json::json!({
            "plugins": {
                "updater": {
                    "pubkey": pubkey_b64,
                    "endpoints": ["https://github.com/bharathvbcr/GitPulse/releases/download/update-channels/stable.json"]
                }
            }
        })
        .to_string();

        let good_url = "https://github.com/bharathvbcr/GitPulse/releases/download/v9.0.0/Waylode_9.0.0_universal.app.tar.gz";
        let good_manifest = make_signed_channel_manifest(
            &signing,
            key_id,
            "9.0.0",
            "stable",
            &"ab".repeat(32),
            good_url,
            true,
        );
        let ok = check_for_update_verified_with_fetcher(Channel::Stable, "0.2.0", &conf, |_| {
            Ok(good_manifest.clone())
        })
        .expect("validly signed manifest must pass");
        assert!(ok.checked);
        assert!(ok.update_available);
        assert_eq!(ok.latest_version, "9.0.0");

        // 1. Unsigned manifest (empty meta_sig).
        let mut unsigned: serde_json::Value = serde_json::from_str(&good_manifest).unwrap();
        unsigned["waylode"]["meta_sig"] = serde_json::Value::String(String::new());
        let err = check_for_update_verified_with_fetcher(Channel::Stable, "0.2.0", &conf, |_| {
            Ok(unsigned.to_string())
        })
        .unwrap_err();
        assert!(matches!(err, verify::UpdaterError::InvalidSignature(_)));
        assert!(!UpdateCheck::failed_on(Channel::Stable, err.to_string()).checked);

        // 2. Modified sha256 inside meta (tampered payload).
        use base64::Engine as _;
        let mut tampered_sha: serde_json::Value = serde_json::from_str(&good_manifest).unwrap();
        let meta_raw = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(tampered_sha["waylode"]["meta"].as_str().unwrap())
                .unwrap(),
        )
        .unwrap()
        .replace(&"ab".repeat(32), &"cd".repeat(32));
        tampered_sha["waylode"]["meta"] = serde_json::Value::String(
            base64::engine::general_purpose::STANDARD.encode(meta_raw.as_bytes()),
        );
        let err = check_for_update_verified_with_fetcher(Channel::Stable, "0.2.0", &conf, |_| {
            Ok(tampered_sha.to_string())
        })
        .unwrap_err();
        assert!(matches!(err, verify::UpdaterError::InvalidSignature(_)));
        assert!(!UpdateCheck::failed_on(Channel::Stable, err.to_string()).checked);

        // 3. Modified URL pointing to a different asset name.
        let mut tampered_url: serde_json::Value = serde_json::from_str(&good_manifest).unwrap();
        tampered_url["platforms"]["darwin-aarch64-app"]["url"] =
            serde_json::Value::String("https://evil.example/trojan.tar.gz".to_string());
        let err = check_for_update_verified_with_fetcher(Channel::Stable, "0.2.0", &conf, |_| {
            Ok(tampered_url.to_string())
        })
        .unwrap_err();
        assert!(matches!(err, verify::UpdaterError::InvalidSignature(_)));
        assert!(!UpdateCheck::failed_on(Channel::Stable, err.to_string()).checked);

        // 4. Signed by a wrong key.
        let wrong_key_manifest = make_signed_channel_manifest(
            &wrong_signing,
            key_id,
            "9.0.0",
            "stable",
            &"ab".repeat(32),
            good_url,
            false,
        );
        let err = check_for_update_verified_with_fetcher(Channel::Stable, "0.2.0", &conf, |_| {
            Ok(wrong_key_manifest)
        })
        .unwrap_err();
        assert!(matches!(err, verify::UpdaterError::InvalidSignature(_)));
        assert!(!UpdateCheck::failed_on(Channel::Stable, err.to_string()).checked);
    }

    #[test]
    fn downgrade_manifest_is_refused_before_download_or_prompt() {
        let key_id = [0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28];
        let (signing, pubkey_b64, _) = make_ephemeral_minisign_key([31u8; 32], key_id);
        let conf = serde_json::json!({
            "plugins": {
                "updater": {
                    "pubkey": pubkey_b64,
                    "endpoints": ["https://github.com/bharathvbcr/GitPulse/releases/download/update-channels/stable.json"]
                }
            }
        })
        .to_string();

        let older_url = "https://github.com/bharathvbcr/GitPulse/releases/download/v0.1.0/Waylode_0.1.0_universal.app.tar.gz";
        let older_manifest = make_signed_channel_manifest(
            &signing,
            key_id,
            "0.1.0",
            "stable",
            &"ab".repeat(32),
            older_url,
            true,
        );
        let err =
            check_for_update_verified_with_fetcher(Channel::Stable, CURRENT_VERSION, &conf, |_| {
                Ok(older_manifest)
            })
            .unwrap_err();
        assert!(matches!(err, verify::UpdaterError::DowngradeRefused { .. }));
        assert!(!UpdateCheck::failed_on(Channel::Stable, err.to_string()).checked);
    }
}
