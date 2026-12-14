//! Desktop awake adapter layering Tauri commands and event emission over
//! [`waylode_core::desktop::awake`].

pub mod commands;

pub use waylode_core::desktop::awake::*;

use std::sync::Arc;
use tauri::{AppHandle, Emitter, Runtime};

pub fn init_and_start<R: Runtime>(app: &AppHandle<R>) -> AwakeState {
    let own_bundle_id = app.config().identifier.clone();
    let emitter = app.clone();
    init_and_start_with_sink(
        own_bundle_id,
        Arc::new(move |summary| {
            let _ = emitter.emit("awake-status", summary);
        }),
    )
}
