//! Generic event-emission hooks for desktop consumers.
//!
//! `waylode-radar-core` carries no Tauri dependency. When embedded inside the
//! desktop app (`src-tauri`), startup registers a callback that forwards these
//! structured payloads to `tauri::AppHandle::emit`. In standalone CLI builds
//! (`waylode-mcp`, `waylode-hook`) and unit tests, no callback is registered
//! and emissions are silent no-ops.

use serde_json::Value;
use std::sync::{Arc, OnceLock};

pub type EventEmitter = Arc<dyn Fn(&str, Value) + Send + Sync>;

static LEDGER_EMITTER: OnceLock<EventEmitter> = OnceLock::new();
static TOOL_INSTALL_EMITTER: OnceLock<EventEmitter> = OnceLock::new();
static DEVMAP_PROGRESS_EMITTER: OnceLock<EventEmitter> = OnceLock::new();

pub fn set_ledger_emitter(emitter: EventEmitter) {
    let _ = LEDGER_EMITTER.set(emitter);
}

pub fn emit_ledger(event: &str, payload: Value) {
    if let Some(emitter) = LEDGER_EMITTER.get() {
        emitter(event, payload);
    }
}

pub fn set_tool_install_emitter(emitter: EventEmitter) {
    let _ = TOOL_INSTALL_EMITTER.set(emitter);
}

pub fn emit_tool_install(event: &str, payload: Value) {
    if let Some(emitter) = TOOL_INSTALL_EMITTER.get() {
        emitter(event, payload);
    }
}

pub fn set_devmap_progress_emitter(emitter: EventEmitter) {
    let _ = DEVMAP_PROGRESS_EMITTER.set(emitter);
}

pub fn emit_devmap_progress(event: &str, payload: Value) {
    if let Some(emitter) = DEVMAP_PROGRESS_EMITTER.get() {
        emitter(event, payload);
    }
}
