// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Validated `--via` arbitrary jump transport abstraction.
//!
//! Supports streaming structured agent / daemon protocols over clean
//! stdin/stdout pipes (no TTY allocation, no local shell interpolation) via:
//! - `ssh`
//! - `fly ssh console`
//! - `wsl.exe`
//! - `kubectl exec`
//! - `docker exec`
//! - `podman exec`

use super::{
    build_common_options, default_ssh_path, scrubbed_env_names_from, sh_quote_posix,
    valid_remote_dir, valid_ssh_destination, DEFAULT_CONTROL_PERSIST_SECS, KEEPALIVE_SSH_OPTIONS,
};
use crate::runner::error::{Code, RunnerRefusal};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Validated `--via` transport endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ViaTransport {
    Ssh {
        destination: String,
        #[serde(default)]
        config_file: Option<PathBuf>,
        #[serde(default)]
        known_hosts_file: Option<PathBuf>,
    },
    FlySshConsole {
        app: String,
        #[serde(default)]
        region: Option<String>,
        #[serde(default)]
        machine_id: Option<String>,
    },
    Wsl {
        distro: String,
        #[serde(default)]
        user: Option<String>,
    },
    KubectlExec {
        pod: String,
        #[serde(default)]
        namespace: Option<String>,
        #[serde(default)]
        container: Option<String>,
        #[serde(default)]
        context: Option<String>,
    },
    DockerExec {
        container: String,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        workdir: Option<String>,
    },
    PodmanExec {
        container: String,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        workdir: Option<String>,
    },
}

/// Concrete validated argv specification ready to be executed through the
/// gated process seam (`runner::ssh` or `engine::process`) over clean pipes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    /// Always `true`: stdin/stdout are clean non-TTY streams.
    pub stdio_clean: bool,
    /// Environment names that must be removed from the child process.
    pub scrubbed_env: Vec<String>,
    /// Suppress console window flashes on Windows (`CREATE_NO_WINDOW`).
    pub windows_no_window: bool,
}

impl ViaTransport {
    /// Constructs a validated OCI exec transport for `"docker"` or `"podman"`.
    pub fn oci_exec(
        runtime: &str,
        container: String,
        user: Option<String>,
        workdir: Option<String>,
    ) -> Result<Self, RunnerRefusal> {
        let transport = match runtime {
            "docker" => Self::DockerExec {
                container,
                user,
                workdir,
            },
            "podman" => Self::PodmanExec {
                container,
                user,
                workdir,
            },
            other => {
                return Err(invalid(format!(
                    "Unsupported OCI runtime '{other}'; expected 'podman' or 'docker'."
                )));
            }
        };
        transport.validate()?;
        Ok(transport)
    }

    /// Human-readable transport kind identifier.
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Ssh { .. } => "ssh",
            Self::FlySshConsole { .. } => "fly_ssh_console",
            Self::Wsl { .. } => "wsl",
            Self::KubectlExec { .. } => "kubectl_exec",
            Self::DockerExec { .. } => "docker_exec",
            Self::PodmanExec { .. } => "podman_exec",
        }
    }

    /// Strictly validates every field before constructing any argv.
    pub fn validate(&self) -> Result<(), RunnerRefusal> {
        match self {
            Self::Ssh {
                destination,
                config_file,
                known_hosts_file,
            } => {
                if !valid_ssh_destination(destination) {
                    return Err(invalid("Invalid SSH destination in --via transport."));
                }
                if let Some(cfg) = config_file {
                    validate_local_file_path(cfg, "SSH config file")?;
                }
                if let Some(kh) = known_hosts_file {
                    super::format_known_hosts_option(kh)?;
                }
                Ok(())
            }
            Self::FlySshConsole {
                app,
                region,
                machine_id,
            } => {
                if !is_fly_app_name(app) {
                    return Err(invalid("Invalid Fly.io app name in --via transport."));
                }
                if let Some(r) = region {
                    if !is_safe_token(r, 16) {
                        return Err(invalid("Invalid Fly.io region in --via transport."));
                    }
                }
                if let Some(m) = machine_id {
                    if !is_safe_token(m, 64) {
                        return Err(invalid("Invalid Fly.io machine id in --via transport."));
                    }
                }
                Ok(())
            }
            Self::Wsl { distro, user } => {
                if !is_safe_token(distro, 64) {
                    return Err(invalid("Invalid WSL distro name in --via transport."));
                }
                if let Some(u) = user {
                    if !is_posix_user(u) {
                        return Err(invalid("Invalid WSL user in --via transport."));
                    }
                }
                Ok(())
            }
            Self::KubectlExec {
                pod,
                namespace,
                container,
                context,
            } => {
                if !is_k8s_identifier(pod) {
                    return Err(invalid("Invalid Kubernetes pod name in --via transport."));
                }
                if let Some(ns) = namespace {
                    if !is_k8s_identifier(ns) {
                        return Err(invalid("Invalid Kubernetes namespace in --via transport."));
                    }
                }
                if let Some(ctr) = container {
                    if !is_k8s_identifier(ctr) {
                        return Err(invalid(
                            "Invalid Kubernetes container name in --via transport.",
                        ));
                    }
                }
                if let Some(ctx) = context {
                    if !is_safe_k8s_context(ctx) {
                        return Err(invalid("Invalid Kubernetes context in --via transport."));
                    }
                }
                Ok(())
            }
            Self::DockerExec {
                container,
                user,
                workdir,
            } => validate_container_exec("Docker", container, user.as_deref(), workdir.as_deref()),
            Self::PodmanExec {
                container,
                user,
                workdir,
            } => validate_container_exec("Podman", container, user.as_deref(), workdir.as_deref()),
        }
    }

    /// Builds a validated, non-TTY stdin/stdout pipe command executing
    /// `remote_argv` across this transport.
    pub fn build_pipe_command(
        &self,
        remote_argv: &[String],
    ) -> Result<TransportCommandSpec, RunnerRefusal> {
        self.validate()?;
        if remote_argv.is_empty() {
            return Err(invalid("Remote command argv cannot be empty."));
        }
        for arg in remote_argv {
            if arg.contains('\0') {
                return Err(invalid("Remote command argv contains a NUL byte."));
            }
        }

        let scrubbed_env = scrubbed_env_names_from(std::env::vars_os().map(|(k, _)| k));
        match self {
            Self::Ssh {
                destination,
                config_file,
                known_hosts_file,
            } => {
                let mut args = build_common_options(
                    config_file.as_deref(),
                    known_hosts_file.as_deref(),
                    None,
                    DEFAULT_CONTROL_PERSIST_SECS,
                )?;
                args.push("-o".into());
                args.push("BatchMode=yes".into());
                for opt in KEEPALIVE_SSH_OPTIONS {
                    args.push("-o".into());
                    args.push(opt.into());
                }
                args.push("-T".into());
                args.push("--".into());
                args.push(destination.clone());
                args.push(posix_exec_string(remote_argv));
                Ok(TransportCommandSpec {
                    program: default_ssh_path().to_string_lossy().into_owned(),
                    args,
                    stdio_clean: true,
                    scrubbed_env,
                    windows_no_window: true,
                })
            }
            Self::FlySshConsole {
                app,
                region,
                machine_id,
            } => {
                let mut args = vec!["ssh".into(), "console".into(), "-a".into(), app.clone()];
                if let Some(r) = region {
                    args.push("-r".into());
                    args.push(r.clone());
                }
                if let Some(m) = machine_id {
                    args.push("--machine".into());
                    args.push(m.clone());
                }
                args.push("-C".into());
                args.push(posix_exec_string(remote_argv));
                Ok(TransportCommandSpec {
                    program: "fly".into(),
                    args,
                    stdio_clean: true,
                    scrubbed_env,
                    windows_no_window: true,
                })
            }
            Self::Wsl { distro, user } => {
                let mut args = vec!["-d".into(), distro.clone()];
                if let Some(u) = user {
                    args.push("-u".into());
                    args.push(u.clone());
                }
                args.push("--".into());
                args.extend(remote_argv.iter().cloned());
                Ok(TransportCommandSpec {
                    program: "wsl.exe".into(),
                    args,
                    stdio_clean: true,
                    scrubbed_env,
                    windows_no_window: true,
                })
            }
            Self::KubectlExec {
                pod,
                namespace,
                container,
                context,
            } => {
                let mut args = Vec::new();
                if let Some(ctx) = context {
                    args.push("--context".into());
                    args.push(ctx.clone());
                }
                if let Some(ns) = namespace {
                    args.push("-n".into());
                    args.push(ns.clone());
                }
                args.push("exec".into());
                // `-i` without `-t` keeps stdin/stdout clean for binary/NDJSON streams.
                args.push("-i".into());
                args.push(pod.clone());
                if let Some(ctr) = container {
                    args.push("-c".into());
                    args.push(ctr.clone());
                }
                args.push("--".into());
                args.extend(remote_argv.iter().cloned());
                Ok(TransportCommandSpec {
                    program: "kubectl".into(),
                    args,
                    stdio_clean: true,
                    scrubbed_env,
                    windows_no_window: true,
                })
            }
            Self::DockerExec {
                container,
                user,
                workdir,
            } => Ok(build_container_exec_spec(
                "docker",
                container,
                user.as_deref(),
                workdir.as_deref(),
                remote_argv,
                scrubbed_env,
            )),
            Self::PodmanExec {
                container,
                user,
                workdir,
            } => Ok(build_container_exec_spec(
                "podman",
                container,
                user.as_deref(),
                workdir.as_deref(),
                remote_argv,
                scrubbed_env,
            )),
        }
    }

    /// Parses a whitespace-separated `--via` transport specification string
    /// (never invoking a shell) into a validated [`ViaTransport`].
    pub fn parse_via_spec(spec: &str) -> Result<Self, RunnerRefusal> {
        let tokens = split_argv_strict(spec)?;
        Self::parse_cli_tokens(&tokens)
    }

    /// Parses pre-tokenized `--via` argv tokens into a validated [`ViaTransport`].
    pub fn parse_cli_tokens(tokens: &[String]) -> Result<Self, RunnerRefusal> {
        let Some((head, tail)) = tokens.split_first() else {
            return Err(invalid("--via transport specification cannot be empty."));
        };
        let via = match head.as_str() {
            "ssh" => parse_ssh_tokens(tail)?,
            "fly" | "flyctl" => parse_fly_tokens(tail)?,
            "wsl" | "wsl.exe" => parse_wsl_tokens(tail)?,
            "kubectl" => parse_kubectl_tokens(tail)?,
            "docker" => parse_container_exec_tokens("docker", tail)?,
            "podman" => parse_container_exec_tokens("podman", tail)?,
            other => {
                return Err(invalid(format!(
                    "Unsupported --via transport '{other}'. Supported transports: ssh, \
                     fly ssh console, wsl.exe, kubectl exec, docker exec, podman exec."
                )));
            }
        };
        via.validate()?;
        Ok(via)
    }
}

pub(crate) fn posix_exec_string(remote_argv: &[String]) -> String {
    let mut parts = Vec::with_capacity(remote_argv.len() + 1);
    parts.push("exec".to_string());
    for arg in remote_argv {
        parts.push(sh_quote_posix(arg));
    }
    parts.join(" ")
}

fn split_argv_strict(input: &str) -> Result<Vec<String>, RunnerRefusal> {
    if input.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return Err(invalid(
            "--via transport contains disallowed control bytes.",
        ));
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '\'' | '"') => quote = Some(ch),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            (None, ';' | '|' | '&' | '`' | '$' | '<' | '>') => {
                return Err(invalid(
                    "--via transport rejects shell metacharacters; pass argv tokens only.",
                ));
            }
            (None, c) => current.push(c),
        }
    }
    if quote.is_some() {
        return Err(invalid("--via transport has an unclosed quote."));
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    Ok(tokens)
}

fn parse_ssh_tokens(tail: &[String]) -> Result<ViaTransport, RunnerRefusal> {
    let mut config_file = None;
    let mut dest = None;
    let mut i = 0;
    while i < tail.len() {
        match tail[i].as_str() {
            "-F" => {
                i += 1;
                let val = tail
                    .get(i)
                    .ok_or_else(|| invalid("Missing value for ssh -F in --via."))?;
                config_file = Some(PathBuf::from(val));
            }
            "--" => {
                i += 1;
                if let Some(val) = tail.get(i) {
                    if dest.replace(val.clone()).is_some() {
                        return Err(invalid("Multiple SSH destinations in --via."));
                    }
                }
            }
            flag if flag.starts_with('-') => {
                return Err(invalid(format!(
                    "Disallowed ssh flag '{flag}' in --via; security options are managed by Waylode."
                )));
            }
            val => {
                if dest.replace(val.to_string()).is_some() {
                    return Err(invalid("Multiple SSH destinations in --via."));
                }
            }
        }
        i += 1;
    }
    let destination = dest.ok_or_else(|| invalid("Missing SSH destination in --via."))?;
    Ok(ViaTransport::Ssh {
        destination,
        config_file,
        known_hosts_file: None,
    })
}

fn parse_fly_tokens(tail: &[String]) -> Result<ViaTransport, RunnerRefusal> {
    if tail.len() < 2 || tail[0] != "ssh" || tail[1] != "console" {
        return Err(invalid(
            "Fly.io --via transport must start with 'fly ssh console'.",
        ));
    }
    let mut app = None;
    let mut region = None;
    let mut machine_id = None;
    let mut i = 2;
    while i < tail.len() {
        match tail[i].as_str() {
            "-a" | "--app" => {
                i += 1;
                app = Some(
                    tail.get(i)
                        .ok_or_else(|| invalid("Missing value for fly -a/--app."))?
                        .clone(),
                );
            }
            "-r" | "--region" => {
                i += 1;
                region = Some(
                    tail.get(i)
                        .ok_or_else(|| invalid("Missing value for fly -r/--region."))?
                        .clone(),
                );
            }
            "--machine" => {
                i += 1;
                machine_id = Some(
                    tail.get(i)
                        .ok_or_else(|| invalid("Missing value for fly --machine."))?
                        .clone(),
                );
            }
            other => {
                return Err(invalid(format!(
                    "Unsupported argument '{other}' in 'fly ssh console' --via."
                )));
            }
        }
        i += 1;
    }
    let app = app.ok_or_else(|| invalid("Missing -a/--app for 'fly ssh console' --via."))?;
    Ok(ViaTransport::FlySshConsole {
        app,
        region,
        machine_id,
    })
}

fn parse_wsl_tokens(tail: &[String]) -> Result<ViaTransport, RunnerRefusal> {
    let mut distro = None;
    let mut user = None;
    let mut i = 0;
    while i < tail.len() {
        match tail[i].as_str() {
            "-d" | "--distribution" => {
                i += 1;
                distro = Some(
                    tail.get(i)
                        .ok_or_else(|| invalid("Missing value for wsl -d/--distribution."))?
                        .clone(),
                );
            }
            "-u" | "--user" => {
                i += 1;
                user = Some(
                    tail.get(i)
                        .ok_or_else(|| invalid("Missing value for wsl -u/--user."))?
                        .clone(),
                );
            }
            other => {
                return Err(invalid(format!(
                    "Unsupported argument '{other}' in wsl.exe --via."
                )));
            }
        }
        i += 1;
    }
    let distro = distro.ok_or_else(|| invalid("Missing -d <distro> for wsl.exe --via."))?;
    Ok(ViaTransport::Wsl { distro, user })
}

fn parse_kubectl_tokens(tail: &[String]) -> Result<ViaTransport, RunnerRefusal> {
    let mut saw_exec = false;
    let mut namespace = None;
    let mut container = None;
    let mut context = None;
    let mut pod = None;
    let mut i = 0;
    while i < tail.len() {
        match tail[i].as_str() {
            "exec" if !saw_exec => saw_exec = true,
            "-n" | "--namespace" => {
                i += 1;
                namespace = Some(
                    tail.get(i)
                        .ok_or_else(|| invalid("Missing value for kubectl -n/--namespace."))?
                        .clone(),
                );
            }
            "-c" | "--container" => {
                i += 1;
                container = Some(
                    tail.get(i)
                        .ok_or_else(|| invalid("Missing value for kubectl -c/--container."))?
                        .clone(),
                );
            }
            "--context" => {
                i += 1;
                context = Some(
                    tail.get(i)
                        .ok_or_else(|| invalid("Missing value for kubectl --context."))?
                        .clone(),
                );
            }
            "-i" | "--stdin" => {}
            flag if flag.starts_with('-') => {
                return Err(invalid(format!(
                    "Unsupported flag '{flag}' in kubectl exec --via."
                )));
            }
            val if saw_exec => {
                if pod.replace(val.to_string()).is_some() {
                    return Err(invalid("Multiple pod names in kubectl exec --via."));
                }
            }
            other => {
                return Err(invalid(format!(
                    "Unexpected token '{other}' before 'exec' in kubectl --via."
                )));
            }
        }
        i += 1;
    }
    if !saw_exec {
        return Err(invalid("kubectl --via transport must include 'exec'."));
    }
    let pod = pod.ok_or_else(|| invalid("Missing pod name in kubectl exec --via."))?;
    Ok(ViaTransport::KubectlExec {
        pod,
        namespace,
        container,
        context,
    })
}

fn validate_container_exec(
    label: &str,
    container: &str,
    user: Option<&str>,
    workdir: Option<&str>,
) -> Result<(), RunnerRefusal> {
    if !is_docker_container(container) {
        return Err(invalid(format!(
            "Invalid {label} container in --via transport."
        )));
    }
    if let Some(u) = user {
        if !is_docker_user(u) {
            return Err(invalid(format!("Invalid {label} user in --via transport.")));
        }
    }
    if let Some(dir) = workdir {
        if !valid_remote_dir(dir) {
            return Err(invalid(format!(
                "Invalid {label} workdir in --via transport."
            )));
        }
    }
    Ok(())
}

fn build_container_exec_spec(
    program: &str,
    container: &str,
    user: Option<&str>,
    workdir: Option<&str>,
    remote_argv: &[String],
    scrubbed_env: Vec<String>,
) -> TransportCommandSpec {
    let mut args = vec!["exec".into(), "-i".into()];
    if let Some(u) = user {
        args.push("-u".into());
        args.push(u.to_string());
    }
    if let Some(dir) = workdir {
        args.push("-w".into());
        args.push(dir.to_string());
    }
    args.push(container.to_string());
    args.extend(remote_argv.iter().cloned());
    TransportCommandSpec {
        program: program.into(),
        args,
        stdio_clean: true,
        scrubbed_env,
        windows_no_window: true,
    }
}

fn parse_container_exec_tokens(
    runtime: &str,
    tail: &[String],
) -> Result<ViaTransport, RunnerRefusal> {
    if tail.first().map(String::as_str) != Some("exec") {
        return Err(invalid(format!(
            "Container --via transport must start with '{runtime} exec'."
        )));
    }
    let mut user = None;
    let mut workdir = None;
    let mut container = None;
    let mut i = 1;
    while i < tail.len() {
        match tail[i].as_str() {
            "-u" | "--user" => {
                i += 1;
                user = Some(
                    tail.get(i)
                        .ok_or_else(|| invalid(format!("Missing value for {runtime} -u/--user.")))?
                        .clone(),
                );
            }
            "-w" | "--workdir" => {
                i += 1;
                workdir = Some(
                    tail.get(i)
                        .ok_or_else(|| {
                            invalid(format!("Missing value for {runtime} -w/--workdir."))
                        })?
                        .clone(),
                );
            }
            "-i" | "--interactive" => {}
            flag if flag.starts_with('-') => {
                return Err(invalid(format!(
                    "Unsupported flag '{flag}' in {runtime} exec --via."
                )));
            }
            val => {
                if container.replace(val.to_string()).is_some() {
                    return Err(invalid(format!(
                        "Multiple container names in {runtime} exec --via."
                    )));
                }
            }
        }
        i += 1;
    }
    let container = container
        .ok_or_else(|| invalid(format!("Missing container name in {runtime} exec --via.")))?;
    ViaTransport::oci_exec(runtime, container, user, workdir)
}

fn invalid(msg: impl Into<String>) -> RunnerRefusal {
    RunnerRefusal::new(Code::InvalidConfig, msg)
}

fn validate_local_file_path(path: &std::path::Path, label: &str) -> Result<(), RunnerRefusal> {
    let Some(text) = path.to_str() else {
        return Err(invalid(format!("{label} is not valid UTF-8.")));
    };
    if text.is_empty() || text.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return Err(invalid(format!(
            "{label} contains disallowed control bytes."
        )));
    }
    Ok(())
}

fn is_safe_token(s: &str, max_len: usize) -> bool {
    !s.is_empty()
        && s.len() <= max_len
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_fly_app_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_posix_user(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_k8s_identifier(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 253
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

fn is_safe_k8s_context(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 253
        && !s.starts_with('-')
        && bytes.iter().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b':' | b'@' | b'/')
        })
}

fn is_docker_container(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn is_docker_user(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_builds_all_five_via_transports() {
        let remote = vec!["waylode-ptyd".to_string(), "--stdio".to_string()];

        let ssh = ViaTransport::parse_via_spec("ssh dev@box-01").unwrap();
        let ssh_cmd = ssh.build_pipe_command(&remote).unwrap();
        assert!(ssh_cmd.stdio_clean);
        assert!(ssh_cmd.args.contains(&"-T".to_string()));
        assert!(ssh_cmd
            .args
            .contains(&"StrictHostKeyChecking=yes".to_string()));
        assert!(ssh_cmd.args.contains(&"BatchMode=yes".to_string()));
        let sep = ssh_cmd.args.iter().position(|a| a == "--").unwrap();
        assert_eq!(ssh_cmd.args[sep + 1], "dev@box-01");
        assert_eq!(ssh_cmd.args[sep + 2], "exec 'waylode-ptyd' '--stdio'");

        let fly = ViaTransport::parse_via_spec("fly ssh console -a my-app -r iad").unwrap();
        let fly_cmd = fly.build_pipe_command(&remote).unwrap();
        assert_eq!(fly_cmd.program, "fly");
        assert_eq!(
            fly_cmd.args,
            vec![
                "ssh",
                "console",
                "-a",
                "my-app",
                "-r",
                "iad",
                "-C",
                "exec 'waylode-ptyd' '--stdio'"
            ]
        );

        let wsl = ViaTransport::parse_via_spec("wsl.exe -d Ubuntu-24.04 -u dev").unwrap();
        let wsl_cmd = wsl.build_pipe_command(&remote).unwrap();
        assert_eq!(wsl_cmd.program, "wsl.exe");
        assert_eq!(
            wsl_cmd.args,
            vec![
                "-d",
                "Ubuntu-24.04",
                "-u",
                "dev",
                "--",
                "waylode-ptyd",
                "--stdio"
            ]
        );

        let kube = ViaTransport::parse_via_spec(
            "kubectl --context prod-east -n agents exec my-pod -c worker",
        )
        .unwrap();
        let kube_cmd = kube.build_pipe_command(&remote).unwrap();
        assert_eq!(kube_cmd.program, "kubectl");
        assert_eq!(
            kube_cmd.args,
            vec![
                "--context",
                "prod-east",
                "-n",
                "agents",
                "exec",
                "-i",
                "my-pod",
                "-c",
                "worker",
                "--",
                "waylode-ptyd",
                "--stdio"
            ]
        );
        assert!(!kube_cmd.args.contains(&"-t".to_string()));

        let docker =
            ViaTransport::parse_via_spec("docker exec -u 1000:1000 -w /work dev-ctr").unwrap();
        let docker_cmd = docker.build_pipe_command(&remote).unwrap();
        assert_eq!(docker_cmd.program, "docker");
        assert_eq!(
            docker_cmd.args,
            vec![
                "exec",
                "-i",
                "-u",
                "1000:1000",
                "-w",
                "/work",
                "dev-ctr",
                "waylode-ptyd",
                "--stdio"
            ]
        );

        let podman =
            ViaTransport::parse_via_spec("podman exec -u waylode -w /home/waylode/workspace wl-1")
                .unwrap();
        assert_eq!(podman.kind_name(), "podman_exec");
        let podman_cmd = podman.build_pipe_command(&remote).unwrap();
        assert_eq!(podman_cmd.program, "podman");
        assert!(podman_cmd.stdio_clean);
        assert_eq!(
            podman_cmd.args,
            vec![
                "exec",
                "-i",
                "-u",
                "waylode",
                "-w",
                "/home/waylode/workspace",
                "wl-1",
                "waylode-ptyd",
                "--stdio"
            ]
        );
        assert!(!podman_cmd.args.contains(&"-t".to_string()));
        assert!(ViaTransport::oci_exec("runc", "wl-1".into(), None, None).is_err());
    }

    #[test]
    fn via_parser_refuses_shell_injection_and_disallowed_flags() {
        for bad in [
            "",
            "sh -c 'evil'",
            "ssh -oProxyCommand=evil box",
            "ssh box; rm -rf /",
            "ssh box | cat",
            "fly ssh console -a bad_app_name",
            "wsl.exe -d -evil",
            "kubectl exec -t my-pod",
            "docker exec --privileged ctr",
            "podman exec --privileged ctr",
            "podman run -d ctr",
            "ssh 'unclosed",
        ] {
            assert!(
                ViaTransport::parse_via_spec(bad).is_err(),
                "expected refusal for {bad:?}"
            );
        }
    }
}
