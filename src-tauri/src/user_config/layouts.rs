//! Declarative split-pane workspace layouts (`waylode-layout/1`).
//!
//! Layouts live in two places:
//! - User Tier-A layouts: `~/.config/waylode/layouts/*.json`
//! - Per-repository layouts: `<repo>/.gitpulse/layouts.json`
//!
//! # Security & Consent Guardrails
//! - **Pure structural layouts** (no leaf pane specifies `command` or `agent`)
//!   apply without extra consent prompts.
//! - **Executable layouts** (any leaf pane specifies `command` or `agent`) MUST:
//!   1. Require repository trust (`crate::repository_trust::require`) when loaded
//!      from a repository checkout.
//!   2. Match a byte-for-byte human consent record (and SHA-256 content digest)
//!      stored under `layout-approvals-v1` (strictly outside Tier-A live reload),
//!      matching `engine/worktree_hooks.rs`. Any single-byte change invalidates
//!      consent and forces re-approval.
//!   3. Pass every executable command/agent argv through the Manvi command gate
//!      (`crate::harness::guard_command`) and refuse `forbidden_argv_field`
//!      shell-escape patterns before spawning anything.

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Broadcast event emitted whenever layout files, approvals, or active split layouts change.
pub const EVENT_LAYOUT_CHANGED: &str = "waylode:layout-changed";

/// Canonical declarative layout schema identifier.
pub const LAYOUT_SCHEMA_V1: &str = "waylode-layout/1";

/// Legacy dual-accepted schema identifier during transition.
pub const LEGACY_LAYOUT_SCHEMA_V1: &str = "gitpulse-layout/1";

/// Approval storage subdirectory (Tier-B, never watched by Tier-A live reload).
pub const LAYOUT_APPROVAL_DIR: &str = "layout-approvals-v1";

/// Maximum depth of a split tree (prevents pathological recursion).
pub const MAX_LAYOUT_DEPTH: usize = 16;

/// Maximum leaf panes in a single layout document.
pub const MAX_LAYOUT_PANES: usize = 32;

/// Maximum layout file bytes read from disk.
pub const MAX_LAYOUT_FILE_BYTES: u64 = 256 * 1024;

/// Maximum length of a command string or argv token in a layout pane.
const MAX_COMMAND_CHARS: usize = 4096;

/// Split orientation for an internal layout node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutSplitDirection {
    Horizontal,
    Vertical,
}

/// Supported pane surface types in a declarative workspace layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaneKind {
    Terminal,
    Diff,
    Code,
    Agents,
    Kanban,
    Tasks,
    Browser,
}

/// Recursive split-tree node (`split` or `pane`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum LayoutNode {
    Split {
        direction: LayoutSplitDirection,
        /// Fractional split ratio for `first` (`0.1..=0.9`).
        ratio: f64,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
    Pane {
        id: String,
        kind: PaneKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        /// Optional command argv to execute in a terminal pane (requires consent + Manvi gate).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<Vec<String>>,
        /// Optional agent profile ID to launch (requires consent + Manvi gate).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        /// Optional plain environment variables for an executable pane.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env: Option<BTreeMap<String, String>>,
    },
}

/// Top-level `waylode-layout/1` document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutDocument {
    pub schema: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub root: LayoutNode,
}

/// One executable command extracted from a layout pane for consent review & Manvi gating.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutablePaneAction {
    pub pane_id: String,
    pub argv: Vec<String>,
    pub agent: Option<String>,
}

/// Result of evaluating whether a layout may be applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LayoutApplyVerdict {
    /// Pure structural layout (no command/agent execution) — applies directly.
    AllowedStructural,
    /// Executable layout whose exact bytes were human-approved AND passed Manvi gate.
    AllowedApproved {
        sha256: String,
        actions: Vec<ExecutablePaneAction>,
    },
    /// Executable layout blocked until human reviews and approves exact bytes.
    RequiresConsent {
        sha256: String,
        reason: String,
        actions: Vec<ExecutablePaneAction>,
    },
    /// Executable layout refused by the Manvi command gate or trust boundary.
    RefusedByGate { pane_id: String, reason: String },
}

/// Stored byte-for-byte human consent record (mirrors `worktree_hooks.rs`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct LayoutApprovalRecord {
    repository: String,
    file: String,
    sha256: String,
    content: String,
}

/// Preview payload shown to the human approver before recording consent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RepoLayoutPreview {
    pub file: String,
    pub sha256: String,
    pub content: String,
    pub layouts: Vec<LayoutDocument>,
    pub has_executable: bool,
    pub approved: bool,
}

/// One discovered user layout from `~/.config/waylode/layouts/*.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UserLayoutEntry {
    pub file: String,
    pub layout: LayoutDocument,
    pub has_executable: bool,
}

/// Combined discovery payload returned by `cmd_list_layouts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LayoutListResult {
    pub user_layouts: Vec<UserLayoutEntry>,
    pub repo_preview: Option<RepoLayoutPreview>,
}

/// Combined response returned by `cmd_apply_layout`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LayoutApplyResult {
    pub layout: LayoutDocument,
    pub verdict: LayoutApplyVerdict,
}

impl LayoutDocument {
    /// Returns true if ANY leaf pane specifies a `command` or `agent` to execute.
    pub fn has_executable_nodes(&self) -> bool {
        !self.executable_actions().is_empty()
    }

    /// Collects all executable leaf pane actions in deterministic pre-order traversal.
    pub fn executable_actions(&self) -> Vec<ExecutablePaneAction> {
        let mut out = Vec::new();
        collect_actions(&self.root, &mut out);
        out
    }

    /// Validates schema version, split ratios, tree depth, pane count, unique IDs,
    /// and argv safety invariants.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != LAYOUT_SCHEMA_V1 && self.schema != LEGACY_LAYOUT_SCHEMA_V1 {
            return Err(format!(
                "unsupported layout schema {:?} (expected {:?})",
                self.schema, LAYOUT_SCHEMA_V1
            ));
        }
        let trimmed_name = self.name.trim();
        if trimmed_name.is_empty() || trimmed_name.len() > 128 {
            return Err("layout name must be 1..=128 non-empty characters".into());
        }
        if trimmed_name.chars().any(char::is_control) {
            return Err("layout name must not contain control characters".into());
        }
        let mut seen_ids = HashSet::new();
        let mut pane_count = 0usize;
        validate_node(&self.root, 0, &mut seen_ids, &mut pane_count)?;
        if pane_count == 0 {
            return Err("layout must contain at least one pane".into());
        }
        Ok(())
    }
}

fn collect_actions(node: &LayoutNode, out: &mut Vec<ExecutablePaneAction>) {
    match node {
        LayoutNode::Split { first, second, .. } => {
            collect_actions(first, out);
            collect_actions(second, out);
        }
        LayoutNode::Pane {
            id, command, agent, ..
        } => {
            let argv = command.clone().unwrap_or_default();
            if !argv.is_empty() || agent.is_some() {
                out.push(ExecutablePaneAction {
                    pane_id: id.clone(),
                    argv,
                    agent: agent.clone(),
                });
            }
        }
    }
}

fn validate_node(
    node: &LayoutNode,
    depth: usize,
    seen_ids: &mut HashSet<String>,
    pane_count: &mut usize,
) -> Result<(), String> {
    if depth > MAX_LAYOUT_DEPTH {
        return Err(format!(
            "layout split tree exceeds maximum depth of {MAX_LAYOUT_DEPTH}"
        ));
    }
    match node {
        LayoutNode::Split {
            ratio,
            first,
            second,
            ..
        } => {
            if !ratio.is_finite() || !(0.1..=0.9).contains(ratio) {
                return Err(format!(
                    "split ratio {ratio} must be finite and within 0.1..=0.9"
                ));
            }
            validate_node(first, depth + 1, seen_ids, pane_count)?;
            validate_node(second, depth + 1, seen_ids, pane_count)?;
        }
        LayoutNode::Pane {
            id,
            title,
            cwd,
            command,
            agent,
            env,
            ..
        } => {
            *pane_count += 1;
            if *pane_count > MAX_LAYOUT_PANES {
                return Err(format!(
                    "layout exceeds maximum of {MAX_LAYOUT_PANES} panes"
                ));
            }
            let clean_id = id.trim();
            if clean_id.is_empty()
                || clean_id.len() > 64
                || !clean_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                return Err(format!(
                    "pane id {id:?} must be 1..=64 ASCII alphanumeric/[-_.] characters"
                ));
            }
            if !seen_ids.insert(clean_id.to_owned()) {
                return Err(format!("duplicate pane id {clean_id:?} in layout"));
            }
            if let Some(t) = title {
                if t.len() > 128 || t.chars().any(char::is_control) {
                    return Err(format!("pane {clean_id:?} title is invalid"));
                }
            }
            if let Some(c) = cwd {
                if c.chars().any(char::is_control) || c.contains('\0') {
                    return Err(format!("pane {clean_id:?} cwd contains control characters"));
                }
            }
            if let Some(argv) = command {
                if argv.is_empty() {
                    return Err(format!(
                        "pane {clean_id:?} command array must not be empty (omit command instead)"
                    ));
                }
                if argv.len() > 64 {
                    return Err(format!("pane {clean_id:?} command exceeds 64 argv tokens"));
                }
                for tok in argv {
                    if tok.is_empty()
                        || tok.chars().count() > MAX_COMMAND_CHARS
                        || tok.chars().any(|c| c.is_control() && c != '\t')
                    {
                        return Err(format!(
                            "forbidden_argv_field: pane {clean_id:?} contains invalid command token"
                        ));
                    }
                }
                let prog_base = Path::new(&argv[0])
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&argv[0])
                    .to_ascii_lowercase();
                if matches!(
                    prog_base.as_str(),
                    "sh" | "bash"
                        | "zsh"
                        | "dash"
                        | "fish"
                        | "cmd"
                        | "cmd.exe"
                        | "powershell"
                        | "pwsh"
                ) && argv.iter().skip(1).any(|a| {
                    matches!(
                        a.as_str(),
                        "-c" | "-lc" | "-ic" | "/c" | "-Command" | "-EncodedCommand"
                    )
                }) {
                    return Err(format!(
                        "forbidden_argv_field: pane {clean_id:?} must pass direct argv rather than shell wrapper `{prog_base} -c`"
                    ));
                }
            }
            if let Some(ag) = agent {
                let trimmed = ag.trim();
                if trimmed.is_empty()
                    || trimmed.len() > 64
                    || !trimmed
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                {
                    return Err(format!(
                        "pane {clean_id:?} agent profile id {ag:?} must be plain ASCII identifier"
                    ));
                }
            }
            if let Some(env_map) = env {
                if env_map.len() > 32 {
                    return Err(format!("pane {clean_id:?} env exceeds 32 entries"));
                }
                for (k, v) in env_map {
                    if k.is_empty()
                        || k.len() > 128
                        || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        || k.eq_ignore_ascii_case("LD_PRELOAD")
                        || k.eq_ignore_ascii_case("DYLD_INSERT_LIBRARIES")
                    {
                        return Err(format!(
                            "pane {clean_id:?} env key {k:?} is disallowed or invalid"
                        ));
                    }
                    if v.len() > 2048 || v.chars().any(char::is_control) {
                        return Err(format!("pane {clean_id:?} env value for {k:?} is invalid"));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Computes the hex-encoded SHA-256 digest of raw layout content.
pub fn content_sha256(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

/// Parses a single `waylode-layout/1` JSON document.
pub fn parse_layout_json(raw: &str) -> Result<LayoutDocument, String> {
    let doc: LayoutDocument =
        serde_json::from_str(raw).map_err(|e| format!("layout JSON parse error: {e}"))?;
    doc.validate()?;
    Ok(doc)
}

/// Parses `.gitpulse/layouts.json`, accepting either a single `LayoutDocument`,
/// a JSON array of layouts, or `{"layouts": [...]}`.
pub fn parse_repo_layouts_json(raw: &str) -> Result<Vec<LayoutDocument>, String> {
    let val: serde_json::Value = serde_json::from_str(raw)
        .map_err(|e| format!(".gitpulse/layouts.json parse error: {e}"))?;
    let docs: Vec<LayoutDocument> = if val.is_array() {
        serde_json::from_value(val).map_err(|e| format!("invalid layouts array: {e}"))?
    } else if let Some(arr) = val.get("layouts") {
        serde_json::from_value(arr.clone()).map_err(|e| format!("invalid `layouts` field: {e}"))?
    } else {
        vec![serde_json::from_value(val).map_err(|e| format!("invalid layout object: {e}"))?]
    };
    for doc in &docs {
        doc.validate()?;
    }
    Ok(docs)
}

/// Loads all valid user layouts from `<config_dir>/layouts/*.json`.
pub fn load_user_layouts(config_dir: &Path) -> Result<Vec<(String, LayoutDocument)>, String> {
    let dir = config_dir.join("layouts");
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| format!("cannot read layouts dir {}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for path in files {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("layout.json")
            .to_owned();
        let raw = super::read_regular_file_string(&path)?;
        let doc = parse_layout_json(&raw)?;
        out.push((name, doc));
    }
    Ok(out)
}

/// Reads `<repo_root>/.gitpulse/layouts.json` with symlink + size cap protection.
pub fn read_repo_layouts_file(
    repo_root: &Path,
) -> Result<Option<(String, Vec<LayoutDocument>)>, String> {
    let path = repo_root.join(".gitpulse").join("layouts.json");
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot stat .gitpulse/layouts.json: {e}")),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("refusing .gitpulse/layouts.json: not a regular file".into());
    }
    if meta.len() > MAX_LAYOUT_FILE_BYTES {
        return Err(format!(
            "refusing .gitpulse/layouts.json: exceeds {MAX_LAYOUT_FILE_BYTES} byte limit"
        ));
    }
    let raw = super::read_regular_file_string(&path)?;
    let docs = parse_repo_layouts_json(&raw)?;
    Ok(Some((raw, docs)))
}

fn approval_slot(store: &Path, repo_root: &Path) -> Result<(String, PathBuf), CommandError> {
    let repository = match crate::repository_trust::git_directories(repo_root) {
        Ok((_, common)) => common.to_string_lossy().into_owned(),
        Err(_) => repo_root
            .canonicalize()
            .unwrap_or_else(|_| repo_root.to_path_buf())
            .to_string_lossy()
            .into_owned(),
    };
    let name = format!(
        "{:016x}.json",
        crate::ledger::ids::fnv1a64(repository.as_bytes())
    );
    Ok((repository, store.join(name)))
}

/// Checks whether `raw_content` matches the exact byte-for-byte + SHA-256 human approval
/// recorded in `store` for `repo_root`.
pub fn is_repo_layout_approved(
    store: &Path,
    repo_root: &Path,
    raw_content: &str,
) -> Result<bool, CommandError> {
    let (repository, path) = approval_slot(store, repo_root)?;
    let Ok(text) = super::read_regular_file_string(&path) else {
        return Ok(false);
    };
    let Ok(rec) = serde_json::from_str::<LayoutApprovalRecord>(&text) else {
        return Ok(false);
    };
    let digest = content_sha256(raw_content);
    Ok(rec.repository == repository
        && rec.file == ".gitpulse/layouts.json"
        && rec.sha256 == digest
        && rec.content == raw_content)
}

/// Records byte-for-byte human consent for `<repo_root>/.gitpulse/layouts.json`.
///
/// Re-reads the file from disk and requires exact equality with `shown_content`
/// so a TOCTOU swap between preview and approval is refused.
pub fn approve_repo_layout_in(
    store: &Path,
    repo_root: &Path,
    shown_content: &str,
) -> Result<String, CommandError> {
    let Some((disk_content, _)) = read_repo_layouts_file(repo_root).map_err(CommandError::from)?
    else {
        return Err("repository has no .gitpulse/layouts.json to approve".into());
    };
    if disk_content != shown_content {
        return Err(
            "layouts.json changed after preview; review the updated content and approve again"
                .into(),
        );
    }
    let sha256 = content_sha256(&disk_content);
    let (repository, path) = approval_slot(store, repo_root)?;
    let record = LayoutApprovalRecord {
        repository,
        file: ".gitpulse/layouts.json".into(),
        sha256: sha256.clone(),
        content: disk_content,
    };
    let encoded = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
    super::write_private_atomic(&path, &encoded).map_err(CommandError::from)?;
    Ok(sha256)
}

/// Previews `.gitpulse/layouts.json` for a human approval dialog.
pub fn preview_repo_layouts_in(
    store: &Path,
    repo_root: &Path,
) -> Result<Option<RepoLayoutPreview>, CommandError> {
    let Some((raw, layouts)) = read_repo_layouts_file(repo_root).map_err(CommandError::from)?
    else {
        return Ok(None);
    };
    let has_executable = layouts.iter().any(LayoutDocument::has_executable_nodes);
    let approved = is_repo_layout_approved(store, repo_root, &raw)?;
    Ok(Some(RepoLayoutPreview {
        file: ".gitpulse/layouts.json".into(),
        sha256: content_sha256(&raw),
        content: raw,
        layouts,
        has_executable,
        approved,
    }))
}

/// Evaluates whether `doc` loaded from `raw_content` may be applied in `repo_root`,
/// using an explicit Manvi command-gate callback so unit tests can verify both
/// allow and deny paths hermetically.
pub fn evaluate_layout_apply_with_gate<F>(
    approval_store: &Path,
    repo_root: &Path,
    raw_content: &str,
    doc: &LayoutDocument,
    gate: F,
) -> Result<LayoutApplyVerdict, CommandError>
where
    F: Fn(&str, &[&str]) -> Result<(), String>,
{
    doc.validate().map_err(CommandError::from)?;
    let actions = doc.executable_actions();
    if actions.is_empty() {
        return Ok(LayoutApplyVerdict::AllowedStructural);
    }

    let sha256 = content_sha256(raw_content);
    if !is_repo_layout_approved(approval_store, repo_root, raw_content)? {
        return Ok(LayoutApplyVerdict::RequiresConsent {
            sha256,
            reason: "Executable layout panes require byte-for-byte human consent before running commands or agents."
                .into(),
            actions,
        });
    }

    let repo_str = repo_root.to_string_lossy();
    for action in &actions {
        if !action.argv.is_empty() {
            let refs: Vec<&str> = action.argv.iter().map(String::as_str).collect();
            if let Err(reason) = gate(&repo_str, &refs) {
                return Ok(LayoutApplyVerdict::RefusedByGate {
                    pane_id: action.pane_id.clone(),
                    reason,
                });
            }
        } else if let Some(agent_id) = &action.agent {
            let argv = [agent_id.as_str()];
            if let Err(reason) = gate(&repo_str, &argv) {
                return Ok(LayoutApplyVerdict::RefusedByGate {
                    pane_id: action.pane_id.clone(),
                    reason,
                });
            }
        }
    }

    Ok(LayoutApplyVerdict::AllowedApproved { sha256, actions })
}

/// Evaluates a user-owned layout from `~/.config/waylode/layouts/*.json`.
/// Structural layouts apply directly; executable user layouts still pass through
/// the Manvi command gate before spawning.
pub fn evaluate_user_layout_apply_with_gate<F>(
    repo_path: &str,
    raw_content: &str,
    doc: &LayoutDocument,
    gate: F,
) -> Result<LayoutApplyVerdict, CommandError>
where
    F: Fn(&str, &[&str]) -> Result<(), String>,
{
    doc.validate().map_err(CommandError::from)?;
    let actions = doc.executable_actions();
    if actions.is_empty() {
        return Ok(LayoutApplyVerdict::AllowedStructural);
    }
    let sha256 = content_sha256(raw_content);
    for action in &actions {
        if !action.argv.is_empty() {
            let refs: Vec<&str> = action.argv.iter().map(String::as_str).collect();
            if let Err(reason) = gate(repo_path, &refs) {
                return Ok(LayoutApplyVerdict::RefusedByGate {
                    pane_id: action.pane_id.clone(),
                    reason,
                });
            }
        } else if let Some(agent_id) = &action.agent {
            let argv = [agent_id.as_str()];
            if let Err(reason) = gate(repo_path, &argv) {
                return Ok(LayoutApplyVerdict::RefusedByGate {
                    pane_id: action.pane_id.clone(),
                    reason,
                });
            }
        }
    }
    Ok(LayoutApplyVerdict::AllowedApproved { sha256, actions })
}

/// Production entry point: enforces repository trust + byte-for-byte consent + Manvi gate.
pub fn evaluate_repo_layout_apply(
    approval_store: &Path,
    repo_root: &Path,
    raw_content: &str,
    doc: &LayoutDocument,
) -> Result<LayoutApplyVerdict, CommandError> {
    if doc.has_executable_nodes() {
        crate::repository_trust::require(repo_root)?;
    }
    evaluate_layout_apply_with_gate(approval_store, repo_root, raw_content, doc, |repo, argv| {
        crate::harness::guard_command(repo, argv).map(|_| ())
    })
}

/// Production entry point for user-owned layouts in `~/.config/waylode/layouts/*.json`.
pub fn evaluate_user_layout_apply(
    repo_path: &str,
    raw_content: &str,
    doc: &LayoutDocument,
) -> Result<LayoutApplyVerdict, CommandError> {
    evaluate_user_layout_apply_with_gate(repo_path, raw_content, doc, |repo, argv| {
        crate::harness::guard_command(repo, argv).map(|_| ())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const STRUCTURAL_JSON: &str = r#"{
        "schema": "waylode-layout/1",
        "name": "Dual Review",
        "description": "Diff on the left, live agent Kanban on the right",
        "root": {
            "type": "split",
            "direction": "horizontal",
            "ratio": 0.6,
            "first": { "type": "pane", "id": "diff-main", "kind": "diff", "title": "Diff" },
            "second": { "type": "pane", "id": "kanban-top", "kind": "kanban", "title": "Agents" }
        }
    }"#;

    const EXECUTABLE_JSON: &str = r#"{
        "schema": "waylode-layout/1",
        "name": "Agent Dev Split",
        "root": {
            "type": "split",
            "direction": "vertical",
            "ratio": 0.5,
            "first": { "type": "pane", "id": "agent-1", "kind": "terminal", "agent": "claude" },
            "second": { "type": "pane", "id": "tests", "kind": "terminal", "command": ["cargo", "test"] }
        }
    }"#;

    #[test]
    fn pure_structural_layout_applies_without_consent() {
        let dir = tempdir().unwrap();
        let store = dir.path().join(LAYOUT_APPROVAL_DIR);
        let doc = parse_layout_json(STRUCTURAL_JSON).expect("structural layout valid");
        assert!(!doc.has_executable_nodes());

        let verdict = evaluate_layout_apply_with_gate(
            &store,
            dir.path(),
            STRUCTURAL_JSON,
            &doc,
            |_repo, _argv| panic!("gate must not run for pure structural layouts"),
        )
        .unwrap();
        assert_eq!(verdict, LayoutApplyVerdict::AllowedStructural);
    }

    #[test]
    fn executable_layout_requires_byte_for_byte_consent_and_manvi_gate() {
        let dir = tempdir().unwrap();
        let store = dir.path().join(LAYOUT_APPROVAL_DIR);
        fs::create_dir_all(dir.path().join(".gitpulse")).unwrap();
        fs::write(dir.path().join(".gitpulse/layouts.json"), EXECUTABLE_JSON).unwrap();

        let doc = parse_layout_json(EXECUTABLE_JSON).expect("exec layout valid");
        assert!(doc.has_executable_nodes());

        // 1. Unapproved -> RequiresConsent
        let v1 =
            evaluate_layout_apply_with_gate(&store, dir.path(), EXECUTABLE_JSON, &doc, |_, _| {
                Ok(())
            })
            .unwrap();
        assert!(matches!(v1, LayoutApplyVerdict::RequiresConsent { .. }));

        // 2. TOCTOU mismatch rejected
        let err = approve_repo_layout_in(&store, dir.path(), "{}").unwrap_err();
        assert!(err.into_message().contains("changed after preview"));

        // 3. Exact consent recorded -> AllowedApproved when Manvi gate passes
        let sha = approve_repo_layout_in(&store, dir.path(), EXECUTABLE_JSON).unwrap();
        let v2 =
            evaluate_layout_apply_with_gate(&store, dir.path(), EXECUTABLE_JSON, &doc, |_, _| {
                Ok(())
            })
            .unwrap();
        assert!(matches!(v2, LayoutApplyVerdict::AllowedApproved { sha256, .. } if sha256 == sha));

        // 4. Manvi gate denial blocks even after human consent
        let v3 = evaluate_layout_apply_with_gate(
            &store,
            dir.path(),
            EXECUTABLE_JSON,
            &doc,
            |_, argv| {
                if argv.first() == Some(&"cargo") {
                    Err("policy refused by Manvi".into())
                } else {
                    Ok(())
                }
            },
        )
        .unwrap();
        assert!(matches!(
            v3,
            LayoutApplyVerdict::RefusedByGate { pane_id, .. } if pane_id == "tests"
        ));

        // 5. Single-byte modification invalidates consent
        let tampered = EXECUTABLE_JSON.replace("cargo", "cargo ");
        let v4 =
            evaluate_layout_apply_with_gate(&store, dir.path(), &tampered, &doc, |_, _| Ok(()))
                .unwrap();
        assert!(matches!(v4, LayoutApplyVerdict::RequiresConsent { .. }));
    }

    #[test]
    fn rejects_shell_wrapper_invalid_ratio_and_duplicate_ids() {
        let shell_wrap = r#"{
            "schema": "waylode-layout/1",
            "name": "Bad",
            "root": { "type": "pane", "id": "p1", "kind": "terminal", "command": ["sh", "-c", "rm -rf /"] }
        }"#;
        let err = parse_layout_json(shell_wrap).unwrap_err();
        assert!(err.contains("forbidden_argv_field"), "{err}");

        let bad_ratio = r#"{
            "schema": "waylode-layout/1",
            "name": "Bad",
            "root": {
                "type": "split", "direction": "horizontal", "ratio": 0.99,
                "first": { "type": "pane", "id": "a", "kind": "diff" },
                "second": { "type": "pane", "id": "b", "kind": "code" }
            }
        }"#;
        assert!(parse_layout_json(bad_ratio).is_err());

        let dup_id = r#"{
            "schema": "waylode-layout/1",
            "name": "Bad",
            "root": {
                "type": "split", "direction": "horizontal", "ratio": 0.5,
                "first": { "type": "pane", "id": "same", "kind": "diff" },
                "second": { "type": "pane", "id": "same", "kind": "code" }
            }
        }"#;
        assert!(parse_layout_json(dup_id).is_err());
    }
}
