// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the organization's managed files decide on this machine, and the page an
//! administrator opens in their browser to write them.

use super::*;
use crate::enterprise_status::EnterprisePolicyStatus;

#[tauri::command(async)]
pub async fn cmd_enterprise_policy_status() -> Result<EnterprisePolicyStatus, IpcError> {
    off_thread(|| Ok(crate::enterprise_status::current())).await
}

/// Opens the policy console in the person's browser. The address holds a code
/// that works once, so it goes to the browser from here and not to the window.
#[tauri::command(async)]
pub async fn cmd_enterprise_console_open(
    app: tauri::AppHandle,
    state: State<'_, crate::terminal::TerminalSessions>,
) -> Result<(), IpcError> {
    use tauri_plugin_opener::OpenerExt as _;
    let sessions = state.inner().clone();
    off_thread(move || {
        let audit = move |limit| isolation::isolation_audit(&sessions, Some(limit));
        let address =
            crate::enterprise_console::open(Some(Box::new(audit))).map_err(CommandError::plain)?;
        app.opener()
            .open_url(address, None::<&str>)
            .map_err(|error| CommandError::plain(format!("Could not open a browser: {error}")))
    })
    .await
}
