//! npm / yarn / pnpm / bun workspaces, read from `package.json`.
//!
//! `import { x } from "@acme/shared"` names a file only through the workspace
//! that links `@acme/shared` to a directory of this tree: a root `package.json`
//! lists member directories in `workspaces` (an array, or `{ "packages": [...] }`
//! as yarn writes it), or a `pnpm-workspace.yaml` lists them under `packages:`,
//! and each member's own `name` is the specifier. Without
//! the mapping every such import was filed `External` — the corpus was told a
//! local package came from outside it — while the calls through it bound by
//! bare name at the global tier, right only because the name happened to be
//! unique.
//!
//! What is modelled: member discovery by the workspace patterns (`*` and `**`,
//! `!` negations), the member's `name`, and the entry its `types` / `module` /
//! `main` / `exports["."]` strings name. Not modelled, and recorded in
//! `docs/devmap/DIVERGENCES.md`: custom `exports` conditions, `imports`
//! (`#internal` specifiers), and pnpm's implicit root member: only what a
//! pattern selects is linked.
//!
//! The manifest is data collected alongside source, never as source: a
//! `package.json` that cannot be parsed, and a workspace pattern that names no
//! member, are returned as reasons for the caller to record as coverage gaps,
//! not dropped. A two-member claim on one name is dropped *and* reported,
//! because choosing one would be a guess about which package the importer
//! meant.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A package that a workspace links into the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkspacePackage {
    /// The specifier the package is imported by (`@acme/shared`).
    pub name: String,
    /// Repo-relative directory holding the package's `package.json`; `""` is
    /// the root.
    pub dir: String,
    /// Entry files the manifest names, relative to `dir`, in preference order:
    /// `types`, `module`, `main`, then `exports["."]`. A build output path
    /// (`dist/index.js`) is recorded as written; the resolver tries the
    /// conventional source entry after these.
    pub entries: Vec<String>,
    /// Subpath entries from `exports` (`"./v4"`, `"./v4/mini"`, `"./*"`), each
    /// mapped to its candidate target paths in condition preference order
    /// (`types`, `import`, `module`, `default`, `require`).
    #[serde(default)]
    pub subpath_exports: BTreeMap<String, Vec<String>>,
}

/// What one `package.json` says that this module reads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackageManifest {
    pub name: Option<String>,
    /// The workspace patterns this manifest declares, relative to its own
    /// directory. Empty for a package that is not a workspace root.
    pub workspaces: Vec<String>,
    pub entries: Vec<String>,
    pub subpath_exports: BTreeMap<String, Vec<String>>,
}

/// Parse one `package.json`, or say why it could not be.
pub fn parse_package_json(source: &str) -> Result<PackageManifest, String> {
    let value: Value = serde_json::from_str(source)
        .map_err(|error| format!("could not be parsed as JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "could not be parsed: the top level is not a JSON object".to_string())?;
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    let workspaces = match object.get("workspaces") {
        Some(Value::Array(patterns)) => patterns.iter().filter_map(Value::as_str).collect(),
        Some(Value::Object(table)) => table
            .get("packages")
            .and_then(Value::as_array)
            .map(|patterns| patterns.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
    .into_iter()
    .map(str::to_string)
    .collect();
    let mut entries = Vec::new();
    for key in ["types", "typings", "module", "main"] {
        if let Some(entry) = object.get(key).and_then(Value::as_str) {
            entries.push(entry.to_string());
        }
    }
    let mut subpath_exports = BTreeMap::new();
    if let Some(exports) = object.get("exports") {
        collect_root_export(exports, &mut entries);
        collect_subpath_exports(exports, &mut subpath_exports);
    }
    entries.retain(|entry| !entry.is_empty());
    let mut seen = BTreeSet::new();
    entries.retain(|entry| seen.insert(entry.clone()));
    Ok(PackageManifest {
        name,
        workspaces,
        entries,
        subpath_exports,
    })
}

/// The file pnpm lists workspace members in, in place of `workspaces`.
pub const PNPM_WORKSPACE: &str = "pnpm-workspace.yaml";

/// The member patterns a `pnpm-workspace.yaml` lists under `packages:`.
///
/// `Ok(None)` is a file with content but no top-level `packages:` key: pnpm
/// also keeps settings and catalogs here, so that declares no members. A list
/// this reader cannot follow is an error, never an empty list.
pub fn parse_pnpm_workspace(source: &str) -> Result<Option<Vec<String>>, String> {
    let mut patterns = Vec::new();
    let mut in_packages = false;
    let mut saw_key = false;
    let mut has_content = false;
    for raw_line in source.lines() {
        let line = strip_yaml_comment(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "---" {
            continue;
        }
        has_content = true;
        let top_level = !raw_line.starts_with([' ', '\t']);
        if let Some(inline) = trimmed.strip_prefix("packages:").filter(|_| top_level) {
            saw_key = true;
            let inline = inline.trim();
            in_packages = inline.is_empty();
            if in_packages {
                continue;
            }
            let items = inline
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .ok_or("has an inline `packages:` value that is not a one-line array")?;
            for item in items.split(',').filter(|item| !item.trim().is_empty()) {
                patterns
                    .push(unquote_yaml_scalar(item).ok_or("has a malformed entry in `packages:`")?);
            }
        } else if in_packages {
            if let Some(item) = trimmed.strip_prefix('-') {
                patterns.push(
                    unquote_yaml_scalar(item)
                        .ok_or("has a malformed list item under `packages:`")?,
                );
            } else if top_level {
                in_packages = false;
            } else {
                return Err("has a `packages:` value that is not a list".to_string());
            }
        }
    }
    patterns.retain(|pattern| !pattern.is_empty());
    Ok((saw_key || !has_content).then_some(patterns))
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    // YAML starts a comment at a `#` only at the line's start or after a space:
    // `packages/c#x` is a name.
    let mut after_space = true;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if after_space && !in_single && !in_double => return &line[..idx],
            _ => {}
        }
        after_space = ch.is_ascii_whitespace();
    }
    line
}

fn unquote_yaml_scalar(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return Some(String::new());
    }
    if let Some(rest) = s.strip_prefix('"') {
        return rest.strip_suffix('"').map(str::to_string);
    }
    if let Some(rest) = s.strip_prefix('\'') {
        return rest.strip_suffix('\'').map(str::to_string);
    }
    if s.contains('"') || s.contains('\'') {
        return None;
    }
    Some(s.to_string())
}

/// Collect string leaf paths from an `exports` value or nested conditions
/// object (`types`, `import`, `module`, `default`, `require`).
fn collect_export_leaves(value: &Value, entries: &mut Vec<String>, depth: usize) {
    if depth > 4 {
        return;
    }
    match value {
        Value::String(path) => entries.push(path.clone()),
        Value::Object(conditions) => {
            for condition in ["types", "import", "module", "default", "require"] {
                if let Some(inner) = conditions.get(condition) {
                    collect_export_leaves(inner, entries, depth + 1);
                }
            }
        }
        _ => {}
    }
}

/// The string paths `exports` gives the package root: `"./x.js"`, or `"."`
/// mapped to a string or to a conditions object whose leaves are strings.
fn collect_root_export(exports: &Value, entries: &mut Vec<String>) {
    match exports {
        Value::String(path) => entries.push(path.clone()),
        Value::Object(table) => match table.get(".") {
            Some(root) => collect_export_leaves(root, entries, 0),
            // `exports` written as a bare conditions object.
            None if !table.keys().any(|key| key.starts_with('.')) => {
                collect_export_leaves(exports, entries, 0)
            }
            None => {}
        },
        _ => {}
    }
}

/// All `"./..."` subpath keys in `exports` (exact subpaths such as `"./v4"` or
/// `"./v4/mini"` and single-star wildcard patterns such as `"./*"`), mapped to
/// their deduplicated condition leaves in preference order.
fn collect_subpath_exports(exports: &Value, subpath_exports: &mut BTreeMap<String, Vec<String>>) {
    let Some(table) = exports.as_object() else {
        return;
    };
    for (key, value) in table {
        if !key.starts_with("./") {
            continue;
        }
        let mut targets = Vec::new();
        collect_export_leaves(value, &mut targets, 0);
        targets.retain(|target| !target.is_empty());
        let mut seen = BTreeSet::new();
        targets.retain(|target| seen.insert(target.clone()));
        if !targets.is_empty() {
            subpath_exports.insert(key.clone(), targets);
        }
    }
}

/// A workspace pattern as a regex over a repo-relative directory: `*` is one
/// path segment's worth of anything, `**` any number of segments.
fn pattern_regex(pattern: &str) -> Option<Regex> {
    let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
    let mut out = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                // `**/` also matches nothing at all: `a/**/b` is `a/b`.
                if chars.peek() == Some(&'/') {
                    chars.next();
                    out.push_str("(?:.*/)?");
                } else {
                    out.push_str(".*");
                }
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            other => out.push_str(&regex::escape(&other.to_string())),
        }
    }
    out.push('$');
    Regex::new(&out).ok()
}

/// The directories on disk one member pattern names, repo-relative, under the
/// workspace root `base`. Empty for a negation and for a `**` pattern, which
/// would be a second walk of the tree; `node_modules`, dot directories and
/// links are never members.
pub(crate) fn member_dirs(root: &Path, base: &str, pattern: &str) -> Vec<String> {
    let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
    if pattern.starts_with(['!', '/']) || pattern.contains("**") {
        return Vec::new();
    }
    let mut dirs = vec![base.to_string()];
    for segment in pattern.split('/') {
        if matches!(segment, "" | "." | "..") {
            return Vec::new();
        }
        let join = |dir: &str, name: &str| {
            if dir.is_empty() {
                name.to_string()
            } else {
                format!("{dir}/{name}")
            }
        };
        if !segment.contains(['*', '?']) {
            dirs = dirs.iter().map(|dir| join(dir, segment)).collect();
            continue;
        }
        let Some(regex) = pattern_regex(segment) else {
            return Vec::new();
        };
        let mut next = Vec::new();
        for dir in &dirs {
            let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
                continue;
            };
            next.extend(entries.flatten().filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                (entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && !name.starts_with('.')
                    && name != "node_modules"
                    && regex.is_match(&name))
                .then(|| join(dir, &name))
            }));
        }
        dirs = next;
    }
    dirs
}

/// Whether `dir`, relative to a workspace root, is selected by `patterns`: it
/// matches a positive pattern and no `!` negation.
fn selected(relative_dir: &str, positives: &[Regex], negatives: &[Regex]) -> bool {
    positives
        .iter()
        .any(|pattern| pattern.is_match(relative_dir))
        && !negatives
            .iter()
            .any(|pattern| pattern.is_match(relative_dir))
}

/// Everything the workspaces of one tree say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Workspaces {
    pub packages: Vec<WorkspacePackage>,
    /// `(manifest, reason)` for what this pass could not turn into a mapping:
    /// a workspace pattern that names no member, and a package name two
    /// members claim. Each is a hole the caller records, never a silence.
    pub gaps: Vec<(String, String)>,
}

/// Link member packages to workspace roots.
///
/// `manifests` holds every parsed `package.json` as `(repo-relative path,
/// manifest)`. A member is a manifest, with a `name`, in a directory a root's
/// patterns select; the root itself is a member only when a pattern selects
/// `.`. Two members claiming one name are both dropped and reported.
pub fn link_workspaces(manifests: &[(String, PackageManifest)]) -> Workspaces {
    link_workspaces_excluding(manifests, |_| false, &BTreeSet::new())
}

/// The directory a pattern is confined to: its leading segments up to the first
/// wildcard, joined to the workspace root's own directory.
fn literal_base(root_dir: &str, pattern: &str) -> String {
    let literal = pattern
        .split('/')
        .take_while(|segment| !segment.contains(['*', '?']))
        .filter(|segment| !segment.is_empty() && *segment != ".");
    std::iter::once(root_dir)
        .filter(|dir| !dir.is_empty())
        .chain(literal)
        .collect::<Vec<_>>()
        .join("/")
}

/// [`link_workspaces`] for a manifest set collected without the directories
/// `excluded` names. A pattern confined to one of them selects nothing because
/// nothing there was read, which is not a gap in the manifest. Neither is one
/// that selects only `excluded_members`, the member directories left out.
pub(crate) fn link_workspaces_excluding(
    manifests: &[(String, PackageManifest)],
    excluded: impl Fn(&str) -> bool,
    excluded_members: &BTreeSet<String>,
) -> Workspaces {
    let dir_of = |path: &str| -> String {
        path.rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_default()
    };
    let mut gaps = Vec::new();
    let mut claims: BTreeMap<String, Vec<WorkspacePackage>> = BTreeMap::new();
    for (root_path, root) in manifests.iter().filter(|(_, m)| !m.workspaces.is_empty()) {
        let root_dir = dir_of(root_path);
        // `dir` relative to this workspace root; `None` when it is outside it.
        let relative_to_root = |dir: &str| -> Option<String> {
            if root_dir.is_empty() {
                Some(dir.to_string())
            } else if dir == root_dir {
                Some(String::new())
            } else {
                dir.strip_prefix(&format!("{root_dir}/"))
                    .map(str::to_string)
            }
        };
        let (negated, positive): (Vec<&String>, Vec<&String>) = root
            .workspaces
            .iter()
            .partition(|pattern| pattern.starts_with('!'));
        let negatives: Vec<Regex> = negated
            .iter()
            .filter_map(|pattern| pattern_regex(pattern.trim_start_matches('!')))
            .collect();
        for pattern in positive {
            let Some(regex) = pattern_regex(pattern) else {
                gaps.push((
                    root_path.clone(),
                    format!(
                        "workspace pattern {pattern:?} is not a pattern this reader understands"
                    ),
                ));
                continue;
            };
            let one = [regex];
            let mut matched_any = false;
            for (member_path, member) in manifests {
                let member_dir = dir_of(member_path);
                let Some(relative) = relative_to_root(&member_dir) else {
                    continue;
                };
                if !selected(&relative, &one, &negatives) {
                    continue;
                }
                matched_any = true;
                if let Some(name) = &member.name {
                    let package = WorkspacePackage {
                        name: name.clone(),
                        dir: member_dir.clone(),
                        entries: member.entries.clone(),
                        subpath_exports: member.subpath_exports.clone(),
                    };
                    let claimants = claims.entry(name.clone()).or_default();
                    if !claimants.iter().any(|known| known.dir == package.dir) {
                        claimants.push(package);
                    }
                }
            }
            let selects_excluded = || {
                excluded_members.iter().any(|dir| {
                    relative_to_root(dir)
                        .is_some_and(|relative| selected(&relative, &one, &negatives))
                })
            };
            if !matched_any && !excluded(&literal_base(&root_dir, pattern)) && !selects_excluded() {
                gaps.push((
                    root_path.clone(),
                    format!("workspace pattern {pattern:?} names no directory with a package.json"),
                ));
            }
        }
    }
    let mut packages = Vec::new();
    for (name, claimants) in claims {
        if claimants.len() == 1 {
            packages.extend(claimants);
        } else {
            let dirs: Vec<&str> = claimants
                .iter()
                .map(|package| package.dir.as_str())
                .collect();
            gaps.push((
                format!("{}/package.json", claimants[0].dir)
                    .trim_start_matches('/')
                    .to_string(),
                format!(
                    "package name {name:?} is claimed by more than one workspace member: {dirs:?}"
                ),
            ));
        }
    }
    packages.sort_by(|left, right| left.name.cmp(&right.name));
    gaps.sort();
    gaps.dedup();
    Workspaces { packages, gaps }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(name: Option<&str>, workspaces: &[&str]) -> PackageManifest {
        PackageManifest {
            name: name.map(str::to_string),
            workspaces: workspaces.iter().map(|w| (*w).to_string()).collect(),
            entries: Vec::new(),
            subpath_exports: BTreeMap::new(),
        }
    }

    #[test]
    fn a_workspace_array_and_yarns_packages_object_both_parse() {
        let array = parse_package_json(r#"{"workspaces": ["apps/*", "packages/*"]}"#).unwrap();
        assert_eq!(array.workspaces, ["apps/*", "packages/*"]);
        let object =
            parse_package_json(r#"{"workspaces": {"packages": ["libs/*"], "nohoist": ["x"]}}"#)
                .unwrap();
        assert_eq!(object.workspaces, ["libs/*"]);
    }

    #[test]
    fn pnpm_patterns_parse_from_block_and_inline_lists() {
        let block = "# members\npackages:\n  - packages/*  # all\n  - '!packages/skip'\n\ncatalog:\n  packages: 1.0.0\n  react: ^19\n";
        assert_eq!(
            parse_pnpm_workspace(block),
            Ok(Some(vec!["packages/*".into(), "!packages/skip".into()]))
        );
        assert_eq!(
            parse_pnpm_workspace("packages: ['a/*', \"b\"]\nhoist: false\n"),
            Ok(Some(vec!["a/*".into(), "b".into()]))
        );
        // YAML allows the list at the key's own indentation.
        assert_eq!(
            parse_pnpm_workspace("packages:\n- a\n- b\n"),
            Ok(Some(vec!["a".into(), "b".into()]))
        );
    }

    #[test]
    fn a_pnpm_settings_file_declares_no_members_and_a_broken_list_is_an_error() {
        assert_eq!(
            parse_pnpm_workspace("onlyBuiltDependencies:\n  - esbuild\n"),
            Ok(None)
        );
        assert!(parse_pnpm_workspace("packages: ['a/*',\n  'b']\n").is_err());
        assert!(parse_pnpm_workspace("packages:\n  - 'a/*\n").is_err());
    }

    #[test]
    fn a_pnpm_comment_starts_only_after_a_space() {
        assert_eq!(
            parse_pnpm_workspace("# top\npackages: # list\n  - packages/c#x # one\n  - 'b #y'\n"),
            Ok(Some(vec!["packages/c#x".to_string(), "b #y".to_string()]))
        );
    }

    #[test]
    fn entries_come_from_types_module_main_and_the_root_export() {
        let parsed = parse_package_json(
            r#"{"name":"p","types":"src/index.ts","main":"dist/index.js",
                "exports":{".":{"import":"./dist/index.mjs","types":"./src/index.ts"},"./x":"./x.js"}}"#,
        )
        .unwrap();
        assert_eq!(
            parsed.entries,
            [
                "src/index.ts",
                "dist/index.js",
                "./src/index.ts",
                "./dist/index.mjs"
            ]
        );
    }

    #[test]
    fn a_manifest_that_is_not_json_is_an_error_not_an_empty_manifest() {
        assert!(parse_package_json("{ not json")
            .unwrap_err()
            .contains("JSON"));
        assert!(parse_package_json("[1]")
            .unwrap_err()
            .contains("not a JSON object"));
    }

    #[test]
    fn members_are_the_directories_a_pattern_selects() {
        let linked = link_workspaces(&[
            (
                "package.json".into(),
                manifest(Some("root"), &["packages/*", "!packages/skip"]),
            ),
            (
                "packages/shared/package.json".into(),
                manifest(Some("@acme/shared"), &[]),
            ),
            (
                "packages/skip/package.json".into(),
                manifest(Some("@acme/skip"), &[]),
            ),
            (
                "tools/package.json".into(),
                manifest(Some("@acme/tools"), &[]),
            ),
        ]);
        let names: Vec<&str> = linked.packages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["@acme/shared"]);
        assert_eq!(linked.packages[0].dir, "packages/shared");
        assert!(linked.gaps.is_empty(), "{:?}", linked.gaps);
    }

    #[test]
    fn a_double_star_pattern_reaches_nested_members() {
        let linked = link_workspaces(&[
            ("package.json".into(), manifest(None, &["packages/**"])),
            (
                "packages/a/b/package.json".into(),
                manifest(Some("deep"), &[]),
            ),
            (
                "packages/top/package.json".into(),
                manifest(Some("top"), &[]),
            ),
        ]);
        assert_eq!(linked.packages.len(), 2);
    }

    #[test]
    fn a_nested_workspace_root_governs_only_its_own_directory() {
        let linked = link_workspaces(&[
            ("sub/package.json".into(), manifest(None, &["pkgs/*"])),
            ("sub/pkgs/a/package.json".into(), manifest(Some("a"), &[])),
            ("pkgs/b/package.json".into(), manifest(Some("b"), &[])),
        ]);
        let names: Vec<&str> = linked.packages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["a"]);
    }

    #[test]
    fn a_pattern_naming_no_member_is_a_gap() {
        let linked = link_workspaces(&[
            (
                "package.json".into(),
                manifest(None, &["packages/*", "missing/*"]),
            ),
            ("packages/a/package.json".into(), manifest(Some("a"), &[])),
        ]);
        assert_eq!(linked.gaps.len(), 1);
        assert!(linked.gaps[0].1.contains("missing/*"), "{:?}", linked.gaps);
    }

    #[test]
    fn a_name_two_members_claim_is_dropped_and_reported() {
        let linked = link_workspaces(&[
            ("package.json".into(), manifest(None, &["packages/*"])),
            ("packages/a/package.json".into(), manifest(Some("dup"), &[])),
            ("packages/b/package.json".into(), manifest(Some("dup"), &[])),
        ]);
        assert!(linked.packages.is_empty());
        assert!(linked.gaps.iter().any(|(_, reason)| reason.contains("dup")));
    }

    #[test]
    fn parse_package_json_collects_exact_and_wildcard_subpath_exports_with_nested_conditions() {
        let parsed = parse_package_json(
            r#"{
                "name": "zod",
                "exports": {
                    ".": { "types": "./index.d.ts", "import": "./index.js" },
                    "./v4": {
                        "import": { "types": "./v4/index.d.ts", "default": "./v4/index.js" },
                        "require": { "types": "./v4/index.d.cts", "default": "./v4/index.cjs" }
                    },
                    "./v4/mini": "./dist/v4/mini/index.js",
                    "./*": { "types": "./src/*.ts", "default": "./dist/*.js" }
                }
            }"#,
        )
        .unwrap();
        assert_eq!(parsed.entries, ["./index.d.ts", "./index.js"]);
        assert_eq!(
            parsed.subpath_exports.get("./v4").map(Vec::as_slice),
            Some(
                &[
                    "./v4/index.d.ts".to_string(),
                    "./v4/index.js".to_string(),
                    "./v4/index.d.cts".to_string(),
                    "./v4/index.cjs".to_string(),
                ][..]
            )
        );
        assert_eq!(
            parsed.subpath_exports.get("./v4/mini").map(Vec::as_slice),
            Some(&["./dist/v4/mini/index.js".to_string()][..])
        );
        assert_eq!(
            parsed.subpath_exports.get("./*").map(Vec::as_slice),
            Some(&["./src/*.ts".to_string(), "./dist/*.js".to_string()][..])
        );
        assert!(!parsed.subpath_exports.contains_key("."));
    }

    #[test]
    fn link_workspaces_propagates_subpath_exports() {
        let root = parse_package_json(r#"{"workspaces": ["packages/*"]}"#).unwrap();
        let zod = parse_package_json(
            r#"{
                "name": "zod",
                "exports": {
                    "./v4": { "import": "./dist/v4/index.js" },
                    "./*": "./dist/*.js"
                }
            }"#,
        )
        .unwrap();
        let linked = link_workspaces(&[
            ("package.json".into(), root),
            ("packages/zod/package.json".into(), zod),
        ]);
        assert_eq!(linked.packages.len(), 1);
        assert_eq!(linked.packages[0].name, "zod");
        assert_eq!(
            linked.packages[0]
                .subpath_exports
                .get("./v4")
                .map(Vec::as_slice),
            Some(&["./dist/v4/index.js".to_string()][..])
        );
        assert_eq!(
            linked.packages[0]
                .subpath_exports
                .get("./*")
                .map(Vec::as_slice),
            Some(&["./dist/*.js".to_string()][..])
        );
    }
}
