use super::*;

impl Resolver {
    pub(super) fn global_candidates(
        &self,
        cache: &Mutex<GlobalCandidateCache>,
        file: &str,
        family: LangFamily,
        name: &str,
        caller_in_type: bool,
        limits: ResolutionLimits,
    ) -> Result<Arc<GlobalCandidates>, ResolutionLimitError> {
        // Visibility is part of the cache key: unexported Go names are visible
        // from their directory, and a private Swift declaration, a non-exported
        // TS binding or a non-`pub` Rust item from another crate from nowhere
        // else. Exported names and the other families share one view.
        let hits = self
            .symbol_index
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let hidden_somewhere = hits.iter().any(|(path, _, _, identity)| {
            self.unexported_symbols
                .contains(&(path.clone(), identity.to_string()))
        });
        let view = if family == LangFamily::Go && !Self::go_name_is_exported(name) {
            Self::parent_dir(file)
        } else if hidden_somewhere && Self::visibility_hides_from_global_rung(family) {
            match family {
                LangFamily::Rust => self.rust_module_graph.crate_view_key(file),
                _ => file.to_string(),
            }
        } else {
            String::new()
        };
        let key = (
            family,
            name.to_string(),
            format!("{view}|{}", u8::from(caller_in_type)),
        );
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(known) = cache.sets.get(&key) {
            deps::record_buckets(&known.deps);
            return Ok(Arc::clone(known));
        }
        let candidate_deps = deps::DepRecordGuard::push();
        // A budget that is exceeded either refuses the resolution (the strict
        // pass) or degrades this one set (the degrade pass, which runs the
        // files in order so that *which* sets degrade is deterministic).
        let skipped = |cache: &mut GlobalCandidateCache,
                       key: CandidateKey,
                       error: ResolutionLimitError,
                       deps: Vec<u64>|
         -> Result<Arc<GlobalCandidates>, ResolutionLimitError> {
            if !cache.degrade {
                return Err(error);
            }
            let set = Arc::new(GlobalCandidates {
                rows: CandidateSet::from(Vec::new()),
                declarations: 0,
                cap: Some(CandidateCap {
                    limit: Arc::from(error.resource),
                    looked_up: false,
                    distinct_total: 0,
                }),
                deps,
            });
            cache.sets.insert(key, Arc::clone(&set));
            Ok(set)
        };
        if let Err(error) = charge(
            &mut cache.visits,
            hits.len() as u64,
            limits.candidate_visits,
            "candidate visits",
        ) {
            let deps = candidate_deps.finish_sorted();
            return skipped(&mut cache, key, error, deps);
        }
        let mut raw_candidates = Vec::new();
        let mut retained = 0u64;
        for (path, kind, candidate_family, identity) in hits {
            if family.admits(*candidate_family)
                && !Self::never_a_call_target(family, *kind)
                && (*candidate_family != LangFamily::Go
                    || Self::go_symbol_visible_from(file, path, name))
                && (!Self::family_needs_explicit_receiver(family)
                    || self.declared_at_file_level(path, identity))
                && self.candidate_is_visible_from(family, file, path, identity)
                && (caller_in_type
                    || *kind != SymbolKind::Method
                    || !Self::method_needs_a_type_scope(family))
            {
                retained = retained.saturating_add(
                    (std::mem::size_of::<(String, String)>() + path.len() + identity.len()) as u64,
                );
                raw_candidates.push((path.clone(), *kind, identity.to_string()));
            }
        }
        if let Err(error) = charge(
            &mut cache.retained_bytes,
            retained,
            limits.retained_candidate_bytes,
            "retained candidate bytes",
        ) {
            let deps = candidate_deps.finish_sorted();
            return skipped(&mut cache, key, error, deps);
        }
        if family == LangFamily::CStyle && raw_candidates.len() > 1 {
            if let Some(unique_impl) = Self::collapse_cstyle_header_and_unique_impl(&raw_candidates)
            {
                raw_candidates = vec![unique_impl];
            }
        }
        let mut candidates: Vec<(String, String)> = raw_candidates
            .into_iter()
            .map(|(path, _, identity)| (path, identity))
            .collect();
        let declarations = candidates.len();
        candidates.sort();
        candidates.dedup();
        let mut cap = None;
        if declarations > 1 {
            // Charged once per distinct list — the unit the memory (one shared
            // `Arc`) and the store (one interned text) actually hold — and not
            // once per site that names it.
            let evidence = evidence_bytes_of(&candidates);
            if let Err(error) = charge(
                &mut cache.evidence_bytes,
                evidence,
                limits.ambiguity_evidence_bytes,
                "ambiguity evidence bytes",
            ) {
                if !cache.degrade {
                    return Err(error);
                }
                // Keep the sorted prefix, and charge what is kept so the
                // degraded lists still add up; a list this short never
                // refuses.
                //
                // `CappedGlobal` means candidates were dropped. A list already
                // within the prefix loses nothing, so it stays the complete
                // `AmbiguousGlobal` it was: tagging it capped would mark the
                // graph degraded for a loss that did not happen.
                let keep = limits.degraded_candidates.max(1);
                if candidates.len() > keep {
                    let distinct_total = candidates.len();
                    candidates.truncate(keep);
                    cap = Some(CandidateCap {
                        limit: Arc::from(error.resource),
                        looked_up: true,
                        distinct_total,
                    });
                }
                cache.evidence_bytes = cache
                    .evidence_bytes
                    .saturating_add(evidence_bytes_of(&candidates));
            }
        }
        let candidates = Arc::new(GlobalCandidates {
            rows: candidates.into(),
            declarations,
            cap,
            deps: candidate_deps.finish_sorted(),
        });
        cache.sets.insert(key, Arc::clone(&candidates));
        Ok(candidates)
    }

    /// Within `global_candidates` for `LangFamily::CStyle`, when surviving
    /// visible candidates all share the same bare/qualified symbol name and
    /// `SymbolKind` and consist of header declaration(s)
    /// (`.h`/`.hh`/`.hpp`/`.hxx`/`.cuh`) plus **exactly one** non-header
    /// implementation definition (`.cpp`/`.cc`/`.cxx`/`.C`/`.c`/`.m`/`.mm`/`.cu`),
    /// collapse to that unique non-header definition.
    ///
    /// Two or more non-header definitions, two or more headers with no unique
    /// non-header definition, differing qualified names, or mixed kinds
    /// (`Function` + `Method`) return `None` so they remain strictly
    /// `AmbiguousGlobal`.
    fn collapse_cstyle_header_and_unique_impl(
        candidates: &[(String, SymbolKind, String)],
    ) -> Option<(String, SymbolKind, String)> {
        let first = candidates.first()?;
        if candidates.len() <= 1 {
            return None;
        }
        let expected_kind = first.1;
        fn canonical_sym(identity: &str) -> &str {
            let tail = identity.rsplit_once("::").map_or(identity, |(_, sym)| sym);
            devmap_extract::model::cfg_copy_base(tail).unwrap_or(tail)
        }
        let expected_sym = canonical_sym(&first.2);
        let mut header_count = 0usize;
        let mut unique_impl: Option<&(String, SymbolKind, String)> = None;
        for item in candidates {
            if item.1 != expected_kind || canonical_sym(&item.2) != expected_sym {
                return None;
            }
            if cpp_using::is_cpp_header_file(&item.0) {
                header_count += 1;
            } else if cpp_using::is_cpp_impl_file(&item.0) {
                if unique_impl.is_some() {
                    return None;
                }
                unique_impl = Some(item);
            } else {
                return None;
            }
        }
        if header_count >= 1 {
            unique_impl.cloned()
        } else {
            None
        }
    }

    /// Families whose declarations carry a visibility the extractor reads into
    /// `is_exported`, and the bare-name rung must honour (S2): a Swift
    /// `private`/`fileprivate` declaration is invisible outside its file, a
    /// non-exported TS/JS module binding outside its module, and a non-`pub`
    /// Rust item outside its crate.
    ///
    /// Java is recorded too (`unexported_symbols` is filled from this), but
    /// only the bare member rung reads it: a Java `protected` member is
    /// `is_exported == false` as well as a `private` one, so hiding them from
    /// the global rung would drop a subclass's reach to a base declared in
    /// another file. See [`Self::visibility_hides_from_global_rung`].
    ///
    /// `LangFamily::CStyle` is deliberately **not** in this list: C/C++
    /// `is_exported` encodes header-API dead-code exemption (every ordinary
    /// non-`static` definition in a `.c`/`.cpp` file has `is_exported == false`),
    /// not translation-unit linkage. Instead, `index_extractions` fills
    /// `unexported_symbols` for `CStyle` solely from `Extraction::tu_private_statics`,
    /// and [`Self::visibility_hides_from_global_rung`] hides those entries from
    /// other files.
    pub(super) fn visibility_is_enforced(family: LangFamily) -> bool {
        matches!(
            family,
            LangFamily::Swift | LangFamily::JsTs | LangFamily::Rust | LangFamily::Java
        )
    }

    /// Families whose unexported declarations (or, for `CStyle`, TU-private
    /// `static` free functions) the global rung may not offer to another file.
    pub(super) fn visibility_hides_from_global_rung(family: LangFamily) -> bool {
        matches!(
            family,
            LangFamily::Swift
                | LangFamily::JsTs
                | LangFamily::Rust
                | LangFamily::CStyle
                | LangFamily::Python
        )
    }

    /// Whether a JS/TS file is a module, so that an un-exported top-level
    /// binding is private to it. A classic script shares its top-level names
    /// with every other script on the page, so for one the absence of `export`
    /// proves nothing.
    pub(super) fn is_js_module(ext: &Extraction) -> bool {
        // The extractor files one synthetic export for every file, so the
        // export list says nothing; a real `export` shows as an exported
        // non-file symbol.
        matches!(ext.language.as_str(), "typescript" | "tsx")
            || !ext.imports.is_empty()
            || ext
                .symbols
                .iter()
                .any(|sym| sym.is_exported && sym.kind != SymbolKind::File)
    }

    /// Whether `candidate` (declared in `path`) can be named from `file`.
    pub(super) fn candidate_is_visible_from(
        &self,
        family: LangFamily,
        file: &str,
        path: &str,
        identity: &str,
    ) -> bool {
        if path == file || !Self::visibility_hides_from_global_rung(family) {
            return true;
        }
        if family == LangFamily::Python {
            let bare = identity
                .rsplit("::")
                .next()
                .unwrap_or(identity)
                .rsplit('.')
                .next()
                .unwrap_or(identity);
            if bare.starts_with('_') {
                return false;
            }
        }
        if !self
            .unexported_symbols
            .contains(&(path.to_string(), identity.to_string()))
        {
            return true;
        }
        family == LangFamily::Rust && self.rust_module_graph.shares_crate_or_unowned(file, path)
    }

    /// Swift: whether the member `hit` (a `type_methods` entry) of the type
    /// spelled `type_name` can be reached from `file`.
    ///
    /// `type_methods` is keyed by the bare type name, so a `private struct Rng`
    /// nested in one file and a top-level `Rng` in another share a key. The
    /// member itself may be `private`, and so may the type that declares it —
    /// the type declarations named `type_name` in the hit's own file are the
    /// evidence, because the member's parent identity can lack the nesting
    /// (`Wrapper.Rng` declares `Rng.next`). A file that declares no type of that
    /// name (an `extension` of a type declared elsewhere) says nothing about
    /// the type's visibility, so the member alone decides.
    pub(super) fn swift_member_hit_is_visible_from(
        &self,
        file: &str,
        hit: &(String, String),
        type_name: &str,
    ) -> bool {
        if !self.candidate_is_visible_from(LangFamily::Swift, file, &hit.0, &hit.1) {
            return false;
        }
        let mut declared = self
            .symbol_index
            .get(type_name)
            .into_iter()
            .flatten()
            .filter(|(path, kind, family, _)| {
                *path == hit.0
                    && *family == LangFamily::Swift
                    && matches!(
                        kind,
                        SymbolKind::Class
                            | SymbolKind::Struct
                            | SymbolKind::Enum
                            | SymbolKind::Interface
                    )
            })
            .peekable();
        declared.peek().is_none()
            || declared.any(|(path, _, _, identity)| {
                self.candidate_is_visible_from(LangFamily::Swift, file, path, identity)
            })
    }

    /// Rust: whether the member `hit` (a `type_methods` entry) of the type
    /// spelled `type_name` can be reached from `file`.
    ///
    /// `type_methods` is keyed by the bare type name, so a private type or
    /// private method in another crate shares a key with every other namesake.
    /// Both the method symbol and any `Struct`, `Enum`, or `Trait` declaration
    /// of `type_name` in the hit's own file must be visible from `file`
    /// (`candidate_is_visible_from` allows same-crate `pub(crate)` / private
    /// items via `shares_crate_or_unowned`). A file that declares no type of
    /// that name (an `impl` block in another module of the crate) says nothing
    /// about the type's visibility, so the method alone decides.
    pub(super) fn rust_member_hit_is_visible_from(
        &self,
        file: &str,
        hit: &(String, String),
        type_name: &str,
    ) -> bool {
        if !self.candidate_is_visible_from(LangFamily::Rust, file, &hit.0, &hit.1)
            && !self.rust_trait_member_is_visible_from(file, hit)
        {
            return false;
        }
        let mut declared = self
            .symbol_index
            .get(type_name)
            .into_iter()
            .flatten()
            .filter(|(path, kind, family, _)| {
                *path == hit.0
                    && *family == LangFamily::Rust
                    && matches!(
                        kind,
                        SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Trait
                    )
            })
            .peekable();
        declared.peek().is_none()
            || declared.any(|(path, _, _, identity)| {
                self.candidate_is_visible_from(LangFamily::Rust, file, path, identity)
            })
    }

    /// Rust: a method declared in a `trait` block or an `impl Trait for Type`
    /// block carries no visibility of its own — it is as visible as the trait
    /// (`pub trait Speak { fn speak(&self); }` is callable from every crate
    /// that can name `Speak`). The extractor records such a method as not
    /// `pub`, because no `pub` is written on it, so [`Self::candidate_is_visible_from`]
    /// alone would hide every cross-crate trait method call (`rs.c17d`,
    /// `rs.c17e`). This reads the visibility from the trait instead: the trait
    /// block's own declaration for a trait item, and the trait the impl names
    /// for an impl item (an external trait the corpus does not index, such as
    /// `Display`, is public by construction). Whether the trait is in scope at
    /// the call site is decided separately by the method pick.
    fn rust_trait_member_is_visible_from(&self, file: &str, hit: &(String, String)) -> bool {
        let Some(local) = hit.1.strip_prefix(&format!("{}::", hit.0)) else {
            return false;
        };
        let Some((owner, method)) = local.rsplit_once('.') else {
            return false;
        };
        // The impl table is keyed by the owner's last path segment as the
        // extractor wrote it (`Store`, or `run.Local` for a function-local
        // type); the symbol identity spells nesting with dots.
        let owner_last = owner.rsplit(['.', ':']).next().unwrap_or(owner);
        let records: Vec<&super::rust_site_scope::RustImplRecord> = [owner, owner_last]
            .into_iter()
            .collect::<BTreeSet<&str>>()
            .into_iter()
            .filter_map(|key| {
                self.rust_method_impls
                    .get(&(hit.0.clone(), key.to_string(), method.to_string()))
            })
            .flatten()
            .collect();
        let trait_is_visible = |trait_name: &str, in_file: Option<&str>| {
            let mut traits = self
                .symbol_index
                .get(trait_name)
                .into_iter()
                .flatten()
                .filter(|(path, kind, family, _)| {
                    *family == LangFamily::Rust
                        && *kind == SymbolKind::Trait
                        && in_file.is_none_or(|in_file| path == in_file)
                })
                .peekable();
            if traits.peek().is_none() {
                // A trait no indexed file declares is external, and an
                // external trait's items are public.
                return in_file.is_none();
            }
            traits.any(|(path, _, _, identity)| {
                self.candidate_is_visible_from(LangFamily::Rust, file, path, identity)
            })
        };
        records
            .iter()
            .filter(|record| record.symbol == hit.1)
            .any(|record| match &record.kind {
                devmap_extract::model::RustImplKind::Inherent => false,
                devmap_extract::model::RustImplKind::TraitDecl => {
                    trait_is_visible(owner_last, Some(hit.0.as_str()))
                }
                devmap_extract::model::RustImplKind::TraitImpl { trait_path } => {
                    let name = trait_path.rsplit("::").next().unwrap_or(trait_path);
                    trait_is_visible(name, None)
                }
            })
    }

    /// Languages whose method is reachable by a bare name only from inside a
    /// type: a Kotlin or Swift function outside every type has no implicit
    /// receiver to dispatch on, so a method namesake is not what it calls.
    pub(super) fn method_needs_a_type_scope(family: LangFamily) -> bool {
        matches!(family, LangFamily::Kotlin | LangFamily::Swift)
    }

    /// Whether the call's enclosing symbol sits (at any depth) inside a type.
    /// Computed only for the families that ask; it is `false` elsewhere.
    pub(super) fn call_is_inside_a_type(
        &self,
        file: &str,
        family: LangFamily,
        caller: Option<&str>,
    ) -> bool {
        if !Self::method_needs_a_type_scope(family) {
            return false;
        }
        let mut scope = caller.unwrap_or(file).to_string();
        for _ in 0..1024 {
            if scope == file {
                return false;
            }
            let is_type = self.symbol_index.get(&scope).is_some_and(|hits| {
                hits.iter().any(|(path, kind, _, identity)| {
                    path == file
                        && identity.as_ref() == scope
                        && matches!(
                            kind,
                            SymbolKind::Class
                                | SymbolKind::Struct
                                | SymbolKind::Enum
                                | SymbolKind::Interface
                                | SymbolKind::Trait
                                | SymbolKind::Module
                        )
                })
            });
            if is_type {
                return true;
            }
            match self.symbol_parents.get(&(file.to_string(), scope.clone())) {
                Some(parent) => scope = parent.clone(),
                None => return false,
            }
        }
        false
    }

    /// Whether `family` supports unqualified calls on `this`/`self` to member methods.
    pub(super) fn family_has_implicit_this(family: LangFamily) -> bool {
        matches!(
            family,
            LangFamily::Kotlin
                | LangFamily::Java
                | LangFamily::Swift
                | LangFamily::Ruby
                | LangFamily::Scala
                | LangFamily::CSharp
                | LangFamily::CStyle
                | LangFamily::Dart
        )
    }

    /// Whether the bare-name rung must decline the one namesake it found
    /// because the call is written in plain C and the namesake is a method.
    ///
    /// C has no methods and no implicit `this`, so a bare `name()` in plain C
    /// source never calls a `SymbolKind::Method` of C++, Objective-C or CUDA,
    /// although `CStyle` is one family for all four. The caller's effective
    /// language is read from `code_language_of(&ext.language, &ext.engine)`:
    /// `.c` files and plain-C `.h` headers answer `"c"` (gated), whereas `.C`
    /// files and C++ `.h` headers re-parsed under `tree-sitter-cpp` answer
    /// `"cpp"` (not gated, so implicit-`this` calls keep binding).
    ///
    /// This is a post-lookup refusal, never a change to the candidate set: the
    /// set is built and charged exactly as before (one cache entry and one
    /// budget charge per name, whoever calls it), the gate runs only on a set
    /// that already reduced to one declaration, and so it can only remove an
    /// edge. The kind is read from `symbol_index`, which carries it per
    /// declaration. A mixed method-and-function set has two declarations,
    /// never reaches here, and stays ambiguous as before.
    pub(super) fn plain_c_caller_declines_method(
        &self,
        family: LangFamily,
        effective_lang: &str,
        name: &str,
        target_file: &str,
        target_identity: &str,
    ) -> bool {
        if family != LangFamily::CStyle || effective_lang != "c" {
            return false;
        }
        let mut kinds = self
            .symbol_index
            .get(name)
            .into_iter()
            .flatten()
            .filter(|(path, _, _, identity)| path == target_file && &**identity == target_identity)
            .map(|(_, kind, _, _)| *kind);
        kinds.next().is_some_and(|first| {
            first == SymbolKind::Method && kinds.all(|kind| kind == SymbolKind::Method)
        })
    }

    /// Whether `caller_symbol` is inside a type that inherits (directly or
    /// transitively) from a supertype not declared in the index.
    pub(super) fn has_external_supertype(
        &self,
        file: &str,
        family: LangFamily,
        caller_symbol: Option<&str>,
    ) -> bool {
        let Some(caller) = caller_symbol else {
            return false;
        };
        let Some(enclosing) = self.self_type_at(file, family, caller) else {
            return false;
        };
        let mut frontier = vec![enclosing];
        let mut visited = BTreeSet::new();
        for _ in 0..Self::HERITAGE_WALK_MAX_DEPTH {
            let mut next = Vec::new();
            for type_name in frontier {
                if !visited.insert(type_name.clone()) {
                    continue;
                }
                if let Some(bases) = self.supertypes.get(&(family, type_name)) {
                    for base in bases {
                        if !self.declares_type(family, base) {
                            return true;
                        }
                        if !visited.contains(base) {
                            next.push(base.clone());
                        }
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        false
    }

    /// Whether the package scope containing `file` declares `name`.
    pub(super) fn package_scope_declares(&self, file: &str, name: &str) -> bool {
        if let Some(package) = self.jvm_package_by_file.get(file) {
            if let Some(files) = self
                .jvm_package_symbols
                .get(&(package.clone(), name.to_string()))
            {
                return !files.is_empty();
            }
        }
        false
    }

    /// Evidence about a bare callee name that outranks its spelling matching a
    /// repository declaration (S2): this file imports the name from a package
    /// or from a repo-relative path that is not indexed, or it is a builtin or
    /// a host global of the language. Each such name is classified by
    /// `classify_unresolved` instead of being bound to a namesake.
    pub(super) fn bare_name_has_other_evidence(
        &self,
        file: &str,
        family: LangFamily,
        name: &str,
        caller_symbol: Option<&str>,
    ) -> bool {
        self.file_scope_declares(file, name)
            || caller_symbol.is_some_and(|scope| self.scope_declares_local(file, scope, name))
            || self.names_a_non_local_import(file, name)
            || crate::builtins::is_builtin(family, name)
            || crate::builtins::host_global_environment(family, name).is_some()
            || (Self::family_has_implicit_this(family)
                && self.has_external_supertype(file, family, caller_symbol)
                && !self.package_scope_declares(file, name))
    }

    /// Whether a declaration of `kind` can never be what a bare call in
    /// `family` names, so the global rung must not offer it.
    ///
    /// `Interface` is an interface or a type alias. In Rust a type alias is not
    /// a constructor (`type HWND = isize; HWND(0)` is E0423) and a trait is its
    /// own kind; a Python `type V = …` alias raises when called; a TypeScript
    /// interface or alias has no runtime value. So for these families an
    /// `Interface` namesake is never the callee — yet once type aliases became
    /// symbols, `HWND(ptr)` building the external `windows` crate's tuple
    /// struct bound to a framework's `pub type HWND = isize` at `UniqueGlobal`,
    /// thirteen fabricated callers on one corpus. Kotlin (`fun interface`
    /// SAM conversions) and Java (`new Listener() { … }`) can name an interface
    /// in call position, so they keep the candidate.
    pub(super) fn never_a_call_target(family: LangFamily, kind: SymbolKind) -> bool {
        // A macro is invoked as `name!(..)`, which its own reference records;
        // `name()` is a function call, so a macro is never its target.
        kind == SymbolKind::Macro
            // A Swift property (or enum case) is a member its owner's receiver
            // names, and `name()` never reaches one through a bare spelling: the
            // bare-name rungs would otherwise bind any unique namesake in the
            // module, which is the unique-global defect (ft-0e6cc90f) on the
            // property surface. A typed or implicit `self` receiver reaches it
            // through `type_methods`, which this does not touch.
            || Self::is_swift_member_property(family, kind)
            // A Kotlin property is the same shape: a member its owner's
            // receiver names. `val size` beside a call `size()` is not an edge
            // (ft-4617a335), and a Kotlin enum entry is never called bare.
            || Self::is_kotlin_member_property(family, kind)
            // Struct/class/interface fields in Rust, Go, JS/TS, and Python are
            // accessed through a receiver (`type_fields`), never by a bare
            // function call.
            || (kind == SymbolKind::Field
                && matches!(
                    family,
                    LangFamily::Rust | LangFamily::Go | LangFamily::JsTs | LangFamily::Python
                ))
            || (kind == SymbolKind::Interface
                && matches!(
                    family,
                    LangFamily::Rust | LangFamily::Python | LangFamily::JsTs
                ))
    }

    /// Whether a symbol of `kind` in `family` is a member the language reaches
    /// only through a receiver: a Swift stored or computed property, or an enum
    /// case (the two share `Field`).
    pub(super) fn is_swift_member_property(family: LangFamily, kind: SymbolKind) -> bool {
        family == LangFamily::Swift && kind == SymbolKind::Field
    }

    /// Whether a symbol of `kind` in `family` is a Kotlin member or top-level
    /// property (or enum entry, which shares `Field`): reached through a
    /// receiver or a `Type.NAME` reference, never by calling its bare name.
    pub(super) fn is_kotlin_member_property(family: LangFamily, kind: SymbolKind) -> bool {
        family == LangFamily::Kotlin && kind == SymbolKind::Field
    }

    /// Swift use edges whose target is not the identity of a symbol the target
    /// file declares — `source -> x` where `x` is a bare member spelling.
    ///
    /// The invariant every use edge must keep: its target names a declaration.
    /// `qualified_for` answers a bare spelling only when the file declares it
    /// once, so a rung that passes the spelling instead of the declaration's own
    /// identity emits a dangling edge exactly when a second type reuses the name.
    /// Checked by `resolve_all` in debug builds and by the resolve tests through
    /// [`Self::dangling_targets`].
    pub(super) fn dangling_swift_targets(&self, edges: &[ResolvedEdge]) -> Vec<String> {
        edges
            .iter()
            .filter(|edge| {
                matches!(
                    edge.edge_kind,
                    EdgeKind::Calls
                        | EdgeKind::References
                        | EdgeKind::Extends
                        | EdgeKind::Implements
                ) && edge.target_file.ends_with(".swift")
            })
            .filter(|edge| {
                !self
                    .symbol_index
                    .get(&edge.target_symbol)
                    .is_some_and(|hits| {
                        hits.iter().any(|(path, _, _, identity)| {
                            *path == edge.target_file && **identity == *edge.target_symbol
                        })
                    })
            })
            .map(|edge| format!("{} -> {}", edge.source_symbol, edge.target_symbol))
            .collect()
    }

    /// The edges of `result` that [`Self::dangling_swift_targets`] rejects, for
    /// tests that assert the invariant on a resolution's output.
    pub fn dangling_targets(&self, result: &ResolutionResult) -> Vec<String> {
        self.dangling_swift_targets(&result.edges)
    }

    pub(super) fn parent_dir(current_file: &str) -> String {
        // `Path` splits on `/` only on Unix, so `a\b.go` would have no parent
        // (`.`). A repo-relative path may be spelled with either separator, and
        // the answer is always `/`-separated.
        let normalized = current_file.replace('\\', "/");
        Path::new(&normalized)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ".".to_string())
    }

    /// The directories [`Self::mark_go_dirs_incomplete`] was given for this index.
    ///
    /// A build that updates a stored index compares them with the disk as it is
    /// now, and indexes in full when they differ.
    pub fn go_dirs_incomplete_on_disk(&self) -> &BTreeSet<String> {
        &self.go_dirs_incomplete_on_disk
    }

    /// Mark Go package directories whose files on disk the index does not
    /// fully hold, so the unexported-selector rung abstains there.
    ///
    /// The extractions can vouch for the files they are; they cannot say that
    /// no other `.go` file shares their directory — a gitignored generated
    /// file is compiled into the package and read by nobody. The builder
    /// supplies that fact from disk (`devmap_extract::go_dirs_with_unindexed_files`).
    /// Call it **after** [`Self::index_extractions`], which resets the set.
    pub fn mark_go_dirs_incomplete(&mut self, dirs: impl IntoIterator<Item = String>) {
        let dirs: Vec<String> = dirs.into_iter().collect();
        self.go_dirs_incomplete_on_disk.extend(dirs.iter().cloned());
        self.go_package_dirs_unvouched.extend(dirs);
        if self.fingerprints_built {
            self.go_package_dirs_unvouched
                .write_fingerprints(&mut self.bucket_fingerprints);
        }
    }

    /// `Some` when the last [`Self::index_extractions`] stopped expanding glob
    /// re-exports at `REEXPORT_GLOB_MAX_HOPS`, so every `reexport_chains`
    /// answer derived from it — and every edge resolved through one — rests on
    /// a partial map. `None` means the expansion ran to its fixpoint.
    pub fn reexport_glob_cutoff(&self) -> Option<ReexportGlobCutoff> {
        *self.reexport_glob_cutoff.get()
    }

    pub(super) fn go_name_is_unexported(name: &str) -> bool {
        !name.is_empty() && !Self::go_name_is_exported(name)
    }

    pub(super) fn go_name_is_exported(name: &str) -> bool {
        name.rsplit('.')
            .next()
            .unwrap_or(name)
            .chars()
            .next()
            .is_some_and(|ch| ch.is_uppercase())
    }

    /// Unexported Go names are package-private. Unique-global must not bind
    /// `segment` in `api/gateway.go` to `adkeval.HallucinationsEvaluator.segment`.
    pub(super) fn go_symbol_visible_from(source_file: &str, target_file: &str, name: &str) -> bool {
        Self::go_name_is_exported(name)
            || Self::parent_dir(source_file) == Self::parent_dir(target_file)
    }

    /// Bind a name a route registration wrote — its handler, or a piece of its
    /// middleware — to the declaration it names.
    ///
    /// The one ladder for both, so a handler and a middleware written the same
    /// way bind the same way: a single same-file declaration, then this file's
    /// import binding, then a single same-family declaration anywhere (a Go
    /// one only if it is visible from here). `Err` carries how many
    /// same-family candidates the last rung saw, so ambiguity (2) and absence
    /// (0) stay distinguishable in the ledger.
    ///
    /// `qualifier` is the binding a qualified reference went through —
    /// `middleware` in `middleware.Logger`. A qualified name is never a
    /// same-file or import-bound bare name, so those rungs are skipped, and the
    /// global rung admits only a declaration whose directory or file stem *is*
    /// the qualifier: Go names a package after its directory and a namespace
    /// import after its module. Without that narrowing, chi's
    /// `middleware.Logger` would bind to whichever one `Logger` the repository
    /// happens to declare.
    pub(super) fn bind_route_reference(
        &self,
        ext: &Extraction,
        family: LangFamily,
        name: &str,
        qualifier: Option<&str>,
    ) -> Result<(String, Resolution), usize> {
        let hits = self.symbol_index.get(name).map(Vec::as_slice);
        if let Some(q) = qualifier {
            if let Some((target_f, _)) = self
                .import_bindings
                .get(&ext.file_path)
                .and_then(|bindings| bindings.get(q))
            {
                if let Some((resolved_file, resolved_sym)) = self.lookup_module_member_from(
                    family,
                    &ext.file_path,
                    super::rust_site_scope::Site::of(0),
                    target_f,
                    name,
                ) {
                    if family != LangFamily::CStyle
                        || self.candidate_is_visible_from(
                            family,
                            &ext.file_path,
                            &resolved_file,
                            &resolved_sym,
                        )
                    {
                        return Ok((
                            resolved_file.clone(),
                            Resolution::ImportScoped {
                                target_symbol: resolved_sym,
                                target_file: resolved_file,
                                imported_from: q.to_string(),
                            },
                        ));
                    }
                }
            }
            if family == LangFamily::Python && q.contains('.') {
                if let Some((resolved_file, resolved_sym)) =
                    self.python_module_path_member(ext, None, None, q, name)
                {
                    return Ok((
                        resolved_file.clone(),
                        Resolution::ImportScoped {
                            target_symbol: resolved_sym,
                            target_file: resolved_file,
                            imported_from: q.to_string(),
                        },
                    ));
                }
            }
        } else {
            if let Some(hits) = hits {
                let mut same_file = hits.iter().filter(|(path, ..)| path == &ext.file_path);
                if let (Some((target_f, ..)), None) = (same_file.next(), same_file.next()) {
                    return Ok((
                        target_f.clone(),
                        Resolution::SameFile {
                            target_symbol: name.to_string(),
                            target_file: target_f.clone(),
                        },
                    ));
                }
            }
            if let Some((target_f, target_symbol)) = self
                .import_bindings
                .get(&ext.file_path)
                .and_then(|bindings| bindings.get(name))
            {
                let target_identity = self.qualified_for(target_f, target_symbol);
                if family != LangFamily::CStyle
                    || self.candidate_is_visible_from(
                        family,
                        &ext.file_path,
                        target_f,
                        &target_identity,
                    )
                {
                    return Ok((
                        target_f.clone(),
                        Resolution::ImportScoped {
                            target_symbol: target_symbol.clone(),
                            target_file: target_f.clone(),
                            imported_from: name.to_string(),
                        },
                    ));
                }
            }
            // A Python route whose handler was written through an imported
            // module (e.g. Django `from . import views; path("x/", views.x)`)
            // can arrive without a qualifier when synthetic or when the
            // qualifier could not be read from references. Check unambiguous
            // members of modules imported by this file before falling through
            // to the global rung (which abstains cross-file for Python).
            if family == LangFamily::Python {
                if let Some(bindings) = self.import_bindings.get(&ext.file_path) {
                    let mut found: Option<(String, String, String)> = None;
                    let mut ambiguous = false;
                    for (local, (target_f, _)) in bindings {
                        if target_f == &ext.file_path {
                            continue;
                        }
                        if let Some((resolved_file, resolved_sym)) = self.lookup_module_member_from(
                            family,
                            &ext.file_path,
                            super::rust_site_scope::Site::of(0),
                            target_f,
                            name,
                        ) {
                            match &found {
                                None => {
                                    found = Some((resolved_file, resolved_sym, local.clone()));
                                }
                                Some((prev_file, prev_sym, _))
                                    if prev_file == &resolved_file && prev_sym == &resolved_sym => {
                                }
                                Some(_) => {
                                    ambiguous = true;
                                    break;
                                }
                            }
                        }
                    }
                    if !ambiguous {
                        if let Some((resolved_file, resolved_sym, imported_from)) = found {
                            return Ok((
                                resolved_file.clone(),
                                Resolution::ImportScoped {
                                    target_symbol: resolved_sym,
                                    target_file: resolved_file,
                                    imported_from,
                                },
                            ));
                        }
                    }
                }
            }
        }
        let Some(hits) = hits else {
            return Err(0);
        };
        let family_hits: Vec<_> = hits
            .iter()
            .filter(|(path, _, candidate_family, identity)| {
                family.admits(*candidate_family)
                    && (*candidate_family != LangFamily::Go
                        || Self::go_symbol_visible_from(&ext.file_path, path, name))
                    && (*candidate_family != LangFamily::CStyle
                        || self.candidate_is_visible_from(family, &ext.file_path, path, identity))
                    && !self.unique_global_is_out_of_scope(
                        ext,
                        family,
                        None,
                        path,
                        identity,
                        qualifier.is_none(),
                    )
                    && qualifier.is_none_or(|qualifier| {
                        let dir = Self::parent_dir(path);
                        let stem = path
                            .rsplit('/')
                            .next()
                            .and_then(|file| file.split('.').next())
                            .unwrap_or_default();
                        dir.rsplit('/').next() == Some(qualifier) || stem == qualifier
                    })
            })
            .collect();
        match family_hits.as_slice() {
            [(target_f, ..)] => Ok((
                target_f.clone(),
                Resolution::UniqueGlobal {
                    target_symbol: name.to_string(),
                    target_file: target_f.clone(),
                    family,
                },
            )),
            many => Err(many.len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_has_implicit_this_checks_expected_languages() {
        assert!(Resolver::family_has_implicit_this(LangFamily::Kotlin));
        assert!(Resolver::family_has_implicit_this(LangFamily::Java));
        assert!(Resolver::family_has_implicit_this(LangFamily::Swift));
        assert!(Resolver::family_has_implicit_this(LangFamily::Ruby));
        assert!(Resolver::family_has_implicit_this(LangFamily::Scala));
        assert!(Resolver::family_has_implicit_this(LangFamily::CSharp));
        assert!(Resolver::family_has_implicit_this(LangFamily::CStyle));
        assert!(Resolver::family_has_implicit_this(LangFamily::Dart));

        assert!(!Resolver::family_has_implicit_this(LangFamily::Python));
        assert!(!Resolver::family_has_implicit_this(LangFamily::Go));
        assert!(!Resolver::family_has_implicit_this(LangFamily::Rust));
        assert!(!Resolver::family_has_implicit_this(LangFamily::JsTs));
        assert!(!Resolver::family_has_implicit_this(LangFamily::Shell));
    }

    #[test]
    fn has_external_supertype_detects_unindexed_base() {
        let mut resolver = Resolver::new();
        resolver.symbol_parents.insert(
            (
                "src/Service.kt".to_string(),
                "src/Service.kt::PollService.label".to_string(),
            ),
            "src/Service.kt::PollService".to_string(),
        );
        resolver.supertypes.insert(
            (LangFamily::Kotlin, "PollService".to_string()),
            BTreeSet::from(["Service".to_string()]),
        );
        assert!(resolver.has_external_supertype(
            "src/Service.kt",
            LangFamily::Kotlin,
            Some("src/Service.kt::PollService.label"),
        ));
    }

    #[test]
    fn has_external_supertype_returns_false_for_indexed_base() {
        let mut resolver = Resolver::new();
        resolver.symbol_parents.insert(
            (
                "src/Service.kt".to_string(),
                "src/Service.kt::PollService.label".to_string(),
            ),
            "src/Service.kt::PollService".to_string(),
        );
        resolver.supertypes.insert(
            (LangFamily::Kotlin, "PollService".to_string()),
            BTreeSet::from(["BaseService".to_string()]),
        );
        resolver.symbol_index.insert(
            "BaseService".to_string(),
            vec![(
                "src/Base.kt".to_string(),
                SymbolKind::Class,
                LangFamily::Kotlin,
                Arc::from("src/Base.kt::BaseService"),
            )],
        );
        assert!(!resolver.has_external_supertype(
            "src/Service.kt",
            LangFamily::Kotlin,
            Some("src/Service.kt::PollService.label"),
        ));
    }

    #[test]
    fn has_external_supertype_walks_deep_hierarchy() {
        let mut resolver = Resolver::new();
        resolver.symbol_parents.insert(
            ("src/A.kt".to_string(), "src/A.kt::ClassA.m".to_string()),
            "src/A.kt::ClassA".to_string(),
        );
        // A -> B -> C -> D -> ExternalBase
        resolver.supertypes.insert(
            (LangFamily::Kotlin, "ClassA".to_string()),
            BTreeSet::from(["ClassB".to_string()]),
        );
        resolver.supertypes.insert(
            (LangFamily::Kotlin, "ClassB".to_string()),
            BTreeSet::from(["ClassC".to_string()]),
        );
        resolver.supertypes.insert(
            (LangFamily::Kotlin, "ClassC".to_string()),
            BTreeSet::from(["ClassD".to_string()]),
        );
        resolver.supertypes.insert(
            (LangFamily::Kotlin, "ClassD".to_string()),
            BTreeSet::from(["ExternalBase".to_string()]),
        );

        for name in ["ClassB", "ClassC", "ClassD"] {
            resolver.symbol_index.insert(
                name.to_string(),
                vec![(
                    "src/Lib.kt".to_string(),
                    SymbolKind::Class,
                    LangFamily::Kotlin,
                    Arc::from(format!("src/Lib.kt::{name}")),
                )],
            );
        }

        assert!(resolver.has_external_supertype(
            "src/A.kt",
            LangFamily::Kotlin,
            Some("src/A.kt::ClassA.m"),
        ));
    }

    #[test]
    fn has_external_supertype_handles_cycles_without_overflow() {
        let mut resolver = Resolver::new();
        resolver.symbol_parents.insert(
            ("src/A.kt".to_string(), "src/A.kt::ClassA.m".to_string()),
            "src/A.kt::ClassA".to_string(),
        );
        // Circular: A -> B -> C -> A
        resolver.supertypes.insert(
            (LangFamily::Kotlin, "ClassA".to_string()),
            BTreeSet::from(["ClassB".to_string()]),
        );
        resolver.supertypes.insert(
            (LangFamily::Kotlin, "ClassB".to_string()),
            BTreeSet::from(["ClassC".to_string()]),
        );
        resolver.supertypes.insert(
            (LangFamily::Kotlin, "ClassC".to_string()),
            BTreeSet::from(["ClassA".to_string()]),
        );

        for name in ["ClassA", "ClassB", "ClassC"] {
            resolver.symbol_index.insert(
                name.to_string(),
                vec![(
                    "src/Lib.kt".to_string(),
                    SymbolKind::Class,
                    LangFamily::Kotlin,
                    Arc::from(format!("src/Lib.kt::{name}")),
                )],
            );
        }

        assert!(!resolver.has_external_supertype(
            "src/A.kt",
            LangFamily::Kotlin,
            Some("src/A.kt::ClassA.m"),
        ));
    }
}
