//! Deterministic, language-neutral package boundaries normalized from parsed
//! [`ProjectManifests`].
//!
//! Every supported manifest ecosystem (`rust_crates`, `go_modules`,
//! `ts_workspaces`, `ts_projects`, `python_roots`, `swift_targets`, and
//! `gradle_modules`) is projected into one sorted [`PackageManifestSet`].
//! Downstream layers (`devmap-store`, `devmap-analyze`, `devmap-query`) consume
//! this representation directly without re-walking the repository disk.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::gomod::ProjectManifests;

/// One declared package, module, workspace member, or build target.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PackageBoundary {
    /// Deterministic identifier unique within a generation
    /// (e.g. `rust:rust/devmap-cli`, `go:backend/go_orchestrator`,
    /// `swift:ios:Core`).
    pub package_id: String,
    /// Declared package or module name, or directory basename when unnamed.
    pub name: String,
    /// Ecosystem tag: `rust`, `go`, `ts_workspace`, `ts_project`, `python`,
    /// `swift`, or `gradle`.
    pub ecosystem: String,
    /// Repo-relative root directory governed by this manifest (`""` at root).
    pub root_dir: String,
    /// Repo-relative path to the declaring manifest file.
    pub manifest_path: String,
    /// Whether this manifest sits at the repository root (`root_dir.is_empty()`).
    pub is_root: bool,
    /// Sorted, deduplicated repo-relative path prefixes owned by this package.
    pub member_prefixes: Vec<String>,
    /// Sorted, deduplicated dependencies declared by this package.
    pub dependencies: Vec<PackageDependency>,
}

/// One dependency declared by a [`PackageBoundary`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PackageDependency {
    /// Declared dependency package or module name.
    pub target_name: String,
    /// Resolved internal [`PackageBoundary::package_id`] when the dependency
    /// points to another package in this repository; `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_package_id: Option<String>,
    /// Dependency declaration source (e.g. `cargo`, `go_replace`).
    pub kind: String,
}

/// Normalized, deterministically ordered package boundaries for one generation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageManifestSet {
    /// Sorted by `(root_dir, ecosystem, package_id)`.
    pub packages: Vec<PackageBoundary>,
    /// Deterministic 128-bit hex fingerprint over the canonicalized `packages`.
    pub fingerprint: String,
}

impl PackageManifestSet {
    /// Normalize parsed [`ProjectManifests`] into a deterministic
    /// [`PackageManifestSet`].
    pub fn from_project_manifests(manifests: &ProjectManifests) -> Self {
        let mut packages: BTreeMap<String, PackageBoundary> = BTreeMap::new();

        // Discovery never indexes under `testdata/`, so a fixture manifest
        // there is a package with no members. Every ecosystem loop filters its
        // inputs, so fixtures cannot make a dependency target ambiguous either.
        // Only the fixed rule, so the fingerprint does not depend on the
        // caller's environment.
        let rust_crates = || {
            manifests
                .rust_crates
                .iter()
                .filter(|k| !in_testdata(&k.dir))
        };
        let go_modules = || manifests.go_modules.iter().filter(|m| !in_testdata(&m.dir));

        // Pre-index Rust crates by normalized root_dir so internal path
        // dependencies (including workspace-inherited paths) resolve
        // deterministically without matching registry dependencies against
        // unrelated crates or testdata stubs.
        let mut rust_by_dir: BTreeMap<String, String> = BTreeMap::new();
        for krate in rust_crates() {
            let root_dir = normalize_dir(&krate.dir);
            let package_id = format!("rust:{}", dir_key(&root_dir));
            rust_by_dir.insert(root_dir, package_id);
        }

        for krate in rust_crates() {
            let root_dir = normalize_dir(&krate.dir);
            let package_id = format!("rust:{}", dir_key(&root_dir));
            let name = krate
                .names
                .first()
                .cloned()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| dir_label(&root_dir, "rust-root"));
            let manifest_path = join_manifest(&root_dir, "Cargo.toml");
            let is_root = root_dir.is_empty();

            let mut prefixes = BTreeSet::new();
            if !root_dir.is_empty() {
                prefixes.insert(root_dir.clone());
            }
            if let Some(lib_path) = &krate.lib_path {
                let norm = normalize_dir(lib_path);
                if !norm.is_empty() && !is_under_any(&norm, &prefixes) {
                    prefixes.insert(norm);
                }
            }
            for bin_path in &krate.bin_paths {
                let norm = normalize_dir(bin_path);
                if !norm.is_empty() && !is_under_any(&norm, &prefixes) {
                    prefixes.insert(norm);
                }
            }

            let mut dep_map: BTreeMap<(String, String), Option<String>> = BTreeMap::new();
            for dep in &krate.dependencies {
                let target_name = dep.package.as_deref().unwrap_or(&dep.name).to_string();
                if target_name.is_empty() {
                    continue;
                }
                let mut target_package_id = dep
                    .path
                    .as_ref()
                    .and_then(|dep_path| {
                        crate::pyproject::anchor(&dep_path.base, &dep_path.path).ok()
                    })
                    .and_then(|anchored| {
                        let key = anchored.map(|d| normalize_dir(&d)).unwrap_or_default();
                        rust_by_dir.get(&key).cloned()
                    });
                if target_package_id.as_deref() == Some(package_id.as_str()) {
                    target_package_id = None;
                }
                let entry = dep_map
                    .entry((target_name, "cargo".to_string()))
                    .or_insert(None);
                if entry.is_none() {
                    *entry = target_package_id;
                }
            }

            let dependencies = dep_map
                .into_iter()
                .map(
                    |((target_name, kind), target_package_id)| PackageDependency {
                        target_name,
                        target_package_id,
                        kind,
                    },
                )
                .collect();

            packages.insert(
                package_id.clone(),
                PackageBoundary {
                    package_id,
                    name,
                    ecosystem: "rust".to_string(),
                    root_dir,
                    manifest_path,
                    is_root,
                    member_prefixes: prefixes.into_iter().collect(),
                    dependencies,
                },
            );
        }

        // Pre-index Go modules by normalized root_dir and module prefix.
        let mut go_by_dir: BTreeMap<String, String> = BTreeMap::new();
        let mut go_by_prefix: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for module in go_modules() {
            let root_dir = normalize_dir(&module.dir);
            let package_id = format!("go:{}", dir_key(&root_dir));
            go_by_dir.insert(root_dir, package_id.clone());
            if !module.prefix.is_empty() {
                go_by_prefix
                    .entry(module.prefix.clone())
                    .or_default()
                    .insert(package_id);
            }
        }

        for module in go_modules() {
            let root_dir = normalize_dir(&module.dir);
            let package_id = format!("go:{}", dir_key(&root_dir));
            let name = if module.prefix.is_empty() {
                dir_label(&root_dir, "go-root")
            } else {
                module.prefix.clone()
            };
            let manifest_path = join_manifest(&root_dir, "go.mod");
            let is_root = root_dir.is_empty();
            let member_prefixes = if root_dir.is_empty() {
                Vec::new()
            } else {
                vec![root_dir.clone()]
            };

            let mut dep_map: BTreeMap<(String, String), Option<String>> = BTreeMap::new();
            for (target_module, replace_target) in &module.replaces {
                if target_module.is_empty() {
                    continue;
                }
                let mut target_package_id = None;
                if replace_target.starts_with("./")
                    || replace_target.starts_with("../")
                    || replace_target == "."
                    || replace_target == ".."
                {
                    if let Ok(anchored) = crate::pyproject::anchor(&root_dir, replace_target) {
                        let key = anchored.map(|d| normalize_dir(&d)).unwrap_or_default();
                        target_package_id = go_by_dir.get(&key).cloned();
                    }
                }
                if target_package_id.is_none() {
                    if let Some(candidates) = go_by_prefix.get(target_module) {
                        if candidates.len() == 1 {
                            target_package_id = candidates.iter().next().cloned();
                        }
                    }
                }
                if target_package_id.as_deref() == Some(package_id.as_str()) {
                    target_package_id = None;
                }
                let entry = dep_map
                    .entry((target_module.clone(), "go_replace".to_string()))
                    .or_insert(None);
                if entry.is_none() {
                    *entry = target_package_id;
                }
            }

            let dependencies = dep_map
                .into_iter()
                .map(
                    |((target_name, kind), target_package_id)| PackageDependency {
                        target_name,
                        target_package_id,
                        kind,
                    },
                )
                .collect();

            packages.insert(
                package_id.clone(),
                PackageBoundary {
                    package_id,
                    name,
                    ecosystem: "go".to_string(),
                    root_dir,
                    manifest_path,
                    is_root,
                    member_prefixes,
                    dependencies,
                },
            );
        }

        // TypeScript / JavaScript workspace packages.
        for ws in manifests
            .ts_workspaces
            .iter()
            .filter(|w| !in_testdata(&w.dir))
        {
            let root_dir = normalize_dir(&ws.dir);
            let package_id = format!("ts_workspace:{}", dir_key(&root_dir));
            let name = if ws.name.is_empty() {
                dir_label(&root_dir, "js-root")
            } else {
                ws.name.clone()
            };
            let manifest_path = join_manifest(&root_dir, "package.json");
            let is_root = root_dir.is_empty();
            let member_prefixes = if root_dir.is_empty() {
                Vec::new()
            } else {
                vec![root_dir.clone()]
            };
            packages.insert(
                package_id.clone(),
                PackageBoundary {
                    package_id,
                    name,
                    ecosystem: "ts_workspace".to_string(),
                    root_dir,
                    manifest_path,
                    is_root,
                    member_prefixes,
                    dependencies: Vec::new(),
                },
            );
        }

        // TypeScript / JavaScript project configs.
        for proj in manifests
            .ts_projects
            .iter()
            .filter(|p| !in_testdata(&p.dir))
        {
            let root_dir = normalize_dir(&proj.dir);
            let package_id = format!("ts_project:{}", dir_key(&root_dir));
            let name = dir_label(&root_dir, "ts-root");
            let manifest_path = join_manifest(&root_dir, "tsconfig.json");
            let is_root = root_dir.is_empty();
            let member_prefixes = if root_dir.is_empty() {
                Vec::new()
            } else {
                vec![root_dir.clone()]
            };
            packages.insert(
                package_id.clone(),
                PackageBoundary {
                    package_id,
                    name,
                    ecosystem: "ts_project".to_string(),
                    root_dir,
                    manifest_path,
                    is_root,
                    member_prefixes,
                    dependencies: Vec::new(),
                },
            );
        }

        // Python source roots (`pyproject.toml` / `setup.cfg`).
        for py in manifests
            .python_roots
            .iter()
            .filter(|p| !in_testdata(&p.dir))
        {
            let root_dir = normalize_dir(&py.dir);
            let package_id = format!("python:{}", dir_key(&root_dir));
            let name = dir_label(&root_dir, "python-root");
            let manifest_path = join_manifest(&root_dir, "pyproject.toml");
            let is_root = root_dir.is_empty();
            let mut prefixes = BTreeSet::new();
            if !root_dir.is_empty() {
                prefixes.insert(root_dir.clone());
            }
            for root in &py.roots {
                let norm = normalize_dir(root);
                if !norm.is_empty() {
                    prefixes.insert(norm);
                }
            }
            packages.insert(
                package_id.clone(),
                PackageBoundary {
                    package_id,
                    name,
                    ecosystem: "python".to_string(),
                    root_dir,
                    manifest_path,
                    is_root,
                    member_prefixes: prefixes.into_iter().collect(),
                    dependencies: Vec::new(),
                },
            );
        }

        // Swift targets (`Package.swift` / `project.yml`).
        for target in manifests
            .swift_targets
            .iter()
            .filter(|t| t.paths.is_empty() || !t.paths.iter().all(|p| in_testdata(p)))
        {
            let prefixes: BTreeSet<String> = target
                .paths
                .iter()
                .map(|p| normalize_dir(p))
                .filter(|p| !p.is_empty())
                .collect();
            let root_dir = common_dir_prefix(&prefixes);
            let package_id = format!("swift:{}:{}", dir_key(&root_dir), target.name);
            let manifest_name = if target.package {
                "Package.swift"
            } else {
                "project.yml"
            };
            let manifest_path = join_manifest(&root_dir, manifest_name);
            let is_root = root_dir.is_empty() && prefixes.is_empty();
            packages.insert(
                package_id.clone(),
                PackageBoundary {
                    package_id,
                    name: target.name.clone(),
                    ecosystem: "swift".to_string(),
                    root_dir,
                    manifest_path,
                    is_root,
                    member_prefixes: prefixes.into_iter().collect(),
                    dependencies: Vec::new(),
                },
            );
        }

        // Gradle settings modules.
        for gradle in manifests
            .gradle_modules
            .iter()
            .filter(|g| !in_testdata(&g.dir))
        {
            let settings_dir = normalize_dir(&gradle.dir);
            let manifest_path = join_manifest(&settings_dir, "settings.gradle");
            if gradle.modules.is_empty() {
                if !settings_dir.is_empty() {
                    let package_id = format!("gradle:{}", dir_key(&settings_dir));
                    let name = dir_label(&settings_dir, "gradle-root");
                    packages.insert(
                        package_id.clone(),
                        PackageBoundary {
                            package_id,
                            name,
                            ecosystem: "gradle".to_string(),
                            root_dir: settings_dir.clone(),
                            manifest_path,
                            is_root: false,
                            member_prefixes: vec![settings_dir],
                            dependencies: Vec::new(),
                        },
                    );
                }
                continue;
            }
            for module_dir in gradle.modules.iter().filter(|m| !in_testdata(m)) {
                let root_dir = normalize_dir(module_dir);
                let package_id = format!("gradle:{}", dir_key(&root_dir));
                let name = dir_label(&root_dir, "gradle-root");
                let is_root = root_dir.is_empty();
                let member_prefixes = if root_dir.is_empty() {
                    Vec::new()
                } else {
                    vec![root_dir.clone()]
                };
                packages.insert(
                    package_id.clone(),
                    PackageBoundary {
                        package_id,
                        name,
                        ecosystem: "gradle".to_string(),
                        root_dir,
                        manifest_path: manifest_path.clone(),
                        is_root,
                        member_prefixes,
                        dependencies: Vec::new(),
                    },
                );
            }
        }

        Self::from_packages(packages.into_values().collect())
    }

    /// Construct a canonically sorted [`PackageManifestSet`] with its
    /// deterministic fingerprint from an arbitrary collection of packages.
    pub fn from_packages(mut packages: Vec<PackageBoundary>) -> Self {
        for pkg in &mut packages {
            pkg.root_dir = normalize_dir(&pkg.root_dir);
            let prefixes: BTreeSet<String> = pkg
                .member_prefixes
                .iter()
                .map(|p| normalize_dir(p))
                .filter(|p| !p.is_empty())
                .collect();
            pkg.member_prefixes = prefixes.into_iter().collect();
            let deps: BTreeSet<PackageDependency> = pkg.dependencies.drain(..).collect();
            pkg.dependencies = deps.into_iter().collect();
        }
        packages.sort_by(|a, b| {
            a.root_dir
                .cmp(&b.root_dir)
                .then_with(|| a.ecosystem.cmp(&b.ecosystem))
                .then_with(|| a.package_id.cmp(&b.package_id))
        });
        packages.dedup_by(|a, b| a.package_id == b.package_id);
        let fingerprint = fingerprint_packages(&packages);
        Self {
            packages,
            fingerprint,
        }
    }

    /// Whether this set contains any non-root package boundaries.
    pub fn has_non_root_packages(&self) -> bool {
        self.packages.iter().any(|pkg| !pkg.is_root)
    }

    /// All non-root packages in canonical order.
    pub fn non_root_packages(&self) -> Vec<&PackageBoundary> {
        self.packages.iter().filter(|pkg| !pkg.is_root).collect()
    }

    /// Resolve the owning non-root package for a repo-relative file path using
    /// longest matching member prefix, breaking ties deterministically by
    /// ecosystem specificity and `package_id`.
    ///
    /// Returns `None` for files that do not sit under any non-root package
    /// manifest so callers can fall back to directory-based grouping.
    pub fn owner_of(&self, file_path: &str) -> Option<&PackageBoundary> {
        let norm = normalize_dir(file_path);
        if norm.is_empty() {
            return None;
        }
        let mut best: Option<(usize, u8, &PackageBoundary)> = None;
        for pkg in &self.packages {
            if pkg.is_root {
                continue;
            }
            let matched_len = pkg
                .member_prefixes
                .iter()
                .filter(|prefix| path_matches_prefix(&norm, prefix))
                .map(String::len)
                .max()
                .or_else(|| {
                    (!pkg.root_dir.is_empty() && path_matches_prefix(&norm, &pkg.root_dir))
                        .then_some(pkg.root_dir.len())
                });
            let Some(len) = matched_len else {
                continue;
            };
            let priority = ecosystem_priority(&pkg.ecosystem);
            let better = match best {
                None => true,
                Some((best_len, best_prio, best_pkg)) => {
                    len > best_len
                        || (len == best_len
                            && (priority < best_prio
                                || (priority == best_prio && pkg.package_id < best_pkg.package_id)))
                }
            };
            if better {
                best = Some((len, priority, pkg));
            }
        }
        best.map(|(_, _, pkg)| pkg)
    }

    /// Look up the primary non-root package anchored at `root_dir`, if any.
    pub fn package_by_root(&self, root_dir: &str) -> Option<&PackageBoundary> {
        let norm = normalize_dir(root_dir);
        if norm.is_empty() {
            return None;
        }
        self.packages
            .iter()
            .filter(|pkg| !pkg.is_root && pkg.root_dir == norm)
            .min_by(|a, b| {
                ecosystem_priority(&a.ecosystem)
                    .cmp(&ecosystem_priority(&b.ecosystem))
                    .then_with(|| a.package_id.cmp(&b.package_id))
            })
    }

    /// Look up a package by its stable `package_id`.
    pub fn package_by_id(&self, package_id: &str) -> Option<&PackageBoundary> {
        self.packages
            .iter()
            .find(|pkg| pkg.package_id == package_id)
    }

    /// Return all internal packages that declare a dependency on `package_id`,
    /// sorted deterministically by `package_id`.
    pub fn dependents_of(&self, package_id: &str) -> Vec<&PackageBoundary> {
        let mut dependents: Vec<&PackageBoundary> = self
            .packages
            .iter()
            .filter(|pkg| {
                pkg.dependencies
                    .iter()
                    .any(|dep| dep.target_package_id.as_deref() == Some(package_id))
            })
            .collect();
        dependents.sort_by(|a, b| a.package_id.cmp(&b.package_id));
        dependents
    }
}

fn ecosystem_priority(ecosystem: &str) -> u8 {
    match ecosystem {
        "rust" => 0,
        "go" => 1,
        "ts_workspace" => 2,
        "gradle" => 3,
        "swift" => 4,
        "python" => 5,
        "ts_project" => 6,
        _ => 7,
    }
}

/// Whether a repo-relative directory has a `testdata` segment.
fn in_testdata(dir: &str) -> bool {
    normalize_dir(dir)
        .split('/')
        .any(|segment| segment.eq_ignore_ascii_case("testdata"))
}

fn normalize_dir(path: &str) -> String {
    let trimmed = path.trim().replace('\\', "/");
    let trimmed = trimmed.trim_start_matches("./").trim_end_matches('/');
    if trimmed == "." {
        String::new()
    } else {
        trimmed.to_string()
    }
}

fn dir_key(root_dir: &str) -> &str {
    if root_dir.is_empty() {
        "."
    } else {
        root_dir
    }
}

fn dir_label(root_dir: &str, fallback: &str) -> String {
    if root_dir.is_empty() {
        fallback.to_string()
    } else {
        root_dir.rsplit('/').next().unwrap_or(root_dir).to_string()
    }
}

fn join_manifest(root_dir: &str, file_name: &str) -> String {
    if root_dir.is_empty() {
        file_name.to_string()
    } else {
        format!("{root_dir}/{file_name}")
    }
}

fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    path == prefix
        || (path.len() > prefix.len()
            && path.as_bytes()[prefix.len()] == b'/'
            && path.starts_with(prefix))
}

fn is_under_any(path: &str, prefixes: &BTreeSet<String>) -> bool {
    prefixes.iter().any(|p| path_matches_prefix(path, p))
}

fn common_dir_prefix(paths: &BTreeSet<String>) -> String {
    let mut iter = paths.iter();
    let Some(first) = iter.next() else {
        return String::new();
    };
    let mut parts: Vec<&str> = first.split('/').collect();
    for path in iter {
        let other: Vec<&str> = path.split('/').collect();
        let shared = parts
            .iter()
            .zip(other.iter())
            .take_while(|(a, b)| a == b)
            .count();
        parts.truncate(shared);
        if parts.is_empty() {
            return String::new();
        }
    }
    parts.join("/")
}

/// Deterministic 128-bit FNV-1a hex fingerprint over the canonical package list.
fn fingerprint_packages(packages: &[PackageBoundary]) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h1 ^= u64::from(b);
            h1 = h1.wrapping_mul(0x100000001b3);
            h2 ^= u64::from(b).wrapping_add(0x9e);
            h2 = h2.wrapping_mul(0x100000001b3);
        }
        // Record boundary separator so adjacent fields never collide.
        h1 ^= 0xff;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 ^= 0xfe;
        h2 = h2.wrapping_mul(0x100000001b3);
    };

    feed(b"devmap-packages-v1");
    for pkg in packages {
        feed(pkg.package_id.as_bytes());
        feed(pkg.name.as_bytes());
        feed(pkg.ecosystem.as_bytes());
        feed(pkg.root_dir.as_bytes());
        feed(pkg.manifest_path.as_bytes());
        feed(&[u8::from(pkg.is_root)]);
        feed(&(pkg.member_prefixes.len() as u64).to_le_bytes());
        for prefix in &pkg.member_prefixes {
            feed(prefix.as_bytes());
        }
        feed(&(pkg.dependencies.len() as u64).to_le_bytes());
        for dep in &pkg.dependencies {
            feed(dep.target_name.as_bytes());
            feed(dep.target_package_id.as_deref().unwrap_or("").as_bytes());
            feed(dep.kind.as_bytes());
        }
    }
    format!("{h1:016x}{h2:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gomod::{
        GoModule, GradleSettings, RustCrateManifest, RustDependency, RustDependencyPath,
    };
    use crate::pyproject::PythonSourceRoots;
    use crate::swifttargets::SwiftTarget;
    use crate::tsconfig::TsProject;
    use crate::workspaces::WorkspacePackage;

    #[test]
    fn normalizes_all_ecosystems_deterministically_and_resolves_internal_deps() {
        let manifests = ProjectManifests {
            rust_crates: vec![
                RustCrateManifest {
                    dir: "rust/devmap-cli".to_string(),
                    names: vec!["devmap_cli".to_string()],
                    lib_path: None,
                    bin_paths: vec![],
                    dependencies: vec![RustDependency {
                        name: "devmap_store".to_string(),
                        package: None,
                        unresolved_inherited: false,
                        path: Some(RustDependencyPath {
                            base: "rust/devmap-cli".to_string(),
                            path: "../devmap-store".to_string(),
                            inherited: false,
                        }),
                    }],
                },
                RustCrateManifest {
                    dir: "rust/devmap-store".to_string(),
                    names: vec!["devmap_store".to_string()],
                    lib_path: None,
                    bin_paths: vec![],
                    dependencies: vec![],
                },
            ],
            go_modules: vec![GoModule {
                prefix: "github.com/org/repo/backend/go_orchestrator".to_string(),
                dir: "backend/go_orchestrator".to_string(),
                replaces: vec![],
            }],
            ts_workspaces: vec![WorkspacePackage {
                name: "@acme/web".to_string(),
                dir: "packages/web".to_string(),
                entries: vec!["src/index.ts".to_string()],
                ..WorkspacePackage::default()
            }],
            ts_projects: vec![TsProject {
                dir: "packages/web".to_string(),
                mappings: vec![],
            }],
            python_roots: vec![PythonSourceRoots {
                dir: "py/svc".to_string(),
                roots: vec!["py/svc/src".to_string()],
            }],
            swift_targets: vec![SwiftTarget {
                name: "Core".to_string(),
                paths: vec!["ios/Sources/Core".to_string()],
                package: true,
            }],
            gradle_modules: vec![GradleSettings {
                dir: "android".to_string(),
                modules: vec!["android/app".to_string()],
            }],
            ..ProjectManifests::default()
        };

        let first = PackageManifestSet::from_project_manifests(&manifests);
        let second = PackageManifestSet::from_project_manifests(&manifests);
        assert_eq!(first, second);
        assert_eq!(first.fingerprint, second.fingerprint);
        assert_eq!(first.packages.len(), 8);

        // Rust internal dependency resolved.
        let cli = first.package_by_id("rust:rust/devmap-cli").unwrap();
        assert_eq!(cli.dependencies.len(), 1);
        assert_eq!(
            cli.dependencies[0].target_package_id.as_deref(),
            Some("rust:rust/devmap-store")
        );

        // Dependents lookup works directly from the normalized set.
        let deps = first.dependents_of("rust:rust/devmap-store");
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].package_id, "rust:rust/devmap-cli");

        // Ownership resolves longest prefix and prefers ts_workspace over ts_project.
        assert_eq!(
            first
                .owner_of("rust/devmap-cli/tests/integration.rs")
                .map(|p| p.root_dir.as_str()),
            Some("rust/devmap-cli")
        );
        assert_eq!(
            first
                .owner_of("packages/web/src/App.tsx")
                .map(|p| p.ecosystem.as_str()),
            Some("ts_workspace")
        );
        assert_eq!(
            first
                .owner_of("backend/go_orchestrator/internal/proc/run.go")
                .map(|p| p.root_dir.as_str()),
            Some("backend/go_orchestrator")
        );
        assert!(first.owner_of("scripts/release.sh").is_none());
    }

    #[test]
    fn testdata_manifests_are_not_packages() {
        let module = |dir: &str, replaces: Vec<(String, String)>| GoModule {
            prefix: "example.com/lib".to_string(),
            dir: dir.to_string(),
            replaces,
        };
        let fixture = "tools/testdata/fixture";
        let manifests = ProjectManifests {
            rust_crates: vec![RustCrateManifest {
                dir: fixture.to_string(),
                ..RustCrateManifest::default()
            }],
            go_modules: vec![
                module("lib", vec![]),
                module(fixture, vec![]),
                GoModule {
                    prefix: "example.com/app".to_string(),
                    dir: "app".to_string(),
                    replaces: vec![("example.com/lib".to_string(), "v1.0.0".to_string())],
                },
            ],
            ts_workspaces: vec![WorkspacePackage {
                dir: "testdata".to_string(),
                ..WorkspacePackage::default()
            }],
            ts_projects: vec![TsProject {
                dir: fixture.to_string(),
                mappings: vec![],
            }],
            python_roots: vec![PythonSourceRoots {
                dir: fixture.to_string(),
                roots: vec![],
            }],
            swift_targets: vec![SwiftTarget {
                name: "Fixture".to_string(),
                paths: vec![format!("{fixture}/Sources/Fixture")],
                package: true,
            }],
            gradle_modules: vec![
                GradleSettings {
                    dir: fixture.to_string(),
                    modules: vec![format!("{fixture}/app")],
                },
                GradleSettings {
                    dir: "android".to_string(),
                    modules: vec!["android/testdata/app".to_string()],
                },
            ],
            ..ProjectManifests::default()
        };

        let set = PackageManifestSet::from_project_manifests(&manifests);
        let ids: Vec<&str> = set.packages.iter().map(|p| p.package_id.as_str()).collect();
        assert_eq!(ids, ["go:app", "go:lib"]);
        // The fixture's duplicate module prefix must not make this ambiguous.
        assert_eq!(
            set.package_by_id("go:app").unwrap().dependencies[0]
                .target_package_id
                .as_deref(),
            Some("go:lib")
        );
    }

    #[test]
    fn root_manifests_do_not_claim_unowned_files() {
        let manifests = ProjectManifests {
            ts_workspaces: vec![WorkspacePackage {
                name: "repo-root".to_string(),
                dir: String::new(),
                entries: vec![],
                ..WorkspacePackage::default()
            }],
            rust_crates: vec![RustCrateManifest {
                dir: "rust/app".to_string(),
                names: vec!["app".to_string()],
                ..RustCrateManifest::default()
            }],
            ..ProjectManifests::default()
        };
        let set = PackageManifestSet::from_project_manifests(&manifests);
        assert!(set.owner_of("scripts/ci.py").is_none());
        assert_eq!(
            set.owner_of("rust/app/src/main.rs")
                .map(|p| p.root_dir.as_str()),
            Some("rust/app")
        );
    }
}
