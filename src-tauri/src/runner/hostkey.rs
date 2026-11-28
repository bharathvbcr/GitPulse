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
fn scan_refusal(config_stdout: &[u8]) -> Option<String> {
    for line in String::from_utf8_lossy(config_stdout).lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let value = value.trim();
        if matches!(key, "proxyjump" | "proxycommand") && !value.is_empty() && value != "none" {
            return Some(format!(
                "This host is reached through {key}, which a key scan cannot follow, so Waylode \
                 cannot fetch its key for you. Add its key yourself (for example from the \
                 provider's console) when you add the runner."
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
                if path.is_absolute() && path.is_file() {
                    files.push(path);
                }
            }
        }
    }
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
}
