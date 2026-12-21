use std::collections::{BTreeMap, BTreeSet};

use devmap_extract::model::{Extraction, SymbolKind};
use serde::{Deserialize, Serialize};

use super::{LangFamily, ResolvedImportTarget, Resolver};

/// Maximum hops walked across TypeScript module export edges (named, wildcard,
/// and `export * as ns`) before terminating.
const TS_EXPORT_GRAPH_MAX_DEPTH: usize = 16;

/// Outgoing module export edges for one indexed TypeScript / JavaScript file.
///
/// Built once during [`Resolver::index_extractions`] using deterministic
/// `BTreeMap` / sorted `Vec` storage so parallel indexing produces identical
/// graphs regardless of file arrival order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) struct TsModuleExportNode {
    /// Namespace re-exports (`export * as ns from './m'` and
    /// `import * as ns from './m'; export { ns }`): exported name -> target module file.
    pub(super) namespace_reexports: BTreeMap<String, String>,
    /// Named re-exports (`export { a as b } from './m'`,
    /// `import { a } from './m'; export { a as b }`, and local renames
    /// `export { local as pub }`): exported name -> `(target_file, source_name)`.
    pub(super) named_reexports: BTreeMap<String, (String, String)>,
    /// Wildcard re-exports (`export * from './m'`): sorted, deduplicated target module files.
    pub(super) wildcard_reexports: Vec<String>,
}

impl TsModuleExportNode {
    pub(super) fn is_empty(&self) -> bool {
        self.namespace_reexports.is_empty()
            && self.named_reexports.is_empty()
            && self.wildcard_reexports.is_empty()
    }
}

impl super::deps::Fingerprint for TsModuleExportNode {
    fn fingerprint(&self, h: &mut super::deps::DetHasher) {
        self.namespace_reexports.fingerprint(h);
        self.named_reexports.fingerprint(h);
        self.wildcard_reexports.fingerprint(h);
    }
}

impl Resolver {
    /// Build the TypeScript/JavaScript module export graph over all indexed
    /// JS/TS extractions. Specifiers (relative, NodeNext `.js` -> `.ts`,
    /// `tsconfig` `paths`, and workspace `package.json` `exports` subpaths) are
    /// resolved through [`Self::resolve_import_path`].
    pub(super) fn build_ts_export_graph(&mut self, extractions: &[Extraction]) {
        let mut graph: BTreeMap<String, TsModuleExportNode> = BTreeMap::new();

        for ext in extractions {
            if LangFamily::from_lang(&ext.language) != LangFamily::JsTs || ext.exports.is_empty() {
                continue;
            }
            let mut node = TsModuleExportNode::default();
            for export in &ext.exports {
                if export.exported_name.is_empty() {
                    continue;
                }
                if let Some(specifier) = export.module_specifier.as_deref() {
                    let Some(target) = self
                        .resolve_import_path(&ext.file_path, &ext.language, specifier)
                        .map(ResolvedImportTarget::into_path)
                    else {
                        continue;
                    };
                    if export.exported_name == "*" {
                        node.wildcard_reexports.push(target);
                    } else if export.local_name.as_deref() == Some("*") {
                        node.namespace_reexports
                            .insert(export.exported_name.clone(), target);
                    } else {
                        let source_name = export
                            .local_name
                            .clone()
                            .filter(|name| !name.is_empty())
                            .unwrap_or_else(|| export.exported_name.clone());
                        node.named_reexports
                            .insert(export.exported_name.clone(), (target, source_name));
                    }
                    continue;
                }

                // Local export (`export { local }`, `export { local as pub }`)
                // that either renames a local declaration or republishes an
                // imported binding (`import * as ns from './m'; export { ns }`).
                let Some(local) = export
                    .local_name
                    .as_deref()
                    .filter(|local| !local.is_empty() && *local != "default")
                else {
                    continue;
                };
                if local != export.exported_name
                    && export.exported_name != "default"
                    && self
                        .file_symbols
                        .get(&ext.file_path)
                        .is_some_and(|symbols| symbols.iter().any(|symbol| symbol == local))
                {
                    node.named_reexports
                        .entry(export.exported_name.clone())
                        .or_insert_with(|| (ext.file_path.clone(), local.to_string()));
                    continue;
                }
                for imp in &ext.imports {
                    let imported = if imp.imported_names.is_empty() {
                        (imp.alias.as_deref() == Some(local)).then(|| "default".to_string())
                    } else {
                        imp.imported_names
                            .iter()
                            .zip(&imp.local_names)
                            .find(|(_, bound)| bound.as_str() == local)
                            .map(|(name, _)| name.clone())
                    };
                    let Some(imported) = imported else {
                        continue;
                    };
                    if let Some(target) = self
                        .resolve_import_path(&ext.file_path, &ext.language, &imp.module_specifier)
                        .map(ResolvedImportTarget::into_path)
                    {
                        if imported == "*" {
                            node.namespace_reexports
                                .entry(export.exported_name.clone())
                                .or_insert(target);
                        } else {
                            node.named_reexports
                                .entry(export.exported_name.clone())
                                .or_insert((target, imported));
                        }
                        break;
                    }
                }
            }
            if node.is_empty() {
                continue;
            }
            node.wildcard_reexports.sort();
            node.wildcard_reexports.dedup();
            match graph.entry(ext.file_path.clone()) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(node);
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    let existing = slot.get_mut();
                    existing
                        .namespace_reexports
                        .extend(node.namespace_reexports);
                    existing.named_reexports.extend(node.named_reexports);
                    existing.wildcard_reexports.extend(node.wildcard_reexports);
                    existing.wildcard_reexports.sort();
                    existing.wildcard_reexports.dedup();
                }
            }
        }

        self.ts_export_graph.replace(graph);
    }

    /// Resolve a single namespace export segment `segment` on `module_file`
    /// through `namespace_reexports`, `named_reexports`, and `wildcard_reexports`,
    /// guarding against cycles and refusing ambiguous wildcard branches.
    pub(super) fn ts_export_graph_resolve_namespace_segment(
        &self,
        module_file: &str,
        segment: &str,
    ) -> Option<String> {
        let mut visited = BTreeSet::new();
        self.ts_export_graph_resolve_namespace_segment_inner(module_file, segment, 0, &mut visited)
    }

    fn ts_export_graph_resolve_namespace_segment_inner(
        &self,
        module_file: &str,
        segment: &str,
        depth: usize,
        visited: &mut BTreeSet<(String, String)>,
    ) -> Option<String> {
        if depth >= TS_EXPORT_GRAPH_MAX_DEPTH {
            return None;
        }
        let key = (module_file.to_string(), segment.to_string());
        if !visited.insert(key) {
            return None;
        }
        let node = self.ts_export_graph.get(module_file)?;
        if let Some(target) = node.namespace_reexports.get(segment) {
            return self
                .file_symbols
                .contains_key(target.as_str())
                .then(|| target.clone());
        }
        if let Some((target_file, source_name)) = node.named_reexports.get(segment) {
            if source_name == "*" {
                return self
                    .file_symbols
                    .contains_key(target_file.as_str())
                    .then(|| target_file.clone());
            }
            return self.ts_export_graph_resolve_namespace_segment_inner(
                target_file,
                source_name,
                depth + 1,
                visited,
            );
        }
        let mut hits: BTreeSet<String> = BTreeSet::new();
        for wc_target in &node.wildcard_reexports {
            let mut branch_visited = visited.clone();
            if let Some(found) = self.ts_export_graph_resolve_namespace_segment_inner(
                wc_target,
                segment,
                depth + 1,
                &mut branch_visited,
            ) {
                hits.insert(found);
                if hits.len() > 1 {
                    return None;
                }
            }
        }
        (hits.len() == 1).then(|| hits.into_iter().next().unwrap())
    }

    /// Walk zero or more namespace segments (`["core"]`, `["z", "core"]`) from
    /// `start_module` over the TypeScript module export graph, returning the
    /// target module file if the path resolves uniquely without cycles.
    pub(super) fn ts_export_graph_resolve_namespace_path(
        &self,
        start_module: &str,
        segments: &[&str],
    ) -> Option<String> {
        if segments.len() > TS_EXPORT_GRAPH_MAX_DEPTH {
            return None;
        }
        let mut current = start_module.to_string();
        for segment in segments {
            if !Self::is_plain_ident(segment) {
                return None;
            }
            current = self.ts_export_graph_resolve_namespace_segment(&current, segment)?;
        }
        Some(current)
    }

    /// Resolve an exported member `member` on `module_file` through local
    /// declarations, `default_exports`, `named_reexports`, and
    /// `wildcard_reexports`, with cycle guards and ambiguity refusal.
    pub(super) fn ts_export_graph_resolve_member(
        &self,
        module_file: &str,
        member: &str,
    ) -> Option<(String, String)> {
        let mut visited = BTreeSet::new();
        self.ts_export_graph_resolve_member_inner(module_file, member, 0, &mut visited)
    }

    /// Look up an exported member in a TypeScript/JavaScript module file.
    /// Delegates to [`Self::lookup_in_package`] first; only when that returns
    /// `None` does it check for a TS companion pair (`export interface Foo` +
    /// `export const Foo = $constructor(...)`) sharing one identity, admitting
    /// the single `Function`/`Class` declaration when every other same-file
    /// file-level declaration of `name` is an `Interface`.
    fn ts_lookup_module_member(&self, module_file: &str, name: &str) -> Option<(String, String)> {
        if let Some(hit) = self.lookup_in_package(module_file, name) {
            return Some(hit);
        }
        let hits = self.symbol_index.get(name)?;
        let mut callable: Option<String> = None;
        for (path, kind, fam, identity) in hits {
            if path != module_file
                || *fam != LangFamily::JsTs
                || !self.declared_at_file_level(path, identity)
            {
                continue;
            }
            match kind {
                SymbolKind::Function | SymbolKind::Class => {
                    if callable.is_some() {
                        return None;
                    }
                    callable = Some(identity.to_string());
                }
                SymbolKind::Interface => {}
                _ => return None,
            }
        }
        callable.map(|id| (module_file.to_string(), id))
    }

    fn ts_export_graph_resolve_member_inner(
        &self,
        module_file: &str,
        member: &str,
        depth: usize,
        visited: &mut BTreeSet<(String, String)>,
    ) -> Option<(String, String)> {
        if depth >= TS_EXPORT_GRAPH_MAX_DEPTH {
            return None;
        }
        let key = (module_file.to_string(), member.to_string());
        if !visited.insert(key) {
            return None;
        }
        if member == "default" {
            if let Some(local) = self.default_exports.get(module_file) {
                if let Some(hit) = self.ts_lookup_module_member(module_file, local) {
                    return Some(hit);
                }
            }
        }
        if let Some(hit) = self.ts_lookup_module_member(module_file, member) {
            return Some(hit);
        }
        let node = self.ts_export_graph.get(module_file)?;
        if let Some((target_file, source_name)) = node.named_reexports.get(member) {
            if source_name == "*" {
                return None;
            }
            return self.ts_export_graph_resolve_member_inner(
                target_file,
                source_name,
                depth + 1,
                visited,
            );
        }
        let mut hits: BTreeSet<(String, String)> = BTreeSet::new();
        for wc_target in &node.wildcard_reexports {
            let mut branch_visited = visited.clone();
            if let Some(found) = self.ts_export_graph_resolve_member_inner(
                wc_target,
                member,
                depth + 1,
                &mut branch_visited,
            ) {
                hits.insert(found);
                if hits.len() > 1 {
                    return None;
                }
            }
        }
        (hits.len() == 1).then(|| hits.into_iter().next().unwrap())
    }

    /// Resolve a receiver namespace path (`z`, `z.core`, `zStar.z.core`) and
    /// final `member` name from `caller_file` over the TypeScript module export
    /// graph. The leftmost segment must be an imported module/namespace handle
    /// (not a value import or a type import).
    pub(super) fn ts_export_graph_resolve_receiver_member(
        &self,
        caller_file: &str,
        scope: Option<&str>,
        receiver: &str,
        member: &str,
    ) -> Option<(String, String)> {
        if !Self::is_plain_ident(member) {
            return None;
        }
        let mut parts = receiver.split('.');
        let root = parts.next()?;
        if !Self::is_plain_ident(root) {
            return None;
        }
        let ns_segments: Vec<&str> = parts.collect();
        if ns_segments.iter().any(|seg| !Self::is_plain_ident(seg)) {
            return None;
        }
        if self.is_value_import(caller_file, root) || self.imports_a_type(caller_file, root) {
            return None;
        }
        let (target_file, _) =
            self.import_binding_at(LangFamily::JsTs, caller_file, scope, root)?;
        let leaf_module = self.ts_export_graph_resolve_namespace_path(target_file, &ns_segments)?;
        self.ts_export_graph_resolve_member(&leaf_module, member)
    }
}
