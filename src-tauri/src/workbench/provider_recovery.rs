//! Centralized provider recovery registry and adapters.
//!
//! Replaces scattered `"claude" | "agy"` allowlists across `conversation.rs`,
//! `session_ledger.rs`, `terminal_command.rs`, and `sysload/activity.rs` with
//! one static registry of [`ProviderRecoveryAdapter`] implementations.
//!
//! Adding a new resumable provider requires registering one backend adapter
//! here; non-resumable providers (`grok`, `manvi`, `cursor`, `shell`) remain
//! explicitly registered with `supports_resume() == false`.

use std::path::{Path, PathBuf};

use crate::ingest::codex::{codex_session_roots, search_codex_roots};
use crate::sysload::AgentKind;
use crate::workbench::conversation::{
    antigravity_homes, claude_config_dirs, search_antigravity_homes, search_claude_configs,
    ClaudeConfigDirs, Transcript,
};
use crate::workbench::terminal_command::{
    is_canonical_uuid, AGY_CONTINUE_SENTINEL, CODEX_LAST_SENTINEL,
};

/// Pre-collected transcript storage roots shared across a single ledger view or
/// reopen-check pass so disk/env resolution runs once per view.
#[derive(Debug, Clone)]
pub(crate) struct TranscriptProbeContext {
    pub claude_dirs: ClaudeConfigDirs,
    pub agy_homes: Vec<PathBuf>,
    pub codex_roots: Vec<PathBuf>,
}

impl TranscriptProbeContext {
    /// Collects live transcript storage roots from the current environment.
    pub(crate) fn collect() -> Self {
        Self {
            claude_dirs: claude_config_dirs(),
            agy_homes: antigravity_homes(),
            codex_roots: codex_session_roots(),
        }
    }
}

/// Capability contract for a CLI agent provider's crash recovery and idle parking.
pub(crate) trait ProviderRecoveryAdapter: Sync {
    /// Canonical provider id (e.g. `"claude"`, `"agy"`, `"codex"`).
    fn id(&self) -> &'static str;

    /// Alternate spellings that resolve to this adapter (e.g. `"antigravity"`).
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// Human-readable provider display name used in user-facing messages.
    fn display_name(&self) -> &'static str;

    /// Whether this provider exposes an on-disk transcript locator and can be
    /// resumed from Waylode.
    fn supports_resume(&self) -> bool;

    /// Whether this provider reports waiting-state signals through Waylode's
    /// hook bridge (`alerts::bridge`), making it eligible for idle detection
    /// and parking.
    fn supports_waiting_state(&self) -> bool;

    /// Optional fallback sentinel recorded when an interrupted session ended
    /// before reporting a native conversation UUID.
    fn fallback_sentinel(&self) -> Option<&'static str> {
        None
    }

    /// Whether `id` is this adapter's fallback sentinel.
    fn is_fallback_sentinel(&self, id: &str) -> bool {
        self.fallback_sentinel() == Some(id.trim())
    }

    /// Validates whether `id` is an accepted native session id (canonical UUID
    /// or this adapter's fallback sentinel).
    fn is_valid_native_id(&self, id: &str) -> bool {
        let trimmed = id.trim();
        !trimmed.is_empty() && (self.is_fallback_sentinel(trimmed) || is_canonical_uuid(trimmed))
    }

    /// Normalizes a valid native session id (preserving fallback sentinel
    /// verbatim and lowercasing canonical UUIDs).
    fn normalize_native_id(&self, id: &str) -> Option<String> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return None;
        }
        if self.is_fallback_sentinel(trimmed) {
            return Some(trimmed.to_owned());
        }
        if is_canonical_uuid(trimmed) {
            Some(trimmed.to_ascii_lowercase())
        } else {
            None
        }
    }

    /// Probes live transcript storage on disk for canonical UUID `session_id`.
    fn probe_transcript(&self, session_id: &str) -> Transcript;

    /// Probes transcript storage using pre-collected roots in `ctx`.
    fn probe_transcript_with_context(
        &self,
        ctx: &TranscriptProbeContext,
        session_id: &str,
    ) -> Transcript;

    /// Constructs the provider-specific CLI arguments to resume `session_id` in `checkout`.
    fn build_resume_args(&self, session_id: &str, checkout: &Path) -> Result<Vec<String>, String>;
}

/// Recovery adapter for Claude Code (`claude --resume <uuid>`).
pub(crate) struct ClaudeRecoveryAdapter;

impl ProviderRecoveryAdapter for ClaudeRecoveryAdapter {
    fn id(&self) -> &'static str {
        "claude"
    }

    fn display_name(&self) -> &'static str {
        "Claude Code"
    }

    fn supports_resume(&self) -> bool {
        true
    }

    fn supports_waiting_state(&self) -> bool {
        true
    }

    fn probe_transcript(&self, session_id: &str) -> Transcript {
        let configs = claude_config_dirs();
        search_claude_configs(&configs, session_id)
    }

    fn probe_transcript_with_context(
        &self,
        ctx: &TranscriptProbeContext,
        session_id: &str,
    ) -> Transcript {
        search_claude_configs(&ctx.claude_dirs, session_id)
    }

    fn build_resume_args(&self, session_id: &str, _checkout: &Path) -> Result<Vec<String>, String> {
        let sid = session_id.trim();
        if !is_canonical_uuid(sid) {
            return Err(format!(
                "Claude Code resume requires a canonical session UUID, got {sid:?}."
            ));
        }
        Ok(vec![
            super::terminal_command::CLAUDE_RESUME_FLAG.into(),
            sid.to_ascii_lowercase(),
        ])
    }
}

/// Recovery adapter for Antigravity (`agy --conversation <uuid>` or
/// `agy --continue --add-dir <checkout>` for [`AGY_CONTINUE_SENTINEL`]).
pub(crate) struct AntigravityRecoveryAdapter;

impl ProviderRecoveryAdapter for AntigravityRecoveryAdapter {
    fn id(&self) -> &'static str {
        "agy"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["antigravity"]
    }

    fn display_name(&self) -> &'static str {
        "Antigravity"
    }

    fn supports_resume(&self) -> bool {
        true
    }

    fn supports_waiting_state(&self) -> bool {
        true
    }

    fn fallback_sentinel(&self) -> Option<&'static str> {
        Some(AGY_CONTINUE_SENTINEL)
    }

    fn probe_transcript(&self, session_id: &str) -> Transcript {
        let homes = antigravity_homes();
        search_antigravity_homes(&homes, session_id)
    }

    fn probe_transcript_with_context(
        &self,
        ctx: &TranscriptProbeContext,
        session_id: &str,
    ) -> Transcript {
        search_antigravity_homes(&ctx.agy_homes, session_id)
    }

    fn build_resume_args(&self, session_id: &str, checkout: &Path) -> Result<Vec<String>, String> {
        let sid = session_id.trim();
        if sid == AGY_CONTINUE_SENTINEL {
            let mut argv = vec!["--continue".to_owned()];
            let dir = checkout.to_string_lossy();
            if !dir.is_empty() {
                argv.push("--add-dir".into());
                argv.push(dir.into_owned());
            }
            return Ok(argv);
        }
        if !is_canonical_uuid(sid) {
            return Err(format!(
                "Antigravity resume requires a canonical conversation UUID, got {sid:?}."
            ));
        }
        Ok(vec![
            super::terminal_command::AGY_CONVERSATION_FLAG.into(),
            sid.to_ascii_lowercase(),
        ])
    }
}

/// Recovery adapter for Codex CLI (`codex resume <uuid>` or
/// `codex resume --last` for [`CODEX_LAST_SENTINEL`]).
pub(crate) struct CodexRecoveryAdapter;

impl ProviderRecoveryAdapter for CodexRecoveryAdapter {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn display_name(&self) -> &'static str {
        "Codex"
    }

    fn supports_resume(&self) -> bool {
        true
    }

    fn supports_waiting_state(&self) -> bool {
        true
    }

    fn fallback_sentinel(&self) -> Option<&'static str> {
        Some(CODEX_LAST_SENTINEL)
    }

    fn probe_transcript(&self, session_id: &str) -> Transcript {
        let roots = codex_session_roots();
        search_codex_roots(&roots, session_id)
    }

    fn probe_transcript_with_context(
        &self,
        ctx: &TranscriptProbeContext,
        session_id: &str,
    ) -> Transcript {
        search_codex_roots(&ctx.codex_roots, session_id)
    }

    fn build_resume_args(&self, session_id: &str, _checkout: &Path) -> Result<Vec<String>, String> {
        let sid = session_id.trim();
        if sid == CODEX_LAST_SENTINEL {
            return Ok(vec!["resume".into(), "--last".into()]);
        }
        if !is_canonical_uuid(sid) {
            return Err(format!(
                "Codex resume requires a canonical session UUID, got {sid:?}."
            ));
        }
        Ok(vec!["resume".into(), sid.to_ascii_lowercase()])
    }
}

/// Explicit non-resumable registration for providers that do not expose stable
/// on-disk transcript locators (`grok`, `manvi`, `cursor`, `shell`).
pub(crate) struct NonResumableRecoveryAdapter {
    id: &'static str,
    display_name: &'static str,
}

impl NonResumableRecoveryAdapter {
    pub const fn new(id: &'static str, display_name: &'static str) -> Self {
        Self { id, display_name }
    }
}

impl ProviderRecoveryAdapter for NonResumableRecoveryAdapter {
    fn id(&self) -> &'static str {
        self.id
    }

    fn display_name(&self) -> &'static str {
        self.display_name
    }

    fn supports_resume(&self) -> bool {
        false
    }

    fn supports_waiting_state(&self) -> bool {
        false
    }

    fn probe_transcript(&self, _session_id: &str) -> Transcript {
        Transcript::Absent
    }

    fn probe_transcript_with_context(
        &self,
        _ctx: &TranscriptProbeContext,
        _session_id: &str,
    ) -> Transcript {
        Transcript::Absent
    }

    fn build_resume_args(
        &self,
        _session_id: &str,
        _checkout: &Path,
    ) -> Result<Vec<String>, String> {
        Err(format!(
            "Provider {:?} does not support resuming conversations from Waylode.",
            self.id
        ))
    }
}

static CLAUDE_ADAPTER: ClaudeRecoveryAdapter = ClaudeRecoveryAdapter;
static ANTIGRAVITY_ADAPTER: AntigravityRecoveryAdapter = AntigravityRecoveryAdapter;
static CODEX_ADAPTER: CodexRecoveryAdapter = CodexRecoveryAdapter;
static GROK_ADAPTER: NonResumableRecoveryAdapter = NonResumableRecoveryAdapter::new("grok", "Grok");
static MANVI_ADAPTER: NonResumableRecoveryAdapter =
    NonResumableRecoveryAdapter::new("manvi", "Manvi");
static CURSOR_ADAPTER: NonResumableRecoveryAdapter =
    NonResumableRecoveryAdapter::new("cursor", "Cursor");
static SHELL_ADAPTER: NonResumableRecoveryAdapter =
    NonResumableRecoveryAdapter::new("shell", "Shell");

static REGISTRY: &[&'static dyn ProviderRecoveryAdapter] = &[
    &CLAUDE_ADAPTER,
    &ANTIGRAVITY_ADAPTER,
    &CODEX_ADAPTER,
    &GROK_ADAPTER,
    &MANVI_ADAPTER,
    &CURSOR_ADAPTER,
    &SHELL_ADAPTER,
];

/// Returns all registered provider recovery adapters.
#[allow(dead_code)]
pub(crate) fn all_adapters() -> &'static [&'static dyn ProviderRecoveryAdapter] {
    REGISTRY
}

/// Looks up a registered adapter by canonical provider id or alias.
pub(crate) fn lookup(provider: &str) -> Option<&'static dyn ProviderRecoveryAdapter> {
    let trimmed = provider.trim();
    if trimmed.is_empty() {
        return None;
    }
    REGISTRY
        .iter()
        .copied()
        .find(|adapter| adapter.id() == trimmed || adapter.aliases().contains(&trimmed))
}

/// Looks up a registered adapter for a process-scanned [`AgentKind`].
pub(crate) fn lookup_agent_kind(kind: AgentKind) -> Option<&'static dyn ProviderRecoveryAdapter> {
    lookup(kind.name())
}

/// Whether `provider` has a registered resumable recovery adapter.
pub(crate) fn supports_resume(provider: &str) -> bool {
    lookup(provider).is_some_and(ProviderRecoveryAdapter::supports_resume)
}

/// Whether `provider` reports waiting-state signals over Waylode's hook bridge.
#[allow(dead_code)]
pub(crate) fn supports_waiting_state(provider: &str) -> bool {
    lookup(provider).is_some_and(ProviderRecoveryAdapter::supports_waiting_state)
}

/// Whether `session_id` is the registered fallback sentinel for `provider`.
pub(crate) fn is_fallback_sentinel(provider: &str, session_id: &str) -> bool {
    lookup(provider).is_some_and(|adapter| adapter.is_fallback_sentinel(session_id))
}

/// Probes transcript storage for `(provider, session_id)` using `ctx`.
pub(crate) fn probe_with_context(
    ctx: &TranscriptProbeContext,
    provider: &str,
    session_id: &str,
) -> Transcript {
    match lookup(provider) {
        Some(adapter) if adapter.supports_resume() => {
            adapter.probe_transcript_with_context(ctx, session_id)
        }
        _ => Transcript::Absent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const UUID: &str = "6f0a6d1e-1111-4222-8333-444455556666";

    #[test]
    fn registry_exposes_resumable_and_non_resumable_providers() {
        for provider in ["claude", "agy", "antigravity", "codex"] {
            let adapter = lookup(provider).expect(provider);
            assert!(adapter.supports_resume(), "{provider} must support resume");
            assert!(
                adapter.supports_waiting_state(),
                "{provider} must support waiting state"
            );
        }
        assert_eq!(lookup("antigravity").unwrap().id(), "agy");

        for provider in ["grok", "manvi", "cursor", "shell"] {
            let adapter = lookup(provider).expect(provider);
            assert!(
                !adapter.supports_resume(),
                "{provider} must not support resume"
            );
            assert!(
                !adapter.supports_waiting_state(),
                "{provider} must not support waiting state"
            );
        }
        assert!(lookup("unknown-cli").is_none());
        assert!(!supports_resume("unknown-cli"));
    }

    #[test]
    fn adapters_build_expected_resume_args_and_reject_invalid_ids() {
        let repo = Path::new("/tmp/worktree");

        let claude = lookup("claude").unwrap();
        assert_eq!(
            claude
                .build_resume_args(&UUID.to_uppercase(), repo)
                .unwrap(),
            vec!["--resume", UUID]
        );
        assert!(claude.build_resume_args("not-a-uuid", repo).is_err());
        assert_eq!(claude.fallback_sentinel(), None);

        let agy = lookup("agy").unwrap();
        assert_eq!(
            agy.build_resume_args(UUID, repo).unwrap(),
            vec!["--conversation", UUID]
        );
        assert_eq!(
            agy.build_resume_args(AGY_CONTINUE_SENTINEL, repo).unwrap(),
            vec!["--continue", "--add-dir", "/tmp/worktree"]
        );
        assert!(agy.build_resume_args("not-a-uuid", repo).is_err());

        let codex = lookup("codex").unwrap();
        assert_eq!(
            codex.build_resume_args(&UUID.to_uppercase(), repo).unwrap(),
            vec!["resume", UUID]
        );
        assert_eq!(
            codex.build_resume_args(CODEX_LAST_SENTINEL, repo).unwrap(),
            vec!["resume", "--last"]
        );
        assert!(codex.build_resume_args("not-a-uuid", repo).is_err());

        for non_resumable in ["grok", "manvi", "cursor", "shell"] {
            assert!(lookup(non_resumable)
                .unwrap()
                .build_resume_args(UUID, repo)
                .is_err());
        }
    }

    #[test]
    fn codex_adapter_probes_rollout_transcripts_and_requires_session_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let day_dir = tmp.path().join("2026").join("12").join("10");
        fs::create_dir_all(&day_dir).unwrap();

        let rollout = day_dir.join(format!("rollout-2026-12-10T09-00-00-{UUID}.jsonl"));
        fs::write(
            &rollout,
            format!(
                "{{\"timestamp\":\"2026-12-10T09:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{UUID}\",\"cwd\":\"/tmp/repo\"}}}}\n"
            ),
        )
        .unwrap();

        let bad_uuid = "11111111-2222-4333-8444-555555555555";
        let not_codex = day_dir.join(format!("rollout-2026-12-10T09-00-00-{bad_uuid}.jsonl"));
        fs::write(
            &not_codex,
            "{\"type\":\"user\",\"text\":\"not a rollout\"}\n",
        )
        .unwrap();

        let ctx = TranscriptProbeContext {
            claude_dirs: ClaudeConfigDirs {
                dirs: Vec::new(),
                error: None,
            },
            agy_homes: Vec::new(),
            codex_roots: vec![tmp.path().to_path_buf()],
        };

        assert_eq!(probe_with_context(&ctx, "codex", UUID), Transcript::Found);
        assert_eq!(
            probe_with_context(&ctx, "codex", bad_uuid),
            Transcript::Absent
        );
        assert_eq!(
            probe_with_context(&ctx, "codex", "99999999-9999-4999-8999-999999999999"),
            Transcript::Absent
        );
    }

    #[test]
    fn agent_kind_lookup_maps_supported_and_unsupported_kinds() {
        assert_eq!(lookup_agent_kind(AgentKind::Claude).unwrap().id(), "claude");
        assert_eq!(
            lookup_agent_kind(AgentKind::Antigravity).unwrap().id(),
            "agy"
        );
        assert_eq!(lookup_agent_kind(AgentKind::Codex).unwrap().id(), "codex");
        assert!(!lookup_agent_kind(AgentKind::Grok)
            .unwrap()
            .supports_resume());
        assert!(!lookup_agent_kind(AgentKind::Manvi)
            .unwrap()
            .supports_resume());
        assert!(!lookup_agent_kind(AgentKind::Cursor)
            .unwrap()
            .supports_resume());
        assert!(lookup_agent_kind(AgentKind::DevCouncil).is_none());
    }
}
