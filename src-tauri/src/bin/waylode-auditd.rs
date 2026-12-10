//! `waylode-auditd` — Privilege-separated audit writer daemon for Waylode.
//!
//! Runs under a dedicated OS service account (e.g. `_waylode_audit`), owns the
//! SQLite ledger files with mode `0o700`/`0o600`, and serves append-only RPCs
//! over a local Unix domain socket authenticated with OS peer credentials
//! (`SO_PEERCRED` / `getpeereid`).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use waylode_lib::ledger::audit_daemon::{
    parse_allowed_uids, AuditStore, AUDIT_ALLOWED_UIDS_ENV, AUDIT_SOCKET_ENV,
    AUDIT_STORAGE_DIR_ENV, DEFAULT_SOCKET_PATH, DEFAULT_STORAGE_DIR,
};

const USAGE: &str = "\
waylode-auditd — Privilege-separated audit writer daemon for Waylode

USAGE:
    waylode-auditd [OPTIONS]
    waylode-auditd --import-legacy <REPO> [--legacy-db <PATH>] [--storage-dir <DIR>]
    waylode-auditd --verify-chain <REPO> [--storage-dir <DIR>]

OPTIONS:
    --socket <PATH>         Unix domain socket path (env: WAYLODE_AUDIT_SOCKET)
    --storage-dir <DIR>     Protected 0700 storage directory (env: WAYLODE_AUDIT_STORAGE_DIR)
    --allow-uid <UID[,UID]> Permitted client peer UIDs (env: WAYLODE_AUDIT_ALLOWED_UIDS)
    --socket-mode <OCTAL>   Socket file mode in octal, e.g. 0660 (default: 0660)
    --import-legacy <REPO>  One-time import of <REPO>/.devcouncil/ledger.sqlite into the store
    --legacy-db <PATH>      Override legacy SQLite path for --import-legacy
    --verify-chain <REPO>   Verify SHA-256 hash chain for <REPO> in the daemon store
    --version               Print version and exit
    --help                  Print this help message
";

#[derive(Debug, PartialEq)]
enum Command {
    Serve {
        socket: PathBuf,
        storage_dir: PathBuf,
        allowed_uids: HashSet<u32>,
        socket_mode: u32,
    },
    ImportLegacy {
        storage_dir: PathBuf,
        repo_path: String,
        legacy_db: Option<PathBuf>,
    },
    VerifyChain {
        storage_dir: PathBuf,
        repo_path: String,
    },
    Help,
    Version,
    Error(String),
}

fn parse_args(argv: &[String]) -> Command {
    let mut socket = std::env::var(AUDIT_SOCKET_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET_PATH));
    let mut storage_dir = std::env::var(AUDIT_STORAGE_DIR_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_STORAGE_DIR));
    let mut allowed_uids = match std::env::var(AUDIT_ALLOWED_UIDS_ENV) {
        Ok(raw) => match parse_allowed_uids(&raw) {
            Ok(set) => set,
            Err(e) => return Command::Error(format!("{AUDIT_ALLOWED_UIDS_ENV}: {e}")),
        },
        Err(_) => HashSet::new(),
    };
    let mut socket_mode: u32 = 0o660;
    let mut import_legacy: Option<String> = None;
    let mut legacy_db: Option<PathBuf> = None;
    let mut verify_chain: Option<String> = None;

    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--help" | "-h" => return Command::Help,
            "--version" | "-V" => return Command::Version,
            "--socket" => {
                let Some(val) = argv.get(i + 1) else {
                    return Command::Error("--socket requires a path".into());
                };
                socket = PathBuf::from(val);
                i += 1;
            }
            "--storage-dir" => {
                let Some(val) = argv.get(i + 1) else {
                    return Command::Error("--storage-dir requires a directory path".into());
                };
                storage_dir = PathBuf::from(val);
                i += 1;
            }
            "--allow-uid" => {
                let Some(val) = argv.get(i + 1) else {
                    return Command::Error(
                        "--allow-uid requires a UID or comma-separated UIDs".into(),
                    );
                };
                match parse_allowed_uids(val) {
                    Ok(uids) => allowed_uids.extend(uids),
                    Err(e) => return Command::Error(format!("--allow-uid: {e}")),
                }
                i += 1;
            }
            "--socket-mode" => {
                let Some(val) = argv.get(i + 1) else {
                    return Command::Error("--socket-mode requires an octal mode".into());
                };
                let trimmed = val.trim().trim_start_matches("0o");
                match u32::from_str_radix(trimmed, 8) {
                    Ok(mode) if mode <= 0o777 => socket_mode = mode,
                    _ => {
                        return Command::Error(format!(
                            "--socket-mode {val:?} is not a valid octal mode"
                        ))
                    }
                }
                i += 1;
            }
            "--import-legacy" => {
                let Some(val) = argv.get(i + 1) else {
                    return Command::Error("--import-legacy requires a repository path".into());
                };
                import_legacy = Some(val.clone());
                i += 1;
            }
            "--legacy-db" => {
                let Some(val) = argv.get(i + 1) else {
                    return Command::Error("--legacy-db requires a file path".into());
                };
                legacy_db = Some(PathBuf::from(val));
                i += 1;
            }
            "--verify-chain" => {
                let Some(val) = argv.get(i + 1) else {
                    return Command::Error("--verify-chain requires a repository path".into());
                };
                verify_chain = Some(val.clone());
                i += 1;
            }
            other => return Command::Error(format!("unknown argument {other:?}")),
        }
        i += 1;
    }

    if let Some(repo_path) = import_legacy {
        return Command::ImportLegacy {
            storage_dir,
            repo_path,
            legacy_db,
        };
    }
    if let Some(repo_path) = verify_chain {
        return Command::VerifyChain {
            storage_dir,
            repo_path,
        };
    }
    Command::Serve {
        socket,
        storage_dir,
        allowed_uids,
        socket_mode,
    }
}

fn main() {
    waylode_lib::logging::init();
    waylode_lib::logging::install_panic_hook();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&argv) {
        Command::Help => {
            print!("{USAGE}");
        }
        Command::Version => {
            println!("waylode-auditd {}", env!("CARGO_PKG_VERSION"));
        }
        Command::Error(msg) => {
            eprintln!("waylode-auditd: {msg}");
            std::process::exit(2);
        }
        Command::ImportLegacy {
            storage_dir,
            repo_path,
            legacy_db,
        } => {
            let store = match AuditStore::open(storage_dir) {
                Ok(store) => store,
                Err(e) => {
                    eprintln!("waylode-auditd: failed to open storage: {e}");
                    std::process::exit(1);
                }
            };
            match store.import_legacy_ledger(&repo_path, legacy_db.as_deref()) {
                Ok(report) => {
                    println!(
                        "{}",
                        serde_json::to_string(&report).unwrap_or_else(|_| "{}".into())
                    );
                    if !report.chain_verified {
                        std::process::exit(1);
                    }
                }
                Err(e) => {
                    eprintln!("waylode-auditd: import failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        Command::VerifyChain {
            storage_dir,
            repo_path,
        } => {
            let store = match AuditStore::open(storage_dir) {
                Ok(store) => store,
                Err(e) => {
                    eprintln!("waylode-auditd: failed to open storage: {e}");
                    std::process::exit(1);
                }
            };
            match store.verify_hash_chain(&repo_path) {
                Ok(report) => {
                    println!(
                        "{}",
                        serde_json::to_string(&report).unwrap_or_else(|_| "{}".into())
                    );
                    if !report.verified {
                        std::process::exit(1);
                    }
                }
                Err(e) => {
                    eprintln!("waylode-auditd: verify failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        Command::Serve {
            socket,
            storage_dir,
            allowed_uids,
            socket_mode,
        } => {
            #[cfg(unix)]
            {
                let store = match AuditStore::open(storage_dir) {
                    Ok(store) => Arc::new(store),
                    Err(e) => {
                        eprintln!("waylode-auditd: failed to open storage: {e}");
                        std::process::exit(1);
                    }
                };
                let server = match waylode_lib::ledger::audit_daemon::AuditServer::start(
                    socket.clone(),
                    store,
                    allowed_uids,
                    socket_mode,
                ) {
                    Ok(server) => server,
                    Err(e) => {
                        eprintln!("waylode-auditd: failed to bind socket: {e}");
                        std::process::exit(1);
                    }
                };
                log::info!(
                    target: "auditd",
                    "waylode-auditd listening on {}",
                    socket.display()
                );
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                rt.block_on(async {
                    let _ = tokio::signal::ctrl_c().await;
                });
                server.shutdown();
            }
            #[cfg(not(unix))]
            {
                let _ = (socket, storage_dir, allowed_uids, socket_mode);
                eprintln!("waylode-auditd: Unix domain socket daemon is only supported on Unix");
                std::process::exit(1);
            }
        }
    }
}
