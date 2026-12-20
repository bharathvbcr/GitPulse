// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `notifications` without the desktop shell (`--no-default-features`, spec 004 T-25).
//!
//! Native banners are delivered by the app process. A headless process has no
//! coordinator, so `WorkbenchState` never holds one, and a request for native
//! notifications is refused by name instead of being silently dropped.

use super::{WorkbenchError, WorkbenchState};
use serde_json::Value;

/// Never constructed headless; the store's `OnceLock` stays empty.
pub(super) struct Coordinator;

impl Coordinator {
    pub(super) fn wake(&self) {}
}

pub(super) fn native_request(
    _host: &WorkbenchState,
    _method: &str,
    _input: &str,
) -> Result<Value, WorkbenchError> {
    Err(WorkbenchError::new(
        "unavailable",
        "Native notifications are delivered by the Waylode desktop app, which this process is not.",
    ))
}
