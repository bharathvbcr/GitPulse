//! Firebase App Hosting deployment state for the opened repository.
//!
//! Answers one question — "which commits of this repository are deployed, and
//! what happened to them?" — and answers it the way [`crate::github`] answers
//! its own: by shelling out to the CLI the user has already authenticated,
//! never by holding a credential. App Hosting's only OAuth scope is
//! `cloud-platform` (full read/write on the whole Google Cloud project), so a
//! direct REST client would have to store a credential that can delete the
//! user's data. Delegating to `firebase` keeps the property `docs/SECURITY.md`
//! publishes for GitHub true for Firebase too: GitPulse holds no token.
//!
//! ## Discovery costs nothing
//!
//! Whether a checkout deploys to Firebase is answered by two files in the
//! working tree — `.firebaserc` and `firebase.json`. That read needs no
//! network, no credential and no CLI, so [`FirebaseStatus`] is free to compute
//! on panel mount. Only the listings below reach the network.
//!
//! ## Reads here can mutate, and that is why they are gated
//!
//! `firebase apphosting:backends:list` and `apphosting:rollouts:list` both
//! declare `.before(apphosting.ensureApiEnabled)` upstream, which *enables*
//! the App Hosting API on the project when it is off. That is a change to the
//! user's Cloud project hiding inside a read, and REST would not avoid it —
//! there is no read-only scope for App Hosting. So the listing commands are
//! policy-gated like an action, and every invocation passes `--json`, which
//! upstream treats as implying non-interactive: a prompt to enable an API
//! becomes a loud error instead of a silent enablement.
//!
//! ## Nothing here reports an absence it did not verify
//!
//! Every report carries `checked` separately from its rows. A missing CLI, an
//! unauthenticated user, a disabled API and a parse failure are all reasons,
//! never an empty list — an empty rollout list means "this backend has never
//! deployed", and only a real answer may say that.

pub mod apphosting;
pub mod diagnose;

use crate::engine::git_cli::{sandbox_join_canonical, validate_repo};
use crate::engine::process::CapturedOutput;
use crate::ipc_error::CommandError;
use diagnose::{
    classify_failure, run_recorded, spawn_firebase, FirebaseAttempt, FirebaseFailure,
    FirebaseFailureKind, FirebaseSpawn,
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Bound on `firebase` stderr folded into a report. Matches the `gh` cap: a
/// chatty failure must not flood a panel or the ledger.
pub(crate) const MAX_FIREBASE_ERROR_BYTES: usize = 4 * 1024;

/// `firebase` is Node and cold-starts slowly; `gh`'s 60s is the right order.
pub(crate) const FIREBASE_CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Bound on the probe. A hung CLI must not freeze a panel mount.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// `.firebaserc` and `firebase.json` are small config files. A larger one is a
/// fault worth naming, not a stream to consume — the same call
/// `analyzer::deps` makes for package manifests.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// Absolute path override for the `firebase` binary.
///
/// `gui_launch_fallback_dirs` covers Homebrew, `/usr/local/bin`, `~/.local/bin`
/// and the Go and Cargo roots — and nothing else. `firebase-tools` is normally
/// `npm i -g` under nvm, fnm or volta, whose bin directories are version-scoped
/// (`~/.nvm/versions/node/v22.x/bin`) and appear in none of them. A GUI launch
/// therefore cannot see it even though a terminal can, which is exactly the
/// failure already recorded for `gh`. This is the escape hatch.
const FIREBASE_BIN_ENV: &str = "GITPULSE_FIREBASE_BIN";

/// Whether the `firebase` CLI answered, and why not when it did not.
///
/// Deliberately not a bare bool. "Not installed" and "installed but not on a
/// GUI launch's PATH" have different remedies, and a panel that renders both
/// as "not installed" sends the user to reinstall a tool they already have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirebaseCliProbe {
    pub present: bool,
    /// Resolved program name or the overridden absolute path.
    pub program: String,
    pub version: Option<String>,
    pub reason: Option<String>,
    /// Why the CLI could not be used, classified. `None` when it answered.
    ///
    /// `CliMissing` and `CliStartup` are the two that matter here, and they
    /// are not the same: the beta's "Unable to obtain permissions for
    /// firebase-debug.log" was an installed CLI crashing at startup, which a
    /// bare `present: false` rendered exactly like a missing one.
    pub failure: Option<FirebaseFailure>,
    /// What the probe ran and what came back, for the panel's diagnostics.
    pub attempt: Option<FirebaseAttempt>,
}

/// One `.firebaserc` alias and the project id it names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirebaseProjectAlias {
    pub alias: String,
    pub project_id: String,
}

/// Whether one subcommand exists in the installed CLI, and why not when it does
/// not.
///
/// `checked` is separate from `available` for the reason it always is here: an
/// uninstalled CLI cannot be asked what it supports, and "we could not look"
/// must not render as "your CLI does not have it". The first sends a reader to
/// install Firebase; the second sends them to enable an experiment they do not
/// need.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirebaseCapability {
    pub available: bool,
    pub checked: bool,
    pub reason: Option<String>,
    /// The help invocation that answered the question, when one ran.
    pub attempt: Option<FirebaseAttempt>,
}

impl FirebaseCapability {
    fn unchecked(reason: impl Into<String>) -> Self {
        FirebaseCapability {
            available: false,
            checked: false,
            reason: Some(reason.into()),
            attempt: None,
        }
    }
}

/// What `firebase experiments:enable` call unlocks rollout listing, and the
/// caveat that comes with it.
///
/// Stated in full rather than reduced to the command, because the command on
/// its own reads like a supported feature flag. It is not: upstream describes
/// this experiment as exposing commands "intended for internal testing
/// purposes … not meant for public consumption", which may "break or disappear
/// without a notice". A reader deciding whether to turn it on needs that
/// sentence, not just the incantation.
const ROLLOUT_LISTING_REMEDY: &str = "Rollout listing is not in this build of the Firebase CLI. \
     Upstream ships `apphosting:rollouts:list` only behind the `internaltesting` experiment, \
     which is off by default. `firebase experiments:enable internaltesting` turns it on, but \
     Firebase documents those commands as internal and says they may change or disappear without \
     notice. Backends below are listed with a supported command and are unaffected.";

/// What the working tree says about this repository's Firebase setup.
///
/// Computed entirely from files, so it is free and always safe to call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirebaseStatus {
    /// True when `.firebaserc` or `firebase.json` exists at the repo root.
    pub configured: bool,
    pub projects: Vec<FirebaseProjectAlias>,
    /// The `default` alias when `.firebaserc` names one. Never auto-selected
    /// on the user's behalf — see [`discover_firebase_projects`].
    pub default_alias: Option<String>,
    /// True when more aliases exist than the picker cap allowed through.
    ///
    /// `.firebaserc` is repository content, so the row count is not ours to
    /// assume. A capped list that renders like a complete one is exactly the
    /// substitution every other field here exists to prevent.
    pub projects_truncated: bool,
    /// True when `firebase.json` carries an `apphosting` key.
    pub has_apphosting_config: bool,
    pub cli: FirebaseCliProbe,
    /// Whether the installed CLI exposes `apphosting:rollouts:list`.
    ///
    /// Asked, never assumed. That subcommand is gated behind an experiment that
    /// is off by default, so on a stock install it does not exist — and an
    /// unregistered subcommand exits non-zero having printed nothing at all,
    /// which reaches a reader as a JSON parse error rather than as the missing
    /// feature it is.
    pub rollout_listing: FirebaseCapability,
    /// Per-file, so an unreadable `firebase.json` never renders as "App
    /// Hosting is not configured".
    pub firebaserc_error: Option<String>,
    pub firebasejson_error: Option<String>,
}

impl FirebaseStatus {
    fn empty(cli: FirebaseCliProbe, rollout_listing: FirebaseCapability) -> Self {
        FirebaseStatus {
            configured: false,
            projects: Vec::new(),
            default_alias: None,
            projects_truncated: false,
            has_apphosting_config: false,
            cli,
            rollout_listing,
            firebaserc_error: None,
            firebasejson_error: None,
        }
    }

    /// A status that could not be read at all, carrying why.
    ///
    /// Distinct from the default empty status: "we could not look" and "we
    /// looked and this repository has no Firebase config" are different
    /// answers, and only the second may render as "not a Firebase project".
    pub fn unreadable(reason: String) -> Self {
        let mut status = FirebaseStatus::empty(
            FirebaseCliProbe {
                present: false,
                program: firebase_program(),
                version: None,
                reason: Some(reason.clone()),
                failure: None,
                attempt: None,
            },
            FirebaseCapability::unchecked("The Firebase status could not be read at all."),
        );
        status.firebaserc_error = Some(reason);
        status
    }
}

/// The program name to spawn: the override when set and non-empty, else the
/// bare name for PATH resolution.
pub(crate) fn firebase_program() -> String {
    match std::env::var(FIREBASE_BIN_ENV) {
        Ok(path) if !path.trim().is_empty() => path.trim().to_string(),
        _ => "firebase".to_string(),
    }
}

static FIREBASE_CLI_PROBES: crate::tool_capability::BinaryProbeCache<FirebaseCliProbe> =
    crate::tool_capability::BinaryProbeCache::new();
static FIREBASE_ROLLOUT_PROBES: crate::tool_capability::BinaryProbeCache<FirebaseCapability> =
    crate::tool_capability::BinaryProbeCache::new();

/// Resolves the `firebase` program to an absolute file path when possible so
/// [`crate::tool_capability::BinaryProbeCache`] can stamp it with size and
/// mtime. A missing binary stays uncached so installing it or setting
/// `GITPULSE_FIREBASE_BIN` is seen immediately.
fn resolved_firebase_program() -> String {
    let raw = firebase_program();
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let path = crate::engine::process::extended_child_path(
        std::env::var_os("PATH").as_deref(),
        home.as_deref(),
    );
    crate::engine::process::resolve_spawn_program_with(&raw, path.as_deref(), home.as_deref())
}

/// Bounded probe for the `firebase` CLI, cached per resolved binary stamp when
/// positive.
///
/// Routed through `capture_command` for the same reason `gh_cli_present` is: a
/// raw `Command::output()` would block forever on a hung CLI (a stale
/// credential helper, a stuck network mount) and freeze the panel that called
/// it. Success is treated as presence; the reason distinguishes the two ways
/// absence happens. Failed or missing probes are never cached so installing the
/// CLI or setting `GITPULSE_FIREBASE_BIN` takes effect immediately.
pub fn firebase_cli_probe() -> FirebaseCliProbe {
    let resolved = resolved_firebase_program();
    firebase_cli_probe_cached(&FIREBASE_CLI_PROBES, &resolved, spawn_firebase)
}

fn firebase_cli_probe_cached(
    cache: &crate::tool_capability::BinaryProbeCache<FirebaseCliProbe>,
    resolved_program: &str,
    run: impl FnOnce(&FirebaseSpawn) -> Result<CapturedOutput, CommandError>,
) -> FirebaseCliProbe {
    cache.get_or_probe(resolved_program, || {
        let probe = firebase_cli_probe_with(run);
        let cacheable = probe.present;
        (probe, cacheable)
    })
}

/// Where the probes run from: a directory that always exists and that the
/// user can write to.
///
/// Never the app's own working directory. A Dock launch's is `/`, and
/// firebase-tools 15.34 opens its debug log in its working directory before it
/// parses an argument — so a probe started there died with "Unable to obtain
/// permissions for firebase-debug.log" on every machine, whatever the account
/// could do. [`FirebaseSpawn`] also moves that log out with
/// `FIREBASE_DEBUG_PATH`; this covers a CLI old enough not to read it.
fn probe_cwd() -> std::path::PathBuf {
    std::env::temp_dir()
}

/// [`firebase_cli_probe`] with its one invocation injectable.
fn firebase_cli_probe_with(
    run: impl FnOnce(&FirebaseSpawn) -> Result<CapturedOutput, CommandError>,
) -> FirebaseCliProbe {
    let program = firebase_program();
    let overridden = program != "firebase";
    let spawn = FirebaseSpawn::new(
        program.clone(),
        vec!["--version".to_string()],
        probe_cwd(),
        PROBE_TIMEOUT,
    );
    let (result, attempt) = run_recorded(&spawn, run);
    match result {
        Ok(output) if output.success => FirebaseCliProbe {
            present: true,
            program,
            version: Some(output.stdout_text().trim().to_string()).filter(|v| !v.is_empty()),
            reason: None,
            failure: None,
            attempt: Some(attempt),
        },
        Ok(output) => {
            let tail = crate::engine::process::byte_tail(&output.stderr, MAX_FIREBASE_ERROR_BYTES);
            let reason = if tail.trim().is_empty() {
                format!("firebase --version exited {}", output.status_code)
            } else {
                crate::ledger::redact::text(tail.trim())
            };
            // `--version` touches no account and no network, so a non-zero exit
            // is the CLI failing to start. A message the classifier does not
            // know is still that, never "unknown".
            let mut failure = classify_failure(&reason, None);
            if failure.kind == FirebaseFailureKind::Unknown {
                failure = startup_failure();
            }
            FirebaseCliProbe {
                present: false,
                program,
                version: None,
                reason: Some(reason),
                failure: Some(failure),
                attempt: Some(attempt),
            }
        }
        Err(error) => {
            let timed_out = error.message().contains("timed out");
            let reason = if overridden {
                format!(
                    "{FIREBASE_BIN_ENV} is set but could not be run: {error}",
                    error = error.message()
                )
            } else {
                // Naming the nvm case here is the difference between a user
                // reinstalling a tool they already have and one setting an
                // override that takes ten seconds.
                format!(
                    "The Firebase CLI could not be run ({error}). If it is installed under nvm, \
                     fnm or volta, a windowed launch does not inherit that PATH — set \
                     {FIREBASE_BIN_ENV} to its absolute path.",
                    error = error.message()
                )
            };
            let failure = if timed_out {
                startup_failure()
            } else {
                diagnose::FirebaseFailure {
                    kind: FirebaseFailureKind::CliMissing,
                    title: "The Firebase CLI could not be run".into(),
                    next_step: format!(
                        "Install it with `npm install -g firebase-tools`. If it is already \
                         installed under nvm, fnm or volta, set {FIREBASE_BIN_ENV} to the \
                         absolute path of `firebase` and relaunch Waylode."
                    ),
                    permission: None,
                    role: None,
                    api: None,
                }
            };
            FirebaseCliProbe {
                present: false,
                program,
                version: None,
                reason: Some(crate::ledger::redact::text(&reason)),
                failure: Some(failure),
                attempt: Some(attempt),
            }
        }
    }
}

/// An installed CLI that did not get as far as answering `--version`.
fn startup_failure() -> FirebaseFailure {
    FirebaseFailure {
        kind: FirebaseFailureKind::CliStartup,
        title: "The Firebase CLI could not start".into(),
        next_step: "It was found but did not answer `firebase --version`. Run that in a terminal; \
                    if it works there, copy the diagnostics below — they include what Waylode saw."
            .into(),
        permission: None,
        role: None,
        api: None,
    }
}

/// Asks the installed CLI whether it exposes `apphosting:rollouts:list`.
///
/// ## Why this exists
///
/// `apphosting:rollouts:list` is registered upstream only when the
/// `internaltesting` experiment is enabled, and that experiment is off by
/// default. On a stock install the subcommand therefore does not exist — and an
/// unregistered subcommand is the worst-behaved failure in this CLI: it exits
/// non-zero having written nothing to either stream, so a caller that expects a
/// `--json` envelope reports a parse error and sends the reader hunting a bug
/// in their own output handling.
///
/// ## Why the help text, and why this particular help text
///
/// Listing a command *group* (`firebase apphosting:rollouts --help`) prints the
/// subcommands registered under it and exits, with no auth, no network and no
/// project — so unlike every other question about App Hosting, this one is free
/// and cannot mutate anything. It is matched on content, not exit status:
/// commander exits 0 for an unknown group too, and answers it by printing the
/// root help, which does not contain the string.
///
/// A false negative here is the safe direction — the panel degrades to the
/// supported backends listing and says why — which is the right way round for a
/// probe whose input is human-readable text.
/// Whether a `--help` listing offers `apphosting:rollouts:list` as a command.
///
/// Split out from the spawn so the decision is testable against the CLI's real
/// output rather than only reachable through a process. Matched under the
/// `Commands:` heading, not anywhere in the text: commander's group help ends
/// with the hint line `firebase apphosting:rollouts:<command> --help`, and a
/// future one that spelled an example out would otherwise read as the command
/// being present.
fn help_lists_rollout_listing(help: &str) -> bool {
    help.lines()
        .skip_while(|line| !line.trim_start().starts_with("Commands:"))
        .any(|line| {
            line.trim_start()
                .starts_with(apphosting::ROLLOUTS_LIST_SUBCOMMAND)
        })
}

/// The one invocation this probe makes, named so a test can assert the argv
/// instead of restating it.
const ROLLOUTS_GROUP_HELP: &[&str] = &["apphosting:rollouts", "--help"];

fn probe_rollout_listing(cli_present: bool) -> FirebaseCapability {
    if !cli_present {
        return FirebaseCapability::unchecked(
            "The Firebase CLI could not be run, so what it supports is unknown.",
        );
    }
    let resolved = resolved_firebase_program();
    probe_rollout_listing_cached(&FIREBASE_ROLLOUT_PROBES, &resolved, spawn_firebase)
}

fn probe_rollout_listing_cached(
    cache: &crate::tool_capability::BinaryProbeCache<FirebaseCapability>,
    resolved_program: &str,
    run: impl FnOnce(&FirebaseSpawn) -> Result<CapturedOutput, CommandError>,
) -> FirebaseCapability {
    cache.get_or_probe(resolved_program, || {
        let capability = probe_rollout_listing_with(true, run);
        let cacheable = capability.checked;
        (capability, cacheable)
    })
}

/// [`probe_rollout_listing`] with its one invocation injectable.
///
/// The decision is [`help_lists_rollout_listing`], which is pure and covered
/// directly. What that cannot show is the plumbing around it: which program is
/// asked, with which arguments, and that the answer's own text is what decides.
/// A fake runner sees all three — and sees them without depending on this host
/// getting a child process as far as `main` inside [`PROBE_TIMEOUT`], which is a
/// measurement of machine load rather than of this module.
/// `crate::engine::process::capture_command` owns the other half, that a child really runs and
/// its output comes back.
fn probe_rollout_listing_with(
    cli_present: bool,
    run: impl FnOnce(&FirebaseSpawn) -> Result<CapturedOutput, CommandError>,
) -> FirebaseCapability {
    if !cli_present {
        return FirebaseCapability::unchecked(
            "The Firebase CLI could not be run, so what it supports is unknown.",
        );
    }
    let spawn = FirebaseSpawn::new(
        firebase_program(),
        ROLLOUTS_GROUP_HELP
            .iter()
            .map(|arg| (*arg).to_string())
            .collect(),
        probe_cwd(),
        PROBE_TIMEOUT,
    );
    let (result, attempt) = run_recorded(&spawn, run);
    let mut capability = match result {
        Ok(output) if output.success => {
            let available = help_lists_rollout_listing(&output.stdout_text());
            FirebaseCapability {
                available,
                checked: true,
                reason: if available {
                    None
                } else {
                    Some(ROLLOUT_LISTING_REMEDY.to_string())
                },
                attempt: None,
            }
        }
        Ok(output) => FirebaseCapability::unchecked(format!(
            "Could not ask the Firebase CLI which App Hosting commands it has: \
             `firebase apphosting:rollouts --help` exited {}.",
            output.status_code
        )),
        Err(error) => FirebaseCapability::unchecked(format!(
            "Could not ask the Firebase CLI which App Hosting commands it has: {}",
            crate::ledger::redact::text(error.message())
        )),
    };
    capability.attempt = Some(attempt);
    capability
}

/// Reads one repository-root config file, or `None` when it does not exist.
///
/// Goes through `sandbox_join_canonical` rather than `repo.join(..)`: these
/// are repository-controlled paths, and `.firebaserc` symlinked at
/// `~/.config/configstore/firebase-tools.json` would otherwise read the user's
/// own refresh token into a payload bound for the UI.
fn read_repo_config(repo_path: &str, name: &str) -> Result<Option<String>, CommandError> {
    let repo = validate_repo(repo_path)?;
    let path = sandbox_join_canonical(&repo, name)?;
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot read {name}: {error}").into()),
    };
    if !meta.is_file() {
        return Err(format!("{name} is not a regular file").into());
    }
    if meta.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "{name} is {} bytes, past the {MAX_CONFIG_BYTES} byte limit",
            meta.len()
        )
        .into());
    }
    let bytes = std::fs::read(&path).map_err(|error| format!("Cannot read {name}: {error}"))?;
    if bytes.contains(&0) {
        return Err(format!("{name} contains NUL bytes and is not text").into());
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("{name} is not valid UTF-8"))
        .map_err(CommandError::from)
}

/// Upper bound on aliases offered from one `.firebaserc`.
///
/// `.firebaserc` is repository content, so its size is chosen by whoever wrote
/// the repository, and [`MAX_CONFIG_BYTES`] bounds the *file* rather than the
/// rows: at roughly twenty bytes an entry, a file well inside that limit names
/// tens of thousands of aliases, every one of which would become an option in a
/// picker. Two hundred is far past any real project and still a bound.
const MAX_PROJECT_ALIASES: usize = 200;

/// What `.firebaserc` names, and whether that is all of it.
pub struct FirebasercProjects {
    pub aliases: Vec<FirebaseProjectAlias>,
    /// The `default` alias when the file names one — marked, never chosen.
    pub default_alias: Option<String>,
    /// True when more aliases exist than [`MAX_PROJECT_ALIASES`] allowed
    /// through. Carried rather than swallowed: a capped list that renders like
    /// a complete one is the failure this whole module is built around.
    pub truncated: bool,
}

/// Parses `.firebaserc`'s `projects` map into aliases, sorted by alias so the
/// UI order does not depend on JSON key order.
///
/// Returns every alias up to the cap. Picking one is deliberately not done
/// here: `pick_github_remote` may pick a default remote because git and `gh`
/// carry conventions for it (`gh-resolved`, `upstream`, `origin`), but
/// `.firebaserc` has no equivalent and `default` is very often production. Auto-selecting it would aim a deploy at prod without the
/// user ever naming the target.
pub fn parse_firebaserc(source: &str) -> Result<FirebasercProjects, String> {
    let root: serde_json::Value = serde_json::from_str(source)
        .map_err(|error| format!("could not parse .firebaserc: {error}"))?;
    let Some(projects) = root.get("projects").and_then(serde_json::Value::as_object) else {
        return Ok(FirebasercProjects {
            aliases: Vec::new(),
            default_alias: None,
            truncated: false,
        });
    };
    let mut aliases: Vec<FirebaseProjectAlias> = projects
        .iter()
        .filter_map(|(alias, value)| {
            let project_id = value.as_str()?.trim();
            // A malformed entry is skipped rather than surfaced as an alias
            // with an empty target, which would render as a selectable option
            // that cannot work.
            if alias.trim().is_empty() || project_id.is_empty() {
                return None;
            }
            Some(FirebaseProjectAlias {
                alias: alias.trim().to_string(),
                project_id: project_id.to_string(),
            })
        })
        .collect();
    // Sorted before the cap, so which aliases survive it is stable rather than
    // whatever order the JSON happened to use.
    aliases.sort_by(|a, b| a.alias.cmp(&b.alias));
    let truncated = aliases.len() > MAX_PROJECT_ALIASES;
    aliases.truncate(MAX_PROJECT_ALIASES);
    let default_alias = aliases
        .iter()
        .find(|a| a.alias == "default")
        .map(|a| a.alias.clone());
    Ok(FirebasercProjects {
        aliases,
        default_alias,
        truncated,
    })
}

/// True when `firebase.json` carries a top-level `apphosting` key.
pub fn parse_firebase_json_apphosting(source: &str) -> Result<bool, String> {
    let root: serde_json::Value = serde_json::from_str(source)
        .map_err(|error| format!("could not parse firebase.json: {error}"))?;
    Ok(root.get("apphosting").is_some())
}

/// Reads both config files and, only when Firebase is configured, the CLI
/// probes into one status.
///
/// Never returns `Err` for a missing or malformed file: each becomes its own
/// `*_error` so one unreadable file cannot blank the other's answer.
/// Repositories without `.firebaserc` or `firebase.json` skip CLI probing
/// entirely so opening the Remote view spawns zero `firebase` subprocesses.
pub fn discover_firebase_projects(repo_path: &str) -> FirebaseStatus {
    discover_firebase_projects_with(repo_path, firebase_cli_probe, probe_rollout_listing)
}

fn discover_firebase_projects_with(
    repo_path: &str,
    cli_probe: impl FnOnce() -> FirebaseCliProbe,
    rollout_probe: impl FnOnce(bool) -> FirebaseCapability,
) -> FirebaseStatus {
    let mut configured = false;
    let mut projects = Vec::new();
    let mut default_alias = None;
    let mut projects_truncated = false;
    let mut has_apphosting_config = false;
    let mut firebaserc_error = None;
    let mut firebasejson_error = None;

    match read_repo_config(repo_path, ".firebaserc") {
        Ok(Some(source)) => {
            configured = true;
            match parse_firebaserc(&source) {
                Ok(parsed) => {
                    projects = parsed.aliases;
                    default_alias = parsed.default_alias;
                    projects_truncated = parsed.truncated;
                }
                Err(error) => firebaserc_error = Some(error),
            }
        }
        Ok(None) => {}
        Err(error) => firebaserc_error = Some(error.into_message()),
    }

    match read_repo_config(repo_path, "firebase.json") {
        Ok(Some(source)) => {
            configured = true;
            match parse_firebase_json_apphosting(&source) {
                Ok(has) => has_apphosting_config = has,
                Err(error) => firebasejson_error = Some(error),
            }
        }
        Ok(None) => {}
        Err(error) => firebasejson_error = Some(error.into_message()),
    }

    let (cli, rollout_listing) = if configured {
        let cli = cli_probe();
        let rollout_listing = rollout_probe(cli.present);
        (cli, rollout_listing)
    } else {
        (
            FirebaseCliProbe {
                present: false,
                program: firebase_program(),
                version: None,
                reason: None,
                failure: None,
                attempt: None,
            },
            FirebaseCapability::unchecked("Firebase is not configured in this repository."),
        )
    };

    let mut status = FirebaseStatus::empty(cli, rollout_listing);
    status.configured = configured;
    status.projects = projects;
    status.default_alias = default_alias;
    status.projects_truncated = projects_truncated;
    status.has_apphosting_config = has_apphosting_config;
    status.firebaserc_error = firebaserc_error;
    status.firebasejson_error = firebasejson_error;
    status
}

/// Upper bound for a project id reaching argv.
///
/// Google's own rule is 6–30 characters, lowercase letter start, letters,
/// digits and hyphens. The value comes from a repository file, so it is
/// untrusted content and is validated before it can become a `--project` flag.
const MAX_PROJECT_ID_LEN: usize = 30;
const MIN_PROJECT_ID_LEN: usize = 6;

pub fn validate_project_id(project_id: &str) -> Result<String, String> {
    let trimmed = project_id.trim();
    if trimmed.is_empty() {
        return Err("Firebase project id must not be empty".into());
    }
    if trimmed.len() < MIN_PROJECT_ID_LEN || trimmed.len() > MAX_PROJECT_ID_LEN {
        return Err(format!(
            "Firebase project id must be {MIN_PROJECT_ID_LEN}-{MAX_PROJECT_ID_LEN} characters"
        ));
    }
    if !trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase())
    {
        return Err("Firebase project id must start with a lowercase letter".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(
            "Firebase project id may contain only lowercase letters, digits and hyphens".into(),
        );
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    /// Exactly what firebase-tools 15.25.1 printed for
    /// `firebase apphosting:rollouts --help` on a stock install — captured,
    /// not imagined. The subcommand this panel wants is absent, and the
    /// trailing hint line is the near-miss the matcher has to survive.
    const GROUP_HELP_WITHOUT_LISTING: &str = "\
Usage: firebase apphosting:rollouts [options] [command]

manage apphosting:rollouts resources

Options:
  -h, --help                                        display help for command

Commands:
  apphosting:rollouts:create [options] <backendId>  create a rollout using a build for an App Hosting backend

To see more about a specific command, run:
  firebase apphosting:rollouts:<command> --help
";

    /// The same listing as it reads once `internaltesting` is enabled.
    const GROUP_HELP_WITH_LISTING: &str = "\
Usage: firebase apphosting:rollouts [options] [command]

Commands:
  apphosting:rollouts:create [options] <backendId>  create a rollout using a build for an App Hosting backend
  apphosting:rollouts:list <backendId>              list rollouts of an App Hosting backend

To see more about a specific command, run:
  firebase apphosting:rollouts:<command> --help
";

    /// What commander prints for a group it does not know: the root help — and
    /// it still exits 0, which is why the status proves nothing here and only
    /// the content can answer the question.
    const ROOT_HELP: &str = "\
Usage: firebase [options] [command]

Options:
  -V, --version                        output the version number
  --token <token>                      DEPRECATED - supply an auth token

Commands:
  apphosting                           manage App Hosting resources
  deploy [options]                     deploy code and assets to your Firebase project
";

    #[test]
    fn a_stock_cli_is_correctly_read_as_not_offering_rollout_listing() {
        assert!(
            !help_lists_rollout_listing(GROUP_HELP_WITHOUT_LISTING),
            "the hint line `apphosting:rollouts:<command>` must not read as the command"
        );
        assert!(help_lists_rollout_listing(GROUP_HELP_WITH_LISTING));
        assert!(
            !help_lists_rollout_listing(ROOT_HELP),
            "an unknown group prints the root help and still exits 0"
        );
        assert!(!help_lists_rollout_listing(""));
    }

    #[test]
    fn a_mention_outside_the_command_list_is_not_a_capability() {
        // Prose naming the command — a deprecation notice, an error hint — must
        // not be read as the command being registered.
        let prose = "Commands:\n  apphosting:rollouts:create  create a rollout\n\n\
                     Note: apphosting:rollouts:list was removed.\n";
        assert!(!help_lists_rollout_listing(prose));
    }

    /// One canned CLI answer, with the help text on the stream the real
    /// `firebase` writes it to.
    fn cli_answer(help: &str, success: bool) -> CapturedOutput {
        CapturedOutput {
            stdout: help.as_bytes().to_vec(),
            stderr: Vec::new(),
            success,
            status_code: i32::from(!success),
        }
    }

    /// The plumbing between [`firebase_program`] and
    /// [`help_lists_rollout_listing`]: which program is asked, with which
    /// arguments, and that the answer's own text is what decides. Plumbing that
    /// was never run is the defect this probe exists to catch, so the fake
    /// runner asserts it was.
    ///
    /// This was a real `#!/bin/sh` fake installed over `FIREBASE_BIN_ENV`. That
    /// proved the same plumbing plus one thing more — that a child process
    /// really runs — and charged two prices for it: a process-global env
    /// override, which had to be held under the *sidecar* serial and so blocked
    /// every sidecar test while a process started, and a [`PROBE_TIMEOUT`] that
    /// a loaded host blows through without anything here being wrong. The
    /// remaining half is owned where it belongs, by
    /// `crate::engine::process::capture_command`'s own tests.
    #[test]
    fn the_probe_asks_the_cli_and_reads_the_answer_it_gets() {
        for (help, expected_available) in [
            (GROUP_HELP_WITHOUT_LISTING, false),
            (GROUP_HELP_WITH_LISTING, true),
        ] {
            let mut asked: Option<(String, String)> = None;
            let capability = probe_rollout_listing_with(true, |spawn| {
                asked = Some((spawn.program.clone(), spawn.args.join(" ")));
                Ok(cli_answer(help, true))
            });
            let (program, args) = asked.expect("the probe must actually ask the CLI");
            assert_eq!(
                program,
                firebase_program(),
                "the probe must ask the binary this module resolves, not a guess"
            );
            assert_eq!(
                args, "apphosting:rollouts --help",
                "the group help is the only thing this probe may ask for"
            );
            assert!(
                capability.checked,
                "a probe that ran must say so, whatever it found"
            );
            assert_eq!(
                capability.available, expected_available,
                "probe disagreed with the help text it was given"
            );
            assert_eq!(capability.reason.is_none(), expected_available);
        }
    }

    /// The honesty invariant at the two ends a real fake could not produce on
    /// demand: a runner that could not start the CLI at all, and a CLI that ran
    /// and exited non-zero. Neither is an answer about capability, so neither
    /// may be reported as one.
    #[test]
    fn an_answer_the_probe_never_got_is_never_read_as_a_capability() {
        let unrunnable =
            probe_rollout_listing_with(true, |_| Err("firebase: no such file or directory".into()));
        assert!(
            !unrunnable.checked,
            "a probe that could not run must not claim to have checked"
        );
        assert!(!unrunnable.available);
        assert!(
            unrunnable
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("no such file"),
            "the reason must carry what actually went wrong: {:?}",
            unrunnable.reason
        );

        let refused =
            probe_rollout_listing_with(true, |_| Ok(cli_answer(GROUP_HELP_WITH_LISTING, false)));
        assert!(
            !refused.checked,
            "a non-zero exit is not an answer about capability, even with help text on stdout"
        );
        assert!(!refused.available);
        assert!(refused.reason.is_some());
    }

    /// The beta regression. A Dock launch's working directory is `/`, and
    /// firebase-tools 15.34 opens `firebase-debug.log` in its working directory
    /// before it parses an argument — so a probe that inherited the app's cwd
    /// died with "Unable to obtain permissions for firebase-debug.log" on every
    /// machine. Both probes must start somewhere writable *and* move the log
    /// out with `FIREBASE_DEBUG_PATH`.
    #[test]
    fn neither_probe_starts_the_cli_where_it_cannot_write_its_debug_log() {
        let mut seen: Vec<diagnose::FirebaseSpawn> = Vec::new();
        let _ = firebase_cli_probe_with(|spawn| {
            seen.push(spawn.clone());
            Ok(cli_answer("15.34.2\n", true))
        });
        let _ = probe_rollout_listing_with(true, |spawn| {
            seen.push(spawn.clone());
            Ok(cli_answer(GROUP_HELP_WITH_LISTING, true))
        });
        assert_eq!(seen.len(), 2, "both probes must actually run");
        for spawn in &seen {
            assert_ne!(
                spawn.cwd,
                std::path::Path::new("/"),
                "{:?} would start where a Dock launch cannot write",
                spawn.args
            );
            assert!(
                spawn.cwd.is_absolute() && spawn.cwd.is_dir(),
                "{:?}",
                spawn.cwd
            );
            assert!(
                spawn
                    .env
                    .iter()
                    .any(|(key, _)| key == diagnose::FIREBASE_DEBUG_PATH_ENV),
                "{:?} must carry FIREBASE_DEBUG_PATH",
                spawn.args
            );
        }
    }

    /// What 15.34.2 printed when the probe ran from `/`, verbatim.
    const STARTUP_FAILURE_STDERR: &str = "Error: Unable to obtain permissions for firebase-debug.log\n    at findAvailableLogFile (/opt/homebrew/lib/node_modules/firebase-tools/lib/logger.js:148:11)";

    #[test]
    fn a_cli_that_crashes_at_startup_is_not_reported_as_missing_or_as_a_permission() {
        let probe = firebase_cli_probe_with(|_| {
            Ok(CapturedOutput {
                stdout: Vec::new(),
                stderr: STARTUP_FAILURE_STDERR.as_bytes().to_vec(),
                success: false,
                status_code: 1,
            })
        });
        assert!(!probe.present);
        let failure = probe
            .failure
            .expect("a failed probe must say why, classified");
        assert_eq!(failure.kind, FirebaseFailureKind::CliStartup);
        let attempt = probe.attempt.expect("the probe must record what it ran");
        assert_eq!(attempt.exit_code, Some(1));
        assert!(attempt.stderr_tail.contains("firebase-debug.log"));

        // An unknown non-zero `--version` is still a startup fault: that
        // command touches no account and no network.
        let odd = firebase_cli_probe_with(|_| Ok(cli_answer("", false)));
        assert_eq!(
            odd.failure.map(|f| f.kind),
            Some(FirebaseFailureKind::CliStartup)
        );

        // And a CLI that cannot be spawned at all is missing, not crashed.
        let absent = firebase_cli_probe_with(|_| Err("No such file or directory".into()));
        assert_eq!(
            absent.failure.map(|f| f.kind),
            Some(FirebaseFailureKind::CliMissing)
        );
        assert_eq!(absent.attempt.and_then(|a| a.exit_code), None);

        let ok = firebase_cli_probe_with(|_| Ok(cli_answer("15.34.2\n", true)));
        assert!(ok.present && ok.failure.is_none());
        assert_eq!(ok.version.as_deref(), Some("15.34.2"));
    }

    #[test]
    fn an_unrunnable_cli_leaves_the_capability_unchecked_not_absent() {
        // The honesty invariant one level out: "we could not ask" and "your CLI
        // does not have it" send a reader to two different remedies, so they
        // must not share a rendering.
        let capability = probe_rollout_listing(false);
        assert!(!capability.checked);
        assert!(!capability.available);
        assert!(capability.reason.is_some());
    }

    #[test]
    fn an_unreadable_status_reports_its_capabilities_as_unchecked() {
        let status = FirebaseStatus::unreadable("thread pool exhausted".into());
        assert!(!status.rollout_listing.checked);
        assert!(
            !status.configured,
            "a status that could not be read is not a repository without Firebase"
        );
        assert!(status.firebaserc_error.is_some());
    }

    #[test]
    fn a_crafted_firebaserc_cannot_flood_the_alias_picker() {
        // `.firebaserc` is repository content, so its size is the attacker's to
        // choose. The file cap alone is not a bound on *rows*: at roughly
        // twenty bytes an entry, a file inside the 1 MiB limit carries tens of
        // thousands of aliases, and every one of them becomes an option in a
        // picker. Bound the fan-out, and — because this codebase does not let a
        // capped sample wear a complete one's clothes — say that it was capped.
        let entries: Vec<String> = (0..MAX_PROJECT_ALIASES * 3)
            .map(|i| format!(r#""a{i:05}":"proj-{i:05}""#))
            .collect();
        let source = format!(r#"{{"projects":{{{}}}}}"#, entries.join(","));
        let parsed = parse_firebaserc(&source).expect("a large but valid file still parses");
        assert_eq!(parsed.aliases.len(), MAX_PROJECT_ALIASES);
        assert!(
            parsed.truncated,
            "a capped list must report that it was capped"
        );

        let small = parse_firebaserc(r#"{"projects":{"default":"acme-prod"}}"#).expect("parses");
        assert!(
            !small.truncated,
            "a list that fits must not claim to have been capped"
        );
    }

    #[test]
    fn firebaserc_aliases_are_sorted_and_default_is_named_not_chosen() {
        let FirebasercProjects {
            aliases,
            default_alias,
            ..
        } = parse_firebaserc(r#"{"projects":{"staging":"acme-staging","default":"acme-prod"}}"#)
            .expect("valid .firebaserc parses");
        assert_eq!(
            aliases,
            vec![
                FirebaseProjectAlias {
                    alias: "default".into(),
                    project_id: "acme-prod".into()
                },
                FirebaseProjectAlias {
                    alias: "staging".into(),
                    project_id: "acme-staging".into()
                },
            ]
        );
        // Named, so the UI can mark it — but every alias is still returned, so
        // the user picks the target rather than inheriting production.
        assert_eq!(default_alias.as_deref(), Some("default"));
    }

    #[test]
    fn firebaserc_without_projects_is_empty_not_an_error() {
        let FirebasercProjects {
            aliases,
            default_alias,
            ..
        } = parse_firebaserc("{}").expect("empty object parses");
        assert!(aliases.is_empty());
        assert!(default_alias.is_none());
    }

    #[test]
    fn malformed_firebaserc_is_an_error_not_an_empty_alias_list() {
        assert!(parse_firebaserc("not json").is_err());
        // A non-string target is skipped rather than offered as a broken
        // option the user can select.
        let aliases = parse_firebaserc(r#"{"projects":{"bad":42,"good":"acme-prod"}}"#)
            .expect("parses")
            .aliases;
        assert_eq!(aliases.len(), 1);
        assert_eq!(aliases[0].alias, "good");
    }

    #[test]
    fn apphosting_key_presence_is_what_firebase_json_is_read_for() {
        assert!(parse_firebase_json_apphosting(r#"{"apphosting":{"backendId":"x"}}"#).unwrap());
        assert!(!parse_firebase_json_apphosting(r#"{"hosting":{}}"#).unwrap());
        assert!(parse_firebase_json_apphosting("nope").is_err());
    }

    #[test]
    fn project_ids_that_could_be_reparsed_as_flags_are_refused() {
        assert!(validate_project_id("acme-prod").is_ok());
        assert!(validate_project_id("-project").is_err());
        assert!(validate_project_id("Acme-Prod").is_err());
        assert!(validate_project_id("short").is_err());
        assert!(validate_project_id("acme prod x").is_err());
        assert!(validate_project_id("acme\u{0}prod").is_err());
        assert!(validate_project_id(&"a".repeat(MAX_PROJECT_ID_LEN + 1)).is_err());
    }

    #[test]
    fn discover_firebase_projects_skips_cli_probes_when_unconfigured() {
        let dir = tempfile::tempdir().unwrap();
        let repo_root = dir.path();
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo_root)
            .status_locked()
            .expect("git init");
        assert!(init.success(), "git init must succeed");
        crate::test_support::trust_repo(repo_root);
        let repo_str = repo_root.to_str().unwrap();

        let mut cli_probes = 0usize;
        let mut rollout_probes = 0usize;
        let status = discover_firebase_projects_with(
            repo_str,
            || {
                cli_probes += 1;
                firebase_cli_probe_with(|_| Ok(cli_answer("15.34.2\n", true)))
            },
            |present| {
                rollout_probes += 1;
                probe_rollout_listing_with(present, |_| {
                    Ok(cli_answer(GROUP_HELP_WITH_LISTING, true))
                })
            },
        );
        assert!(!status.configured);
        assert_eq!(cli_probes, 0, "unconfigured repo must run zero CLI probes");
        assert_eq!(
            rollout_probes, 0,
            "unconfigured repo must run zero rollout listing probes"
        );
        assert!(!status.cli.present);
        assert!(!status.rollout_listing.checked);

        // Once `.firebaserc` is present, both probes run.
        std::fs::write(
            repo_root.join(".firebaserc"),
            r#"{"projects":{"default":"acme-prod"}}"#,
        )
        .unwrap();
        let configured = discover_firebase_projects_with(
            repo_str,
            || {
                cli_probes += 1;
                firebase_cli_probe_with(|_| Ok(cli_answer("15.34.2\n", true)))
            },
            |present| {
                rollout_probes += 1;
                probe_rollout_listing_with(present, |_| {
                    Ok(cli_answer(GROUP_HELP_WITH_LISTING, true))
                })
            },
        );
        assert!(configured.configured);
        assert_eq!(cli_probes, 1);
        assert_eq!(rollout_probes, 1);
        assert!(configured.cli.present);
        assert!(configured.rollout_listing.checked);
        assert!(configured.rollout_listing.available);
    }

    #[test]
    fn positive_firebase_probes_are_cached_per_binary_stamp_and_failures_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("firebase");
        std::fs::write(&bin, "#!/bin/sh\necho 15.34.2\n").unwrap();
        let program = bin.to_str().unwrap();

        let cli_cache: crate::tool_capability::BinaryProbeCache<FirebaseCliProbe> =
            crate::tool_capability::BinaryProbeCache::new();
        let rollout_cache: crate::tool_capability::BinaryProbeCache<FirebaseCapability> =
            crate::tool_capability::BinaryProbeCache::new();

        // Failed CLI probes must never be cached.
        let mut cli_runs = 0usize;
        let failed_1 = firebase_cli_probe_cached(&cli_cache, program, |_| {
            cli_runs += 1;
            Err("No such file or directory".into())
        });
        let failed_2 = firebase_cli_probe_cached(&cli_cache, program, |_| {
            cli_runs += 1;
            Ok(cli_answer("", false))
        });
        assert!(!failed_1.present);
        assert!(!failed_2.present);
        assert_eq!(cli_runs, 2, "failed probes must not be cached");

        // Positive CLI probes are cached across repeated calls.
        let ok_1 = firebase_cli_probe_cached(&cli_cache, program, |_| {
            cli_runs += 1;
            Ok(cli_answer("15.34.2\n", true))
        });
        let ok_2 = firebase_cli_probe_cached(&cli_cache, program, |_| {
            cli_runs += 1;
            Ok(cli_answer("99.0.0\n", true))
        });
        assert!(ok_1.present);
        assert_eq!(ok_2.version.as_deref(), Some("15.34.2"));
        assert_eq!(cli_runs, 3, "second positive probe must hit cache");

        // Replacing the binary invalidates the cached CLI probe.
        std::fs::write(&bin, "#!/bin/sh\necho 15.35.0-upgraded\n").unwrap();
        let ok_3 = firebase_cli_probe_cached(&cli_cache, program, |_| {
            cli_runs += 1;
            Ok(cli_answer("15.35.0\n", true))
        });
        assert_eq!(ok_3.version.as_deref(), Some("15.35.0"));
        assert_eq!(cli_runs, 4, "binary stamp change must re-probe");

        // Unchecked rollout probes are not cached; checked ones are.
        let mut rollout_runs = 0usize;
        let unchecked = probe_rollout_listing_cached(&rollout_cache, program, |_| {
            rollout_runs += 1;
            Ok(cli_answer("", false))
        });
        assert!(!unchecked.checked);
        let checked_1 = probe_rollout_listing_cached(&rollout_cache, program, |_| {
            rollout_runs += 1;
            Ok(cli_answer(GROUP_HELP_WITH_LISTING, true))
        });
        let checked_2 = probe_rollout_listing_cached(&rollout_cache, program, |_| {
            rollout_runs += 1;
            Ok(cli_answer(GROUP_HELP_WITHOUT_LISTING, true))
        });
        assert!(checked_1.checked && checked_1.available);
        assert!(checked_2.checked && checked_2.available);
        assert_eq!(rollout_runs, 2, "checked rollout probe must hit cache");
    }
}
