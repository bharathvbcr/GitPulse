//! Git LFS HTTP Batch API client (download and upload with SHA-256 verification and progress).
//!
//! Reference: <https://github.com/git-lfs/git-lfs/blob/main/docs/api/batch.md>

use crate::engine::lfs::auth::{is_loopback_http_url, lfs_http_client, LfsEndpointAuth};
use crate::engine::lfs::storage::{has_object, object_path, StagedObjectWriter};
use crate::engine::lfs::LfsTransferProgress;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const LFS_MEDIA_TYPE: &str = "application/vnd.git-lfs+json";

/// An object requested in a Batch API transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchObjectSpec {
    pub oid: String,
    pub size: u64,
    pub path: Option<String>,
}

#[derive(Serialize)]
struct BatchRequest<'a> {
    operation: &'a str,
    transfers: Vec<&'a str>,
    objects: Vec<BatchRequestObject<'a>>,
    hash_algo: &'a str,
}

#[derive(Serialize)]
struct BatchRequestObject<'a> {
    oid: &'a str,
    size: u64,
}

#[derive(Deserialize)]
struct BatchResponse {
    #[serde(default)]
    objects: Vec<BatchResponseObject>,
}

#[derive(Deserialize)]
struct BatchResponseObject {
    oid: String,
    size: u64,
    #[serde(default)]
    actions: Option<BatchActions>,
    #[serde(default)]
    error: Option<BatchObjectError>,
}

#[derive(Deserialize)]
struct BatchActions {
    #[serde(default)]
    download: Option<BatchActionHref>,
    #[serde(default)]
    upload: Option<BatchActionHref>,
    #[serde(default)]
    verify: Option<BatchActionHref>,
}

#[derive(Deserialize)]
struct BatchActionHref {
    href: String,
    #[serde(default)]
    header: HashMap<String, String>,
}

#[derive(Deserialize)]
struct BatchObjectError {
    code: u16,
    message: String,
}

/// Summary of a completed batch transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchTransferOutcome {
    pub transferred_objects: usize,
    pub transferred_bytes: u64,
    pub skipped_objects: usize,
}

/// Runs an async block on the current Tokio runtime or a lightweight local runtime.
pub(crate) fn block_on_lfs<F, T>(fut: F) -> Result<T, CommandError>
where
    F: std::future::Future<Output = Result<T, CommandError>>,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(fut))
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| CommandError::from(format!("Could not start async LFS runtime: {e}")))?;
        rt.block_on(fut)
    }
}

/// Negotiates and downloads `specs` into `<git_common_dir>/lfs/objects`, verifying SHA-256
/// and byte size on every object before moving it into the object store.
pub fn batch_download(
    git_common_dir: &Path,
    auth: &LfsEndpointAuth,
    specs: &[BatchObjectSpec],
    on_progress: &mut dyn FnMut(&LfsTransferProgress),
) -> Result<BatchTransferOutcome, CommandError> {
    if specs.is_empty() {
        return Ok(BatchTransferOutcome {
            transferred_objects: 0,
            transferred_bytes: 0,
            skipped_objects: 0,
        });
    }

    let requested: HashMap<&str, &BatchObjectSpec> =
        specs.iter().map(|s| (s.oid.as_str(), s)).collect();

    block_on_lfs(async {
        let client = lfs_http_client(auth.is_loopback_http())?;
        let batch_url = auth.endpoint_url(&["objects", "batch"])?;
        let body = BatchRequest {
            operation: "download",
            transfers: vec!["basic"],
            objects: specs
                .iter()
                .map(|s| BatchRequestObject {
                    oid: &s.oid,
                    size: s.size,
                })
                .collect(),
            hash_algo: "sha256",
        };
        let payload = serde_json::to_vec(&body)
            .map_err(|e| CommandError::from(format!("Failed to encode LFS batch request: {e}")))?;

        let mut req = client
            .post(&batch_url)
            .header(http::header::ACCEPT, LFS_MEDIA_TYPE)
            .header(http::header::CONTENT_TYPE, LFS_MEDIA_TYPE)
            .body(payload);
        for (k, v) in auth.headers() {
            req = req.header(k.as_str(), v.as_str());
        }

        let resp = req
            .send()
            .await
            .map_err(|e| CommandError::from(format!("LFS batch download request failed: {e}")))?;
        let status = resp.status();
        let resp_bytes = resp
            .bytes()
            .await
            .map_err(|e| CommandError::from(format!("Failed reading LFS batch response: {e}")))?;
        if !status.is_success() {
            return Err(format!("LFS batch server returned HTTP {}", status.as_u16()).into());
        }

        let batch: BatchResponse = serde_json::from_slice(&resp_bytes)
            .map_err(|e| CommandError::from(format!("Invalid LFS batch response JSON: {e}")))?;

        let objects_total = requested.len();
        let mut transferred_objects = 0usize;
        let mut transferred_bytes = 0u64;
        let mut skipped_objects = 0usize;
        let mut seen_oids: HashSet<String> = HashSet::with_capacity(requested.len());
        let mut unresolved: Vec<String> = Vec::new();
        let mut processed = 0usize;

        for obj in batch.objects.into_iter() {
            let Some(spec) = requested.get(obj.oid.as_str()).copied() else {
                return Err(format!(
                    "LFS batch download response contained unexpected object OID {}",
                    obj.oid
                )
                .into());
            };
            if !seen_oids.insert(obj.oid.clone()) {
                return Err(format!(
                    "LFS batch download response contained duplicate object OID {}",
                    obj.oid
                )
                .into());
            }
            if let Some(err) = obj.error {
                return Err(format!(
                    "LFS server error for {} (HTTP {}): {}",
                    obj.oid, err.code, err.message
                )
                .into());
            }
            if obj.size != spec.size {
                return Err(format!(
                    "LFS batch download size mismatch for {}: requested {} bytes, server returned {} bytes",
                    obj.oid, spec.size, obj.size
                )
                .into());
            }

            let Some(action) = obj.actions.and_then(|a| a.download) else {
                if has_object(git_common_dir, &obj.oid) {
                    skipped_objects += 1;
                    processed += 1;
                    on_progress(&LfsTransferProgress {
                        oid: obj.oid,
                        path: spec.path.clone(),
                        operation: "download".to_string(),
                        bytes_transferred: spec.size,
                        bytes_total: spec.size,
                        objects_done: processed,
                        objects_total,
                        done: processed == objects_total,
                    });
                } else {
                    unresolved.push(obj.oid);
                }
                continue;
            };

            if !action.href.starts_with("https://")
                && !(auth.is_loopback_http() && is_loopback_http_url(&action.href))
            {
                return Err("Refusing insecure LFS download URL".into());
            }

            let mut dl_req = client.get(&action.href);
            for (k, v) in &action.header {
                dl_req = dl_req.header(k.as_str(), v.as_str());
            }

            let mut dl_resp = dl_req.send().await.map_err(|e| {
                CommandError::from(format!("LFS object download failed for {}: {e}", obj.oid))
            })?;
            if !dl_resp.status().is_success() {
                return Err(format!(
                    "LFS object download for {} returned HTTP {}",
                    obj.oid,
                    dl_resp.status().as_u16()
                )
                .into());
            }

            let obj_path = spec.path.clone();
            let mut writer = StagedObjectWriter::create(git_common_dir)?;

            while let Some(chunk) = dl_resp
                .chunk()
                .await
                .map_err(|e| CommandError::from(format!("LFS stream read error: {e}")))?
            {
                writer.write_chunk(&chunk)?;
                on_progress(&LfsTransferProgress {
                    oid: obj.oid.clone(),
                    path: obj_path.clone(),
                    operation: "download".to_string(),
                    bytes_transferred: writer.bytes_written(),
                    bytes_total: spec.size,
                    objects_done: processed,
                    objects_total,
                    done: false,
                });
            }

            let written = writer.bytes_written();
            writer.verify_and_commit(git_common_dir, &obj.oid, Some(spec.size))?;

            transferred_objects += 1;
            transferred_bytes = transferred_bytes.saturating_add(written);
            processed += 1;

            on_progress(&LfsTransferProgress {
                oid: obj.oid,
                path: obj_path,
                operation: "download".to_string(),
                bytes_transferred: written,
                bytes_total: spec.size,
                objects_done: processed,
                objects_total,
                done: processed == objects_total,
            });
        }

        for spec in specs {
            if !seen_oids.contains(&spec.oid) {
                unresolved.push(spec.oid.clone());
            }
        }
        if !unresolved.is_empty() {
            return Err(format!(
                "LFS batch download left {} requested object{} unresolved: {}",
                unresolved.len(),
                if unresolved.len() == 1 { "" } else { "s" },
                unresolved.join(", ")
            )
            .into());
        }

        Ok(BatchTransferOutcome {
            transferred_objects,
            transferred_bytes,
            skipped_objects,
        })
    })
}

/// Negotiates and uploads `specs` from `<git_common_dir>/lfs/objects` via the Batch API.
pub fn batch_upload(
    git_common_dir: &Path,
    auth: &LfsEndpointAuth,
    specs: &[BatchObjectSpec],
    on_progress: &mut dyn FnMut(&LfsTransferProgress),
) -> Result<BatchTransferOutcome, CommandError> {
    if specs.is_empty() {
        return Ok(BatchTransferOutcome {
            transferred_objects: 0,
            transferred_bytes: 0,
            skipped_objects: 0,
        });
    }

    let requested: HashMap<&str, &BatchObjectSpec> =
        specs.iter().map(|s| (s.oid.as_str(), s)).collect();

    block_on_lfs(async {
        let client = lfs_http_client(auth.is_loopback_http())?;
        let batch_url = auth.endpoint_url(&["objects", "batch"])?;
        let body = BatchRequest {
            operation: "upload",
            transfers: vec!["basic"],
            objects: specs
                .iter()
                .map(|s| BatchRequestObject {
                    oid: &s.oid,
                    size: s.size,
                })
                .collect(),
            hash_algo: "sha256",
        };
        let payload = serde_json::to_vec(&body)
            .map_err(|e| CommandError::from(format!("Failed to encode LFS batch request: {e}")))?;

        let mut req = client
            .post(&batch_url)
            .header(http::header::ACCEPT, LFS_MEDIA_TYPE)
            .header(http::header::CONTENT_TYPE, LFS_MEDIA_TYPE)
            .body(payload);
        for (k, v) in auth.headers() {
            req = req.header(k.as_str(), v.as_str());
        }

        let resp = req
            .send()
            .await
            .map_err(|e| CommandError::from(format!("LFS batch upload request failed: {e}")))?;
        let status = resp.status();
        let resp_bytes = resp
            .bytes()
            .await
            .map_err(|e| CommandError::from(format!("Failed reading LFS batch response: {e}")))?;
        if !status.is_success() {
            return Err(format!("LFS batch server returned HTTP {}", status.as_u16()).into());
        }

        let batch: BatchResponse = serde_json::from_slice(&resp_bytes)
            .map_err(|e| CommandError::from(format!("Invalid LFS batch response JSON: {e}")))?;

        let objects_total = requested.len();
        let mut transferred_objects = 0usize;
        let mut transferred_bytes = 0u64;
        let mut skipped_objects = 0usize;
        let mut seen_oids: HashSet<String> = HashSet::with_capacity(requested.len());
        let mut processed = 0usize;

        for obj in batch.objects.into_iter() {
            // Bind every upload response OID to the client's original request before
            // reading any bytes from `.git/lfs/objects`.
            let Some(spec) = requested.get(obj.oid.as_str()).copied() else {
                return Err(format!(
                    "LFS batch upload response contained unexpected object OID {}",
                    obj.oid
                )
                .into());
            };
            if !seen_oids.insert(obj.oid.clone()) {
                return Err(format!(
                    "LFS batch upload response contained duplicate object OID {}",
                    obj.oid
                )
                .into());
            }
            if let Some(err) = obj.error {
                return Err(format!(
                    "LFS server error for {} (HTTP {}): {}",
                    obj.oid, err.code, err.message
                )
                .into());
            }

            let obj_path = spec.path.clone();
            let upload_action = obj.actions.as_ref().and_then(|a| a.upload.as_ref());
            let Some(upload_action) = upload_action else {
                // Server already has this object; count as processed and emit completion
                // so the UI progress indicator never stalls on skipped trailing rows.
                skipped_objects += 1;
                processed += 1;
                on_progress(&LfsTransferProgress {
                    oid: obj.oid,
                    path: obj_path,
                    operation: "upload".to_string(),
                    bytes_transferred: spec.size,
                    bytes_total: spec.size,
                    objects_done: processed,
                    objects_total,
                    done: processed == objects_total,
                });
                continue;
            };

            if !upload_action.href.starts_with("https://")
                && !(auth.is_loopback_http() && is_loopback_http_url(&upload_action.href))
            {
                return Err("Refusing insecure LFS upload URL".into());
            }

            let local_file = object_path(git_common_dir, &obj.oid)?;
            let data = std::fs::read(&local_file).map_err(|e| {
                CommandError::from(format!(
                    "Could not read local LFS object {} for upload: {e}",
                    obj.oid
                ))
            })?;
            let data_len = data.len() as u64;

            on_progress(&LfsTransferProgress {
                oid: obj.oid.clone(),
                path: obj_path.clone(),
                operation: "upload".to_string(),
                bytes_transferred: 0,
                bytes_total: data_len,
                objects_done: processed,
                objects_total,
                done: false,
            });

            let mut up_req = client.put(&upload_action.href).body(data);
            for (k, v) in &upload_action.header {
                up_req = up_req.header(k.as_str(), v.as_str());
            }
            let up_resp = up_req.send().await.map_err(|e| {
                CommandError::from(format!("LFS object upload failed for {}: {e}", obj.oid))
            })?;
            if !up_resp.status().is_success() {
                return Err(format!(
                    "LFS object upload for {} returned HTTP {}",
                    obj.oid,
                    up_resp.status().as_u16()
                )
                .into());
            }

            if let Some(verify_action) = obj.actions.and_then(|a| a.verify) {
                if !verify_action.href.starts_with("https://")
                    && !(auth.is_loopback_http() && is_loopback_http_url(&verify_action.href))
                {
                    return Err(format!(
                        "Refusing insecure LFS verify URL for {} after upload",
                        obj.oid
                    )
                    .into());
                }
                let verify_body = serde_json::to_vec(&BatchRequestObject {
                    oid: &obj.oid,
                    size: data_len,
                })
                .unwrap_or_default();
                let mut v_req = client
                    .post(&verify_action.href)
                    .header(http::header::ACCEPT, LFS_MEDIA_TYPE)
                    .header(http::header::CONTENT_TYPE, LFS_MEDIA_TYPE)
                    .body(verify_body);
                for (k, v) in &verify_action.header {
                    v_req = v_req.header(k.as_str(), v.as_str());
                }
                let v_resp = v_req
                    .send()
                    .await
                    .map_err(|e| CommandError::from(format!("LFS verify request failed: {e}")))?;
                if !v_resp.status().is_success() {
                    return Err(format!(
                        "LFS verify for {} returned HTTP {}",
                        obj.oid,
                        v_resp.status().as_u16()
                    )
                    .into());
                }
            }

            transferred_objects += 1;
            transferred_bytes = transferred_bytes.saturating_add(data_len);
            processed += 1;

            on_progress(&LfsTransferProgress {
                oid: obj.oid,
                path: obj_path,
                operation: "upload".to_string(),
                bytes_transferred: data_len,
                bytes_total: data_len,
                objects_done: processed,
                objects_total,
                done: processed == objects_total,
            });
        }

        let missing: Vec<String> = specs
            .iter()
            .filter(|s| !seen_oids.contains(&s.oid))
            .map(|s| s.oid.clone())
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "LFS batch upload response omitted {} requested object{}: {}",
                missing.len(),
                if missing.len() == 1 { "" } else { "s" },
                missing.join(", ")
            )
            .into());
        }

        Ok(BatchTransferOutcome {
            transferred_objects,
            transferred_bytes,
            skipped_objects,
        })
    })
}
