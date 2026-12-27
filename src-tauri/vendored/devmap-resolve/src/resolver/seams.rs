//! Deterministic post-resolution cross-language seam pass.
//!
//! Normal symbol resolution stays strictly single-family via
//! [`LangFamily::admits`]. This pass runs once after per-file resolution over
//! the full extraction snapshot and collected project manifests, emitting
//! `EdgeKind::WiredTo` edges with `Resolution::UniqueNamespaced` (persisted as
//! `ResolutionKind::UniqueGlobal`, `Confidence::HIGH`) only when a seam
//! resolves to **exactly one** indexed workspace target:
//!
//! 1. Static process invocations (`exec.Command`, `exec.CommandContext`,
//!    `Command::new`, `execFileSync`, `subprocess.run`) -> unique workspace
//!    binary root file (`Cargo.toml` binaries and Go `cmd/` packages).
//! 2. Compile-time embedded assets (`include_str!`, `include_bytes!`,
//!    `//go:embed`) -> unique indexed asset file or unique producing source
//!    entry declared by a workspace build manifest.
//! 3. Static HTTP client calls (`fetch`, `axios`, `requests`, `httpx`, HTTP
//!    client wrappers, Go `http.Get`/`NewRequest`) -> unique workspace
//!    `ExtractedRoute` node matching normalized path segments and HTTP verb.
//!
//! Zero matches or more than one match always abstain.

use serde::{Deserialize, Serialize};

use super::*;

/// `(dir, package)` key for Go binary hint/process invocation lookup.
pub type GoPkgKey = (String, String);
/// `(source_symbol, command_literal, command_expr)` projection of a process invocation.
pub type ProcessInvocationEntry = (String, Option<String>, Option<String>);
/// Per-file process invocation record stored in [`SeamIndexState`].
pub type FileProcessInvocations = (Option<GoPkgKey>, Vec<ProcessInvocationEntry>);

/// Compact per-file projection of the extraction facts consumed by
/// [`Resolver::resolve_cross_language_seams`]. Stored inside
/// `ResolutionStateSnapshot` so delta resolution can recompute all
/// `EdgeKind::WiredTo` seam edges without loading unchanged `Extraction`s.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SeamIndexState {
    /// Non-test Go files with `go_binary_hints`: `file_path -> ((dir, pkg), hint_values)`.
    pub go_binary_hints: BTreeMap<String, (GoPkgKey, Vec<String>)>,
    /// Files with `process_invocations`: `file_path -> (go_pkg_key, Vec<(source_symbol, command_literal, command_expr)>)`.
    pub process_invocations: BTreeMap<String, FileProcessInvocations>,
    /// Files with `embedded_assets`: `file_path -> Vec<(source_symbol, asset_path)>`.
    pub embedded_assets: BTreeMap<String, Vec<(String, String)>>,
    /// Files with `routes`: `file_path -> Vec<(route_node_id, http_method, path_pattern)>`.
    pub routes: BTreeMap<String, Vec<(String, String, String)>>,
    /// Files with `http_client_calls`: `file_path -> Vec<(source_symbol, verb, url)>`.
    pub http_clients: BTreeMap<String, Vec<(String, String, String)>>,
}

impl SeamIndexState {
    /// Build a fresh seam index from a full extraction slice.
    pub fn from_extractions(extractions: &[Extraction]) -> Self {
        let mut state = Self::default();
        for ext in extractions {
            state.insert_file(ext);
        }
        state
    }

    /// Incrementally update seam facts for changed and deleted files.
    pub fn apply_delta(&mut self, changed: &[Extraction], deleted: &[String]) {
        for path in deleted {
            self.remove_file(path);
        }
        for ext in changed {
            self.remove_file(&ext.file_path);
            self.insert_file(ext);
        }
    }

    fn remove_file(&mut self, path: &str) {
        self.go_binary_hints.remove(path);
        self.process_invocations.remove(path);
        self.embedded_assets.remove(path);
        self.routes.remove(path);
        self.http_clients.remove(path);
    }

    pub fn insert_file(&mut self, ext: &Extraction) {
        let is_test = devmap_extract::is_test_path(&ext.file_path);
        if ext.language == "go" && !is_test && !ext.go_binary_hints.is_empty() {
            if let Some(pkg) = go_package_name_of(ext) {
                let dir = parent_dir_str(&ext.file_path).to_string();
                let values = ext
                    .go_binary_hints
                    .iter()
                    .map(|h| h.value.clone())
                    .collect();
                self.go_binary_hints
                    .insert(ext.file_path.clone(), ((dir, pkg), values));
            }
        }
        if !ext.process_invocations.is_empty() {
            let go_pkg_key = if ext.language == "go" && !is_test {
                go_package_name_of(ext).map(|pkg| (parent_dir_str(&ext.file_path).to_string(), pkg))
            } else {
                None
            };
            let sites = ext
                .process_invocations
                .iter()
                .map(|site| {
                    (
                        source_symbol_for(ext, site.enclosing_symbol.as_deref()),
                        site.command_literal.clone(),
                        site.command_expr.clone(),
                    )
                })
                .collect();
            self.process_invocations
                .insert(ext.file_path.clone(), (go_pkg_key, sites));
        }
        if !ext.embedded_assets.is_empty() {
            let sites = ext
                .embedded_assets
                .iter()
                .map(|site| {
                    (
                        source_symbol_for(ext, site.enclosing_symbol.as_deref()),
                        site.asset_path.clone(),
                    )
                })
                .collect();
            self.embedded_assets.insert(ext.file_path.clone(), sites);
        }
        if !ext.routes.is_empty() {
            let routes = ext
                .routes
                .iter()
                .map(|route| {
                    (
                        route.node_id(&ext.file_path),
                        route.http_method.clone(),
                        route.path_pattern.clone(),
                    )
                })
                .collect();
            self.routes.insert(ext.file_path.clone(), routes);
        }
        if !ext.http_client_calls.is_empty() {
            let clients = ext
                .http_client_calls
                .iter()
                .map(|site| {
                    (
                        source_symbol_for(ext, site.enclosing_symbol.as_deref()),
                        site.verb.clone(),
                        site.url.clone(),
                    )
                })
                .collect();
            self.http_clients.insert(ext.file_path.clone(), clients);
        }
    }
}

/// Whether an HTTP client call's URL is the marker a secret file's values are
/// stored as. The marker is not a path: its `<...>` form normalizes to a
/// wildcard segment, which would match any one-segment route.
fn url_is_withheld(url: &str) -> bool {
    url == devmap_extract::secret::WITHHELD_LITERAL_VALUE
}

fn parent_dir_str(path: &str) -> &str {
    path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

fn source_symbol_for(ext: &Extraction, enclosing: Option<&str>) -> String {
    if let Some(sym) = enclosing {
        if ext.symbols.iter().any(|s| s.qualified_name == sym) {
            return sym.to_string();
        }
    }
    ext.file_path.clone()
}

impl Resolver {
    /// Resolve deterministic cross-language seams from a persisted
    /// [`SeamIndexState`], producing identical edges to
    /// [`Self::resolve_cross_language_seams`].
    pub(super) fn resolve_cross_language_seams_from_state(
        &self,
        state: &SeamIndexState,
    ) -> Vec<ResolvedEdge> {
        let mut edges = Vec::new();
        self.resolve_process_invocation_seams_from_state(state, &mut edges);
        self.resolve_embedded_asset_seams_from_state(state, &mut edges);
        self.resolve_http_route_seams_from_state(state, &mut edges);
        edges
    }

    fn resolve_process_invocation_seams_from_state(
        &self,
        state: &SeamIndexState,
        edges: &mut Vec<ResolvedEdge>,
    ) {
        if self.workspace_binaries.is_empty() || state.process_invocations.is_empty() {
            return;
        }
        let mut binary_targets: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for bin in &self.workspace_binaries {
            if self.file_symbols.contains_key(&bin.root_file) {
                binary_targets
                    .entry(bin.name.as_str())
                    .or_default()
                    .insert(bin.root_file.as_str());
            }
        }
        let unique_binaries: BTreeMap<&str, &str> = binary_targets
            .into_iter()
            .filter_map(|(name, targets)| {
                if targets.len() == 1 {
                    targets.into_iter().next().map(|target| (name, target))
                } else {
                    None
                }
            })
            .collect();
        if unique_binaries.is_empty() {
            return;
        }
        let mut go_package_binaries: BTreeMap<(&str, &str), BTreeSet<&str>> = BTreeMap::new();
        for ((dir, pkg), hints) in state.go_binary_hints.values() {
            let entry = go_package_binaries
                .entry((dir.as_str(), pkg.as_str()))
                .or_default();
            for hint in hints {
                if unique_binaries.contains_key(hint.as_str()) {
                    entry.insert(hint.as_str());
                }
            }
        }
        for (file_path, (go_pkg_key, sites)) in &state.process_invocations {
            for (source_symbol, command_literal, command_expr) in sites {
                let resolved: Option<(&str, &str)> = if let Some(lit) = command_literal.as_deref() {
                    unique_binaries
                        .get(lit)
                        .copied()
                        .map(|target| (lit, target))
                } else if let Some(expr) = command_expr.as_deref() {
                    if !is_go_binary_path_expr(expr) {
                        None
                    } else {
                        go_pkg_key
                            .as_ref()
                            .and_then(|(d, p)| go_package_binaries.get(&(d.as_str(), p.as_str())))
                            .and_then(|candidates| {
                                if candidates.len() == 1 {
                                    let bin_name = *candidates.iter().next()?;
                                    unique_binaries
                                        .get(bin_name)
                                        .copied()
                                        .map(|target| (bin_name, target))
                                } else {
                                    None
                                }
                            })
                    }
                } else {
                    None
                };
                if let Some((bin_name, target_file)) = resolved {
                    if target_file == file_path {
                        continue;
                    }
                    edges.push(ResolvedEdge::resolved(
                        file_path.clone(),
                        target_file.to_string(),
                        source_symbol.clone(),
                        target_file.to_string(),
                        EdgeKind::WiredTo,
                        Arc::new(Resolution::UniqueNamespaced {
                            target_symbol: target_file.to_string(),
                            target_file: target_file.to_string(),
                        }),
                        Some(format!("process_invocation:{bin_name}")),
                    ));
                }
            }
        }
    }

    fn resolve_embedded_asset_seams_from_state(
        &self,
        state: &SeamIndexState,
        edges: &mut Vec<ResolvedEdge>,
    ) {
        if state.embedded_assets.is_empty() {
            return;
        }
        let mut bundle_targets: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for mapping in &self.asset_bundles {
            if self.file_symbols.contains_key(&mapping.entry_file) {
                bundle_targets
                    .entry(mapping.output_path.as_str())
                    .or_default()
                    .insert(mapping.entry_file.as_str());
            }
        }
        for (file_path, sites) in &state.embedded_assets {
            let file_dir = parent_dir_str(file_path);
            for (source_symbol, asset_path) in sites {
                let Some(anchored) = anchor_relative_path(file_dir, asset_path) else {
                    continue;
                };
                let target_file: Option<&str> = if self.file_symbols.contains_key(&anchored) {
                    Some(anchored.as_str())
                } else if let Some(entries) = bundle_targets.get(anchored.as_str()) {
                    if entries.len() == 1 {
                        entries.iter().next().copied()
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(target_file) = target_file {
                    if target_file == file_path {
                        continue;
                    }
                    edges.push(ResolvedEdge::resolved(
                        file_path.clone(),
                        target_file.to_string(),
                        source_symbol.clone(),
                        target_file.to_string(),
                        EdgeKind::WiredTo,
                        Arc::new(Resolution::UniqueNamespaced {
                            target_symbol: target_file.to_string(),
                            target_file: target_file.to_string(),
                        }),
                        Some(format!("embedded_asset:{anchored}")),
                    ));
                }
            }
        }
    }

    fn resolve_http_route_seams_from_state(
        &self,
        state: &SeamIndexState,
        edges: &mut Vec<ResolvedEdge>,
    ) {
        if state.routes.is_empty() || state.http_clients.is_empty() {
            return;
        }
        let mut routes: Vec<(&str, &str, &str, &str)> = Vec::new();
        for (file_path, file_routes) in &state.routes {
            for (route_node_id, http_method, path_pattern) in file_routes {
                routes.push((
                    file_path.as_str(),
                    route_node_id.as_str(),
                    http_method.as_str(),
                    path_pattern.as_str(),
                ));
            }
        }
        for (file_path, clients) in &state.http_clients {
            for (source_symbol, verb, url) in clients {
                if url_is_withheld(url) {
                    continue;
                }
                let mut matched: BTreeSet<(&str, &str)> = BTreeSet::new();
                for (route_file, route_node_id, route_verb, route_path) in &routes {
                    if devmap_extract::seams::paths_match(route_path, url)
                        && devmap_extract::seams::verbs_compatible(route_verb, verb)
                    {
                        matched.insert((*route_file, *route_node_id));
                    }
                }
                if matched.len() != 1 {
                    continue;
                }
                let (target_file, target_symbol) =
                    *matched.iter().next().expect("checked len == 1");
                if target_file == file_path {
                    continue;
                }
                let normalized = devmap_extract::seams::normalize_route_path(url);
                edges.push(ResolvedEdge::resolved(
                    file_path.clone(),
                    target_file.to_string(),
                    source_symbol.clone(),
                    target_symbol.to_string(),
                    EdgeKind::WiredTo,
                    Arc::new(Resolution::UniqueNamespaced {
                        target_symbol: target_symbol.to_string(),
                        target_file: target_file.to_string(),
                    }),
                    Some(format!("http_route:{verb} {normalized}")),
                ));
            }
        }
    }
    /// Resolve deterministic cross-language seams over the whole extraction
    /// snapshot. Returned edges are subsequently sorted and deduplicated by
    /// `resolve_pass`.
    pub(super) fn resolve_cross_language_seams(
        &self,
        extractions: &[Extraction],
    ) -> Vec<ResolvedEdge> {
        let mut edges = Vec::new();
        self.resolve_process_invocation_seams(extractions, &mut edges);
        self.resolve_embedded_asset_seams(extractions, &mut edges);
        self.resolve_http_route_seams(extractions, &mut edges);
        edges
    }

    fn resolve_process_invocation_seams(
        &self,
        extractions: &[Extraction],
        edges: &mut Vec<ResolvedEdge>,
    ) {
        if self.workspace_binaries.is_empty() {
            return;
        }
        // Binary name -> set of indexed workspace root files declaring it.
        let mut binary_targets: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for bin in &self.workspace_binaries {
            if self.file_symbols.contains_key(&bin.root_file) {
                binary_targets
                    .entry(bin.name.as_str())
                    .or_default()
                    .insert(bin.root_file.as_str());
            }
        }
        // Only uniquely named workspace binaries are eligible; ambiguous names
        // (declared by >1 crate/package) abstain.
        let unique_binaries: BTreeMap<&str, &str> = binary_targets
            .into_iter()
            .filter_map(|(name, targets)| {
                if targets.len() == 1 {
                    targets.into_iter().next().map(|target| (name, target))
                } else {
                    None
                }
            })
            .collect();
        if unique_binaries.is_empty() {
            return;
        }

        // For indirect Go invocations (`exec.CommandContext(ctx, c.Binary, ...)`),
        // collect package-level binary identity hints from non-test Go files in
        // each `(dir, package)` that match a unique workspace binary.
        let mut go_package_binaries: BTreeMap<(String, String), BTreeSet<&str>> = BTreeMap::new();
        for ext in extractions {
            if ext.language != "go" || devmap_extract::is_test_path(&ext.file_path) {
                continue;
            }
            if ext.go_binary_hints.is_empty() {
                continue;
            }
            let Some(pkg) = go_package_name_of(ext) else {
                continue;
            };
            let dir = parent_dir_str(&ext.file_path).to_string();
            let entry = go_package_binaries.entry((dir, pkg)).or_default();
            for hint in &ext.go_binary_hints {
                if unique_binaries.contains_key(hint.value.as_str()) {
                    entry.insert(hint.value.as_str());
                }
            }
        }

        for ext in extractions {
            if ext.process_invocations.is_empty() {
                continue;
            }
            let is_test = devmap_extract::is_test_path(&ext.file_path);
            let go_pkg_key = if ext.language == "go" && !is_test {
                go_package_name_of(ext).map(|pkg| (parent_dir_str(&ext.file_path).to_string(), pkg))
            } else {
                None
            };

            for site in &ext.process_invocations {
                let resolved: Option<(&str, &str)> =
                    if let Some(lit) = site.command_literal.as_deref() {
                        unique_binaries
                            .get(lit)
                            .copied()
                            .map(|target| (lit, target))
                    } else if let Some(expr) = site.command_expr.as_deref() {
                        if !is_go_binary_path_expr(expr) {
                            None
                        } else {
                            go_pkg_key
                                .as_ref()
                                .and_then(|key| go_package_binaries.get(key))
                                .and_then(|candidates| {
                                    if candidates.len() == 1 {
                                        let bin_name = *candidates.iter().next()?;
                                        unique_binaries
                                            .get(bin_name)
                                            .copied()
                                            .map(|target| (bin_name, target))
                                    } else {
                                        None
                                    }
                                })
                        }
                    } else {
                        None
                    };

                if let Some((bin_name, target_file)) = resolved {
                    if target_file == ext.file_path {
                        continue;
                    }
                    let source_symbol = source_symbol_for(ext, site.enclosing_symbol.as_deref());
                    edges.push(ResolvedEdge::resolved(
                        ext.file_path.clone(),
                        target_file.to_string(),
                        source_symbol,
                        target_file.to_string(),
                        EdgeKind::WiredTo,
                        Arc::new(Resolution::UniqueNamespaced {
                            target_symbol: target_file.to_string(),
                            target_file: target_file.to_string(),
                        }),
                        Some(format!("process_invocation:{bin_name}")),
                    ));
                }
            }
        }
    }

    fn resolve_embedded_asset_seams(
        &self,
        extractions: &[Extraction],
        edges: &mut Vec<ResolvedEdge>,
    ) {
        // Output path -> set of indexed producing source entry files.
        let mut bundle_targets: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for mapping in &self.asset_bundles {
            if self.file_symbols.contains_key(&mapping.entry_file) {
                bundle_targets
                    .entry(mapping.output_path.as_str())
                    .or_default()
                    .insert(mapping.entry_file.as_str());
            }
        }

        for ext in extractions {
            if ext.embedded_assets.is_empty() {
                continue;
            }
            let file_dir = parent_dir_str(&ext.file_path);
            for site in &ext.embedded_assets {
                let Some(anchored) = anchor_relative_path(file_dir, &site.asset_path) else {
                    continue;
                };
                let target_file: Option<&str> = if self.file_symbols.contains_key(&anchored) {
                    Some(anchored.as_str())
                } else if let Some(entries) = bundle_targets.get(anchored.as_str()) {
                    if entries.len() == 1 {
                        entries.iter().next().copied()
                    } else {
                        None
                    }
                } else {
                    None
                };

                if let Some(target_file) = target_file {
                    if target_file == ext.file_path {
                        continue;
                    }
                    let source_symbol = source_symbol_for(ext, site.enclosing_symbol.as_deref());
                    edges.push(ResolvedEdge::resolved(
                        ext.file_path.clone(),
                        target_file.to_string(),
                        source_symbol,
                        target_file.to_string(),
                        EdgeKind::WiredTo,
                        Arc::new(Resolution::UniqueNamespaced {
                            target_symbol: target_file.to_string(),
                            target_file: target_file.to_string(),
                        }),
                        Some(format!("embedded_asset:{anchored}")),
                    ));
                }
            }
        }
    }

    fn resolve_http_route_seams(&self, extractions: &[Extraction], edges: &mut Vec<ResolvedEdge>) {
        let mut routes: Vec<(&str, String, &str, &str)> = Vec::new();
        for ext in extractions {
            for route in &ext.routes {
                routes.push((
                    ext.file_path.as_str(),
                    route.node_id(&ext.file_path),
                    route.http_method.as_str(),
                    route.path_pattern.as_str(),
                ));
            }
        }
        if routes.is_empty() {
            return;
        }

        for ext in extractions {
            if ext.http_client_calls.is_empty() {
                continue;
            }
            for site in &ext.http_client_calls {
                if url_is_withheld(&site.url) {
                    continue;
                }
                let mut matched: BTreeSet<(&str, &str)> = BTreeSet::new();
                for (route_file, route_node_id, route_verb, route_path) in &routes {
                    if devmap_extract::seams::paths_match(route_path, &site.url)
                        && devmap_extract::seams::verbs_compatible(route_verb, &site.verb)
                    {
                        matched.insert((*route_file, route_node_id.as_str()));
                    }
                }
                if matched.len() != 1 {
                    continue;
                }
                let (target_file, target_symbol) =
                    *matched.iter().next().expect("checked len == 1");
                if target_file == ext.file_path {
                    continue;
                }
                let source_symbol = source_symbol_for(ext, site.enclosing_symbol.as_deref());
                let normalized = devmap_extract::seams::normalize_route_path(&site.url);
                edges.push(ResolvedEdge::resolved(
                    ext.file_path.clone(),
                    target_file.to_string(),
                    source_symbol,
                    target_symbol.to_string(),
                    EdgeKind::WiredTo,
                    Arc::new(Resolution::UniqueNamespaced {
                        target_symbol: target_symbol.to_string(),
                        target_file: target_file.to_string(),
                    }),
                    Some(format!("http_route:{} {}", site.verb, normalized)),
                ));
            }
        }
    }
}

/// Returns true when a Go command expression is a canonical client binary-path
/// variable or field selector (e.g. `c.Binary`, `client.binary`, `binary`),
/// as opposed to arbitrary command variables like `shell` or `bwrapBin`.
fn is_go_binary_path_expr(expr: &str) -> bool {
    let trimmed = expr.trim();
    matches!(trimmed, "binary" | "Binary")
        || trimmed.ends_with(".Binary")
        || trimmed.ends_with(".binary")
}

/// Normalize a relative asset path against a workspace-relative directory.
///
/// Rejects absolute paths and paths that escape the repository root.
fn anchor_relative_path(dir: &str, rel: &str) -> Option<String> {
    let trimmed = rel.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = if dir.is_empty() || dir == "." {
        Vec::new()
    } else {
        dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use devmap_extract::extract_file;

    /// The full pass and the pass over carried-forward state both skip a
    /// withheld URL, and both still wire an ordinary one.
    #[test]
    fn a_withheld_url_is_skipped_by_both_passes() {
        let server = extract_file(
            "backend/routes.py",
            "from fastapi import FastAPI\napp = FastAPI()\n\n@app.get(\"/health\")\ndef health():\n    return {}\n",
        );
        let source = "export function ping() {\n    return fetch('/health');\n}\n";
        for (path, wired) in [("frontend/client.ts", 1), ("secrets/client.ts", 0)] {
            let extractions = [server.clone(), extract_file(path, source)];
            assert_eq!(extractions[1].http_client_calls.len(), 1, "{path}");
            let resolver = Resolver::new();
            let whole = resolver.resolve_cross_language_seams(&extractions);
            let from_state = resolver.resolve_cross_language_seams_from_state(
                &SeamIndexState::from_extractions(&extractions),
            );
            assert_eq!(whole.len(), wired, "{path}: {whole:?}");
            assert_eq!(from_state.len(), wired, "{path}: {from_state:?}");
        }
    }
}
