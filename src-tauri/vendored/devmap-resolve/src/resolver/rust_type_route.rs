use super::rust_site_scope::{RustOrigin, RustVisResult, Site};
use super::*;

impl Resolver {
    /// Whether `ext` was produced by an extractor that preserves Rust heritage
    /// qualifiers and full-path `TypeQualifier` records (`RUST_MACRO_FACTS_VERSION >= 3`).
    ///
    /// Pre-upgrade cached Rust payloads stripped module qualifiers from
    /// `impl path::Trait for Type` and omitted field/return/local `TypeQualifier`
    /// records; the Rust type route fails closed on those payloads rather than
    /// falling through to `UniqueGlobal`.
    pub(super) fn rust_has_qualifier_facts(ext: &Extraction) -> bool {
        ext.rust_scope_facts
            .as_ref()
            .and_then(|facts| facts.macros.as_ref())
            .is_some_and(|macros| {
                macros.facts_version >= devmap_extract::model::RUST_MACRO_FACTS_VERSION
            })
    }

    /// Dedicated Rust type and heritage resolution route, invoked from
    /// `resolve_name_reference` before the generic bare-name ladder.
    ///
    /// Enforces Rust namespace and kind rules:
    /// - `ReferenceKind::TypeQualifier` is provenance metadata, never an edge target.
    /// - `ReferenceKind::HeritageInterface` (`impl Trait for Type`) accepts only
    ///   `SymbolKind::Trait`.
    /// - Qualified Rust paths resolve strictly against `crate::`, `super::`,
    ///   `self::`, workspace crate roots, child/inline modules, and
    ///   `import_bindings`; an unresolved qualified path (such as `std::fmt::Display`
    ///   or `std::sync::mpsc::Receiver`) abstains immediately and never falls
    ///   through to `UniqueGlobal`.
    /// - Pre-upgrade cached extractions fail closed on unqualified
    ///   `HeritageInterface` and never fall through to `UniqueGlobal`.
    /// - Bare names with `RustOrigin::Absent` or `RustOrigin::Unknown` decline
    ///   `UniqueGlobal` via `rust_unique_rung_declines`.
    pub(super) fn resolve_rust_type_reference(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
    ) -> Option<ResolvedEdge> {
        if reference.kind == ReferenceKind::TypeQualifier {
            return None;
        }
        if !matches!(
            reference.kind,
            ReferenceKind::Type | ReferenceKind::Heritage | ReferenceKind::HeritageInterface
        ) {
            return None;
        }

        let (name_prefix, raw_name) = match reference.name.rsplit_once("::") {
            Some((prefix, tail)) => (Some(prefix), tail),
            None => (None, reference.name.as_str()),
        };
        let raw_name = raw_name.rsplit('.').next().unwrap_or(raw_name);
        if raw_name.is_empty() {
            return None;
        }

        let kind_allowed = |kind: SymbolKind| match reference.kind {
            ReferenceKind::HeritageInterface => kind == SymbolKind::Trait,
            ReferenceKind::Type | ReferenceKind::Heritage => Self::rust_type_kind(kind),
            _ => false,
        };

        let qualifier_raw = reference
            .receiver_expr
            .as_deref()
            .or_else(|| self.type_qualifier_of(&ext.file_path, reference))
            .or(name_prefix);

        let site = Site::of(reference.span.start_byte);

        // Qualified Rust type or trait path: resolve strictly against Rust
        // module paths (`crate::`, `super::`, `self::`, workspace crate roots,
        // child/inline modules) and `import_bindings`, then abstain on miss.
        if let Some(raw_qual) = qualifier_raw {
            return self.resolve_rust_qualified_type(
                ext,
                reference,
                raw_qual,
                raw_name,
                site,
                &kind_allowed,
            );
        }

        let has_qualifier_facts = Self::rust_has_qualifier_facts(ext);

        // Pre-upgrade extractions stripped qualifiers from `impl path::Trait for Type`.
        // Fail closed so stale caches cannot fabricate `Implements` edges for
        // `impl std::fmt::Display`.
        if !has_qualifier_facts && reference.kind == ReferenceKind::HeritageInterface {
            return None;
        }

        // X46: `Self` in type position names the enclosing `impl` type (abstains
        // inside a `trait`).
        let name = if reference.kind == ReferenceKind::Type && raw_name == "Self" {
            self.rust_self_type(&ext.file_path, reference.enclosing_symbol.as_deref())?
        } else {
            raw_name
        };

        let origin = self.rust_origin_at(&ext.file_path, name, site);

        // 1. Same-file lexical declaration (when not shadowed/ruled out by Rust scope).
        let declined_by_import = matches!(
            origin,
            Some(RustOrigin::Named | RustOrigin::Glob | RustOrigin::Absent)
        );
        if !declined_by_import {
            if let Some(identity) = self
                .lexical_target(
                    &ext.file_path,
                    LangFamily::Rust,
                    reference.enclosing_symbol.as_deref(),
                    name,
                )
                .or_else(|| self.rust_own_identity_at(&ext.file_path, name, site))
            {
                if self.file_declares_as(&ext.file_path, &identity, kind_allowed) {
                    return self.reference_edge(
                        ext,
                        &ext.file_path,
                        &identity,
                        reference,
                        Resolution::SameFile {
                            target_symbol: identity.clone(),
                            target_file: ext.file_path.clone(),
                        },
                    );
                }
            }
        }

        // 2. Import-scoped declaration (`use` / `mod` / glob in scope at `site`).
        let mut bound_by_unfollowable_import = false;
        if !self.rust_import_rung_declines(LangFamily::Rust, &ext.file_path, name, site) {
            if let Some((target_f, target_sym)) = self.import_binding_for_site(
                LangFamily::Rust,
                &ext.file_path,
                reference.enclosing_symbol.as_deref(),
                name,
                site,
            ) {
                if let Some((resolved_file, resolved_sym)) =
                    self.lookup_in_package(target_f, target_sym)
                {
                    let kind_ok = self
                        .rust_symbol_kind_at(&resolved_file, &resolved_sym, 0)
                        .map(kind_allowed)
                        .unwrap_or_else(|| {
                            self.file_declares_as(&resolved_file, &resolved_sym, kind_allowed)
                        });
                    if !kind_ok {
                        return None;
                    }
                    if matches!(
                        self.rust_item_visible_at(
                            LangFamily::Rust,
                            &ext.file_path,
                            site,
                            &resolved_file,
                            &resolved_sym,
                        ),
                        RustVisResult::Hidden { .. }
                    ) {
                        return None;
                    }
                    return self.reference_edge(
                        ext,
                        &resolved_file,
                        &resolved_sym,
                        reference,
                        Resolution::ImportScoped {
                            target_symbol: self.qualified_for(&resolved_file, &resolved_sym),
                            target_file: resolved_file.clone(),
                            imported_from: ext.file_path.clone(),
                        },
                    );
                }
                bound_by_unfollowable_import = true;
            }
        }

        // 3. Global unique rung: fail closed for pre-upgrade extractions,
        // unfollowable imports, other evidence (external/builtin/prelude), and
        // any bare name declined by `rust_unique_rung_declines` (which declines
        // `RustOrigin::Absent` and `RustOrigin::Unknown`).
        if !has_qualifier_facts
            || bound_by_unfollowable_import
            || self.bare_name_has_other_evidence(
                &ext.file_path,
                LangFamily::Rust,
                name,
                reference.enclosing_symbol.as_deref(),
            )
        {
            return None;
        }

        let hits = self.symbol_index.get(name)?;
        let family_hits: Vec<_> = hits
            .iter()
            .filter(|(_, kind, candidate_family, _)| {
                LangFamily::Rust.admits(*candidate_family) && kind_allowed(*kind)
            })
            .collect();
        let single_target = (!family_hits.is_empty()
            && family_hits
                .iter()
                .all(|hit| hit.0 == family_hits[0].0 && hit.3 == family_hits[0].3))
        .then(|| family_hits[0])?;

        let (target_f, _, _, target_identity) = single_target;
        if self.rust_type_unique_rung_declines(&ext.file_path, name, target_f, site)
            || !self.candidate_is_visible_from(
                LangFamily::Rust,
                &ext.file_path,
                target_f,
                target_identity,
            )
            || matches!(
                self.rust_item_visible_at(
                    LangFamily::Rust,
                    &ext.file_path,
                    site,
                    target_f,
                    target_identity,
                ),
                RustVisResult::Hidden { .. }
            )
        {
            return None;
        }

        self.reference_edge(
            ext,
            target_f,
            target_identity,
            reference,
            Resolution::UniqueGlobal {
                target_symbol: target_identity.to_string(),
                target_file: target_f.clone(),
                family: LangFamily::Rust,
            },
        )
    }

    fn resolve_rust_qualified_type(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
        raw_qual: &str,
        name: &str,
        site: Site,
        kind_allowed: &dyn Fn(SymbolKind) -> bool,
    ) -> Option<ResolvedEdge> {
        let trimmed = raw_qual.trim();
        let leading_root = trimmed.starts_with("::");
        let qual = if leading_root {
            trimmed.trim_start_matches("::").trim_end_matches("::")
        } else {
            trimmed.trim_end_matches("::")
        };
        if qual.is_empty() || !Self::is_plain_ident(name) {
            return None;
        }

        // Leading `::` (Rust 2018+ extern/workspace crate path): only workspace
        // crate roots are admissible.
        if leading_root {
            if !matches!(
                self.rust_path_root(&ext.file_path, qual),
                RustPathRoot::Crate(_)
            ) {
                return None;
            }
            let (module_file, inline_chain) =
                match self.rust_exact_module_target_from(&ext.file_path, site, qual) {
                    Some(Ok(hit)) => hit,
                    _ => return None,
                };
            return self.resolve_rust_type_in_module(
                ext,
                reference,
                &module_file,
                &inline_chain,
                name,
                raw_qual,
                site,
                kind_allowed,
            );
        }

        // 1. Direct module path: `crate::`, `super::`, `self::`, workspace
        // crate root, child module, or inline module.
        if let Some(Ok((module_file, inline_chain))) =
            self.rust_exact_module_target_from(&ext.file_path, site, qual)
        {
            return self.resolve_rust_type_in_module(
                ext,
                reference,
                &module_file,
                &inline_chain,
                name,
                qual,
                site,
                kind_allowed,
            );
        }

        // 2. Imported module alias/binding (`use crate::foo as m; impl m::MyTrait`
        // or `use crate::foo; fn f(x: foo::sub::MyType)`).
        let (head, tail) = match qual.split_once("::") {
            Some((h, t)) => (h, Some(t)),
            None => (qual, None),
        };
        if matches!(head, "crate" | "self" | "super") {
            return None;
        }
        if self.rust_import_rung_declines(LangFamily::Rust, &ext.file_path, head, site) {
            return None;
        }
        let (bound_file, _bound_sym) = self.import_binding_for_site(
            LangFamily::Rust,
            &ext.file_path,
            reference.enclosing_symbol.as_deref(),
            head,
            site,
        )?;
        match tail {
            None => self.resolve_rust_type_in_module(
                ext,
                reference,
                bound_file,
                &[],
                name,
                qual,
                site,
                kind_allowed,
            ),
            Some(rest) => {
                let rel_path = format!("self::{rest}");
                let (module_file, inline_chain) =
                    match self.rust_exact_module_target_from(bound_file, Site::of(0), &rel_path) {
                        Some(Ok(hit)) => hit,
                        _ => return None,
                    };
                self.resolve_rust_type_in_module(
                    ext,
                    reference,
                    &module_file,
                    &inline_chain,
                    name,
                    qual,
                    site,
                    kind_allowed,
                )
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_rust_type_in_module(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
        module_file: &str,
        inline_chain: &[String],
        name: &str,
        qualifier_label: &str,
        site: Site,
        kind_allowed: &dyn Fn(SymbolKind) -> bool,
    ) -> Option<ResolvedEdge> {
        let caller = ext.file_path.as_str();
        if !inline_chain.is_empty() {
            let scope = self.rust_site_scope.get(module_file)?;
            let target_scope_id = scope.module_scope_for_chain(inline_chain)?;
            if let Some((decl_symbol, kind)) =
                self.rust_symbol_in_scope(module_file, target_scope_id, name)
            {
                if !kind_allowed(kind) {
                    return None;
                }
                if matches!(
                    self.rust_item_visible_at(
                        LangFamily::Rust,
                        caller,
                        site,
                        module_file,
                        &decl_symbol
                    ),
                    RustVisResult::Hidden { .. }
                ) {
                    return None;
                }
                let resolution = Self::rust_module_resolution(
                    caller,
                    module_file,
                    &decl_symbol,
                    qualifier_label,
                );
                return self.reference_edge(ext, module_file, &decl_symbol, reference, resolution);
            }
            if let Some((target_file, target_name)) = self
                .rust_item_origin(module_file, target_scope_id, name, kind_allowed)
                .one()
            {
                let target_symbol = self.qualified_for(&target_file, &target_name);
                if matches!(
                    self.rust_item_visible_at(
                        LangFamily::Rust,
                        caller,
                        site,
                        &target_file,
                        &target_symbol,
                    ),
                    RustVisResult::Hidden { .. }
                ) {
                    return None;
                }
                let resolution = Self::rust_module_resolution(
                    caller,
                    &target_file,
                    &target_symbol,
                    qualifier_label,
                );
                return self.reference_edge(
                    ext,
                    &target_file,
                    &target_symbol,
                    reference,
                    resolution,
                );
            }
            return None;
        }

        let (mut decl_file, mut decl_name) =
            self.declaring_site_from(LangFamily::Rust, caller, site, module_file, name);
        if decl_file == module_file && !self.rust_declared_file_level(module_file, name) {
            if self
                .rust_restricted_hidden_reason(caller, site, module_file, name)
                .is_some()
            {
                return None;
            }
            if let Some((barrel_file, barrel_name)) =
                self.rust_import_through_barrel(caller, module_file, name)
            {
                decl_file = barrel_file;
                decl_name = barrel_name;
            } else if self
                .rust_site_scope
                .get(module_file)
                .is_some_and(|s| s.is_known())
            {
                return None;
            }
        }
        let (target_file, target_sym) = self.lookup_in_package(&decl_file, &decl_name)?;
        let kind_ok = self
            .rust_symbol_kind_at(&target_file, &decl_name, 0)
            .map(kind_allowed)
            .unwrap_or_else(|| self.file_declares_as(&target_file, &target_sym, kind_allowed));
        if !kind_ok {
            return None;
        }
        let target_symbol = self.qualified_for(&target_file, &target_sym);
        if matches!(
            self.rust_item_visible_at(LangFamily::Rust, caller, site, &target_file, &target_symbol),
            RustVisResult::Hidden { .. }
        ) {
            return None;
        }
        let resolution =
            Self::rust_module_resolution(caller, &target_file, &target_symbol, qualifier_label);
        self.reference_edge(ext, &target_file, &target_symbol, reference, resolution)
    }
}
