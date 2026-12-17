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

    let (modules, rust_crates) = match devmap_extract::collect_project_manifests(root) {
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
                }
            }
            (manifests.go_modules, manifests.rust_crates)
        }
        Err(error) => {
            gaps.push(format!(
                "its go.mod and Cargo.toml files could not be collected: {error}"
            ));
            (Vec::new(), Vec::new())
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
    Provided {
        declared: provided,
        rust_crates,
        gaps,
    }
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The files directly in this repo-relative directory: a Go package.
    Package(String),
    /// A Python module: `<path>.py`, or anything under `<path>/` (a package,
    /// whose `__init__` may re-export from its submodules).
    Module(String),
    /// Everything under this repo-relative directory: a Rust crate.
    Subtree(String),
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
    specifier
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('.'))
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
