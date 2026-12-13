//! Host-key onboarding: the one explicit, person-confirmed way a fresh host's
//! key gets pinned.
//!
//! Every runner call runs ssh with `StrictHostKeyChecking=yes`, so a host the
//! person has never connected to is refused (`host_key_unknown`). The remedy is
//! never to loosen that. This module fetches the key out of band with
//! `ssh-keyscan` (a bounded child, never a connection that proceeds), shows its
//! SHA256 fingerprint in the native confirmation, and hands the key back only
//! when the person said yes. The caller then writes it to GitPulse's own
//! `known_hosts`. There is no trust on first use: a declined key, a scan that
//! could not run, and a key that disagrees with one already on record all end
//! with nothing written.
//!
//! A scan over the network cannot tell the real server from an impostor on the
//! path. The fingerprint dialog says so: the person is the check, against the
//! fingerprint their provider shows.

use super::error::{Code, RunnerRefusal};
use super::ssh::{run, SshEnv};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine as _;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long `ssh-keyscan` waits for the server (its own `-T`, in seconds).
const KEYSCAN_WAIT_SECS: u32 = 5;
/// The most a scan or a lookup may take before it is abandoned.
const TOOL_TIMEOUT: Duration = Duration::from_secs(15);
/// Keyscan prints three lines for three key types; anything near this is not it.
const MAX_SCAN_OUTPUT: usize = 16 * 1024;

/// Key types asked for, strongest first. This order is also the preference.
const KEY_TYPES: [&str; 3] = ["ssh-ed25519", "ecdsa-sha2-nistp256", "ssh-rsa"];

/// A key the server offered, with the fingerprint the person confirms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedKey {
    pub key_type: String,
    pub key_b64: String,
    /// `SHA256:<unpadded base64>`, the form `ssh-keygen -l` prints.
    pub fingerprint: String,
}

/// The `known_hosts` host field for `host` on `port`: bare on 22, bracketed
/// otherwise. The one spelling, shared by the pin writer and every lookup.
pub fn host_entry(host: &str, port: &str) -> String {
    if port == "22" {
        host.to_string()
    } else {
        format!("[{host}]:{port}")
    }
}

/// `ssh-keyscan` and `ssh-keygen` sit beside the ssh GitPulse runs
/// (`/usr/bin`), and a test that hands the service a fake ssh hands it fakes of
/// these beside it. Never looked up on `PATH`.
fn sibling(env: &SshEnv, name: &str) -> PathBuf {
    env.ssh.with_file_name(name)
}

/// `SHA256:` plus the unpadded base64 of the SHA-256 of the decoded key blob.
pub fn fingerprint(key_b64: &str) -> Result<String, RunnerRefusal> {
    let blob = STANDARD.decode(key_b64).map_err(|_| {
        RunnerRefusal::new(
            Code::HostKeyUnknown,
            "The host key the server offered is not valid base64, so it was refused.",
        )
    })?;
    if blob.is_empty() {
        return Err(RunnerRefusal::new(
            Code::HostKeyUnknown,
            "The host key the server offered is empty, so it was refused.",
        ));
    }
    Ok(format!(
        "SHA256:{}",
        STANDARD_NO_PAD.encode(Sha256::digest(&blob))
    ))
}

/// The most a pinned `known_hosts` file may be. Waylode writes one line per pin.
const MAX_PINNED_FILE_BYTES: u64 = 64 * 1024;

/// The fingerprints a runner's pinned `known_hosts` file accepts, sorted and
/// without repeats: one `SHA256:` per pinned host key, and one for the key of a
/// `@cert-authority` pin. It is the host-key set an approval is bound to, so a
/// file that cannot be read in full is an error, never a shorter set.
pub fn pinned_fingerprints(path: &Path) -> Result<Vec<String>, RunnerRefusal> {
    let unreadable = |why: &str| {
        RunnerRefusal::new(
            Code::HostKeyUnknown,
            format!("The pinned host keys could not be read: {why}."),
        )
    };
    let text = crate::repository_trust::bounded_text(path, MAX_PINNED_FILE_BYTES)
        .map_err(|error| unreadable(error.message()))?;
    let mut set = std::collections::BTreeSet::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        let first = words.next().unwrap_or_default();
        // `@revoked` names a key that is refused, not one that is pinned.
        let host = match first {
            "@cert-authority" => words.next(),
            "@revoked" => continue,
            _ => Some(first),
        };
        let (Some(_host), Some(_key_type), Some(key_b64)) = (host, words.next(), words.next())
        else {
            return Err(unreadable("a line is not `host type key`"));
        };
        set.insert(fingerprint(key_b64)?);
    }
    Ok(set.into_iter().collect())
}

/// A host or port safe to hand to a child as an argument: no leading `-`, and
/// only what a hostname, an address or a port is made of.
fn argument_safe(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 255
        && !text.starts_with('-')
        && text.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'[' | b']')
        })
}

/// Why a scan cannot stand in for the connection ssh would make, if it cannot.
/// `ssh-keyscan` dials the address itself and reads no ssh config, so a jump
/// host or a proxy command would have it ask a different machine than ssh
/// does; that key would then be pinned for a host it does not belong to.
pub fn scan_refusal(config_stdout: &[u8]) -> Option<String> {
    for line in String::from_utf8_lossy(config_stdout).lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let value = value.trim();
        if matches!(key, "proxyjump" | "proxycommand") && !value.is_empty() && value != "none" {
            return Some(format!(
                "This host is reached through {key}, which a key scan cannot follow, so Waylode \
                 cannot fetch its key for you. Paste its public key when you add the runner \
                 (from the provider's console or the machine), and compare the fingerprint it \
                 shows."
            ));
        }
    }
    None
}

/// The keys in `ssh-keyscan` output: `host type base64` lines, `#` lines ignored.
/// A line that does not have that shape is skipped, never repaired.
fn parse_keys(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            let [_, key_type, key_b64] = parts[..] else {
                return None;
            };
            let known = KEY_TYPES.contains(&key_type);
            let data_ok = !key_b64.is_empty()
                && key_b64
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
            (known && data_ok).then(|| (key_type.to_string(), key_b64.to_string()))
        })
        .collect()
}

/// Asks the server for its host key. Bounded; the only thing it connects to is
/// `host:port` as ssh resolved it.
pub fn scan(
    env: &SshEnv,
    config_stdout: &[u8],
    host: &str,
    port: &str,
) -> Result<ScannedKey, RunnerRefusal> {
    if let Some(why) = scan_refusal(config_stdout) {
        return Err(RunnerRefusal::new(Code::HostKeyUnknown, why));
    }
    if !argument_safe(host) || !argument_safe(port) || port.parse::<u16>().is_err() {
        return Err(RunnerRefusal::new(
            Code::HostKeyUnknown,
            "The address ssh resolved for this host has characters Waylode will not pass to a key scan.",
        ));
    }
    let tool = sibling(env, "ssh-keyscan");
    if !tool.is_file() {
        return Err(RunnerRefusal::new(
            Code::SshUnavailable,
            "ssh-keyscan is not available next to ssh, so the host key cannot be fetched.",
        ));
    }
    let mut scan_env = env.clone();
    scan_env.ssh = tool;
    let argv: Vec<String> = [
        "-T".to_string(),
        KEYSCAN_WAIT_SECS.to_string(),
        "-p".to_string(),
        port.to_string(),
        "-t".to_string(),
        "ed25519,ecdsa,rsa".to_string(),
        "--".to_string(),
        host.to_string(),
    ]
    .to_vec();
    let out = run(&scan_env, &argv, None, TOOL_TIMEOUT, MAX_SCAN_OUTPUT)?;
    let text = String::from_utf8_lossy(&out.stdout);
    let keys = parse_keys(&text);
    let chosen = KEY_TYPES
        .iter()
        .find_map(|wanted| keys.iter().find(|(key_type, _)| key_type == wanted));
    let Some((key_type, key_b64)) = chosen else {
        return Err(RunnerRefusal::new(
            Code::HostKeyUnknown,
            format!(
                "The server at {host}:{port} offered no host key Waylode could read, so nothing \
                 was pinned. {}",
                out.stderr
            ),
        ));
    };
    Ok(ScannedKey {
        fingerprint: fingerprint(key_b64)?,
        key_type: key_type.clone(),
        key_b64: key_b64.clone(),
    })
}

/// Whether `lines` of `known_hosts` text hold, for `entry`, a key of `key`'s
/// type that is a different key. Hashed host fields cannot be read here; those
/// are asked of `ssh-keygen -F` instead.
fn plain_disagreement(known_hosts: &str, entry: &str, key: &ScannedKey) -> bool {
    known_hosts.lines().any(|line| {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [hosts, key_type, key_b64, ..] = parts[..] else {
            return false;
        };
        hosts.split(',').any(|h| h == entry) && key_type == key.key_type && key_b64 != key.key_b64
    })
}

/// A pinned key on record for this host that is not the key just offered: a
/// changed host key, which is refused loudly and never overwritten.
fn changed_refusal(host: &str, port: &str, source: &str) -> RunnerRefusal {
    RunnerRefusal::new(
        Code::HostKeyChanged,
        format!(
            "The key {host}:{port} offers now is not the one on record in {source}. A host's key \
             changes when it is rebuilt, and also when something is standing in its place, so \
             Waylode pinned nothing and will not replace the recorded key. If you rebuilt the \
             host, remove the old record yourself and add the runner again."
        ),
    )
}

/// What the user's own `known_hosts` files said about this host.
enum UserRecord {
    /// Every readable file was asked, and none disagrees.
    Clear,
    /// `ssh-keygen` could not be run, so those files were not checked.
    NotChecked,
}

/// Readable `known_hosts` files named by `ssh -G` (`userknownhostsfile`) plus
/// any explicit `env.known_hosts_file` override. Deduplicated and local-only.
fn user_known_hosts_files(env: &SshEnv, config_stdout: &[u8]) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    for line in String::from_utf8_lossy(config_stdout).lines() {
        if let Some(("userknownhostsfile", rest)) = line.split_once(' ') {
            for token in rest.split_whitespace() {
                let path = match token.strip_prefix("~/") {
                    Some(tail) => match std::env::var_os("HOME") {
                        Some(home) => Path::new(&home).join(tail),
                        None => continue,
                    },
                    None => PathBuf::from(token),
                };
                if path.is_absolute() && path.is_file() && !files.contains(&path) {
                    files.push(path);
                }
            }
        }
    }
    if let Some(extra) = env.known_hosts_file.as_ref() {
        if extra.is_absolute() && extra.is_file() && !files.contains(extra) {
            files.push(extra.clone());
        }
    }
    files
}

/// Checks locally via `ssh-keygen -F` whether any readable `known_hosts` file
/// already contains an entry for `host:port`. Strictly local and read-only:
/// never connects to a host, runs `ssh-keyscan`, or writes to disk.
pub fn known_hosts_has_entry(env: &SshEnv, config_stdout: &[u8], host: &str, port: &str) -> bool {
    if !argument_safe(host) || !argument_safe(port) || port.parse::<u16>().is_err() {
        return false;
    }
    let files = user_known_hosts_files(env, config_stdout);
    if files.is_empty() {
        return false;
    }
    let keygen = sibling(env, "ssh-keygen");
    if !keygen.is_file() {
        return false;
    }
    let mut tool_env = env.clone();
    tool_env.ssh = keygen;
    let entry = host_entry(host, port);
    for file in files {
        let argv = vec![
            "-F".to_string(),
            entry.clone(),
            "-f".to_string(),
            file.to_string_lossy().into_owned(),
        ];
        let Ok(out) = run(&tool_env, &argv, None, TOOL_TIMEOUT, MAX_SCAN_OUTPUT) else {
            continue;
        };
        if out.status != 0 {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let found = text.lines().any(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#') && !trimmed.starts_with("@revoked")
        });
        if found {
            return true;
        }
    }
    false
}

/// Asks `ssh-keygen -F` about each user `known_hosts` file the alias names.
/// `Err` is a disagreeing key; the files may hash their host fields, which is
/// why this asks the tool rather than reading lines.
fn check_user_files(
    env: &SshEnv,
    config_stdout: &[u8],
    host: &str,
    port: &str,
    key: &ScannedKey,
) -> Result<UserRecord, RunnerRefusal> {
    let keygen = sibling(env, "ssh-keygen");
    let files = user_known_hosts_files(env, config_stdout);
    if files.is_empty() {
        return Ok(UserRecord::Clear);
    }
    if !keygen.is_file() {
        return Ok(UserRecord::NotChecked);
    }
    let mut tool_env = env.clone();
    tool_env.ssh = keygen;
    let entry = host_entry(host, port);
    for file in files {
        let argv = vec![
            "-F".to_string(),
            entry.clone(),
            "-f".to_string(),
            file.to_string_lossy().into_owned(),
        ];
        let Ok(out) = run(&tool_env, &argv, None, TOOL_TIMEOUT, MAX_SCAN_OUTPUT) else {
            return Ok(UserRecord::NotChecked);
        };
        // 0 found, 1 not found; anything else is a lookup that did not work.
        if !matches!(out.status, 0 | 1) {
            return Ok(UserRecord::NotChecked);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let disagree = text.lines().filter(|l| !l.starts_with('#')).any(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            matches!(parts[..], [_, key_type, key_b64, ..]
                if key_type == key.key_type && key_b64 != key.key_b64)
        });
        if disagree {
            return Err(changed_refusal(host, port, "your own known_hosts"));
        }
    }
    Ok(UserRecord::Clear)
}

/// Queries the user's `userknownhostsfile` entries via `ssh-keygen -F` for
/// `host:port` and returns normalized `known_hosts` lines suitable for writing
/// to Waylode's pinned `known_hosts` file.
///
/// Fails closed with [`Code::HostKeyUnknown`] (or [`Code::SshUnavailable`] if
/// `ssh-keygen` is missing) when no valid host key can be matched to pin.
pub fn lookup_user_known_hosts(
    env: &SshEnv,
    config_stdout: &[u8],
    host: &str,
    port: &str,
) -> Result<String, RunnerRefusal> {
    if !argument_safe(host) || !argument_safe(port) || port.parse::<u16>().is_err() {
        return Err(RunnerRefusal::new(
            Code::HostKeyUnknown,
            "The address ssh resolved for this host has characters Waylode will not pass to ssh-keygen.",
        ));
    }
    let files = user_known_hosts_files(env, config_stdout);
    if files.is_empty() {
        return Err(RunnerRefusal::new(
            Code::HostKeyUnknown,
            format!(
                "No readable user known_hosts file was found for {host}:{port}, so Waylode could \
                 not pin its host key. Supply the host public key explicitly or ensure the host is \
                 in ~/.ssh/known_hosts."
            ),
        ));
    }
    let keygen = sibling(env, "ssh-keygen");
    if !keygen.is_file() {
        return Err(RunnerRefusal::new(
            Code::SshUnavailable,
            "ssh-keygen is not available next to ssh, so the host key in your known_hosts could not be pinned.",
        ));
    }
    let mut tool_env = env.clone();
    tool_env.ssh = keygen;
    let entry = host_entry(host, port);
    let mut pinned: Vec<String> = Vec::new();
    for file in files {
        let argv = vec![
            "-F".to_string(),
            entry.clone(),
            "-f".to_string(),
            file.to_string_lossy().into_owned(),
        ];
        let out = run(&tool_env, &argv, None, TOOL_TIMEOUT, MAX_SCAN_OUTPUT).map_err(|_| {
            RunnerRefusal::new(
                Code::HostKeyUnknown,
                format!(
                    "Could not read host keys for {host}:{port} from your known_hosts file with \
                     ssh-keygen -F."
                ),
            )
        })?;
        // 0 found, 1 not found; anything else is a lookup that did not work.
        if !matches!(out.status, 0 | 1) {
            return Err(RunnerRefusal::new(
                Code::HostKeyUnknown,
                format!(
                    "Could not read host keys for {host}:{port} from your known_hosts file with \
                     ssh-keygen -F."
                ),
            ));
        }
        if out.status == 1 {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            let normalized = match parts.first().copied() {
                Some("@revoked") => continue,
                Some("@cert-authority") => {
                    let [_, pattern, key_type, key_b64, ..] = parts[..] else {
                        continue;
                    };
                    if pattern.is_empty() || key_type.is_empty() || fingerprint(key_b64).is_err() {
                        continue;
                    }
                    format!("@cert-authority {pattern} {key_type} {key_b64}\n")
                }
                _ => {
                    let [_, key_type, key_b64, ..] = parts[..] else {
                        continue;
                    };
                    if key_type.is_empty() || fingerprint(key_b64).is_err() {
                        continue;
                    }
                    host_key_line(host, port, key_type, key_b64)
                }
            };
            if !pinned.contains(&normalized) {
                pinned.push(normalized);
            }
        }
    }
    if pinned.is_empty() {
        return Err(RunnerRefusal::new(
            Code::HostKeyUnknown,
            format!(
                "No matching host key for {host}:{port} was found in your known_hosts files, so \
                 Waylode could not pin it. Supply the host public key explicitly and try again."
            ),
        ));
    }
    Ok(pinned.concat())
}

/// Fetches the host key, checks it against every key already on record for the
/// host, shows its fingerprint, and returns it only if the person says yes.
///
/// `recorded` are the GitPulse-owned `known_hosts` files of runners already
/// registered. Nothing is written here; the caller writes the returned key.
pub fn offer(
    env: &SshEnv,
    config_stdout: &[u8],
    alias: &str,
    host: &str,
    port: &str,
    recorded: &[PathBuf],
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<ScannedKey, RunnerRefusal> {
    let key = scan(env, config_stdout, host, port)?;
    let entry = host_entry(host, port);
    for file in recorded {
        if let Ok(text) = std::fs::read_to_string(file) {
            if plain_disagreement(&text, &entry, &key) {
                return Err(changed_refusal(host, port, "a runner you already added"));
            }
        }
    }
    let record = check_user_files(env, config_stdout, host, port, &key)?;
    let note = match record {
        UserRecord::Clear => {
            "Your own known_hosts holds no different key for this host."
        }
        UserRecord::NotChecked => {
            "Your own known_hosts could not be checked for this host, so that comparison was not made."
        }
    };
    let message = format!(
        "Trust this key for the runner '{alias}'?\n\n\
         Waylode has no record of the key of {host}:{port}, and never connects to a host it \
         cannot verify. It asked the server for its key, and the server offered:\n\n\
         {key_type}\n{fingerprint}\n\n\
         Say yes only if this fingerprint is the one your provider or the machine itself shows \
         (on the machine: ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub). A scan over the \
         network cannot tell the real server from something standing in its place; you are the \
         check. {note}",
        key_type = key.key_type,
        fingerprint = key.fingerprint,
    );
    if !confirm("Trust this host key?", &message) {
        return Err(RunnerRefusal::new(
            Code::Declined,
            "You declined the host key, so nothing was pinned and the runner was not added.",
        ));
    }
    Ok(key)
}

/// The `known_hosts` line that pins `key_type key_b64` for `host` on `port`.
pub fn host_key_line(host: &str, port: &str, key_type: &str, key_b64: &str) -> String {
    format!("{} {key_type} {key_b64}\n", host_entry(host, port))
}

/// The type a key blob names inside itself (its first length-prefixed string),
/// which must agree with the type the line declares.
fn blob_key_type(key_b64: &str) -> Option<String> {
    let blob = STANDARD.decode(key_b64).ok()?;
    let len = u32::from_be_bytes(blob.get(..4)?.try_into().ok()?) as usize;
    let name = blob.get(4..4usize.checked_add(len)?)?;
    String::from_utf8(name.to_vec()).ok()
}

fn base64_text(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// A host public key the person pasted, for a host a key scan cannot reach
/// (behind `ProxyJump` or `ProxyCommand`: SSM, bastions). Accepts `type base64
/// [comment]`, or the `host type base64` form `ssh-keyscan` and `known_hosts`
/// use (the host field is ignored: the pin is written for the host ssh
/// resolves). The key must decode, and the type it carries must be the type the
/// line says. Its fingerprint is what the person confirms.
pub fn parse_pasted_key(raw: &str) -> Result<ScannedKey, RunnerRefusal> {
    let refuse = |why: &str| {
        RunnerRefusal::new(
            Code::HostKeyUnknown,
            format!(
                "The host key you supplied was refused: {why}. Waylode never trusts a server on \
                 its first connection."
            ),
        )
    };
    let text = raw.trim();
    if text.is_empty() || text.len() > 4096 || text.chars().any(char::is_control) {
        return Err(refuse(
            "it is empty, too long, or has a line break or control character",
        ));
    }
    let parts: Vec<&str> = text.split_whitespace().collect();
    let is_type =
        |t: &str| (t.starts_with("ssh-") || t.starts_with("ecdsa-")) && !t.contains("-cert-");
    let (key_type, key_b64) = match parts[..] {
        [kind, b64, ..] if is_type(kind) => (kind, b64),
        [_, kind, b64, ..] if is_type(kind) => (kind, b64),
        _ => return Err(refuse("it is not a public key line")),
    };
    if !base64_text(key_b64) {
        return Err(refuse("the key is not base64"));
    }
    if blob_key_type(key_b64).as_deref() != Some(key_type) {
        return Err(refuse("the key does not decode to the type the line names"));
    }
    Ok(ScannedKey {
        fingerprint: fingerprint(key_b64)?,
        key_type: key_type.to_string(),
        key_b64: key_b64.to_string(),
    })
}

/// A host-certificate authority the person pinned for one runner. It widens
/// what the pin accepts from "this one key" to "any host certificate this CA
/// signs for this name"; see [`parse_host_ca`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCa {
    pub pattern: String,
    pub key_type: String,
    pub key_b64: String,
    /// `SHA256:<unpadded base64>` of the CA's public key.
    pub fingerprint: String,
}

/// Plain public-key types a certificate authority can be. A certificate type is
/// never one: a CA is a key, not a certificate.
const CA_KEY_TYPES: [&str; 5] = [
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
];

fn ca_refusal(why: &str) -> RunnerRefusal {
    RunnerRefusal::new(
        Code::InvalidConfig,
        format!("That host CA line was refused: {why}. Nothing was pinned."),
    )
}

/// Whether `pattern` is one literal name that is one of `names`. The breadth
/// rule, in one place: no wildcard, negation, hashed host or list, so a pin
/// can never name a host the person did not type. (A `*.example.com` fleet CA
/// is a decision for the owner, and would be added here.)
fn pattern_within(pattern: &str, names: &[String]) -> Result<(), &'static str> {
    if pattern.is_empty() || pattern.contains([',', '!', '*', '?', '|']) {
        return Err(
            "the host pattern must be one literal name, with no wildcard, list or negation",
        );
    }
    if !names.iter().any(|n| n.eq_ignore_ascii_case(pattern)) {
        return Err("the host pattern is not this runner's host or alias");
    }
    Ok(())
}

/// Validates the line the person supplied, `@cert-authority <host> <type>
/// <base64> [comment]`, for a runner whose lookup names are `names` (the
/// resolved host, its `[host]:port` form and the alias). One line; the marker
/// exactly; one literal host name that is one of `names`; a plain public-key
/// type from [`CA_KEY_TYPES`] whose key decodes to that type. The comment is
/// dropped. What is written is rebuilt from the parts ([`host_ca_line`]), never
/// the input.
///
/// Security impact: a CA pin widens what a pin accepts from "this one key" to
/// "any host certificate this CA signs for this name". It is opt-in and
/// human-granted (the caller confirms with the CA's fingerprint), the CA never
/// comes from the network, and it never makes a same-uid host a boundary.
pub fn parse_host_ca(line: &str, names: &[String]) -> Result<HostCa, RunnerRefusal> {
    let text = line.trim();
    if text.is_empty() || text.len() > 2048 || text.chars().any(char::is_control) {
        return Err(ca_refusal("it must be one line of at most 2048 characters"));
    }
    let parts: Vec<&str> = text.split_whitespace().collect();
    let [marker, pattern, key_type, key_b64, ..] = parts[..] else {
        return Err(ca_refusal(
            "it needs `@cert-authority <host> <key type> <public key>`",
        ));
    };
    if marker != "@cert-authority" {
        return Err(ca_refusal("it must start with @cert-authority"));
    }
    pattern_within(pattern, names).map_err(ca_refusal)?;
    if !CA_KEY_TYPES.contains(&key_type) {
        return Err(ca_refusal("the key type is not a plain public-key type"));
    }
    if !base64_text(key_b64) || blob_key_type(key_b64).as_deref() != Some(key_type) {
        return Err(ca_refusal(
            "the key does not decode to the type the line names",
        ));
    }
    Ok(HostCa {
        pattern: pattern.to_string(),
        key_type: key_type.to_string(),
        key_b64: key_b64.to_string(),
        fingerprint: fingerprint(key_b64)?,
    })
}

/// The `known_hosts` line a [`HostCa`] is written as.
pub fn host_ca_line(ca: &HostCa) -> String {
    format!(
        "@cert-authority {} {} {}\n",
        ca.pattern, ca.key_type, ca.key_b64
    )
}

/// The confirmation for a key the person pasted, shown before any connection.
pub fn supplied_key_message(alias: &str, host: &str, port: &str, key: &ScannedKey) -> String {
    format!(
        "Trust this key for the runner '{alias}'?\n\n\
         You supplied the host key of {host}:{port}. Waylode did not fetch it and will not scan \
         through a jump host or proxy:\n\n{key_type}\n{fingerprint}\n\n\
         Say yes only if this fingerprint is the one your provider's console or the machine \
         itself shows (on the machine: ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub). A \
         different key is refused afterwards, never replaced.",
        key_type = key.key_type,
        fingerprint = key.fingerprint,
    )
}

/// The confirmation for a host-certificate authority, shown before any
/// connection. It says what the grant is.
pub fn host_ca_message(alias: &str, ca: &HostCa) -> String {
    format!(
        "Trust this certificate authority for the runner '{alias}'?\n\n\
         {key_type}\n{fingerprint}\n\n\
         This accepts, without asking, any host certificate this authority signs for \
         '{pattern}', now and after the host is rebuilt. A plain key it has not certified is \
         still refused. Say yes only if this fingerprint is your own authority's: whoever holds \
         its private key can stand in for that host.",
        key_type = ca.key_type,
        fingerprint = ca.fingerprint,
        pattern = ca.pattern,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Generated with `ssh-keygen -t ed25519`; the fingerprint is `ssh-keygen -lf`'s.
    const KEY: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIHbDeR2z+y4DUQtPIqFQw7KpScT6ldoCgPKLYqRmpXJt";
    const KEY_FINGERPRINT: &str = "SHA256:1du51XbS2iM93jG0GybHe/gSsXwq0auILyUfZ0dzeSg";
    const OTHER: &str = "AAAAC3NzaC1lZDI1NTE5AAAAINO433JTa7WVDnZXmYOdA2EWsfSTN2Wh5VXySDKppUMC";

    #[test]
    fn fingerprint_matches_what_ssh_keygen_prints() {
        assert_eq!(fingerprint(KEY).unwrap(), KEY_FINGERPRINT);
        assert_eq!(fingerprint("%%%").unwrap_err().code, Code::HostKeyUnknown);
        assert_eq!(fingerprint("").unwrap_err().code, Code::HostKeyUnknown);
    }

    #[test]
    fn host_entry_brackets_a_port_that_is_not_22() {
        assert_eq!(host_entry("h.example", "22"), "h.example");
        assert_eq!(host_entry("127.0.0.1", "2222"), "[127.0.0.1]:2222");
    }

    #[test]
    fn scan_output_keeps_only_well_formed_key_lines() {
        let text = format!(
            "# h:22 SSH-2.0-OpenSSH\nh ssh-rsa AAAB\nh ssh-ed25519 {KEY}\nh ssh-dss AAAB\nh ssh-ed25519\nh ssh-ed25519 bad$key\n"
        );
        let keys = parse_keys(&text);
        assert_eq!(
            keys,
            vec![
                ("ssh-rsa".to_string(), "AAAB".to_string()),
                ("ssh-ed25519".to_string(), KEY.to_string())
            ]
        );
    }

    #[test]
    fn a_jump_host_or_proxy_command_cannot_be_scanned() {
        assert!(scan_refusal(b"user u\nproxyjump bastion\n").is_some());
        assert!(scan_refusal(b"user u\nproxycommand nc %h %p\n").is_some());
        assert!(scan_refusal(b"user u\nproxyjump none\n").is_none());
        assert!(scan_refusal(b"user u\nhostname h\n").is_none());
    }

    #[test]
    fn arguments_that_look_like_options_are_refused() {
        assert!(argument_safe("127.0.0.1"));
        assert!(argument_safe("[::1]"));
        assert!(!argument_safe("-oProxyCommand=x"));
        assert!(!argument_safe("host name"));
        assert!(!argument_safe(""));
    }

    #[test]
    fn a_different_key_of_the_same_type_is_a_disagreement() {
        let key = ScannedKey {
            key_type: "ssh-ed25519".into(),
            key_b64: KEY.into(),
            fingerprint: KEY_FINGERPRINT.into(),
        };
        let same = format!("[127.0.0.1]:2222 ssh-ed25519 {KEY}\n");
        let changed = format!("[127.0.0.1]:2222 ssh-ed25519 {OTHER}\n");
        let elsewhere = format!("other.host ssh-ed25519 {OTHER}\n");
        let other_type = format!("[127.0.0.1]:2222 ssh-rsa {OTHER}\n");
        assert!(!plain_disagreement(&same, "[127.0.0.1]:2222", &key));
        assert!(plain_disagreement(&changed, "[127.0.0.1]:2222", &key));
        assert!(!plain_disagreement(&elsewhere, "[127.0.0.1]:2222", &key));
        assert!(!plain_disagreement(&other_type, "[127.0.0.1]:2222", &key));
    }

    fn names() -> Vec<String> {
        vec![
            "[h.example]:2222".to_string(),
            "h.example".to_string(),
            "box".to_string(),
        ]
    }

    #[test]
    fn a_host_ca_line_is_validated_strictly_and_rebuilt_never_echoed() {
        let ok = format!("@cert-authority h.example ssh-ed25519 {KEY} my-ca comment");
        let ca = parse_host_ca(&ok, &names()).unwrap();
        assert_eq!(ca.pattern, "h.example");
        assert_eq!(ca.fingerprint, KEY_FINGERPRINT);
        assert_eq!(
            host_ca_line(&ca),
            format!("@cert-authority h.example ssh-ed25519 {KEY}\n"),
            "the comment is dropped: what is written is rebuilt from the parts"
        );
        // The bracketed form for a non-default port, and the alias, are the runner's names too.
        assert!(parse_host_ca(
            &format!("@cert-authority [h.example]:2222 ssh-ed25519 {KEY}"),
            &names()
        )
        .is_ok());
        assert!(parse_host_ca(&format!("@cert-authority BOX ssh-ed25519 {KEY}"), &names()).is_ok());

        let bad_blob_type = format!("@cert-authority h.example ssh-rsa {KEY}");
        let too_long = format!(
            "@cert-authority h.example ssh-ed25519 {KEY} {}",
            "x".repeat(2100)
        );
        let cases: [(&str, String); 16] = [
            ("empty", String::new()),
            (
                "two lines",
                format!("{ok}\n@cert-authority h.example ssh-ed25519 {KEY}"),
            ),
            (
                "a control character",
                format!("@cert-authority h.example ssh-ed25519 {KEY}\u{7}"),
            ),
            ("too long", too_long),
            ("no marker", format!("h.example ssh-ed25519 {KEY}")),
            (
                "a wrong marker",
                format!("cert-authority h.example ssh-ed25519 {KEY}"),
            ),
            ("no key", "@cert-authority h.example".to_string()),
            (
                "a bare wildcard",
                format!("@cert-authority * ssh-ed25519 {KEY}"),
            ),
            (
                "a domain wildcard",
                format!("@cert-authority *.example ssh-ed25519 {KEY}"),
            ),
            (
                "a question mark",
                format!("@cert-authority h.exampl? ssh-ed25519 {KEY}"),
            ),
            (
                "a list",
                format!("@cert-authority h.example,other.example ssh-ed25519 {KEY}"),
            ),
            (
                "a negation",
                format!("@cert-authority !h.example ssh-ed25519 {KEY}"),
            ),
            (
                "another host",
                format!("@cert-authority other.example ssh-ed25519 {KEY}"),
            ),
            (
                "a certificate type",
                format!("@cert-authority h.example ssh-ed25519-cert-v01@openssh.com {KEY}"),
            ),
            (
                "an unknown type",
                format!("@cert-authority h.example ssh-dss {KEY}"),
            ),
            ("a type that is not the key's", bad_blob_type),
        ];
        for (what, line) in &cases {
            let error = parse_host_ca(line, &names()).expect_err(what);
            assert_eq!(error.code, Code::InvalidConfig, "{what}");
        }
        assert!(parse_host_ca("@cert-authority h.example ssh-ed25519 %%%", &names()).is_err());
    }

    #[test]
    fn a_pasted_key_is_checked_and_shows_its_fingerprint() {
        for line in [
            format!("ssh-ed25519 {KEY}"),
            format!("ssh-ed25519 {KEY} root@ip-10-0-0-1"),
            format!("  ssh-ed25519 {KEY}\n"),
            // The host-prefixed form `ssh-keyscan` prints.
            format!("10.0.0.1 ssh-ed25519 {KEY}"),
        ] {
            let key = parse_pasted_key(&line).unwrap();
            assert_eq!(
                (key.key_type.as_str(), key.key_b64.as_str()),
                ("ssh-ed25519", KEY)
            );
            assert_eq!(key.fingerprint, KEY_FINGERPRINT);
            assert!(supplied_key_message("box", "h.example", "22", &key).contains(KEY_FINGERPRINT));
        }
        for line in [
            String::new(),
            "not-a-valid-key".to_string(),
            format!("ssh-ed25519 {KEY}\nssh-ed25519 {OTHER}"),
            format!("ssh-ed25519-cert-v01@openssh.com {KEY}"),
            "ssh-ed25519 %%%".to_string(),
            // A key whose own type is not the type the line says.
            format!("ssh-rsa {KEY}"),
            format!("@cert-authority h.example ssh-ed25519 {KEY}"),
        ] {
            assert_eq!(
                parse_pasted_key(&line).unwrap_err().code,
                Code::HostKeyUnknown,
                "{line:?}"
            );
        }
        // Two different keys have two different fingerprints: the one shown is the key's own.
        assert_ne!(
            parse_pasted_key(&format!("ssh-ed25519 {OTHER}"))
                .unwrap()
                .fingerprint,
            KEY_FINGERPRINT
        );
    }

    #[test]
    fn a_scan_refusal_tells_the_person_to_paste_the_key() {
        let why = scan_refusal(b"user u\nproxyjump bastion\n").unwrap();
        assert!(why.contains("Paste its public key"), "{why}");
    }

    #[cfg(unix)]
    #[test]
    fn known_hosts_has_entry_uses_local_ssh_keygen_without_revoked_false_positives() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let fake_ssh = dir.path().join("ssh");
        std::fs::write(&fake_ssh, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let fake_keygen = dir.path().join("ssh-keygen");
        std::fs::write(
            &fake_keygen,
            "#!/bin/sh\n# Minimal fake ssh-keygen -F <entry> -f <file>\nentry=$2\nfile=$4\ngrep -F \"$entry \" \"$file\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_keygen, std::fs::Permissions::from_mode(0o755)).unwrap();

        let kh = dir.path().join("known_hosts");
        std::fs::write(
            &kh,
            format!(
                "present.example ssh-ed25519 {KEY}\n\
                 @revoked revoked.example ssh-ed25519 {OTHER}\n"
            ),
        )
        .unwrap();

        let env = SshEnv {
            ssh: fake_ssh,
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        };
        let config = format!("userknownhostsfile {}\n", kh.display());

        assert!(known_hosts_has_entry(
            &env,
            config.as_bytes(),
            "present.example",
            "22"
        ));
        assert!(!known_hosts_has_entry(
            &env,
            config.as_bytes(),
            "missing.example",
            "22"
        ));
        assert!(!known_hosts_has_entry(
            &env,
            config.as_bytes(),
            "revoked.example",
            "22"
        ));
        assert!(!known_hosts_has_entry(
            &env,
            config.as_bytes(),
            "-oProxyCommand=x",
            "22"
        ));
    }
}

#[cfg(test)]
mod pinned_fingerprint_tests {
    use super::*;
    // Only the Unix-gated cases below spawn a child.
    #[cfg_attr(not(unix), allow(unused_imports))]
    use crate::procguard::LockedSpawn;

    /// Not real keys: a well-formed `ssh-ed25519` blob around 32 filler bytes.
    fn key(fill: u8) -> String {
        let mut blob = vec![0, 0, 0, 11];
        blob.extend_from_slice(b"ssh-ed25519");
        blob.extend_from_slice(&[0, 0, 0, 32]);
        blob.extend_from_slice(&[fill; 32]);
        STANDARD.encode(blob)
    }

    fn pins(text: &str) -> Result<Vec<String>, RunnerRefusal> {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("known_hosts");
        std::fs::write(&path, text).unwrap();
        pinned_fingerprints(&path)
    }

    #[test]
    fn pins_are_read_as_a_sorted_set_of_fingerprints() {
        let (key_a, key_b) = (key(1), key(2));
        let a = fingerprint(&key_a).unwrap();
        let b = fingerprint(&key_b).unwrap();
        let set = pins(&format!(
            "# a comment\n\nmini ssh-ed25519 {key_b}\n[mini.test]:22 ssh-ed25519 {key_a}\nmini ssh-ed25519 {key_a}\n"
        ))
        .unwrap();
        let mut expected = vec![a.clone(), b];
        expected.sort();
        assert_eq!(set, expected, "sorted, and a repeated key counts once");
        assert!(a.starts_with("SHA256:"));
    }

    #[test]
    fn a_ca_pin_contributes_its_key_and_a_revoked_key_nothing() {
        let (key_a, key_b) = (key(1), key(2));
        let ca = pins(&format!("@cert-authority mini ssh-ed25519 {key_a}\n")).unwrap();
        assert_eq!(ca, vec![fingerprint(&key_a).unwrap()]);
        let revoked = pins(&format!("@revoked mini ssh-ed25519 {key_b}\n")).unwrap();
        assert!(revoked.is_empty());
    }

    #[test]
    fn a_file_that_cannot_be_read_in_full_is_an_error_never_a_shorter_set() {
        assert!(pins("mini ssh-ed25519\n").is_err(), "a short line");
        assert!(pins("mini ssh-ed25519 not*base64\n").is_err(), "a bad key");
        assert!(pinned_fingerprints(Path::new("/nonexistent/known_hosts")).is_err());
        let big = "# x\n".repeat(20_000);
        assert!(pins(&big).is_err(), "past the bound");
    }

    #[cfg(unix)]
    #[test]
    fn lookup_user_known_hosts_extracts_plain_and_hashed_keys_and_rejects_missing() {
        let dir = tempfile::TempDir::new().unwrap();
        let ssh_keygen = Path::new("/usr/bin/ssh-keygen");
        if !ssh_keygen.is_file() {
            return;
        }
        let fake_ssh = dir.path().join("ssh");
        std::fs::write(&fake_ssh, "#!/bin/sh\nexit 0\n").unwrap();
        std::os::unix::fs::symlink(ssh_keygen, dir.path().join("ssh-keygen")).unwrap();

        let kh = dir.path().join("known_hosts");
        let k1 = key(7);
        let k2 = key(8);
        std::fs::write(
            &kh,
            format!(
                "dev.example.com ssh-ed25519 {k1}\n@revoked dev.example.com ssh-ed25519 {k2}\n"
            ),
        )
        .unwrap();

        let env = SshEnv {
            ssh: fake_ssh,
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        };
        let cfg = format!("userknownhostsfile {}\n", kh.display());
        let pinned = lookup_user_known_hosts(&env, cfg.as_bytes(), "dev.example.com", "22")
            .expect("plain known_hosts entry matched");
        assert_eq!(pinned, format!("dev.example.com ssh-ed25519 {k1}\n"));

        // Hash the known_hosts file with real ssh-keygen -H and verify lookup still succeeds.
        let status = std::process::Command::new(ssh_keygen)
            .args(["-H", "-f", kh.to_str().unwrap()])
            .status_locked()
            .unwrap();
        assert!(status.success());
        let pinned_hashed = lookup_user_known_hosts(&env, cfg.as_bytes(), "dev.example.com", "22")
            .expect("hashed known_hosts entry matched");
        assert_eq!(pinned_hashed, format!("dev.example.com ssh-ed25519 {k1}\n"));

        // Missing host fails closed with HostKeyUnknown.
        let missing = lookup_user_known_hosts(&env, cfg.as_bytes(), "other.example.com", "22")
            .expect_err("missing host must fail");
        assert_eq!(missing.code, Code::HostKeyUnknown);
    }
}
