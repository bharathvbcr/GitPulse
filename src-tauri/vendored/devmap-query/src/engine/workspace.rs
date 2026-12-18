use super::{budget_take, search_hit_tokens, StoreQueryEngine};
use crate::model::{Request, ResolutionAvailability};

/// Search every repository in a workspace, labelling each hit with its origin.
///
/// Repositories are queried in registry order and the budget is spent across
/// the union, so a large first repository can exhaust it before a later one is
/// reached. That is reported — `truncated` and `hidden` cover the whole
/// workspace, not one repository — rather than papered over by giving each
/// repository an equal slice, which would silently drop the best matches in a
/// large repository to make room for weak ones in a small one.
pub fn workspace_search(
    workspace: &crate::federate::OpenedWorkspace,
    query: &str,
    token_budget: u32,
    semantic: bool,
) -> anyhow::Result<crate::workspace::FederatedSearch> {
    use crate::workspace::{FederatedHit, FederatedSearch, RepoUnavailable};

    let mut all: Vec<FederatedHit> = Vec::new();
    let mut unavailable: Vec<RepoUnavailable> = Vec::new();
    let mut stale: Vec<RepoUnavailable> = Vec::new();
    let mut queried = 0usize;
    // Matches across the workspace *before* any budget was applied. Counting
    // the union of the returned items instead — which this did — counts what
    // each repository could afford to send, and every repository has already
    // spent its budget by then. A repository with 500 matches that fitted four
    // contributed four, and the federated answer called that the total and set
    // `truncated: false`.
    let mut matched_total = 0u32;

    enum SearchEntryOutcome {
        Unavailable {
            stale: Option<RepoUnavailable>,
            unavailable: RepoUnavailable,
        },
        Matched {
            stale: Option<RepoUnavailable>,
            total: u32,
            hits: Vec<FederatedHit>,
        },
    }

    let outcomes = workspace.map_entries_parallel(|entry| {
        let name = &entry.spec.name;
        // Opened by the one guarded loader: read-only, symlinks refused, roots
        // confined unless the registry is trusted. What it refused is named.
        let opened = match workspace.open_entry(entry) {
            Ok(opened) => opened,
            Err(refused) => {
                return SearchEntryOutcome::Unavailable {
                    stale: None,
                    unavailable: RepoUnavailable {
                        repo: name.clone(),
                        reason: refused.degraded_reason,
                    },
                };
            }
        };
        let stale = opened
            .staleness_reason
            .as_ref()
            .map(|reason| RepoUnavailable {
                repo: name.clone(),
                reason: reason.clone(),
            });
        let engine = StoreQueryEngine::new(&opened.store);
        // Each repository is asked for the *whole* budget's worth of hits; the
        // union is trimmed once at the end. Asking each for a slice would rank
        // within repositories instead of across them.
        //
        // A store that opens but fails to answer `search` / `search_semantic`
        // (e.g. damaged payload or malformed analysis JSON) is a gap in this
        // repository, not a failure for the whole workspace: matching
        // `link_candidates`, record it in `unavailable` so healthy repos still
        // answer.
        let search_result = if semantic {
            engine.search_semantic(query, token_budget)
        } else {
            engine.search(Request {
                query: query.to_string(),
                token_budget,
                min_confidence: 0.0,
                max_depth: 1,
            })
        };
        let response = match search_result {
            Ok(response) => response,
            Err(error) => {
                return SearchEntryOutcome::Unavailable {
                    stale,
                    unavailable: RepoUnavailable {
                        repo: name.clone(),
                        reason: format!(
                            "search against {} could not be completed ({error}), so none of its symbols were examined",
                            opened.db_path.display()
                        ),
                    },
                };
            }
        };
        if let ResolutionAvailability::Unavailable { reason } = &response.resolution {
            return SearchEntryOutcome::Unavailable {
                stale,
                unavailable: RepoUnavailable {
                    repo: name.clone(),
                    reason: reason.clone(),
                },
            };
        }
        let hits = response
            .items
            .into_iter()
            .map(|hit| FederatedHit {
                repo: name.clone(),
                hit,
            })
            .collect();
        SearchEntryOutcome::Matched {
            stale,
            total: response.total,
            hits,
        }
    });

    for outcome in outcomes {
        match outcome {
            SearchEntryOutcome::Unavailable {
                stale: repo_stale,
                unavailable: repo_unavailable,
            } => {
                if let Some(row) = repo_stale {
                    stale.push(row);
                }
                unavailable.push(repo_unavailable);
            }
            SearchEntryOutcome::Matched {
                stale: repo_stale,
                total,
                hits,
            } => {
                if let Some(row) = repo_stale {
                    stale.push(row);
                }
                queried += 1;
                matched_total = matched_total.saturating_add(total);
                all.extend(hits);
            }
        }
    }

    // One ranking across the workspace. Ties break on repository then path so
    // the order is total and identical on every run.
    all.sort_by(|a, b| {
        b.hit
            .score
            .total_cmp(&a.hit.score)
            .then_with(|| a.repo.cmp(&b.repo))
            .then_with(|| a.hit.file_path.cmp(&b.hit.file_path))
            .then_with(|| a.hit.symbol_name.cmp(&b.hit.symbol_name))
    });

    let budgeted = budget_take(all, token_budget, |entry| search_hit_tokens(&entry.hit));
    // `matched_total` counts every match each repository found, so it is never
    // below what was shown; the saturating subtraction is belt-and-braces
    // against a store that miscounts rather than a state this can reach.
    let hidden = matched_total.saturating_sub(budgeted.shown);
    Ok(FederatedSearch {
        items: budgeted.items,
        repos_queried: queried,
        unavailable,
        stale,
        root_confinement: Some(workspace.root_confinement.clone()),
        total: matched_total,
        shown: budgeted.shown,
        hidden,
        truncated: hidden > 0,
    })
}

/// What one repository declares to the others: module prefixes with their
/// evidence, its Rust packages, and what could not be read.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Provided {
    pub(crate) declared: Vec<Declaration>,
    pub(crate) rust_crates: Vec<devmap_extract::RustCrateManifest>,
    pub(crate) gaps: Vec<String>,
}

/// One module prefix a repository declares, where it is declared, and the
/// evidence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(crate) struct Declaration {
    pub(crate) prefix: String,
    pub(crate) evidence: String,
    pub(crate) origin: DeclarationOrigin,
}

/// Where a declared prefix lives in its repository, which decides what an
/// import under it reaches.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(crate) enum DeclarationOrigin {
    /// A `go.mod` in this repo-relative directory.
    GoModule { dir: String },
    /// A Python package directory under this repo-relative base (`""` or
    /// `"src"`).
    PythonPackage { base: String },
    /// A root `package.json` name, which says nothing about where inside the
    /// repository an import lands.
    NpmPackage,
    /// A JS/TS workspace sub-package (`package.json` workspaces or
    /// `pnpm-workspace.yaml`) rooted at `dir`.
    NpmWorkspacePackage { dir: String },
    /// A Maven (`pom.xml`) or Gradle (`build.gradle` / `build.gradle.kts` /
    /// `settings.gradle`) JVM package/group rooted at `dir`.
    JvmPackage { dir: String },
    /// A C# `.csproj` project namespace rooted at `dir`.
    CSharpProject { dir: String },
    /// A Swift `Package.swift` (or `project.yml`) target module with its source
    /// directories.
    SwiftModule { dirs: Vec<String> },
    /// A C/C++ `CMakeLists.txt` project or `include/` root directory.
    CIncludeRoot { dir: String },
    /// A PHP `composer.json` PSR-4 / PSR-0 namespace prefix mapped to `dirs`.
    PhpNamespace { dirs: Vec<String> },
}

#[cfg(test)]
thread_local! {
    pub(crate) static LIVE_PROVIDED_MODULES_CALLS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Modules each repository *provides*, and the Rust packages its manifests
/// declare.
///
/// The prefixes come from declarations rather than inferences:
///
/// - Go: every `module` line in every `go.mod`. `import "manvi/dc/store"`
///   resolving to the repository whose `go.mod` says `module manvi` is not a
///   guess, it is how the toolchain resolves it.
/// - Python: top-level package directories — a directory directly under the
///   root, or under `src/`, containing `__init__.py`.
/// - JavaScript: the root `package.json` `name`, which is what a linked
///   checkout is imported by.
///
/// Rust packages are returned for their `path` dependencies, never matched by
/// name (see [`ImportProviders`]).
///
/// What could not be read is the third part of the answer: a `go.mod` walk
/// that failed, a manifest it refused, a directory it could not list, a
/// `package.json` that does not parse. Each of those was an `if let Ok` that
/// dropped the error, so a provider whose `go.mod` was unreadable simply
/// provided nothing and every import of it read as unlinked.
pub(crate) fn provided_modules(root: &std::path::Path) -> Provided {
    #[cfg(test)]
    LIVE_PROVIDED_MODULES_CALLS.with(|c| c.set(c.get() + 1));
    let mut provided: Vec<Declaration> = Vec::new();
    let mut gaps: Vec<String> = Vec::new();

    let (
        modules,
        rust_crates,
        ts_workspaces,
        swift_targets,
        gradle_modules,
        csharp_projects,
        composer_manifests,
    ) = match devmap_extract::collect_project_manifests(root) {
        Ok(manifests) => {
            for (path, reason) in &manifests.refusals {
                if path.ends_with("go.mod") {
                    gaps.push(format!(
                        "{path} was not read ({reason}), so the module it declares is unknown"
                    ));
                } else if path.ends_with("Cargo.toml") {
                    // A manifest that parsed but names a missing target or
                    // member is recorded as a refusal too, and its package is
                    // still read. Only one that yielded no package can hide a
                    // path dependency; a virtual workspace may, through its
                    // `[workspace.dependencies]`, so the claim is "may".
                    let dir = path.strip_suffix("Cargo.toml").unwrap_or_default();
                    let dir = dir.strip_suffix('/').unwrap_or(dir);
                    if !manifests.rust_crates.iter().any(|krate| krate.dir == dir) {
                        gaps.push(format!(
                            "{path} was refused ({reason}), so a path dependency it declares may be missing"
                        ));
                    }
                } else if path.ends_with("Package.swift")
                    || path.ends_with("project.yml")
                    || path.ends_with("composer.json")
                    || path.ends_with("settings.gradle")
                    || path.ends_with("settings.gradle.kts")
                    || devmap_extract::is_csproj_name(path.rsplit('/').next().unwrap_or(path))
                    || (path.ends_with("package.json") && path != "package.json")
                {
                    gaps.push(format!(
                        "{path} was not read ({reason}), so the packages or namespaces it declares are unknown"
                    ));
                }
            }
            (
                manifests.go_modules,
                manifests.rust_crates,
                manifests.ts_workspaces,
                manifests.swift_targets,
                manifests.gradle_modules,
                manifests.csharp_projects,
                manifests.composer_manifests,
            )
        }
        Err(error) => {
            gaps.push(format!(
                "its project manifests could not be collected: {error}"
            ));
            (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
        }
    };
    for module in modules {
        if module.prefix.is_empty() {
            continue;
        }
        let where_from = if module.dir.is_empty() {
            "go.mod".to_string()
        } else {
            format!("{}/go.mod", module.dir)
        };
        provided.push(Declaration {
            prefix: module.prefix.clone(),
            evidence: format!("{where_from} declares `module {}`", module.prefix),
            origin: DeclarationOrigin::GoModule { dir: module.dir },
        });
    }

    // JS/TS workspace sub-packages discovered from `package.json` workspaces.
    for pkg in ts_workspaces {
        if pkg.name.is_empty() {
            continue;
        }
        let where_from = if pkg.dir.is_empty() {
            "package.json".to_string()
        } else {
            format!("{}/package.json", pkg.dir)
        };
        provided.push(Declaration {
            prefix: pkg.name.clone(),
            evidence: format!("{where_from} declares workspace package `{}`", pkg.name),
            origin: DeclarationOrigin::NpmWorkspacePackage { dir: pkg.dir },
        });
    }

    // JS/TS pnpm workspace sub-packages (`pnpm-workspace.yaml`).
    collect_pnpm_workspace_packages(root, &mut provided, &mut gaps);

    // Swift `Package.swift` / `project.yml` target modules.
    for target in swift_targets {
        if target.name.is_empty() {
            continue;
        }
        let manifest_label = if target.package {
            "Package.swift"
        } else {
            "project.yml"
        };
        provided.push(Declaration {
            prefix: target.name.clone(),
            evidence: format!("{manifest_label} declares Swift target `{}`", target.name),
            origin: DeclarationOrigin::SwiftModule { dirs: target.paths },
        });
    }

    // PHP `composer.json` PSR-4 / PSR-0 namespace prefixes.
    for manifest in composer_manifests {
        let where_from = if manifest.dir.is_empty() {
            "composer.json".to_string()
        } else {
            format!("{}/composer.json", manifest.dir)
        };
        for entry in manifest.entries {
            let prefix = entry.prefix.trim_end_matches('\\').to_string();
            if prefix.is_empty() {
                continue;
            }
            provided.push(Declaration {
                prefix: prefix.clone(),
                evidence: format!("{where_from} declares PHP namespace `{prefix}`"),
                origin: DeclarationOrigin::PhpNamespace { dirs: entry.paths },
            });
        }
    }

    // C# `.csproj` project namespaces.
    collect_csharp_providers(root, &csharp_projects, &mut provided, &mut gaps);

    // Maven `pom.xml` group/artifact providers.
    collect_maven_providers(root, &mut provided, &mut gaps);

    // Gradle `build.gradle` / `build.gradle.kts` / `settings.gradle` providers.
    collect_gradle_providers(root, &gradle_modules, &mut provided, &mut gaps);

    // C/C++ `CMakeLists.txt` and `include/` roots.
    collect_c_cpp_providers(root, &mut provided, &mut gaps);

    match std::fs::read_dir(root) {
        Err(error) => gaps.push(format!(
            "its root could not be listed for Python packages: {error}"
        )),
        Ok(entries) => {
            for entry in entries.flatten() {
                if !entry.path().is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name == "node_modules" || name == "target" {
                    continue;
                }
                if entry.path().join("__init__.py").is_file() {
                    provided.push(Declaration {
                        evidence: format!("{name}/__init__.py declares a Python package"),
                        prefix: name,
                        origin: DeclarationOrigin::PythonPackage {
                            base: String::new(),
                        },
                    });
                }
            }
        }
    }
    // A `src/` layout puts the package one level down, which is where this
    // repository's own `devcouncil` package lives. No `src/` is the ordinary
    // case; a `src/` that cannot be listed is a gap.
    match std::fs::read_dir(root.join("src")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => gaps.push(format!(
            "its src/ could not be listed for Python packages: {error}"
        )),
        Ok(entries) => {
            for entry in entries.flatten() {
                if entry.path().join("__init__.py").is_file() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    provided.push(Declaration {
                        evidence: format!("src/{name}/__init__.py declares a Python package"),
                        prefix: name,
                        origin: DeclarationOrigin::PythonPackage {
                            base: "src".to_string(),
                        },
                    });
                }
            }
        }
    }
    // No `package.json` is the ordinary case; one that will not read or parse
    // is a gap, never an absent name.
    let package_json = root.join("package.json");
    match std::fs::read_to_string(&package_json) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => gaps.push(format!("package.json could not be read: {error}")),
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Err(error) => gaps.push(format!(
                "package.json is not valid JSON ({error}), so the package it names is unknown"
            )),
            Ok(value) => {
                if let Some(name) = value
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .filter(|name| !name.is_empty())
                {
                    provided.push(Declaration {
                        prefix: name.to_string(),
                        // Repository-level evidence: a package name says the
                        // import lands in this checkout, not in which file.
                        evidence: format!(
                            "package.json declares the package `{name}` (repository-level evidence: it does not say which module)"
                        ),
                        origin: DeclarationOrigin::NpmPackage,
                    });
                }
            }
        },
    }

    provided.sort();
    provided.dedup();
    gaps.sort();
    gaps.dedup();
    Provided {
        declared: provided,
        rust_crates,
        gaps,
    }
}

/// Safely read a manifest file under `root`, refusing symlinks and returning `Ok(None)` when absent.
fn read_manifest_if_present(
    root: &std::path::Path,
    rel: &str,
    gaps: &mut Vec<String>,
) -> Option<String> {
    let full = root.join(rel);
    match std::fs::symlink_metadata(&full) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            gaps.push(format!("{rel} could not be inspected: {err}"));
            None
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                gaps.push(format!(
                    "{rel} was refused (symlink), so the packages or namespaces it declares are unknown"
                ));
                return None;
            }
            if !meta.is_file() {
                return None;
            }
            match std::fs::read_to_string(&full) {
                Ok(text) => Some(text),
                Err(err) => {
                    gaps.push(format!("{rel} could not be read: {err}"));
                    None
                }
            }
        }
    }
}

/// Parse `pnpm-workspace.yaml` `packages:` patterns and collect sub-package `package.json` names.
fn collect_pnpm_workspace_packages(
    root: &std::path::Path,
    provided: &mut Vec<Declaration>,
    gaps: &mut Vec<String>,
) {
    let Some(text) = read_manifest_if_present(root, "pnpm-workspace.yaml", gaps) else {
        return;
    };

    let mut patterns: Vec<String> = Vec::new();
    let mut in_packages = false;
    let mut saw_packages_key = false;
    let mut has_non_comment = false;

    for raw_line in text.lines() {
        let stripped_comment = strip_yaml_comment(raw_line);
        let trimmed = stripped_comment.trim();
        if trimmed.is_empty() {
            continue;
        }
        has_non_comment = true;
        if let Some(after_key) = trimmed.strip_prefix("packages:") {
            saw_packages_key = true;
            in_packages = true;
            let inline = after_key.trim();
            if inline.starts_with('[') {
                if !inline.ends_with(']') {
                    gaps.push(
                        "pnpm-workspace.yaml has an unclosed inline `packages:` array, so workspace sub-packages are unknown"
                            .to_string(),
                    );
                    return;
                }
                let inner = &inline[1..inline.len() - 1];
                for item in inner.split(',') {
                    if let Some(pat) = unquote_yaml_scalar(item.trim()) {
                        if !pat.is_empty() {
                            patterns.push(pat);
                        }
                    } else if !item.trim().is_empty() {
                        gaps.push(
                            "pnpm-workspace.yaml has a malformed entry in `packages:`, so workspace sub-packages are unknown"
                                .to_string(),
                        );
                        return;
                    }
                }
                in_packages = false;
            }
            continue;
        }
        if in_packages {
            if let Some(rest) = trimmed.strip_prefix('-') {
                let item = rest.trim();
                if let Some(pat) = unquote_yaml_scalar(item) {
                    if !pat.is_empty() {
                        patterns.push(pat);
                    }
                } else {
                    gaps.push(
                        "pnpm-workspace.yaml has a malformed list item under `packages:`, so workspace sub-packages are unknown"
                            .to_string(),
                    );
                    return;
                }
            } else if !raw_line.starts_with([' ', '\t']) && trimmed.contains(':') {
                in_packages = false;
            }
        }
    }

    if has_non_comment && !saw_packages_key {
        gaps.push(
            "pnpm-workspace.yaml does not declare a valid `packages:` key, so workspace sub-packages are unknown"
                .to_string(),
        );
        return;
    }

    let mut include_dirs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut exclude_dirs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for raw_pat in &patterns {
        let (is_neg, pat) = match raw_pat.strip_prefix('!') {
            Some(rest) => (true, rest.trim()),
            None => (false, raw_pat.trim()),
        };
        let norm = pat.trim_start_matches("./").trim_end_matches('/');
        if norm.is_empty() || norm.contains("..") {
            continue;
        }
        let mut matched = Vec::new();
        expand_workspace_dir_pattern(root, norm, &mut matched);
        for dir in matched {
            if is_neg {
                exclude_dirs.insert(dir);
            } else {
                include_dirs.insert(dir);
            }
        }
    }

    for dir in include_dirs {
        if exclude_dirs.contains(&dir) {
            continue;
        }
        let rel_pkg = if dir.is_empty() {
            "package.json".to_string()
        } else {
            format!("{dir}/package.json")
        };
        let Some(pkg_text) = read_manifest_if_present(root, &rel_pkg, gaps) else {
            continue;
        };
        match serde_json::from_str::<serde_json::Value>(&pkg_text) {
            Err(err) => gaps.push(format!(
                "{rel_pkg} is not valid JSON ({err}), so the workspace package it names is unknown"
            )),
            Ok(value) => {
                if let Some(name) = value
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .filter(|n| !n.is_empty())
                {
                    provided.push(Declaration {
                        prefix: name.to_string(),
                        evidence: format!(
                            "{rel_pkg} (via pnpm-workspace.yaml) declares workspace package `{name}`"
                        ),
                        origin: DeclarationOrigin::NpmWorkspacePackage { dir },
                    });
                }
            }
        }
    }
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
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

fn expand_workspace_dir_pattern(root: &std::path::Path, pattern: &str, out: &mut Vec<String>) {
    if let Some(prefix) = pattern.strip_suffix("/**") {
        collect_package_json_dirs_recursive(root, prefix, 0, 5, out);
    } else if pattern == "**" {
        collect_package_json_dirs_recursive(root, "", 0, 5, out);
    } else if let Some(prefix) = pattern.strip_suffix("/*") {
        let base = if prefix.is_empty() {
            root.to_path_buf()
        } else {
            root.join(prefix)
        };
        if let Ok(entries) = std::fs::read_dir(&base) {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name == "node_modules" || name == "target" {
                    continue;
                }
                let rel = join_rel(prefix, &name);
                if root.join(&rel).join("package.json").is_file() {
                    out.push(rel);
                }
            }
        }
    } else if !pattern.contains('*') && root.join(pattern).join("package.json").is_file() {
        out.push(pattern.to_string());
    }
}

fn collect_package_json_dirs_recursive(
    root: &std::path::Path,
    rel: &str,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<String>,
) {
    if depth > max_depth {
        return;
    }
    let dir = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    if !rel.is_empty() && dir.join("package.json").is_file() {
        out.push(rel.to_string());
    }
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            collect_package_json_dirs_recursive(
                root,
                &join_rel(rel, &name),
                depth + 1,
                max_depth,
                out,
            );
        }
    }
}

/// Extract `<RootNamespace>` / `<AssemblyName>` / file stem from C# `.csproj` manifests.
fn collect_csharp_providers(
    root: &std::path::Path,
    csharp_projects: &[devmap_extract::CSharpProjectManifest],
    provided: &mut Vec<Declaration>,
    gaps: &mut Vec<String>,
) {
    for csproj in csharp_projects {
        let mut malformed = false;
        for diag in &csproj.unmodelled_diagnostics {
            let lower = diag.to_ascii_lowercase();
            if lower.contains("malformed")
                || lower.contains("unclosed")
                || lower.contains("unbalanced")
                || lower.contains("empty")
                || lower.contains("root element")
            {
                malformed = true;
                gaps.push(format!(
                    "{} could not be parsed ({diag}), so the C# namespace it declares is unknown",
                    csproj.path
                ));
            }
        }
        if malformed {
            continue;
        }
        let Some(text) = read_manifest_if_present(root, &csproj.path, gaps) else {
            continue;
        };
        let stripped = strip_xml_comments(&text);
        let root_ns = extract_xml_tag(&stripped, "RootNamespace");
        let asm_name = extract_xml_tag(&stripped, "AssemblyName");
        let stem = std::path::Path::new(&csproj.path)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let mut namespaces: Vec<String> = Vec::new();
        if let Some(ns) = root_ns.filter(|s| !s.contains("$(")) {
            namespaces.push(ns);
        }
        if let Some(asm) = asm_name.filter(|s| !s.contains("$(")) {
            if !namespaces.contains(&asm) {
                namespaces.push(asm);
            }
        }
        if namespaces.is_empty() {
            if let Some(s) = stem {
                namespaces.push(s);
            }
        }
        for ns in namespaces {
            provided.push(Declaration {
                prefix: ns.clone(),
                evidence: format!("{} declares C# namespace `{ns}`", csproj.path),
                origin: DeclarationOrigin::CSharpProject {
                    dir: csproj.dir.clone(),
                },
            });
        }
    }
}

/// Extract Maven `<groupId>` providers from `pom.xml` (root and `<modules>` sub-modules).
fn collect_maven_providers(
    root: &std::path::Path,
    provided: &mut Vec<Declaration>,
    gaps: &mut Vec<String>,
) {
    let mut visited = std::collections::BTreeSet::new();
    collect_maven_pom_recursive(root, "", 0, 4, &mut visited, provided, gaps);
}

fn collect_maven_pom_recursive(
    root: &std::path::Path,
    dir: &str,
    depth: usize,
    max_depth: usize,
    visited: &mut std::collections::BTreeSet<String>,
    provided: &mut Vec<Declaration>,
    gaps: &mut Vec<String>,
) {
    if depth > max_depth || !visited.insert(dir.to_string()) {
        return;
    }
    let rel_pom = if dir.is_empty() {
        "pom.xml".to_string()
    } else {
        format!("{dir}/pom.xml")
    };
    let Some(text) = read_manifest_if_present(root, &rel_pom, gaps) else {
        return;
    };
    let stripped = strip_xml_comments(&text);
    if !stripped.contains("<project") || !stripped.contains("</project>") {
        gaps.push(format!(
            "{rel_pom} is not valid Maven XML (missing `<project>` root), so the groupId it declares is unknown"
        ));
        return;
    }

    let parent_group =
        extract_xml_block(&stripped, "parent").and_then(|block| extract_xml_tag(block, "groupId"));
    let mut own_xml = stripped.clone();
    for block_tag in [
        "parent",
        "dependencies",
        "dependencyManagement",
        "build",
        "plugins",
        "pluginManagement",
        "profiles",
    ] {
        own_xml = strip_xml_blocks(&own_xml, block_tag);
    }
    let group_id = extract_xml_tag(&own_xml, "groupId").or(parent_group);
    if group_id.is_none()
        && (own_xml.contains("<groupId>")
            || own_xml.contains("<groupId ")
            || stripped.contains("<groupId>") && !stripped.contains("</groupId>"))
    {
        gaps.push(format!(
            "{rel_pom} has an unclosed `<groupId>` tag, so the Maven groupId it declares is unknown"
        ));
    }
    if let Some(group) = group_id
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty() && !g.contains("${"))
    {
        provided.push(Declaration {
            prefix: group.to_string(),
            evidence: format!("{rel_pom} declares Maven groupId `{group}`"),
            origin: DeclarationOrigin::JvmPackage {
                dir: dir.to_string(),
            },
        });
    }

    if let Some(modules_block) = extract_xml_block(&own_xml, "modules") {
        for module in extract_all_xml_tags(modules_block, "module") {
            let clean = module.trim().trim_start_matches("./").trim_end_matches('/');
            if clean.is_empty() || clean.starts_with('/') || clean.contains("..") {
                continue;
            }
            let sub_dir = join_rel(dir, clean);
            collect_maven_pom_recursive(
                root,
                &sub_dir,
                depth + 1,
                max_depth,
                visited,
                provided,
                gaps,
            );
        }
    }
}

/// Extract Gradle `group` and `rootProject.name` providers from `build.gradle(.kts)` and `settings.gradle(.kts)`.
fn collect_gradle_providers(
    root: &std::path::Path,
    gradle_modules: &[devmap_extract::GradleSettings],
    provided: &mut Vec<Declaration>,
    gaps: &mut Vec<String>,
) {
    let mut candidate_dirs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    candidate_dirs.insert(String::new());
    for settings in gradle_modules {
        candidate_dirs.insert(settings.dir.clone());
        for module in &settings.modules {
            let clean = module.trim().trim_start_matches("./").trim_end_matches('/');
            if !clean.is_empty() && !clean.contains("..") {
                candidate_dirs.insert(join_rel(&settings.dir, clean));
            }
        }
    }

    for dir in candidate_dirs {
        for filename in ["build.gradle.kts", "build.gradle"] {
            let rel = if dir.is_empty() {
                filename.to_string()
            } else {
                format!("{dir}/{filename}")
            };
            let Some(text) = read_manifest_if_present(root, &rel, gaps) else {
                continue;
            };
            let (groups, malformed) = parse_gradle_groups(&text);
            if malformed {
                gaps.push(format!(
                    "{rel} has an unterminated string literal in `group`, so the Gradle group it declares is unknown"
                ));
            }
            for group in groups {
                provided.push(Declaration {
                    prefix: group.clone(),
                    evidence: format!("{rel} declares Gradle group `{group}`"),
                    origin: DeclarationOrigin::JvmPackage { dir: dir.clone() },
                });
            }
        }
        for filename in ["settings.gradle.kts", "settings.gradle"] {
            let rel = if dir.is_empty() {
                filename.to_string()
            } else {
                format!("{dir}/{filename}")
            };
            let Some(text) = read_manifest_if_present(root, &rel, gaps) else {
                continue;
            };
            if let Some(root_name) = parse_gradle_root_project_name(&text) {
                provided.push(Declaration {
                    prefix: root_name.clone(),
                    evidence: format!("{rel} declares Gradle rootProject.name `{root_name}`"),
                    origin: DeclarationOrigin::JvmPackage { dir: dir.clone() },
                });
            }
        }
    }
}

fn parse_gradle_groups(text: &str) -> (Vec<String>, bool) {
    let mut groups = Vec::new();
    let mut malformed = false;
    for line in text.lines() {
        let trimmed = line.split("//").next().unwrap_or(line).trim();
        let rest = if let Some(r) = trimmed.strip_prefix("group") {
            r
        } else {
            continue;
        };
        if !rest.starts_with([' ', '\t', '=']) {
            continue;
        }
        let after = rest.trim_start().trim_start_matches('=').trim_start();
        if let Some(val) = extract_quoted_prefix(after) {
            if !val.is_empty() && !val.contains('$') {
                groups.push(val);
            }
        } else if after.starts_with('"') || after.starts_with('\'') {
            malformed = true;
        }
    }
    (groups, malformed)
}

fn parse_gradle_root_project_name(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.split("//").next().unwrap_or(line).trim();
        if let Some(rest) = trimmed.strip_prefix("rootProject.name") {
            let after = rest.trim_start().trim_start_matches('=').trim_start();
            if let Some(val) = extract_quoted_prefix(after) {
                if !val.is_empty() && !val.contains('$') {
                    return Some(val);
                }
            }
        }
    }
    None
}

fn extract_quoted_prefix(s: &str) -> Option<String> {
    let quote = s.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &s[1..];
    let end = rest.find(quote)?;
    Some(rest[..end].trim().to_string())
}

/// Extract C/C++ providers from `CMakeLists.txt` (`project(...)`) and `include/<subdir>/` roots.
fn collect_c_cpp_providers(
    root: &std::path::Path,
    provided: &mut Vec<Declaration>,
    gaps: &mut Vec<String>,
) {
    if let Some(text) = read_manifest_if_present(root, "CMakeLists.txt", gaps) {
        let mut saw_unclosed = false;
        let mut project_names = Vec::new();
        // Strip `#` comments line-by-line while preserving tokens.
        let cleaned: String = text
            .lines()
            .map(|l| l.split('#').next().unwrap_or(l))
            .collect::<Vec<_>>()
            .join("\n");
        let lower = cleaned.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let mut pos = 0usize;
        while let Some(offset) = lower[pos..].find("project") {
            let start = pos + offset;
            let after_kw = start + "project".len();
            pos = after_kw;
            let boundary_before = start == 0
                || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
            if !boundary_before {
                continue;
            }
            let mut cursor = after_kw;
            while bytes.get(cursor).is_some_and(|b| b.is_ascii_whitespace()) {
                cursor += 1;
            }
            if bytes.get(cursor) != Some(&b'(') {
                continue;
            }
            cursor += 1;
            let Some(close_rel) = cleaned[cursor..].find(')') else {
                saw_unclosed = true;
                break;
            };
            let args = cleaned[cursor..cursor + close_rel].trim();
            if let Some(first_tok) = args.split_whitespace().next() {
                let name = first_tok.trim_matches('"').trim_matches('\'');
                if !name.is_empty() && !name.contains('$') {
                    project_names.push(name.to_string());
                }
            }
            pos = cursor + close_rel + 1;
        }
        if saw_unclosed {
            gaps.push(
                "CMakeLists.txt has an unclosed `project(` call, so the C/C++ project name is unknown"
                    .to_string(),
            );
        }
        for name in project_names {
            provided.push(Declaration {
                prefix: name.clone(),
                evidence: format!("CMakeLists.txt declares CMake project `{name}`"),
                origin: DeclarationOrigin::CIncludeRoot { dir: String::new() },
            });
        }
    }

    // Scan `include/` root for header namespace subdirectories (e.g. `include/mycore/api.h`).
    let include_dir = root.join("include");
    match std::fs::read_dir(&include_dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => gaps.push(format!(
            "its include/ directory could not be listed for C/C++ header roots: {err}"
        )),
        Ok(entries) => {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                provided.push(Declaration {
                    prefix: name.clone(),
                    evidence: format!("include/{name}/ declares a C/C++ header root"),
                    origin: DeclarationOrigin::CIncludeRoot { dir: String::new() },
                });
            }
        }
    }
}

fn strip_xml_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        if let Some(end) = rest[start + 4..].find("-->") {
            rest = &rest[start + 4 + end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn strip_xml_blocks(input: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find(&open) {
        let after_open = start + open.len();
        let valid_boundary = rest
            .as_bytes()
            .get(after_open)
            .is_some_and(|b| matches!(b, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/'));
        if !valid_boundary {
            out.push_str(&rest[..after_open]);
            rest = &rest[after_open..];
            continue;
        }
        out.push_str(&rest[..start]);
        if let Some(end) = rest[after_open..].find(&close) {
            rest = &rest[after_open + end + close.len()..];
        } else {
            rest = &rest[after_open..];
            break;
        }
    }
    out.push_str(rest);
    out
}

fn extract_xml_block<'a>(input: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = input.find(&open)? + open.len();
    let end = input[start..].find(&close)?;
    Some(&input[start..start + end])
}

fn extract_xml_tag(input: &str, tag: &str) -> Option<String> {
    extract_all_xml_tags(input, tag).into_iter().next()
}

fn extract_all_xml_tags(input: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = input;
    while let Some(start) = rest.find(&open) {
        let after_open = start + open.len();
        let Some(next_byte) = rest.as_bytes().get(after_open) else {
            break;
        };
        if !matches!(next_byte, b'>' | b' ' | b'\t' | b'\r' | b'\n') {
            rest = &rest[after_open..];
            continue;
        }
        let Some(gt) = rest[after_open..].find('>') else {
            break;
        };
        let content_start = after_open + gt + 1;
        let Some(end) = rest[content_start..].find(&close) else {
            break;
        };
        let value = rest[content_start..content_start + end].trim();
        if !value.is_empty() {
            out.push(value.to_string());
        }
        rest = &rest[content_start + end + close.len()..];
    }
    out
}

/// A Cargo `path` dependency of one crate that lands in another registered
/// repository.
struct RustPathLink {
    /// Repo-relative directory of the depending crate.
    crate_dir: String,
    /// The names the crate's code may spell the dependency by: the entry's key,
    /// and — unless `package = ".."` renamed it — the target crate's `[lib]
    /// name`, which is what Cargo exposes when nothing renames it.
    spellings: Vec<String>,
    to_repo: String,
    /// The target crate's directory, relative to `to_repo`'s root.
    target_dir: String,
    evidence: String,
}

/// Which registered repository an import names, and the declaration that says
/// so.
///
/// The one owner of that question. [`link_candidates`] and
/// `federate_impact` both ask it, so they cannot disagree about whether
/// `use gusset_core::…` reaches gusset — and they did: `links` knew Go and
/// Python only, while `federate` kept its own copy that also matched a root
/// `Cargo.toml` `[package] name` and dropped every read error.
///
/// Two kinds of evidence, each one a toolchain resolves by:
///
/// - a module another repository declares that the specifier names or sits
///   beneath ([`specifier_matches`]);
/// - for a Rust file, a `path` dependency of the file's own crate, spelled by
///   the specifier's first segment, whose path resolves into another
///   repository's root. Anchored where Cargo anchors it: at the manifest that
///   wrote the `path`, which for `workspace = true` is the workspace root.
///
/// A Rust crate *name* is never evidence. DevCouncil's `gusset-engine`
/// builds a library called `gusset`, the same name as the gusset repository's
/// crate, and any repository may publish a crate that shares a crates.io
/// dependency's name; matching on names would link both.
/// How much of a provider repository an import's evidence reaches — the
/// files in it that the import could be naming.
///
/// `federate impact` credits a call to a definition only when the defining
/// file is among them: importing `lib/flags` proves nothing about a symbol in
/// `lib/store`, and scoring it as though it did put a 0.85 on an unrelated
/// call.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Reach {
    /// The files directly in this repo-relative directory: a Go package.
    Package(String),
    /// A Python module: `<path>.py`, or anything under `<path>/` (a package,
    /// whose `__init__` may re-export from its submodules).
    Module(String),
    /// Everything under this repo-relative directory: a Rust crate, JS/TS
    /// workspace sub-package, JVM module, C# project, or C/C++ project.
    Subtree(String),
    /// Everything under any of these repo-relative directories: a Swift target
    /// or PHP PSR-4/PSR-0 namespace mapped to one or more source roots.
    Subtrees(Vec<String>),
    /// Anywhere in the repository: a `package.json` name says no more.
    Repository,
}

impl Reach {
    /// Whether the repo-relative `file` is one the import could be naming.
    pub(crate) fn reaches(&self, file: &str) -> bool {
        match self {
            Reach::Package(dir) => file.rsplit_once('/').map_or("", |(parent, _)| parent) == dir,
            Reach::Module(path) => {
                file.strip_suffix(".py") == Some(path.as_str())
                    || file
                        .strip_prefix(path.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            }
            Reach::Subtree(dir) => {
                dir.is_empty()
                    || file
                        .strip_prefix(dir.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            }
            Reach::Subtrees(dirs) => {
                dirs.is_empty()
                    || dirs.iter().any(|dir| {
                        dir.is_empty()
                            || file == dir
                            || file
                                .strip_prefix(dir.as_str())
                                .is_some_and(|rest| rest.starts_with('/'))
                    })
            }
            Reach::Repository => true,
        }
    }
}

/// One repository an import reaches, the evidence, and how far into it.
#[derive(Debug, Clone)]
pub(crate) struct Provision<'s> {
    pub(crate) repo: &'s str,
    pub(crate) evidence: &'s str,
    pub(crate) reach: Reach,
}

fn join_rel(base: &str, rest: &str) -> String {
    match (base.is_empty(), rest.is_empty()) {
        (true, _) => rest.to_string(),
        (_, true) => base.to_string(),
        _ => format!("{base}/{rest}"),
    }
}

pub(crate) struct ImportProviders {
    /// `(repo, declaration)`.
    declared: Vec<(String, Declaration)>,
    /// Per depending repository: its Rust packages, and the path dependencies
    /// among them that cross into another registered repository.
    rust: std::collections::BTreeMap<
        String,
        (Vec<devmap_extract::RustCrateManifest>, Vec<RustPathLink>),
    >,
    /// What could not be read while collecting, per repository.
    pub(crate) gaps: Vec<crate::workspace::RepoUnavailable>,
}

/// `path` with `.` and `..` removed by spelling alone, for a path that may not
/// exist (a dependency whose checkout is missing must still be placed).
fn lexical(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The canonical path when it exists, else the lexical one. Both sides of a
/// containment test go through this, so `/var` and `/private/var` compare as
/// the same directory.
fn settled(path: &std::path::Path) -> std::path::PathBuf {
    let lexical = lexical(path);
    lexical.canonicalize().unwrap_or(lexical)
}

impl ImportProviders {
    /// Read what each `(name, root)` declares. Nothing here opens a store.
    #[cfg(test)]
    pub(crate) fn collect<'a>(
        repos: impl IntoIterator<Item = (&'a str, &'a std::path::Path)>,
    ) -> Self {
        let empty = std::collections::BTreeMap::new();
        Self::collect_with_cache(repos, &empty)
    }

    /// Like [`Self::collect`], reusing preloaded [`Provided`] declarations from
    /// `.devmap/workspace_index.sqlite` for repositories whose live stamp
    /// matched and falling back to live [`provided_modules`] for the rest.
    pub(crate) fn collect_with_cache<'a>(
        repos: impl IntoIterator<Item = (&'a str, &'a std::path::Path)>,
        cached_provided: &std::collections::BTreeMap<&str, Provided>,
    ) -> Self {
        use crate::workspace::RepoUnavailable;
        let repos: Vec<(&str, &std::path::Path)> = repos.into_iter().collect();
        let roots: Vec<(&str, std::path::PathBuf)> = repos
            .iter()
            .map(|(name, root)| (*name, settled(root)))
            .collect();
        // The registered repository a path lies in: the deepest root holding
        // it, so a repository nested inside another is not taken for its host.
        let owner = |target: &std::path::Path| -> Option<&str> {
            roots
                .iter()
                .filter(|(_, root)| target.starts_with(root))
                .max_by_key(|(_, root)| root.components().count())
                .map(|(name, _)| *name)
        };

        let mut declared = Vec::new();
        let mut gaps = Vec::new();
        // Every repository is read before any link is drawn: a link needs the
        // *target's* crates, to learn the `[lib] name` the code spells.
        let mut read: Vec<(
            &str,
            &std::path::Path,
            Vec<devmap_extract::RustCrateManifest>,
        )> = Vec::new();
        for (name, root) in &repos {
            let Provided {
                declared: modules,
                rust_crates,
                gaps: repo_gaps,
            } = cached_provided
                .get(*name)
                .cloned()
                .unwrap_or_else(|| provided_modules(root));
            gaps.extend(repo_gaps.into_iter().map(|reason| RepoUnavailable {
                repo: (*name).to_string(),
                reason,
            }));
            declared.extend(
                modules
                    .into_iter()
                    .map(|declaration| ((*name).to_string(), declaration)),
            );
            read.push((name, root, rust_crates));
        }
        // `target` relative to repository `repo`'s root.
        let relative_in = |repo: &str, target: &std::path::Path| -> Option<String> {
            let (_, root) = roots.iter().find(|(name, _)| *name == repo)?;
            let rel = target.strip_prefix(root).ok()?;
            Some(rel.to_string_lossy().replace('\\', "/"))
        };
        // The library names of the crate in directory `rel` of repository `repo`.
        let target_names = |repo: &str, rel: &str| -> Vec<String> {
            let Some((_, _, crates)) = read.iter().find(|(name, _, _)| *name == repo) else {
                return Vec::new();
            };
            crates
                .iter()
                .find(|krate| krate.dir == rel)
                .map(|krate| krate.names.clone())
                .unwrap_or_default()
        };

        let mut rust = std::collections::BTreeMap::new();
        for (name, root, rust_crates) in &read {
            let mut links = Vec::new();
            for krate in rust_crates {
                for dependency in &krate.dependencies {
                    let Some(dep_path) = &dependency.path else {
                        continue;
                    };
                    let target = settled(&root.join(&dep_path.base).join(&dep_path.path));
                    let Some(to_repo) = owner(&target) else {
                        continue;
                    };
                    if to_repo == *name {
                        continue;
                    }
                    let declaring = if dep_path.base.is_empty() {
                        "Cargo.toml".to_string()
                    } else {
                        format!("{}/Cargo.toml", dep_path.base)
                    };
                    // The key as Rust spells it (`-` read as `_`), not quoted
                    // from the manifest, which may write `ojas-core`.
                    let package = dependency
                        .package
                        .as_deref()
                        .map(|package| format!(" (package `{package}`)"))
                        .unwrap_or_default();
                    let entry = format!(
                        "the dependency `{}`{package} at path \"{}\"",
                        dependency.name, dep_path.path
                    );
                    let target_dir = relative_in(to_repo, &target).unwrap_or_default();
                    let mut spellings = vec![dependency.name.clone()];
                    if dependency.package.is_none() {
                        spellings.extend(target_names(to_repo, &target_dir));
                    }
                    spellings.sort();
                    spellings.dedup();
                    let evidence = if dep_path.inherited {
                        let member = if krate.dir.is_empty() {
                            "Cargo.toml".to_string()
                        } else {
                            format!("{}/Cargo.toml", krate.dir)
                        };
                        format!(
                            "{member} inherits {entry} from {declaring} [workspace.dependencies], which resolves into `{to_repo}`"
                        )
                    } else {
                        format!("{declaring} declares {entry}, which resolves into `{to_repo}`")
                    };
                    links.push(RustPathLink {
                        crate_dir: krate.dir.clone(),
                        spellings,
                        to_repo: to_repo.to_string(),
                        target_dir,
                        evidence,
                    });
                }
            }
            rust.insert((*name).to_string(), (rust_crates.clone(), links));
        }
        Self {
            declared,
            rust,
            gaps,
        }
    }

    /// Every registered repository other than `from_repo` that the import
    /// `specifier` in `from_file` reaches, each with its evidence and how far
    /// into the repository it reaches.
    pub(crate) fn providers_of<'s>(
        &'s self,
        from_repo: &str,
        from_file: &str,
        specifier: &str,
    ) -> Vec<Provision<'s>> {
        // A top-level Python package the importing repository declares itself
        // is its own: Python finds the project's copy before any other. Go
        // module paths and npm names are unique by construction, so only the
        // Python origin needs this.
        let own_python = |prefix: &str| {
            self.declared.iter().any(|(repo, declaration)| {
                repo == from_repo
                    && declaration.prefix == prefix
                    && matches!(declaration.origin, DeclarationOrigin::PythonPackage { .. })
            })
        };
        let mut out: Vec<Provision<'s>> = self
            .declared
            .iter()
            .filter(|(repo, declaration)| {
                repo != from_repo
                    && specifier_matches(specifier, &declaration.prefix)
                    && !(matches!(declaration.origin, DeclarationOrigin::PythonPackage { .. })
                        && own_python(&declaration.prefix))
            })
            .map(|(repo, declaration)| {
                // `specifier_matches` admits only the prefix itself or a
                // segment beneath it, so the remainder starts at a separator.
                let rest = &specifier[declaration.prefix.len()..];
                let reach = match &declaration.origin {
                    DeclarationOrigin::GoModule { dir } => {
                        Reach::Package(join_rel(dir, rest.trim_start_matches('/')))
                    }
                    DeclarationOrigin::PythonPackage { base } => Reach::Module(join_rel(
                        base,
                        &format!("{}{}", declaration.prefix, rest.replace('.', "/")),
                    )),
                    DeclarationOrigin::NpmPackage => Reach::Repository,
                    DeclarationOrigin::NpmWorkspacePackage { dir }
                    | DeclarationOrigin::JvmPackage { dir }
                    | DeclarationOrigin::CSharpProject { dir }
                    | DeclarationOrigin::CIncludeRoot { dir } => Reach::Subtree(dir.clone()),
                    DeclarationOrigin::SwiftModule { dirs }
                    | DeclarationOrigin::PhpNamespace { dirs } => Reach::Subtrees(dirs.clone()),
                };
                Provision {
                    repo: repo.as_str(),
                    evidence: declaration.evidence.as_str(),
                    reach,
                }
            })
            .collect();
        if from_file.ends_with(".rs") {
            if let Some((crates, links)) = self.rust.get(from_repo) {
                let first = specifier
                    .trim_start_matches("::")
                    .split("::")
                    .next()
                    .unwrap_or_default();
                if let Some(krate) = devmap_extract::owning_rust_crate(crates, from_file) {
                    out.extend(
                        links
                            .iter()
                            .filter(|link| {
                                link.crate_dir == krate.dir
                                    && link.spellings.iter().any(|spelling| spelling == first)
                            })
                            .map(|link| Provision {
                                repo: link.to_repo.as_str(),
                                evidence: link.evidence.as_str(),
                                reach: Reach::Subtree(link.target_dir.clone()),
                            }),
                    );
                }
            }
        }
        out
    }

    /// Prefix patterns that could match an import from `from_repo` into any
    /// repository matching `target_repo_filter`, for indexed SQL range scans.
    pub(crate) fn prefix_filter_for(
        &self,
        from_repo: &str,
        target_repo_filter: impl Fn(&str) -> bool,
    ) -> crate::workspace_index::ImportPrefixFilter {
        let mut module_prefixes: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for (repo, decl) in &self.declared {
            if repo != from_repo && target_repo_filter(repo) && !decl.prefix.is_empty() {
                module_prefixes.insert(decl.prefix.clone());
            }
        }
        let mut rust_spellings: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        if let Some((_, links)) = self.rust.get(from_repo) {
            for link in links {
                if link.to_repo != from_repo && target_repo_filter(&link.to_repo) {
                    for spelling in &link.spellings {
                        if !spelling.is_empty() {
                            rust_spellings.insert(spelling.clone());
                        }
                    }
                }
            }
        }
        crate::workspace_index::ImportPrefixFilter {
            module_prefixes: module_prefixes.into_iter().collect(),
            rust_spellings: rust_spellings.into_iter().collect(),
        }
    }
}

/// Whether `specifier` is satisfied by a module named `prefix`.
///
/// Exact, or a path segment beneath it. `manvi/dc/store` is provided by
/// `manvi`; `manvibench` is not, and matching on a bare `starts_with` would
/// claim it is.
pub(super) fn specifier_matches(specifier: &str, prefix: &str) -> bool {
    if specifier == prefix {
        return true;
    }
    specifier.strip_prefix(prefix).is_some_and(|rest| {
        rest.starts_with('/') || rest.starts_with('.') || rest.starts_with('\\')
    })
}

/// Imports in one repository that another repository declares the module for.
///
/// Reported as *candidates*. A matching module path is strong evidence — for Go
/// it is how the compiler resolves the import — but this does not verify that
/// the imported symbol exists in the target, and it cannot tell a local
/// checkout from a published copy at a different version. Calling these
/// resolved edges would put an unverified claim in the graph beside verified
/// ones.
pub fn link_candidates(
    workspace: &crate::federate::OpenedWorkspace,
) -> anyhow::Result<crate::workspace::LinkCandidates> {
    use crate::workspace::{LinkCandidate, LinkKind, RepoUnavailable};
    use devmap_extract::model::ReferenceKind;

    // Open the materialized workspace index cache strictly read-only if present
    // and valid; any missing, refused, or stale repo falls back to live reads.
    let cache_reader =
        crate::workspace_index::WorkspaceIndexReader::open_read_only(workspace.manifest_path());

    // Open each admitted repository first (in parallel) so we can verify its
    // live `(resolved_root, db_path, generation_id, pending_count)` stamp
    // against `workspace_index.sqlite` and reuse cached `Provided` declarations
    // without walking every repository's directory tree for manifests.
    let opened_entries = workspace.map_entries_parallel(|entry| workspace.open_entry(entry));

    let mut cached_provided: std::collections::BTreeMap<&str, Provided> =
        std::collections::BTreeMap::new();
    if let Some(reader) = &cache_reader {
        for (entry, opened_res) in workspace.entries.iter().zip(&opened_entries) {
            if entry.admitted_root.is_none() {
                continue;
            }
            if let Ok(opened) = opened_res {
                let repo_name = entry.spec.name.as_str();
                if reader
                    .repo_stamp_matches(
                        repo_name,
                        &opened.resolved_root,
                        &opened.db_path,
                        opened.latest_generation,
                        opened.pending_count,
                    )
                    .is_some()
                {
                    if let Some(provided) = reader.repo_provided(repo_name) {
                        cached_provided.insert(repo_name, provided);
                    }
                }
            }
        }
    }

    // What each repository provides, and what of that could not be read.
    // Only an admitted root is read from disk: a root confinement or the
    // symlink guard refused is never walked for its manifests either.
    let providers = ImportProviders::collect_with_cache(
        workspace.entries.iter().filter_map(|entry| {
            entry
                .admitted_root
                .as_deref()
                .map(|root| (entry.spec.name.as_str(), root))
        }),
        &cached_provided,
    );
    let mut coverage_gaps: Vec<RepoUnavailable> = providers.gaps.clone();
    let mut stale: Vec<RepoUnavailable> = Vec::new();
    let mut candidates: Vec<LinkCandidate> = Vec::new();

    // One repository at a time: its extractions are read, reduced to the small
    // records below, and dropped before the next store opens. Holding every
    // repository's extractions at once peaked at 4 GB over a 21-repository
    // registry. Import links need only the providers, which are already known;
    // entry-name links need every repository's entry points, so the strings
    // that might name one are kept and resolved at the end.
    let mut entry_points: std::collections::BTreeMap<String, Vec<(String, String, String)>> =
        std::collections::BTreeMap::new();
    // `(repo, file, name, from_symbol)` for each string that may name a Metal
    // entry point.
    let mut entry_names: Vec<(String, String, String, Option<String>)> = Vec::new();

    // The reader holds one SQLite connection, which is `Send` but not `Sync`,
    // so the parallel workers below share it through a mutex.
    let cache_lock = std::sync::Mutex::new(cache_reader);
    let mut cached_repos: Vec<String> = Vec::new();

    enum LinkEntryOutcome {
        Gap {
            stale: Option<RepoUnavailable>,
            gap: RepoUnavailable,
        },
        Cached {
            stale: Option<RepoUnavailable>,
            candidates: Vec<LinkCandidate>,
            entry_points: Vec<(String, String, String, String)>,
        },
        Examined {
            stale: Option<RepoUnavailable>,
            candidates: Vec<LinkCandidate>,
            entry_points: Vec<(String, String, String, String)>,
            entry_names: Vec<(String, String, String, Option<String>)>,
        },
    }

    // Stream each repository's extractions one row at a time across bounded
    // parallel workers, keeping only matching imports, Metal entry points, and
    // entry-name references while dropping the rest of each `Extraction`
    // immediately. A repository whose cached stamp matches is answered from the
    // workspace index instead. Outcomes are aggregated in deterministic
    // manifest order.
    let opened_slots: Vec<
        std::sync::Mutex<
            Option<Result<crate::federate::OpenedRepo, crate::federate::FederatedDegradedRepo>>,
        >,
    > = opened_entries
        .into_iter()
        .map(|item| std::sync::Mutex::new(Some(item)))
        .collect();
    let outcomes = workspace.map_entries_parallel(|entry| {
        let repo_name = entry.spec.name.as_str();
        let entry_idx = workspace
            .entries
            .iter()
            .position(|candidate| std::ptr::eq(candidate, entry))
            .expect("entry belongs to workspace");
        // A repository whose store is missing, refused or will not open
        // contributes no imports. Recorded, as `workspace_search` records it:
        // this was a `let Ok(Some(..)) else continue`, and a workspace answer
        // assembled from a subset read exactly like the whole.
        let opened = match opened_slots[entry_idx]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("each entry visited once")
        {
            Ok(opened) => opened,
            Err(refused) => {
                let unread = if entry.admitted_root.is_some() {
                    "so none of its imports were examined"
                } else {
                    "so neither its imports nor the modules it declares were examined"
                };
                return LinkEntryOutcome::Gap {
                    stale: None,
                    gap: RepoUnavailable {
                        repo: repo_name.to_string(),
                        reason: format!("{}, {unread}", refused.degraded_reason),
                    },
                };
            }
        };
        let repo_stale = opened
            .staleness_reason
            .as_ref()
            .map(|reason| RepoUnavailable {
                repo: repo_name.to_string(),
                reason: reason.clone(),
            });

        // Cache-hit fast path: verify the cached stamp matches this admitted
        // repository's live (root, db, generation_id, pending_count) and query
        // only matching cross-repo imports + Metal entry points from SQLite
        // without opening or decompressing `file_payloads` in the sibling store.
        {
            let guard = cache_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let cache_hit = guard.as_ref().and_then(|reader| {
                reader
                    .repo_stamp_matches(
                        repo_name,
                        &opened.resolved_root,
                        &opened.db_path,
                        opened.latest_generation,
                        opened.pending_count,
                    )
                    .map(|_| reader)
            });
            if let Some(reader) = cache_hit {
                let prefix_filter = providers.prefix_filter_for(repo_name, |_| true);
                if let (Ok(cached_eps), Ok(cached_imports)) = (
                    reader.metal_entry_points(repo_name),
                    reader.imports_matching_prefixes(repo_name, &prefix_filter),
                ) {
                    let mut repo_candidates: Vec<LinkCandidate> = Vec::new();
                    let repo_entry_points: Vec<(String, String, String, String)> = cached_eps
                        .into_iter()
                        .map(|(file_path, name, qualified_name)| {
                            (name, repo_name.to_string(), file_path, qualified_name)
                        })
                        .collect();
                    for item in cached_imports {
                        let specifier = item.import.module_specifier.trim();
                        if specifier.is_empty() || specifier.starts_with('.') {
                            continue;
                        }
                        for Provision {
                            repo: to_repo,
                            evidence,
                            ..
                        } in providers.providers_of(repo_name, &item.file_path, specifier)
                        {
                            repo_candidates.push(LinkCandidate {
                                kind: LinkKind::Import,
                                from_repo: repo_name.to_string(),
                                from_file: item.file_path.clone(),
                                module_specifier: specifier.to_string(),
                                to_repo: to_repo.to_string(),
                                evidence: evidence.to_string(),
                                from_symbol: None,
                                to_symbol: None,
                            });
                        }
                    }
                    return LinkEntryOutcome::Cached {
                        stale: repo_stale,
                        candidates: repo_candidates,
                        entry_points: repo_entry_points,
                    };
                }
            }
        }

        // A store that opens but whose extractions will not decode is the same
        // kind of hole as one that will not open. `?` here failed the whole
        // workspace answer for one damaged repository, discarding the links
        // every healthy repository had.
        let mut repo_candidates: Vec<LinkCandidate> = Vec::new();
        let mut repo_entry_points: Vec<(String, String, String, String)> = Vec::new();
        let mut repo_entry_names: Vec<(String, String, String, Option<String>)> = Vec::new();
        let visited = workspace.visit_extractions(&opened, |extraction| {
            for symbol in extraction.metal_entry_points() {
                repo_entry_points.push((
                    symbol.name.clone(),
                    repo_name.to_string(),
                    extraction.file_path.clone(),
                    symbol.qualified_name.clone(),
                ));
            }
            for reference in &extraction.references {
                if reference.kind != ReferenceKind::EntryName {
                    continue;
                }
                let from_symbol = reference.enclosing_symbol.clone().or_else(|| {
                    reference
                        .assigned_to
                        .as_ref()
                        .map(|binding| format!("{}::{binding}", extraction.file_path))
                });
                repo_entry_names.push((
                    repo_name.to_string(),
                    extraction.file_path.clone(),
                    reference.name.clone(),
                    from_symbol,
                ));
            }
            for import in &extraction.imports {
                // A Python module loaded by file path names a file beside its
                // loader, never a module another repository provides — and
                // `scripts/x.py` would otherwise match a provider of `scripts`.
                if import.path_load.is_some() {
                    continue;
                }
                let specifier = import.module_specifier.trim();
                if specifier.is_empty() || specifier.starts_with('.') {
                    continue;
                }
                // A repository importing its own module is not a
                // cross-repository link; `providers_of` never offers it.
                for Provision {
                    repo: to_repo,
                    evidence,
                    ..
                } in providers.providers_of(repo_name, &extraction.file_path, specifier)
                {
                    repo_candidates.push(LinkCandidate {
                        kind: LinkKind::Import,
                        from_repo: repo_name.to_string(),
                        from_file: extraction.file_path.clone(),
                        module_specifier: specifier.to_string(),
                        to_repo: to_repo.to_string(),
                        evidence: evidence.to_string(),
                        from_symbol: None,
                        to_symbol: None,
                    });
                }
            }
        });
        if let Err(unread) = visited {
            let reason = match unread {
                crate::federate::ExtractionsUnread::Failed(error) => format!(
                    "stored extractions at {} could not be read ({error}), so none of its imports were examined",
                    opened.db_path.display()
                ),
                crate::federate::ExtractionsUnread::Stopped(why) => format!(
                    "not examined: {why} while its extractions were being read, so none of its imports were examined"
                ),
            };
            return LinkEntryOutcome::Gap {
                stale: repo_stale,
                gap: RepoUnavailable {
                    repo: repo_name.to_string(),
                    reason,
                },
            };
        }
        LinkEntryOutcome::Examined {
            stale: repo_stale,
            candidates: repo_candidates,
            entry_points: repo_entry_points,
            entry_names: repo_entry_names,
        }
    });

    let cache_reader = cache_lock
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    for (entry, outcome) in workspace.entries.iter().zip(outcomes) {
        match outcome {
            LinkEntryOutcome::Gap {
                stale: repo_stale,
                gap,
            } => {
                if let Some(row) = repo_stale {
                    stale.push(row);
                }
                coverage_gaps.push(gap);
            }
            LinkEntryOutcome::Cached {
                stale: repo_stale,
                candidates: repo_candidates,
                entry_points: repo_entry_points,
            } => {
                if let Some(row) = repo_stale {
                    stale.push(row);
                }
                candidates.extend(repo_candidates);
                for (name, repo, file_path, qualified_name) in repo_entry_points {
                    entry_points
                        .entry(name)
                        .or_default()
                        .push((repo, file_path, qualified_name));
                }
                cached_repos.push(entry.spec.name.clone());
            }
            LinkEntryOutcome::Examined {
                stale: repo_stale,
                candidates: repo_candidates,
                entry_points: repo_entry_points,
                entry_names: repo_entry_names,
            } => {
                if let Some(row) = repo_stale {
                    stale.push(row);
                }
                candidates.extend(repo_candidates);
                for (name, repo, file_path, qualified_name) in repo_entry_points {
                    entry_points
                        .entry(name)
                        .or_default()
                        .push((repo, file_path, qualified_name));
                }
                entry_names.extend(repo_entry_names);
            }
        }
    }

    // For cache-backed repositories, only query `entry_name_refs` for Metal
    // entry points that actually exist uniquely in the workspace.
    if !entry_points.is_empty() {
        if let Some(reader) = &cache_reader {
            for (ep_name, declarers) in &entry_points {
                if declarers.len() != 1 {
                    continue;
                }
                for repo_name in &cached_repos {
                    if let Ok(refs) = reader.entry_name_refs_for(repo_name, ep_name) {
                        for (from_file, from_symbol) in refs {
                            entry_names.push((
                                repo_name.clone(),
                                from_file,
                                ep_name.clone(),
                                from_symbol,
                            ));
                        }
                    }
                }
            }
        }
    }

    // Strings that name a Metal entry point another repository declares. The
    // resolver's rule, across repositories: the name must be declared by
    // exactly one file in the whole workspace, and not by the naming
    // repository itself — a repository that declares the name resolves it
    // inside its own graph, and two declaring files mean the index cannot say
    // which library the string loads. A string nothing declares is no
    // candidate, as it is no edge.
    for (repo_name, from_file, name, from_symbol) in entry_names {
        let Some([(to_repo, to_file, to_symbol)]) = entry_points.get(&name).map(Vec::as_slice)
        else {
            continue;
        };
        if *to_repo == repo_name {
            continue;
        }
        candidates.push(LinkCandidate {
            kind: LinkKind::EntryName,
            from_repo: repo_name,
            from_file,
            evidence: format!(
                "{to_file} declares the Metal entry point `{name}`, and no other indexed file does"
            ),
            module_specifier: name,
            to_repo: to_repo.clone(),
            from_symbol,
            to_symbol: Some(to_symbol.clone()),
        });
    }
    candidates.sort_by(|a, b| {
        (
            a.kind,
            &a.from_repo,
            &a.from_file,
            &a.module_specifier,
            &a.to_repo,
            &a.from_symbol,
        )
            .cmp(&(
                b.kind,
                &b.from_repo,
                &b.from_file,
                &b.module_specifier,
                &b.to_repo,
                &b.from_symbol,
            ))
    });
    candidates.dedup_by(|a, b| {
        a.kind == b.kind
            && a.from_repo == b.from_repo
            && a.from_file == b.from_file
            && a.module_specifier == b.module_specifier
            && a.to_repo == b.to_repo
            && a.from_symbol == b.from_symbol
    });
    Ok(crate::workspace::LinkCandidates {
        links: candidates,
        coverage_gaps,
        stale,
        root_confinement: Some(workspace.root_confinement.clone()),
    })
}
