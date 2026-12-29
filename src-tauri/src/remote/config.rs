// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Local-only configuration, single-owner lock helpers (`wayloded-relay.lock`),
//! and dynamic trusted-workspace discovery for `wayloded`.
//!
//! # Hard Local-Only Invariant (Open-Source Primary Build)
//!
//! The public open-source `GitPulse` repository ships only `Tier::Free` and no
//! hosted relay or Enterprise policy verification. `wayloded --relay` always
//! refuses and exits with [`EXIT_CODE_FREE_OR_DISABLED`] (`4`) **before**
//! acquiring any lock or opening any Unix/network socket.

use crate::daemon_lock::{self, Acquire, Owner};
use crate::repository_trust;
use crate::workspace_registry;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Exit code emitted by `wayloded --relay` when relay mode is unavailable or
/// disabled in this local-only open-source build. Guaranteed before acquiring
/// any lock or opening any socket/network connection.
pub const EXIT_CODE_FREE_OR_DISABLED: i32 = 4;

/// Dedicated single-owner lock name reserved for relay runtimes, distinct from
/// `wayloded.lock` so attribution catch-up and relay hosting never collide.
pub const RELAY_LOCK_FILE: &str = "wayloded-relay.lock";

/// Persisted config file name inside the Waylode config directory.
pub const REMOTE_CONFIG_FILE: &str = "remote-control.json";

pub const REMOTE_CONFIG_SCHEMA_VERSION: u32 = 1;
const MAX_REMOTE_CONFIG_BYTES: u64 = 1024 * 1024;

/// Local-only tier identifier for the public open-source build.
///
/// Downstream commercial builds may extend tier and entitlement handling behind
/// [`crate::remote::RelayRuntime`] without modifying core local modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    #[default]
    Free,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Free => "free",
        }
    }

    pub fn allows_remote_control(self) -> bool {
        match self {
            Tier::Free => false,
        }
    }
}

fn default_remote_config_version() -> u32 {
    REMOTE_CONFIG_SCHEMA_VERSION
}

/// Persisted local remote-control configuration schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteControlConfig {
    #[serde(default = "default_remote_config_version")]
    pub version: u32,
    #[serde(default)]
    pub tier: Tier,
    #[serde(default)]
    pub remote_control_enabled: bool,
    /// Lets a paired phone read, start, write to and answer Mavi chats. Off by
    /// default, and separate from `remote_control_enabled`: turning remote
    /// control on does not turn this on. Read through
    /// [`crate::remote::mavi_chat::MaviChatGate::from_config`].
    #[serde(default)]
    pub mavi_chat_enabled: bool,
    /// Optional workspace roots whose `.devmap/workspace.json` files can be
    /// inspected dynamically via [`discover_trusted_repositories`].
    #[serde(default)]
    pub workspace_roots: Vec<PathBuf>,
}

impl Default for RemoteControlConfig {
    fn default() -> Self {
        Self {
            version: REMOTE_CONFIG_SCHEMA_VERSION,
            tier: Tier::Free,
            remote_control_enabled: false,
            mavi_chat_enabled: false,
            workspace_roots: Vec::new(),
        }
    }
}

impl RemoteControlConfig {
    /// Loads `remote-control.json` from `config_dir`. When absent, returns the
    /// safe Free/disabled default.
    pub fn load_from_dir(config_dir: &Path) -> Result<Self, String> {
        use std::io::Read as _;
        let path = config_dir.join(REMOTE_CONFIG_FILE);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(format!(
                        "refusing symlinked or non-regular remote config {}",
                        path.display()
                    ));
                }
                if meta.len() > MAX_REMOTE_CONFIG_BYTES {
                    return Err(format!(
                        "remote config {} exceeds {} byte cap",
                        path.display(),
                        MAX_REMOTE_CONFIG_BYTES
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("failed to stat {}: {e}", path.display())),
        }
        let file = std::fs::File::open(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let mut buf = Vec::new();
        file.take(MAX_REMOTE_CONFIG_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if buf.len() as u64 > MAX_REMOTE_CONFIG_BYTES {
            return Err(format!(
                "remote config {} exceeds {} byte cap",
                path.display(),
                MAX_REMOTE_CONFIG_BYTES
            ));
        }
        let value: serde_json::Value = serde_json::from_slice(&buf)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
        if let Some(raw_version) = value.get("version") {
            let Some(version) = raw_version.as_u64() else {
                return Err(format!(
                    "{} has an invalid schema version field",
                    path.display()
                ));
            };
            if version > u64::from(REMOTE_CONFIG_SCHEMA_VERSION) {
                return Err(format!(
                    "{} uses schema version {version}, which is newer than this build supports ({REMOTE_CONFIG_SCHEMA_VERSION}). Update Waylode.",
                    path.display()
                ));
            }
            if version == 0 {
                return Err(format!(
                    "{} has unsupported schema version 0",
                    path.display()
                ));
            }
        }
        let mut parsed: Self = serde_json::from_value(value)
            .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
        parsed.version = REMOTE_CONFIG_SCHEMA_VERSION;
        Ok(parsed)
    }
}

/// Acquires the dedicated `wayloded-relay.lock` single-owner lock.
pub fn acquire_relay_lock(dir: &Path, version: &str) -> Acquire {
    daemon_lock::acquire_named(dir, RELAY_LOCK_FILE, version)
}

/// Probes whether another `wayloded --relay` holds `wayloded-relay.lock`.
pub fn relay_running(dir: &Path) -> Result<Option<Owner>, String> {
    daemon_lock::running_named(dir, RELAY_LOCK_FILE)
}

/// One dynamically discovered, trust-verified repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedWorkspaceRepo {
    pub name: String,
    pub root: PathBuf,
    pub db_path: PathBuf,
}

/// Result of dynamically reading `workspace_registry` + `repository_trust`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceDiscovery {
    pub trusted: Vec<TrustedWorkspaceRepo>,
    pub skipped_untrusted: Vec<String>,
    pub errors: Vec<String>,
}

/// Reads registered workspaces dynamically via `workspace_registry::list` and
/// filters them through `repository_trust::require` so only trusted repositories
/// are surfaced.
pub fn discover_trusted_repositories(workspace_roots: &[PathBuf]) -> WorkspaceDiscovery {
    let mut discovery = WorkspaceDiscovery::default();
    let mut seen = std::collections::HashSet::new();

    for root in workspace_roots {
        let root_str = root.to_string_lossy();
        match workspace_registry::list(&root_str) {
            Ok(snapshot) => {
                for entry in snapshot.repos {
                    if !seen.insert(entry.root.clone()) {
                        continue;
                    }
                    let repo_path = Path::new(&entry.root);
                    match repository_trust::require(repo_path) {
                        Ok(()) => discovery.trusted.push(TrustedWorkspaceRepo {
                            name: entry.name,
                            root: PathBuf::from(entry.root),
                            db_path: PathBuf::from(entry.db_path),
                        }),
                        Err(_) => discovery.skipped_untrusted.push(entry.root),
                    }
                }
            }
            Err(err) => {
                discovery
                    .errors
                    .push(format!("{}: {}", root.display(), err.message()));
            }
        }
    }

    discovery
}
