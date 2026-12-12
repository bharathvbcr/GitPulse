//! Tauri IPC commands for the fleet Cooldown Queue.

use super::{
    CooldownEnqueueRequest, CooldownEntry, CooldownEntryStatus, CooldownPolicy, CooldownQueue,
    CooldownQueueSnapshot, CooldownResumeDispatch,
};
use crate::ipc_error::{IpcError, IpcErrorKind};

#[tauri::command]
pub async fn cmd_cooldown_list() -> Result<CooldownQueueSnapshot, IpcError> {
    Ok(CooldownQueue::shared().snapshot())
}

#[tauri::command]
pub async fn cmd_cooldown_enqueue(
    request: CooldownEnqueueRequest,
) -> Result<CooldownEntry, IpcError> {
    Ok(CooldownQueue::shared().enqueue(request))
}

#[tauri::command]
pub async fn cmd_cooldown_cancel(entry_id: String) -> Result<CooldownQueueSnapshot, IpcError> {
    CooldownQueue::shared()
        .cancel(&entry_id)
        .map_err(|msg| IpcError::new(IpcErrorKind::Unclassified, msg))
}

#[tauri::command]
pub async fn cmd_cooldown_resume_now(
    entry_id: String,
    use_fallback: Option<bool>,
) -> Result<CooldownResumeDispatch, IpcError> {
    CooldownQueue::shared()
        .resume_now(&entry_id, use_fallback.unwrap_or(false))
        .map_err(|msg| IpcError::new(IpcErrorKind::Unclassified, msg))
}

#[tauri::command]
pub async fn cmd_cooldown_update_policy(
    policy: CooldownPolicy,
) -> Result<CooldownQueueSnapshot, IpcError> {
    Ok(CooldownQueue::shared().update_policy(policy))
}

#[tauri::command]
pub async fn cmd_cooldown_mark_outcome(
    entry_id: String,
    status: CooldownEntryStatus,
    error: Option<String>,
) -> Result<CooldownQueueSnapshot, IpcError> {
    CooldownQueue::shared()
        .mark_outcome(&entry_id, status, error)
        .map_err(|msg| IpcError::new(IpcErrorKind::Unclassified, msg))
}
