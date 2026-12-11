//! Popout broker registration and claim commands.

use super::*;
use crate::popout::{PopoutBroker, PopoutDescriptor};

/// Registers a typed popout descriptor in the in-memory broker and returns its
/// opaque UUID `popout_id` so the popout URL carries only `?popout=...&id=...`.
#[tauri::command]
pub fn cmd_popout_register(
    broker: State<'_, PopoutBroker>,
    descriptor: PopoutDescriptor,
) -> Result<String, String> {
    Ok(broker.register(descriptor))
}

/// Claims a previously registered popout descriptor by `popout_id` (single-use).
#[tauri::command]
pub fn cmd_popout_claim(
    broker: State<'_, PopoutBroker>,
    popout_id: String,
) -> Result<Option<PopoutDescriptor>, String> {
    Ok(broker.claim(&popout_id))
}
