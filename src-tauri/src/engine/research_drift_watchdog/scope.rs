// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic out-of-cone and out-of-lease scope-drift checker for Study 008.

use std::collections::BTreeSet;

/// Normalizes a repo-relative POSIX path, rejecting absolute paths, drive-qualified
/// paths, NUL bytes, and `..` traversal components.
pub fn normalize_rel_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("path must not be empty or contain NUL".into());
    }
    let slash = trimmed.replace('\\', "/");
    let bytes = slash.as_bytes();
    let drive_qualified = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if slash.starts_with('/') || drive_qualified {
        return Err(format!("path '{trimmed}' must be repo-relative"));
    }
    let mut parts = Vec::new();
    for seg in slash.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("path '{trimmed}' contains '..' traversal"));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err(format!("path '{trimmed}' resolved to empty"));
    }
    Ok(parts.join("/"))
}

/// Returns `true` if `normalized_path` falls inside `raw_scope` (exact file match
/// or directory prefix match on a `/` boundary).
pub fn path_within_scope(normalized_path: &str, raw_scope: &str) -> bool {
    let is_dir_hint = raw_scope.trim().ends_with('/');
    let Ok(scope) = normalize_rel_path(raw_scope) else {
        return false;
    };
    if normalized_path == scope {
        return true;
    }
    if is_dir_hint || !scope.contains('.') {
        let prefix_match = normalized_path
            .strip_prefix(&scope)
            .is_some_and(|rest| rest.starts_with('/'));
        if prefix_match {
            return true;
        }
    }
    // Even if a directory name contains a dot (e.g. `.github`), allow prefix match on `/`.
    normalized_path
        .strip_prefix(&scope)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Checks every touched file against declared `sparse_cone` and `lease_scopes`.
///
/// - If both `sparse_cone` and `lease_scopes` are empty, returns empty (unconstrained).
/// - If `sparse_cone` is non-empty, every touched file must match at least one cone entry.
/// - If `lease_scopes` is non-empty, every touched file must match at least one lease entry.
/// - Invalid/traversal paths touched under any constraint are always reported as out-of-scope.
pub fn find_out_of_scope_paths(
    touched_files: &[String],
    sparse_cone: &[String],
    lease_scopes: &[String],
) -> Vec<String> {
    if touched_files.is_empty() || (sparse_cone.is_empty() && lease_scopes.is_empty()) {
        return Vec::new();
    }

    let mut out = BTreeSet::new();
    for raw in touched_files {
        let Ok(norm) = normalize_rel_path(raw) else {
            out.insert(raw.trim().to_string());
            continue;
        };
        let in_cone =
            sparse_cone.is_empty() || sparse_cone.iter().any(|s| path_within_scope(&norm, s));
        let in_lease =
            lease_scopes.is_empty() || lease_scopes.iter().any(|s| path_within_scope(&norm, s));
        if !in_cone || !in_lease {
            out.insert(norm);
        }
    }
    out.into_iter().collect()
}
