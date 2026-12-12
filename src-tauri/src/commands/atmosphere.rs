use crate::atmosphere::{fetch_atmosphere_pack_impl, AtmospherePackPayload};
use crate::ipc_error::IpcError;

/// Tauri IPC entry point for downloading, verifying (SHA-256 + SPDX), and
/// caching an on-demand atmosphere pack.
#[tauri::command(async)]
pub async fn fetch_atmosphere_pack(pack_id: String) -> Result<AtmospherePackPayload, IpcError> {
    fetch_atmosphere_pack_impl(pack_id)
        .await
        .map_err(|err| IpcError::from(err.to_string()))
}
