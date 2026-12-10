//! Unified Mavi harness registry and host-side capability negotiation.
//!
//! Centralizes discovery, fast cached PATH probing, and runtime capability
//! metadata for all Mavi-compatible harnesses:
//! - Built-in Claude Code (`claude`, `MaviBackend::Claude`)
//! - Built-in Codex (`codex`, `MaviBackend::Codex`)
//! - Built-in Antigravity (`agy`, `MaviBackend::Acp` when an Antigravity ACP
//!   binary is present on PATH, or terminal-only fallback when only legacy
//!   `agy` is installed)
//! - User-configured custom ACP profiles from `tools.json`
//!   (`CustomLauncherMode::Acp`)

use super::session::MaviBackend;
use crate::tool_config::{CustomLauncherMode, CustomLauncherProfile};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Built-in harness identifiers.
pub const HARNESS_CLAUDE: &str = "claude";
pub const HARNESS_CODEX: &str = "codex";
pub const HARNESS_ANTIGRAVITY: &str = "agy";
/// Prefix used for user-configured BYO ACP profiles from `tools.json`.
pub const CUSTOM_ACP_PREFIX: &str = "acp:";

/// Dedicated Antigravity ACP binary names checked before legacy terminal `agy`.
const ANTIGRAVITY_ACP_BINS: [&str; 2] = ["agy-acp", "antigravity-acp"];

/// Cache TTL for PATH probes so opening the composer popover stays well under
/// the 200 ms budget without serving indefinitely stale install state.
const PROBE_CACHE_TTL: Duration = Duration::from_secs(5);

/// Host-reported capabilities for a Mavi harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessCapabilities {
    /// Whether this harness can run over SSH (`MaviTarget::Ssh`).
    pub supports_ssh: bool,
    /// Whether permission mode can be switched live via `cmd_mavi_set_mode`.
    pub supports_live_mode_switch: bool,
    /// Whether ended threads can resume an existing conversation transcript.
    pub supports_resume: bool,
    /// Whether a local thread can be handed off to the terminal dock.
    pub supports_terminal_handoff: bool,
    /// Whether `cmd_agent_models` provides a model catalog for this harness.
    pub supports_model_catalog: bool,
}

/// Registry entry describing one harness available to Mavi.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessDescriptor {
    /// Stable harness identifier (`claude`, `codex`, `agy`, or `acp:<id>`).
    pub id: String,
    /// Human-readable display label shown in the harness drawer, rail, and header.
    pub label: String,
    /// Underlying Mavi backend runtime.
    pub backend: MaviBackend,
    /// Custom launcher profile id in `tools.json` when this entry comes from a
    /// user-configured ACP profile; `None` for built-in harnesses.
    pub launcher_id: Option<String>,
    /// Whether the harness can currently be launched on this machine.
    pub available: bool,
    /// Optional human-readable note explaining unavailability or fallback mode.
    pub availability_note: Option<String>,
    /// True when the harness is only available via legacy terminal fallback
    /// (for example Antigravity when only `agy` is installed without ACP).
    #[serde(default)]
    pub terminal_fallback: bool,
    /// Capability flags that drive UI gating without hardcoded agent checks.
    pub capabilities: HarnessCapabilities,
}

struct ProbeCache {
    refreshed_at: Instant,
    extended_path: Option<OsString>,
    home: Option<OsString>,
    resolved: HashMap<String, Option<String>>,
}

impl ProbeCache {
    fn new() -> Self {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        let extended_path = crate::engine::process::extended_child_path(
            std::env::var_os("PATH").as_deref(),
            home.as_deref(),
        );
        Self {
            refreshed_at: Instant::now(),
            extended_path,
            home,
            resolved: HashMap::new(),
        }
    }

    fn resolve(&mut self, program: &str) -> Option<String> {
        if self.refreshed_at.elapsed() > PROBE_CACHE_TTL {
            *self = Self::new();
        }
        if let Some(hit) = self.resolved.get(program) {
            return hit.clone();
        }
        let candidate = crate::engine::process::resolve_spawn_program_with(
            program,
            self.extended_path
                .as_deref()
                .or(std::env::var_os("PATH").as_deref()),
            self.home.as_deref(),
        );
        let found = (Path::new(&candidate).is_absolute() && Path::new(&candidate).is_file())
            .then_some(candidate);
        self.resolved.insert(program.to_owned(), found.clone());
        found
    }
}

static PROBE_CACHE: OnceLock<Mutex<ProbeCache>> = OnceLock::new();

fn resolve_cached(program: &str) -> Option<String> {
    let cache = PROBE_CACHE.get_or_init(|| Mutex::new(ProbeCache::new()));
    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
    guard.resolve(program)
}

/// Resolves the built-in Antigravity ACP executable on PATH, if installed.
pub fn resolve_antigravity_acp() -> Option<String> {
    resolve_antigravity_acp_with(resolve_cached)
}

fn resolve_antigravity_acp_with<F>(mut resolver: F) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    for bin in ANTIGRAVITY_ACP_BINS {
        if let Some(path) = resolver(bin) {
            return Some(path);
        }
    }
    None
}

/// Returns all built-in harnesses plus configured `CustomLauncherMode::Acp`
/// profiles from `tools.json`.
pub fn list_harnesses() -> Vec<HarnessDescriptor> {
    let custom = crate::tool_config::custom_launchers();
    list_harnesses_with(&custom, resolve_cached)
}

/// Builds the harness list from `custom_profiles` and an injectable PATH
/// `resolver` (used by unit tests for deterministic probing).
pub(crate) fn list_harnesses_with<F>(
    custom_profiles: &[CustomLauncherProfile],
    mut resolver: F,
) -> Vec<HarnessDescriptor>
where
    F: FnMut(&str) -> Option<String>,
{
    let claude_available = resolver("claude").is_some();
    let codex_available = resolver("codex").is_some();
    let agy_acp = resolve_antigravity_acp_with(&mut resolver);
    let agy_legacy = if agy_acp.is_none() {
        resolver("agy")
    } else {
        None
    };

    let (agy_available, agy_terminal_fallback, agy_note) = if agy_acp.is_some() {
        (true, false, None)
    } else if agy_legacy.is_some() {
        (
            true,
            true,
            Some(
                "Antigravity ACP binary (agy-acp) not detected; launches in the terminal dock via agy."
                    .into(),
            ),
        )
    } else {
        (
            false,
            false,
            Some("Install Antigravity ACP (agy-acp) or agy on PATH to launch Antigravity.".into()),
        )
    };

    let mut out = vec![
        HarnessDescriptor {
            id: HARNESS_CLAUDE.into(),
            label: "Claude Code".into(),
            backend: MaviBackend::Claude,
            launcher_id: None,
            available: claude_available,
            availability_note: (!claude_available)
                .then(|| "Claude Code CLI (claude) was not found on PATH.".into()),
            terminal_fallback: false,
            capabilities: HarnessCapabilities {
                supports_ssh: true,
                supports_live_mode_switch: true,
                supports_resume: true,
                supports_terminal_handoff: true,
                supports_model_catalog: true,
            },
        },
        HarnessDescriptor {
            id: HARNESS_CODEX.into(),
            label: "Codex".into(),
            backend: MaviBackend::Codex,
            launcher_id: None,
            available: codex_available,
            availability_note: (!codex_available)
                .then(|| "OpenAI Codex CLI (codex) was not found on PATH.".into()),
            terminal_fallback: false,
            // Codex runs over SSH, resumes from the local transcript archive,
            // and switches permission mode live (`cmd_mavi_set_mode`).
            capabilities: HarnessCapabilities {
                supports_ssh: true,
                supports_live_mode_switch: true,
                supports_resume: true,
                supports_terminal_handoff: false,
                supports_model_catalog: false,
            },
        },
        HarnessDescriptor {
            id: HARNESS_ANTIGRAVITY.into(),
            label: "Antigravity".into(),
            backend: MaviBackend::Acp,
            launcher_id: None,
            available: agy_available,
            availability_note: agy_note,
            terminal_fallback: agy_terminal_fallback,
            // Built-in Antigravity ACP is local-only; ACP sessions switch mode
            // live and resume from the backend-neutral transcript archive.
            capabilities: HarnessCapabilities {
                supports_ssh: false,
                supports_live_mode_switch: true,
                supports_resume: true,
                supports_terminal_handoff: false,
                supports_model_catalog: true,
            },
        },
    ];

    for profile in custom_profiles {
        if profile.mode != CustomLauncherMode::Acp {
            continue;
        }
        let available = resolver(&profile.binary).is_some();
        let label = if profile.label.trim().is_empty() {
            profile.id.clone()
        } else {
            profile.label.trim().to_owned()
        };
        out.push(HarnessDescriptor {
            id: format!("{CUSTOM_ACP_PREFIX}{}", profile.id),
            label,
            backend: MaviBackend::Acp,
            launcher_id: Some(profile.id.clone()),
            available,
            availability_note: (!available).then(|| {
                format!(
                    "Custom ACP binary '{}' was not found on PATH.",
                    profile.binary
                )
            }),
            terminal_fallback: false,
            // Custom ACP profiles run locally or over SSH, switch mode live, and
            // resume from the backend-neutral transcript archive.
            capabilities: HarnessCapabilities {
                supports_ssh: true,
                supports_live_mode_switch: true,
                supports_resume: true,
                supports_terminal_handoff: false,
                supports_model_catalog: false,
            },
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn profile(
        id: &str,
        label: &str,
        binary: &str,
        mode: CustomLauncherMode,
    ) -> CustomLauncherProfile {
        CustomLauncherProfile {
            id: id.into(),
            label: label.into(),
            binary: binary.into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            mode,
            ready_pattern: None,
        }
    }

    #[test]
    fn lists_builtins_and_only_acp_custom_profiles() {
        let profiles = vec![
            profile(
                "cursor",
                "Custom: Cursor ACP",
                "cursor-acp",
                CustomLauncherMode::Acp,
            ),
            profile(
                "goose",
                "Goose Terminal",
                "goose",
                CustomLauncherMode::Terminal,
            ),
        ];
        let harnesses = list_harnesses_with(&profiles, |bin| match bin {
            "claude" => Some("/usr/local/bin/claude".into()),
            "codex" => Some("/usr/local/bin/codex".into()),
            "agy-acp" => Some("/usr/local/bin/agy-acp".into()),
            "cursor-acp" => Some("/usr/local/bin/cursor-acp".into()),
            _ => None,
        });

        assert_eq!(harnesses.len(), 4);
        assert_eq!(harnesses[0].id, "claude");
        assert!(harnesses[0].available);
        assert!(harnesses[0].capabilities.supports_ssh);
        assert!(harnesses[0].capabilities.supports_live_mode_switch);
        assert!(harnesses[0].capabilities.supports_terminal_handoff);
        assert!(harnesses[0].capabilities.supports_model_catalog);

        assert_eq!(harnesses[1].id, "codex");
        assert!(harnesses[1].available);
        assert_eq!(harnesses[1].backend, MaviBackend::Codex);
        assert!(harnesses[1].capabilities.supports_ssh);
        assert!(harnesses[1].capabilities.supports_live_mode_switch);
        assert!(harnesses[1].capabilities.supports_resume);
        assert!(!harnesses[1].capabilities.supports_terminal_handoff);

        assert_eq!(harnesses[2].id, "agy");
        assert!(harnesses[2].available);
        assert!(!harnesses[2].terminal_fallback);
        assert_eq!(harnesses[2].backend, MaviBackend::Acp);
        assert_eq!(harnesses[2].launcher_id, None);
        assert!(!harnesses[2].capabilities.supports_ssh);
        assert!(harnesses[2].capabilities.supports_model_catalog);

        assert_eq!(harnesses[3].id, "acp:cursor");
        assert_eq!(harnesses[3].label, "Custom: Cursor ACP");
        assert_eq!(harnesses[3].backend, MaviBackend::Acp);
        assert_eq!(harnesses[3].launcher_id.as_deref(), Some("cursor"));
        assert!(harnesses[3].available);
        assert!(harnesses[3].capabilities.supports_ssh);
        assert!(harnesses[3].capabilities.supports_live_mode_switch);
        assert!(harnesses[3].capabilities.supports_resume);
    }

    #[test]
    fn reports_antigravity_terminal_fallback_when_only_legacy_agy_is_installed() {
        let harnesses = list_harnesses_with(&[], |bin| match bin {
            "agy" => Some("/usr/local/bin/agy".into()),
            _ => None,
        });
        let agy = harnesses.iter().find(|h| h.id == "agy").unwrap();
        assert!(agy.available);
        assert!(agy.terminal_fallback);
        assert!(agy
            .availability_note
            .as_deref()
            .unwrap_or_default()
            .contains("terminal dock"));
    }

    #[test]
    fn reports_unavailable_harnesses_with_notes() {
        let profiles = vec![profile(
            "opencode",
            "OpenCode ACP",
            "opencode-acp",
            CustomLauncherMode::Acp,
        )];
        let harnesses = list_harnesses_with(&profiles, |_| None);
        for h in &harnesses {
            assert!(!h.available, "{}", h.id);
            assert!(h.availability_note.is_some(), "{}", h.id);
        }
    }

    #[test]
    fn serializes_descriptor_and_capabilities_in_camel_case() {
        let harnesses =
            list_harnesses_with(&[], |bin| (bin == "claude").then(|| "/bin/claude".into()));
        let json = serde_json::to_value(&harnesses[0]).unwrap();
        assert_eq!(json["id"], "claude");
        assert_eq!(json["available"], true);
        assert_eq!(json["terminalFallback"], false);
        assert_eq!(json["capabilities"]["supportsSsh"], true);
        assert_eq!(json["capabilities"]["supportsLiveModeSwitch"], true);
        assert_eq!(json["capabilities"]["supportsResume"], true);
        assert_eq!(json["capabilities"]["supportsTerminalHandoff"], true);
        assert_eq!(json["capabilities"]["supportsModelCatalog"], true);
    }
}
