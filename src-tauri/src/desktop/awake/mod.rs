//! Desktop awake adapter layering Tauri commands and event emission over
//! [`waylode_core::desktop::awake`].

pub mod commands;

pub use waylode_core::desktop::awake::*;

use std::sync::Arc;
use tauri::{AppHandle, Runtime};

pub fn init_and_start<R: Runtime>(app: &AppHandle<R>) -> Arc<AwakeManager> {
    let own_bundle_id = app.config().identifier.clone();
    let app_for_summary = app.clone();
    init_and_start_with_sink(
        own_bundle_id,
        Arc::new(move |summary| {
            let handle = app_for_summary.clone();
            let _ = app_for_summary.run_on_main_thread(move || {
                let _ = crate::desktop::set_awake_summary(&handle, summary);
            });
        }),
    )
}
