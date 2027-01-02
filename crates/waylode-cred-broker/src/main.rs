// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `waylode-cred-broker` — per-VM ephemeral in-memory credential broker.
//!
//! Reads a sealed JSON credential bundle once at startup from `--stdin` or
//! `--bundle-fd <N>`, stores all secrets purely in memory (`Zeroizing` buffers
//! with best-effort `mlockall`), binds a `0600` Unix domain socket inside a
//! `0700` runtime directory, and serves authorized callers verified by
//! `SO_PEERCRED` + executable/role policy until `SIGTERM` or `SIGINT`.

#[cfg(unix)]
fn main() {
    use std::collections::BTreeSet;
    use std::io;
    use std::os::unix::io::FromRawFd;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::sync::Arc;
    use waylode_cred_broker::peer::{load_pin_manifest, PeerPolicy};
    use waylode_cred_broker::server::{
        install_signal_handlers, BoundScopes, BrokerServer, ClientFdBinding,
    };
    use waylode_cred_broker::store::{try_lock_memory, SecretBundle, SecretStore};

    let mut args = std::env::args().skip(1);
    let mut socket_path: Option<PathBuf> = None;
    let mut client_fd_specs: Vec<(i32, BoundScopes)> = Vec::new();
    let mut seen_client_fds: BTreeSet<i32> = BTreeSet::new();
    let mut use_stdin = false;
    let mut bundle_fd: Option<i32> = None;
    let mut require_mlock = false;
    let mut extra_binaries: Vec<String> = Vec::new();
    let mut trusted_dirs: Vec<PathBuf> = Vec::new();
    let mut pinned_binaries: Vec<PathBuf> = Vec::new();
    let mut pin_manifests: Vec<PathBuf> = Vec::new();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => {
                let Some(val) = args.next() else {
                    eprintln!("waylode-cred-broker: --socket requires a path");
                    std::process::exit(2);
                };
                socket_path = Some(PathBuf::from(val));
            }
            "--client-fd" => {
                let Some(val) = args.next() else {
                    eprintln!("waylode-cred-broker: --client-fd requires <FD>:<SCOPES>");
                    std::process::exit(2);
                };
                let Some((fd_str, scopes_str)) = val.split_once(':') else {
                    eprintln!(
                        "waylode-cred-broker: --client-fd must be formatted as <FD>:<SCOPES>"
                    );
                    std::process::exit(2);
                };
                let fd = match fd_str.trim().parse::<i32>() {
                    Ok(fd) if fd >= 3 => fd,
                    _ => {
                        eprintln!(
                            "waylode-cred-broker: invalid --client-fd descriptor (must be >= 3)"
                        );
                        std::process::exit(2);
                    }
                };
                if !seen_client_fds.insert(fd) {
                    eprintln!("waylode-cred-broker: duplicate --client-fd descriptor {fd}");
                    std::process::exit(2);
                }
                let scopes = match BoundScopes::parse_csv(scopes_str) {
                    Ok(s) => s,
                    Err(err) => {
                        eprintln!("waylode-cred-broker: invalid --client-fd scopes: {err}");
                        std::process::exit(2);
                    }
                };
                client_fd_specs.push((fd, scopes));
            }
            "--stdin" => use_stdin = true,
            "--bundle-fd" => {
                let Some(val) = args.next() else {
                    eprintln!("waylode-cred-broker: --bundle-fd requires a descriptor >= 3");
                    std::process::exit(2);
                };
                match val.parse::<i32>() {
                    Ok(fd) if fd >= 3 => bundle_fd = Some(fd),
                    _ => {
                        eprintln!("waylode-cred-broker: invalid --bundle-fd value");
                        std::process::exit(2);
                    }
                }
            }
            "--require-mlock" => require_mlock = true,
            "--allow-binary" => {
                if let Some(bin) = args.next() {
                    if !bin.is_empty() {
                        extra_binaries.push(bin);
                    }
                }
            }
            "--trusted-dir" => {
                let Some(dir) = args.next().filter(|d| !d.is_empty()) else {
                    eprintln!("waylode-cred-broker: --trusted-dir requires a directory path");
                    std::process::exit(2);
                };
                trusted_dirs.push(PathBuf::from(dir));
            }
            "--pin-binary" => {
                let Some(path) = args.next().filter(|p| !p.is_empty()) else {
                    eprintln!("waylode-cred-broker: --pin-binary requires an executable path");
                    std::process::exit(2);
                };
                pinned_binaries.push(PathBuf::from(path));
            }
            "--pin-manifest" => {
                let Some(path) = args.next().filter(|p| !p.is_empty()) else {
                    eprintln!("waylode-cred-broker: --pin-manifest requires a file path");
                    std::process::exit(2);
                };
                pin_manifests.push(PathBuf::from(path));
            }
            "--version" | "-V" => {
                println!("waylode-cred-broker {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--help" | "-h" => {
                println!(
                    "waylode-cred-broker [--socket <PATH>] [--client-fd <FD>:<SCOPES>]... (--stdin | --bundle-fd <FD>) [--require-mlock] [--allow-binary <NAME>] [--trusted-dir <DIR>] [--pin-binary <PATH>] [--pin-manifest <PATH>]"
                );
                return;
            }
            other => {
                eprintln!("waylode-cred-broker: unknown argument '{other}'");
                std::process::exit(2);
            }
        }
    }

    if socket_path.is_none() && client_fd_specs.is_empty() {
        eprintln!(
            "waylode-cred-broker: at least one of --socket <PATH> or --client-fd <FD>:<SCOPES> is required"
        );
        std::process::exit(2);
    }

    if let Some(bfd) = bundle_fd {
        if seen_client_fds.contains(&bfd) {
            eprintln!("waylode-cred-broker: --bundle-fd {bfd} collides with --client-fd");
            std::process::exit(2);
        }
    }

    if use_stdin == bundle_fd.is_some() {
        eprintln!("waylode-cred-broker: specify exactly one of --stdin or --bundle-fd <FD>");
        std::process::exit(2);
    }

    // Validate and claim every inherited --client-fd with FD_CLOEXEC before reading secrets.
    let mut client_bindings = Vec::with_capacity(client_fd_specs.len());
    for (fd, scopes) in client_fd_specs {
        if let Err(err) = validate_and_cloexec_stream_fd(fd) {
            eprintln!("waylode-cred-broker: --client-fd {fd}: {err}");
            std::process::exit(2);
        }
        // SAFETY: `validate_and_cloexec_stream_fd` verified `fd` is an open SOCK_STREAM descriptor
        // and set FD_CLOEXEC; `UnixStream` takes exclusive ownership and closes it on drop.
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        client_bindings.push(ClientFdBinding { stream, scopes });
    }

    if let Err(reason) = try_lock_memory() {
        if require_mlock {
            eprintln!("waylode-cred-broker: refusing startup without locked memory: {reason}");
            std::process::exit(4);
        }
    }

    let bundle = if use_stdin {
        let mut stdin = io::stdin().lock();
        SecretBundle::read_once(&mut stdin)
    } else {
        let fd = bundle_fd.expect("checked above");
        // SAFETY: caller passed an inherited readable FD >= 3; `File` takes ownership and closes it on drop.
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        SecretBundle::read_once(&mut file)
    };

    let bundle = match bundle {
        Ok(b) => b,
        Err(err) => {
            eprintln!("waylode-cred-broker: {err}");
            std::process::exit(1);
        }
    };

    install_signal_handlers();

    let mut policy = PeerPolicy::for_current_user();
    policy.extra_allowed_binaries = extra_binaries;
    policy.trusted_binary_dirs.extend(trusted_dirs);
    policy.pinned_binary_paths = pinned_binaries;
    for manifest_path in &pin_manifests {
        match load_pin_manifest(manifest_path) {
            Ok(entries) => policy.pinned_binary_digests.extend(entries),
            Err(err) => {
                eprintln!("waylode-cred-broker: {err}");
                std::process::exit(1);
            }
        }
    }

    let client_fd_count = client_bindings.len();
    let store = Arc::new(SecretStore::new(bundle));
    let server = match BrokerServer::bind_with_client_fds(
        socket_path,
        client_bindings,
        store,
        Arc::new(policy),
    ) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("waylode-cred-broker: {err}");
            std::process::exit(1);
        }
    };

    // Emit non-secret readiness JSON line on stdout for supervisors.
    let socket_json = server
        .socket_path()
        .and_then(|p| serde_json::to_string(&p.display().to_string()).ok())
        .unwrap_or_else(|| "null".into());
    println!("{{\"status\":\"ready\",\"socket\":{socket_json},\"client_fds\":{client_fd_count}}}");

    server.run();
}

#[cfg(unix)]
fn validate_and_cloexec_stream_fd(fd: i32) -> Result<(), String> {
    // SAFETY: `fcntl(F_GETFD)` safely checks whether `fd` is open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(format!(
            "descriptor is not open: {}",
            std::io::Error::last_os_error()
        ));
    }
    if (flags & libc::FD_CLOEXEC) == 0 {
        // SAFETY: `fd` was verified open above.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
            return Err(format!(
                "failed to set FD_CLOEXEC: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    let mut sock_type: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `getsockopt(SO_TYPE)` validates that `fd` is a stream socket.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            std::ptr::addr_of_mut!(sock_type).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(format!(
            "descriptor is not a Unix socket: {}",
            std::io::Error::last_os_error()
        ));
    }
    if sock_type != libc::SOCK_STREAM {
        return Err("descriptor must be a SOCK_STREAM Unix socketpair".into());
    }
    Ok(())
}

#[cfg(not(unix))]
fn main() {
    eprintln!("waylode-cred-broker is supported only on Unix hosts (POSIX Unix domain sockets)");
    std::process::exit(1);
}
