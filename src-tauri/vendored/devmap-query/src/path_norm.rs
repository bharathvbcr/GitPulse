//! Shared repository-relative path normalization for query surfaces.
//!
//! Editor hosts and coding agents pass paths in several spellings — `./src/a.rs`,
//! `src//./a.rs`, `src\a.rs`, `/repo/src/a.rs`, or a symlinked/canonicalized
//! alias of `/repo/src/a.rs` — while the store keys files by canonical
//! repository-relative forward-slash paths (`src/a.rs`).
//!
//! Normalizing once at query entry keeps `query_match::path_matches` free of
//! per-edge heap allocations while ensuring `preview`, `dependencies`,
//! `impact`, `neighbors`, `trace`, `affected_tests`, `skeleton`, `clones`, and
//! `SymbolScope` agree on every path spelling.

use std::path::{Component, Path, PathBuf};

/// `X:/...` or `X:` — a Windows drive-letter prefix after separator folding.
pub fn is_drive_prefixed(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/')
}

/// True for a Windows drive-relative path like `C:foo/bar` (drive letter + colon
/// without a following slash).
pub fn is_drive_relative(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() > 2 && bytes[2] != b'/')
}

/// True when a lexically normalized path is rooted or absolute on POSIX or
/// Windows (including drive-relative spellings like `C:foo`, which are never
/// repository-relative).
pub fn is_rooted_or_absolute(normalized: &str) -> bool {
    normalized.starts_with('/') || is_drive_prefixed(normalized) || is_drive_relative(normalized)
}

/// Strip a Windows verbatim prefix (`//?/C:/...` -> `C:/...`) after separator
/// folding.
pub fn without_verbatim(path: &str) -> &str {
    match path.strip_prefix("//?/") {
        Some(rest) if is_drive_prefixed(rest) => rest,
        _ => path,
    }
}

/// True when a lexically normalized path contains a `..` parent traversal
/// segment.
pub fn has_parent_dir(normalized: &str) -> bool {
    let body = strip_root_prefix(normalized).1;
    body.split('/').any(|seg| seg == "..")
}

/// Split a separator-folded, verbatim-stripped path into `(root_prefix, rest)`.
fn strip_root_prefix(folded: &str) -> (&str, &str) {
    if is_drive_prefixed(folded) {
        if folded.len() >= 3 {
            (&folded[..3], &folded[3..])
        } else {
            (folded, "")
        }
    } else if is_drive_relative(folded) {
        (&folded[..2], &folded[2..])
    } else if let Some(rest) = folded.strip_prefix('/') {
        ("/", rest)
    } else {
        ("", folded)
    }
}

/// Lexically normalize a path:
/// - trim leading/trailing whitespace
/// - convert `\` to `/`
/// - strip `//?/` Windows verbatim prefix when followed by a drive letter
/// - collapse redundant `/` and `.` segments
/// - strip leading `./` (preserving dot-directories like `.github`)
/// - strip trailing `/` (preserving bare `/` and `X:/`)
/// - preserve `..` segments untouched so containment/scope validators reject them
pub fn normalize_lexical_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let folded = trimmed.replace('\\', "/");
    let plain = without_verbatim(&folded);
    let (prefix, rest) = strip_root_prefix(plain);

    let mut segments: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        segments.push(seg);
    }

    if segments.is_empty() {
        return prefix.to_string();
    }
    let joined = segments.join("/");
    if prefix.is_empty() {
        joined
    } else {
        format!("{prefix}{joined}")
    }
}

/// Strip `root` from `path` at a `/` segment boundary.
///
/// Both arguments must already be lexically normalized. Returns `Some("")` when
/// `path` names `root` itself, `Some(relative)` when `path` lies strictly under
/// `root`, and `None` otherwise.
fn strip_prefix_boundary(path: &str, root: &str) -> Option<String> {
    if root.is_empty() {
        return None;
    }
    if root == "/" {
        return path.strip_prefix('/').map(str::to_string);
    }
    let root = root.trim_end_matches('/');
    let path_trimmed = path.trim_end_matches('/');
    if eq_root_prefix(path_trimmed, root) {
        return Some(String::new());
    }
    if path.len() > root.len()
        && path.as_bytes()[root.len()] == b'/'
        && eq_root_prefix(&path[..root.len()], root)
    {
        return Some(path[root.len() + 1..].to_string());
    }
    None
}

/// Exact comparison, with ASCII case-insensitive drive-letter matching on
/// Windows paths (`c:/repo` == `C:/repo`).
fn eq_root_prefix(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    if is_drive_prefixed(left)
        && is_drive_prefixed(right)
        && left.len() == right.len()
        && left.as_bytes()[0].eq_ignore_ascii_case(&right.as_bytes()[0])
    {
        return left[1..] == right[1..];
    }
    false
}

/// Canonicalize the longest existing ancestor of `path` and re-append any
/// non-existent tail components. Returns `None` if no ancestor can be
/// canonicalized.
fn canonicalize_existing_prefix(path: &Path) -> Option<PathBuf> {
    if path.exists() {
        return path.canonicalize().ok();
    }
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path;
    while !cursor.exists() {
        let name = cursor.file_name()?;
        missing.push(name.to_os_string());
        cursor = cursor.parent()?;
    }
    let mut base = cursor.canonicalize().ok()?;
    for part in missing.into_iter().rev() {
        base.push(part);
    }
    Some(base)
}

/// Strip `repo_root` (or its canonicalized alias) from a lexically normalized
/// absolute path.
///
/// Returns `Some("")` when `normalized` names `repo_root` itself,
/// `Some(relative)` when it lies inside `repo_root`, and `None` when it is
/// outside `repo_root`.
pub fn strip_repo_root(normalized: &str, repo_root: &str) -> Option<String> {
    let norm_root = normalize_lexical_path(repo_root);
    if let Some(rel) = strip_prefix_boundary(normalized, &norm_root) {
        return Some(rel);
    }
    if !is_rooted_or_absolute(normalized) || has_parent_dir(normalized) {
        return None;
    }
    let root_path = Path::new(repo_root);
    let canon_root = root_path.canonicalize().ok()?;
    let norm_canon_root = normalize_lexical_path(&canon_root.to_string_lossy());
    if let Some(rel) = strip_prefix_boundary(normalized, &norm_canon_root) {
        return Some(rel);
    }
    // Handle a symlinked alias on the caller's absolute path (e.g. `/var/...`
    // when the indexed root was recorded as `/private/var/...`), without
    // collapsing `..`.
    let candidate = Path::new(normalized);
    if candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    let resolved = canonicalize_existing_prefix(candidate)?;
    let norm_resolved = normalize_lexical_path(&resolved.to_string_lossy());
    strip_prefix_boundary(&norm_resolved, &norm_canon_root)
}

/// Normalize a file path into its canonical repository-relative spelling when
/// possible.
///
/// Trims whitespace, converts `\` to `/`, collapses `.` and `//`, strips
/// leading `./`, and strips `repo_root` (including canonicalized root aliases)
/// when the path lies strictly inside `repo_root`. Paths outside `repo_root`
/// are returned in their lexically normalized form so they never falsely match
/// an indexed relative path.
pub fn normalize_repo_relative(raw: &str, repo_root: Option<&str>) -> String {
    let normalized = normalize_lexical_path(raw);
    if normalized.is_empty() {
        return normalized;
    }
    if is_rooted_or_absolute(&normalized) {
        if let Some(root) = repo_root {
            if let Some(rel) = strip_repo_root(&normalized, root) {
                if !rel.is_empty() {
                    return rel;
                }
            }
        }
    }
    normalized
}

/// Normalize a graph query target (bare symbol, file path, or `file::symbol` /
/// `file::Type::method`) once at query entry.
///
/// Keeps bare symbol names (`verify`, `Type.method`), module/type qualifiers
/// (`sysload::webcontent::snapshot`, `Ring::dump`), and malformed empty-segment
/// qualifiers (`::sym`, `a::`, `a::::b`) intact, while normalizing file paths
/// and `file::symbol` prefixes to canonical repository-relative form.
pub fn normalize_query_target(raw: &str, repo_root: Option<&str>) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((head, tail)) = trimmed.split_once("::") {
        if head.is_empty() || tail.is_empty() {
            return trimmed.to_string();
        }
        let norm_head = normalize_repo_relative(head, repo_root);
        if norm_head.is_empty() {
            return trimmed.to_string();
        }
        return format!("{norm_head}::{tail}");
    }
    normalize_repo_relative(trimmed, repo_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_normalization_handles_separators_dots_and_dotdirs() {
        assert_eq!(normalize_lexical_path("  ./src/auth.rs  "), "src/auth.rs");
        assert_eq!(normalize_lexical_path("././src//./auth.rs/"), "src/auth.rs");
        assert_eq!(normalize_lexical_path(r".\src\auth.rs"), "src/auth.rs");
        assert_eq!(
            normalize_lexical_path("./.github/workflows"),
            ".github/workflows"
        );
        assert_eq!(normalize_lexical_path(".devcouncil/"), ".devcouncil");
        assert_eq!(normalize_lexical_path("."), "");
        assert_eq!(normalize_lexical_path("./"), "");
        assert_eq!(normalize_lexical_path("   "), "");
        assert_eq!(normalize_lexical_path("/"), "/");
        assert_eq!(normalize_lexical_path("///"), "/");
        // `..` is preserved so containment/scope validators still reject it.
        assert_eq!(normalize_lexical_path("../outside.rs"), "../outside.rs");
        assert_eq!(
            normalize_lexical_path("src/../outside.rs"),
            "src/../outside.rs"
        );
        assert!(has_parent_dir(&normalize_lexical_path("../outside.rs")));
        assert!(has_parent_dir(&normalize_lexical_path("src/../outside.rs")));
    }

    #[test]
    fn lexical_normalization_handles_windows_drive_and_verbatim_paths() {
        assert_eq!(
            normalize_lexical_path(r"C:\repo\src\lib.rs"),
            "C:/repo/src/lib.rs"
        );
        assert_eq!(
            normalize_lexical_path(r"\\?\C:\repo\src\lib.rs"),
            "C:/repo/src/lib.rs"
        );
        assert_eq!(
            normalize_repo_relative(r"C:\repo\src\lib.rs", Some(r"\\?\C:\repo")),
            "src/lib.rs"
        );
        assert_eq!(
            normalize_repo_relative(r"c:\repo\src\lib.rs", Some(r"C:\repo\")),
            "src/lib.rs"
        );
        assert!(is_rooted_or_absolute("C:/repo/src/lib.rs"));
        assert!(is_rooted_or_absolute("C:src/lib.rs"));
    }

    #[test]
    fn repo_relative_strips_root_and_preserves_outside_paths() {
        assert_eq!(
            normalize_repo_relative("/repo/src/auth.rs", Some("/repo")),
            "src/auth.rs"
        );
        assert_eq!(
            normalize_repo_relative("/repo/src/auth.rs", Some("/repo/")),
            "src/auth.rs"
        );
        assert_eq!(
            normalize_repo_relative("/repo2/src/auth.rs", Some("/repo")),
            "/repo2/src/auth.rs"
        );
        assert_eq!(
            normalize_repo_relative("/etc/passwd", Some("/repo")),
            "/etc/passwd"
        );
    }

    #[test]
    fn query_target_normalizes_files_and_qualified_file_prefixes() {
        assert_eq!(
            normalize_query_target("./src/auth.rs", Some("/repo")),
            "src/auth.rs"
        );
        assert_eq!(
            normalize_query_target("/repo/src/auth.rs", Some("/repo")),
            "src/auth.rs"
        );
        assert_eq!(
            normalize_query_target("./src/auth.rs::verify", Some("/repo")),
            "src/auth.rs::verify"
        );
        assert_eq!(
            normalize_query_target("/repo/src/auth.rs::Ring::dump", Some("/repo")),
            "src/auth.rs::Ring::dump"
        );
        assert_eq!(normalize_query_target("verify", Some("/repo")), "verify");
        assert_eq!(
            normalize_query_target("Ring::dump", Some("/repo")),
            "Ring::dump"
        );
        assert_eq!(
            normalize_query_target("sysload::webcontent::snapshot", Some("/repo")),
            "sysload::webcontent::snapshot"
        );
        // Malformed empty-segment qualifiers stay intact so query_match rejects them.
        assert_eq!(normalize_query_target("::sym", Some("/repo")), "::sym");
        assert_eq!(normalize_query_target("a.rs::", Some("/repo")), "a.rs::");
        assert_eq!(
            normalize_query_target("a.rs::::sym", Some("/repo")),
            "a.rs::::sym"
        );
    }

    #[cfg(unix)]
    #[test]
    fn strip_repo_root_handles_symlinked_root_aliases() {
        let base =
            std::env::temp_dir().join(format!("devmap-path-norm-alias-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real_repo = base.join("real-repo");
        std::fs::create_dir_all(real_repo.join("src")).unwrap();
        std::fs::write(real_repo.join("src/auth.rs"), "pub fn verify() {}\n").unwrap();
        let alias_repo = base.join("alias-repo");
        std::os::unix::fs::symlink(&real_repo, &alias_repo).unwrap();

        // Caller passes symlinked path; indexed root is real_repo.
        let alias_file = alias_repo.join("src/auth.rs");
        assert_eq!(
            normalize_repo_relative(
                &alias_file.to_string_lossy(),
                Some(&real_repo.to_string_lossy()),
            ),
            "src/auth.rs"
        );
        // Caller passes real path; indexed root is alias_repo.
        let real_file = real_repo.join("src/auth.rs");
        assert_eq!(
            normalize_repo_relative(
                &real_file.to_string_lossy(),
                Some(&alias_repo.to_string_lossy()),
            ),
            "src/auth.rs"
        );
        // Non-existent new file under symlinked alias still resolves.
        let new_alias_file = alias_repo.join("src/new_file.rs");
        assert_eq!(
            normalize_repo_relative(
                &new_alias_file.to_string_lossy(),
                Some(&real_repo.to_string_lossy()),
            ),
            "src/new_file.rs"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
