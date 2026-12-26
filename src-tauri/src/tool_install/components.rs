// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What of DevCouncil is actually installed on this machine.
//!
//! [`super::ExternalTool`] covers the two binaries GitPulse *manages* — it can
//! install, verify, disable and uninstall `devmap` and `manvi`. That is a
//! smaller set than the one the setup wizard offers to install: its "analysis
//! suite" preset installs `dcstore`, `dcverify` and `dcgrep`, and its full
//! preset adds the Go host. Nothing probed those afterwards, so the wizard
//! reported success from a shell exit code and the app could not say whether
//! the components arrived, where they landed, or whether they still run.
//!
//! That mattered beyond tidiness. `manvi serve --workbench-db <profile>` — the
//! exact invocation `harness::sidecar` spawns for the profile workbench —
//! resolves `dcstore` from `PATH` (Manvi's `MANVI_STORE_BINARY`, defaulting to
//! the bare name). So a missing `dcstore` breaks managed agent runs and
//! enhancements, and until now it did so with no way to see why.
//!
//! A present one is not enough either. `dcstore --version` names the workbench
//! schema the build opens (`workbench_schema`), and only one that opens the
//! schema GitPulse's vendored store opens is reported installed: a stale
//! `dcstore` first on `PATH` is the one Manvi picks, and it refuses the
//! profile. [`verified_store_binary`] is that checked binary, which the
//! sidecar hands Manvi as `MANVI_STORE_BINARY`.
//!
//! ## Presence, and only the version that exists
//!
//! DevCouncil components (`devmap`, `manvi`, `dcstore`, `dcverify`, `dcgrep`,
//! and the Go host) answer version requests. The analysis plane binaries
//! (`dcstore`, `dcverify`, `dcgrep`) report component identity and universal
//! product version as structured JSON over `--version`. GitPulse validates the
//! reported component identity against impostor binaries and wires the
//! version number into the suite inventory. For legacy builds that do not yet
//! expose `--version`, presence is verified via read-only handshakes and reported
//! as `NotExposed`. Presence is established by running the binary, not by stat-ing
//! a path: a file named `dcstore` that cannot execute is not an installed component.
//!
//! Every probe runs in a scratch directory, never in a user repository, and is
//! chosen to have no side effects.

use super::ExternalTool;
use crate::engine::process;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_CAP: usize = 64 * 1024;

/// Canonical schema expectations pinned to `DevCouncil/protocols/schema-versions/v1.json`
/// and vendored DevCouncil crates.
pub(super) const EXPECTED_DCSTORE_SCHEMA_VERSION: i64 = dc_store::SCHEMA_VERSION as i64;
pub(super) const EXPECTED_DCSTORE_WORKBENCH_SCHEMA: i64 = crate::workbench::WORKBENCH_SCHEMA;
pub(super) const EXPECTED_DCVERIFY_SCHEMA_VERSION: i64 = 2;
pub(super) const EXPECTED_DCVERIFY_EVIDENCE_SCHEMA_VERSION: i64 = 1;
pub(super) const EXPECTED_DCGREP_SCHEMA_VERSION: i64 = 1;
pub(super) const EXPECTED_DEVCOUNCIL_PROTOCOL_VERSION: i64 = 1;

const REQUIRED_DCGREP_CAPABILITIES: &[&str] = &[
    "fixed_strings",
    "include_hidden",
    "preserve_whitespace",
    "include_oversized",
    "include_symlinks",
    "precompose_unicode",
    "include_devcouncil",
    "ignore_dot_ignore",
    "include_git_tracked",
];

/// How much GitPulse depends on one component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentNeed {
    /// GitPulse spawns it itself; a named feature stops working without it.
    Required,
    /// GitPulse does not spawn it, but the Manvi host it starts resolves it
    /// from `PATH` while serving requests GitPulse makes.
    HostResolved,
    /// Neither GitPulse nor the host it starts needs it. Installed by a
    /// preset for use outside this application.
    Optional,
}

/// How a component's version was established, or why it could not be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum VersionReading {
    /// The binary reported this.
    Reported { version: String },
    /// The binary ran, but exposes no way to ask its version.
    NotExposed { detail: String },
    /// The binary could not be run.
    Unavailable { detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentStatus {
    /// Executable name, as it is looked up.
    pub id: String,
    pub label: String,
    pub need: ComponentNeed,
    /// One sentence: what stops working without it.
    pub purpose: String,
    /// The binary was found *and* ran.
    pub installed: bool,
    pub path: Option<String>,
    pub version: VersionReading,
    /// Why it is not installed, when it is not.
    pub reason: Option<String>,
    /// Preset ids from the setup wizard that install this component.
    pub presets: Vec<String>,
}

/// One install preset measured against what is on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetStatus {
    pub id: String,
    /// Components this preset installs that are present and runnable.
    pub present: usize,
    pub total: usize,
    /// Component ids this preset claims to install that are missing.
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuiteStatus {
    pub components: Vec<ComponentStatus>,
    pub presets: Vec<PresetStatus>,
    /// True when every `Required` and `HostResolved` component is present.
    /// Optional components never make this false.
    pub complete: bool,
}

/// How to establish that one component is really installed.
#[derive(Clone, Copy)]
enum Probe {
    /// Run with `--version` and read the first line naming a version.
    VersionFlag,
    /// Run with `--version` first. If that fails (e.g. an older release that
    /// rejected `--version`), fall back to the given arguments.
    VersionWithFallback(&'static [&'static str]),
    /// Run the given arguments and require a JSON object on stdout. Used for
    /// read-only schema and capability handshakes that need no repository.
    JsonHandshake(&'static [&'static str]),
}

/// Schema and capability contract a companion binary must prove during probe.
#[derive(Clone, Copy)]
enum SchemaContract {
    None,
    DcStore {
        schema_version: i64,
        workbench_schema: i64,
    },
    DcVerify {
        schema_version: i64,
        evidence_schema_version: i64,
    },
    DcGrep {
        schema_version: i64,
    },
    DevCouncil {
        protocol_version: i64,
    },
}

struct Spec<'a> {
    id: &'a str,
    label: &'a str,
    need: ComponentNeed,
    purpose: &'a str,
    probe: Probe,
    presets: &'static [&'static str],
    /// Managed tools resolve through env → saved config → PATH; the rest are
    /// looked up on `PATH` and GitPulse's own bin directory only.
    managed: Option<ExternalTool>,
    /// The variable the Manvi host reads this component's path from before
    /// it searches `PATH`. When it is set, that binary is the one the host
    /// runs, so it is the one probed.
    host_env: Option<&'static str>,
    /// The schema and capability contract this component must satisfy to count
    /// as installed.
    schema_contract: SchemaContract,
}

/// The catalogue. Kept beside the presets in `devcouncilInstall.ts`, which is
/// what offers to install these in the first place.
fn catalogue() -> Vec<Spec<'static>> {
    vec![
        Spec {
            id: "devmap",
            label: "DevMap",
            need: ComponentNeed::Required,
            purpose: "Builds and refreshes the code index behind Code → Map, search, impact and affected tests.",
            probe: Probe::VersionFlag,
            presets: &["devmap", "analysis", "all"],
            managed: Some(ExternalTool::Devmap),
            host_env: None,
            schema_contract: SchemaContract::None,
        },
        Spec {
            id: "manvi",
            label: "Manvi",
            need: ComponentNeed::Required,
            purpose: "Hosts policy, the profile workbench and managed agent runs.",
            probe: Probe::VersionFlag,
            presets: &["all"],
            managed: Some(ExternalTool::Manvi),
            host_env: None,
            schema_contract: SchemaContract::None,
        },
        Spec {
            id: "dcstore",
            label: "dcstore",
            need: ComponentNeed::HostResolved,
            purpose: "Manvi opens the profile workbench through it; without it managed runs and enhancements fail.",
            probe: Probe::VersionWithFallback(&[]),
            presets: &["analysis", "all"],
            managed: None,
            host_env: Some("MANVI_STORE_BINARY"),
            schema_contract: SchemaContract::DcStore {
                schema_version: EXPECTED_DCSTORE_SCHEMA_VERSION,
                workbench_schema: EXPECTED_DCSTORE_WORKBENCH_SCHEMA,
            },
        },
        Spec {
            id: "dcverify",
            label: "dcverify",
            need: ComponentNeed::HostResolved,
            purpose: "Manvi's verification gate. Waylode links the same library, so its own reads work without the binary.",
            probe: Probe::JsonHandshake(&["health"]),
            presets: &["analysis", "all"],
            managed: None,
            host_env: Some("MANVI_VERIFY_BINARY"),
            schema_contract: SchemaContract::DcVerify {
                schema_version: EXPECTED_DCVERIFY_SCHEMA_VERSION,
                evidence_schema_version: EXPECTED_DCVERIFY_EVIDENCE_SCHEMA_VERSION,
            },
        },
        Spec {
            id: "dcgrep",
            label: "dcgrep",
            need: ComponentNeed::HostResolved,
            purpose: "Accelerates File Explorer search and file listing when installed (falling back to git), and powers Manvi's repository search.",
            probe: Probe::JsonHandshake(&["health"]),
            presets: &["analysis", "all"],
            managed: None,
            host_env: Some("MANVI_GREP_BINARY"),
            schema_contract: SchemaContract::DcGrep {
                schema_version: EXPECTED_DCGREP_SCHEMA_VERSION,
            },
        },
        Spec {
            id: "devcouncil",
            label: "DevCouncil host",
            need: ComponentNeed::Optional,
            purpose: "The Go orchestrator. Waylode talks to Manvi instead and never starts this.",
            probe: Probe::JsonHandshake(&["--version", "--json"]),
            presets: &["all"],
            managed: None,
            host_env: None,
            schema_contract: SchemaContract::DevCouncil {
                protocol_version: EXPECTED_DEVCOUNCIL_PROTOCOL_VERSION,
            },
        },
    ]
}

/// A directory no user owns, so a probe can never read a repository.
fn probe_dir() -> std::path::PathBuf {
    std::env::temp_dir()
}

fn run_probe(path: &str, id: &str, args: &[&str]) -> Result<(bool, String), String> {
    let mut cmd = Command::new(path);
    cmd.args(args);
    cmd.current_dir(probe_dir());
    // A component probe is a status line, not a command's error.
    let run = process::run_bounded_capped(cmd, id, PROBE_TIMEOUT, None, PROBE_CAP)
        .and_then(|run| run.require_complete(id))
        .map_err(CommandError::into_message)?;
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let combined = if stdout.trim().is_empty() {
        stderr
    } else {
        stdout
    };
    Ok((run.success, combined))
}

/// Resolve one component's path without running it.
fn locate(spec: &Spec<'_>) -> Option<String> {
    if spec.id == "dcgrep" {
        return crate::engine::dcgrep::locate_binary_for_inventory();
    }
    if let Some(tool) = spec.managed {
        // Managed tools honour the explicit override and the saved config, so
        // reporting a PATH copy while the app runs a configured one elsewhere
        // would be a lie about which binary answers.
        return super::resolve_status(tool).path;
    }
    let host_choice = spec
        .host_env
        .and_then(std::env::var_os)
        .filter(|choice| !choice.is_empty());
    host_located(spec.id, host_choice.as_deref())
}

/// Where the Manvi host finds `id`: the path its override variable names, as
/// given, or a bare name there or `id` itself looked up through the shared
/// read-only companion resolver (`WAYLODE_BIN_DIR` -> `current_exe().parent()`
/// -> `app_bin_dir_path()` -> `PATH` + GUI fallbacks).
fn host_located(id: &str, host_choice: Option<&std::ffi::OsStr>) -> Option<String> {
    match host_choice {
        Some(choice) if std::path::Path::new(choice).components().count() > 1 => {
            Some(choice.to_string_lossy().into_owned())
        }
        Some(choice) => {
            super::companion::resolve_passive_or_path(&choice.to_string_lossy()).map(|r| r.path)
        }
        None => super::companion::resolve_passive_or_path(id).map(|r| r.path),
    }
}

/// Cached verification entry for `verified_store_binary()`, keyed by resolved
/// path and validated against the file's `(mtime, len)` metadata tuple.
#[derive(Debug, Clone)]
struct VerifiedStoreCacheEntry {
    modified: SystemTime,
    len: u64,
    verified_path: String,
}

const MAX_VERIFIED_STORE_CACHE_ENTRIES: usize = 32;

static VERIFIED_STORE_CACHE: LazyLock<Mutex<HashMap<String, VerifiedStoreCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Clears the in-process `verified_store_binary()` stat-keyed cache.
///
/// Exposed for tests and benchmarks that measure cold vs warm verification.
pub fn clear_verified_store_binary_cache() {
    if let Ok(mut cache) = VERIFIED_STORE_CACHE.lock() {
        cache.clear();
    }
}

/// Uncached `dcstore` verification: resolves and probes the binary every call.
///
/// Exposed for interleaved A/B benchmarks comparing against [`verified_store_binary`].
pub fn verified_store_binary_uncached() -> Option<String> {
    let spec = catalogue().into_iter().find(|spec| spec.id == "dcstore")?;
    let status = probe(&spec);
    if status.installed {
        status.path
    } else {
        None
    }
}

/// The `dcstore` the Manvi host should open the profile workbench through:
/// located as the host would find it, and probed as the inventory probes it —
/// its identity, and that it opens the workbench schema GitPulse's vendored
/// store opens. `None` when no such binary is installed.
///
/// Successful verifications are cached in-process keyed by
/// `(resolved_path, file_mtime, file_len)`. Any change to the resolved path,
/// modification time, or byte length — or a `stat` failure — re-runs the probe
/// and preserves fail-closed behaviour.
pub fn verified_store_binary() -> Option<String> {
    let spec = catalogue().into_iter().find(|spec| spec.id == "dcstore")?;
    let located_path = locate(&spec)?;

    let stat_key = std::fs::metadata(&located_path)
        .ok()
        .and_then(|meta| meta.modified().ok().map(|modified| (modified, meta.len())));

    if let Some((modified, len)) = stat_key {
        if let Ok(cache) = VERIFIED_STORE_CACHE.lock() {
            if let Some(entry) = cache.get(&located_path) {
                if entry.modified == modified && entry.len == len {
                    return Some(entry.verified_path.clone());
                }
            }
        }
    } else if let Ok(mut cache) = VERIFIED_STORE_CACHE.lock() {
        // `stat` failed: drop any stale entry for this path and fall through
        // to the live probe (which will fail closed).
        cache.remove(&located_path);
    }

    let status = probe_located(&spec, Some(located_path.clone()));
    if status.installed {
        if let Some(verified_path) = status.path {
            if let Some((modified, len)) = stat_key {
                if let Ok(mut cache) = VERIFIED_STORE_CACHE.lock() {
                    if cache.len() >= MAX_VERIFIED_STORE_CACHE_ENTRIES
                        && !cache.contains_key(&located_path)
                    {
                        cache.clear();
                    }
                    cache.insert(
                        located_path,
                        VerifiedStoreCacheEntry {
                            modified,
                            len,
                            verified_path: verified_path.clone(),
                        },
                    );
                }
            }
            return Some(verified_path);
        }
    } else if let Ok(mut cache) = VERIFIED_STORE_CACHE.lock() {
        cache.remove(&located_path);
    }
    None
}

fn probe(spec: &Spec<'_>) -> ComponentStatus {
    let located = locate(spec);
    probe_located(spec, located)
}

/// Matches the identity reported in a component's JSON response against the expected tool id.
fn matches_component_identity(reported: &str, expected_id: &str) -> bool {
    let rep = reported.trim().to_ascii_lowercase();
    let exp = expected_id.trim().to_ascii_lowercase();
    if rep == exp {
        return true;
    }
    if rep.replace(['-', '_'], "") == exp.replace(['-', '_'], "") {
        return true;
    }
    match exp.as_str() {
        "devcouncil" => rep == "host" || rep == "go-host",
        "devmap" => rep == "devmap-cli",
        _ => false,
    }
}

enum JsonProbeOutcome {
    Reported { version: String },
    NotExposed { detail: String },
    IdentityMismatch { reported: String },
    Malformed { detail: String },
}

fn evaluate_json_response(value: &serde_json::Value, spec_id: &str) -> JsonProbeOutcome {
    let Some(obj) = value.as_object() else {
        return JsonProbeOutcome::Malformed {
            detail: "response was not a JSON object".into(),
        };
    };

    let identity_keys = ["id", "component", "store", "verifier", "searcher"];
    let mut found_identities = Vec::new();
    for key in identity_keys {
        if let Some(val) = obj.get(key).and_then(serde_json::Value::as_str) {
            found_identities.push(val);
        }
    }

    if !found_identities.is_empty() {
        let any_match = found_identities
            .iter()
            .any(|id| matches_component_identity(id, spec_id));
        if !any_match {
            return JsonProbeOutcome::IdentityMismatch {
                reported: found_identities[0].to_string(),
            };
        }
    }

    if let Some(version) = obj.get("version").and_then(serde_json::Value::as_str) {
        let trimmed = version.trim();
        if !trimmed.is_empty() {
            return JsonProbeOutcome::Reported {
                version: trimmed.to_string(),
            };
        }
    }

    JsonProbeOutcome::NotExposed {
        detail: "this component exposes no version flag".into(),
    }
}

/// What running a component told us: whether it exited zero, and the text a
/// reader should interpret — or why it could not be run at all.
type ProbeAnswer = Result<(bool, String), String>;

/// The probe itself, with lookup already done.
///
/// Split out so a test can drive a real executable at a known path: passing a
/// path through `Spec::id` instead would make every fixture resolve to "not
/// found", and a test asserting "not installed" would pass without ever
/// running the binary it claims to reject.
fn probe_located(spec: &Spec<'_>, located: Option<String>) -> ComponentStatus {
    // A component the compatibility verifier manages must pass it first: the
    // in-process check against the digest-pinned shared manifest, and
    // `DC_COMPAT_BINARY` too when it is set. Passing it is necessary, not
    // sufficient: the identity and schema-contract probe below still runs, so
    // a companion is accepted only when both accept it.
    if let (true, Some(path)) = (
        super::compat::is_managed_by_compat(spec.id),
        located.as_deref(),
    ) {
        let refused = |version: VersionReading, reason: String| ComponentStatus {
            id: spec.id.to_string(),
            label: spec.label.to_string(),
            need: spec.need,
            purpose: spec.purpose.to_string(),
            installed: false,
            path: Some(path.to_string()),
            version,
            reason: Some(reason),
            presets: spec.presets.iter().map(|p| p.to_string()).collect(),
        };
        match super::compat::verify_binary(spec.id, path) {
            Ok(res) if res.ok => {}
            Ok(res) => {
                let version = match res.version.as_deref() {
                    Some(v) if !v.trim().is_empty() => VersionReading::Reported {
                        version: v.trim().to_string(),
                    },
                    _ => VersionReading::NotExposed {
                        detail: "version not reported".into(),
                    },
                };
                return refused(version, super::compat::format_diagnostics(&res));
            }
            Err(err) => {
                return refused(
                    VersionReading::Unavailable {
                        detail: err.clone(),
                    },
                    err,
                )
            }
        }
    }
    probe_located_with(spec, located, &mut |path, id, args| {
        run_probe(path, id, args)
    })
}

/// [`probe_located`] with the invocation injectable.
///
/// Everything below the `run` calls is a decision about an exit status and one
/// string, and the identity rules it enforces are the security-relevant part:
/// an impostor must not be reported as installed, and a legacy build that
/// cannot answer `--version` must not be reported as absent. Reaching those
/// branches through a `#!/bin/sh` stub made each of them wait on a child
/// reaching `main` inside [`PROBE_TIMEOUT`], which is a measurement of host
/// load. A fake runner also reaches answers a stub cannot give reliably — a
/// probe that timed out, output on the stream the reader does not prefer.
///
/// `crate::engine::process::run_bounded_capped` owns the other half: that a real child runs,
/// and that its status and output come back.
fn probe_located_with(
    spec: &Spec<'_>,
    located: Option<String>,
    run: &mut dyn FnMut(&str, &str, &[&str]) -> ProbeAnswer,
) -> ComponentStatus {
    let base = |installed: bool,
                path: Option<String>,
                version: VersionReading,
                reason: Option<String>| ComponentStatus {
        id: spec.id.to_string(),
        label: spec.label.to_string(),
        need: spec.need,
        purpose: spec.purpose.to_string(),
        installed,
        path,
        version,
        reason,
        presets: spec.presets.iter().map(|p| p.to_string()).collect(),
    };

    let Some(path) = located else {
        return base(
            false,
            None,
            VersionReading::Unavailable {
                detail: "not found".into(),
            },
            Some(format!("`{}` is not on PATH", spec.id)),
        );
    };

    // Every JSON answer is judged the same way, whichever call produced it.
    let impostor = |reported: String| {
        base(
            false,
            Some(path.clone()),
            VersionReading::Unavailable {
                detail: format!("reported unexpected component identity {reported:?}"),
            },
            Some(format!(
                "`{}` did not answer like a DevCouncil component: reported identity {reported:?}",
                spec.id
            )),
        )
    };
    let unlike = |detail: String| {
        base(
            false,
            Some(path.clone()),
            VersionReading::Unavailable {
                detail: detail.clone(),
            },
            Some(format!(
                "`{}` did not answer like a DevCouncil component: {detail}",
                spec.id
            )),
        )
    };
    // The component answered as itself. Enforce its full schema and capability
    // contract; `answer` is `None` when it said nothing a schema could be read from.
    let accept = |version: VersionReading, answer: Option<&serde_json::Value>| {
        match validate_schema_contract(spec.id, &path, spec.schema_contract, answer) {
            Ok(()) => base(true, Some(path.clone()), version, None),
            Err(reason) => base(false, Some(path.clone()), version, Some(reason)),
        }
    };
    let judge = |value: &serde_json::Value| match evaluate_json_response(value, spec.id) {
        JsonProbeOutcome::Reported { version } => {
            accept(VersionReading::Reported { version }, Some(value))
        }
        JsonProbeOutcome::NotExposed { detail } => {
            accept(VersionReading::NotExposed { detail }, Some(value))
        }
        JsonProbeOutcome::IdentityMismatch { reported } => impostor(reported),
        JsonProbeOutcome::Malformed { detail } => unlike(detail),
    };
    let json_object = |text: &str| {
        serde_json::from_str::<serde_json::Value>(text.trim())
            .ok()
            .filter(serde_json::Value::is_object)
    };

    match spec.probe {
        Probe::VersionFlag | Probe::VersionWithFallback(_) => {
            let fallback_args = match spec.probe {
                Probe::VersionWithFallback(args) => Some(args),
                _ => None,
            };
            let asked = run(&path, spec.id, &["--version"]);
            // A refused or failed `--version` on an older release: its
            // read-only handshake, when it has one, is the evidence instead.
            let mut fallback = || {
                fallback_args
                    .and_then(|args| run(&path, spec.id, args).ok())
                    .and_then(|(_, text)| json_object(&text))
            };

            match asked {
                Ok((true, text)) => {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(text.trim()) {
                        judge(&value)
                    } else {
                        let reading = match super::version_line(&text, spec.id) {
                            Some(version) => VersionReading::Reported { version },
                            None => VersionReading::NotExposed {
                                detail: "`--version` printed nothing this reader recognized".into(),
                            },
                        };
                        accept(reading, None)
                    }
                }
                Ok((false, text)) => {
                    if let Some(value) = json_object(&text) {
                        return judge(&value);
                    }
                    if let Some(value) = fallback() {
                        return judge(&value);
                    }
                    let detail = text.trim().chars().take(200).collect::<String>();
                    base(
                        false,
                        Some(path.clone()),
                        VersionReading::Unavailable {
                            detail: detail.clone(),
                        },
                        Some(format!("`{} --version` failed: {detail}", spec.id)),
                    )
                }
                Err(detail) => {
                    if let Some(value) = fallback() {
                        return judge(&value);
                    }
                    base(
                        false,
                        Some(path.clone()),
                        VersionReading::Unavailable {
                            detail: detail.clone(),
                        },
                        Some(format!("could not run `{}`: {detail}", spec.id)),
                    )
                }
            }
        }
        // These exit 0 with a JSON object whether or not the request itself
        // succeeded, so the object — not the exit status — is the evidence
        // that the binary is the component it is named after.
        Probe::JsonHandshake(args) => match run(&path, spec.id, args) {
            Ok((_, text)) => match json_object(&text) {
                Some(value) => judge(&value),
                None => unlike(text.trim().chars().take(200).collect::<String>()),
            },
            Err(detail) => base(
                false,
                Some(path.clone()),
                VersionReading::Unavailable {
                    detail: detail.clone(),
                },
                Some(format!("could not run `{}`: {detail}", spec.id)),
            ),
        },
    }
}

fn validate_schema_contract(
    spec_id: &str,
    path: &str,
    contract: SchemaContract,
    answer: Option<&serde_json::Value>,
) -> Result<(), String> {
    match contract {
        SchemaContract::None => Ok(()),
        SchemaContract::DcStore {
            schema_version: required_store,
            workbench_schema: required_wb,
        } => {
            let reported_wb = answer
                .and_then(|v| v.get("workbench_schema"))
                .and_then(serde_json::Value::as_i64);
            let reported_store = answer
                .and_then(|v| v.get("schema_version"))
                .and_then(serde_json::Value::as_i64);

            match reported_wb {
                Some(wb) if wb == required_wb => {}
                Some(wb) if wb < required_wb => {
                    return Err(format!(
                        "`{path}` opens workbench schema {wb} (schema_version={reported_store:?}), and Waylode's task board requires workbench schema {required_wb} and schema_version {required_store}. Manvi runs this `{spec_id}` against the board and it refuses the profile: update it to one that opens schema {required_wb}."
                    ));
                }
                Some(wb) => {
                    return Err(format!(
                        "`{path}` opens workbench schema {wb} (schema_version={reported_store:?}), newer than Waylode's task board (schema {required_wb}, schema_version {required_store}); Manvi running it would migrate the profile past what Waylode reads. Install a `{spec_id}` that opens schema {required_wb}, or update Waylode."
                    ));
                }
                None => {
                    return Err(format!(
                        "`{path}` does not report the workbench schema it opens (`workbench_schema` in `{spec_id} --version`), so it predates the check for schema {required_wb} (and schema_version {required_store}), which Waylode's task board needs. Manvi runs it against the board: update it."
                    ));
                }
            }

            match reported_store {
                Some(sv) if sv == required_store => Ok(()),
                Some(sv) => Err(format!(
                    "`{path}` reports store schema_version {sv} (workbench_schema={required_wb}), expected schema_version {required_store} and workbench_schema {required_wb}: update `{spec_id}` to the matching version."
                )),
                None => Err(format!(
                    "`{path}` does not report `schema_version` in `{spec_id} --version` (expected schema_version {required_store}, workbench_schema {required_wb}): update `{spec_id}`."
                )),
            }
        }
        SchemaContract::DcVerify {
            schema_version: required_schema,
            evidence_schema_version: required_evidence,
        } => {
            let Some(obj) = answer.and_then(serde_json::Value::as_object) else {
                return Err(format!(
                    "`{path}` did not return a JSON health payload (expected schema_version={required_schema}, evidence_schema_versions containing {required_evidence}): update `{spec_id}`."
                ));
            };
            let ok = obj.get("ok").and_then(serde_json::Value::as_bool) == Some(true);
            let reported_schema = obj
                .get("schema_version")
                .and_then(serde_json::Value::as_i64);
            let reported_evidence: Vec<i64> = obj
                .get("evidence_schema_versions")
                .and_then(serde_json::Value::as_array)
                .map(|arr| arr.iter().filter_map(serde_json::Value::as_i64).collect())
                .unwrap_or_default();
            let has_evidence = reported_evidence.contains(&required_evidence);
            if ok && reported_schema == Some(required_schema) && has_evidence {
                Ok(())
            } else {
                Err(format!(
                    "`{path}` failed verifier schema handshake (ok={ok}, schema_version={reported_schema:?}, evidence_schema_versions={reported_evidence:?}; expected ok=true, schema_version={required_schema}, evidence_schema_versions containing {required_evidence}): update `{spec_id}`."
                ))
            }
        }
        SchemaContract::DcGrep {
            schema_version: required_schema,
        } => {
            let Some(obj) = answer.and_then(serde_json::Value::as_object) else {
                return Err(format!(
                    "`{path}` did not return a JSON health payload (expected schema_version={required_schema} and required capabilities): update `{spec_id}`."
                ));
            };
            let ok = obj.get("ok").and_then(serde_json::Value::as_bool) == Some(true);
            let reported_schema = obj
                .get("schema_version")
                .and_then(serde_json::Value::as_i64);
            let caps = obj
                .get("capabilities")
                .and_then(serde_json::Value::as_object);
            let missing_caps: Vec<&str> = REQUIRED_DCGREP_CAPABILITIES
                .iter()
                .copied()
                .filter(|flag| {
                    caps.and_then(|c| c.get(*flag))
                        .and_then(serde_json::Value::as_bool)
                        != Some(true)
                })
                .collect();
            if ok && reported_schema == Some(required_schema) && missing_caps.is_empty() {
                Ok(())
            } else {
                Err(format!(
                    "`{path}` failed searcher schema/capability handshake (ok={ok}, schema_version={reported_schema:?}, missing_capabilities={missing_caps:?}; expected ok=true, schema_version={required_schema} with all required capabilities): update `{spec_id}`."
                ))
            }
        }
        SchemaContract::DevCouncil {
            protocol_version: required_protocol,
        } => {
            let Some(obj) = answer.and_then(serde_json::Value::as_object) else {
                return Err(format!(
                    "`{path}` did not return a JSON version payload (expected protocol_version={required_protocol}): update `{spec_id}`."
                ));
            };
            let ok = obj.get("ok").and_then(serde_json::Value::as_bool) == Some(true);
            let reported_protocol = obj
                .get("protocol_version")
                .and_then(serde_json::Value::as_i64);
            if ok && reported_protocol == Some(required_protocol) {
                Ok(())
            } else {
                Err(format!(
                    "`{path}` failed host protocol handshake (ok={ok}, protocol_version={reported_protocol:?}; expected ok=true, protocol_version={required_protocol}): update `{spec_id}`."
                ))
            }
        }
    }
}

/// Probe every DevCouncil component and measure the install presets against
/// the result.
pub fn suite_status() -> SuiteStatus {
    crate::tool_capability::invalidate_all();
    let specs = catalogue();
    let components: Vec<ComponentStatus> = specs.iter().map(probe).collect();

    let mut preset_ids: Vec<String> = Vec::new();
    for component in &components {
        for preset in &component.presets {
            if !preset_ids.contains(preset) {
                preset_ids.push(preset.clone());
            }
        }
    }
    let presets = preset_ids
        .into_iter()
        .map(|id| {
            let members: Vec<&ComponentStatus> = components
                .iter()
                .filter(|c| c.presets.contains(&id))
                .collect();
            PresetStatus {
                id,
                present: members.iter().filter(|c| c.installed).count(),
                total: members.len(),
                missing: members
                    .iter()
                    .filter(|c| !c.installed)
                    .map(|c| c.id.clone())
                    .collect(),
            }
        })
        .collect();

    let complete = components
        .iter()
        .all(|component| component.installed || matches!(component.need, ComponentNeed::Optional));

    SuiteStatus {
        components,
        presets,
        complete,
    }
}

/// The component inventory together with the installation warnings `devmap
/// doctor` measures.
///
/// Two independent axes, deliberately not merged: the inventory answers "is it
/// here", doctor answers "is the one that is here the one that answers". A
/// complete inventory with a binary-skew warning is a real and common state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuiteReport {
    /// The inventory. Nested rather than flattened: the two axes are
    /// independent, and a flattened envelope is not comparable field-for-field
    /// by the IPC type contract.
    pub suite: SuiteStatus,
    /// Absent when there was no trusted repository to run the probe in — which
    /// is not the same as a probe that ran and found nothing wrong.
    pub doctor: Option<crate::devmap::DoctorReport>,
    /// Why `doctor` is absent, when it is.
    pub doctor_reason: Option<String>,
    /// Flattened warnings, most consequential first. Empty when `doctor` ran
    /// and found none; never populated when it did not run.
    pub warnings: Vec<String>,
}

/// Probe the suite, and ask `devmap doctor` in `repo_path` when one is given.
pub fn suite_report(repo_path: Option<&str>) -> SuiteReport {
    let suite = suite_status();
    let Some(repo) = repo_path.map(str::trim).filter(|path| !path.is_empty()) else {
        return SuiteReport {
            suite,
            doctor: None,
            doctor_reason: Some(
                "no repository is open, so installation health was not checked".into(),
            ),
            warnings: Vec::new(),
        };
    };
    let report = crate::devmap::doctor(repo);
    if !report.available {
        let reason = report
            .reason
            .clone()
            .unwrap_or_else(|| "devmap doctor did not answer".into());
        return SuiteReport {
            suite,
            doctor: Some(report),
            doctor_reason: Some(reason),
            warnings: Vec::new(),
        };
    }
    let warnings = report.warnings();
    SuiteReport {
        suite,
        doctor: Some(report),
        doctor_reason: None,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_component_belongs_to_at_least_one_preset() {
        // A component the wizard cannot install is one a user can only be told
        // about, never given.
        for spec in catalogue() {
            assert!(
                !spec.presets.is_empty(),
                "{} is probed but no preset installs it",
                spec.id
            );
        }
    }

    #[test]
    fn the_catalogue_matches_the_presets_the_wizard_offers() {
        // `devcouncilInstall.ts` is the other half of this contract: a preset
        // named here that it does not offer is a status for an install path
        // that does not exist.
        let offered = ["devmap", "analysis", "all"];
        for spec in catalogue() {
            for preset in spec.presets {
                assert!(
                    offered.contains(preset),
                    "{} names preset `{preset}`, which the wizard does not offer",
                    spec.id
                );
            }
        }
    }

    /// `manvi --version` prints its name on the first line and its version on
    /// the second. A reader that accepted either match reported the version as
    /// the literal string `manvi` — a probe that looks like it worked.
    #[test]
    fn a_version_block_is_read_past_its_banner() {
        let manvi = "manvi\n  version    v0.0.5 (-ldflags)\n  revision   b845e0b (modified)\n";
        assert_eq!(
            super::super::version_line(manvi, "manvi").as_deref(),
            Some("version v0.0.5 (-ldflags)")
        );
        // A single-line banner with no `version` word still reads correctly.
        assert_eq!(
            super::super::version_line("devmap 0.2.1 (store schema 20)\n", "devmap").as_deref(),
            Some("devmap 0.2.1 (store schema 20)")
        );
        // Nothing recognizable is None, never a fabricated string.
        assert_eq!(super::super::version_line("segfault\n", "devmap"), None);
        assert_eq!(super::super::version_line("", "devmap"), None);
    }

    #[test]
    fn component_ids_are_unique() {
        let mut ids: Vec<&str> = catalogue().iter().map(|spec| spec.id).collect();
        ids.sort_unstable();
        let before = ids.len();
        ids.dedup();
        assert_eq!(before, ids.len(), "duplicate component id");
    }

    #[test]
    fn a_missing_component_is_reported_missing_not_versionless() {
        let spec = Spec {
            id: "gitpulse-component-that-does-not-exist",
            label: "absent",
            need: ComponentNeed::Optional,
            purpose: "test",
            probe: Probe::VersionFlag,
            presets: &["all"],
            managed: None,
            host_env: None,
            schema_contract: SchemaContract::None,
        };
        let status = probe(&spec);
        assert!(!status.installed);
        assert!(status.path.is_none());
        assert!(matches!(status.version, VersionReading::Unavailable { .. }));
        assert!(status.reason.is_some(), "a missing tool must say so");
    }

    /// One component at a known path, answering `run` with canned output.
    ///
    /// The binary these tests used to write and `chmod` proved nothing the
    /// canned answer does not: every branch below `run` reads an exit status
    /// and one string. What the stub added was a wait on the host getting a
    /// `#!/bin/sh` child to `main` inside [`PROBE_TIMEOUT`] — five seconds that
    /// measure machine load, and that a busy machine loses, reporting an
    /// installed component as absent. `crate::engine::process::run_bounded_capped`'s own tests
    /// own the half that needs a real child.
    fn probed(
        id: &'static str,
        probe: Probe,
        run: &mut dyn FnMut(&str, &str, &[&str]) -> ProbeAnswer,
    ) -> ComponentStatus {
        probe_located_with(
            &Spec {
                id,
                label: id,
                need: ComponentNeed::HostResolved,
                purpose: "test",
                probe,
                presets: &["analysis"],
                managed: None,
                host_env: None,
                schema_contract: SchemaContract::None,
            },
            Some(format!("/nowhere/{id}")),
            run,
        )
    }

    /// The distinction this module exists to keep: a component that runs but
    /// cannot report a version is installed, and must not be shown the same as
    /// one that is absent.
    #[test]
    fn a_component_without_a_version_flag_is_still_installed() {
        let mut asked = Vec::new();
        let status = probed(
            "fake-dcstore",
            Probe::JsonHandshake(&[]),
            &mut |_, _, args| {
                asked.push(args.join(" "));
                Ok((
                    false,
                    "{\"ok\":false,\"error\":\"--db is required\"}\n".into(),
                ))
            },
        );
        assert_eq!(
            asked,
            vec![String::new()],
            "the handshake probe must run the component with its own arguments and nothing else"
        );
        assert!(status.installed, "{status:?}");
        assert!(
            matches!(status.version, VersionReading::NotExposed { .. }),
            "{:?}",
            status.version
        );
        assert!(status.reason.is_none());
    }

    /// A probe that could not run at all is the one case that must never read
    /// as an answer — not as a versionless install, and not as an impostor.
    #[test]
    fn a_probe_that_could_not_run_reports_why_and_claims_nothing() {
        let status = probed(
            "dcstore",
            Probe::VersionWithFallback(&[]),
            &mut |_, _, _| Err("dcstore timed out after 5s".into()),
        );
        assert!(
            !status.installed,
            "a component that never answered is not installed: {status:?}"
        );
        assert!(
            status
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("timed out"),
            "the reason must carry what went wrong: {:?}",
            status.reason
        );
        assert!(
            status.path.is_some(),
            "the path it tried is still worth reporting"
        );
    }

    /// A file with the right name that does not behave like the component is
    /// not the component.
    #[test]
    #[cfg(unix)]
    fn an_impostor_binary_is_not_reported_as_installed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("tempdir");
        let bin = dir.path().join("not-really-dcgrep");
        std::fs::write(&bin, "#!/bin/sh\necho 'command not found'\n").expect("write");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let status = probe_located(
            &Spec {
                id: "not-really-dcgrep",
                label: "fake",
                need: ComponentNeed::HostResolved,
                purpose: "test",
                probe: Probe::JsonHandshake(&["health"]),
                presets: &["analysis"],
                managed: None,
                host_env: None,
                schema_contract: SchemaContract::None,
            },
            Some(bin.to_string_lossy().into_owned()),
        );
        assert!(status.path.is_some(), "the fixture must actually have run");
        assert!(!status.installed, "{status:?}");
        assert!(status.reason.is_some());
    }

    /// When a component returns the universal JSON payload with matching identity
    /// and version, its version is reported directly as the clean version number.
    #[test]
    fn universal_version_and_id_are_reported_for_analysis_components() {
        let cases = [
            ("dcstore", "{\"ok\":true,\"id\":\"dcstore\",\"component\":\"dc-store\",\"version\":\"0.2.3\"}\n"),
            ("dcverify", "{\"ok\":true,\"id\":\"dcverify\",\"component\":\"dc-verify\",\"version\":\"0.2.3\"}\n"),
            ("dcgrep", "{\"ok\":true,\"id\":\"dcgrep\",\"component\":\"dc-grep\",\"version\":\"0.2.3\"}\n"),
        ];

        for (id, payload) in cases {
            let status = probed(id, Probe::VersionWithFallback(&[]), &mut |_, _, args| {
                assert_eq!(args, ["--version"], "the version probe asks for --version");
                Ok((true, payload.to_string()))
            });
            assert!(
                status.installed,
                "expected {id} to be installed: {status:?}"
            );
            assert_eq!(
                status.version,
                VersionReading::Reported {
                    version: "0.2.3".into()
                },
                "expected clean universal version number for {id}"
            );
            assert!(status.reason.is_none());
        }
    }

    /// An impostor binary returning JSON with an unexpected id is rejected.
    #[test]
    fn an_impostor_with_wrong_id_is_rejected_as_unavailable() {
        let status = probed(
            "dcstore",
            Probe::VersionWithFallback(&[]),
            &mut |_, _, _| {
                Ok((
                true,
                "{\"ok\":true,\"id\":\"rogue_tool\",\"component\":\"rogue\",\"version\":\"1.0.0\"}\n"
                    .into(),
            ))
            },
        );

        assert!(
            !status.installed,
            "impostor must not be reported as installed: {status:?}"
        );
        assert!(
            matches!(status.version, VersionReading::Unavailable { .. }),
            "expected unavailable version reading: {:?}",
            status.version
        );
        assert!(
            status
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("reported identity"),
            "expected reason to mention reported identity mismatch: {:?}",
            status.reason
        );
    }

    /// When `--version` fails on an older binary, fallback handshake executes and
    /// reports `NotExposed` instead of failing if the handshake succeeds.
    #[test]
    fn legacy_binary_falling_back_to_handshake_reports_not_exposed() {
        let mut asked = Vec::new();
        let status = probed(
            "dcstore",
            Probe::VersionWithFallback(&[]),
            &mut |_, _, args| {
                asked.push(args.join(" "));
                if args == ["--version"] {
                    return Ok((false, "unknown flag --version\n".into()));
                }
                Ok((
                    false,
                    "{\"ok\":false,\"error\":\"--db is required\"}\n".into(),
                ))
            },
        );

        assert_eq!(
            asked,
            vec!["--version".to_string(), String::new()],
            "a refused --version must be followed by the fallback handshake, in that order"
        );
        assert!(
            status.installed,
            "legacy binary must still be detected as installed: {status:?}"
        );
        assert!(
            matches!(status.version, VersionReading::NotExposed { .. }),
            "expected NotExposed version reading for legacy binary: {:?}",
            status.version
        );
        assert!(status.reason.is_none());
    }

    /// The host's override names the binary it runs, so it is the one
    /// probed: a path as given, a bare name looked up.
    #[test]
    fn a_host_override_is_the_binary_located() {
        assert_eq!(
            host_located("dcstore", Some(std::ffi::OsStr::new("/opt/dc/bin/dcstore"))).as_deref(),
            Some("/opt/dc/bin/dcstore")
        );
        assert_eq!(
            host_located(
                "dcstore",
                Some(std::ffi::OsStr::new("gitpulse-no-such-store-binary"))
            ),
            None,
            "a bare name the host cannot find either is not installed"
        );
        let store = catalogue()
            .into_iter()
            .find(|spec| spec.id == "dcstore")
            .unwrap();
        assert_eq!(store.host_env, Some("MANVI_STORE_BINARY"));
    }

    /// The catalogue's own spec for `id`, probed at a known path with canned
    /// answers: what the inventory says about the real component.
    fn probed_as_catalogued(
        id: &str,
        run: &mut dyn FnMut(&str, &str, &[&str]) -> ProbeAnswer,
    ) -> ComponentStatus {
        let spec = catalogue()
            .into_iter()
            .find(|spec| spec.id == id)
            .expect("catalogued");
        probe_located_with(&spec, Some(format!("/stale/bin/{id}")), run)
    }

    fn dcstore_answering(payload: &str) -> ComponentStatus {
        probed_as_catalogued("dcstore", &mut |_, _, args| {
            assert_eq!(args, ["--version"]);
            Ok((true, payload.to_string()))
        })
    }

    /// A `dcstore` that opens both the vendored store schema (`schema_version`)
    /// and workbench schema (`workbench_schema`) is installed, with its version.
    #[test]
    fn a_dcstore_reporting_the_vendored_workbench_schema_is_installed() {
        let status = dcstore_answering(&format!(
            "{{\"ok\":true,\"id\":\"dcstore\",\"component\":\"dc-store\",\"version\":\"0.2.4\",\"schema_version\":{},\"workbench_schema\":{}}}\n",
            EXPECTED_DCSTORE_SCHEMA_VERSION,
            crate::workbench::WORKBENCH_SCHEMA
        ));
        assert!(status.installed, "{status:?}");
        assert_eq!(
            status.version,
            VersionReading::Reported {
                version: "0.2.4".into()
            }
        );
        assert!(status.reason.is_none(), "{status:?}");
    }

    /// A `dcstore` presenting a mixed schema (matching `workbench_schema` but
    /// stale or missing `schema_version`) must be refused.
    #[test]
    fn a_dcstore_with_stale_or_missing_store_schema_version_is_rejected() {
        let wb = crate::workbench::WORKBENCH_SCHEMA;
        let sv = EXPECTED_DCSTORE_SCHEMA_VERSION;
        for payload in [
            format!("{{\"ok\":true,\"id\":\"dcstore\",\"component\":\"dc-store\",\"version\":\"0.2.4\",\"workbench_schema\":{wb}}}\n"),
            format!("{{\"ok\":true,\"id\":\"dcstore\",\"component\":\"dc-store\",\"version\":\"0.2.4\",\"schema_version\":{},\"workbench_schema\":{wb}}}\n", sv - 1),
            format!("{{\"ok\":true,\"id\":\"dcstore\",\"component\":\"dc-store\",\"version\":\"0.2.4\",\"schema_version\":{},\"workbench_schema\":{wb}}}\n", sv + 1),
        ] {
            let status = dcstore_answering(&payload);
            assert!(!status.installed, "{payload}: {status:?}");
            let reason = status.reason.as_deref().unwrap_or_default();
            assert!(
                reason.contains("schema_version") && reason.contains("/stale/bin/dcstore"),
                "reason must report binary path and schema_version mismatch: {reason}"
            );
        }
    }

    /// Manvi runs whichever `dcstore` it resolves against the profile. One
    /// that does not open GitPulse's workbench schema refuses the profile (or,
    /// newer, would migrate it past what GitPulse reads), so it is not an
    /// installed dcstore: it is one that needs updating, and says which.
    #[test]
    fn a_dcstore_on_another_workbench_schema_needs_updating() {
        let required = crate::workbench::WORKBENCH_SCHEMA;
        for (payload, says) in [
            (
                "{\"ok\":true,\"id\":\"dcstore\",\"component\":\"dc-store\",\"version\":\"0.2.4\"}\n".to_string(),
                "does not report".to_string(),
            ),
            (
                format!("{{\"ok\":true,\"id\":\"dcstore\",\"component\":\"dc-store\",\"version\":\"0.2.3\",\"workbench_schema\":{}}}\n", required - 1),
                format!("workbench schema {}", required - 1),
            ),
            (
                format!("{{\"ok\":true,\"id\":\"dcstore\",\"component\":\"dc-store\",\"version\":\"0.3.0\",\"workbench_schema\":{}}}\n", required + 1),
                format!("workbench schema {}", required + 1),
            ),
            (
                format!("{{\"ok\":true,\"id\":\"dcstore\",\"component\":\"dc-store\",\"version\":\"0.2.4\",\"workbench_schema\":\"{required}\"}}\n"),
                "does not report".to_string(),
            ),
        ] {
            let status = dcstore_answering(&payload);
            assert!(!status.installed, "{payload}: {status:?}");
            let reason = status.reason.as_deref().unwrap_or_default();
            assert!(reason.contains(&says), "{payload}: {reason}");
            assert!(
                reason.contains(&format!("schema {required}")) && reason.contains("update"),
                "the reason names what Waylode needs and what to do: {reason}"
            );
            assert!(
                reason.contains("/stale/bin/dcstore"),
                "the reason names the binary Manvi would run: {reason}"
            );
            assert_eq!(status.path.as_deref(), Some("/stale/bin/dcstore"));
        }
    }

    /// A `dcstore` too old to answer `--version` is older still: it cannot
    /// say which workbench schema it opens, so it is not accepted either.
    #[test]
    fn a_dcstore_that_cannot_report_its_workbench_schema_needs_updating() {
        let status = probed_as_catalogued("dcstore", &mut |_, _, args| {
            if args == ["--version"] {
                return Ok((false, "unknown flag --version\n".into()));
            }
            Ok((
                false,
                "{\"ok\":false,\"error\":\"--db is required\"}\n".into(),
            ))
        });
        assert!(!status.installed, "{status:?}");
        assert!(
            status
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("does not report"),
            "{status:?}"
        );
        // A plain-text version line names no schema either.
        let status = probed_as_catalogued("dcstore", &mut |_, _, _| {
            Ok((true, "dcstore 0.2.1\n".into()))
        });
        assert!(!status.installed, "{status:?}");
    }

    /// `dcverify`, `dcgrep`, and `devcouncil` all enforce their full schema,
    /// capability, and protocol contracts — rejecting stale, partial, or
    /// mixed-schema payloads.
    #[test]
    fn dcverify_dcgrep_and_devcouncil_enforce_full_schema_handshakes() {
        // dcverify: valid health passes
        let ok_verify = probed_as_catalogued("dcverify", &mut |_, _, args| {
            assert_eq!(args, ["health"]);
            Ok((
                true,
                format!(
                    "{{\"ok\":true,\"id\":\"dcverify\",\"component\":\"dc-verify\",\"verifier\":\"dc-verify\",\"version\":\"0.2.5\",\"schema_version\":{},\"evidence_schema_versions\":[{}]}}\n",
                    EXPECTED_DCVERIFY_SCHEMA_VERSION,
                    EXPECTED_DCVERIFY_EVIDENCE_SCHEMA_VERSION
                ),
            ))
        });
        assert!(ok_verify.installed, "{ok_verify:?}");

        // dcverify: stale schema_version or missing/mismatched evidence_schema_versions fails
        for bad in [
            "{\"ok\":true,\"id\":\"dcverify\",\"version\":\"0.2.4\"}\n".to_string(),
            format!(
                "{{\"ok\":true,\"id\":\"dcverify\",\"version\":\"0.2.4\",\"schema_version\":{},\"evidence_schema_versions\":[{}]}}\n",
                EXPECTED_DCVERIFY_SCHEMA_VERSION - 1,
                EXPECTED_DCVERIFY_EVIDENCE_SCHEMA_VERSION
            ),
            format!(
                "{{\"ok\":true,\"id\":\"dcverify\",\"version\":\"0.2.4\",\"schema_version\":{},\"evidence_schema_versions\":[99]}}\n",
                EXPECTED_DCVERIFY_SCHEMA_VERSION
            ),
            format!(
                "{{\"ok\":true,\"id\":\"dcverify\",\"version\":\"0.2.4\",\"schema_version\":{}}}\n",
                EXPECTED_DCVERIFY_SCHEMA_VERSION
            ),
        ] {
            let status = probed_as_catalogued("dcverify", &mut |_, _, _| Ok((true, bad.clone())));
            assert!(!status.installed, "dcverify must reject {bad}: {status:?}");
            assert!(
                status
                    .reason
                    .as_deref()
                    .unwrap_or_default()
                    .contains("/stale/bin/dcverify"),
                "{status:?}"
            );
        }

        // dcgrep: valid health with all capabilities passes
        let full_caps: serde_json::Map<String, serde_json::Value> = REQUIRED_DCGREP_CAPABILITIES
            .iter()
            .map(|k| ((*k).to_string(), serde_json::Value::Bool(true)))
            .collect();
        let ok_grep_payload = serde_json::json!({
            "ok": true,
            "id": "dcgrep",
            "component": "dc-grep",
            "searcher": "dc-grep",
            "version": "0.2.5",
            "schema_version": EXPECTED_DCGREP_SCHEMA_VERSION,
            "capabilities": full_caps,
        })
        .to_string();
        let ok_grep = probed_as_catalogued("dcgrep", &mut |_, _, args| {
            assert_eq!(args, ["health"]);
            Ok((true, ok_grep_payload.clone()))
        });
        assert!(ok_grep.installed, "{ok_grep:?}");

        // dcgrep: missing capabilities or stale schema_version fails
        let mut missing_one_cap = serde_json::Map::new();
        for (idx, k) in REQUIRED_DCGREP_CAPABILITIES.iter().enumerate() {
            missing_one_cap.insert((*k).to_string(), serde_json::Value::Bool(idx != 0));
        }
        for bad in [
            "{\"ok\":true,\"id\":\"dcgrep\",\"version\":\"0.2.4\"}\n".to_string(),
            serde_json::json!({
                "ok": true,
                "id": "dcgrep",
                "version": "0.2.5",
                "schema_version": EXPECTED_DCGREP_SCHEMA_VERSION + 1,
                "capabilities": REQUIRED_DCGREP_CAPABILITIES.iter().map(|k| ((*k).to_string(), serde_json::Value::Bool(true))).collect::<serde_json::Map<_, _>>(),
            })
            .to_string(),
            serde_json::json!({
                "ok": true,
                "id": "dcgrep",
                "version": "0.2.5",
                "schema_version": EXPECTED_DCGREP_SCHEMA_VERSION,
                "capabilities": missing_one_cap,
            })
            .to_string(),
        ] {
            let status = probed_as_catalogued("dcgrep", &mut |_, _, _| Ok((true, bad.clone())));
            assert!(!status.installed, "dcgrep must reject {bad}: {status:?}");
            assert!(
                status
                    .reason
                    .as_deref()
                    .unwrap_or_default()
                    .contains("/stale/bin/dcgrep"),
                "{status:?}"
            );
        }

        // devcouncil: valid protocol_version passes, missing/wrong fails
        let ok_host = probed_as_catalogued("devcouncil", &mut |_, _, args| {
            assert_eq!(args, ["--version", "--json"]);
            Ok((
                true,
                format!(
                    "{{\"ok\":true,\"id\":\"host\",\"component\":\"devcouncil\",\"version\":\"0.2.5\",\"protocol_version\":{}}}\n",
                    EXPECTED_DEVCOUNCIL_PROTOCOL_VERSION
                ),
            ))
        });
        assert!(ok_host.installed, "{ok_host:?}");

        for bad in [
            "{\"ok\":true,\"id\":\"host\",\"component\":\"devcouncil\",\"version\":\"0.2.5\"}\n"
                .to_string(),
            format!(
                "{{\"ok\":true,\"id\":\"host\",\"component\":\"devcouncil\",\"version\":\"0.2.5\",\"protocol_version\":{}}}\n",
                EXPECTED_DEVCOUNCIL_PROTOCOL_VERSION + 1
            ),
        ] {
            let status = probed_as_catalogued("devcouncil", &mut |_, _, _| Ok((true, bad.clone())));
            assert!(!status.installed, "devcouncil must reject {bad}: {status:?}");
            assert!(
                status
                    .reason
                    .as_deref()
                    .unwrap_or_default()
                    .contains("/stale/bin/devcouncil"),
                "{status:?}"
            );
        }
    }

    /// When a sibling DevCouncil checkout is present, verify component schema
    /// constants match `DevCouncil/protocols/schema-versions/v1.json`.
    #[test]
    fn component_schema_constants_match_canonical_manifest_when_present() {
        let manifest_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../DevCouncil/protocols/schema-versions/v1.json");
        let Ok(text) = std::fs::read_to_string(&manifest_path) else {
            return;
        };
        let doc: serde_json::Value = serde_json::from_str(&text).expect("parse DevCouncil v1.json");
        assert_eq!(
            doc["dc_store"]["schema_version"].as_i64(),
            Some(EXPECTED_DCSTORE_SCHEMA_VERSION)
        );
        assert_eq!(
            doc["dc_store"]["workbench_schema"].as_i64(),
            Some(EXPECTED_DCSTORE_WORKBENCH_SCHEMA)
        );
        assert_eq!(
            doc["dc_verify"]["schema_version"].as_i64(),
            Some(EXPECTED_DCVERIFY_SCHEMA_VERSION)
        );
        assert_eq!(
            doc["dc_verify"]["evidence_schema_version"].as_i64(),
            Some(EXPECTED_DCVERIFY_EVIDENCE_SCHEMA_VERSION)
        );
        assert_eq!(
            doc["dc_grep"]["schema_version"].as_i64(),
            Some(EXPECTED_DCGREP_SCHEMA_VERSION)
        );
    }

    /// A probe that did not run must never look like a probe that found
    /// nothing. Without a repository, doctor is absent *and* says why, and the
    /// flattened warning list stays empty rather than reading as "all clear".
    #[test]
    fn an_unchecked_installation_is_not_reported_as_healthy() {
        let report = suite_report(None);
        assert!(report.doctor.is_none());
        assert!(report.doctor_reason.is_some());
        assert!(report.warnings.is_empty());

        let untrusted = tempfile::TempDir::new().expect("tempdir");
        let report = suite_report(Some(untrusted.path().to_str().expect("utf8")));
        assert!(
            report.doctor_reason.is_some(),
            "an untrusted path must not silently become a clean bill of health"
        );
        assert!(report.warnings.is_empty());
    }

    #[test]
    fn preset_counts_never_exceed_their_membership() {
        let status = suite_status();
        for preset in &status.presets {
            assert!(preset.present <= preset.total, "{preset:?}");
            assert_eq!(
                preset.total - preset.present,
                preset.missing.len(),
                "{preset:?}"
            );
        }
    }

    /// An optional component must never be what makes the suite incomplete —
    /// GitPulse does not start the Go host, so its absence is not a problem to
    /// report as one.
    #[test]
    fn optional_components_do_not_make_the_suite_incomplete() {
        let status = suite_status();
        let optional_missing = status
            .components
            .iter()
            .any(|c| !c.installed && matches!(c.need, ComponentNeed::Optional));
        let needed_missing = status
            .components
            .iter()
            .any(|c| !c.installed && !matches!(c.need, ComponentNeed::Optional));
        if optional_missing && !needed_missing {
            assert!(status.complete, "optional absence must not read as broken");
        }
    }

    /// If dcstore, dcverify, or dcgrep are installed on the host, verify that
    /// they report clean universal version numbers and validate component identity.
    #[test]
    fn host_installed_components_report_universal_version_when_present() {
        let status = suite_status();
        for id in &["dcstore", "dcverify", "dcgrep"] {
            if let Some(comp) = status.components.iter().find(|c| c.id == *id) {
                if comp.installed {
                    match &comp.version {
                        VersionReading::Reported { version } => {
                            assert!(!version.is_empty(), "version must not be empty for {id}");
                            assert!(
                                !version.contains('{'),
                                "version for {id} must be clean, not raw JSON: {version}"
                            );
                        }
                        VersionReading::NotExposed { .. } => {
                            // Valid fallback for older binaries
                        }
                        VersionReading::Unavailable { detail } => {
                            panic!("Installed component {id} should not be Unavailable: {detail}");
                        }
                    }
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn verified_store_binary_caches_by_path_mtime_len_and_fails_closed_on_replacement() {
        use crate::procguard::LockedSpawn as _;
        use std::os::unix::fs::PermissionsExt;

        // The shim is named to the whole process, and every sidecar a test
        // beside this one starts verifies it too, which adds to the count. The
        // body runs in a process that runs nothing else.
        const CHILD: &str = "GITPULSE_VERIFIED_STORE_CACHE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let (mut command, _harness) = crate::test_support::isolated_libtest_command(
                "tool_install::components::tests::verified_store_binary_caches_by_path_mtime_len_and_fails_closed_on_replacement",
            );
            // The child keeps the variables it is started with, so none may be
            // one another test has set for a moment. Only the start needs this:
            // waiting for the child would hold up every test that sets one.
            let serial = crate::test_support::env::env_serial();
            let child = command
                .env(CHILD, "1")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn_locked()
                .expect("start the isolated test process");
            drop(serial);
            let run = child
                .wait_with_output()
                .expect("run the isolated test process");
            let stdout = String::from_utf8_lossy(&run.stdout);
            assert!(
                run.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&run.stderr)
            );
            return;
        }

        let serial = crate::test_support::env::env_serial();
        clear_verified_store_binary_cache();

        let dir = tempfile::TempDir::new().expect("tempdir");
        let counter_path = dir.path().join("invocations.log");
        let shim_path = dir.path().join("dcstore");

        let valid_payload = serde_json::json!({
            "id": "dcstore",
            "version": "0.2.5",
            "schema_version": EXPECTED_DCSTORE_SCHEMA_VERSION,
            "workbench_schema": EXPECTED_DCSTORE_WORKBENCH_SCHEMA,
        })
        .to_string();

        let write_shim = |payload: &str, extra_comment: &str| {
            let script = format!(
                "#!/bin/sh\n{extra_comment}printf 'x\\n' >> \"{}\"\nprintf '%s\\n' '{}'\n",
                counter_path.display(),
                payload
            );
            std::fs::write(&shim_path, script).expect("write shim");
            let mut perms = std::fs::metadata(&shim_path).expect("meta").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&shim_path, perms).expect("chmod");
        };

        let read_count = || -> usize {
            std::fs::read_to_string(&counter_path)
                .map(|s| s.lines().count())
                .unwrap_or(0)
        };

        write_shim(&valid_payload, "");
        let shim_str = shim_path.to_str().expect("utf8").to_string();
        let _bind =
            crate::test_support::env::bind_env(&serial).set("MANVI_STORE_BINARY", &shim_str);

        // First call probes the shim: once for the in-process compatibility
        // verifier and once for the identity and schema-contract probe, which
        // must both accept it. A second call with unchanged metadata hits cache.
        assert_eq!(verified_store_binary().as_deref(), Some(shim_str.as_str()));
        assert_eq!(
            read_count(),
            2,
            "a fresh verification must run both the compatibility verifier and the contract probe"
        );
        assert_eq!(verified_store_binary().as_deref(), Some(shim_str.as_str()));
        assert_eq!(
            read_count(),
            2,
            "unchanged dcstore metadata must reuse cached verification without re-spawning"
        );

        // Mutating the binary (updating byte length / mtime) invalidates the cache.
        write_shim(&valid_payload, "# metadata updated\n");
        assert_eq!(verified_store_binary().as_deref(), Some(shim_str.as_str()));
        assert_eq!(
            read_count(),
            4,
            "updated dcstore metadata must trigger a fresh probe"
        );

        // Replacing with an incompatible schema binary must fail closed and evict cache.
        let bad_payload = serde_json::json!({
            "id": "dcstore",
            "version": "0.1.0",
            "schema_version": EXPECTED_DCSTORE_SCHEMA_VERSION,
            "workbench_schema": EXPECTED_DCSTORE_WORKBENCH_SCHEMA + 99,
        })
        .to_string();
        write_shim(&bad_payload, "# incompatible replacement\n");
        assert_eq!(
            verified_store_binary(),
            None,
            "incompatible dcstore binary must fail closed"
        );
        // The compatibility verifier refuses it, so the contract probe never runs.
        assert_eq!(read_count(), 5);

        clear_verified_store_binary_cache();
    }
}
