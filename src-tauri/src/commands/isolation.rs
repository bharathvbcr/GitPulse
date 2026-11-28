use super::*;
use crate::ipc_error::CommandError;
use crate::isolation::apple_container::AppleContainerBackend;
use crate::isolation::backend::{probe_all_backends, BackendProbe, ContainerBackend};
use crate::isolation::devcontainer::{audit_devcontainer_in_repo, DevcontainerAudit};
use crate::isolation::docker_api::OciCliBackend;
use crate::isolation::egress_proxy::{EgressAuditEntry, EgressAuditLog};
use crate::isolation::policy::{
    enforce_posture_floor, load_policy, save_policy, ContainerRuntimeKind, EgressMode,
    EnterprisePostureFloor, FloorViolation, IsolationPolicy, SignedEnterpriseFloorBundle,
};
use crate::isolation::reconcile::{current_boot_id, reconcile_managed_lanes, ReconcileReport};
use base64::Engine as _;
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const ENTERPRISE_FLOOR_FILE: &str = "enterprise-isolation-floor.json";
const ENTERPRISE_PUBKEY_FILE: &str = "enterprise-isolation-pubkey.b64";
const ENTERPRISE_KEY_ID_FILE: &str = "enterprise-isolation-pubkey.key_id";

static GLOBAL_EGRESS_AUDIT_LOG: OnceLock<EgressAuditLog> = OnceLock::new();

/// Shared in-process egress proxy audit log inspected by Settings and container lanes.
pub fn global_egress_audit_log() -> &'static EgressAuditLog {
    GLOBAL_EGRESS_AUDIT_LOG.get_or_init(EgressAuditLog::default)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FloorTrustLevel {
    #[default]
    None,
    LocalAdvisory,
    EnterpriseEnforced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnforcedIsolationPolicy {
    pub saved_policy: IsolationPolicy,
    pub policy: IsolationPolicy,
    pub violations: Vec<FloorViolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floor: Option<EnterprisePostureFloor>,
    pub trust_level: FloorTrustLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
}

fn unix_secs_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn managed_enterprise_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from("/Library/Application Support/Waylode/managed")]
    }
    #[cfg(target_os = "linux")]
    {
        vec![PathBuf::from("/etc/waylode")]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Vec::new()
    }
}

#[cfg(unix)]
fn is_admin_owned_non_writable(path: &Path) -> Result<bool, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Ok(false);
    }
    Ok(meta.uid() == 0 && (meta.mode() & 0o022) == 0)
}

#[cfg(not(unix))]
fn is_admin_owned_non_writable(_path: &Path) -> Result<bool, String> {
    Ok(false)
}

fn verify_managed_paths_ownership<F>(
    dir: &Path,
    files: &[&Path],
    check: F,
) -> Result<(), String>
where
    F: Fn(&Path) -> Result<bool, String>,
{
    let Some(parent) = dir.parent() else {
        return Err(format!(
            "managed enterprise isolation dir '{}' has no parent directory",
            dir.display()
        ));
    };
    if !check(parent)? {
        return Err(format!(
            "managed enterprise isolation parent '{}' is not root-owned/non-writable",
            parent.display()
        ));
    }
    if !check(dir)? {
        return Err(format!(
            "managed enterprise isolation dir '{}' is not root-owned/non-writable",
            dir.display()
        ));
    }
    for file in files {
        if !check(file)? {
            return Err(format!(
                "managed enterprise isolation file '{}' is not root-owned/non-writable",
                file.display()
            ));
        }
    }
    Ok(())
}

struct VerifiedFloor {
    floor: EnterprisePostureFloor,
    org_id: String,
    trust_level: FloorTrustLevel,
}

fn read_and_verify_floor_in_dir(
    dir: &Path,
    require_admin_ownership: bool,
) -> Result<Option<VerifiedFloor>, String> {
    let bundle_path = dir.join(ENTERPRISE_FLOOR_FILE);
    if !bundle_path.exists() {
        return Ok(None);
    }
    if require_admin_ownership {
        verify_managed_paths_ownership(dir, &[&bundle_path], is_admin_owned_non_writable)?;
    }

    let raw_bundle = std::fs::read_to_string(&bundle_path)
        .map_err(|e| format!("failed to read enterprise isolation bundle: {e}"))?;
    let bundle: SignedEnterpriseFloorBundle = serde_json::from_str(&raw_bundle)
        .map_err(|e| format!("failed to parse enterprise isolation bundle: {e}"))?;

    let pubkey_path = dir.join(ENTERPRISE_PUBKEY_FILE);
    if !pubkey_path.exists() {
        return Err("enterprise isolation bundle present without pinned verifying key".to_owned());
    }
    if require_admin_ownership {
        verify_managed_paths_ownership(dir, &[&pubkey_path], is_admin_owned_non_writable)?;
    }
    let pubkey_raw = std::fs::read_to_string(&pubkey_path)
        .map_err(|e| format!("failed to read enterprise isolation pubkey: {e}"))?;

    let key_id_path = dir.join(ENTERPRISE_KEY_ID_FILE);
    let (pinned_key_id, pubkey_b64) = if key_id_path.exists() {
        if require_admin_ownership {
            verify_managed_paths_ownership(dir, &[&key_id_path], is_admin_owned_non_writable)?;
        }
        let id = std::fs::read_to_string(&key_id_path)
            .map_err(|e| format!("failed to read enterprise key_id: {e}"))?;
        (Some(id.trim().to_owned()), pubkey_raw.trim().to_owned())
    } else if let Some((id, b64)) = pubkey_raw.trim().split_once(':') {
        (Some(id.trim().to_owned()), b64.trim().to_owned())
    } else {
        (None, pubkey_raw.trim().to_owned())
    };

    if let Some(expected_id) = pinned_key_id {
        if bundle.key_id.trim() != expected_id {
            return Err(format!(
                "enterprise isolation bundle key_id '{}' does not match pinned key_id '{}'",
                bundle.key_id, expected_id
            ));
        }
    }

    let key_bytes = base64::engine::general_purpose::STANDARD
        .decode(pubkey_b64)
        .map_err(|e| format!("invalid enterprise isolation pubkey base64: {e}"))?;
    let key_arr: [u8; 32] = key_bytes
        .try_into()
        .map_err(|_| "enterprise isolation pubkey must be 32 bytes".to_owned())?;
    let vk = VerifyingKey::from_bytes(&key_arr)
        .map_err(|e| format!("invalid Ed25519 enterprise isolation key: {e}"))?;

    bundle.verify(&vk, unix_secs_now())?;
    let trust_level = if require_admin_ownership {
        FloorTrustLevel::EnterpriseEnforced
    } else {
        FloorTrustLevel::LocalAdvisory
    };
    Ok(Some(VerifiedFloor {
        floor: bundle.floor,
        org_id: bundle.org_id,
        trust_level,
    }))
}

fn load_active_verified_floor(user_config_dir: Option<&Path>) -> Result<Option<VerifiedFloor>, String> {
    for dir in managed_enterprise_dirs() {
        if let Some(verified) = read_and_verify_floor_in_dir(&dir, true)? {
            return Ok(Some(verified));
        }
    }
    if let Some(dir) = user_config_dir {
        return read_and_verify_floor_in_dir(dir, false);
    }
    Ok(None)
}

/// Evaluates effective isolation policy from an explicit config directory (fail-closed on corrupt
/// policy JSON or invalid/expired floor bundles).
pub fn effective_isolation_policy_from_dir(
    config_dir: Option<&Path>,
) -> Result<EnforcedIsolationPolicy, String> {
    let saved_policy = match config_dir {
        Some(dir) => load_policy(dir)?,
        None => IsolationPolicy::default(),
    };
    let verified_floor = load_active_verified_floor(config_dir)?;
    match verified_floor {
        Some(vf) => {
            let (effective, violations) = enforce_posture_floor(&saved_policy, &vf.floor);
            Ok(EnforcedIsolationPolicy {
                saved_policy,
                policy: effective,
                violations,
                floor: Some(vf.floor),
                trust_level: vf.trust_level,
                org_id: Some(vf.org_id),
            })
        }
        None => Ok(EnforcedIsolationPolicy {
            saved_policy: saved_policy.clone(),
            policy: saved_policy,
            violations: Vec::new(),
            floor: None,
            trust_level: FloorTrustLevel::None,
            org_id: None,
        }),
    }
}

/// Resolves the active isolation policy along with any verified posture floor.
pub fn effective_isolation_policy_with_floor() -> Result<EnforcedIsolationPolicy, String> {
    let config_dir = crate::tool_config::default_config_dir();
    effective_isolation_policy_from_dir(config_dir.as_deref())
}

/// Resolves the effective isolation policy for spawning new terminals and agent runs.
pub fn effective_isolation_policy() -> Result<IsolationPolicy, String> {
    Ok(effective_isolation_policy_with_floor()?.policy)
}

#[tauri::command(async)]
pub async fn cmd_isolation_probe_backends() -> Result<Vec<BackendProbe>, IpcError> {
    off_thread(|| Ok(probe_all_backends())).await
}

#[tauri::command(async)]
pub async fn cmd_isolation_audit_devcontainer(
    repo_path: String,
    strict: Option<bool>,
) -> Result<DevcontainerAudit, IpcError> {
    off_thread(move || {
        let trimmed = repo_path.trim();
        if trimmed.is_empty() {
            return Err(CommandError::plain("repo_path must not be empty"));
        }
        let policy = effective_isolation_policy().map_err(CommandError::plain)?;
        let strict_mode = strict.unwrap_or(!policy.break_glass_devcontainer);
        audit_devcontainer_in_repo(Path::new(trimmed), strict_mode).map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_get_policy() -> Result<IsolationPolicy, IpcError> {
    off_thread(|| effective_isolation_policy().map_err(CommandError::plain)).await
}

const fn egress_mode_rank(mode: EgressMode) -> u8 {
    match mode {
        EgressMode::Open => 0,
        EgressMode::Allowlist => 1,
        EgressMode::DenyAll => 2,
    }
}

const fn egress_mode_str(mode: EgressMode) -> &'static str {
    match mode {
        EgressMode::Open => "open",
        EgressMode::Allowlist => "allowlist",
        EgressMode::DenyAll => "deny_all",
    }
}

/// Returns human-readable descriptions of every weakening change between `current` and `next`.
pub(crate) fn describe_policy_weakenings(
    current: &IsolationPolicy,
    next: &IsolationPolicy,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if next.posture.rank() < current.posture.rank() {
        reasons.push(format!(
            "posture {} -> {}",
            current.posture.as_str(),
            next.posture.as_str()
        ));
    }
    if egress_mode_rank(next.egress.mode) < egress_mode_rank(current.egress.mode) {
        reasons.push(format!(
            "egress.mode {} -> {}",
            egress_mode_str(current.egress.mode),
            egress_mode_str(next.egress.mode)
        ));
    }
    let next_deny_read: HashSet<&str> = next.deny_read.iter().map(String::as_str).collect();
    let removed_read: Vec<&str> = current
        .deny_read
        .iter()
        .map(String::as_str)
        .filter(|entry| !next_deny_read.contains(entry))
        .collect();
    if !removed_read.is_empty() {
        reasons.push(format!("removed deny_read ({})", removed_read.join(", ")));
    }
    let next_deny_write: HashSet<&str> = next.deny_write.iter().map(String::as_str).collect();
    let removed_write: Vec<&str> = current
        .deny_write
        .iter()
        .map(String::as_str)
        .filter(|entry| !next_deny_write.contains(entry))
        .collect();
    if !removed_write.is_empty() {
        reasons.push(format!("removed deny_write ({})", removed_write.join(", ")));
    }
    if !current.break_glass_devcontainer && next.break_glass_devcontainer {
        reasons.push("enabled break_glass_devcontainer".to_owned());
    }
    reasons
}

#[allow(dead_code)]
pub(crate) fn is_weakening_change(current: &IsolationPolicy, next: &IsolationPolicy) -> bool {
    !describe_policy_weakenings(current, next).is_empty()
}

fn set_isolation_policy_in_dir(
    config_dir: &Path,
    policy: IsolationPolicy,
    confirm_downgrade: Option<bool>,
) -> Result<EnforcedIsolationPolicy, String> {
    let current = load_policy(config_dir)?;
    let weakenings = describe_policy_weakenings(&current, &policy);
    if !weakenings.is_empty() && !confirm_downgrade.unwrap_or(false) {
        return Err(format!(
            "downgrade confirmation required to weaken runtime isolation policy ({})",
            weakenings.join("; ")
        ));
    }

    // Persist the user's saved preference without overwriting it with clamped floor overrides.
    save_policy(config_dir, &policy)?;
    effective_isolation_policy_from_dir(Some(config_dir))
}

fn enforce_floor_with_config_dir(
    config_dir: Option<&Path>,
    requested: Option<IsolationPolicy>,
) -> Result<EnforcedIsolationPolicy, String> {
    let base_policy = match requested {
        Some(p) => p,
        None => match config_dir {
            Some(dir) => load_policy(dir)?,
            None => IsolationPolicy::default(),
        },
    };
    let verified_floor = load_active_verified_floor(config_dir)?;
    match verified_floor {
        Some(vf) => {
            let (effective, violations) = enforce_posture_floor(&base_policy, &vf.floor);
            Ok(EnforcedIsolationPolicy {
                saved_policy: base_policy,
                policy: effective,
                violations,
                floor: Some(vf.floor),
                trust_level: vf.trust_level,
                org_id: Some(vf.org_id),
            })
        }
        None => Ok(EnforcedIsolationPolicy {
            saved_policy: base_policy.clone(),
            policy: base_policy,
            violations: Vec::new(),
            floor: None,
            trust_level: FloorTrustLevel::None,
            org_id: None,
        }),
    }
}

fn reconcile_lanes_with_backends(
    backends: &[&dyn ContainerBackend],
    active_ids: Vec<String>,
    confirm_empty: Option<bool>,
) -> Result<ReconcileReport, String> {
    let active: HashSet<String> = active_ids.into_iter().collect();
    let allow_empty_active = active.is_empty() && confirm_empty.unwrap_or(false);
    reconcile_managed_lanes(backends, &active, current_boot_id(), allow_empty_active)
}

fn egress_audit_snapshot(log: &EgressAuditLog, limit: Option<usize>) -> Vec<EgressAuditEntry> {
    let bounded = limit.unwrap_or(100).clamp(1, 1024);
    log.snapshot(bounded)
}

#[tauri::command(async)]
pub async fn cmd_isolation_set_policy(
    policy: IsolationPolicy,
    confirm_downgrade: Option<bool>,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let config_dir = crate::tool_config::default_config_dir()
            .ok_or_else(|| CommandError::plain("unable to resolve configuration directory"))?;
        set_isolation_policy_in_dir(&config_dir, policy, confirm_downgrade)
            .map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_enforce_floor(
    requested: Option<IsolationPolicy>,
) -> Result<EnforcedIsolationPolicy, IpcError> {
    off_thread(move || {
        let config_dir = crate::tool_config::default_config_dir();
        enforce_floor_with_config_dir(config_dir.as_deref(), requested).map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_reconcile_lanes(
    state: State<'_, crate::terminal::TerminalSessions>,
    confirm_empty: Option<bool>,
) -> Result<ReconcileReport, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let active_ids = crate::terminal::active_container_lane_ids(&state)
            .map_err(CommandError::plain)?;

        let apple = AppleContainerBackend::new();
        let orbstack = OciCliBackend::new(ContainerRuntimeKind::Orbstack);
        let docker = OciCliBackend::new(ContainerRuntimeKind::Docker);
        let podman = OciCliBackend::new(ContainerRuntimeKind::Podman);
        let colima = OciCliBackend::new(ContainerRuntimeKind::Colima);
        let rancher = OciCliBackend::new(ContainerRuntimeKind::Rancher);
        let kiri = OciCliBackend::new(ContainerRuntimeKind::Kiri);
        let backends: [&dyn ContainerBackend; 7] = [
            &apple, &orbstack, &docker, &podman, &colima, &rancher, &kiri,
        ];
        reconcile_lanes_with_backends(&backends, active_ids, confirm_empty)
            .map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_isolation_egress_log(
    limit: Option<usize>,
) -> Result<Vec<EgressAuditEntry>, IpcError> {
    off_thread(move || Ok(egress_audit_snapshot(global_egress_audit_log(), limit))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::backend::{
        ContainerLaneStats, ContainerLaunchConfig, ManagedContainerInfo,
    };
    use crate::isolation::egress_proxy::EgressDecision;
    use crate::isolation::policy::IsolationPosture;
    use ed25519_dalek::{Signer, SigningKey};
    use std::sync::Mutex;

    struct FakeContainerBackend {
        kind: ContainerRuntimeKind,
        managed: Vec<ManagedContainerInfo>,
        removed: Mutex<Vec<String>>,
    }

    impl ContainerBackend for FakeContainerBackend {
        fn kind(&self) -> ContainerRuntimeKind {
            self.kind
        }

        fn probe(&self) -> BackendProbe {
            BackendProbe {
                kind: self.kind,
                available: true,
                version: Some("1.0-fake".into()),
                detail: "fake backend".into(),
            }
        }

        fn build_run_args(&self, _cfg: &ContainerLaunchConfig) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }

        fn start_lane(&self, cfg: &ContainerLaunchConfig) -> Result<String, String> {
            Ok(cfg.lane_id.clone())
        }

        fn stop_lane(&self, _lane_id: &str) -> Result<(), String> {
            Ok(())
        }

        fn pause_lane(&self, _lane_id: &str) -> Result<(), String> {
            Ok(())
        }

        fn unpause_lane(&self, _lane_id: &str) -> Result<(), String> {
            Ok(())
        }

        fn lane_stats(&self, lane_id: &str) -> Result<ContainerLaneStats, String> {
            Ok(ContainerLaneStats {
                lane_id: lane_id.to_owned(),
                memory_used_bytes: None,
                memory_limit_bytes: None,
                cpu_percent: None,
                pids_current: None,
            })
        }

        fn list_managed(&self) -> Result<Vec<ManagedContainerInfo>, String> {
            Ok(self.managed.clone())
        }

        fn remove_container(&self, id_or_name: &str) -> Result<(), String> {
            self.removed.lock().unwrap().push(id_or_name.to_owned());
            Ok(())
        }
    }

    #[test]
    fn set_policy_in_dir_persists_upgrades_and_guards_every_weakening() {
        let dir = tempfile::tempdir().unwrap();

        let strict = IsolationPolicy {
            posture: IsolationPosture::Container,
            egress: crate::isolation::policy::EgressPolicy {
                mode: EgressMode::DenyAll,
                ..Default::default()
            },
            deny_read: vec!["~/.ssh".into(), "~/.aws".into()],
            deny_write: vec![".git/hooks".into()],
            break_glass_devcontainer: false,
            ..IsolationPolicy::default()
        };
        let saved = set_isolation_policy_in_dir(dir.path(), strict.clone(), None).unwrap();
        assert_eq!(saved.saved_policy, strict);

        // Tightening changes (adding deny_read/deny_write) succeed without confirmation.
        let tighter = IsolationPolicy {
            deny_read: vec!["~/.ssh".into(), "~/.aws".into(), "~/.npmrc".into()],
            deny_write: vec![".git/hooks".into(), ".git/config".into()],
            ..strict.clone()
        };
        assert!(!is_weakening_change(&strict, &tighter));
        set_isolation_policy_in_dir(dir.path(), tighter.clone(), None).unwrap();

        // Every weakening dimension MUST refuse unless confirm_downgrade == Some(true).
        let weakening_cases = [
            (
                "posture downgrade",
                IsolationPolicy {
                    posture: IsolationPosture::Contained,
                    ..tighter.clone()
                },
            ),
            (
                "egress DenyAll -> Allowlist",
                IsolationPolicy {
                    egress: crate::isolation::policy::EgressPolicy {
                        mode: EgressMode::Allowlist,
                        ..tighter.egress.clone()
                    },
                    ..tighter.clone()
                },
            ),
            (
                "egress DenyAll -> Open",
                IsolationPolicy {
                    egress: crate::isolation::policy::EgressPolicy {
                        mode: EgressMode::Open,
                        ..tighter.egress.clone()
                    },
                    ..tighter.clone()
                },
            ),
            (
                "remove deny_read entry",
                IsolationPolicy {
                    deny_read: vec!["~/.ssh".into()],
                    ..tighter.clone()
                },
            ),
            (
                "remove deny_write entry",
                IsolationPolicy {
                    deny_write: vec![".git/hooks".into()],
                    ..tighter.clone()
                },
            ),
            (
                "enable break_glass_devcontainer",
                IsolationPolicy {
                    break_glass_devcontainer: true,
                    ..tighter.clone()
                },
            ),
        ];

        for (label, candidate) in &weakening_cases {
            assert!(is_weakening_change(&tighter, candidate), "{label}");
            let err = set_isolation_policy_in_dir(dir.path(), candidate.clone(), Some(false))
                .expect_err(&format!("{label} must refuse without confirmation"));
            assert!(
                err.contains("downgrade confirmation required"),
                "{label}: unexpected error {err}"
            );
            assert_eq!(load_policy(dir.path()).unwrap(), tighter, "{label}");
        }

        // Also check Allowlist -> Open weakening refusal.
        let allowlist_base = IsolationPolicy {
            egress: crate::isolation::policy::EgressPolicy {
                mode: EgressMode::Allowlist,
                ..tighter.egress.clone()
            },
            ..tighter.clone()
        };
        set_isolation_policy_in_dir(dir.path(), allowlist_base.clone(), Some(true)).unwrap();
        let to_open = IsolationPolicy {
            egress: crate::isolation::policy::EgressPolicy {
                mode: EgressMode::Open,
                ..allowlist_base.egress.clone()
            },
            ..allowlist_base.clone()
        };
        let open_err = set_isolation_policy_in_dir(dir.path(), to_open.clone(), None)
            .expect_err("Allowlist -> Open must refuse without confirmation");
        assert!(open_err.contains("egress.mode allowlist -> open"), "{open_err}");

        let confirmed = set_isolation_policy_in_dir(dir.path(), to_open.clone(), Some(true)).unwrap();
        assert_eq!(confirmed.saved_policy.egress.mode, EgressMode::Open);
    }

    #[test]
    fn enforce_floor_verifies_ed25519_key_id_and_trust_levels() {
        let dir = tempfile::tempdir().unwrap();
        let sk = SigningKey::from_bytes(&[9u8; 32]);
        let vk = sk.verifying_key();
        let now = unix_secs_now();

        let floor = EnterprisePostureFloor {
            min_posture: IsolationPosture::Container,
            mandatory_deny_read: vec!["~/.ssh".into()],
            allowed_domains_cap: vec!["api.anthropic.com".into()],
            allow_break_glass_devcontainer: false,
        };
        let mut bundle = SignedEnterpriseFloorBundle {
            org_id: "acme-corp".into(),
            floor,
            issued_at: now - 60,
            expires_at: now + 3600,
            key_id: "corp-key-1".into(),
            sig_ed25519_b64: String::new(),
        };
        let sig = sk.sign(&bundle.signing_bytes());
        bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());

        std::fs::write(
            dir.path().join(ENTERPRISE_FLOOR_FILE),
            serde_json::to_string_pretty(&bundle).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join(ENTERPRISE_PUBKEY_FILE),
            base64::engine::general_purpose::STANDARD.encode(vk.to_bytes()),
        )
        .unwrap();
        std::fs::write(dir.path().join(ENTERPRISE_KEY_ID_FILE), "corp-key-1\n").unwrap();

        let local_verified = read_and_verify_floor_in_dir(dir.path(), false)
            .unwrap()
            .expect("verified floor");
        assert_eq!(local_verified.trust_level, FloorTrustLevel::LocalAdvisory);
        assert_eq!(local_verified.org_id, "acme-corp");

        let enforced = enforce_floor_with_config_dir(
            Some(dir.path()),
            Some(IsolationPolicy {
                posture: IsolationPosture::Native,
                ..IsolationPolicy::default()
            }),
        )
        .unwrap();
        assert_eq!(enforced.saved_policy.posture, IsolationPosture::Native);
        assert_eq!(enforced.policy.posture, IsolationPosture::Container);
        assert_eq!(enforced.trust_level, FloorTrustLevel::LocalAdvisory);
        assert_eq!(enforced.org_id.as_deref(), Some("acme-corp"));
        assert!(!enforced.violations.is_empty());

        // User-owned temp directories (and non-root parents) must never be elevated to EnterpriseEnforced.
        #[cfg(unix)]
        {
            let err = read_and_verify_floor_in_dir(dir.path(), true)
                .err()
                .expect("user-owned path must fail admin ownership check");
            assert!(err.contains("root-owned/non-writable"), "{err}");
        }
        let managed_parent = dir.path().join("parent");
        let managed_dir = managed_parent.join("managed");
        let managed_file = managed_dir.join(ENTERPRISE_FLOOR_FILE);
        let parent_err =
            verify_managed_paths_ownership(&managed_dir, &[&managed_file], |p| {
                Ok(p != managed_parent.as_path())
            })
            .expect_err("non-root managed parent directory must be rejected");
        assert!(
            parent_err.contains("parent") && parent_err.contains("root-owned/non-writable"),
            "{parent_err}"
        );
        let dir_err =
            verify_managed_paths_ownership(&managed_dir, &[&managed_file], |p| {
                Ok(p != managed_dir.as_path())
            })
            .expect_err("non-root managed directory must be rejected");
        assert!(
            dir_err.contains("dir") && dir_err.contains("root-owned/non-writable"),
            "{dir_err}"
        );

        // Key-id mismatch must be rejected even with a valid signature for another key_id.
        std::fs::write(dir.path().join(ENTERPRISE_KEY_ID_FILE), "wrong-key-id\n").unwrap();
        let mismatch_err = read_and_verify_floor_in_dir(dir.path(), false)
            .err()
            .expect("key_id mismatch must fail");
        assert!(mismatch_err.contains("does not match pinned key_id"), "{mismatch_err}");

        // Restore matching key_id, corrupt signature, and verify rejection.
        std::fs::write(dir.path().join(ENTERPRISE_KEY_ID_FILE), "corp-key-1\n").unwrap();
        bundle.sig_ed25519_b64 = base64::engine::general_purpose::STANDARD.encode([0u8; 64]);
        std::fs::write(
            dir.path().join(ENTERPRISE_FLOOR_FILE),
            serde_json::to_string_pretty(&bundle).unwrap(),
        )
        .unwrap();
        let sig_err = read_and_verify_floor_in_dir(dir.path(), false)
            .err()
            .expect("invalid signature must fail");
        assert!(sig_err.contains("signature verification failed"), "{sig_err}");
    }

    #[test]
    fn reconcile_lanes_preserves_active_ids_and_guards_empty_active_set() {
        let boot = current_boot_id().to_owned();
        let backend = FakeContainerBackend {
            kind: ContainerRuntimeKind::Docker,
            managed: vec![
                ManagedContainerInfo {
                    id: "c-keep".into(),
                    name: "waylode-lane-active".into(),
                    runtime: ContainerRuntimeKind::Docker,
                    lane_id: Some("lane-active".into()),
                    boot_id: Some(boot.clone()),
                    status: "running".into(),
                },
                ManagedContainerInfo {
                    id: "c-orphan".into(),
                    name: "waylode-lane-orphan".into(),
                    runtime: ContainerRuntimeKind::Docker,
                    lane_id: Some("lane-orphan".into()),
                    boot_id: Some(boot),
                    status: "exited".into(),
                },
            ],
            removed: Mutex::new(Vec::new()),
        };
        let backends: [&dyn ContainerBackend; 1] = [&backend];

        // Empty active_ids without confirm_empty=true must refuse before removing anything.
        let refused = reconcile_lanes_with_backends(&backends, Vec::new(), Some(false))
            .expect_err("empty active set without confirm_empty must refuse");
        assert!(refused.contains("empty active_lane_ids"), "{refused}");
        assert!(backend.removed.lock().unwrap().is_empty());

        // Populated active_ids keeps active lane and reaps orphan only.
        let report =
            reconcile_lanes_with_backends(&backends, vec!["lane-active".into()], None).unwrap();
        assert_eq!(report.kept, vec!["waylode-lane-active"]);
        assert_eq!(report.removed, vec!["waylode-lane-orphan"]);
        assert_eq!(*backend.removed.lock().unwrap(), vec!["c-orphan"]);

        // confirm_empty=true explicitly permits sweeping remaining managed containers.
        backend.removed.lock().unwrap().clear();
        let sweep = reconcile_lanes_with_backends(&backends, Vec::new(), Some(true)).unwrap();
        assert_eq!(
            sweep.removed,
            vec!["waylode-lane-active", "waylode-lane-orphan"]
        );
        assert_eq!(*backend.removed.lock().unwrap(), vec!["c-keep", "c-orphan"]);
    }

    #[test]
    fn egress_audit_snapshot_returns_recorded_entries_with_clamped_limit() {
        let log = EgressAuditLog::default();
        log.record(EgressAuditEntry {
            timestamp_secs: 10,
            method: "CONNECT".into(),
            target_host: "api.anthropic.com".into(),
            target_origin: "https://api.anthropic.com".into(),
            decision: EgressDecision::Allowed,
            credential_injected: true,
            detail: "ok".into(),
        });
        log.record(EgressAuditEntry {
            timestamp_secs: 11,
            method: "GET".into(),
            target_host: "evil.example".into(),
            target_origin: "http://evil.example".into(),
            decision: EgressDecision::BlockedAllowlist,
            credential_injected: false,
            detail: "blocked".into(),
        });

        let one = egress_audit_snapshot(&log, Some(0));
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].target_host, "evil.example");
        let all = egress_audit_snapshot(&log, Some(10));
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].target_host, "evil.example");
        assert_eq!(all[0].decision, EgressDecision::BlockedAllowlist);
        assert_eq!(all[1].target_host, "api.anthropic.com");

        // Also ensure global_egress_audit_log() responds cleanly to clamped snapshot bounds.
        assert!(egress_audit_snapshot(global_egress_audit_log(), Some(0)).len() <= 1024);
    }
}
