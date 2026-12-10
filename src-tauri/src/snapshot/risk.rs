//! What makes an incoming change risky, as one table.
//!
//! The rules are pure: they take the list of changed paths (with the modes and
//! facts a caller has already read from git) and the lines the change adds, and
//! name what deserves a human's eyes first. Nothing here runs git or touches the
//! disk, so a snapshot from a sync client is judged by the same rules as one
//! from a bundle file.
//!
//! A path rule fires on the file's own path, in any case and at any depth:
//! `Docs/claude.md` is `CLAUDE.md` on a case-insensitive filesystem, and a
//! nested `CLAUDE.md` is read by the agents that walk up from a subdirectory.

use crate::engine::git_cli::{is_git_metadata_component, is_gitmodules_component};
use serde::Serialize;
use std::ffi::OsStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskCategory {
    Hooks,
    AgentConfig,
    Ci,
    Build,
    FileMode,
    Submodule,
    Secrets,
}

/// One reason to look at one path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RiskFlag {
    pub path: String,
    pub rule: String,
    pub category: RiskCategory,
    pub severity: Severity,
    pub reason: String,
}

/// What changed in `package.json`'s `scripts`, which a caller reads from the
/// two blobs. Only meaningful for a file named `package.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptsChange {
    NotApplicable,
    Unchanged,
    Changed,
    /// One side could not be read or parsed; unknown is not unchanged.
    Unreadable,
}

/// One changed path, as `git diff --raw` reports it plus what the caller read.
#[derive(Clone, Debug)]
pub struct ChangedEntry {
    pub path: String,
    /// `A`, `M`, `D`, `T` (type change).
    pub status: char,
    pub old_mode: String,
    pub new_mode: String,
    /// The target text of a symlink at the new side; `None` when it is not a
    /// symlink, or when it is one and could not be read.
    pub symlink_target: Option<String>,
    pub scripts: ScriptsChange,
}

/// A line the change adds, for the content rules.
#[derive(Clone, Debug)]
pub struct AddedLine<'a> {
    pub path: &'a str,
    pub line: u32,
    pub text: &'a str,
}

enum Match {
    /// `/<dir>/` appears in the path: the directory, at any depth.
    Dir(&'static str),
    /// The final component is this name.
    Base(&'static str),
    /// The path ends with this, on a component boundary.
    Tail(&'static str),
}

struct PathRule {
    id: &'static str,
    category: RiskCategory,
    severity: Severity,
    reason: &'static str,
    when: Match,
}

impl PathRule {
    fn matches(&self, lower: &str) -> bool {
        let rooted = format!("/{lower}");
        match self.when {
            Match::Dir(dir) => rooted.contains(&format!("/{}/", dir.to_ascii_lowercase())),
            Match::Base(name) => rooted.ends_with(&format!("/{}", name.to_ascii_lowercase())),
            Match::Tail(tail) => rooted.ends_with(&format!("/{}", tail.to_ascii_lowercase())),
        }
    }
}

/// The path table. Within one category the first rule that matches a path is the
/// one reported, so the specific (and severe) rule goes ahead of the general one.
const PATH_RULES: &[PathRule] = &[
    PathRule {
        id: "hooks.githooks",
        category: RiskCategory::Hooks,
        severity: Severity::High,
        reason: "Hook scripts: git runs them when core.hooksPath points here",
        when: Match::Dir(".githooks"),
    },
    PathRule {
        id: "hooks.husky",
        category: RiskCategory::Hooks,
        severity: Severity::High,
        reason: "Husky hook scripts run on commit and push after install",
        when: Match::Dir(".husky"),
    },
    PathRule {
        id: "agent.claude_settings",
        category: RiskCategory::AgentConfig,
        severity: Severity::Critical,
        reason: "Claude Code settings can define hooks and permissions that run commands",
        when: Match::Tail(".claude/settings.json"),
    },
    PathRule {
        id: "agent.claude_settings_local",
        category: RiskCategory::AgentConfig,
        severity: Severity::Critical,
        reason: "Claude Code settings can define hooks and permissions that run commands",
        when: Match::Tail(".claude/settings.local.json"),
    },
    PathRule {
        id: "agent.claude_hooks",
        category: RiskCategory::AgentConfig,
        severity: Severity::Critical,
        reason: "Claude Code hook scripts run on agent events",
        when: Match::Dir(".claude/hooks"),
    },
    PathRule {
        id: "agent.claude_commands",
        category: RiskCategory::AgentConfig,
        severity: Severity::High,
        reason: "Claude Code slash commands steer the agent",
        when: Match::Dir(".claude/commands"),
    },
    PathRule {
        id: "agent.claude_dir",
        category: RiskCategory::AgentConfig,
        severity: Severity::High,
        reason: "Claude Code configuration",
        when: Match::Dir(".claude"),
    },
    PathRule {
        id: "agent.mcp_json",
        category: RiskCategory::AgentConfig,
        severity: Severity::Critical,
        reason: "MCP server definitions start programs when an agent opens the repository",
        when: Match::Base(".mcp.json"),
    },
    PathRule {
        id: "agent.claude_md",
        category: RiskCategory::AgentConfig,
        severity: Severity::High,
        reason: "Agent instructions: an agent reads and follows this file",
        when: Match::Base("CLAUDE.md"),
    },
    PathRule {
        id: "agent.agents_md",
        category: RiskCategory::AgentConfig,
        severity: Severity::High,
        reason: "Agent instructions: an agent reads and follows this file",
        when: Match::Base("AGENTS.md"),
    },
    PathRule {
        id: "agent.cursor_rules_dir",
        category: RiskCategory::AgentConfig,
        severity: Severity::High,
        reason: "Cursor rules steer the agent",
        when: Match::Dir(".cursor/rules"),
    },
    PathRule {
        id: "agent.cursorrules",
        category: RiskCategory::AgentConfig,
        severity: Severity::High,
        reason: "Cursor rules steer the agent",
        when: Match::Base(".cursorrules"),
    },
    PathRule {
        id: "agent.vscode_settings",
        category: RiskCategory::AgentConfig,
        severity: Severity::High,
        reason: "Editor settings can change which programs the workspace runs",
        when: Match::Tail(".vscode/settings.json"),
    },
    PathRule {
        id: "agent.devcouncil",
        category: RiskCategory::AgentConfig,
        severity: Severity::High,
        // Manvi keeps its grants and policy state under `.devcouncil/` too
        // (`harness-grants.json`), so this one directory covers both.
        reason:
            "DevCouncil and Manvi policy and grants decide what agents may do in this repository",
        when: Match::Dir(".devcouncil"),
    },
    PathRule {
        id: "ci.github_workflows",
        category: RiskCategory::Ci,
        severity: Severity::High,
        reason: "GitHub Actions workflow: runs with the repository's secrets",
        when: Match::Dir(".github/workflows"),
    },
    PathRule {
        id: "ci.gitlab",
        category: RiskCategory::Ci,
        severity: Severity::High,
        reason: "GitLab CI pipeline: runs with the project's secrets",
        when: Match::Base(".gitlab-ci.yml"),
    },
    PathRule {
        id: "build.build_rs",
        category: RiskCategory::Build,
        severity: Severity::High,
        reason: "A Cargo build script runs arbitrary code at build time",
        when: Match::Base("build.rs"),
    },
    PathRule {
        id: "build.makefile",
        category: RiskCategory::Build,
        severity: Severity::Medium,
        reason: "Makefile recipes run shell commands",
        when: Match::Base("Makefile"),
    },
];

fn flag(
    path: &str,
    rule: &str,
    category: RiskCategory,
    severity: Severity,
    reason: impl Into<String>,
) -> RiskFlag {
    RiskFlag {
        path: path.to_string(),
        rule: rule.to_string(),
        category,
        severity,
        reason: reason.into(),
    }
}

/// Whether a symlink at `link_path` (repository-relative) pointing at `target`
/// resolves outside the repository: an absolute target, or enough `..` to climb
/// out of the directory the link sits in.
pub fn symlink_escapes(link_path: &str, target: &str) -> bool {
    let bytes = target.as_bytes();
    if target.is_empty()
        || target.starts_with('/')
        || target.starts_with('\\')
        || bytes.get(1) == Some(&b':')
    {
        return true;
    }
    let mut depth = link_path.split('/').filter(|part| !part.is_empty()).count() as i64 - 1;
    for part in target.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            _ => depth += 1,
        }
    }
    false
}

fn is_git_metadata_path(path: &str) -> bool {
    path.split('/')
        .any(|part| is_git_metadata_component(OsStr::new(part)))
}

fn is_gitmodules_path(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| is_gitmodules_component(OsStr::new(name)))
}

/// Every flag one changed entry earns, most severe first.
fn flags_for_entry(entry: &ChangedEntry) -> Vec<RiskFlag> {
    let path = entry.path.as_str();
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    let mut flags = Vec::new();

    if is_git_metadata_path(path) {
        flags.push(flag(
            path,
            "hooks.git_dir",
            RiskCategory::Hooks,
            Severity::Critical,
            "Writes into a .git directory (hooks, config); a bundle cannot carry one, so this is hostile",
        ));
    }

    let mut seen: Vec<RiskCategory> = Vec::new();
    for rule in PATH_RULES {
        if !seen.contains(&rule.category) && rule.matches(&lower) {
            seen.push(rule.category);
            flags.push(flag(
                path,
                rule.id,
                rule.category,
                rule.severity,
                rule.reason,
            ));
        }
    }

    if lower.rsplit('/').next() == Some("package.json") {
        match entry.scripts {
            ScriptsChange::Changed => flags.push(flag(
                path,
                "build.package_scripts",
                RiskCategory::Build,
                Severity::High,
                "package.json scripts changed: lifecycle scripts run on install",
            )),
            ScriptsChange::Unreadable => flags.push(flag(
                path,
                "build.package_scripts_unreadable",
                RiskCategory::Build,
                Severity::High,
                "package.json could not be compared (unreadable or not JSON), so its scripts are unverified",
            )),
            ScriptsChange::Unchanged | ScriptsChange::NotApplicable => {}
        }
    }

    let new_mode = entry.new_mode.as_str();
    if new_mode == "120000" {
        match entry.symlink_target.as_deref() {
            Some(target) if symlink_escapes(path, target) => flags.push(flag(
                path,
                "mode.symlink_outside",
                RiskCategory::FileMode,
                Severity::Critical,
                format!("Symlink pointing outside the repository: {}", shown(target)),
            )),
            // Inside the repository, but through a `.git` component: the link
            // reaches the hooks and the config as a write into `.git` would.
            Some(target) if is_git_metadata_path(&target.replace('\\', "/")) => flags.push(flag(
                path,
                "mode.symlink_git_dir",
                RiskCategory::Hooks,
                Severity::Critical,
                format!("Symlink into a .git directory: {}", shown(target)),
            )),
            Some(target) => flags.push(flag(
                path,
                "mode.symlink",
                RiskCategory::FileMode,
                Severity::Medium,
                format!("Symlink to {}", shown(target)),
            )),
            None => flags.push(flag(
                path,
                "mode.symlink_unreadable",
                RiskCategory::FileMode,
                Severity::Critical,
                "Symlink whose target could not be read",
            )),
        }
    }
    if new_mode == "100755" && entry.old_mode != "100755" && entry.status != 'D' {
        flags.push(flag(
            path,
            "mode.executable",
            RiskCategory::FileMode,
            Severity::High,
            "Newly executable file",
        ));
    }
    if new_mode == "160000" || entry.old_mode == "160000" {
        flags.push(flag(
            path,
            "submodule.change",
            RiskCategory::Submodule,
            Severity::High,
            "Submodule added, changed or removed: points the repository at other code",
        ));
    }
    if is_gitmodules_path(path) {
        flags.push(flag(
            path,
            "submodule.gitmodules",
            RiskCategory::Submodule,
            Severity::High,
            ".gitmodules changed: submodule URLs decide what gets fetched",
        ));
    }

    flags.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.rule.cmp(&b.rule)));
    flags
}

/// A target shown in a reason: bounded and free of control characters, so an
/// adversarial link name cannot reshape the line it is printed in.
fn shown(text: &str) -> String {
    text.chars()
        .take(200)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Flags every added line that sets `core.hooksPath`, once per file.
fn hooks_path_flags(added: &[AddedLine<'_>]) -> Vec<RiskFlag> {
    let mut flags: Vec<RiskFlag> = Vec::new();
    for line in added {
        if line.text.to_ascii_lowercase().contains("hookspath")
            && !flags.iter().any(|f| f.path == line.path)
        {
            flags.push(flag(
                line.path,
                "hooks.hooks_path",
                RiskCategory::Hooks,
                Severity::High,
                format!("Line {} sets or mentions core.hooksPath", line.line),
            ));
        }
    }
    flags
}

/// All flags for a change, most severe first, then by path.
pub fn assess(entries: &[ChangedEntry], added: &[AddedLine<'_>]) -> Vec<RiskFlag> {
    let mut flags: Vec<RiskFlag> = entries.iter().flat_map(flags_for_entry).collect();
    flags.extend(hooks_path_flags(added));
    flags.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then(a.path.cmp(&b.path))
            .then(a.rule.cmp(&b.rule))
    });
    flags
}

/// One credential-shaped value found in an added line. Only the redacted form
/// is ever kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SecretFinding {
    pub path: String,
    pub line: u32,
    pub kind: String,
    pub redacted: String,
}

/// The result of the secret scan, in three states that cannot be confused: a
/// scan that did not run, or did not finish, is never reported as clean.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SecretScan {
    /// Every added line was read.
    Scanned { findings: Vec<SecretFinding> },
    /// Part of the change was not read; `findings` covers only what was.
    Partial {
        reason: String,
        findings: Vec<SecretFinding>,
    },
    /// Nothing was scanned.
    NotScanned { reason: String },
}

/// Scans the added lines with the credential table the ledger redacts by
/// (`dc_redact`), so this agrees with the rest of GitPulse about what a secret
/// looks like. `incomplete` carries why the lines handed in are only part of the
/// change (a cut-off diff, binary files), which makes the result `Partial`.
pub fn scan_secrets(added: &[AddedLine<'_>], incomplete: Option<String>) -> SecretScan {
    let findings: Vec<SecretFinding> = added
        .iter()
        .filter_map(|line| {
            dc_redact::find_secret(line.text).map(|found| SecretFinding {
                path: line.path.to_string(),
                line: line.line,
                kind: found.name.to_string(),
                redacted: found.redacted,
            })
        })
        .collect();
    match incomplete {
        Some(reason) => SecretScan::Partial { reason, findings },
        None => SecretScan::Scanned { findings },
    }
}

/// The flags a secret scan contributes to the risk list: one per finding, and one
/// whenever the scan was not complete, so an unscanned change cannot read as clean.
pub fn secret_flags(scan: &SecretScan) -> Vec<RiskFlag> {
    let finding_flags = |findings: &[SecretFinding]| -> Vec<RiskFlag> {
        findings
            .iter()
            .map(|f| {
                flag(
                    &f.path,
                    "secrets.credential",
                    RiskCategory::Secrets,
                    Severity::Critical,
                    format!("Line {} looks like a {}: {}", f.line, f.kind, f.redacted),
                )
            })
            .collect()
    };
    match scan {
        SecretScan::Scanned { findings } => finding_flags(findings),
        SecretScan::Partial { reason, findings } => {
            let mut flags = finding_flags(findings);
            flags.push(flag(
                "(whole change)",
                "secrets.partial",
                RiskCategory::Secrets,
                Severity::Medium,
                format!("Secret scan incomplete: {reason}"),
            ));
            flags
        }
        SecretScan::NotScanned { reason } => vec![flag(
            "(whole change)",
            "secrets.not_scanned",
            RiskCategory::Secrets,
            Severity::Medium,
            format!("Not scanned for secrets: {reason}"),
        )],
    }
}
