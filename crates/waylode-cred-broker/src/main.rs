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
    use std::io;
    use std::os::unix::io::FromRawFd;
    use std::path::PathBuf;
    use std::sync::Arc;
    use waylode_cred_broker::peer::{load_pin_manifest, PeerPolicy};
    use waylode_cred_broker::server::{install_signal_handlers, BrokerServer};
    use waylode_cred_broker::store::{try_lock_memory, SecretBundle, SecretStore};

    let mut args = std::env::args().skip(1);
    let mut socket_path: Option<PathBuf> = None;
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
                    "waylode-cred-broker --socket <PATH> (--stdin | --bundle-fd <FD>) [--require-mlock] [--allow-binary <NAME>] [--trusted-dir <DIR>] [--pin-binary <PATH>] [--pin-manifest <PATH>]"
                );
                return;
            }
            other => {
                eprintln!("waylode-cred-broker: unknown argument '{other}'");
                std::process::exit(2);
            }
        }
    }

    let Some(socket_path) = socket_path else {
        eprintln!("waylode-cred-broker: --socket <PATH> is required");
        std::process::exit(2);
    };

    if use_stdin == bundle_fd.is_some() {
        eprintln!("waylode-cred-broker: specify exactly one of --stdin or --bundle-fd <FD>");
        std::process::exit(2);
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

    let store = Arc::new(SecretStore::new(bundle));
    let server = match BrokerServer::bind(socket_path, store, Arc::new(policy)) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("waylode-cred-broker: {err}");
            std::process::exit(1);
        }
    };

    // Emit non-secret readiness JSON line on stdout for supervisors.
    println!(
        "{{\"status\":\"ready\",\"socket\":{}}}",
        serde_json::to_string(&server.socket_path().display().to_string())
            .unwrap_or_else(|_| "\"\"".into())
    );

    server.run();
}

#[cfg(not(unix))]
fn main() {
    eprintln!("waylode-cred-broker is supported only on Unix hosts (POSIX Unix domain sockets)");
    std::process::exit(1);
}
