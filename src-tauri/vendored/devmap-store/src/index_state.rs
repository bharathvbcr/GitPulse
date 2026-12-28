//! Shared structured index health state and recovery action contract.
//!
//! Every DevMap and Waylode query surface uses [`IndexState`] and
//! [`RecoveryAction`] so callers can distinguish a healthy empty answer from a
//! missing, unbuilt, stale, degraded, or schema-mismatched index without
//! parsing prose.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

/// Machine-readable health state of the code index backing a query answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexState {
    /// The store exists, holds a persisted generation, and is usable.
    #[default]
    Ready,
    /// No readable DevMap store exists at the resolved repository path.
    MissingStore,
    /// The store exists on disk but has 0 persisted generations.
    Unbuilt,
    /// The store has a persisted generation that is stale against the working
    /// tree or has pending unindexed edits.
    Stale,
    /// The store's schema version is incompatible with this binary.
    SchemaMismatch,
    /// The store or query surface is degraded (unreadable, parser-free preview
    /// surface, analyzer/freshness check failed, etc.).
    Degraded,
}

impl IndexState {
    /// Whether the index is healthy and ready to serve complete answers.
    pub fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }

    /// Whether an MCP server should emit `isError: true` for this state.
    pub fn is_mcp_error(self) -> bool {
        matches!(
            self,
            Self::MissingStore | Self::Unbuilt | Self::SchemaMismatch
        )
    }

    /// Snake-case wire label for this state.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::MissingStore => "missing_store",
            Self::Unbuilt => "unbuilt",
            Self::Stale => "stale",
            Self::SchemaMismatch => "schema_mismatch",
            Self::Degraded => "degraded",
        }
    }
}

impl fmt::Display for IndexState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured command and human-readable summary telling a caller how to
/// recover from a non-[`IndexState::Ready`] index state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryAction {
    pub command: String,
    pub summary: String,
}

impl RecoveryAction {
    pub fn new(command: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            summary: summary.into(),
        }
    }

    /// Standard recovery command for building or refreshing a repository index.
    pub fn build_index() -> Self {
        Self {
            command: "devmap build --manifest".to_string(),
            summary: "Build or refresh the DevMap code index and manifest for this repository."
                .to_string(),
        }
    }

    /// Standard recovery command for seeding a git worktree's DevMap store.
    pub fn seed_worktree() -> Self {
        Self {
            command: "devmap seed".to_string(),
            summary: "Seed this worktree's DevMap store from the main checkout, or run `devmap build --manifest`."
                .to_string(),
        }
    }

    /// Choose `devmap seed` inside a linked git worktree, or
    /// `devmap build --manifest` for a regular repository checkout.
    pub fn for_repo_root(root: &Path) -> Self {
        if devmap_extract::main_checkout_of(root).is_some() {
            Self::seed_worktree()
        } else {
            Self::build_index()
        }
    }

    /// Recovery action when the on-disk store was written by a newer `devmap`
    /// binary than this reader supports.
    pub fn upgrade_devmap(found: i32, expected: i32) -> Self {
        Self {
            command: "devmap doctor".to_string(),
            summary: format!(
                "This binary supports store schema {expected}, but the store is schema {found}. \
                 Upgrade the installed `devmap` binary (or set DEVMAP_BINARY to a newer release) \
                 and verify with `devmap doctor`."
            ),
        }
    }

    /// Recovery action when the on-disk store is an older schema that can be
    /// migrated in place by rebuilding.
    pub fn migrate_store(found: i32, expected: i32) -> Self {
        Self {
            command: "devmap build --manifest".to_string(),
            summary: format!(
                "Rebuild the store to migrate from schema {found} to schema {expected}."
            ),
        }
    }

    /// Recovery action when a legacy Python index database was passed instead
    /// of `devmap.sqlite`.
    pub fn replace_legacy_python_store(found: i32) -> Self {
        Self {
            command: "devmap build --manifest".to_string(),
            summary: format!(
                "This is the Python engine's database (schema {found}), not a DevMap store; \
                 point `--db` at `devmap.sqlite` (or create one with `devmap build --manifest`)."
            ),
        }
    }

    /// Recovery action for a store stamped with a number no release wrote
    /// (`SKIPPED_SCHEMA_VERSIONS`). A build refuses it too, so it has to go first.
    pub fn replace_unreleased_store(found: i32) -> Self {
        Self {
            command: "devmap build --manifest".to_string(),
            summary: format!(
                "Schema {found} was written only by unreleased builds and cannot be migrated. \
                 Stop the DevMap daemon, move the store file and its `-wal` and `-shm` away, \
                 then run `devmap build --manifest`."
            ),
        }
    }

    /// Recovery action when `preview` is invoked on the parser-free
    /// `waylode-mcp` server.
    pub fn preview_via_cli(file: &str) -> Self {
        let command = if file.trim().is_empty() {
            "devmap preview".to_string()
        } else {
            format!("devmap preview {file}")
        };
        Self {
            command,
            summary: "preview requires the parse frontend; waylode-mcp is parser-free. \
                      Use `devmap preview` or the standalone `devmap mcp` server."
                .to_string(),
        }
    }
}

/// Typed index health error carrying [`IndexState`], optional
/// [`RecoveryAction`], and a diagnostic message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexError {
    pub index_state: IndexState,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_action: Option<RecoveryAction>,
}

impl IndexError {
    pub fn new(
        index_state: IndexState,
        message: impl Into<String>,
        recovery_action: Option<RecoveryAction>,
    ) -> Self {
        Self {
            index_state,
            message: message.into(),
            recovery_action,
        }
    }

    pub fn missing_store(root: &Path, expected_store: &Path) -> Self {
        let recovery = RecoveryAction::for_repo_root(root);
        let message = format!(
            "repo_path {}: no readable DevMap store at {}. This call will not fall back to \
             another repository. Run `{}`.",
            root.display(),
            expected_store.display(),
            recovery.command
        );
        Self::new(IndexState::MissingStore, message, Some(recovery))
    }

    pub fn unbuilt(root: &Path, store_path: &Path) -> Self {
        let recovery = RecoveryAction::for_repo_root(root);
        let message = format!(
            "No generation indexed in {}; the code map has not been built yet. Run `{}`.",
            store_path.display(),
            recovery.command
        );
        Self::new(IndexState::Unbuilt, message, Some(recovery))
    }

    pub fn schema_mismatch(err: &crate::UnsupportedSchema) -> Self {
        Self::new(
            err.index_state,
            err.to_string(),
            Some(err.recovery_action.clone()),
        )
    }

    pub fn degraded(message: impl Into<String>, recovery_action: Option<RecoveryAction>) -> Self {
        Self::new(IndexState::Degraded, message, recovery_action)
    }
}

impl fmt::Display for IndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for IndexError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_state_serializes_snake_case_and_classifies_mcp_errors() {
        let cases = [
            (IndexState::Ready, "\"ready\"", true, false),
            (IndexState::MissingStore, "\"missing_store\"", false, true),
            (IndexState::Unbuilt, "\"unbuilt\"", false, true),
            (IndexState::Stale, "\"stale\"", false, false),
            (
                IndexState::SchemaMismatch,
                "\"schema_mismatch\"",
                false,
                true,
            ),
            (IndexState::Degraded, "\"degraded\"", false, false),
        ];

        for (state, expected_json, expected_ready, expected_mcp_err) in cases {
            let json = serde_json::to_string(&state).unwrap();
            assert_eq!(json, expected_json);
            let roundtrip: IndexState = serde_json::from_str(&json).unwrap();
            assert_eq!(roundtrip, state);
            assert_eq!(state.is_ready(), expected_ready);
            assert_eq!(state.is_mcp_error(), expected_mcp_err);
        }
    }

    #[test]
    fn upgrade_devmap_recovery_omits_cargo_build() {
        let action = RecoveryAction::upgrade_devmap(99, 30);
        assert_eq!(action.command, "devmap doctor");
        assert!(!action.summary.contains("cargo build"));
        assert!(action.summary.contains("DEVMAP_BINARY"));
    }

    #[test]
    fn missing_store_for_regular_dir_recommends_build_manifest() {
        let dir =
            std::env::temp_dir().join(format!("devmap-index-state-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let err = IndexError::missing_store(&dir, &dir.join(".devmap/devmap.sqlite"));
        assert_eq!(err.index_state, IndexState::MissingStore);
        let recovery = err
            .recovery_action
            .expect("missing store must carry recovery");
        assert_eq!(recovery.command, "devmap build --manifest");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
