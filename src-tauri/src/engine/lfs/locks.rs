//! Git LFS File Locking REST API client.
//!
//! Reference: <https://github.com/git-lfs/git-lfs/blob/main/docs/api/locking.md>

use crate::engine::lfs::auth::{lfs_http_client, LfsEndpointAuth};
use crate::engine::lfs::batch::block_on_lfs;
use crate::engine::lfs::LfsLock;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};

const LFS_MEDIA_TYPE: &str = "application/vnd.git-lfs+json";

#[derive(Deserialize)]
struct LockOwnerWire {
    name: String,
}

#[derive(Deserialize)]
struct LockWire {
    id: String,
    path: String,
    #[serde(default)]
    locked_at: String,
    #[serde(default)]
    owner: Option<LockOwnerWire>,
}

impl From<LockWire> for LfsLock {
    fn from(wire: LockWire) -> Self {
        Self {
            id: wire.id,
            path: wire.path,
            owner: wire.owner.map(|o| o.name).unwrap_or_default(),
            locked_at: wire.locked_at,
        }
    }
}

#[derive(Deserialize)]
struct ListLocksResponse {
    #[serde(default)]
    locks: Vec<LockWire>,
}

#[derive(Serialize)]
struct CreateLockRequest<'a> {
    path: &'a str,
}

#[derive(Deserialize)]
struct SingleLockResponse {
    lock: LockWire,
}

#[derive(Serialize)]
struct UnlockRequest {
    force: bool,
}

/// Lists active LFS locks from `GET <endpoint>/locks`.
pub fn list_locks(auth: &LfsEndpointAuth) -> Result<Vec<LfsLock>, CommandError> {
    block_on_lfs(async {
        let client = lfs_http_client(auth.is_loopback_http())?;
        let url = format!("{}/locks", auth.endpoint);
        let mut req = client
            .get(&url)
            .header(http::header::ACCEPT, LFS_MEDIA_TYPE);
        for (k, v) in auth.headers() {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| CommandError::from(format!("LFS list locks request failed: {e}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| CommandError::from(format!("Failed reading LFS locks response: {e}")))?;
        if !status.is_success() {
            return Err(format!("LFS locks server returned HTTP {}", status.as_u16()).into());
        }
        let parsed: ListLocksResponse = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid LFS locks JSON: {e}")))?;
        Ok(parsed.locks.into_iter().map(LfsLock::from).collect())
    })
}

/// Acquires an LFS lock via `POST <endpoint>/locks`.
pub fn create_lock(auth: &LfsEndpointAuth, path: &str) -> Result<LfsLock, CommandError> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("LFS lock path cannot be empty".into());
    }
    block_on_lfs(async {
        let client = lfs_http_client(auth.is_loopback_http())?;
        let url = format!("{}/locks", auth.endpoint);
        let payload = serde_json::to_vec(&CreateLockRequest { path: trimmed })
            .map_err(|e| CommandError::from(format!("Failed encoding lock request: {e}")))?;
        let mut req = client
            .post(&url)
            .header(http::header::ACCEPT, LFS_MEDIA_TYPE)
            .header(http::header::CONTENT_TYPE, LFS_MEDIA_TYPE)
            .body(payload);
        for (k, v) in auth.headers() {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| CommandError::from(format!("LFS create lock request failed: {e}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| CommandError::from(format!("Failed reading LFS lock response: {e}")))?;
        if !status.is_success() {
            return Err(format!("LFS lock server returned HTTP {}", status.as_u16()).into());
        }
        let parsed: SingleLockResponse = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid LFS lock response JSON: {e}")))?;
        Ok(LfsLock::from(parsed.lock))
    })
}

/// Releases an LFS lock via `POST <endpoint>/locks/:id/unlock`.
pub fn delete_lock(
    auth: &LfsEndpointAuth,
    lock_id: &str,
    force: bool,
) -> Result<LfsLock, CommandError> {
    let id = lock_id.trim();
    if id.is_empty()
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || id.chars().any(char::is_control)
    {
        return Err("Invalid LFS lock ID".into());
    }
    block_on_lfs(async {
        let client = lfs_http_client(auth.is_loopback_http())?;
        let url = format!("{}/locks/{id}/unlock", auth.endpoint);
        let payload = serde_json::to_vec(&UnlockRequest { force })
            .map_err(|e| CommandError::from(format!("Failed encoding unlock request: {e}")))?;
        let mut req = client
            .post(&url)
            .header(http::header::ACCEPT, LFS_MEDIA_TYPE)
            .header(http::header::CONTENT_TYPE, LFS_MEDIA_TYPE)
            .body(payload);
        for (k, v) in auth.headers() {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| CommandError::from(format!("LFS unlock request failed: {e}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| CommandError::from(format!("Failed reading LFS unlock response: {e}")))?;
        if !status.is_success() {
            return Err(format!("LFS unlock server returned HTTP {}", status.as_u16()).into());
        }
        let parsed: SingleLockResponse = serde_json::from_slice(&bytes)
            .map_err(|e| CommandError::from(format!("Invalid LFS unlock response JSON: {e}")))?;
        Ok(LfsLock::from(parsed.lock))
    })
}
