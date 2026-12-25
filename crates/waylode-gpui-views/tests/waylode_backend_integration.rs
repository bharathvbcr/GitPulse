// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for [`WaylodeLappiBackend`] wired into [`LappiSettingsView`].
//!
//! Exercises real `waylode_lib::lappi::view()` telemetry (`LAPPI_COLLECT=0`,
//! socket path, `StoreStatus`) and real atomic disk persistence to a temporary
//! `tools.json` via `waylode_lib::tool_config::set_lappi_settings`.

/// The test home, set up before `main`: this crate links the library without
/// its test-only stores, so without it a test writes to the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use gpui::{prelude::*, Focusable, TestAppContext, VisualTestContext};
use tempfile::TempDir;
use waylode_gpui_views::lappi_settings::{
    bind_keys, format_store_status, FocusNext, FocusedControl, LappiBackend, LappiSettings,
    LappiSettingsView, LappiViewState, RetryLoad, ToggleFocused,
};
use waylode_gpui_views::WaylodeLappiBackend;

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

    fn set_tool_config(&self, path: &Path) {
        std::env::set_var(waylode_lib::tool_config::TOOL_CONFIG_ENV, path);
        waylode_lib::tool_config::invalidate_cache();
    }

    fn set_lappi_collect(&self, value: Option<&str>) {
        match value {
            Some(val) => std::env::set_var(waylode_lib::lappi::record::COLLECT_ENV, val),
            None => std::env::remove_var(waylode_lib::lappi::record::COLLECT_ENV),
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
async fn reads_lappi_collect_forced_off_and_saves_both_switches_to_disk(cx: &mut TestAppContext) {
    let tmp = TempDir::new().expect("tempdir");
    let tools_json = tmp.path().join("tools.json");
    let env = EnvGuard::new(&tools_json, Some("0"));

    let backend: Arc<dyn LappiBackend> = Arc::new(WaylodeLappiBackend::new());
    cx.update(bind_keys);
    let window = cx
        .update(|cx| {
            cx.open_window(Default::default(), |_, cx| {
                cx.new(|cx| LappiSettingsView::new(backend, cx))
            })
        })
        .await
        .expect("open test window");

    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let view = window.root(&mut vcx).expect("root view");

    let expected_socket =
        waylode_lib::lappi::client::socket_path().map(|p| p.display().to_string());
    view.read_with(&vcx, |v, _| {
        assert_eq!(v.error(), None);
        assert!(v.state().collect_forced_off);
        assert_eq!(v.state().socket, expected_socket);
        assert_eq!(v.state().transport_supported, cfg!(unix));
        assert!(!v.state().settings.ask_on_ambiguous_commit_type);
        assert!(!v.state().settings.record_caller_data);
    });

    // Toggle Ask switch via keyboard action and verify disk persistence.
    let focus = view.read_with(&vcx, |v, cx| v.focus_handle(cx));
    vcx.update(|window, cx| {
        focus.dispatch_action(&ToggleFocused, window, cx);
    });
    view.read_with(&vcx, |v, _| {
        assert_eq!(v.error(), None);
        assert!(v.state().settings.ask_on_ambiguous_commit_type);
        assert!(!v.state().settings.record_caller_data);
    });
    assert_eq!(
        read_lappi_from_disk(&tools_json),
        LappiSettings {
            ask_on_ambiguous_commit_type: true,
            ask_on_pr_triage: false,
            record_caller_data: false,
        }
    );

    // Move focus to Record switch and toggle it; verify both switches on disk.
    vcx.update(|window, cx| {
        focus.dispatch_action(&FocusNext, window, cx);
        focus.dispatch_action(&ToggleFocused, window, cx);
    });
    view.read_with(&vcx, |v, _| {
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

    // Clear LAPPI_COLLECT=0 and reload via `r` (`RetryLoad`); collect_forced_off becomes false
    // while persisted switches stay true.
    env.set_lappi_collect(None);
    vcx.update(|window, cx| {
        focus.dispatch_action(&RetryLoad, window, cx);
    });
    view.read_with(&vcx, |v, _| {
        assert_eq!(v.error(), None);
        assert!(!v.state().collect_forced_off);
        assert!(v.state().settings.ask_on_ambiguous_commit_type);
        assert!(v.state().settings.record_caller_data);
    });

    // Opening a fresh view against the same tools.json reads the persisted switches.
    waylode_lib::tool_config::invalidate_cache();
    let fresh_backend: Arc<dyn LappiBackend> = Arc::new(WaylodeLappiBackend::new());
    let reloaded = fresh_backend.load().expect("reload from disk");
    assert_eq!(
        reloaded.settings,
        LappiSettings {
            ask_on_ambiguous_commit_type: true,
            ask_on_pr_triage: false,
            record_caller_data: true,
        }
    );
}

#[gpui::test]
async fn surfaces_load_and_save_persistence_errors_through_retry_flow(cx: &mut TestAppContext) {
    let tmp = TempDir::new().expect("tempdir");
    let tools_json = tmp.path().join("tools.json");
    fs::write(&tools_json, "{corrupt json").expect("seed corrupt tools.json");
    let env = EnvGuard::new(&tools_json, None);

    let backend: Arc<dyn LappiBackend> = Arc::new(WaylodeLappiBackend::new());
    cx.update(bind_keys);
    let window = cx
        .update(|cx| {
            cx.open_window(Default::default(), |_, cx| {
                cx.new(|cx| LappiSettingsView::new(backend, cx))
            })
        })
        .await
        .expect("open test window");

    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let view = window.root(&mut vcx).expect("root view");

    // 1) Corrupt tools.json surfaces an error and keeps toggles disabled so it is not overwritten.
    let focus = view.read_with(&vcx, |v, cx| v.focus_handle(cx));
    view.read_with(&vcx, |v, _| {
        assert!(v.error().is_some(), "corrupt tools.json must surface error");
        assert!(v.toggles_disabled());
    });
    vcx.update(|window, cx| {
        focus.dispatch_action(&ToggleFocused, window, cx);
    });
    assert_eq!(
        fs::read_to_string(&tools_json).expect("read corrupt file"),
        "{corrupt json"
    );

    // Fix tools.json on disk, tab to RetryButton, and activate it to recover.
    fs::write(
        &tools_json,
        r#"{"version":1,"lappi":{"ask_on_ambiguous_commit_type":true,"record_caller_data":false}}"#,
    )
    .expect("write valid tools.json");
    waylode_lib::tool_config::invalidate_cache();

    vcx.update(|window, cx| {
        // Past Record and PR triage.
        focus.dispatch_action(&FocusNext, window, cx);
        focus.dispatch_action(&FocusNext, window, cx);
        focus.dispatch_action(&FocusNext, window, cx);
    });
    view.read_with(&vcx, |v, _| {
        assert_eq!(v.focused_control(), FocusedControl::RetryButton);
    });

    vcx.update(|window, cx| {
        focus.dispatch_action(&ToggleFocused, window, cx);
    });
    view.read_with(&vcx, |v, _| {
        assert_eq!(v.error(), None);
        assert!(!v.toggles_disabled());
        assert!(v.state().settings.ask_on_ambiguous_commit_type);
        assert!(!v.state().settings.record_caller_data);
        assert_eq!(v.focused_control(), FocusedControl::AskToggle);
    });

    // 2) Persistence error during save surfaces through the error banner and Retry recovers.
    let blocker_file = tmp.path().join("not-a-directory");
    fs::write(&blocker_file, "blocker").expect("create blocker file");
    let unwritable = blocker_file.join("tools.json");
    env.set_tool_config(&unwritable);

    vcx.update(|window, cx| {
        focus.dispatch_action(&FocusNext, window, cx);
        focus.dispatch_action(&ToggleFocused, window, cx);
    });
    view.read_with(&vcx, |v, _| {
        assert!(
            v.error().is_some(),
            "save failure to unwritable path must surface error"
        );
        assert!(
            !v.state().settings.record_caller_data,
            "failed save must not flip switch state"
        );
    });

    // Restore valid config path, recover with RetryLoad (`r`), and verify save works again.
    env.set_tool_config(&tools_json);
    vcx.update(|window, cx| {
        focus.dispatch_action(&RetryLoad, window, cx);
    });
    view.read_with(&vcx, |v, _| {
        assert_eq!(v.error(), None);
        assert!(v.state().settings.ask_on_ambiguous_commit_type);
        assert!(!v.state().settings.record_caller_data);
    });

    vcx.update(|window, cx| {
        focus.dispatch_action(&ToggleFocused, window, cx);
    });
    view.read_with(&vcx, |v, _| {
        assert_eq!(v.error(), None);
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
}

#[test]
fn conversions_preserve_store_status_and_lappi_view_fields() {
    let lib_view = waylode_lib::lappi::LappiView {
        settings: waylode_lib::tool_config::LappiSettings {
            ask_on_ambiguous_commit_type: true,
            ask_on_pr_triage: true,
            record_caller_data: true,
            extra: Default::default(),
        },
        collect_forced_off: true,
        socket: Some("/tmp/waylode-lappi.sock".to_string()),
        socket_available: true,
        store: Some(waylode_lib::lappi::record::StoreStatus {
            dir: "/tmp/heldout/caller-records/gitpulse".to_string(),
            written: 9,
            dropped: 2,
            stopped: Some("day_cap_reached".to_string()),
            last_error: Some("permission denied".to_string()),
        }),
        transport_supported: true,
    };

    let view_state = LappiViewState::from(lib_view);
    assert_eq!(
        view_state.settings,
        LappiSettings {
            ask_on_ambiguous_commit_type: true,
            ask_on_pr_triage: true,
            record_caller_data: true,
        }
    );
    assert!(view_state.collect_forced_off);
    assert!(view_state.socket_available);
    assert_eq!(
        view_state.socket.as_deref(),
        Some("/tmp/waylode-lappi.sock")
    );
    assert!(view_state.transport_supported);
    let store = view_state.store.as_ref().expect("store status converted");
    assert_eq!(store.dir, "/tmp/heldout/caller-records/gitpulse");
    assert_eq!(store.written, 9);
    assert_eq!(store.dropped, 2);
    assert_eq!(store.stopped.as_deref(), Some("day_cap_reached"));
    assert_eq!(store.last_error.as_deref(), Some("permission denied"));
    assert_eq!(
        format_store_status(store),
        "Recorded 9, dropped 2 · stopped: day cap reached · permission denied"
    );

    let roundtripped: waylode_lib::tool_config::LappiSettings = view_state.settings.into();
    assert!(roundtripped.ask_on_ambiguous_commit_type);
    assert!(roundtripped.ask_on_pr_triage);
    assert!(roundtripped.record_caller_data);
}

/// A switch this build does not know belongs to a newer one; saving a switch
/// it does know must not delete it.
#[test]
fn saving_keeps_settings_written_by_a_newer_build() {
    let tmp = TempDir::new().expect("tempdir");
    let tools_json = tmp.path().join("tools.json");
    fs::write(
        &tools_json,
        r#"{"version":1,"lappi":{"ask_on_everything":true}}"#,
    )
    .expect("seed tools.json");
    let _env = EnvGuard::new(&tools_json, None);

    let state = WaylodeLappiBackend::new()
        .save(LappiSettings {
            record_caller_data: true,
            ..Default::default()
        })
        .expect("save");
    assert!(state.settings.record_caller_data);
    let raw: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&tools_json).expect("read")).expect("json");
    assert_eq!(raw["lappi"]["ask_on_everything"], true);
    assert_eq!(raw["lappi"]["record_caller_data"], true);
}
