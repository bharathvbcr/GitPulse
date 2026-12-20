//! Headless-safe core extension traits for Waylode.
//!
//! This crate intentionally carries zero GUI, Tauri, GTK, or WebKit dependencies
//! so both desktop (`gui`) and headless (`--no-default-features`) binaries can
//! share the same extension contracts.
//!
//! Edition overlays implement [`CoreEditionExtension`] (or its constituent
//! traits [`CommandHook`], [`RemoteCapabilityHook`], and
//! [`SettingsSurfaceHook`]) to compose additional IPC commands, hosted remote
//! capabilities, and settings surfaces onto Waylode Primary without forking
//! shared core files.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Wire tier identifiers shared across edition contracts.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum EditionTier {
    #[default]
    Free,
    Pro,
    Team,
    Enterprise,
}

impl EditionTier {
    /// Canonical lowercase wire string matching `edition-boundary.schema.json`.
    pub const fn as_str(self) -> &'static str {
        match self {
            EditionTier::Free => "free",
            EditionTier::Pro => "pro",
            EditionTier::Team => "team",
            EditionTier::Enterprise => "enterprise",
        }
    }

    /// All wire tiers in ascending entitlement order.
    pub const ALL: [EditionTier; 4] = [
        EditionTier::Free,
        EditionTier::Pro,
        EditionTier::Team,
        EditionTier::Enterprise,
    ];
}

/// Metadata describing an IPC command contributed by an edition overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandDescriptor {
    /// IPC command name (for example `cmd_example_action`).
    pub name: String,
    /// Whether the command is a pure read safe to replay after transient errors.
    pub replay_safe_read: bool,
    /// Optional capability permission scope required by the desktop capability manifest.
    pub capability_scope: Option<String>,
}

impl CommandDescriptor {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            replay_safe_read: false,
            capability_scope: None,
        }
    }

    pub fn replay_safe(mut self) -> Self {
        self.replay_safe_read = true;
        self
    }

    pub fn with_scope(mut self, scope: impl Into<String>) -> Self {
        self.capability_scope = Some(scope.into());
        self
    }
}

/// Deterministic registry of command descriptors collected from core and overlay hooks.
#[derive(Debug, Clone, Default)]
pub struct CommandRegistry {
    commands: BTreeMap<String, CommandDescriptor>,
}

impl CommandRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a command descriptor, returning `false` if a command with the same name
    /// was already registered.
    pub fn register(&mut self, descriptor: CommandDescriptor) -> bool {
        if descriptor.name.is_empty() || self.commands.contains_key(&descriptor.name) {
            return false;
        }
        self.commands.insert(descriptor.name.clone(), descriptor);
        true
    }

    pub fn get(&self, name: &str) -> Option<&CommandDescriptor> {
        self.commands.get(name)
    }

    pub fn is_replay_safe_read(&self, name: &str) -> bool {
        self.commands
            .get(name)
            .is_some_and(|descriptor| descriptor.replay_safe_read)
    }

    pub fn len(&self) -> usize {
        self.commands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    pub fn descriptors(&self) -> Vec<&CommandDescriptor> {
        self.commands.values().collect()
    }
}

/// Trait hook for registering edition-provided IPC command metadata.
pub trait CommandHook: Send + Sync {
    /// Registers edition command descriptors into the shared registry.
    fn register_commands(&self, registry: &mut CommandRegistry);
}

/// Metadata describing a remote or hosted capability gated by an edition overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteCapabilityDescriptor {
    /// Stable capability identifier matching `edition-boundary.schema.json`.
    pub id: String,
    /// Minimum edition tier required for this capability.
    pub min_tier: EditionTier,
    /// Whether the capability requires an authenticated relay session.
    pub requires_sign_in: bool,
    /// Short human-readable summary.
    pub summary: String,
}

/// Trait hook for exposing edition-provided remote capabilities.
///
/// Primary's default implementation exposes no hosted capabilities and enforces
/// zero local paywalls (`requires_sign_in == false`).
pub trait RemoteCapabilityHook: Send + Sync {
    fn remote_capabilities(&self) -> Vec<RemoteCapabilityDescriptor>;

    fn capability_requires_sign_in(&self, capability_id: &str) -> bool {
        self.remote_capabilities()
            .into_iter()
            .find(|cap| cap.id == capability_id)
            .is_some_and(|cap| cap.requires_sign_in)
    }

    fn is_capability_allowed(&self, capability_id: &str, tier: EditionTier) -> bool {
        self.remote_capabilities()
            .into_iter()
            .find(|cap| cap.id == capability_id)
            .is_some_and(|cap| tier >= cap.min_tier)
    }
}

/// Declarative descriptor for a settings navigation section contributed by an overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsSectionDescriptor {
    pub id: String,
    pub label: String,
    pub summary: String,
    pub priority: i32,
}

/// Declarative descriptor for a feature-toggleable settings surface contributed by an overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsSurfaceDescriptor {
    pub id: String,
    pub section_id: String,
    pub label: String,
    pub default_enabled: bool,
}

/// Trait hook for registering edition-provided settings sections and surfaces.
pub trait SettingsSurfaceHook: Send + Sync {
    fn settings_sections(&self) -> Vec<SettingsSectionDescriptor>;
    fn settings_surfaces(&self) -> Vec<SettingsSurfaceDescriptor>;
}

/// Composite extension contract combining command, remote capability, and settings hooks.
pub trait CoreEditionExtension: CommandHook + RemoteCapabilityHook + SettingsSurfaceHook {
    /// Stable edition identifier (for example `"primary"`).
    fn edition_id(&self) -> &'static str;
}

/// Default no-op / local-only extension used by standalone Waylode Primary builds.
#[derive(Debug, Clone, Copy, Default)]
pub struct PrimaryEditionExtension;

impl CommandHook for PrimaryEditionExtension {
    fn register_commands(&self, _registry: &mut CommandRegistry) {}
}

impl RemoteCapabilityHook for PrimaryEditionExtension {
    fn remote_capabilities(&self) -> Vec<RemoteCapabilityDescriptor> {
        Vec::new()
    }
}

impl SettingsSurfaceHook for PrimaryEditionExtension {
    fn settings_sections(&self) -> Vec<SettingsSectionDescriptor> {
        Vec::new()
    }

    fn settings_surfaces(&self) -> Vec<SettingsSurfaceDescriptor> {
        Vec::new()
    }
}

impl CoreEditionExtension for PrimaryEditionExtension {
    fn edition_id(&self) -> &'static str {
        "primary"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestOverlay;

    impl CommandHook for TestOverlay {
        fn register_commands(&self, registry: &mut CommandRegistry) {
            registry.register(
                CommandDescriptor::new("cmd_overlay_status")
                    .replay_safe()
                    .with_scope("overlay:read"),
            );
            registry.register(CommandDescriptor::new("cmd_overlay_apply"));
        }
    }

    impl RemoteCapabilityHook for TestOverlay {
        fn remote_capabilities(&self) -> Vec<RemoteCapabilityDescriptor> {
            vec![RemoteCapabilityDescriptor {
                id: "relay_sync".to_string(),
                min_tier: EditionTier::Pro,
                requires_sign_in: true,
                summary: "Hosted relay sync".to_string(),
            }]
        }
    }

    impl SettingsSurfaceHook for TestOverlay {
        fn settings_sections(&self) -> Vec<SettingsSectionDescriptor> {
            vec![SettingsSectionDescriptor {
                id: "overlay_section".to_string(),
                label: "Overlay".to_string(),
                summary: "Overlay settings".to_string(),
                priority: 50,
            }]
        }

        fn settings_surfaces(&self) -> Vec<SettingsSurfaceDescriptor> {
            vec![SettingsSurfaceDescriptor {
                id: "overlay_sync_toggle".to_string(),
                section_id: "overlay_section".to_string(),
                label: "Sync toggle".to_string(),
                default_enabled: true,
            }]
        }
    }

    impl CoreEditionExtension for TestOverlay {
        fn edition_id(&self) -> &'static str {
            "test-overlay"
        }
    }

    #[test]
    fn primary_extension_is_empty_and_local_only() {
        let primary = PrimaryEditionExtension;
        let mut registry = CommandRegistry::new();
        primary.register_commands(&mut registry);

        assert_eq!(primary.edition_id(), "primary");
        assert!(registry.is_empty());
        assert!(primary.remote_capabilities().is_empty());
        assert!(!primary.capability_requires_sign_in("anything"));
        assert!(primary.settings_sections().is_empty());
        assert!(primary.settings_surfaces().is_empty());
    }

    #[test]
    fn overlay_extension_registers_commands_capabilities_and_settings() {
        let overlay = TestOverlay;
        let mut registry = CommandRegistry::new();
        overlay.register_commands(&mut registry);

        assert_eq!(registry.len(), 2);
        assert!(registry.is_replay_safe_read("cmd_overlay_status"));
        assert!(!registry.is_replay_safe_read("cmd_overlay_apply"));
        assert!(!registry.register(CommandDescriptor::new("cmd_overlay_status")));
        assert!(!registry.register(CommandDescriptor::new("")));

        assert!(overlay.capability_requires_sign_in("relay_sync"));
        assert!(!overlay.is_capability_allowed("relay_sync", EditionTier::Free));
        assert!(overlay.is_capability_allowed("relay_sync", EditionTier::Pro));
        assert!(overlay.is_capability_allowed("relay_sync", EditionTier::Enterprise));

        assert_eq!(overlay.settings_sections().len(), 1);
        assert_eq!(overlay.settings_surfaces().len(), 1);
    }

    #[test]
    fn edition_tier_wire_strings_match_contract() {
        let names: Vec<&str> = EditionTier::ALL.iter().map(|t| t.as_str()).collect();
        assert_eq!(names, vec!["free", "pro", "team", "enterprise"]);
    }
}
