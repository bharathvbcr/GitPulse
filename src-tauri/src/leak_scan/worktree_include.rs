//! Secret-copy scanner for `.worktreeinclude` across git worktrees.
//!
//! `.worktreeinclude` tells worktree provisioning which gitignored files to
//! reflink/copy into every new worktree. Listing credential-bearing files
//! (`.env*`, `*.key`, `*.pem`, cloud/package credentials) causes secrets to be
//! replicated across every worktree directory on disk. This scanner flags
//! risky `.worktreeinclude` patterns and scans matched files on disk using
//! `dc_redact::find_secret` (reporting only rule, path, and line — never the
//! secret value).

use super::{Hit, Tally};
use crate::engine::git_cli::git;
use serde::Serialize;
use std::path::{Component, Path};

pub const WORKTREE_INCLUDE_FILE: &str = ".worktreeinclude";
const MAX_INCLUDE_FILE_BYTES: u64 = 1 << 20;
const MAX_MATCHED_FILES_PER_PATTERN: usize = 64;
const MAX_SCANNED_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretCopyCategory {
    EnvFile,
    PrivateKey,
    Certificate,
    CredentialFile,
    DetectedSecret,
}

impl SecretCopyCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::EnvFile => "dotenv file",
            Self::PrivateKey => "private key file",
            Self::Certificate => "certificate / PEM bundle",
            Self::CredentialFile => "credential / secret config",
            Self::DetectedSecret => "file containing detected secret",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorktreeIncludeWarning {
    pub pattern: String,
    pub line: u32,
    pub category: SecretCopyCategory,
    pub matched_paths: Vec<String>,
    pub secret_hits: Vec<Hit>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorktreeIncludeScan {
    pub present: bool,
    pub warnings: Vec<WorktreeIncludeWarning>,
    pub unreadable_reason: Option<String>,
}

/// Contents of `.worktreeinclude` paired with its secret-copy scan report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorktreeIncludeFile {
    pub content: String,
    pub scan: WorktreeIncludeScan,
}

impl WorktreeIncludeScan {
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty() || self.unreadable_reason.is_some()
    }
}

fn is_safe_template_filename(lower_name: &str) -> bool {
    matches!(
        lower_name,
        ".env.example"
            | ".env.sample"
            | ".env.template"
            | ".env.dist"
            | "env.example"
            | "env.sample"
    ) || lower_name.ends_with(".example")
        || lower_name.ends_with(".sample")
        || lower_name.ends_with(".template")
}

/// Classifies one `.worktreeinclude` rule line into a secret-copy warning
/// category if it risks copying `.env*`, `.key`, `.pem`, or credential files
/// across worktrees. Blank lines, `#` comments, and `!` negations return `None`.
pub fn classify_worktreeinclude_pattern(raw_line: &str) -> Option<SecretCopyCategory> {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
        return None;
    }
    let normalized = trimmed
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    let basename = normalized.rsplit('/').next().unwrap_or(&normalized);
    if is_safe_template_filename(basename) && !basename.contains('*') && !basename.contains('?') {
        return None;
    }

    if basename == ".env"
        || basename.starts_with(".env.")
        || basename.starts_with(".env*")
        || basename.ends_with(".env")
        || normalized.contains("/.env")
    {
        return Some(SecretCopyCategory::EnvFile);
    }

    if basename.ends_with(".key")
        || basename.ends_with(".ppk")
        || basename.ends_with(".p12")
        || basename.ends_with(".pfx")
        || basename.ends_with(".jks")
        || basename.ends_with(".keystore")
        || basename.starts_with("id_rsa")
        || basename.starts_with("id_ed25519")
        || basename.starts_with("id_ecdsa")
        || basename.starts_with("id_dsa")
        || normalized.starts_with(".ssh/")
        || normalized == ".ssh"
        || normalized.starts_with(".gnupg/")
        || normalized == ".gnupg"
    {
        return Some(SecretCopyCategory::PrivateKey);
    }

    if basename.ends_with(".pem") || basename.ends_with(".p8") || basename.ends_with(".pkcs8") {
        return Some(SecretCopyCategory::Certificate);
    }

    if basename.contains("credential")
        || basename.contains("secret")
        || basename.starts_with("service-account")
        || basename.contains("kubeconfig")
        || matches!(
            basename,
            ".npmrc" | ".pypirc" | ".netrc" | ".dockercfg" | "htpasswd" | ".htpasswd"
        )
        || normalized.ends_with("docker/config.json")
        || normalized.starts_with(".aws/")
        || normalized == ".aws"
        || basename.ends_with(".tfvars")
        || basename.starts_with("terraform.tfstate")
    {
        return Some(SecretCopyCategory::CredentialFile);
    }

    None
}

fn is_safe_rel(path: &str) -> bool {
    !path.is_empty()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

fn matched_ignored_files_for_include(repo_root: &Path) -> Vec<String> {
    let include = repo_root.join(WORKTREE_INCLUDE_FILE);
    let Some(include_str) = include.to_str() else {
        return Vec::new();
    };
    let exclude_from = format!(
        "--exclude-from={}",
        crate::engine::process::plain_path_text(include_str)
    );
    let Ok(out) = git(
        repo_root,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            exclude_from.as_str(),
        ],
    ) else {
        return Vec::new();
    };
    out.split(|b| *b == 0)
        .filter(|e| !e.is_empty())
        .filter_map(|e| std::str::from_utf8(e).ok().map(str::to_owned))
        .filter(|p| is_safe_rel(p))
        .take(MAX_MATCHED_FILES_PER_PATTERN)
        .collect()
}

fn scan_file_for_secrets(repo_root: &Path, rel: &str, hits: &mut Vec<Hit>) {
    let full = repo_root.join(rel);
    let Ok(meta) = std::fs::symlink_metadata(&full) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return;
    }
    if meta.len() > MAX_SCANNED_FILE_BYTES {
        return;
    }
    let Ok(bytes) = std::fs::read(&full) else {
        return;
    };
    let mut tally = Tally::default();
    tally.scan_blob(rel, &bytes);
    hits.extend(tally.hits);
}

fn pattern_matches_rel_path(pattern: &str, rel_path: &str) -> bool {
    let norm_pat = pattern
        .trim()
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/');
    let norm_rel = rel_path.trim_start_matches("./").trim_start_matches('/');
    if norm_pat.is_empty() || norm_rel.is_empty() {
        return false;
    }
    let base = norm_rel.rsplit('/').next().unwrap_or(norm_rel);
    if !norm_pat.contains('/') {
        simple_glob_match(norm_pat, base) || simple_glob_match(norm_pat, norm_rel)
    } else {
        simple_glob_match(norm_pat.trim_start_matches("**/"), norm_rel)
    }
}

fn simple_glob_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Scans `<repo_root>/.worktreeinclude` and any matched gitignored files on
/// disk, flagging rules that copy `.env*`, `.key`, `.pem`, or credential files
/// across worktrees.
pub fn scan_worktree_include(repo_root: &Path) -> WorktreeIncludeScan {
    let include_path = repo_root.join(WORKTREE_INCLUDE_FILE);
    let meta = match std::fs::symlink_metadata(&include_path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return WorktreeIncludeScan::default();
        }
        Err(e) => {
            return WorktreeIncludeScan {
                present: true,
                warnings: Vec::new(),
                unreadable_reason: Some(format!("could not inspect {WORKTREE_INCLUDE_FILE}: {e}")),
            };
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return WorktreeIncludeScan {
            present: true,
            warnings: Vec::new(),
            unreadable_reason: Some(format!(
                "{WORKTREE_INCLUDE_FILE} is a symlink or non-regular file and was not followed"
            )),
        };
    }
    if meta.len() > MAX_INCLUDE_FILE_BYTES {
        return WorktreeIncludeScan {
            present: true,
            warnings: Vec::new(),
            unreadable_reason: Some(format!(
                "{WORKTREE_INCLUDE_FILE} exceeds {MAX_INCLUDE_FILE_BYTES} bytes"
            )),
        };
    }
    let content = match std::fs::read_to_string(&include_path) {
        Ok(s) => s,
        Err(e) => {
            return WorktreeIncludeScan {
                present: true,
                warnings: Vec::new(),
                unreadable_reason: Some(format!("could not read {WORKTREE_INCLUDE_FILE}: {e}")),
            };
        }
    };

    let matched_files = matched_ignored_files_for_include(repo_root);
    let mut warnings = Vec::new();
    let mut covered_files = std::collections::HashSet::new();

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let trimmed = raw_line.trim();
        let Some(pattern_category) = classify_worktreeinclude_pattern(trimmed) else {
            continue;
        };
        let matching_on_disk: Vec<String> = matched_files
            .iter()
            .filter(|rel| pattern_matches_rel_path(trimmed, rel))
            .cloned()
            .collect();
        let mut secret_hits = Vec::new();
        for rel in &matching_on_disk {
            covered_files.insert(rel.clone());
            scan_file_for_secrets(repo_root, rel, &mut secret_hits);
        }
        let category = if !secret_hits.is_empty() {
            SecretCopyCategory::DetectedSecret
        } else {
            pattern_category
        };
        let message = format!(
            "{WORKTREE_INCLUDE_FILE}:{line_no} copies {} (`{trimmed}`) across every new worktree{}",
            category.label(),
            if secret_hits.is_empty() {
                String::new()
            } else {
                format!(" ({} detected secret hit(s))", secret_hits.len())
            }
        );
        warnings.push(WorktreeIncludeWarning {
            pattern: trimmed.to_owned(),
            line: line_no,
            category,
            matched_paths: matching_on_disk,
            secret_hits,
            message,
        });
    }

    // Also inspect any matched gitignored files on disk whose pattern wasn't
    // filename-flagged (e.g. `local-dev.json`) for embedded dc-redact secrets.
    for rel in matched_files {
        if covered_files.contains(&rel) {
            continue;
        }
        let mut secret_hits = Vec::new();
        scan_file_for_secrets(repo_root, &rel, &mut secret_hits);
        if !secret_hits.is_empty() {
            let line_no = content
                .lines()
                .enumerate()
                .find(|(_, l)| {
                    !l.trim().is_empty()
                        && !l.trim().starts_with('#')
                        && !l.trim().starts_with('!')
                        && pattern_matches_rel_path(l, &rel)
                })
                .and_then(|(i, _)| u32::try_from(i + 1).ok())
                .unwrap_or(1);
            let message = format!(
                "{WORKTREE_INCLUDE_FILE} copies `{rel}` across worktrees and it contains {} detected secret(s)",
                secret_hits.len()
            );
            warnings.push(WorktreeIncludeWarning {
                pattern: rel.clone(),
                line: line_no,
                category: SecretCopyCategory::DetectedSecret,
                matched_paths: vec![rel],
                secret_hits,
                message,
            });
        }
    }

    WorktreeIncludeScan {
        present: true,
        warnings,
        unreadable_reason: None,
    }
}

/// Reads `<repo_root>/.worktreeinclude` (returning empty string if absent)
/// alongside its secret-copy scan report.
pub fn read_worktree_include_file(
    repo_root: &Path,
) -> Result<WorktreeIncludeFile, crate::ipc_error::CommandError> {
    let include_path = repo_root.join(WORKTREE_INCLUDE_FILE);
    let content = match std::fs::symlink_metadata(&include_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(format!(
                    "{WORKTREE_INCLUDE_FILE} is a symlink or non-regular file and was not followed"
                )
                .into());
            }
            if meta.len() > MAX_INCLUDE_FILE_BYTES {
                return Err(format!(
                    "{WORKTREE_INCLUDE_FILE} exceeds {MAX_INCLUDE_FILE_BYTES} bytes"
                )
                .into());
            }
            std::fs::read_to_string(&include_path)
                .map_err(|e| format!("Could not read {WORKTREE_INCLUDE_FILE}: {e}"))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("Could not inspect {WORKTREE_INCLUDE_FILE}: {e}").into()),
    };
    let scan = scan_worktree_include(repo_root);
    Ok(WorktreeIncludeFile { content, scan })
}

/// Writes `<repo_root>/.worktreeinclude` atomically (after checking repository
/// trust, symlink safety, and size cap) and returns the saved content alongside
/// a fresh `scan_worktree_include` secret-copy warning report.
pub fn save_worktree_include_file(
    repo_root: &Path,
    content: &str,
) -> Result<WorktreeIncludeFile, crate::ipc_error::CommandError> {
    crate::repository_trust::require(repo_root)?;
    if (content.len() as u64) > MAX_INCLUDE_FILE_BYTES {
        return Err(
            format!("{WORKTREE_INCLUDE_FILE} exceeds {MAX_INCLUDE_FILE_BYTES} bytes").into(),
        );
    }
    let include_path = repo_root.join(WORKTREE_INCLUDE_FILE);
    if let Ok(meta) = std::fs::symlink_metadata(&include_path) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(format!(
                "Refusing {WORKTREE_INCLUDE_FILE}: it is a symlink or non-regular file"
            )
            .into());
        }
    }
    let staged = repo_root.join(".worktreeinclude.tmp");
    std::fs::write(&staged, content)
        .map_err(|e| format!("Could not write {WORKTREE_INCLUDE_FILE}: {e}"))?;
    std::fs::rename(&staged, &include_path)
        .map_err(|e| format!("Could not commit {WORKTREE_INCLUDE_FILE}: {e}"))?;
    let scan = scan_worktree_include(repo_root);
    Ok(WorktreeIncludeFile {
        content: content.to_string(),
        scan,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::leak_scan::tests::{aws_key_id, github_pat};
    use crate::test_support::{git_in, git_repo, write};

    #[test]
    fn absent_and_safe_worktreeinclude_produce_no_warnings() {
        let dir = git_repo();
        let missing = scan_worktree_include(dir.path());
        assert!(!missing.present);
        assert!(!missing.has_warnings());

        write(
            dir.path(),
            WORKTREE_INCLUDE_FILE,
            "# Safe templates only\n.env.example\n.env.sample\n!.env.local\ndocs/local.md\n",
        );
        let safe = scan_worktree_include(dir.path());
        assert!(safe.present);
        assert!(!safe.has_warnings(), "{:?}", safe.warnings);
    }

    #[test]
    fn flags_env_key_pem_and_credential_patterns_with_exact_categories() {
        let dir = git_repo();
        write(
            dir.path(),
            WORKTREE_INCLUDE_FILE,
            ".env\n.env.*\ncerts/*.pem\nkeys/*.key\nconfig/credentials.json\n.npmrc\nid_ed25519\n",
        );
        let scan = scan_worktree_include(dir.path());
        assert!(scan.present);
        assert!(scan.has_warnings());
        assert_eq!(scan.warnings.len(), 7, "{:?}", scan.warnings);
        assert_eq!(scan.warnings[0].category, SecretCopyCategory::EnvFile);
        assert_eq!(scan.warnings[0].line, 1);
        assert_eq!(scan.warnings[1].category, SecretCopyCategory::EnvFile);
        assert_eq!(scan.warnings[2].category, SecretCopyCategory::Certificate);
        assert_eq!(scan.warnings[3].category, SecretCopyCategory::PrivateKey);
        assert_eq!(
            scan.warnings[4].category,
            SecretCopyCategory::CredentialFile
        );
        assert_eq!(
            scan.warnings[5].category,
            SecretCopyCategory::CredentialFile
        );
        assert_eq!(scan.warnings[6].category, SecretCopyCategory::PrivateKey);
    }

    #[test]
    fn flags_innocuous_matched_file_containing_secret_without_leaking_value() {
        let dir = git_repo();
        let token = github_pat();
        let aws = aws_key_id();
        write(dir.path(), ".gitignore", "local-dev.json\n.env.local\n");
        write(
            dir.path(),
            WORKTREE_INCLUDE_FILE,
            "local-dev.json\n.env.local\n",
        );
        write(
            dir.path(),
            "local-dev.json",
            &format!("{{\"token\":\"{token}\"}}\n"),
        );
        write(
            dir.path(),
            ".env.local",
            &format!("AWS_ACCESS_KEY_ID={aws}\n"),
        );
        git_in(dir.path(), &["add", ".gitignore", WORKTREE_INCLUDE_FILE]);

        let scan = scan_worktree_include(dir.path());
        assert_eq!(scan.warnings.len(), 2, "{:?}", scan.warnings);
        assert!(scan
            .warnings
            .iter()
            .all(|w| w.category == SecretCopyCategory::DetectedSecret));
        let json = serde_json::to_string(&scan).unwrap();
        assert!(!json.contains(&token), "secret leaked in report: {json}");
        assert!(!json.contains(&aws), "secret leaked in report: {json}");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_worktreeinclude_is_refused_fail_closed() {
        let dir = git_repo();
        let outside = dir.path().join("outside.txt");
        std::fs::write(&outside, ".env\n").unwrap();
        std::os::unix::fs::symlink(&outside, dir.path().join(WORKTREE_INCLUDE_FILE)).unwrap();

        let scan = scan_worktree_include(dir.path());
        assert!(scan.present);
        assert!(scan.has_warnings());
        assert!(scan
            .unreadable_reason
            .as_deref()
            .is_some_and(|r| r.contains("symlink")));
    }
}
