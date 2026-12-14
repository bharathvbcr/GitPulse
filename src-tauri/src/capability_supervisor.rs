//! Reactive capability supervisor for Rust background workers.
//!
//! `cmd_features_save` broadcasts updated disabled-feature sets here so
//! registered background workers (`ci_watch`, `devmap::live`,
//! `storage::hygiene::global`, `storage::hygiene::background`) learn about
//! toggle changes immediately without waiting for poll intervals or restarting
//! the application.
//!
//! Each capability declares its own optional feature ID and any parent view or
//! section feature dependencies (`view:code`, `section:code:map`,
//! `view:insights`, `section:insights:storage`). Intentionally disabled
//! capabilities are reported neutrally via [`crate::supervisor::note_disabled`]
//! rather than as degraded faults.

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

/// Capability ID for the GitHub Actions CI watcher (`workbench::ci_watch`).
pub const CAP_CI_WATCH: &str = "ci-watch";
/// Capability ID for Code map live refresh (`devmap::live`).
pub const CAP_DEVMAP_LIVE: &str = "devmap-live-refresh";
/// Capability ID for the in-app storage cleaner scheduler (`storage::hygiene::global`).
pub const CAP_STORAGE_HYGIENE_GLOBAL: &str = "storage-hygiene-global";
/// Capability ID for the macOS LaunchAgent cleaner registration (`storage::hygiene::background`).
pub const CAP_STORAGE_HYGIENE_BACKGROUND: &str = "storage-hygiene-background";

/// Declarative registration of a Rust background capability and the feature
/// toggles that govern it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilitySpec {
    pub id: &'static str,
    pub label: &'static str,
    pub subsystem: &'static str,
    /// Optional direct feature toggle (e.g. `Some("bg:ci-watch")`).
    pub feature_id: Option<&'static str>,
    /// Parent view/section toggles that also disable this capability when off.
    pub parent_features: &'static [&'static str],
    /// Whether this capability surfaces a row in Diagnostics' "Disabled by user" card.
    pub report_in_diagnostics: bool,
}

/// Built-in background capabilities governed by Settings → Features.
pub const BUILTIN_CAPABILITIES: &[CapabilitySpec] = &[
    CapabilitySpec {
        id: CAP_CI_WATCH,
        label: "CI watch",
        subsystem: "ci-watch",
        feature_id: Some("bg:ci-watch"),
        parent_features: &[],
        report_in_diagnostics: true,
    },
    CapabilitySpec {
        id: CAP_DEVMAP_LIVE,
        label: "Code map live refresh",
        subsystem: "devmap-live-refresh",
        feature_id: Some("bg:devmap-live-refresh"),
        parent_features: &["view:code", "section:code:map"],
        report_in_diagnostics: true,
    },
    CapabilitySpec {
        id: CAP_STORAGE_HYGIENE_GLOBAL,
        label: "Storage cleaner",
        subsystem: "gitpulse-cleaner-clock",
        feature_id: None,
        parent_features: &["view:insights", "section:insights:storage"],
        report_in_diagnostics: true,
    },
    CapabilitySpec {
        id: CAP_STORAGE_HYGIENE_BACKGROUND,
        label: "Storage cleaner",
        subsystem: "storage-hygiene-background",
        feature_id: None,
        parent_features: &["view:insights", "section:insights:storage"],
        // Shares the same user-facing "Storage cleaner" capability as
        // `storage-hygiene-global`, so only the scheduler reports a row.
        report_in_diagnostics: false,
    },
];

struct SupervisorState {
    generation: u64,
    disabled_features: Vec<String>,
    capabilities: Vec<CapabilitySpec>,
}

/// Centralized, lock-safe reactive supervisor that tracks disabled feature IDs
/// and wakes waiting background workers immediately on `cmd_features_save`.
pub struct FeatureCapabilitySupervisor {
    state: Mutex<SupervisorState>,
    changed: Condvar,
    sync_diagnostics: bool,
}

impl FeatureCapabilitySupervisor {
    /// Creates an isolated supervisor (used by tests; does not touch global
    /// Diagnostics state).
    #[cfg(test)]
    pub(crate) fn new_isolated(initial_disabled: Vec<String>) -> Self {
        let sup = Self {
            state: Mutex::new(SupervisorState {
                generation: 1,
                disabled_features: initial_disabled,
                capabilities: Vec::new(),
            }),
            changed: Condvar::new(),
            sync_diagnostics: false,
        };
        for spec in BUILTIN_CAPABILITIES {
            sup.register(*spec);
        }
        sup
    }

    fn new_global() -> Self {
        // Fail-open: unreadable tools.json returns empty disabled list from features_view().
        let view = crate::tool_config::features_view();
        let initial_disabled = if view.unreadable {
            Vec::new()
        } else {
            view.disabled
        };
        let sup = Self {
            state: Mutex::new(SupervisorState {
                generation: 1,
                disabled_features: initial_disabled,
                capabilities: Vec::new(),
            }),
            changed: Condvar::new(),
            sync_diagnostics: true,
        };
        for spec in BUILTIN_CAPABILITIES {
            sup.register(*spec);
        }
        sup
    }

    /// Registers a capability specification (idempotent by `spec.id`) and
    /// immediately synchronizes its Diagnostics disabled state.
    pub fn register(&self, spec: CapabilitySpec) {
        let diag_update = {
            let mut guard = crate::supervisor::lock_or_recover(&self.state);
            if !guard.capabilities.iter().any(|c| c.id == spec.id) {
                guard.capabilities.push(spec);
            }
            self.sync_diagnostics
                .then(|| (spec, disabled_cause_for(&spec, &guard.disabled_features)))
        };
        if let Some((spec, cause)) = diag_update {
            apply_diagnostic_state(&spec, cause.as_ref());
        }
    }

    /// Broadcasts a new disabled-feature list from `cmd_features_save`, wakes
    /// all waiting workers immediately, and updates Diagnostics' neutral
    /// `Disabled` status list without blocking.
    pub fn notify_features_saved(&self, disabled: &[String]) {
        let updates = {
            let mut guard = crate::supervisor::lock_or_recover(&self.state);
            guard.disabled_features = disabled
                .iter()
                .filter(|id| !crate::tool_config::PINNED_FEATURES.contains(&id.as_str()))
                .cloned()
                .collect();
            guard.generation = guard.generation.wrapping_add(1).max(1);
            let updates = if self.sync_diagnostics {
                guard
                    .capabilities
                    .iter()
                    .copied()
                    .map(|spec| {
                        let cause = disabled_cause_for(&spec, &guard.disabled_features);
                        (spec, cause)
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            self.changed.notify_all();
            updates
        };
        for (spec, cause) in updates {
            apply_diagnostic_state(&spec, cause.as_ref());
        }
    }

    /// Current broadcast generation, for pairing with [`Self::wait_for_change`].
    pub fn generation(&self) -> u64 {
        crate::supervisor::lock_or_recover(&self.state).generation
    }

    /// Returns whether all parent feature dependencies for `capability_id` are enabled.
    pub fn parents_enabled(&self, capability_id: &str) -> bool {
        let guard = crate::supervisor::lock_or_recover(&self.state);
        let Some(spec) = guard.capabilities.iter().find(|c| c.id == capability_id) else {
            return true;
        };
        !spec
            .parent_features
            .iter()
            .any(|parent| is_disabled_in(parent, &guard.disabled_features))
    }

    /// Returns whether `capability_id` is fully enabled (both its own feature ID
    /// and all of its parent feature dependencies are enabled).
    pub fn is_enabled(&self, capability_id: &str) -> bool {
        let guard = crate::supervisor::lock_or_recover(&self.state);
        let Some(spec) = guard.capabilities.iter().find(|c| c.id == capability_id) else {
            return true;
        };
        disabled_cause_for(spec, &guard.disabled_features).is_none()
    }

    /// Returns the human-readable reason and triggering feature ID if
    /// `capability_id` is currently disabled, or `None` if enabled.
    pub fn disabled_reason(&self, capability_id: &str) -> Option<(String, String)> {
        let guard = crate::supervisor::lock_or_recover(&self.state);
        let spec = guard.capabilities.iter().find(|c| c.id == capability_id)?;
        disabled_cause_for(spec, &guard.disabled_features)
    }

    /// Waits up to `timeout` for a feature broadcast newer than `since_gen`.
    /// Returns the latest generation observed (immediately if a newer broadcast
    /// already arrived).
    pub fn wait_for_change(&self, since_gen: u64, timeout: Duration) -> u64 {
        let guard = crate::supervisor::lock_or_recover(&self.state);
        if guard.generation != since_gen {
            return guard.generation;
        }
        let (guard, _) = self
            .changed
            .wait_timeout_while(guard, timeout, |s| s.generation == since_gen)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.generation
    }
}

fn is_disabled_in(feature_id: &str, disabled: &[String]) -> bool {
    !crate::tool_config::PINNED_FEATURES.contains(&feature_id)
        && disabled.iter().any(|entry| entry == feature_id)
}

fn reason_for_feature(feature_id: &str) -> String {
    match feature_id {
        "view:code" => "Code view is turned off".into(),
        "section:code:map" => "Code map is turned off".into(),
        "view:insights" => "Insights view is turned off".into(),
        "section:insights:storage" => "Insights storage is turned off".into(),
        _ => "Turned off in Settings".into(),
    }
}

fn disabled_cause_for(spec: &CapabilitySpec, disabled: &[String]) -> Option<(String, String)> {
    for parent in spec.parent_features {
        if is_disabled_in(parent, disabled) {
            return Some((reason_for_feature(parent), (*parent).to_owned()));
        }
    }
    if let Some(direct) = spec.feature_id {
        if is_disabled_in(direct, disabled) {
            return Some((reason_for_feature(direct), direct.to_owned()));
        }
    }
    None
}

fn apply_diagnostic_state(spec: &CapabilitySpec, cause: Option<&(String, String)>) {
    if !spec.report_in_diagnostics {
        return;
    }
    match cause {
        Some((reason, feature_id)) => {
            crate::supervisor::note_recovered(spec.subsystem);
            crate::supervisor::note_disabled(spec.id, spec.label, reason, feature_id);
        }
        None => {
            crate::supervisor::note_enabled(spec.id);
        }
    }
}

static GLOBAL: OnceLock<FeatureCapabilitySupervisor> = OnceLock::new();

/// The process-wide capability supervisor, initialized lazily from `tools.json`
/// (failing open if the config is unreadable).
pub fn global() -> &'static FeatureCapabilitySupervisor {
    GLOBAL.get_or_init(FeatureCapabilitySupervisor::new_global)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn parent_feature_dependencies_disable_child_capabilities() {
        let sup = FeatureCapabilitySupervisor::new_isolated(vec![]);
        assert!(sup.is_enabled(CAP_CI_WATCH));
        assert!(sup.is_enabled(CAP_DEVMAP_LIVE));
        assert!(sup.parents_enabled(CAP_DEVMAP_LIVE));
        assert!(sup.is_enabled(CAP_STORAGE_HYGIENE_GLOBAL));
        assert!(sup.is_enabled(CAP_STORAGE_HYGIENE_BACKGROUND));

        // Disabling section:code:map disables devmap-live-refresh and its parents check.
        sup.notify_features_saved(&["section:code:map".into()]);
        assert!(!sup.is_enabled(CAP_DEVMAP_LIVE));
        assert!(!sup.parents_enabled(CAP_DEVMAP_LIVE));
        let (reason, feat) = sup.disabled_reason(CAP_DEVMAP_LIVE).unwrap();
        assert_eq!(feat, "section:code:map");
        assert!(reason.contains("Code map"));

        // Disabling only bg:devmap-live-refresh leaves parents enabled.
        sup.notify_features_saved(&["bg:devmap-live-refresh".into()]);
        assert!(!sup.is_enabled(CAP_DEVMAP_LIVE));
        assert!(sup.parents_enabled(CAP_DEVMAP_LIVE));

        // Disabling view:insights disables both storage hygiene capabilities.
        sup.notify_features_saved(&["view:insights".into()]);
        assert!(!sup.is_enabled(CAP_STORAGE_HYGIENE_GLOBAL));
        assert!(!sup.is_enabled(CAP_STORAGE_HYGIENE_BACKGROUND));
        assert!(sup.is_enabled(CAP_CI_WATCH));

        // Disabling section:insights:storage also disables storage hygiene.
        sup.notify_features_saved(&["section:insights:storage".into()]);
        assert!(!sup.is_enabled(CAP_STORAGE_HYGIENE_GLOBAL));
        assert!(!sup.is_enabled(CAP_STORAGE_HYGIENE_BACKGROUND));
        let (reason, feat) = sup.disabled_reason(CAP_STORAGE_HYGIENE_GLOBAL).unwrap();
        assert_eq!(feat, "section:insights:storage");
        assert!(reason.contains("Insights storage"));
    }

    #[test]
    fn broadcast_wakes_waiting_worker_immediately() {
        let sup = Arc::new(FeatureCapabilitySupervisor::new_isolated(vec![]));
        let initial_gen = sup.generation();
        let woke = Arc::new(AtomicBool::new(false));
        let sup_bg = Arc::clone(&sup);
        let woke_bg = Arc::clone(&woke);

        let started = Instant::now();
        let handle = std::thread::spawn(move || {
            let next_gen = sup_bg.wait_for_change(initial_gen, Duration::from_secs(10));
            assert_ne!(next_gen, initial_gen);
            assert!(!sup_bg.is_enabled(CAP_CI_WATCH));
            woke_bg.store(true, Ordering::SeqCst);
        });

        // Give the waiter a brief moment to enter wait_for_change, then broadcast.
        std::thread::sleep(Duration::from_millis(20));
        sup.notify_features_saved(&["bg:ci-watch".into()]);
        handle.join().unwrap();

        assert!(woke.load(Ordering::SeqCst));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "worker waited too long instead of waking immediately on broadcast"
        );
    }

    #[test]
    fn pinned_features_are_ignored_in_broadcast() {
        let sup = FeatureCapabilitySupervisor::new_isolated(vec![]);
        sup.notify_features_saved(&["view:work".into()]);
        assert!(sup.is_enabled(CAP_CI_WATCH));
        assert!(sup.is_enabled(CAP_DEVMAP_LIVE));
    }
}
