//! Opt-in signed release check for Waylode itself.
//!
//! This module answers one question — "is there a newer authentic Waylode
//! release than the one running?" — by fetching the signed channel manifest
//! over HTTPS and verifying its Ed25519 / minisign signature against the
//! embedded production public key in `tauri.conf.json` (`plugins.updater.pubkey`).
//!
//! - Every manifest must carry HTTPS-only URLs, a 64-character SHA-256 digest,
//!   a valid SemVer version (strictly refusing downgrades with
//!   [`UpdaterError::DowngradeRefused`]), and a valid Ed25519 or minisign
//!   signature.
//! - It is deliberately *opt-in*: nothing here runs until the user turns the
//!   preference on or presses "Check now". No user tokens, repository paths,
//!   or hardware telemetry are ever sent.
//!
//! ## Fail-closed reporting
//!
//! [`UpdateCheck::checked`] separates "the check ran" from "the check found
//! nothing". A network failure, missing/invalid signature, tampered digest,
//! or downgrade attempt returns `checked: false` with an `error`, never
//! `update_available: false`.

#[cfg(test)]
use crate::engine::process;
use crate::ipc_error::CommandError;
use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::path::Path;
#[cfg(test)]
use std::process::Command;
use std::time::Duration;
#[cfg(test)]
use std::time::Instant;
use url::Url;

/// Upstream repository, taken from `Cargo.toml`'s `repository` field so the
/// URL cannot drift from the package metadata.
pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");

/// Version of the running build. `scripts/check-release-version.mjs` gates
/// every release on this agreeing with `tauri.conf.json` and `package.json`,
/// so one constant is enough.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Wall-clock ceiling for a signed channel manifest HTTPS request.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

/// Maximum signed channel manifest body size accepted (1 MiB).
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

/// Synthetic placeholder minisign key ID (`WAYLODE1`, hex `5741594C4F444531`)
/// that must never be shipped in `tauri.conf.json`.
pub const SYNTHETIC_PLACEHOLDER_KEY_ID: [u8; 8] = *b"WAYLODE1";

/// Embedded `tauri.conf.json` used to resolve the production updater trust root
/// (`plugins.updater.pubkey` and `plugins.updater.endpoints`).
const EMBEDDED_TAURI_CONF: &str = include_str!("../../tauri.conf.json");

/// Wall-clock ceiling for a single legacy published-release HTTP HEAD probe.
#[cfg(test)]
const HTTP_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Shared wall-clock ceiling for legacy tests.
#[cfg(test)]
const CHECK_TOTAL_TIMEOUT: Duration = Duration::from_secs(35);

/// Capture ceiling for legacy `git ls-remote --tags --refs` output (2 MiB).
#[cfg(test)]
#[allow(dead_code)]
const LS_REMOTE_OUTPUT_CAP: usize = 2 * 1024 * 1024;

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

/// Legacy test-only seam types retained for historical unit test coverage.
#[cfg(test)]
type LsRemote = dyn Fn() -> Result<String, String>;
#[cfg(test)]
type PublishedProbe = dyn Fn(&str, Version) -> Result<bool, CommandError>;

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
    if let Some(parent) = cwd.parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", parent);
    }
    cmd
}

#[cfg(test)]
#[allow(dead_code)]
fn run_isolated_ls_remote(url: &str, timeout: Duration) -> Result<String, String> {
    if timeout.is_zero() {
        return Err("update check deadline exceeded before listing remote tags".into());
    }
    let git = resolve_git_binary()?;
    let mut cmd = build_isolated_git_command(&git);
    cmd.args(["ls-remote", "--tags", "--refs", url]);
    let run =
        process::run_bounded_capped(cmd, "git ls-remote", timeout, None, LS_REMOTE_OUTPUT_CAP)
            .map_err(|e| e.into_message())?;
    let run = run
        .require_complete("git ls-remote")
        .map_err(|e| e.into_message())?;
    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git ls-remote failed (exit {})", run.status_code)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&run.stdout).into_owned())
}

/// Signed update manifest published per release channel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedUpdateManifest {
    pub version: String,
    pub channel: String,
    pub sha256: String,
    pub signature: String,
    pub url: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub notes_url: Option<String>,
    #[serde(default)]
    pub pub_date: Option<String>,
}

/// Verified manifest payload returned after cryptographic signature, URL,
/// SHA-256, channel, and SemVer non-downgrade validation succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedManifest {
    pub version: Version,
    pub channel: String,
    pub sha256: String,
    pub url: String,
    pub notes_url: Option<String>,
    pub signature_verified: bool,
}

/// Errors produced during signed update manifest fetching or verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdaterError {
    InvalidManifestJson(String),
    InvalidVersion(String),
    DowngradeRefused {
        current: String,
        candidate: String,
    },
    ChannelMismatch {
        subscribed: Channel,
        manifest: String,
    },
    InvalidSha256(String),
    InsecureUrl(String),
    InvalidSignature(String),
    SyntheticKeyRejected(String),
    MissingEndpoints,
    FetchFailed(String),
}

impl std::fmt::Display for UpdaterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidManifestJson(msg) => write!(f, "malformed update manifest JSON: {msg}"),
            Self::InvalidVersion(ver) => write!(f, "invalid release version '{ver}'"),
            Self::DowngradeRefused { current, candidate } => {
                write!(f, "refusing downgrade from {current} to {candidate}")
            }
            Self::ChannelMismatch {
                subscribed,
                manifest,
            } => write!(
                f,
                "manifest channel '{manifest}' is not eligible for subscribed channel '{}'",
                subscribed.label()
            ),
            Self::InvalidSha256(hex) => {
                write!(f, "invalid SHA-256 digest '{hex}' (expected 64 hex chars)")
            }
            Self::InsecureUrl(msg) => write!(f, "update URL rejected: {msg}"),
            Self::InvalidSignature(msg) => {
                write!(f, "update signature verification failed: {msg}")
            }
            Self::SyntheticKeyRejected(msg) => {
                write!(f, "updater public key rejected: {msg}")
            }
            Self::MissingEndpoints => {
                write!(f, "plugins.updater.endpoints is missing or empty")
            }
            Self::FetchFailed(msg) => write!(f, "failed to fetch signed update manifest: {msg}"),
        }
    }
}

impl std::error::Error for UpdaterError {}

/// Validates that `raw` is a strict HTTPS URL without userinfo or control chars.
pub fn validate_https_url(raw: &str) -> Result<String, UpdaterError> {
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(UpdaterError::InsecureUrl(
            "URL is empty or contains whitespace/control characters".to_string(),
        ));
    }
    let parsed =
        Url::parse(raw).map_err(|e| UpdaterError::InsecureUrl(format!("malformed URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(UpdaterError::InsecureUrl(format!(
            "expected https:// scheme, got '{}'",
            parsed.scheme()
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(UpdaterError::InsecureUrl(
            "userinfo is not permitted in update URLs".to_string(),
        ));
    }
    let Some(host) = parsed.host_str() else {
        return Err(UpdaterError::InsecureUrl("missing host".to_string()));
    };
    if host.is_empty() {
        return Err(UpdaterError::InsecureUrl("empty host".to_string()));
    }
    Ok(parsed.to_string())
}

/// Decodes a Tauri/minisign base64-encoded public key (`plugins.updater.pubkey`),
/// rejecting the synthetic placeholder key ID `5741594C4F444531` (`WAYLODE1`).
pub fn decode_minisign_pubkey(pubkey_b64: &str) -> Result<([u8; 8], [u8; 32]), UpdaterError> {
    let decoded_bytes = base64::engine::general_purpose::STANDARD
        .decode(pubkey_b64.trim())
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid base64 pubkey: {e}")))?;
    let text = String::from_utf8(decoded_bytes)
        .map_err(|e| UpdaterError::InvalidSignature(format!("pubkey is not UTF-8: {e}")))?;
    let body_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("untrusted comment:"))
        .ok_or_else(|| {
            UpdaterError::InvalidSignature("minisign pubkey missing key body line".to_string())
        })?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(body_line)
        .map_err(|e| {
            UpdaterError::InvalidSignature(format!("invalid minisign body base64: {e}"))
        })?;
    if raw.len() != 42 || &raw[..2] != b"Ed" {
        return Err(UpdaterError::InvalidSignature(
            "updater public key is not a 42-byte minisign Ed25519 key".to_string(),
        ));
    }
    let mut key_id = [0u8; 8];
    key_id.copy_from_slice(&raw[2..10]);
    let mut reversed_placeholder = SYNTHETIC_PLACEHOLDER_KEY_ID;
    reversed_placeholder.reverse();
    if key_id == SYNTHETIC_PLACEHOLDER_KEY_ID || key_id == reversed_placeholder {
        return Err(UpdaterError::SyntheticKeyRejected(
            "placeholder key ID 5741594C4F444531 (WAYLODE1) is forbidden".to_string(),
        ));
    }
    let mut key_bytes = [0u8; 32];
    key_bytes.copy_from_slice(&raw[10..42]);
    VerifyingKey::from_bytes(&key_bytes).map_err(|e| {
        UpdaterError::InvalidSignature(format!("invalid Ed25519 verifying key: {e}"))
    })?;
    Ok((key_id, key_bytes))
}

/// The key id, the Ed25519 key and the endpoints `parse_updater_config` returns.
pub type UpdaterConfig = ([u8; 8], [u8; 32], Vec<String>);

/// Decodes and validates `plugins.updater.pubkey` and `plugins.updater.endpoints`
/// from a `tauri.conf.json` document.
pub fn parse_updater_config(tauri_conf_json: &str) -> Result<UpdaterConfig, UpdaterError> {
    let conf: serde_json::Value = serde_json::from_str(tauri_conf_json)
        .map_err(|e| UpdaterError::InvalidManifestJson(format!("invalid tauri.conf.json: {e}")))?;
    let updater = conf
        .get("plugins")
        .and_then(|p| p.get("updater"))
        .ok_or_else(|| {
            UpdaterError::InvalidSignature("plugins.updater missing from tauri.conf.json".into())
        })?;
    let pubkey = updater
        .get("pubkey")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            UpdaterError::InvalidSignature(
                "plugins.updater.pubkey missing from tauri.conf.json".into(),
            )
        })?;
    let (key_id, key_bytes) = decode_minisign_pubkey(pubkey)?;
    let endpoints_arr = updater
        .get("endpoints")
        .and_then(|v| v.as_array())
        .filter(|arr| !arr.is_empty())
        .ok_or(UpdaterError::MissingEndpoints)?;
    let mut endpoints = Vec::with_capacity(endpoints_arr.len());
    for entry in endpoints_arr {
        let raw = entry.as_str().ok_or(UpdaterError::MissingEndpoints)?;
        endpoints.push(validate_https_url(raw)?);
    }
    Ok((key_id, key_bytes, endpoints))
}

/// Canonical byte payload signed by the Waylode release signing key.
pub fn canonical_manifest_payload(manifest: &SignedUpdateManifest) -> Vec<u8> {
    let target = manifest.target.as_deref().unwrap_or("");
    format!(
        "waylode-update-v1\nversion={}\nchannel={}\ntarget={}\nurl={}\nsha256={}\n",
        manifest.version.trim(),
        manifest.channel.trim().to_ascii_lowercase(),
        target.trim(),
        manifest.url.trim(),
        manifest.sha256.trim().to_ascii_lowercase(),
    )
    .into_bytes()
}

/// Verifies either a raw 64-byte base64 Ed25519 signature or a base64-encoded
/// minisign `.sig` box over `payload` against `verifying_key_bytes`.
pub fn verify_ed25519_or_minisign(
    payload: &[u8],
    sig_b64: &str,
    verifying_key_bytes: &[u8; 32],
) -> Result<(), UpdaterError> {
    let key = VerifyingKey::from_bytes(verifying_key_bytes)
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid verifying key: {e}")))?;
    let trimmed = sig_b64.trim();
    if trimmed.is_empty() {
        return Err(UpdaterError::InvalidSignature(
            "manifest signature is missing".to_string(),
        ));
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|e| UpdaterError::InvalidSignature(format!("invalid base64 signature: {e}")))?;
    if decoded.len() == 64 {
        let sig_array: [u8; 64] = decoded.try_into().map_err(|_| {
            UpdaterError::InvalidSignature("Ed25519 signature must decode to 64 bytes".to_string())
        })?;
        let signature = Signature::from_bytes(&sig_array);
        return key
            .verify(payload, &signature)
            .map_err(|_| UpdaterError::InvalidSignature("Ed25519 signature mismatch".to_string()));
    }
    // Minisign `.sig` box (base64 of 4-line UTF-8 signature box).
    let text = String::from_utf8(decoded).map_err(|_| {
        UpdaterError::InvalidSignature(
            "signature must be a 64-byte Ed25519 signature or minisign box".to_string(),
        )
    })?;
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 4
        || !lines[0].starts_with("untrusted comment:")
        || !lines[2].starts_with("trusted comment: ")
    {
        return Err(UpdaterError::InvalidSignature(
            "malformed minisign signature box".to_string(),
        ));
    }
    let body = base64::engine::general_purpose::STANDARD
        .decode(lines[1].trim())
        .map_err(|e| {
            UpdaterError::InvalidSignature(format!("invalid minisign signature body: {e}"))
        })?;
    let global = base64::engine::general_purpose::STANDARD
        .decode(lines[3].trim())
        .map_err(|e| {
            UpdaterError::InvalidSignature(format!("invalid minisign global signature: {e}"))
        })?;
    if body.len() != 74 || global.len() != 64 || &body[..2] != b"Ed" {
        return Err(UpdaterError::InvalidSignature(
            "unsupported minisign algorithm or signature length".to_string(),
        ));
    }
    let sig_array: [u8; 64] = body[10..74].try_into().map_err(|_| {
        UpdaterError::InvalidSignature("invalid minisign Ed25519 signature".to_string())
    })?;
    let global_array: [u8; 64] = global.try_into().map_err(|_| {
        UpdaterError::InvalidSignature("invalid minisign global signature".to_string())
    })?;
    let sig = Signature::from_bytes(&sig_array);
    let global_sig = Signature::from_bytes(&global_array);
    key.verify(payload, &sig).map_err(|_| {
        UpdaterError::InvalidSignature("minisign payload signature mismatch".into())
    })?;
    let trusted_comment = &lines[2]["trusted comment: ".len()..];
    let mut global_msg = Vec::with_capacity(64 + trusted_comment.len());
    global_msg.extend_from_slice(&sig_array);
    global_msg.extend_from_slice(trusted_comment.as_bytes());
    key.verify(&global_msg, &global_sig).map_err(|_| {
        UpdaterError::InvalidSignature("minisign trusted comment signature mismatch".into())
    })
}

/// Verifies the Ed25519 or minisign signature carried in `manifest.signature`.
pub fn verify_manifest_signature(
    manifest: &SignedUpdateManifest,
    verifying_key_bytes: &[u8; 32],
) -> Result<(), UpdaterError> {
    let payload = canonical_manifest_payload(manifest);
    verify_ed25519_or_minisign(&payload, &manifest.signature, verifying_key_bytes)
}

/// Validates a signed update manifest against `current_version`, `channel`,
/// and `verifying_key_bytes`, refusing downgrades, insecure URLs, invalid
/// digests, and invalid/missing signatures.
pub fn validate_signed_manifest(
    manifest: &SignedUpdateManifest,
    current_version: &str,
    channel: Channel,
    verifying_key_bytes: &[u8; 32],
) -> Result<ValidatedManifest, UpdaterError> {
    let current = parse_version(current_version)
        .ok_or_else(|| UpdaterError::InvalidVersion(current_version.to_string()))?;
    let candidate = parse_release_tag(&manifest.version)
        .ok_or_else(|| UpdaterError::InvalidVersion(manifest.version.clone()))?;
    if candidate < current {
        return Err(UpdaterError::DowngradeRefused {
            current: current_version.to_string(),
            candidate: manifest.version.clone(),
        });
    }
    let normalized_channel = manifest.channel.trim().to_ascii_lowercase();
    let channel_allowed = match channel {
        Channel::Stable => normalized_channel == "stable" && !candidate.is_beta(),
        Channel::Beta => matches!(normalized_channel.as_str(), "stable" | "beta" | "preview"),
    };
    if !channel_allowed {
        return Err(UpdaterError::ChannelMismatch {
            subscribed: channel,
            manifest: manifest.channel.clone(),
        });
    }
    let sha256 = manifest.sha256.trim().to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(UpdaterError::InvalidSha256(manifest.sha256.clone()));
    }
    let url = validate_https_url(&manifest.url)?;
    let notes_url = match manifest.notes_url.as_deref() {
        Some(raw) => Some(validate_https_url(raw)?),
        None => None,
    };
    verify_manifest_signature(manifest, verifying_key_bytes)?;
    Ok(ValidatedManifest {
        version: candidate,
        channel: normalized_channel,
        sha256,
        url,
        notes_url,
        signature_verified: true,
    })
}

/// Evaluates a fetched signed channel manifest JSON document into an
/// [`UpdateCheck`]. Fails closed (`checked: false`) on any parse, signature,
/// digest, URL, channel, or downgrade error.
pub fn evaluate_signed_manifest_json(
    channel: Channel,
    current_version: &str,
    manifest_json: &str,
    verifying_key_bytes: &[u8; 32],
) -> UpdateCheck {
    let manifest: SignedUpdateManifest = match serde_json::from_str(manifest_json) {
        Ok(m) => m,
        Err(err) => {
            return UpdateCheck::failed_on(
                channel,
                UpdaterError::InvalidManifestJson(err.to_string()).to_string(),
            );
        }
    };
    let validated =
        match validate_signed_manifest(&manifest, current_version, channel, verifying_key_bytes) {
            Ok(v) => v,
            Err(err) => return UpdateCheck::failed_on(channel, err.to_string()),
        };
    let Some(current) = parse_version(current_version) else {
        return UpdateCheck::failed_on(
            channel,
            UpdaterError::InvalidVersion(current_version.to_string()).to_string(),
        );
    };
    let install_method = detect_install_method();
    if validated.version > current {
        let tag = format!("v{}", validated.version);
        UpdateCheck {
            current_version: current_version.to_string(),
            latest_version: validated.version.to_string(),
            update_available: true,
            release_url: validated.notes_url.unwrap_or_else(|| release_tag_url(&tag)),
            checked: true,
            error: None,
            channel: channel.label().to_string(),
            arch: std::env::consts::ARCH.to_string(),
            install_method: install_method.to_string(),
            recommended_asset: recommended_asset_for(
                validated.version,
                std::env::consts::OS,
                std::env::consts::ARCH,
                install_method,
            ),
            checksums_url: Some(release_checksums_url(&tag, validated.version)),
        }
    } else {
        UpdateCheck {
            current_version: current_version.to_string(),
            latest_version: validated.version.to_string(),
            update_available: false,
            release_url: releases_url(),
            checked: true,
            error: None,
            channel: channel.label().to_string(),
            arch: std::env::consts::ARCH.to_string(),
            install_method: install_method.to_string(),
            recommended_asset: None,
            checksums_url: None,
        }
    }
}

/// Canonical HTTPS URL for the signed channel manifest, derived solely from
/// the build-time [`REPOSITORY_URL`] constant.
pub fn channel_manifest_url(channel: Channel) -> String {
    format!(
        "{}/releases/download/update-channels/{}.json",
        REPOSITORY_URL.trim_end_matches(".git"),
        channel.label()
    )
}

/// Fetches a signed update manifest over HTTPS using `reqwest` with the
/// ring-backed rustls root store, strict `https_only(true)`, no proxy, no
/// credentials, and a bounded body cap.
fn fetch_signed_manifest_https(url: &str, timeout: Duration) -> Result<String, UpdaterError> {
    let validated_url = validate_https_url(url)?;
    let tls = crate::tls::client_config()
        .map_err(|e| UpdaterError::FetchFailed(format!("TLS setup failed: {e}")))?;
    let client = reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(true)
        .no_proxy()
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(10)))
        .user_agent(concat!("Waylode/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| UpdaterError::FetchFailed(format!("HTTP client build failed: {e}")))?;

    let run = async move {
        let mut resp = client
            .get(&validated_url)
            .send()
            .await
            .map_err(|e| UpdaterError::FetchFailed(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(UpdaterError::FetchFailed(format!(
                "manifest endpoint returned HTTP {}",
                resp.status().as_u16()
            )));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| UpdaterError::FetchFailed(e.to_string()))?
        {
            if body.len().saturating_add(chunk.len()) > MAX_MANIFEST_BYTES {
                return Err(UpdaterError::FetchFailed(format!(
                    "manifest exceeds {MAX_MANIFEST_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        String::from_utf8(body)
            .map_err(|e| UpdaterError::InvalidManifestJson(format!("manifest is not UTF-8: {e}")))
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(run))
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| UpdaterError::FetchFailed(format!("runtime error: {e}")))?;
        rt.block_on(run)
    }
}

/// Testable core of the active update check path: fetches the signed channel
/// manifest via `fetch` and verifies it against `verifying_key_bytes`.
pub fn check_for_update_with_fetcher(
    channel: Channel,
    current_version: &str,
    verifying_key_bytes: &[u8; 32],
    fetch: &dyn Fn(&str) -> Result<String, UpdaterError>,
) -> UpdateCheck {
    let url = channel_manifest_url(channel);
    match fetch(&url) {
        Ok(json) => {
            evaluate_signed_manifest_json(channel, current_version, &json, verifying_key_bytes)
        }
        Err(err) => UpdateCheck::failed_on(channel, err.to_string()),
    }
}

/// Runs the opt-in signed manifest update check against the upstream release
/// channel endpoint.
///
/// Never panics and never returns `Err`: every failure mode is reported in
/// the returned value with `checked: false` (fail-closed).
pub fn check_for_update(channel: Channel) -> UpdateCheck {
    check_for_update_with_options(channel, false)
}

/// [`check_for_update`] with an explicit `manual` flag (true for "Check now").
pub fn check_for_update_with_options(channel: Channel, _manual: bool) -> UpdateCheck {
    let (_key_id, pubkey, _endpoints) = match parse_updater_config(EMBEDDED_TAURI_CONF) {
        Ok(cfg) => cfg,
        Err(err) => return UpdateCheck::failed_on(channel, err.to_string()),
    };
    check_for_update_with_fetcher(channel, CURRENT_VERSION, &pubkey, &|url| {
        fetch_signed_manifest_https(url, CHECK_TIMEOUT)
    })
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
            script.contains("const checksums = `Waylode_${version}_SHA256SUMS.txt`;"),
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

    fn ephemeral_keypair() -> (ed25519_dalek::SigningKey, [u8; 32]) {
        let signing = ed25519_dalek::SigningKey::from_bytes(&[19u8; 32]);
        let verifying = signing.verifying_key().to_bytes();
        (signing, verifying)
    }

    fn sign_manifest(
        signing: &ed25519_dalek::SigningKey,
        version: &str,
        channel: &str,
        sha256: &str,
        url: &str,
    ) -> SignedUpdateManifest {
        use ed25519_dalek::Signer;
        let mut manifest = SignedUpdateManifest {
            version: version.to_string(),
            channel: channel.to_string(),
            sha256: sha256.to_string(),
            signature: String::new(),
            url: url.to_string(),
            target: Some("aarch64-apple-darwin".to_string()),
            notes_url: Some("https://github.com/bharathvbcr/GitPulse/releases/tag/v1.0.0".into()),
            pub_date: Some("2026-12-19T00:00:00Z".into()),
        };
        let payload = canonical_manifest_payload(&manifest);
        let sig = signing.sign(&payload);
        manifest.signature = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        manifest
    }

    #[test]
    fn embedded_tauri_conf_rejects_synthetic_waylode1_key_and_requires_endpoints() {
        let (key_id, _pubkey, endpoints) = parse_updater_config(EMBEDDED_TAURI_CONF)
            .expect("GitPulse tauri.conf.json must carry a real minisign pubkey and endpoints");
        assert_ne!(
            key_id, SYNTHETIC_PLACEHOLDER_KEY_ID,
            "placeholder WAYLODE1 key must never be shipped"
        );
        assert!(
            !endpoints.is_empty(),
            "plugins.updater.endpoints must be configured"
        );

        let synthetic_conf = r#"{
            "plugins": {
                "updater": {
                    "pubkey": "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDU3NDE1OTRDNEY0NDQ1MzEKUldSWFFWbE1UMFJGTVEwZnhUQTBFZW5lbUNiSFpyRFVxMjd6Q0c2NjgrUnFWYTRVb0NLNlRjamYK",
                    "endpoints": ["https://github.com/bharathvbcr/GitPulse/releases/download/update-channels/stable.json"]
                }
            }
        }"#;
        assert!(matches!(
            parse_updater_config(synthetic_conf),
            Err(UpdaterError::SyntheticKeyRejected(_))
        ));

        let missing_endpoints = format!(
            r#"{{"plugins":{{"updater":{{"pubkey":{}}}}}}}"#,
            serde_json::to_string(
                serde_json::from_str::<serde_json::Value>(EMBEDDED_TAURI_CONF).unwrap()["plugins"]
                    ["updater"]["pubkey"]
                    .as_str()
                    .unwrap()
            )
            .unwrap()
        );
        assert!(matches!(
            parse_updater_config(&missing_endpoints),
            Err(UpdaterError::MissingEndpoints)
        ));
    }

    #[test]
    fn unsigned_tampered_and_mismatched_manifests_fail_closed() {
        let (signing, verifying) = ephemeral_keypair();
        let (other_signing, _) = (
            ed25519_dalek::SigningKey::from_bytes(&[42u8; 32]),
            [0u8; 32],
        );
        let valid = sign_manifest(
            &signing,
            "0.3.0",
            "stable",
            &"ab".repeat(32),
            "https://github.com/bharathvbcr/GitPulse/releases/download/v0.3.0/Waylode_0.3.0_universal.dmg",
        );
        let ok = evaluate_signed_manifest_json(
            Channel::Stable,
            "0.2.0",
            &serde_json::to_string(&valid).unwrap(),
            &verifying,
        );
        assert!(ok.checked && ok.update_available, "{ok:?}");
        assert_eq!(ok.latest_version, "0.3.0");

        // Unsigned manifest fails closed.
        let mut unsigned = valid.clone();
        unsigned.signature.clear();
        let res = evaluate_signed_manifest_json(
            Channel::Stable,
            "0.2.0",
            &serde_json::to_string(&unsigned).unwrap(),
            &verifying,
        );
        assert!(!res.checked && !res.update_available);
        assert!(
            res.error.as_deref().unwrap_or("").contains("signature"),
            "{res:?}"
        );

        // Tampered payload hash fails closed.
        let mut tampered = valid.clone();
        tampered.sha256 = "cd".repeat(32);
        let res = evaluate_signed_manifest_json(
            Channel::Stable,
            "0.2.0",
            &serde_json::to_string(&tampered).unwrap(),
            &verifying,
        );
        assert!(!res.checked && !res.update_available);
        assert!(
            res.error.as_deref().unwrap_or("").contains("signature"),
            "{res:?}"
        );

        // Mismatched signing key fails closed.
        let wrong_key = sign_manifest(
            &other_signing,
            "0.3.0",
            "stable",
            &"ab".repeat(32),
            "https://github.com/bharathvbcr/GitPulse/releases/download/v0.3.0/Waylode_0.3.0_universal.dmg",
        );
        let res = evaluate_signed_manifest_json(
            Channel::Stable,
            "0.2.0",
            &serde_json::to_string(&wrong_key).unwrap(),
            &verifying,
        );
        assert!(!res.checked && !res.update_available);
        assert!(
            res.error.as_deref().unwrap_or("").contains("signature"),
            "{res:?}"
        );
    }

    #[test]
    fn validly_signed_downgrade_manifest_is_refused() {
        let (signing, verifying) = ephemeral_keypair();
        let older = sign_manifest(
            &signing,
            "0.1.9",
            "stable",
            &"ab".repeat(32),
            "https://github.com/bharathvbcr/GitPulse/releases/download/v0.1.9/Waylode_0.1.9_universal.dmg",
        );
        let err = validate_signed_manifest(&older, CURRENT_VERSION, Channel::Stable, &verifying)
            .expect_err("downgrade must be refused");
        assert!(
            matches!(err, UpdaterError::DowngradeRefused { .. }),
            "{err:?}"
        );

        let check = evaluate_signed_manifest_json(
            Channel::Stable,
            CURRENT_VERSION,
            &serde_json::to_string(&older).unwrap(),
            &verifying,
        );
        assert!(!check.checked && !check.update_available);
        assert!(
            check.error.as_deref().unwrap_or("").contains("downgrade"),
            "{check:?}"
        );
    }

    #[test]
    fn minisign_box_signature_verifies_on_active_check_path() {
        use ed25519_dalek::Signer;
        let (signing, verifying) = ephemeral_keypair();
        let mut manifest = SignedUpdateManifest {
            version: "0.4.0".into(),
            channel: "stable".into(),
            sha256: "ef".repeat(32),
            signature: String::new(),
            url: "https://github.com/bharathvbcr/GitPulse/releases/download/v0.4.0/Waylode_0.4.0_universal.dmg".into(),
            target: Some("aarch64-apple-darwin".into()),
            notes_url: None,
            pub_date: None,
        };
        let payload = canonical_manifest_payload(&manifest);
        let sig = signing.sign(&payload).to_bytes();
        let trusted = "timestamp:1700000000\tfile:stable.json\tversion:0.4.0";
        let mut global_msg = Vec::new();
        global_msg.extend_from_slice(&sig);
        global_msg.extend_from_slice(trusted.as_bytes());
        let global_sig = signing.sign(&global_msg).to_bytes();
        let mut body = Vec::with_capacity(74);
        body.extend_from_slice(b"Ed");
        body.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        body.extend_from_slice(&sig);
        let sig_box = format!(
            "untrusted comment: signature from waylode test key\n{}\ntrusted comment: {}\n{}\n",
            base64::engine::general_purpose::STANDARD.encode(&body),
            trusted,
            base64::engine::general_purpose::STANDARD.encode(global_sig),
        );
        manifest.signature = base64::engine::general_purpose::STANDARD.encode(sig_box.as_bytes());
        let json = serde_json::to_string(&manifest).unwrap();

        let result = check_for_update_with_fetcher(Channel::Stable, "0.2.0", &verifying, &|url| {
            assert!(url.ends_with("/releases/download/update-channels/stable.json"));
            Ok(json.clone())
        });
        assert!(result.checked && result.update_available, "{result:?}");
        assert_eq!(result.latest_version, "0.4.0");
    }
}
