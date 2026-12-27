// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests verifying that `crates/waylode-gpui-shell` mounts
//! [`LappiSettingsView`] backed by [`WaylodeLappiBackend`] with working
//! keyboard navigation (`Tab`, `Space`, `Enter`, `r`) and disk persistence.

/// The test home, set up before `main`: this crate links the library without
/// its test-only stores, so without it a test writes to the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use gpui::{Focusable, TestAppContext, VisualTestContext};
use tempfile::TempDir;
use waylode_gpui_shell::bridge::DirectBridge;
use waylode_gpui_shell::shell::{
    mount_production_lappi_settings, mount_shell_with_production_lappi, ShellConfig,
};
use waylode_gpui_views::lappi_settings::{
    FocusNext, FocusedControl, LappiSettings, RetryLoad, ToggleFocused,
};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    prev_tool_config: Option<OsString>,
    prev_legacy_tool_config: Option<OsString>,
    prev_lappi_collect: Option<OsString>,
}

impl EnvGuard {
    fn new(tools_json: &Path, lappi_collect: Option<&str>) -> Self {
        let lock = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev_tool_config = std::env::var_os(waylode_lib::tool_config::TOOL_CONFIG_ENV);
        let prev_legacy_tool_config =
            std::env::var_os(waylode_lib::tool_config::LEGACY_TOOL_CONFIG_ENV);
        let prev_lappi_collect = std::env::var_os(waylode_lib::lappi::record::COLLECT_ENV);

        std::env::set_var(waylode_lib::tool_config::TOOL_CONFIG_ENV, tools_json);
        std::env::remove_var(waylode_lib::tool_config::LEGACY_TOOL_CONFIG_ENV);
        match lappi_collect {
            Some(val) => std::env::set_var(waylode_lib::lappi::record::COLLECT_ENV, val),
            None => std::env::remove_var(waylode_lib::lappi::record::COLLECT_ENV),
        }
        waylode_lib::tool_config::invalidate_cache();

        Self {
            _lock: lock,
            prev_tool_config,
            prev_legacy_tool_config,
            prev_lappi_collect,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev_tool_config {
            Some(v) => std::env::set_var(waylode_lib::tool_config::TOOL_CONFIG_ENV, v),
            None => std::env::remove_var(waylode_lib::tool_config::TOOL_CONFIG_ENV),
        }
        match &self.prev_legacy_tool_config {
            Some(v) => std::env::set_var(waylode_lib::tool_config::LEGACY_TOOL_CONFIG_ENV, v),
            None => std::env::remove_var(waylode_lib::tool_config::LEGACY_TOOL_CONFIG_ENV),
        }
        match &self.prev_lappi_collect {
            Some(v) => std::env::set_var(waylode_lib::lappi::record::COLLECT_ENV, v),
            None => std::env::remove_var(waylode_lib::lappi::record::COLLECT_ENV),
        }
        waylode_lib::tool_config::invalidate_cache();
    }
}

fn read_lappi_from_disk(path: &Path) -> LappiSettings {
    let raw = fs::read_to_string(path).expect("tools.json should exist on disk");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid tools.json");
    let lappi = parsed.get("lappi").cloned().unwrap_or_default();
    serde_json::from_value(lappi).expect("valid lappi block in tools.json")
}

#[gpui::test]
async fn shell_root_mounts_production_lappi_view_and_persists_toggles(cx: &mut TestAppContext) {
    let tmp = TempDir::new().expect("tempdir");
    let tools_json = tmp.path().join("tools.json");
    let _env = EnvGuard::new(&tools_json, Some("0"));

    let window = cx
        .update(|cx| {
            mount_shell_with_production_lappi(cx, ShellConfig::default(), DirectBridge::default())
        })
        .await
        .expect("mount shell root with production LappiSettingsView");

    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    vcx.run_until_parked();
    let root = window.root(&mut vcx).expect("shell root");
    let lappi_view = root
        .read_with(&vcx, |r, _| r.lappi_settings().cloned())
        .expect("ShellRoot should mount LappiSettingsView");

    lappi_view.read_with(&vcx, |v, _| {
        assert_eq!(v.error(), None);
        assert!(v.state().collect_forced_off);
        assert!(!v.state().settings.ask_on_ambiguous_commit_type);
        assert!(!v.state().settings.record_caller_data);
    });

    // Keyboard navigation and toggle through the mounted child view.
    let focus = lappi_view.read_with(&vcx, |v, cx| v.focus_handle(cx));
    vcx.update(|window, cx| {
        focus.dispatch_action(&ToggleFocused, window, cx);
        focus.dispatch_action(&FocusNext, window, cx);
        focus.dispatch_action(&ToggleFocused, window, cx);
    });

    lappi_view.read_with(&vcx, |v, _| {
        assert_eq!(v.error(), None);
        assert_eq!(v.focused_control(), FocusedControl::RecordToggle);
        assert!(v.state().settings.ask_on_ambiguous_commit_type);
        assert!(v.state().settings.record_caller_data);
    });
    assert_eq!(
        read_lappi_from_disk(&tools_json),
        LappiSettings {
            ask_on_ambiguous_commit_type: true,
            ask_on_pr_triage: false,
            record_caller_data: true,
        }
    );

    // Standalone production Lappi settings window reads the persisted state back.
    let standalone = cx
        .update(mount_production_lappi_settings)
        .await
        .expect("mount standalone production LappiSettingsView");
    let mut standalone_vcx = VisualTestContext::from_window(standalone.into(), cx);
    let standalone_view = standalone.root(&mut standalone_vcx).expect("lappi root");
    let standalone_focus = standalone_view.read_with(&standalone_vcx, |v, cx| v.focus_handle(cx));
    standalone_vcx.update(|window, cx| {
        standalone_focus.dispatch_action(&RetryLoad, window, cx);
    });
    standalone_view.read_with(&standalone_vcx, |v, _| {
        assert_eq!(v.error(), None);
        assert!(v.state().collect_forced_off);
        assert!(v.state().settings.ask_on_ambiguous_commit_type);
        assert!(v.state().settings.record_caller_data);
    });
}
