//! Root-owned anti-rollback state persistence for `wayloded --policy-daemon`.

use crate::remote::config::OrgPolicyBundle;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

pub const ANTI_ROLLBACK_STATE_FILE: &str = "anti-rollback.json";
const MAX_STATE_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgRollbackRecord {
    pub highest_issued_at: i64,
    #[serde(default)]
    pub last_bundle_id: String,
    #[serde(default)]
    pub last_bundle_sha256: String,
    #[serde(default)]
    pub revoked_bundle_ids: BTreeSet<String>,
}

/// Persisted anti-rollback and revocation state stored in the daemon's
/// root-owned state directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AntiRollbackState {
    #[serde(default)]
    pub orgs: BTreeMap<String, OrgRollbackRecord>,
}

impl AntiRollbackState {
    pub fn state_path(state_dir: &Path) -> PathBuf {
        state_dir.join(ANTI_ROLLBACK_STATE_FILE)
    }

    /// Loads persisted anti-rollback state from `state_dir`.
    /// Returns an empty state if the file does not yet exist; fails closed on
    /// corruption, symlink, or permission tampering.
    pub fn load_from_dir(state_dir: &Path, require_root: bool) -> Result<Self, String> {
        let path = Self::state_path(state_dir);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err(format!(
                        "refusing symlinked or non-regular anti-rollback state {}",
                        path.display()
                    ));
                }
                if meta.len() > MAX_STATE_BYTES {
                    return Err(format!(
                        "anti-rollback state {} exceeds {} byte cap",
                        path.display(),
                        MAX_STATE_BYTES
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("stat {}: {e}", path.display())),
        }
        super::mdm::verify_trust_root_path(&path, require_root)?;

        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let file = opts
            .open(&path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        let mut buf = Vec::new();
        file.take(MAX_STATE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        if buf.len() as u64 > MAX_STATE_BYTES {
            return Err(format!(
                "anti-rollback state {} exceeds {} byte cap",
                path.display(),
                MAX_STATE_BYTES
            ));
        }
        serde_json::from_slice(&buf)
            .map_err(|e| format!("corrupt anti-rollback state {}: {e}", path.display()))
    }

    /// Atomically persists anti-rollback state with restrictive permissions (`0600` on Unix).
    pub fn save_to_dir(&self, state_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(state_dir)
            .map_err(|e| format!("create state dir {}: {e}", state_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(state_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("chmod state dir {}: {e}", state_dir.display()))?;
        }
        let path = Self::state_path(state_dir);
        let tmp_path = state_dir.join(format!(
            ".{ANTI_ROLLBACK_STATE_FILE}.tmp.{}",
            std::process::id()
        ));
        let payload = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("serialize anti-rollback state: {e}"))?;

        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("open temp state {}: {e}", tmp_path.display()))?;
        file.write_all(&payload)
            .map_err(|e| format!("write temp state {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("sync temp state {}: {e}", tmp_path.display()))?;
        drop(file);
        std::fs::rename(&tmp_path, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            format!("rename temp state to {}: {e}", path.display())
        })?;
        Ok(())
    }

    /// Returns all accumulated revoked bundle IDs for `org_id`.
    pub fn revoked_ids_for(&self, org_id: &str) -> Vec<String> {
        self.orgs
            .get(org_id)
            .map(|rec| rec.revoked_bundle_ids.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Enforces monotonic `issued_at` and persistent revocation state for `bundle`.
    /// Returns `Ok(true)` if the state was updated and should be persisted.
    pub fn verify_and_record(
        &mut self,
        bundle: &OrgPolicyBundle,
        bundle_sha256: &str,
        external_revoked_ids: &[String],
    ) -> Result<bool, String> {
        let rec = self.orgs.entry(bundle.org_id.clone()).or_default();

        if !bundle.bundle_id.is_empty()
            && (rec.revoked_bundle_ids.contains(&bundle.bundle_id)
                || external_revoked_ids
                    .iter()
                    .any(|id| id == &bundle.bundle_id))
        {
            return Err(format!(
                "enterprise policy bundle '{}' is revoked in anti-rollback state",
                bundle.bundle_id
            ));
        }

        if rec.highest_issued_at > 0 && bundle.issued_at < rec.highest_issued_at {
            return Err(format!(
                "enterprise policy bundle rollback detected for org '{}': issued_at {} < highest observed {}",
                bundle.org_id, bundle.issued_at, rec.highest_issued_at
            ));
        }

        if rec.highest_issued_at > 0
            && bundle.issued_at == rec.highest_issued_at
            && !rec.last_bundle_sha256.is_empty()
            && rec.last_bundle_sha256 != bundle_sha256
        {
            return Err(format!(
                "enterprise policy bundle equivocation detected for org '{}': different payload with identical issued_at {}",
                bundle.org_id, bundle.issued_at
            ));
        }

        let mut changed = false;
        if bundle.issued_at > rec.highest_issued_at || rec.last_bundle_sha256.is_empty() {
            rec.highest_issued_at = bundle.issued_at;
            rec.last_bundle_id = bundle.bundle_id.clone();
            rec.last_bundle_sha256 = bundle_sha256.to_string();
            changed = true;
        }
        for id in &bundle.revoked_bundle_ids {
            if rec.revoked_bundle_ids.insert(id.clone()) {
                changed = true;
            }
        }
        for id in external_revoked_ids {
            if rec.revoked_bundle_ids.insert(id.clone()) {
                changed = true;
            }
        }
        Ok(changed)
    }
}
