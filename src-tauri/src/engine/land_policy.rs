//! Repository landing policy model and target-branch profile resolver.
//!
//! Resolves each target branch to one of three landing profiles:
//! - [`LandingPolicyProfile::Strict`]: Fail-closed scratch verification and
//!   semantic gates before advancing `refs/heads/<target>`. Default for
//!   protected and default branches, and when no policy file exists.
//! - [`LandingPolicyProfile::StagedGreen`]: Coalesced candidates publish to
//!   `refs/gitpulse/staging/<target>` via atomic CAS; a background promotion
//!   worker runs scratch verification and provenance checks and promotes both
//!   `refs/heads/<target>` and `refs/gitpulse/green/<target>` only on pass.
//! - [`LandingPolicyProfile::BreakGlassAllowed`]: Strict by default, allowing
//!   an explicitly reasoned, policy-audited emergency override that skips
//!   scratch verification without advancing `refs/gitpulse/green/<target>`.
//!
//! Missing or unreadable policy configuration always fails closed.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::engine::git_reader;
use crate::engine::worktree::check_branch_locked_in;
use crate::ipc_error::CommandError;

/// Relative path inside a repository checkout for the landing policy file.
pub const LAND_POLICY_REL_PATH: &str = ".gitpulse/land_policy.json";

/// Namespace prefix for ODB staging refs used by [`LandingPolicyProfile::StagedGreen`].
pub const STAGING_REF_PREFIX: &str = "refs/gitpulse/staging/";

/// Maximum size of `.gitpulse/land_policy.json` (64 KiB).
const MAX_POLICY_FILE_BYTES: u64 = 64 * 1024;

/// Maximum byte length of a full Git ref name.
const MAX_REF_NAME_BYTES: usize = 1024;

/// DWIM decoy prefixes rejected when validating a staging branch name.
const DWIM_DECOY_PREFIXES: &[&str] = &["refs/", "heads/refs/", "tags/refs/", "remotes/refs/"];

/// Built-in protected branch names that fail closed to `strict` when not
/// explicitly configured otherwise.
const BUILTIN_PROTECTED_BRANCHES: &[&str] = &["main", "master"];

/// Landing enforcement profile for a target branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LandingPolicyProfile {
    /// Fail-closed verification and semantic gates before CAS publication.
    #[default]
    Strict,
    /// Stage coalesced candidates to `refs/gitpulse/staging/<target>` and
    /// promote `refs/heads/<target>` + `refs/gitpulse/green/<target>` only
    /// after background verification passes.
    StagedGreen,
    /// Strict by default, with policy-audited emergency override when an
    /// explicit `break_glass_reason` is supplied.
    BreakGlassAllowed,
}

impl LandingPolicyProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::StagedGreen => "staged_green",
            Self::BreakGlassAllowed => "break_glass_allowed",
        }
    }
}

impl std::fmt::Display for LandingPolicyProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// On-disk JSON representation of `.gitpulse/land_policy.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingPolicyConfig {
    /// Fallback profile for non-protected, non-default branches. Defaults to
    /// [`LandingPolicyProfile::Strict`] when omitted.
    #[serde(default)]
    pub default_profile: Option<LandingPolicyProfile>,
    /// Additional branch names or `prefix/*` patterns treated as protected.
    #[serde(default)]
    pub protected_branches: Vec<String>,
    /// Per-branch profile overrides (exact branch name or `prefix/*` pattern).
    #[serde(default)]
    pub branches: HashMap<String, LandingPolicyProfile>,
}

/// Resolved landing policy for a specific `(repo, target_branch)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLandingPolicy {
    pub profile: LandingPolicyProfile,
    pub is_protected: bool,
    pub is_default_branch: bool,
    pub from_config: bool,
}

/// Validates `branch` and returns the canonical staging ref
/// `refs/gitpulse/staging/<branch>`.
pub fn validate_staging_branch(branch: &str) -> Result<String, CommandError> {
    let trimmed = branch.trim();
    if trimmed.is_empty() || trimmed != branch {
        return Err(format!("Invalid staging branch name: {branch:?}").into());
    }
    if trimmed.starts_with('-') || trimmed.starts_with('/') || trimmed.ends_with('/') {
        return Err(format!("Invalid staging branch name: {branch:?}").into());
    }
    if trimmed.contains("..")
        || trimmed.contains("//")
        || trimmed.contains("@{")
        || trimmed.contains('\\')
        || trimmed.ends_with(".lock")
        || trimmed.ends_with('.')
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || matches!(b, b'~' | b'^' | b':' | b'?' | b'*' | b'['))
    {
        return Err(format!("Invalid staging branch name: {branch:?}").into());
    }
    for prefix in DWIM_DECOY_PREFIXES {
        if trimmed.starts_with(prefix) {
            return Err(format!("Staging branch name must not start with {prefix:?}").into());
        }
    }
    if trimmed
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg.ends_with(".lock"))
    {
        return Err(format!("Invalid staging branch name: {branch:?}").into());
    }
    let full = format!("{STAGING_REF_PREFIX}{trimmed}");
    if full.len() > MAX_REF_NAME_BYTES {
        return Err(format!("Staging ref exceeds {MAX_REF_NAME_BYTES} bytes").into());
    }
    Ok(full)
}

/// Loads `.gitpulse/land_policy.json` from `repo` if present.
///
/// Returns `Ok(None)` when the file does not exist. Fails closed (`Err`) if the
/// file is a symlink/non-regular file, exceeds [`MAX_POLICY_FILE_BYTES`], cannot
/// be read, or contains invalid JSON.
pub fn load_landing_policy_config(
    repo: &Path,
) -> Result<Option<LandingPolicyConfig>, CommandError> {
    let path = repo.join(LAND_POLICY_REL_PATH);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!("Cannot inspect {LAND_POLICY_REL_PATH}: {err}").into());
        }
    };
    if !meta.file_type().is_file() {
        return Err(format!("Refusing {LAND_POLICY_REL_PATH}: not a regular file").into());
    }
    if meta.len() > MAX_POLICY_FILE_BYTES {
        return Err(format!(
            "Refusing {LAND_POLICY_REL_PATH}: {} bytes exceeds {MAX_POLICY_FILE_BYTES} byte limit",
            meta.len()
        )
        .into());
    }
    let raw = fs::read_to_string(&path)
        .map_err(|err| format!("Cannot read {LAND_POLICY_REL_PATH}: {err}"))?;
    let cfg: LandingPolicyConfig = serde_json::from_str(&raw)
        .map_err(|err| format!("Invalid {LAND_POLICY_REL_PATH}: {err}"))?;
    Ok(Some(cfg))
}

fn branch_matches_pattern(branch: &str, pattern: &str) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        branch.starts_with(prefix)
    } else {
        branch == pattern
    }
}

fn lookup_branch_profile(
    branches: &HashMap<String, LandingPolicyProfile>,
    target_branch: &str,
) -> Option<LandingPolicyProfile> {
    if let Some(&exact) = branches.get(target_branch) {
        return Some(exact);
    }
    // Longest matching prefix wildcard wins deterministically.
    branches
        .iter()
        .filter(|(pat, _)| pat.ends_with('*') && branch_matches_pattern(target_branch, pat))
        .max_by_key(|(pat, _)| pat.len())
        .map(|(_, &profile)| profile)
}

/// Resolves the effective landing policy for `target_branch` in `repo`.
///
/// Guardrails:
/// - Missing policy file always resolves to [`LandingPolicyProfile::Strict`].
/// - Default and protected branches always default to [`LandingPolicyProfile::Strict`],
///   ignoring `default_profile`. Explicit per-branch overrides on protected/default
///   branches may only select `strict` or `break_glass_allowed` (never `staged_green`).
/// - Non-protected branches use their explicit `branches` rule, else `default_profile`,
///   else `strict`.
pub fn resolve_landing_policy(
    repo: &Path,
    target_branch: &str,
) -> Result<ResolvedLandingPolicy, CommandError> {
    let config = load_landing_policy_config(repo)?;

    let detected_default = git_reader::compute_default_base(repo)
        .checked()
        .ok()
        .and_then(|d| d.base.map(|(name, _)| name));
    let is_default_branch = detected_default.as_deref() == Some(target_branch);

    let locked = check_branch_locked_in(repo, target_branch)
        .ok()
        .flatten()
        .is_some();
    let config_protected = config.as_ref().is_some_and(|cfg| {
        cfg.protected_branches
            .iter()
            .any(|pat| branch_matches_pattern(target_branch, pat))
    });
    let is_protected = is_default_branch
        || locked
        || BUILTIN_PROTECTED_BRANCHES.contains(&target_branch)
        || config_protected;

    let Some(cfg) = config else {
        return Ok(ResolvedLandingPolicy {
            profile: LandingPolicyProfile::Strict,
            is_protected,
            is_default_branch,
            from_config: false,
        });
    };

    let explicit = lookup_branch_profile(&cfg.branches, target_branch);
    let profile = if is_protected {
        match explicit {
            Some(LandingPolicyProfile::BreakGlassAllowed) => {
                LandingPolicyProfile::BreakGlassAllowed
            }
            Some(LandingPolicyProfile::StagedGreen) => {
                return Err(format!(
                    "Invalid {LAND_POLICY_REL_PATH}: protected or default branch {target_branch:?} cannot use staged_green"
                )
                .into());
            }
            Some(LandingPolicyProfile::Strict) | None => LandingPolicyProfile::Strict,
        }
    } else {
        explicit
            .or(cfg.default_profile)
            .unwrap_or(LandingPolicyProfile::Strict)
    };

    Ok(ResolvedLandingPolicy {
        profile,
        is_protected,
        is_default_branch,
        from_config: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_repo(default_branch: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", default_branch, "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        fs::write(repo.join("README.md"), "init\n").unwrap();
        crate::test_support::git_in(repo, &["add", "README.md"]);
        crate::test_support::git_in(repo, &["commit", "-m", "init"]);
        dir
    }

    #[test]
    fn missing_policy_file_fails_closed_to_strict() {
        let dir = init_repo("main");
        let main_policy = resolve_landing_policy(dir.path(), "main").expect("resolve main");
        assert_eq!(main_policy.profile, LandingPolicyProfile::Strict);
        assert!(main_policy.is_protected);
        assert!(main_policy.is_default_branch);
        assert!(!main_policy.from_config);

        let dev_policy = resolve_landing_policy(dir.path(), "integration").expect("resolve dev");
        assert_eq!(dev_policy.profile, LandingPolicyProfile::Strict);
        assert!(!dev_policy.is_protected);
        assert!(!dev_policy.from_config);
    }

    #[test]
    fn custom_policy_resolves_staged_green_and_keeps_protected_strict() {
        let dir = init_repo("main");
        fs::create_dir_all(dir.path().join(".gitpulse")).unwrap();
        fs::write(
            dir.path().join(LAND_POLICY_REL_PATH),
            r#"{
                "default_profile": "staged_green",
                "protected_branches": ["release/*"],
                "branches": {
                    "integration": "staged_green",
                    "hotfix/*": "break_glass_allowed"
                }
            }"#,
        )
        .unwrap();

        // Protected default branch ignores default_profile and stays strict.
        let main_pol = resolve_landing_policy(dir.path(), "main").expect("resolve main");
        assert_eq!(main_pol.profile, LandingPolicyProfile::Strict);
        assert!(main_pol.is_protected);
        assert!(main_pol.from_config);

        // Pattern-protected branch stays strict.
        let rel_pol = resolve_landing_policy(dir.path(), "release/1.0").expect("resolve release");
        assert_eq!(rel_pol.profile, LandingPolicyProfile::Strict);
        assert!(rel_pol.is_protected);

        // Non-protected integration branch resolves to staged_green.
        let int_pol = resolve_landing_policy(dir.path(), "integration").expect("resolve int");
        assert_eq!(int_pol.profile, LandingPolicyProfile::StagedGreen);
        assert!(!int_pol.is_protected);

        // Glob match resolves break_glass_allowed.
        let hf_pol = resolve_landing_policy(dir.path(), "hotfix/urgent").expect("resolve hotfix");
        assert_eq!(hf_pol.profile, LandingPolicyProfile::BreakGlassAllowed);
    }

    #[test]
    fn malformed_policy_file_fails_closed() {
        let dir = init_repo("main");
        fs::create_dir_all(dir.path().join(".gitpulse")).unwrap();
        fs::write(dir.path().join(LAND_POLICY_REL_PATH), "{ not valid json").unwrap();

        let err = resolve_landing_policy(dir.path(), "integration").unwrap_err();
        assert!(err.message().contains("Invalid .gitpulse/land_policy.json"));
    }

    #[test]
    fn protected_branch_rejects_staged_green_override() {
        let dir = init_repo("main");
        fs::create_dir_all(dir.path().join(".gitpulse")).unwrap();
        fs::write(
            dir.path().join(LAND_POLICY_REL_PATH),
            r#"{ "branches": { "main": "staged_green" } }"#,
        )
        .unwrap();

        let err = resolve_landing_policy(dir.path(), "main").unwrap_err();
        assert!(err.message().contains("cannot use staged_green"));
    }

    #[test]
    fn validate_staging_branch_accepts_clean_names_and_rejects_decoys() {
        assert_eq!(
            validate_staging_branch("integration").unwrap(),
            "refs/gitpulse/staging/integration"
        );
        assert_eq!(
            validate_staging_branch("team/integration").unwrap(),
            "refs/gitpulse/staging/team/integration"
        );
        for bad in [
            "",
            "refs/heads/main",
            "../escape",
            "a..b",
            "-flag",
            "foo.lock",
        ] {
            assert!(
                validate_staging_branch(bad).is_err(),
                "expected err for {bad:?}"
            );
        }
    }
}
