//! Repository agent rules discovery and trust-gated atomic editing.
//!
//! Covers `CLAUDE.md`, `AGENTS.md`, `.cursor/rules/*.mdc`, `.cursorrules`, and
//! `.github/copilot-instructions.md`. Read-only inspection works even on an
//! untrusted repository so the user can review rules before granting trust;
//! every write enforces [`crate::repository_trust::require`] and uses atomic
//! temp-file writes.

use crate::ipc_error::CommandError;
use crate::repository_trust::{self, TrustScope};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

const MAX_RULE_FILE_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOwnership {
    /// File does not exist in the repository yet.
    Missing,
    /// Hand-written file not owned by DevMap (`not_ours` disposition).
    NotOurs,
    /// Whole-file DevMap-managed guide or rule.
    DevmapManaged,
    /// Mixed guide containing a managed navigation block alongside user edits.
    Mixed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRuleFile {
    pub rel_path: String,
    pub label: String,
    pub category: String,
    pub exists: bool,
    pub content: String,
    pub ownership: RuleOwnership,
    pub bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRulesSnapshot {
    pub repo_path: String,
    pub trusted: bool,
    pub trust_scope: String,
    pub files: Vec<RepoRuleFile>,
}

fn trust_scope_str(scope: TrustScope) -> &'static str {
    match scope {
        TrustScope::None => "none",
        TrustScope::Inert => "inert",
        TrustScope::Checkout => "checkout",
        TrustScope::Repository => "repository",
        TrustScope::Folder => "folder",
    }
}

fn classify_ownership(rel_path: &str, content: &str) -> RuleOwnership {
    let lower = content.to_ascii_lowercase();
    if lower.contains("<!-- devmap:managed")
        || lower.contains("<!-- managed by devmap")
        || lower.contains("managed_by=devmap")
        || (rel_path == ".cursor/rules/devmap.mdc" && lower.contains("devmap"))
    {
        return RuleOwnership::DevmapManaged;
    }
    if content.contains("<!-- agent-navigation:start -->")
        && content.contains("<!-- agent-navigation:end -->")
    {
        return RuleOwnership::Mixed;
    }
    RuleOwnership::NotOurs
}

fn category_for_rel(rel_path: &str) -> (&'static str, String) {
    match rel_path {
        "CLAUDE.md" => ("claude", "CLAUDE.md".to_string()),
        "AGENTS.md" => ("agents", "AGENTS.md".to_string()),
        ".cursorrules" => ("cursor", ".cursorrules".to_string()),
        ".github/copilot-instructions.md" => {
            ("copilot", ".github/copilot-instructions.md".to_string())
        }
        other => ("cursor", other.to_string()),
    }
}

/// Validates that `rel_path` is one of the supported repository rules targets
/// and contains no path traversal components.
pub fn validate_rule_rel_path(rel_path: &str) -> Result<String, CommandError> {
    let normalized = rel_path.trim().replace('\\', "/");
    match normalized.as_str() {
        "CLAUDE.md" | "AGENTS.md" | ".cursorrules" | ".github/copilot-instructions.md" => {
            return Ok(normalized);
        }
        _ => {}
    }

    if let Some(rest) = normalized.strip_prefix(".cursor/rules/") {
        if !rest.is_empty()
            && rest.ends_with(".mdc")
            && !rest.contains('/')
            && !rest.contains("..")
            && rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && rest != ".mdc"
        {
            return Ok(normalized);
        }
    }

    Err(CommandError::plain(format!(
        "Unsupported rules file path '{rel_path}'. Allowed: CLAUDE.md, AGENTS.md, .cursor/rules/*.mdc, .cursorrules, .github/copilot-instructions.md."
    )))
}

fn ensure_within_repo(repo_root: &Path, target: &Path) -> Result<(), CommandError> {
    let canonical_root = fs::canonicalize(repo_root)
        .map_err(|e| CommandError::plain(format!("Repository path is inaccessible: {e}")))?;

    // Check every existing ancestor and target for symlinks escaping repo_root.
    let mut current = PathBuf::new();
    for comp in target.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(CommandError::plain("Rules file path must not contain '..'"));
        }
        current.push(comp);
        if current.exists() || current.symlink_metadata().is_ok() {
            if let Ok(meta) = fs::symlink_metadata(&current) {
                if meta.file_type().is_symlink() {
                    let resolved = fs::canonicalize(&current).map_err(|_| {
                        CommandError::plain(format!(
                            "Refusing to follow broken symlink '{}'",
                            current.display()
                        ))
                    })?;
                    if !resolved.starts_with(&canonical_root) {
                        return Err(CommandError::plain(format!(
                            "Refusing to access symlink outside repository: '{}'",
                            current.display()
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

fn read_rule_file(repo_root: &Path, rel_path: &str) -> Result<RepoRuleFile, CommandError> {
    let (category, label) = category_for_rel(rel_path);
    let full = repo_root.join(rel_path);
    ensure_within_repo(repo_root, &full)?;

    if !full.exists() {
        return Ok(RepoRuleFile {
            rel_path: rel_path.to_string(),
            label,
            category: category.to_string(),
            exists: false,
            content: String::new(),
            ownership: RuleOwnership::Missing,
            bytes: 0,
        });
    }

    let meta = fs::metadata(&full)
        .map_err(|e| CommandError::plain(format!("Failed to stat '{rel_path}': {e}")))?;
    if !meta.is_file() {
        return Err(CommandError::plain(format!(
            "'{rel_path}' is not a regular file"
        )));
    }
    if meta.len() > MAX_RULE_FILE_BYTES {
        return Err(CommandError::plain(format!(
            "'{rel_path}' exceeds the 512 KiB rules file limit ({} bytes)",
            meta.len()
        )));
    }

    let content = fs::read_to_string(&full)
        .map_err(|e| CommandError::plain(format!("Failed to read '{rel_path}': {e}")))?;
    let ownership = classify_ownership(rel_path, &content);
    let bytes = content.len();

    Ok(RepoRuleFile {
        rel_path: rel_path.to_string(),
        label,
        category: category.to_string(),
        exists: true,
        content,
        ownership,
        bytes,
    })
}

/// Discovers repository rules files read-only. Never requires execution trust;
/// reports `trusted` so the UI opens untrusted repositories in read-only mode.
pub fn list_repo_rules(repo_path: &str) -> Result<RepoRulesSnapshot, CommandError> {
    let trimmed = repo_path.trim();
    if trimmed.is_empty() {
        return Err(CommandError::plain("Repository path is required."));
    }
    let root = Path::new(trimmed);
    if !root.is_dir() {
        return Err(CommandError::plain(format!(
            "Repository directory does not exist: {trimmed}"
        )));
    }

    let (trusted, trust_scope) = match repository_trust::inspect(trimmed) {
        Ok(preview) => (
            preview.scope.runs_code(),
            trust_scope_str(preview.scope).to_string(),
        ),
        Err(_) => (false, "none".to_string()),
    };

    let mut ordered_paths: Vec<String> = vec![
        "CLAUDE.md".to_string(),
        "AGENTS.md".to_string(),
        ".cursorrules".to_string(),
        ".github/copilot-instructions.md".to_string(),
    ];

    let cursor_rules_dir = root.join(".cursor/rules");
    if cursor_rules_dir.is_dir() && ensure_within_repo(root, &cursor_rules_dir).is_ok() {
        let mut mdc_files = BTreeSet::new();
        if let Ok(entries) = fs::read_dir(&cursor_rules_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(s) = name.to_str() {
                    if s.ends_with(".mdc") && !s.starts_with('.') {
                        mdc_files.insert(format!(".cursor/rules/{s}"));
                    }
                }
            }
        }
        // Insert .cursor/rules/*.mdc right after AGENTS.md so Cursor rules sit together.
        let insert_at = 2;
        for (idx, rel) in mdc_files.into_iter().enumerate() {
            ordered_paths.insert(insert_at + idx, rel);
        }
    }

    let mut files = Vec::with_capacity(ordered_paths.len());
    for rel in ordered_paths {
        if let Ok(file) = read_rule_file(root, &rel) {
            files.push(file);
        }
    }

    Ok(RepoRulesSnapshot {
        repo_path: trimmed.to_string(),
        trusted,
        trust_scope,
        files,
    })
}

/// Atomically saves a repository rules file after verifying explicit repository
/// trust via [`repository_trust::require`].
pub fn save_repo_rule(
    repo_path: &str,
    rel_path: &str,
    content: &str,
) -> Result<RepoRuleFile, CommandError> {
    let trimmed = repo_path.trim();
    if trimmed.is_empty() {
        return Err(CommandError::plain("Repository path is required."));
    }
    let root = Path::new(trimmed);
    // Trust boundary: never write tracked repository files without explicit trust.
    repository_trust::require(root)?;

    let validated = validate_rule_rel_path(rel_path)?;
    if content.len() as u64 > MAX_RULE_FILE_BYTES {
        return Err(CommandError::plain(
            "Rules file content exceeds the 512 KiB limit.",
        ));
    }

    let full = root.join(&validated);
    ensure_within_repo(root, &full)?;

    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            CommandError::plain(format!(
                "Failed to create parent directory for '{validated}': {e}"
            ))
        })?;
        ensure_within_repo(root, parent)?;
    }

    devmap_query::write_atomic(&full, content.as_bytes()).map_err(|e| {
        CommandError::plain(format!("Failed to write '{validated}' atomically: {e}"))
    })?;

    read_rule_file(root, &validated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_allowed_rule_paths_and_rejects_traversal() {
        assert_eq!(validate_rule_rel_path("CLAUDE.md").unwrap(), "CLAUDE.md");
        assert_eq!(validate_rule_rel_path("AGENTS.md").unwrap(), "AGENTS.md");
        assert_eq!(
            validate_rule_rel_path(".cursor/rules/team-style.mdc").unwrap(),
            ".cursor/rules/team-style.mdc"
        );
        assert_eq!(
            validate_rule_rel_path(".github/copilot-instructions.md").unwrap(),
            ".github/copilot-instructions.md"
        );
        assert!(validate_rule_rel_path("../secret.md").is_err());
        assert!(validate_rule_rel_path(".cursor/rules/../../evil.mdc").is_err());
        assert!(validate_rule_rel_path("src/main.rs").is_err());
    }

    #[test]
    fn classifies_not_ours_mixed_and_devmap_managed() {
        assert_eq!(
            classify_ownership("CLAUDE.md", "# Team instructions\nUse bun.\n"),
            RuleOwnership::NotOurs
        );
        assert_eq!(
            classify_ownership(
                "AGENTS.md",
                "<!-- agent-navigation:start -->\nhi\n<!-- agent-navigation:end -->\nCustom\n"
            ),
            RuleOwnership::Mixed
        );
        assert_eq!(
            classify_ownership(
                ".cursor/rules/devmap.mdc",
                "---\ndescription: DevMap\n---\n"
            ),
            RuleOwnership::DevmapManaged
        );
    }

    #[test]
    fn list_repo_rules_reads_untrusted_repo_and_save_blocks_untrusted_write() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(repo.join("CLAUDE.md"), "# Hand written\n").unwrap();
        fs::create_dir_all(repo.join(".cursor/rules")).unwrap();
        fs::write(repo.join(".cursor/rules/style.mdc"), "Use tabs\n").unwrap();

        let snap = list_repo_rules(repo.to_str().unwrap()).unwrap();
        assert!(!snap.trusted);
        let claude = snap
            .files
            .iter()
            .find(|f| f.rel_path == "CLAUDE.md")
            .unwrap();
        assert!(claude.exists);
        assert_eq!(claude.ownership, RuleOwnership::NotOurs);
        assert_eq!(claude.content, "# Hand written\n");
        assert!(snap
            .files
            .iter()
            .any(|f| f.rel_path == ".cursor/rules/style.mdc" && f.exists));

        let err = save_repo_rule(repo.to_str().unwrap(), "CLAUDE.md", "# Updated\n")
            .expect_err("untrusted repo write must be blocked");
        assert!(
            err.to_string().contains(repository_trust::REQUIRED),
            "expected REPOSITORY_TRUST_REQUIRED, got: {err}"
        );
    }
}
