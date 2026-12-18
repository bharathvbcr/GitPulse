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

use super::*;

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
