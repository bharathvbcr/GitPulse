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
    let sessions = state.inner().clone();
    off_thread(move || {
        let audit = move |limit| isolation::isolation_audit(&sessions, Some(limit));
        let address =
            crate::enterprise_console::open(Some(Box::new(audit))).map_err(CommandError::plain)?;
        open_in_browser(&app, &address)
            .map_err(|error| CommandError::plain(format!("Could not open a browser: {error}")))
    })
    .await
}

/// Asks AppKit, not `/usr/bin/open`: a command line is there for every account
/// on the machine to read, and this address holds a code.
#[cfg(target_os = "macos")]
fn open_in_browser(_app: &tauri::AppHandle, address: &str) -> Result<(), String> {
    use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
    let address = objc2_foundation::NSString::from_str(address);
    // SAFETY: `+[NSURL URLWithString:]`, `+[NSWorkspace sharedWorkspace]` and
    // `-[NSWorkspace openURL:]` with the argument and return types they have;
    // the first two can answer nil, and both can be called on any thread.
    let opened = objc2::rc::autoreleasepool(|_| unsafe {
        let url: Option<Retained<AnyObject>> = msg_send![class!(NSURL), URLWithString: &*address];
        let workspace: Option<Retained<AnyObject>> =
            msg_send![class!(NSWorkspace), sharedWorkspace];
        match (url, workspace) {
            (Some(url), Some(workspace)) => {
                let opened: bool = msg_send![&*workspace, openURL: &*url];
                opened
            }
            _ => false,
        }
    });
    opened
        .then_some(())
        .ok_or_else(|| "macOS did not open it".to_owned())
}

#[cfg(not(target_os = "macos"))]
fn open_in_browser(app: &tauri::AppHandle, address: &str) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt as _;
    app.opener()
        .open_url(address, None::<&str>)
        .map_err(|error| error.to_string())
}
