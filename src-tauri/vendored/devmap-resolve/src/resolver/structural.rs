//! Structural object-type table with bounded fixed-point propagation for JS/TS/TSX/Svelte.
//!
//! Maps each JS/TS factory symbol (`StructuralKey::Factory`) and structural
//! TypeScript `type` object alias (`StructuralKey::TypeAlias`) to its resolved
//! property-to-target / property-to-shape map (`StructuralShape`).
//!
//! Runs a bounded fixed-point propagation pass after per-file indexing in
//! [`Resolver::index_extractions`] to resolve:
//! - Forwarded factory locals (`const store = createRepoStore(); return { store, graph };`)
//! - Multi-hop factory harnesses (`harness().store.openRepo()`)
//! - Destructured local bindings (`const { store } = makeStore(); store.openRepo()`)
//! - Structural type-alias constructors and React `<Context.Provider value={...}>`
//!   wiring (`makeAuth(): Auth` -> `useAuth(): Auth` -> `auth.signOut()`).
//!
//! Sound abstention: mutated/non-const locals, conditional/multi-return factories,
//! unknown spreads, and ambiguous multi-factory structural aliases resolve to
//! `StructuralMember::Opaque` / `ObjectMember::Abstain`.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::Hash as _;

use devmap_extract::model::{
    Extraction, FactoryLocalInit, LocalBinding, StructuralProperty, StructuralShapeFact,
    StructuralValueExpr, SymbolKind,
};

use super::deps::{DetHasher, Fingerprint};
use super::jsobjects::ObjectMember;
use super::*;

/// Maximum fixed-point propagation rounds across the corpus.
const MAX_PROPAGATION_ROUNDS: usize = 6;
/// Maximum nested property / expression walk depth.
const MAX_WALK_DEPTH: usize = 4;

/// Key in `Resolver::structural_types`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub(super) enum StructuralKey {
    /// `(file_path, factory_qualified_name)`
    Factory(String, String),
    /// `(file_path, alias_name)`
    TypeAlias(String, String),
}

impl Fingerprint for StructuralKey {
    fn fingerprint(&self, h: &mut DetHasher) {
        match self {
            Self::Factory(file, qname) => {
                0u8.hash(h);
                file.fingerprint(h);
                qname.fingerprint(h);
            }
            Self::TypeAlias(file, name) => {
                1u8.hash(h);
                file.fingerprint(h);
                name.fingerprint(h);
            }
        }
    }
}

/// Resolved target of one property in a [`StructuralShape`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum StructuralMember {
    /// Concrete declared symbol `(file, qualified_name)`.
    Symbol(String, String),
    /// Nested structural shape (another factory or structural type alias).
    Shape(StructuralKey),
    /// Nominal class/interface type name.
    NominalType(String),
    /// Inline nested object literal (depth-bounded).
    InlineObject(BTreeMap<String, StructuralMember>),
    /// Sound abstention: mutated, conditional, computed, or ambiguous.
    Opaque,
}

impl Fingerprint for StructuralMember {
    fn fingerprint(&self, h: &mut DetHasher) {
        match self {
            Self::Symbol(file, sym) => {
                0u8.hash(h);
                file.fingerprint(h);
                sym.fingerprint(h);
            }
            Self::Shape(key) => {
                1u8.hash(h);
                key.fingerprint(h);
            }
            Self::NominalType(ty) => {
                2u8.hash(h);
                ty.fingerprint(h);
            }
            Self::InlineObject(members) => {
                3u8.hash(h);
                members.fingerprint(h);
            }
            Self::Opaque => {
                4u8.hash(h);
            }
        }
    }
}

/// Property map for one factory or structural type alias.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct StructuralShape {
    pub(super) members: BTreeMap<String, StructuralMember>,
    pub(super) has_unknown: bool,
}

impl Fingerprint for StructuralShape {
    fn fingerprint(&self, h: &mut DetHasher) {
        self.members.fingerprint(h);
        self.has_unknown.fingerprint(h);
    }
}

struct RawFactory<'a> {
    file: String,
    qname: String,
    return_type: Option<String>,
    properties: &'a [StructuralProperty],
    local_inits: &'a [FactoryLocalInit],
}

struct RawProvider<'a> {
    file: String,
    context_name: String,
    value: &'a StructuralValueExpr,
}

impl Resolver {
    /// Build `self.structural_types` and `self.structural_aliases_by_name` via
    /// bounded fixed-point propagation over all JS/TS/TSX/Svelte extractions.
    pub(super) fn build_structural_types(&mut self, extractions: &[Extraction]) {
        let mut raw_factories: Vec<RawFactory<'_>> = Vec::new();
        let mut factory_name_counts: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut raw_aliases: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
        let mut aliases_by_name: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut context_types: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut raw_providers: Vec<RawProvider<'_>> = Vec::new();

        for ext in extractions {
            if ext.structural_shapes.is_empty() {
                continue;
            }
            for fact in &ext.structural_shapes {
                match fact {
                    StructuralShapeFact::Factory {
                        name,
                        return_type,
                        properties,
                        local_inits,
                        ..
                    } => {
                        *factory_name_counts
                            .entry((ext.file_path.clone(), name.clone()))
                            .or_insert(0) += 1;
                        let qname = format!("{}::{name}", ext.file_path);
                        raw_factories.push(RawFactory {
                            file: ext.file_path.clone(),
                            qname,
                            return_type: return_type.clone(),
                            properties,
                            local_inits,
                        });
                    }
                    StructuralShapeFact::TypeAlias { name, members, .. } => {
                        raw_aliases.insert((ext.file_path.clone(), name.clone()), members.clone());
                        aliases_by_name
                            .entry(name.clone())
                            .or_default()
                            .insert(ext.file_path.clone());
                    }
                    StructuralShapeFact::ContextType {
                        context_name,
                        type_name,
                        ..
                    } => {
                        context_types.insert(
                            (ext.file_path.clone(), context_name.clone()),
                            type_name.clone(),
                        );
                    }
                    StructuralShapeFact::ContextProvider {
                        context_name,
                        value,
                        ..
                    } => {
                        raw_providers.push(RawProvider {
                            file: ext.file_path.clone(),
                            context_name: context_name.clone(),
                            value,
                        });
                    }
                }
            }
        }

        if raw_factories.is_empty() && raw_aliases.is_empty() {
            return;
        }

        // Discard duplicate same-file factories of the same name (sound abstention),
        // and factories whose explicit return type names a nominal class/interface
        // (not a structural `type` alias) so nominal return-type resolution and its
        // ambiguity abstention remain authoritative.
        raw_factories.retain(|f| {
            let bare = f.qname.rsplit("::").next().unwrap_or(&f.qname);
            let unique_name = factory_name_counts
                .get(&(f.file.clone(), bare.to_string()))
                .copied()
                .unwrap_or(0)
                == 1;
            if !unique_name {
                return false;
            }
            if let Some(rt) = f.return_type.as_deref() {
                if !aliases_by_name.contains_key(rt)
                    && self.symbol_index.get(rt).is_some_and(|hits| {
                        hits.iter().any(|(_, kind, _, _)| {
                            matches!(
                                kind,
                                SymbolKind::Class
                                    | SymbolKind::Interface
                                    | SymbolKind::Struct
                                    | SymbolKind::Trait
                            )
                        })
                    })
                {
                    return false;
                }
            }
            true
        });

        for (name, files) in &aliases_by_name {
            self.structural_aliases_by_name
                .insert(name.clone(), files.iter().cloned().collect());
        }

        let mut shapes: BTreeMap<StructuralKey, StructuralShape> = BTreeMap::new();
        for f in &raw_factories {
            shapes.insert(
                StructuralKey::Factory(f.file.clone(), f.qname.clone()),
                StructuralShape::default(),
            );
        }
        for (file, name) in raw_aliases.keys() {
            shapes.insert(
                StructuralKey::TypeAlias(file.clone(), name.clone()),
                StructuralShape::default(),
            );
        }

        for _round in 0..MAX_PROPAGATION_ROUNDS {
            let mut changed = false;

            // 1. Evaluate every factory's return shape using current shapes table.
            for f in &raw_factories {
                let key = StructuralKey::Factory(f.file.clone(), f.qname.clone());
                let new_shape = self.evaluate_factory_shape(f, &shapes);
                if shapes.get(&key) != Some(&new_shape) {
                    shapes.insert(key, new_shape);
                    changed = true;
                }
            }

            // 2. Propagate factory & JSX Context.Provider shapes into structural TypeAliases.
            if !raw_aliases.is_empty() {
                let mut alias_contributors: BTreeMap<(String, String), Vec<StructuralShape>> =
                    BTreeMap::new();

                // 2a. Factories whose explicit return_type names a structural TypeAlias.
                for f in &raw_factories {
                    let Some(rt) = f.return_type.as_deref() else {
                        continue;
                    };
                    let Some(alias_file) = self.resolve_structural_alias_file(&f.file, rt) else {
                        continue;
                    };
                    let f_key = StructuralKey::Factory(f.file.clone(), f.qname.clone());
                    if let Some(f_shape) = shapes.get(&f_key) {
                        alias_contributors
                            .entry((alias_file, rt.to_string()))
                            .or_default()
                            .push(f_shape.clone());
                    }
                }

                // 2b. JSX `<Context.Provider value={...}>` bindings.
                for prov in &raw_providers {
                    let Some((ctx_file, type_name)) =
                        self.resolve_context_type(&prov.file, &prov.context_name, &context_types)
                    else {
                        continue;
                    };
                    let Some(alias_file) =
                        self.resolve_structural_alias_file(&ctx_file, &type_name)
                    else {
                        continue;
                    };
                    let empty_env = BTreeMap::new();
                    let val = self.eval_structural_value_expr(
                        &prov.file, None, prov.value, &empty_env, &shapes, 0,
                    );
                    let contrib = match val {
                        StructuralMember::Shape(target_key) => shapes.get(&target_key).cloned(),
                        StructuralMember::InlineObject(members) => Some(StructuralShape {
                            members,
                            has_unknown: false,
                        }),
                        _ => None,
                    };
                    if let Some(c) = contrib {
                        alias_contributors
                            .entry((alias_file, type_name))
                            .or_default()
                            .push(c);
                    }
                }

                for ((alias_file, alias_name), contribs) in alias_contributors {
                    let key = StructuralKey::TypeAlias(alias_file.clone(), alias_name.clone());
                    let allowed = raw_aliases.get(&(alias_file, alias_name));
                    let merged = merge_alias_contributors(&contribs, allowed);
                    if shapes.get(&key) != Some(&merged) {
                        shapes.insert(key, merged);
                        changed = true;
                    }
                }
            }

            if !changed {
                break;
            }
        }

        for (key, shape) in shapes {
            self.structural_types.insert(key, shape);
        }
    }

    fn resolve_context_type(
        &self,
        file: &str,
        context_name: &str,
        context_types: &BTreeMap<(String, String), String>,
    ) -> Option<(String, String)> {
        if let Some(ty) = context_types.get(&(file.to_string(), context_name.to_string())) {
            return Some((file.to_string(), ty.clone()));
        }
        if let Some((target_file, target_sym)) = self
            .import_bindings
            .get(file)
            .and_then(|m| m.get(context_name))
        {
            if let Some(ty) = context_types.get(&(target_file.clone(), target_sym.clone())) {
                return Some((target_file.clone(), ty.clone()));
            }
        }
        None
    }

    /// Resolve a bare structural `type` alias name written in `file` to the file
    /// that declares it. Returns `None` when no structural alias exists or when
    /// ambiguous across multiple files without an import.
    pub(super) fn resolve_structural_alias_file(
        &self,
        file: &str,
        alias_name: &str,
    ) -> Option<String> {
        let files = self.structural_aliases_by_name.get(alias_name)?;
        if files.iter().any(|f| f == file) {
            return Some(file.to_string());
        }
        if let Some((target_file, _)) = self
            .import_bindings
            .get(file)
            .and_then(|m| m.get(alias_name))
        {
            if files.iter().any(|f| f == target_file) {
                return Some(target_file.clone());
            }
        }
        if let [only] = files.as_slice() {
            return Some(only.clone());
        }
        None
    }

    fn evaluate_factory_shape(
        &self,
        f: &RawFactory<'_>,
        shapes: &BTreeMap<StructuralKey, StructuralShape>,
    ) -> StructuralShape {
        // Evaluate local initializers in 2 mini-passes so `const b = a.api`
        // resolves even when `b` sorts alphabetically before `a`.
        let mut local_env: BTreeMap<&str, StructuralMember> = BTreeMap::new();
        for _ in 0..2 {
            for li in f.local_inits {
                let mut val = self.eval_structural_value_expr(
                    &f.file,
                    Some(&f.qname),
                    &li.init,
                    &local_env,
                    shapes,
                    0,
                );
                // Unmutated `const` locals initialized by a wrapper call like
                // `const goToHome = useCallback(() => 1, [])` have no structural
                // shape from `useCallback`, but tree-sitter indexes the inner
                // callable in `scope_children`. Keep `StructuralValueExpr::Opaque`
                // (non-const, reassigned, mutated, or duplicate locals) opaque.
                if val == StructuralMember::Opaque && li.init != StructuralValueExpr::Opaque {
                    if let Some(children) =
                        self.scope_children
                            .get(&(f.file.clone(), f.qname.clone(), li.name.clone()))
                    {
                        let callables: Vec<&Arc<str>> = children
                            .iter()
                            .filter(|(kind, _)| {
                                matches!(kind, SymbolKind::Function | SymbolKind::Method)
                            })
                            .map(|(_, id)| id)
                            .collect();
                        if let [only] = callables.as_slice() {
                            val = StructuralMember::Symbol(f.file.clone(), only.to_string());
                        }
                    }
                }
                local_env.insert(li.name.as_str(), val);
            }
        }

        let mut shape = StructuralShape::default();
        self.apply_structural_properties(
            &f.file,
            &f.qname,
            f.properties,
            &local_env,
            shapes,
            &mut shape,
            0,
        );
        shape
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_structural_properties(
        &self,
        file: &str,
        factory_qname: &str,
        properties: &[StructuralProperty],
        local_env: &BTreeMap<&str, StructuralMember>,
        shapes: &BTreeMap<StructuralKey, StructuralShape>,
        out: &mut StructuralShape,
        depth: usize,
    ) {
        if depth > MAX_WALK_DEPTH {
            out.has_unknown = true;
            return;
        }
        for prop in properties {
            match prop {
                StructuralProperty::Inline { key } => {
                    let qualified = format!("{factory_qname}.{key}");
                    let declared = self.symbol_index.get(&qualified).is_some_and(|hits| {
                        hits.iter()
                            .any(|(path, _, _, identity)| path == file && **identity == *qualified)
                    });
                    out.members.insert(
                        key.clone(),
                        if declared {
                            StructuralMember::Symbol(file.to_string(), qualified)
                        } else {
                            StructuralMember::Opaque
                        },
                    );
                }
                StructuralProperty::Call { key, callee } => {
                    let val = self.eval_structural_call(file, Some(factory_qname), callee, shapes);
                    out.members.insert(key.clone(), val);
                }
                StructuralProperty::Forward { key, value } => {
                    let resolved = if let Some(local_val) = local_env.get(value.as_str()) {
                        local_val.clone()
                    } else if let Some(children) = self.scope_children.get(&(
                        file.to_string(),
                        factory_qname.to_string(),
                        value.clone(),
                    )) {
                        let callables: Vec<&Arc<str>> = children
                            .iter()
                            .filter(|(kind, _)| {
                                matches!(kind, SymbolKind::Function | SymbolKind::Method)
                            })
                            .map(|(_, id)| id)
                            .collect();
                        if let [only] = callables.as_slice() {
                            StructuralMember::Symbol(file.to_string(), only.to_string())
                        } else {
                            StructuralMember::Opaque
                        }
                    } else if self.scope_declares_local(file, factory_qname, value) {
                        StructuralMember::Opaque
                    } else if let Some((decl_file, init_shape)) =
                        self.js_module_value_factory(file, value)
                    {
                        self.eval_structural_call(&decl_file, None, &init_shape, shapes)
                    } else if let Some((found_file, sym)) =
                        self.structural_forwarded_decl(file, value)
                    {
                        StructuralMember::Symbol(found_file, sym)
                    } else {
                        StructuralMember::Opaque
                    };
                    out.members.insert(key.clone(), resolved);
                }
                StructuralProperty::Member { key, base, member } => {
                    let val = self.eval_structural_member_expr(
                        file,
                        Some(factory_qname),
                        base,
                        member,
                        local_env,
                        shapes,
                        depth + 1,
                    );
                    out.members.insert(key.clone(), val);
                }
                StructuralProperty::Nested { key, properties } => {
                    if depth >= MAX_WALK_DEPTH {
                        out.members.insert(key.clone(), StructuralMember::Opaque);
                    } else {
                        let mut nested = StructuralShape::default();
                        self.apply_structural_properties(
                            file,
                            factory_qname,
                            properties,
                            local_env,
                            shapes,
                            &mut nested,
                            depth + 1,
                        );
                        if nested.has_unknown {
                            out.members.insert(key.clone(), StructuralMember::Opaque);
                        } else {
                            out.members.insert(
                                key.clone(),
                                StructuralMember::InlineObject(nested.members),
                            );
                        }
                    }
                }
                StructuralProperty::Spread { expr } => {
                    let target = if let Some(callee) = expr.strip_suffix("()") {
                        self.eval_structural_call(file, Some(factory_qname), callee, shapes)
                    } else if let Some(local_val) = local_env.get(expr.as_str()) {
                        local_val.clone()
                    } else if let Some((decl_file, init_shape)) =
                        self.js_module_value_factory(file, expr)
                    {
                        self.eval_structural_call(&decl_file, None, &init_shape, shapes)
                    } else {
                        StructuralMember::Opaque
                    };
                    match target {
                        StructuralMember::Shape(target_key) => {
                            if let Some(target_shape) = shapes.get(&target_key) {
                                if target_shape.has_unknown {
                                    out.members.clear();
                                    out.has_unknown = true;
                                }
                                for (k, v) in &target_shape.members {
                                    out.members.insert(k.clone(), v.clone());
                                }
                            } else {
                                out.members.clear();
                                out.has_unknown = true;
                            }
                        }
                        StructuralMember::InlineObject(members) => {
                            for (k, v) in members {
                                out.members.insert(k, v);
                            }
                        }
                        _ => {
                            out.members.clear();
                            out.has_unknown = true;
                        }
                    }
                }
                StructuralProperty::Opaque { key } => {
                    out.members.insert(key.clone(), StructuralMember::Opaque);
                }
                StructuralProperty::Unknown => {
                    out.members.clear();
                    out.has_unknown = true;
                }
            }
        }
    }

    fn eval_structural_value_expr(
        &self,
        file: &str,
        scope: Option<&str>,
        expr: &StructuralValueExpr,
        local_env: &BTreeMap<&str, StructuralMember>,
        shapes: &BTreeMap<StructuralKey, StructuralShape>,
        depth: usize,
    ) -> StructuralMember {
        if depth > MAX_WALK_DEPTH {
            return StructuralMember::Opaque;
        }
        match expr {
            StructuralValueExpr::Call(callee) => {
                self.eval_structural_call(file, scope, callee, shapes)
            }
            StructuralValueExpr::Ident(name) => {
                if let Some(v) = local_env.get(name.as_str()) {
                    return v.clone();
                }
                if let Some(sc) = scope {
                    if self.scope_declares_local(file, sc, name) {
                        return StructuralMember::Opaque;
                    }
                }
                if let Some((decl_file, init_shape)) = self.js_module_value_factory(file, name) {
                    return self.eval_structural_call(&decl_file, None, &init_shape, shapes);
                }
                if let Some((found_file, sym)) = self.structural_forwarded_decl(file, name) {
                    return StructuralMember::Symbol(found_file, sym);
                }
                StructuralMember::Opaque
            }
            StructuralValueExpr::DestructuredCall { callee, member } => {
                let target = self.eval_structural_call(file, scope, callee, shapes);
                lookup_member_in_shapes(&target, member, shapes).unwrap_or(StructuralMember::Opaque)
            }
            StructuralValueExpr::Member { base, member } => self.eval_structural_member_expr(
                file,
                scope,
                base,
                member,
                local_env,
                shapes,
                depth + 1,
            ),
            StructuralValueExpr::Object(props) => {
                if depth >= MAX_WALK_DEPTH {
                    return StructuralMember::Opaque;
                }
                let mut nested = StructuralShape::default();
                let owner = scope.unwrap_or(file);
                self.apply_structural_properties(
                    file,
                    owner,
                    props,
                    local_env,
                    shapes,
                    &mut nested,
                    depth + 1,
                );
                if nested.has_unknown {
                    StructuralMember::Opaque
                } else {
                    StructuralMember::InlineObject(nested.members)
                }
            }
            StructuralValueExpr::Opaque => StructuralMember::Opaque,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_structural_member_expr(
        &self,
        file: &str,
        _scope: Option<&str>,
        base: &str,
        member: &str,
        local_env: &BTreeMap<&str, StructuralMember>,
        shapes: &BTreeMap<StructuralKey, StructuralShape>,
        depth: usize,
    ) -> StructuralMember {
        if depth > MAX_WALK_DEPTH {
            return StructuralMember::Opaque;
        }
        let mut parts = base.split('.');
        let Some(root) = parts.next() else {
            return StructuralMember::Opaque;
        };
        let mut current = if let Some(v) = local_env.get(root) {
            v.clone()
        } else if let Some((decl_file, init_shape)) = self.js_module_value_factory(file, root) {
            self.eval_structural_call(&decl_file, None, &init_shape, shapes)
        } else {
            return StructuralMember::Opaque;
        };
        for seg in parts {
            let Some(next) = lookup_member_in_shapes(&current, seg, shapes) else {
                return StructuralMember::Opaque;
            };
            current = next;
        }
        lookup_member_in_shapes(&current, member, shapes).unwrap_or(StructuralMember::Opaque)
    }

    fn eval_structural_call(
        &self,
        file: &str,
        scope: Option<&str>,
        callee: &str,
        shapes: &BTreeMap<StructuralKey, StructuralShape>,
    ) -> StructuralMember {
        let Some((callee_file, callee_qname)) =
            self.resolve_factory_callee(LangFamily::JsTs, file, scope, callee)
        else {
            return StructuralMember::Opaque;
        };
        let factory_key = StructuralKey::Factory(callee_file.clone(), callee_qname.clone());
        if shapes.contains_key(&factory_key) {
            return StructuralMember::Shape(factory_key);
        }
        if let Some(written) = self.return_types.get(&(callee_file.clone(), callee_qname)) {
            if let Some(nominal) =
                Self::admissible_nominal_type_for(Some(LangFamily::JsTs), written)
            {
                if let Some(alias_file) = self.resolve_structural_alias_file(&callee_file, &nominal)
                {
                    return StructuralMember::Shape(StructuralKey::TypeAlias(alias_file, nominal));
                }
                return StructuralMember::NominalType(nominal);
            }
        }
        StructuralMember::Opaque
    }

    fn structural_forwarded_decl(&self, file: &str, identifier: &str) -> Option<(String, String)> {
        match self
            .import_bindings
            .get(file)
            .and_then(|bindings| bindings.get(identifier))
        {
            Some((target_file, target_symbol)) => {
                self.lookup_in_package(target_file, target_symbol)
            }
            None => self.lookup_in_package(file, identifier),
        }
    }

    // -------------------------------------------------------------------------
    // Query API (used during parallel per-file resolution)
    // -------------------------------------------------------------------------

    /// Fallback nominal return type for `value_types.rs` and `receiver_types.rs`
    /// when `self.return_types` has no entry or when `shape` is a destructured
    /// factory property (`makeStore().store`).
    pub(super) fn structural_value_nominal_type(
        &self,
        file: &str,
        scope: Option<&str>,
        shape: &str,
    ) -> Option<String> {
        if self.structural_types.is_empty() {
            return None;
        }
        let member = self.resolve_structural_expr(file, scope, shape, None, true, 0)?;
        match member {
            StructuralMember::NominalType(ty) => Some(ty),
            _ => None,
        }
    }

    /// Resolve a member access `receiver.member` through `self.structural_types`.
    ///
    /// When `allow_shape_as_target` is `true` (value references like `makeStore().store`),
    /// a property whose value is `StructuralMember::Shape(Factory(f, q))` binds to
    /// `(f, q)`. For calls (`store.openRepo()`), pass `allow_shape_as_target = false`
    /// so only concrete callable symbols bind.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn structural_member_target(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
        first_binding: Option<&LocalBinding>,
        exact_binding: Option<&LocalBinding>,
        chained_call: bool,
        member: &str,
        allow_shape_as_target: bool,
    ) -> ObjectMember {
        if self.structural_types.is_empty() {
            return ObjectMember::Absent;
        }
        let Some(recv_val) = self.resolve_structural_receiver(
            file,
            scope,
            receiver,
            first_binding,
            exact_binding,
            chained_call,
        ) else {
            return ObjectMember::Absent;
        };
        self.lookup_structural_member(&recv_val, member, allow_shape_as_target, 0)
    }

    fn resolve_structural_receiver(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
        first_binding: Option<&LocalBinding>,
        exact_binding: Option<&LocalBinding>,
        chained_call: bool,
    ) -> Option<StructuralMember> {
        if let Some(binding) = exact_binding {
            // 1. Follow binding's initializer (`const { store } = makeStore()`, `const auth = useAuth()`).
            if let Some(init) = binding.initializer.as_deref() {
                if let Some(val) = self.resolve_structural_expr(
                    file,
                    binding.scope.as_deref().or(scope),
                    init,
                    None,
                    true,
                    0,
                ) {
                    return Some(val);
                }
            }
            // 2. Follow explicit structural TypeAlias annotation (`auth: Auth`).
            if let Some(dt) = binding.declared_type.as_deref() {
                if let Some(nominal) = Self::admissible_nominal_type_for(Some(LangFamily::JsTs), dt)
                {
                    if let Some(alias_file) = self.resolve_structural_alias_file(file, &nominal) {
                        return Some(StructuralMember::Shape(StructuralKey::TypeAlias(
                            alias_file, nominal,
                        )));
                    }
                }
            }
            // 3. Fall back to receiver_type_for if it resolved to a structural TypeAlias.
            if let Some(ty) = self.receiver_type_for(file, scope, receiver, Some(binding)) {
                if let Some(alias_file) = self.resolve_structural_alias_file(file, &ty) {
                    return Some(StructuralMember::Shape(StructuralKey::TypeAlias(
                        alias_file, ty,
                    )));
                }
            }
            return None;
        }

        // Chained property on a local binding: `const h = harness(); h.store.openRepo()`
        if let Some(binding) = first_binding {
            if let Some(rest) = receiver
                .strip_prefix(binding.name.as_str())
                .and_then(|s| s.strip_prefix('.'))
            {
                let base = self.resolve_structural_receiver(
                    file,
                    scope,
                    &binding.name,
                    Some(binding),
                    Some(binding),
                    false,
                )?;
                return self.walk_structural_path(&base, rest, 0);
            }
            return None;
        }

        // Unshadowed receiver: direct factory call, chained factory call, or module singleton.
        if let Some(val) =
            self.resolve_structural_expr(file, scope, receiver, None, chained_call, 0)
        {
            return Some(val);
        }

        // Unshadowed receiver typed by a structural TypeAlias (e.g. module-level `const auth: Auth = ...`).
        if let Some(ty) = self.receiver_type_for(file, scope, receiver, None) {
            if let Some(alias_file) = self.resolve_structural_alias_file(file, &ty) {
                return Some(StructuralMember::Shape(StructuralKey::TypeAlias(
                    alias_file, ty,
                )));
            }
        }
        None
    }

    fn resolve_structural_expr(
        &self,
        file: &str,
        scope: Option<&str>,
        expr: &str,
        site_binding: Option<&LocalBinding>,
        is_call: bool,
        depth: usize,
    ) -> Option<StructuralMember> {
        if depth > MAX_WALK_DEPTH || expr.is_empty() {
            return None;
        }
        // Destructured or chained call shape: `makeStore().store` or `harness().store.api`.
        if let Some((callee, rest)) = expr.split_once("().") {
            let base = self.resolve_structural_callee(file, scope, callee)?;
            return self.walk_structural_path(&base, rest, depth + 1);
        }
        if let Some(callee) = expr.strip_suffix("()") {
            return self.resolve_structural_callee(file, scope, callee);
        }
        if let Some(binding) = site_binding {
            if let Some(init) = binding.initializer.as_deref() {
                return self.resolve_structural_expr(
                    file,
                    binding.scope.as_deref().or(scope),
                    init,
                    None,
                    true,
                    depth + 1,
                );
            }
        }
        if is_call {
            if let Some(val) = self.resolve_structural_callee(file, scope, expr) {
                return Some(val);
            }
        }
        // Dotted expression: `harness.store` (chained call reduced) or `singleton.prop`.
        if let Some((root, rest)) = expr.split_once('.') {
            if let Some((decl_file, init_shape)) = self.js_module_value_factory(file, root) {
                if let Some(base) = self.resolve_structural_callee(&decl_file, None, &init_shape) {
                    return self.walk_structural_path(&base, rest, depth + 1);
                }
            }
            if is_call {
                if let Some(base) = self.resolve_structural_callee(file, scope, root) {
                    return self.walk_structural_path(&base, rest, depth + 1);
                }
            }
        }
        if let Some((decl_file, init_shape)) = self.js_module_value_factory(file, expr) {
            return self.resolve_structural_callee(&decl_file, None, &init_shape);
        }
        None
    }

    fn resolve_structural_callee(
        &self,
        file: &str,
        scope: Option<&str>,
        callee: &str,
    ) -> Option<StructuralMember> {
        let (callee_file, callee_qname) =
            self.resolve_factory_callee(LangFamily::JsTs, file, scope, callee)?;
        let factory_key = StructuralKey::Factory(callee_file.clone(), callee_qname.clone());
        if self.structural_types.contains_key(&factory_key) {
            return Some(StructuralMember::Shape(factory_key));
        }
        if let Some(written) = self.return_types.get(&(callee_file.clone(), callee_qname)) {
            if let Some(nominal) =
                Self::admissible_nominal_type_for(Some(LangFamily::JsTs), written)
            {
                if let Some(alias_file) = self.resolve_structural_alias_file(&callee_file, &nominal)
                {
                    return Some(StructuralMember::Shape(StructuralKey::TypeAlias(
                        alias_file, nominal,
                    )));
                }
                return Some(StructuralMember::NominalType(nominal));
            }
        }
        None
    }

    fn walk_structural_path(
        &self,
        base: &StructuralMember,
        path: &str,
        depth: usize,
    ) -> Option<StructuralMember> {
        let mut current = base.clone();
        for (i, seg) in path.split('.').enumerate() {
            if depth + i > MAX_WALK_DEPTH || seg.is_empty() {
                return None;
            }
            current = match current {
                StructuralMember::Shape(key) => {
                    let shape = self.structural_types.get(&key)?;
                    shape.members.get(seg)?.clone()
                }
                StructuralMember::InlineObject(members) => members.get(seg)?.clone(),
                _ => return None,
            };
        }
        Some(current)
    }

    fn lookup_structural_member(
        &self,
        recv: &StructuralMember,
        member: &str,
        allow_shape_as_target: bool,
        depth: usize,
    ) -> ObjectMember {
        if depth > MAX_WALK_DEPTH {
            return ObjectMember::Abstain;
        }
        let (found, has_unknown) = match recv {
            StructuralMember::Shape(key) => {
                let Some(shape) = self.structural_types.get(key) else {
                    return ObjectMember::Absent;
                };
                (shape.members.get(member).cloned(), shape.has_unknown)
            }
            StructuralMember::InlineObject(members) => (members.get(member).cloned(), false),
            StructuralMember::Opaque => return ObjectMember::Abstain,
            _ => return ObjectMember::Absent,
        };
        match found {
            Some(StructuralMember::Symbol(f, s)) => ObjectMember::Bound(f, s),
            Some(StructuralMember::Shape(StructuralKey::Factory(f, q)))
                if allow_shape_as_target =>
            {
                ObjectMember::Bound(f, q)
            }
            Some(StructuralMember::Opaque) => ObjectMember::Abstain,
            Some(_) => ObjectMember::Absent,
            None if has_unknown => ObjectMember::Abstain,
            None => ObjectMember::Absent,
        }
    }
}

fn lookup_member_in_shapes(
    base: &StructuralMember,
    member: &str,
    shapes: &BTreeMap<StructuralKey, StructuralShape>,
) -> Option<StructuralMember> {
    match base {
        StructuralMember::Shape(key) => shapes.get(key)?.members.get(member).cloned(),
        StructuralMember::InlineObject(members) => members.get(member).cloned(),
        StructuralMember::Opaque => Some(StructuralMember::Opaque),
        _ => None,
    }
}

fn merge_alias_contributors(
    contribs: &[StructuralShape],
    allowed_members: Option<&Vec<String>>,
) -> StructuralShape {
    let mut out = StructuralShape::default();
    if contribs.is_empty() {
        return out;
    }
    let mut all_keys: BTreeSet<String> = BTreeSet::new();
    for c in contribs {
        if c.has_unknown {
            out.has_unknown = true;
        }
        for k in c.members.keys() {
            if allowed_members.is_none_or(|allowed| allowed.is_empty() || allowed.contains(k)) {
                all_keys.insert(k.clone());
            }
        }
    }
    for k in all_keys {
        let mut agreed: Option<StructuralMember> = None;
        let mut conflicted = false;
        for c in contribs {
            let Some(val) = c.members.get(&k) else {
                continue;
            };
            if matches!(val, StructuralMember::Opaque) {
                conflicted = true;
                break;
            }
            match &agreed {
                None => agreed = Some(val.clone()),
                Some(prev) if prev == val => {}
                Some(_) => {
                    conflicted = true;
                    break;
                }
            }
        }
        out.members.insert(
            k,
            if conflicted {
                StructuralMember::Opaque
            } else {
                agreed.unwrap_or(StructuralMember::Opaque)
            },
        );
    }
    out
}
