// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the organization's managed files decide on this machine.

use super::*;
use crate::enterprise_status::EnterprisePolicyStatus;

#[tauri::command(async)]
pub async fn cmd_enterprise_policy_status() -> Result<EnterprisePolicyStatus, IpcError> {
    off_thread(|| Ok(crate::enterprise_status::current())).await
}
