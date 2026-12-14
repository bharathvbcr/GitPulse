//! Safe, opt-in vault-to-worktree `.env` / secret file hydration & drift check.
//!
//! Security invariants:
//! - Never resolves `op://` references to disk: `Payload.content` is written
//!   literally so `NAME=op://...` stays a reference string on disk.
//! - Verifies `.gitignore` and untracked status (`worktree_include::is_ignored_in_worktree`)
//!   before writing any file into a linked worktree.
//! - Rejects symlinked parent directories (`make_safe_parents`) and opens targets
//!   with `O_NOFOLLOW` + `0600` permissions on Unix.
//! - Never returns secret values over IPC; reports only file names, counts,
//!   variable names, and drift categories.

use super::dotenv;
use super::enclave::{DIALOG_DEADLINE, UNLOCK_REASON};
use super::error::{Result, VaultError};
use super::format::{self, Kind, Payload};
use super::keyring::Keyring;
use super::service::Anchors;
use super::wire::{VaultDriftItem, VaultDriftKind, VaultDriftReport, VaultHydrateOutcome};
use crate::engine::cow_clone::worktree_include;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

fn verify_worktree_in_family(
    anchors: &dyn Anchors,
    repo_path: &str,
    worktree_path: &str,
) -> Result<std::path::PathBuf> {
    let wt = Path::new(worktree_path);
    let meta =
        fs::symlink_metadata(wt).map_err(|e| VaultError::HydrateRefused(e.kind().to_string()))?;
    if !meta.is_dir() {
        return Err(VaultError::HydrateRefused(
            "worktree path is not a real directory".into(),
        ));
    }
    let repo_anchor = anchors.anchor(repo_path)?;
    let wt_anchor = anchors.anchor(worktree_path)?;
    if repo_anchor != wt_anchor {
        return Err(VaultError::HydrateRefused(
            "worktree does not belong to the same repository family".into(),
        ));
    }
    Ok(wt.to_path_buf())
}

fn read_worktree_nofollow_bounded(path: &Path, cap: usize) -> Result<Option<Vec<u8>>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(VaultError::io(&e)),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(VaultError::HydrateRefused(
            "target is a symlink or non-regular file".into(),
        ));
    }
    if usize::try_from(meta.len()).map_or(true, |len| len > cap) {
        return Err(VaultError::TooLarge);
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path).map_err(|e| VaultError::io(&e))?;
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(cap as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| VaultError::io(&e))?;
    if buf.len() > cap {
        return Err(VaultError::TooLarge);
    }
    Ok(Some(buf))
}

fn write_worktree_nofollow_0600(path: &Path, bytes: &[u8], overwrite: bool) -> Result<bool> {
    let parent = path.parent().ok_or(VaultError::Io("NoParent".into()))?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(VaultError::HydrateRefused(
                    "refusing to overwrite symlink or non-regular file".into(),
                ));
            }
            if !overwrite {
                return Ok(false);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(VaultError::io(&e)),
    }

    let tmp = parent.join(format!(".tmp-wt-{}", format::hex(&format::random::<8>()?)));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let res = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        if overwrite {
            if let Ok(meta) = fs::symlink_metadata(path) {
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "symlink appeared at target",
                    ));
                }
            }
            fs::rename(&tmp, path).map(|()| true)
        } else {
            match fs::hard_link(&tmp, path) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(e),
            }
        }
    })();
    match res {
        Ok(placed) => {
            if !overwrite || !placed {
                let _ = fs::remove_file(&tmp);
            }
            Ok(placed)
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(VaultError::io(&err))
        }
    }
}

fn collect_reference_var_names(payload: &Payload) -> Vec<String> {
    if payload.kind != Kind::Dotenv {
        return Vec::new();
    }
    let Ok(text) = std::str::from_utf8(&payload.content) else {
        return Vec::new();
    };
    let Ok(entries) = dotenv::parse(text) else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter(|e| e.is_reference())
        .map(|e| e.name)
        .collect()
}

fn collect_var_names(payload: &Payload) -> Vec<String> {
    if payload.kind != Kind::Dotenv {
        return Vec::new();
    }
    let Ok(text) = std::str::from_utf8(&payload.content) else {
        return Vec::new();
    };
    let Ok(entries) = dotenv::parse(text) else {
        return Vec::new();
    };
    entries.into_iter().map(|e| e.name).collect()
}

fn collect_literal_values(payload: &Payload) -> Vec<String> {
    if payload.kind != Kind::Dotenv {
        return Vec::new();
    }
    let Ok(text) = std::str::from_utf8(&payload.content) else {
        return Vec::new();
    };
    let Ok(entries) = dotenv::parse(text) else {
        return Vec::new();
    };
    entries
        .into_iter()
        .filter(|e| !e.is_reference() && e.value.len() >= super::mask::MIN_MASK_LEN)
        .map(|e| (*e.value).clone())
        .collect()
}

pub fn hydrate_worktree(
    keyring: &Keyring,
    anchors: &dyn Anchors,
    repo_path: &str,
    worktree_path: &str,
    file_ids: Option<&[String]>,
    overwrite: bool,
) -> Result<VaultHydrateOutcome> {
    let wt_root = verify_worktree_in_family(anchors, repo_path, worktree_path)?;
    let repo_id = format::repo_id(&anchors.anchor(repo_path)?);
    let all_ids = keyring.store().files(&repo_id)?;
    let filter: Option<HashSet<String>> = file_ids.map(|ids| ids.iter().cloned().collect());

    keyring.unlock(UNLOCK_REASON, DIALOG_DEADLINE)?;
    let payloads: Vec<Payload> = keyring.with_key(|master| {
        let mut out = Vec::new();
        for id in &all_ids {
            let id_hex = format::hex(id);
            if let Some(ref set) = filter {
                if !set.contains(&id_hex) {
                    continue;
                }
            }
            let (_, payload) = keyring.store().read_current(master, &repo_id, id)?;
            out.push(payload);
        }
        Ok(out)
    })?;

    let mut hydrated_names = Vec::new();
    let mut skipped_names = Vec::new();
    let mut reference_only_names = Vec::new();
    let mut hydrated_literals: Vec<String> = Vec::new();

    for payload in payloads {
        if Payload::check_name(&payload.name).is_err() {
            skipped_names.push(payload.name);
            continue;
        }
        let ignored = worktree_include::is_ignored_in_worktree(&wt_root, &payload.name)
            .map_err(VaultError::HydrateRefused)?;
        if !ignored {
            skipped_names.push(payload.name);
            continue;
        }
        if worktree_include::make_safe_parents(&wt_root, &payload.name).is_err() {
            skipped_names.push(payload.name);
            continue;
        }
        let dest = wt_root.join(&payload.name);
        match write_worktree_nofollow_0600(&dest, &payload.content, overwrite) {
            Ok(true) => {
                for var_name in collect_reference_var_names(&payload) {
                    reference_only_names.push(format!("{}:{var_name}", payload.name));
                }
                hydrated_literals.extend(collect_literal_values(&payload));
                hydrated_names.push(payload.name);
            }
            Ok(false) | Err(VaultError::HydrateRefused(_)) => {
                skipped_names.push(payload.name);
            }
            Err(other) => return Err(other),
        }
    }

    if !hydrated_literals.is_empty() {
        let scope = fs::canonicalize(&wt_root)
            .unwrap_or_else(|_| wt_root.clone())
            .to_string_lossy()
            .into_owned();
        super::mask::SessionMasker::global().register_hydrated(&scope, hydrated_literals);
    }

    Ok(VaultHydrateOutcome {
        hydrated_count: u32::try_from(hydrated_names.len()).unwrap_or(u32::MAX),
        skipped_count: u32::try_from(skipped_names.len()).unwrap_or(u32::MAX),
        hydrated_names,
        skipped_names,
        reference_only_names,
    })
}

pub fn worktree_drift(
    keyring: &Keyring,
    anchors: &dyn Anchors,
    repo_path: &str,
    worktree_path: &str,
) -> Result<VaultDriftReport> {
    let wt_root = verify_worktree_in_family(anchors, repo_path, worktree_path)?;
    let repo_id = format::repo_id(&anchors.anchor(repo_path)?);
    let ids = keyring.store().files(&repo_id)?;
    let loaded = keyring.with_key(|master| {
        let mut out = Vec::new();
        for id in &ids {
            let (_, payload) = keyring.store().read_current(master, &repo_id, id)?;
            out.push((format::hex(id), payload));
        }
        Ok(out)
    });
    let entries = match loaded {
        Ok(v) => v,
        Err(VaultError::Locked) => {
            return Ok(VaultDriftReport {
                locked: true,
                in_sync_count: 0,
                drifted_count: 0,
                items: Vec::new(),
            });
        }
        Err(other) => return Err(other),
    };

    let mut items = Vec::with_capacity(entries.len());
    let mut in_sync_count = 0u32;
    let mut drifted_count = 0u32;

    for (file_id, payload) in entries {
        let variable_names = collect_var_names(&payload);
        let ignored =
            worktree_include::is_ignored_in_worktree(&wt_root, &payload.name).unwrap_or(false);
        let status = if !ignored {
            VaultDriftKind::NotIgnored
        } else {
            let target = wt_root.join(&payload.name);
            match read_worktree_nofollow_bounded(&target, super::MAX_FILE_BYTES) {
                Ok(None) => VaultDriftKind::MissingInWorktree,
                Ok(Some(disk_bytes)) => {
                    if format::sha256_hex(&disk_bytes) == format::sha256_hex(&payload.content) {
                        VaultDriftKind::InSync
                    } else {
                        VaultDriftKind::ModifiedInWorktree
                    }
                }
                Err(VaultError::HydrateRefused(_)) => VaultDriftKind::SkippedSymlink,
                Err(_) => VaultDriftKind::ModifiedInWorktree,
            }
        };
        if status == VaultDriftKind::InSync {
            in_sync_count += 1;
        } else {
            drifted_count += 1;
        }
        items.push(VaultDriftItem {
            file_id,
            name: payload.name,
            status,
            variable_names,
        });
    }

    Ok(VaultDriftReport {
        locked: false,
        in_sync_count,
        drifted_count,
        items,
    })
}

/// Opt-in vault automation settings for worktree hydration.
#[derive(Debug, Clone, Copy, Default)]
pub struct VaultAutomationSettings {
    pub auto_hydrate_worktrees: bool,
    pub auto_vault_sync: bool,
}

/// Opt-in worktree hydration (`W-09`): runs only when `settings.auto_hydrate_worktrees`
/// is true AND the vault is already unlocked (`is_unlocked()`). Never prompts for unlock.
pub(crate) fn auto_hydrate_new_worktree_with(
    service: &super::service::Service,
    settings: VaultAutomationSettings,
    repo_path: &str,
    worktree_path: &str,
) -> Result<Option<VaultHydrateOutcome>> {
    if !settings.auto_hydrate_worktrees || !service.keyring().is_unlocked() {
        return Ok(None);
    }
    hydrate_worktree(
        service.keyring(),
        service.anchors(),
        repo_path,
        worktree_path,
        None,
        false,
    )
    .map(Some)
}

/// Process-global entry point for worktree creation callers (`W-09`).
#[allow(dead_code)]
pub(crate) fn auto_hydrate_new_worktree(
    repo_path: &str,
    worktree_path: &str,
) -> Result<Option<VaultHydrateOutcome>> {
    let settings = VaultAutomationSettings::default();
    if !settings.auto_hydrate_worktrees {
        return Ok(None);
    }
    let Some(service) = super::service::Service::global() else {
        return Ok(None);
    };
    auto_hydrate_new_worktree_with(service, settings, repo_path, worktree_path)
}
