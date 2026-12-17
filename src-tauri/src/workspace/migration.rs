//! Dry-run migration planning (`MigrationPlan`) and transactional apply
//! (`MigrationApplyReceipt`) for Waylode's guided 4-step migration wizard.
//!
//! # Two-tier security boundary
//!
//! - **Tier-A** (non-executable workspace & UI preferences):
//!   - `<waylode_config>/migration/workspace-groups.json`
//!   - `<waylode_config>/migration/git-profiles.json`
//! - **Tier-B** (security-sensitive executable definitions, `0o600` on Unix,
//!   strictly isolated from live-reloaded Tier-A UI files):
//!   - `<waylode_config>/security/mcp-servers.json`
//! - **Repository trust grants** remain exclusively owned by
//!   `crate::repository_trust`.
//!
//! Never mutates external Git client configs, `~/.gitconfig`, or `~/.ssh/`.
//! Never stores SSH private key contents or passphrases.

use crate::ipc_error::{CommandError, IpcError};
use crate::workspace::importers::{
    preview_workspace_imports_with_roots, read_bounded, validate_ssh_key_path_ref,
    DetectedClientSummary, ImportSourceFilter, ImportedGitProfile, ImportedMcpEntry,
    ImportedRepoEntry, MAX_IMPORT_FILE_BYTES,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static MIGRATION_APPLY_LOCK: Mutex<()> = Mutex::new(());

const TIER_A_DIR: &str = "migration";
const TIER_A_REPOS_FILE: &str = "workspace-groups.json";
const TIER_A_PROFILES_FILE: &str = "git-profiles.json";
const TIER_B_DIR: &str = "security";
const TIER_B_MCPS_FILE: &str = "mcp-servers.json";
const STORE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationItemStatus {
    New,
    Unchanged,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationRepoPlanItem {
    pub path: String,
    pub name: String,
    pub source: String,
    pub group: Option<String>,
    pub kind: Option<String>,
    pub exists: bool,
    pub parent_dir: Option<String>,
    pub status: MigrationItemStatus,
    pub already_imported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationParentFolder {
    pub path: String,
    pub repo_count: usize,
    pub trusted: bool,
    pub refused: Option<String>,
    pub identity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationProfilePlanItem {
    pub profile: ImportedGitProfile,
    pub status: MigrationItemStatus,
    pub already_imported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationMcpPlanItem {
    pub mcp: ImportedMcpEntry,
    pub conflict_safe_name: String,
    pub status: MigrationItemStatus,
    pub already_imported: bool,
    pub conflict_reason: Option<String>,
}

/// Complete dry-run diff preview shown before any Waylode config write occurs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationPlan {
    pub scanned_sources: Vec<String>,
    pub detected_clients: Vec<DetectedClientSummary>,
    pub repositories: Vec<MigrationRepoPlanItem>,
    pub parent_folders: Vec<MigrationParentFolder>,
    pub git_profiles: Vec<MigrationProfilePlanItem>,
    pub mcp_servers: Vec<MigrationMcpPlanItem>,
    pub tier_a_targets: Vec<String>,
    pub tier_b_targets: Vec<String>,
    pub warnings: Vec<String>,
}

/// User-confirmed selection submitted to `cmd_workspace_migration_apply`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationApplyRequest {
    #[serde(default)]
    pub repositories: Vec<ImportedRepoEntry>,
    #[serde(default)]
    pub git_profiles: Vec<ImportedGitProfile>,
    #[serde(default)]
    pub mcp_servers: Vec<ImportedMcpEntry>,
}

/// Receipt detailing every applied, skipped, and conflicted item after a
/// transactional migration apply.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationApplyReceipt {
    pub applied_repos: Vec<String>,
    pub skipped_repos: Vec<String>,
    pub applied_profiles: Vec<String>,
    pub skipped_profiles: Vec<String>,
    pub applied_mcps: Vec<String>,
    pub skipped_mcps: Vec<String>,
    pub conflicts: Vec<String>,
    pub tier_a_paths: Vec<String>,
    pub tier_b_paths: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedWorkspaceGroups {
    version: u32,
    repositories: Vec<ImportedRepoEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedGitProfiles {
    version: u32,
    profiles: Vec<ImportedGitProfile>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedMcpServers {
    version: u32,
    mcp_servers: BTreeMap<String, PersistedMcpServerSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedMcpServerSpec {
    command: String,
    args: Vec<String>,
    source: String,
}

/// IPC entry point: scans external clients read-only and computes a dry-run
/// migration plan against Waylode's owned Tier-A and Tier-B config files.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_workspace_migration_plan(
    source_kind: Option<String>,
    custom_path: Option<String>,
) -> Result<MigrationPlan, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_workspace_migration_plan"), move || {
            let filter = ImportSourceFilter::parse(source_kind.as_deref())?;
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from);
            let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
            let config_dir = crate::tool_config::default_config_dir().ok_or_else(|| {
                CommandError::plain("Waylode configuration directory is unavailable")
            })?;
            plan_workspace_migration_with_roots(
                home.as_deref(),
                appdata.as_deref(),
                &config_dir,
                filter,
                custom_path.as_deref().map(Path::new),
            )
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("workspace migration plan task failed: {e}")))?
}

/// IPC entry point: atomically applies selected repositories, Git profiles
/// (Tier-A), and MCP server definitions (Tier-B) into Waylode-owned config
/// directories.
#[cfg_attr(feature = "gui", tauri::command(async))]
pub async fn cmd_workspace_migration_apply(
    request: MigrationApplyRequest,
) -> Result<MigrationApplyReceipt, IpcError> {
    tokio::task::spawn_blocking(move || {
        crate::ipc_error::run_command_as(Some("cmd_workspace_migration_apply"), move || {
            let config_dir = crate::tool_config::default_config_dir().ok_or_else(|| {
                CommandError::plain("Waylode configuration directory is unavailable")
            })?;
            apply_workspace_migration_in_dir(&config_dir, request)
        })
    })
    .await
    .map_err(|e| IpcError::from(format!("workspace migration apply task failed: {e}")))?
}

/// Computes a deterministic, read-only `MigrationPlan` comparing discovered
/// external items against existing Waylode-owned Tier-A and Tier-B files.
pub fn plan_workspace_migration_with_roots(
    home: Option<&Path>,
    appdata: Option<&Path>,
    config_dir: &Path,
    filter: ImportSourceFilter,
    custom_path: Option<&Path>,
) -> Result<MigrationPlan, CommandError> {
    let preview = preview_workspace_imports_with_roots(home, appdata, filter, custom_path)?;
    let mut warnings = preview.warnings;

    let repos_path = tier_a_repos_path(config_dir);
    let profiles_path = tier_a_profiles_path(config_dir);
    let mcps_path = tier_b_mcps_path(config_dir);

    let existing_repos: PersistedWorkspaceGroups =
        load_store_json_or_warn(&repos_path, &mut warnings);
    let existing_profiles: PersistedGitProfiles =
        load_store_json_or_warn(&profiles_path, &mut warnings);
    let existing_mcps: PersistedMcpServers = load_store_json_or_warn(&mcps_path, &mut warnings);

    let existing_repo_paths: BTreeSet<String> = existing_repos
        .repositories
        .iter()
        .map(|r| r.path.clone())
        .collect();

    // Deduplicate repositories across sources while preserving the first
    // non-empty workspace/bookmark group.
    let mut deduped_repos: BTreeMap<String, ImportedRepoEntry> = BTreeMap::new();
    for repo in preview.repositories {
        deduped_repos
            .entry(repo.path.clone())
            .and_modify(|cur| {
                if cur.group.is_none() && repo.group.is_some() {
                    cur.group = repo.group.clone();
                }
                if cur.kind.is_none() && repo.kind.is_some() {
                    cur.kind = repo.kind.clone();
                }
            })
            .or_insert(repo);
    }

    let mut parent_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut repositories = Vec::with_capacity(deduped_repos.len());
    for repo in deduped_repos.into_values() {
        let parent_dir = Path::new(&repo.path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_string_lossy().into_owned());
        if let Some(ref parent) = parent_dir {
            if repo.exists {
                *parent_counts.entry(parent.clone()).or_insert(0) += 1;
            }
        }
        let already_imported = existing_repo_paths.contains(&repo.path);
        let status = if already_imported {
            MigrationItemStatus::Unchanged
        } else {
            MigrationItemStatus::New
        };
        repositories.push(MigrationRepoPlanItem {
            path: repo.path,
            name: repo.name,
            source: repo.source,
            group: repo.group,
            kind: repo.kind,
            exists: repo.exists,
            parent_dir,
            status,
            already_imported,
        });
    }
    repositories.sort_by(|a, b| {
        a.group
            .cmp(&b.group)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });

    // Read-only parent folder trust inspection.
    let mut parent_folders = Vec::with_capacity(parent_counts.len());
    for (folder_path, repo_count) in parent_counts {
        match crate::repository_trust::folder::inspect(&folder_path) {
            Ok(info) => parent_folders.push(MigrationParentFolder {
                path: info.path,
                repo_count,
                trusted: info.trusted,
                refused: info.refused,
                identity: Some(info.identity),
            }),
            Err(err) => parent_folders.push(MigrationParentFolder {
                path: folder_path,
                repo_count,
                trusted: false,
                refused: Some(err.message().to_owned()),
                identity: None,
            }),
        }
    }

    let existing_profile_keys: BTreeSet<String> = existing_profiles
        .profiles
        .iter()
        .map(profile_dedup_key)
        .collect();
    let git_profiles: Vec<MigrationProfilePlanItem> = preview
        .git_profiles
        .into_iter()
        .map(|profile| {
            let already_imported = existing_profile_keys.contains(&profile_dedup_key(&profile));
            let status = if already_imported {
                MigrationItemStatus::Unchanged
            } else {
                MigrationItemStatus::New
            };
            MigrationProfilePlanItem {
                profile,
                status,
                already_imported,
            }
        })
        .collect();

    // Compute conflict-safe MCP names against existing Tier-B store and
    // earlier entries in the same plan.
    let mut used_mcp_names: BTreeSet<String> = existing_mcps.mcp_servers.keys().cloned().collect();
    let mut mcp_servers = Vec::with_capacity(preview.mcp_servers.len());
    for mcp in preview.mcp_servers {
        let (status, already_imported, conflict_safe_name, conflict_reason) = if let Some(
            matched_key,
        ) =
            find_matching_persisted_mcp(&existing_mcps, &mcp.name, &mcp.command, &mcp.args)
        {
            (MigrationItemStatus::Unchanged, true, matched_key, None)
        } else if existing_mcps.mcp_servers.contains_key(&mcp.name) {
            let safe = conflict_safe_mcp_name(&mcp.name, &mcp.source, &used_mcp_names);
            used_mcp_names.insert(safe.clone());
            (
                MigrationItemStatus::Conflict,
                false,
                safe.clone(),
                Some(format!(
                    "MCP server '{}' already exists with a different command; will be imported as '{}'",
                    mcp.name, safe
                )),
            )
        } else if used_mcp_names.contains(&mcp.name) {
            let safe = conflict_safe_mcp_name(&mcp.name, &mcp.source, &used_mcp_names);
            used_mcp_names.insert(safe.clone());
            (
                MigrationItemStatus::Conflict,
                false,
                safe.clone(),
                Some(format!(
                    "Duplicate MCP server name '{}' across sources; will be imported as '{}'",
                    mcp.name, safe
                )),
            )
        } else {
            used_mcp_names.insert(mcp.name.clone());
            (MigrationItemStatus::New, false, mcp.name.clone(), None)
        };
        mcp_servers.push(MigrationMcpPlanItem {
            mcp,
            conflict_safe_name,
            status,
            already_imported,
            conflict_reason,
        });
    }

    Ok(MigrationPlan {
        scanned_sources: preview.scanned_sources,
        detected_clients: preview.detected_clients,
        repositories,
        parent_folders,
        git_profiles,
        mcp_servers,
        tier_a_targets: vec![
            repos_path.display().to_string(),
            profiles_path.display().to_string(),
        ],
        tier_b_targets: vec![mcps_path.display().to_string()],
        warnings,
    })
}

/// Applies selected migration items transactionally into Waylode-owned Tier-A
/// and Tier-B staging files. Serializes concurrent applies, refuses symlinks
/// on any target file or parent directory, fails closed if an existing store
/// cannot be decoded, enforces the same 4 MiB size cap as the reader, and
/// surfaces any rollback errors if a write fails.
pub fn apply_workspace_migration_in_dir(
    config_dir: &Path,
    request: MigrationApplyRequest,
) -> Result<MigrationApplyReceipt, CommandError> {
    let _apply_guard = MIGRATION_APPLY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let repos_path = tier_a_repos_path(config_dir);
    let profiles_path = tier_a_profiles_path(config_dir);
    let mcps_path = tier_b_mcps_path(config_dir);

    // Pre-flight symlink refusal across both Tier-A and Tier-B targets.
    verify_no_symlink_target(config_dir, &repos_path)?;
    verify_no_symlink_target(config_dir, &profiles_path)?;
    verify_no_symlink_target(config_dir, &mcps_path)?;

    let mut receipt = MigrationApplyReceipt::default();

    // Fail closed when an existing store is unreadable, oversized, or contains
    // invalid JSON so we never overwrite preserved user data with an empty store.
    let mut repos_store: PersistedWorkspaceGroups = load_store_json(&repos_path)
        .map_err(CommandError::plain)?
        .unwrap_or(PersistedWorkspaceGroups {
            version: STORE_SCHEMA_VERSION,
            repositories: Vec::new(),
        });
    repos_store.version = STORE_SCHEMA_VERSION;

    let mut profiles_store: PersistedGitProfiles = load_store_json(&profiles_path)
        .map_err(CommandError::plain)?
        .unwrap_or(PersistedGitProfiles {
            version: STORE_SCHEMA_VERSION,
            profiles: Vec::new(),
        });
    profiles_store.version = STORE_SCHEMA_VERSION;

    let mut mcps_store: PersistedMcpServers = load_store_json(&mcps_path)
        .map_err(CommandError::plain)?
        .unwrap_or(PersistedMcpServers {
            version: STORE_SCHEMA_VERSION,
            mcp_servers: BTreeMap::new(),
        });
    mcps_store.version = STORE_SCHEMA_VERSION;

    // 1. Repositories & workspace/bookmark groups (Tier-A)
    let mut existing_repo_paths: BTreeSet<String> = repos_store
        .repositories
        .iter()
        .map(|r| r.path.clone())
        .collect();
    let mut repos_dirty = false;
    for mut repo in request.repositories {
        repo.path = repo.path.trim().to_owned();
        if repo.path.is_empty() {
            continue;
        }
        if !existing_repo_paths.insert(repo.path.clone()) {
            receipt.skipped_repos.push(repo.path);
            continue;
        }
        repo.name = crate::ledger::redact::text(repo.name.trim());
        repo.group = repo
            .group
            .map(|g| crate::ledger::redact::text(g.trim()))
            .filter(|g| !g.is_empty());
        receipt.applied_repos.push(repo.path.clone());
        repos_store.repositories.push(repo);
        repos_dirty = true;
    }

    // 2. Git author profiles & validated SSH key path references (Tier-A)
    let mut existing_profile_keys: BTreeSet<String> = profiles_store
        .profiles
        .iter()
        .map(profile_dedup_key)
        .collect();
    let mut profiles_dirty = false;
    for profile in request.git_profiles {
        let sanitized = sanitize_profile_for_apply(profile, &mut receipt.warnings);
        let key = profile_dedup_key(&sanitized);
        if !existing_profile_keys.insert(key) {
            receipt.skipped_profiles.push(sanitized.name);
            continue;
        }
        receipt.applied_profiles.push(sanitized.name.clone());
        profiles_store.profiles.push(sanitized);
        profiles_dirty = true;
    }

    // 3. MCP server definitions (Tier-B, conflict-safe naming)
    let mut used_mcp_names: BTreeSet<String> = mcps_store.mcp_servers.keys().cloned().collect();
    let mut mcps_dirty = false;
    for mcp in request.mcp_servers {
        let name = crate::ledger::redact::text(mcp.name.trim());
        let command = crate::ledger::redact::text(mcp.command.trim());
        let args: Vec<String> = mcp
            .args
            .into_iter()
            .map(|a| crate::ledger::redact::text(&a))
            .collect();
        if name.is_empty() || command.is_empty() {
            continue;
        }
        if let Some(existing_key) = find_matching_persisted_mcp(&mcps_store, &name, &command, &args)
        {
            receipt.skipped_mcps.push(existing_key);
            continue;
        }
        if mcps_store.mcp_servers.contains_key(&name) {
            let safe_name = conflict_safe_mcp_name(&name, &mcp.source, &used_mcp_names);
            used_mcp_names.insert(safe_name.clone());
            receipt.conflicts.push(format!("{name} -> {safe_name}"));
            receipt.applied_mcps.push(safe_name.clone());
            mcps_store.mcp_servers.insert(
                safe_name,
                PersistedMcpServerSpec {
                    command,
                    args,
                    source: mcp.source,
                },
            );
            mcps_dirty = true;
        } else {
            used_mcp_names.insert(name.clone());
            receipt.applied_mcps.push(name.clone());
            mcps_store.mcp_servers.insert(
                name,
                PersistedMcpServerSpec {
                    command,
                    args,
                    source: mcp.source,
                },
            );
            mcps_dirty = true;
        }
    }

    // Prepare transactional batch of writes.
    let mut planned_writes: Vec<(PathBuf, Vec<u8>, bool)> = Vec::new();
    if repos_dirty {
        let bytes = serde_json::to_vec_pretty(&repos_store)
            .map_err(|e| CommandError::plain(format!("serialize workspace groups: {e}")))?;
        planned_writes.push((repos_path.clone(), bytes, false));
    }
    if profiles_dirty {
        let bytes = serde_json::to_vec_pretty(&profiles_store)
            .map_err(|e| CommandError::plain(format!("serialize git profiles: {e}")))?;
        planned_writes.push((profiles_path.clone(), bytes, false));
    }
    if mcps_dirty {
        let bytes = serde_json::to_vec_pretty(&mcps_store)
            .map_err(|e| CommandError::plain(format!("serialize mcp servers: {e}")))?;
        planned_writes.push((mcps_path.clone(), bytes, true));
    }

    // Enforce the same size bound as `read_bounded` so a written store can
    // never exceed what subsequent plans and applies are allowed to read.
    for (path, bytes, _) in &planned_writes {
        if bytes.len() as u64 > MAX_IMPORT_FILE_BYTES {
            return Err(CommandError::plain(format!(
                "Refusing to write {}: serialized size ({} bytes) exceeds {} byte limit",
                path.display(),
                bytes.len(),
                MAX_IMPORT_FILE_BYTES
            )));
        }
    }

    // Snapshot existing bytes for rollback if any write fails.
    let mut snapshots: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::with_capacity(planned_writes.len());
    for (path, _, _) in &planned_writes {
        let prev =
            if path.exists() {
                Some(std::fs::read(path).map_err(|e| {
                    CommandError::plain(format!("snapshot {}: {e}", path.display()))
                })?)
            } else {
                None
            };
        snapshots.push((path.clone(), prev));
    }

    let mut written_indices: Vec<usize> = Vec::new();
    for (idx, (path, bytes, is_tier_b)) in planned_writes.iter().enumerate() {
        if let Err(err) = write_tier_file(config_dir, path, bytes, *is_tier_b) {
            // Roll back any files already written in this transaction and report
            // any restoration failures instead of discarding them.
            let mut rollback_errors: Vec<String> = Vec::new();
            for done_idx in written_indices.into_iter().rev() {
                let (rb_path, prev) = &snapshots[done_idx];
                match prev.as_deref() {
                    Some(old_bytes) => {
                        if let Err(rb_err) =
                            devmap_query::write_atomic(rb_path.as_path(), old_bytes)
                        {
                            rollback_errors
                                .push(format!("restore {}: {rb_err}", rb_path.display()));
                        }
                    }
                    None => {
                        if let Err(rb_err) = std::fs::remove_file(rb_path.as_path()) {
                            rollback_errors.push(format!("remove {}: {rb_err}", rb_path.display()));
                        }
                    }
                }
            }
            if !rollback_errors.is_empty() {
                return Err(CommandError::plain(format!(
                    "{} (rollback incomplete: {})",
                    err.message(),
                    rollback_errors.join("; ")
                )));
            }
            return Err(err);
        }
        written_indices.push(idx);
        if *is_tier_b {
            receipt.tier_b_paths.push(path.display().to_string());
        } else {
            receipt.tier_a_paths.push(path.display().to_string());
        }
    }

    Ok(receipt)
}

/// Conflict-safe MCP server name generator matching frontend
/// `workspaceImportMerge.ts`.
pub fn conflict_safe_mcp_name(name: &str, source: &str, existing: &BTreeSet<String>) -> String {
    if !existing.contains(name) {
        return name.to_owned();
    }
    let clean_source: String = source
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let base = format!("{name}-{clean_source}");
    if !existing.contains(&base) {
        return base;
    }
    let mut suffix = 2u32;
    loop {
        let candidate = format!("{base}-{suffix}");
        if !existing.contains(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

fn tier_a_repos_path(config_dir: &Path) -> PathBuf {
    config_dir.join(TIER_A_DIR).join(TIER_A_REPOS_FILE)
}

fn tier_a_profiles_path(config_dir: &Path) -> PathBuf {
    config_dir.join(TIER_A_DIR).join(TIER_A_PROFILES_FILE)
}

fn tier_b_mcps_path(config_dir: &Path) -> PathBuf {
    config_dir.join(TIER_B_DIR).join(TIER_B_MCPS_FILE)
}

fn profile_dedup_key(p: &ImportedGitProfile) -> String {
    format!(
        "{}|{}|{}|{}",
        p.source.to_ascii_lowercase(),
        p.author_name.as_deref().unwrap_or("").to_ascii_lowercase(),
        p.author_email.as_deref().unwrap_or("").to_ascii_lowercase(),
        p.ssh_key_path.as_deref().unwrap_or("")
    )
}

fn sanitize_profile_for_apply(
    profile: ImportedGitProfile,
    warnings: &mut Vec<String>,
) -> ImportedGitProfile {
    let (ssh_key_path, ssh_key_exists) = match profile.ssh_key_path.as_deref() {
        Some(raw) => match validate_ssh_key_path_ref(raw, warnings) {
            Some((validated, exists)) => (Some(validated), exists),
            None => (None, false),
        },
        None => (None, false),
    };
    let signing_key = profile
        .signing_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains("-----BEGIN") && !s.contains('\n'))
        .map(crate::ledger::redact::text);
    ImportedGitProfile {
        id: crate::ledger::redact::text(profile.id.trim()),
        name: crate::ledger::redact::text(profile.name.trim()),
        author_name: profile
            .author_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(crate::ledger::redact::text),
        author_email: profile
            .author_email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(crate::ledger::redact::text),
        signing_key,
        ssh_key_path,
        ssh_key_exists,
        use_ssh_agent: profile.use_ssh_agent,
        source: profile.source,
    }
}

fn find_matching_persisted_mcp(
    store: &PersistedMcpServers,
    name: &str,
    command: &str,
    args: &[String],
) -> Option<String> {
    if let Some(existing) = store.mcp_servers.get(name) {
        if existing.command == command && existing.args == args {
            return Some(name.to_owned());
        }
    }
    let prefix = format!("{name}-");
    for (key, existing) in &store.mcp_servers {
        if key.starts_with(&prefix) && existing.command == command && existing.args == args {
            return Some(key.clone());
        }
    }
    None
}

fn load_store_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("Could not stat {}: {err}", path.display())),
    }
    let text = read_bounded(path)?;
    serde_json::from_str::<T>(&text)
        .map(Some)
        .map_err(|e| format!("Could not parse {}: {e}", path.display()))
}

fn load_store_json_or_warn<T: serde::de::DeserializeOwned + Default>(
    path: &Path,
    warnings: &mut Vec<String>,
) -> T {
    match load_store_json(path) {
        Ok(Some(val)) => val,
        Ok(None) => T::default(),
        Err(err) => {
            warnings.push(err);
            T::default()
        }
    }
}

fn verify_no_symlink_target(config_dir: &Path, target: &Path) -> Result<(), CommandError> {
    if let Ok(meta) = std::fs::symlink_metadata(config_dir) {
        if meta.file_type().is_symlink() {
            return Err(CommandError::plain(format!(
                "Refusing symlinked Waylode config directory: {}",
                config_dir.display()
            )));
        }
    }
    if let Some(parent) = target.parent() {
        if let Ok(meta) = std::fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(CommandError::plain(format!(
                    "Refusing symlink or non-directory parent: {}",
                    parent.display()
                )));
            }
        }
    }
    if let Ok(meta) = std::fs::symlink_metadata(target) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(CommandError::plain(format!(
                "Refusing symlink or non-regular target file: {}",
                target.display()
            )));
        }
    }
    Ok(())
}

fn write_tier_file(
    config_dir: &Path,
    path: &Path,
    bytes: &[u8],
    is_tier_b: bool,
) -> Result<(), CommandError> {
    #[cfg(not(unix))]
    let _ = is_tier_b;
    verify_no_symlink_target(config_dir, path)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            CommandError::plain(format!("create directory {}: {e}", parent.display()))
        })?;
        #[cfg(unix)]
        if is_tier_b {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    verify_no_symlink_target(config_dir, path)?;
    devmap_query::write_atomic(path, bytes)
        .map_err(|e| CommandError::plain(format!("write {}: {e}", path.display())))?;
    #[cfg(unix)]
    if is_tier_b {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}
