use super::inference::InferenceFrame;
use super::*;

impl Resolver {
    /// Resolve a (file, bare name) pair to its graph identity, falling back to
    /// the bare name only when the file genuinely has no such symbol.
    pub(super) fn qualified_for(&self, file: &str, name: &str) -> String {
        self.qualified_names
            .get(&(file.to_string(), name.to_string()))
            .and_then(|value| value.as_deref())
            .unwrap_or(name)
            .to_string()
    }

    /// Whether `name` is a value the symbol `enclosing_symbol` declares itself.
    ///
    /// Three binding tables answer this, all keyed by the *scope*:
    ///
    /// - `declared_types` `@type` slots, written from `param_type_bindings` and
    ///   the Go method receiver — so the key exists exactly when this symbol's
    ///   own parameter list (or receiver) declares that name;
    /// - `scoped_receiver_types`, written when this symbol constructs a value
    ///   and binds it to a name;
    /// - `scope_locals`, the extractor's per-scope set of every value the
    ///   callable binds — parameters, `let`/`:=`/`=` targets, loop variables,
    ///   `with … as` handles — with no type attached. The first two can only
    ///   speak for a binding that carries a written type or a resolvable
    ///   constructor, which is why this tier fired on 4 calls out of the ~50
    ///   that are local. It is membership-only by construction: it answers
    ///   *that* the scope binds the name and never *what to*, so it cannot
    ///   contribute a dispatch target and cannot produce a wrong edge.
    ///
    /// **The file-wide maps are deliberately not consulted.** A binding belongs
    /// to one scope. `receiver_types["file:handler"]` may have been written by
    /// a *different* function in the same file, and reading it here would
    /// declare an unrelated bare call "a local, not a defect" on the strength
    /// of someone else's local — which is the SC9 collision and the SC25 leak
    /// in a third place. Both maps also withdraw a key claimed by two types
    /// (`bind_receiver` poisons it), so a scope that binds one name to two
    /// things abstains rather than answering.
    ///
    /// The empty scope is refused explicitly: a call made at file level reports
    /// the file path as its caller, and matching `"{file}::{file}:{name}"` shapes
    /// is not something to leave to string luck.
    pub(super) fn scope_declares_local(
        &self,
        file_path: &str,
        enclosing_symbol: &str,
        name: &str,
    ) -> bool {
        if enclosing_symbol.is_empty() || enclosing_symbol == file_path {
            return false;
        }
        self.declared_types
            .contains_key(&format!("{file_path}:{enclosing_symbol}:{name}@type"))
            || self
                .scoped_receiver_types
                .contains_key(&format!("{file_path}:{enclosing_symbol}:{name}"))
            || self.scope_locals.contains(&(
                file_path.to_string(),
                enclosing_symbol.to_string(),
                name.to_string(),
            ))
    }

    /// The `(file, declared name)` an import binds `name` to where it is read
    /// in `scope`: Python asks its scope walk ([`Self::python_import_binding`]),
    /// every other family its one flat table.
    pub(super) fn import_binding_at(
        &self,
        family: LangFamily,
        file: &str,
        scope: Option<&str>,
        name: &str,
    ) -> Option<&(String, String)> {
        if family == LangFamily::Python {
            self.python_import_binding(file, scope, name)
        } else {
            self.import_bindings.get(file)?.get(name)
        }
    }

    /// Whether `file` itself binds `name` at module scope without declaring a
    /// symbol for it — a JS/TS private `const fetchThing = vi.fn()`, which the
    /// extractor files under the file's own name in `scope_locals`.
    ///
    /// Deliberately not folded into [`Self::scope_declares_local`]: that one is
    /// asked about receivers too, and a module-scope singleton is a receiver
    /// the member rungs already type; this answers the bare-name question only.
    pub(super) fn file_scope_declares(&self, file: &str, name: &str) -> bool {
        self.scope_locals
            .contains(&(file.to_string(), file.to_string(), name.to_string()))
    }

    /// Whether `root`, written as a receiver's first segment, is a **value**
    /// at this site rather than a module or crate name.
    ///
    /// `serde_json::from_str(x)` and `let serde_json = build(); serde_json.
    /// take()` reduce to the same receiver string, and only the scope's own
    /// binding tables separate them. One owner, because the classifier and the
    /// Rust path rung must agree: a root the classifier calls a value must
    /// never be bound as a crate by the rung.
    ///
    /// A positive use-site fact is authoritative even for an untyped capture.
    /// Absence is not proof of no binding — older or hand-built extractions
    /// may omit site facts — so the file-wide maps are kept as wider evidence.
    pub(super) fn root_is_a_value(
        &self,
        file_path: &str,
        enclosing_symbol: &str,
        root: &str,
        receiver_binding: Option<&LocalBinding>,
    ) -> bool {
        receiver_binding.is_some()
            || self.scope_declares_local(file_path, enclosing_symbol, root)
            || self
                .declared_types
                .contains_key(&format!("{file_path}:{root}@type"))
            || self
                .receiver_types
                .contains_key(&format!("{file_path}:{root}"))
    }

    /// A binding belongs to its lexical scope. An untyped local must veto the
    /// file-wide fallback just as a typed one supplies the scoped answer.
    ///
    /// Also reads [`LocalBinding::declared_type`] / [`LocalBinding::initializer`]
    /// for one-hop typing (`let engine = Engine::new(); engine.tick()`), and
    /// one-hop field receivers (`w.Priority.valid()`, `h.engine.tick()`) via
    /// the field's Type ref keyed by owning type.
    pub(super) fn receiver_type_for(
        &self,
        file: &str,
        scope: Option<&str>,
        name: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
    ) -> Option<String> {
        // The one question every inference loop comes back to; see [`super::inference`].
        let _frame = InferenceFrame::open((
            file,
            scope,
            name,
            binding.map(|b| {
                (
                    b.start_byte,
                    b.name.as_str(),
                    b.scope.as_deref(),
                    b.declared_type.as_deref(),
                    b.initializer.as_deref(),
                    b.element_of.as_deref(),
                )
            }),
        ))?;
        let ty = self.receiver_type_unchecked(file, scope, name, binding)?;
        if self.family_of_file(file) == Some(LangFamily::Swift) {
            return self.resolve_swift_type_alias(file, scope, &ty);
        }
        Some(ty)
    }

    /// Resolve a Swift typealias `ty` in `(file, scope)` using structured
    /// [`SwiftTypeAlias`] records: member/extension aliases matching the
    /// enclosing type resolve to their target (`sw.Y1`), top-level aliases
    /// resolve when unambiguous, and untyped/conflicting aliases abstain.
    pub(super) fn resolve_swift_type_alias(
        &self,
        file: &str,
        scope: Option<&str>,
        ty: &str,
    ) -> Option<String> {
        let mut current = ty.to_string();
        let owner_bare = scope
            .and_then(|s| self.self_type_at(file, LangFamily::Swift, s))
            .map(|owner| owner.rsplit('.').next().unwrap_or(&owner).to_string());
        for _ in 0..4 {
            let Some(aliases) = self.swift_type_aliases.get(current.as_str()) else {
                return Some(current);
            };
            let member_hits: Vec<&devmap_extract::model::SwiftTypeAlias> = owner_bare
                .as_deref()
                .map(|owner| {
                    aliases
                        .iter()
                        .filter(|a| a.owner.as_deref() == Some(owner))
                        .collect()
                })
                .unwrap_or_default();
            if !member_hits.is_empty() {
                let target = member_hits[0].target.as_deref()?;
                if member_hits
                    .iter()
                    .all(|a| a.target.as_deref() == Some(target))
                {
                    current = target.to_string();
                    continue;
                }
                return None;
            }
            let top_hits: Vec<&devmap_extract::model::SwiftTypeAlias> =
                aliases.iter().filter(|a| a.owner.is_none()).collect();
            if !top_hits.is_empty() {
                let target = top_hits[0].target.as_deref()?;
                if top_hits.iter().all(|a| a.target.as_deref() == Some(target)) {
                    current = target.to_string();
                    continue;
                }
                return None;
            }
            scope?;
            return Some(current);
        }
        None
    }

    pub(super) fn kotlin_stdlib_string_method(method: &str) -> bool {
        matches!(
            method,
            "lowercase"
                | "uppercase"
                | "trim"
                | "trimStart"
                | "trimEnd"
                | "trimIndent"
                | "trimMargin"
                | "replace"
                | "replaceFirst"
                | "replaceBefore"
                | "replaceAfter"
                | "substring"
                | "substringBefore"
                | "substringAfter"
                | "removePrefix"
                | "removeSuffix"
                | "removeSurrounding"
                | "padStart"
                | "padEnd"
                | "repeat"
                | "reversed"
                | "capitalize"
                | "decapitalize"
                | "drop"
                | "dropLast"
                | "take"
                | "takeLast"
                | "plus"
                | "format"
                | "toString"
        )
    }

    fn swift_collection_element_type(
        &self,
        file: &str,
        scope: Option<&str>,
        source_shape: &str,
    ) -> Option<String> {
        let (callee_file, callee) = match self.swift_bare_call_member(file, scope, source_shape) {
            // A bare `load()` inside a type body names the type's own (or an
            // inherited) `load` before any free function, wherever the member
            // is declared: an extension or base class in another file shadows
            // the same-file free function the extractor could see.
            Some(member) => member?,
            None => self.resolve_factory_callee(LangFamily::Swift, file, scope, source_shape)?,
        };
        let written = self
            .return_types
            .get(&(callee_file.clone(), callee.clone()))?
            .trim();
        // Extract element type from `[T]` or `Array<T>` (refuse optionals and dictionaries).
        let inner = if let Some(body) = written.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        {
            if body.contains(':') {
                return None;
            }
            body.trim()
        } else {
            let body = written
                .strip_prefix("Array<")
                .and_then(|s| s.strip_suffix('>'))?;
            body.trim()
        };
        let nominal = Self::admissible_nominal_type(inner)?;
        let nominal = self.resolve_swift_type_alias(&callee_file, Some(&callee), &nominal)?;
        let mut declarations: Vec<&(String, SymbolKind, LangFamily, Arc<str>)> = self
            .symbol_index
            .get(nominal.as_str())?
            .iter()
            .filter(|(path, kind, family, identity)| {
                *family == LangFamily::Swift
                    && matches!(
                        kind,
                        SymbolKind::Class
                            | SymbolKind::Struct
                            | SymbolKind::Enum
                            | SymbolKind::Interface
                    )
                    && self.candidate_is_visible_from(LangFamily::Swift, file, path, identity)
            })
            .collect();
        declarations.dedup_by(|a, b| a.0 == b.0 && a.3 == b.3);
        (declarations.len() == 1).then_some(nominal)
    }

    fn jsts_collection_element_type(
        &self,
        file: &str,
        scope: Option<&str>,
        source_shape: &str,
    ) -> Option<String> {
        let elem_name = if source_shape.starts_with("this.") {
            let owner_scope = scope
                .and_then(|s| self.jsts_enclosing_or_self_class(file, s))
                .map(|owner| format!("{file}::{owner}"));
            owner_scope
                .as_deref()
                .and_then(|s| {
                    self.declared_types
                        .get(&format!("{file}:{s}:{source_shape}@elem"))
                })
                .or_else(|| {
                    scope.and_then(|s| {
                        self.declared_types
                            .get(&format!("{file}:{s}:{source_shape}@elem"))
                    })
                })
        } else if let Some((recv_expr, field_name)) = source_shape.rsplit_once('.') {
            let owner = self.receiver_type_for(file, scope, recv_expr, None)?;
            self.declared_types
                .get(&format!("{file}:{file}::{owner}:{field_name}@elem"))
                .or_else(|| {
                    let (owner_file, owner_name) = self.jsts_type_elsewhere(file, &owner)?;
                    self.declared_types.get(&format!(
                        "{owner_file}:{owner_file}::{owner_name}:{field_name}@elem"
                    ))
                })
        } else {
            let mut found = scope.and_then(|s| {
                self.declared_types
                    .get(&format!("{file}:{s}:{source_shape}@elem"))
            });
            if found.is_none() {
                if let Some(mut cur_scope) = scope {
                    while let Some((parent_scope, _)) = cur_scope.rsplit_once('.') {
                        if !parent_scope.contains("::") {
                            break;
                        }
                        if let Some(ty) = self
                            .declared_types
                            .get(&format!("{file}:{parent_scope}:{source_shape}@elem"))
                        {
                            found = Some(ty);
                            break;
                        }
                        cur_scope = parent_scope;
                    }
                }
            }
            found.or_else(|| {
                self.declared_types
                    .get(&format!("{file}:{source_shape}@elem"))
            })
        }?;
        let nominal = Self::admissible_nominal_type_for(Some(LangFamily::JsTs), elem_name)?;
        if let Some((target_file, original)) = self
            .import_bindings
            .get(file)
            .and_then(|bindings| bindings.get(&nominal))
        {
            let target_name = if !original.is_empty() && original != "*" && original != "default" {
                original.as_str()
            } else {
                nominal.as_str()
            };
            let exists = self.symbol_index.get(target_name).is_some_and(|entries| {
                entries.iter().any(|(path, kind, family, _)| {
                    path == target_file
                        && LangFamily::JsTs.admits(*family)
                        && matches!(
                            kind,
                            SymbolKind::Class | SymbolKind::Struct | SymbolKind::Interface
                        )
                })
            });
            return exists.then(|| target_name.to_string());
        }
        if self.names_a_non_local_import(file, &nominal) {
            return None;
        }
        let candidates = self.symbol_index.get(nominal.as_str())?;
        let mut same_file: Vec<&(String, SymbolKind, LangFamily, Arc<str>)> = candidates
            .iter()
            .filter(|(path, kind, family, _)| {
                path == file
                    && LangFamily::JsTs.admits(*family)
                    && matches!(
                        kind,
                        SymbolKind::Class | SymbolKind::Struct | SymbolKind::Interface
                    )
            })
            .collect();
        same_file.dedup_by(|a, b| a.0 == b.0 && a.3 == b.3);
        if !same_file.is_empty() {
            return (same_file.len() == 1).then_some(nominal);
        }
        let mut declarations: Vec<&(String, SymbolKind, LangFamily, Arc<str>)> = candidates
            .iter()
            .filter(|(path, kind, family, identity)| {
                LangFamily::JsTs.admits(*family)
                    && matches!(
                        kind,
                        SymbolKind::Class | SymbolKind::Struct | SymbolKind::Interface
                    )
                    && self.candidate_is_visible_from(LangFamily::JsTs, file, path, identity)
            })
            .collect();
        declarations.dedup_by(|a, b| a.0 == b.0 && a.3 == b.3);
        (declarations.len() == 1).then_some(nominal)
    }

    /// Swift: whether a bare call `name()` written inside a type's body names a
    /// member of that type or of one of its supertypes rather than a free
    /// function. `None`: no member of the name is declared anywhere in the
    /// hierarchy, so the free-function lookup applies. `Some(None)`: a member
    /// shadows the free function but which one is not known (abstain).
    /// `Some(Some(hit))`: the one member the call names.
    fn swift_bare_call_member(
        &self,
        file: &str,
        scope: Option<&str>,
        name: &str,
    ) -> Option<Option<(String, String)>> {
        if !Self::is_plain_ident(name) {
            return None;
        }
        let owner = scope.and_then(|s| self.self_type_at(file, LangFamily::Swift, s))?;
        let owner_bare = owner.rsplit('.').next().unwrap_or(&owner).to_string();
        let key = |ty: &str| (LangFamily::Swift, ty.to_string(), name.to_string());
        for ty in [owner.as_str(), owner_bare.as_str()] {
            if let Some(hits) = self.type_methods.get(&key(ty)) {
                return Some(match hits.as_slice() {
                    [hit] => Some(hit.clone()),
                    _ => None,
                });
            }
        }
        if let Some((found_file, found, _)) = self.inherited_method(LangFamily::Swift, &owner, name)
        {
            return Some(Some((found_file, found)));
        }
        // Any supertype level declaring the name still shadows the free
        // function, even where the inherited lookup above abstained.
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut frontier = vec![owner.clone(), owner_bare];
        for _ in 0..Self::HERITAGE_WALK_MAX_DEPTH {
            let mut next = Vec::new();
            for ty in frontier.drain(..) {
                if !seen.insert(ty.clone()) {
                    continue;
                }
                for sup in self
                    .supertypes
                    .get(&(LangFamily::Swift, ty))
                    .into_iter()
                    .flatten()
                {
                    let sup_bare = sup.rsplit('.').next().unwrap_or(sup.as_str());
                    if self.type_methods.contains_key(&key(sup))
                        || self.type_methods.contains_key(&key(sup_bare))
                    {
                        return Some(None);
                    }
                    next.push(sup.clone());
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        None
    }

    fn kotlin_lambda_param_type(
        &self,
        file: &str,
        scope: Option<&str>,
        callee_shape: &str,
        param_idx: usize,
    ) -> Option<String> {
        let (callee_file, callee) =
            self.resolve_factory_callee(LangFamily::Kotlin, file, scope, callee_shape)?;
        let fact = self.kotlin_fn_facts.get(&(callee_file, callee))?;
        let raw = fact.lambda_param_types.get(param_idx)?.as_deref()?;
        let nominal = Self::admissible_nominal_type(raw)?;
        if fact.type_params.contains(&nominal) {
            return None;
        }
        Some(nominal)
    }

    pub(super) fn receiver_type_unchecked(
        &self,
        file: &str,
        scope: Option<&str>,
        name: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
    ) -> Option<String> {
        // `rc.borrow_mut().m()`, `m.lock().unwrap().m()`: the method the
        // wrapper's guard hands out is the wrapped value's own, so the guard
        // chain is typed by what the root holds.
        if let Some(root) = Self::rust_wrapper_chain_root(name) {
            if self.family_of_file(file) == Some(LangFamily::Rust) {
                if let Some(held) =
                    self.rust_container_value_type(file, scope, name, binding, false)
                {
                    return Some(held);
                }
                return self.receiver_type_for(
                    file,
                    scope,
                    root,
                    binding.filter(|b| b.name == root),
                );
            }
        }
        // `w.upgrade().unwrap().m()`: what the upgraded `Arc` derefs to, from
        // the `Weak<T>` slot `w`'s declaration recorded.
        if let Some(chain) = Self::rust_weak_upgrade_chain(name) {
            if self.family_of_file(file) == Some(LangFamily::Rust) {
                return self.rust_weak_upgrade_target(file, scope, chain);
            }
        }
        // A Rust `self` / `Self` is the type the call is written inside, which
        // `implicit_receiver_target` reads from the caller's own parent. No
        // declared-type slot can say otherwise: the file-wide `self@type` holds
        // whichever method wrote `self: Pin<&mut Self>`, and typing every other
        // `self` in the file as `Pin` made `indexed_type_lacks_member` refuse
        // real methods of the enclosing type.
        if matches!(name, "self" | "Self") && self.family_of_file(file) == Some(LangFamily::Rust) {
            return None;
        }
        if let Some(constructed) = self.swift_constructed_receiver(file, name) {
            return Some(constructed);
        }
        if let Some(chained) = self.swift_chained_receiver(file, scope, name, binding) {
            return Some(chained);
        }
        if (name.contains('.') || name.contains("->"))
            && (!name.contains("::") || self.family_of_file(file) == Some(LangFamily::Rust))
        {
            if let Some(chained) = self.resolve_chained_receiver_type(file, scope, name, binding) {
                return Some(chained);
            }
        }
        if name.ends_with('?')
            && !name.contains('.')
            && self.family_of_file(file) == Some(LangFamily::Rust)
        {
            if let Some(unwrapped) =
                self.rust_call_or_chain_nominal_type(file, scope, name, binding)
            {
                return Some(unwrapped);
            }
        }
        if name.contains("->")
            && matches!(
                self.family_of_file(file),
                Some(LangFamily::CStyle | LangFamily::Php)
            )
        {
            if let Some(chained) = self.resolve_arrow_receiver_chain(file, scope, name, binding) {
                return Some(chained);
            }
        }
        // A bare JS/TS destructured call receiver (`const { dispatch } = useControlPlane()`,
        // emitted as `useControlPlane()`): resolve the factory's nominal return type unless
        // the current scope shadows the callee with a local binding or nested declaration.
        if self.family_of_file(file) == Some(LangFamily::JsTs) {
            if let Some(callee) = Self::called_receiver(name).filter(|c| !c.contains('.')) {
                let shadowed = binding.is_some_and(|b| {
                    b.name == callee
                        && b.scope
                            .as_deref()
                            .is_some_and(|s| !s.is_empty() && s != file)
                }) || scope.is_some_and(|s| {
                    self.scope_declares_local(file, s, callee)
                        || (!s.is_empty()
                            && s != file
                            && self.symbol_index.get(callee).is_some_and(|hits| {
                                let expected = format!("{s}.{callee}");
                                hits.iter().any(|(path, _, _, identity)| {
                                    path == file && **identity == *expected
                                })
                            }))
                });
                if shadowed {
                    return None;
                }
                return self
                    .factory_return_type(LangFamily::JsTs, file, scope, callee)
                    .or_else(|| self.structural_value_nominal_type(file, scope, callee));
            }
        }
        // `self.store.lock().unwrap().m()`, `self.items[0].m()`: what a standard
        // container holds, when its declaration says so.
        if self.family_of_file(file) == Some(LangFamily::Rust) {
            if let Some(held) = self.rust_container_value_type(file, scope, name, binding, false) {
                return Some(held);
            }
        }
        if let Some((root, field)) = Self::one_hop_field(name) {
            let root_binding = binding.filter(|b| b.name == root);
            let owner = self
                .receiver_type_for(file, scope, root, root_binding)
                .or_else(|| {
                    // The file-wide declared slot holds whichever scope in the
                    // file wrote that name with a type. A Python root the
                    // reading scope binds itself — a local assigned from a
                    // call — is not that scope's parameter of the same name.
                    // Any binding site of the root in the scope or the functions
                    // around it — a parameter (typed or not), a `for`, `with`
                    // or `except` target, a comprehension variable, a walrus,
                    // a nested `def` — makes the name that scope's own, whose
                    // type is the scope-keyed slot or nothing.
                    let shadowed = scope.is_some_and(|scope| {
                        self.family_of_file(file) == Some(LangFamily::Python)
                            && scope != file
                            && self.python_scope_lookup(file, scope, root, 0).is_some()
                            && !self
                                .declared_types
                                .contains_key(&format!("{file}:{scope}:{root}@type"))
                    });
                    (!shadowed)
                        .then(|| self.lookup_declared_type_name(file, scope, root))
                        .flatten()
                })
                .or_else(|| {
                    // `self.lease.run()`. No map records a type under the
                    // keyword, because `self` is not a binding any declaration
                    // wrote — it is the type the call is written inside, which
                    // is what X42 already reads it as one rung down. Without
                    // this the explicit spelling resolved nothing while the bare
                    // `lease.run()` beside it resolved, which is the wrong way
                    // round: the explicit one says strictly more.
                    Self::receiver_is_self(root)
                        .then(|| scope.and_then(|scope| self.declaring_type_of(file, scope)))
                        .flatten()
                        .map(str::to_string)
                });
            return match owner {
                Some(owner) => self.field_type_through(file, scope, &owner, field),
                // `ns.svc.run()`: the root is no typed value, but it may be an
                // imported module whose member is a module-scope instance. A
                // root the scope binds itself shadows the import.
                None if root_binding.is_none()
                    && !scope.is_some_and(|scope| self.scope_declares_local(file, scope, root)) =>
                {
                    self.imported_receiver_type(file, name)
                        .or_else(|| self.swift_type_member_type(file, root, field))
                }
                None => None,
            };
        }

        if let Some(binding) = binding {
            let family = self.family_of_file(file);
            if let Some(from_facts) = Self::type_from_binding_facts_for(family, binding) {
                if family == Some(LangFamily::Rust) && from_facts == "Self" {
                    return binding
                        .scope
                        .as_deref()
                        .or(scope)
                        .and_then(|s| self.declaring_type_of(file, s))
                        .map(str::to_string);
                }
                return Some(from_facts);
            }
            if let Some(from_header) = self.type_from_rust_header(file, scope, binding) {
                return Some(from_header);
            }
            // `w := NewWorker()`: the binding's initializer is a factory, and
            // the factory's declaration says what it returns.
            if let Some(from_factory) = binding.initializer.as_deref().and_then(|shape| {
                let family = self.family_of_file(file)?;
                let cta = match family {
                    LangFamily::Kotlin => binding
                        .scope
                        .as_deref()
                        .or(scope)
                        .and_then(|bscope| {
                            self.kotlin_binding_type_args.get(&(
                                file.to_string(),
                                bscope.to_string(),
                                binding.name.clone(),
                            ))
                        })
                        .map(value_types::CallTypeArgs::Kotlin),
                    LangFamily::CStyle => {
                        let bscope = binding.scope.as_deref().or(scope).unwrap_or(file);
                        self.cpp_binding_type_args
                            .get(&(file.to_string(), bscope.to_string(), binding.name.clone()))
                            .and_then(Option::as_ref)
                            .map(value_types::CallTypeArgs::Cpp)
                    }
                    _ => None,
                };
                self.factory_return_type_with_args(
                    family,
                    file,
                    binding.scope.as_deref(),
                    shape,
                    cta,
                )
                .or_else(|| {
                    (family == LangFamily::JsTs && shape.contains('.')).then(|| {
                        self.evaluate_ts_fluent_chain(
                            file,
                            binding.scope.as_deref().or(scope),
                            shape,
                            None,
                        )
                    })?
                })
            }) {
                return Some(from_factory);
            }
            if let Some(source_shape) = binding.element_of.as_deref() {
                match self.family_of_file(file) {
                    Some(LangFamily::Swift) => {
                        if let Some(elem) = self.swift_collection_element_type(
                            file,
                            binding.scope.as_deref().or(scope),
                            source_shape,
                        ) {
                            return Some(elem);
                        }
                    }
                    Some(LangFamily::JsTs) => {
                        if let Some(elem) = self.jsts_collection_element_type(
                            file,
                            binding.scope.as_deref().or(scope),
                            source_shape,
                        ) {
                            return Some(elem);
                        }
                    }
                    Some(LangFamily::Rust) => {
                        if let Some(elem) = self.rust_collection_element_type(
                            file,
                            binding.scope.as_deref().or(scope),
                            source_shape,
                            Some(binding.start_byte),
                            0,
                        ) {
                            return Some(elem);
                        }
                    }
                    _ => {}
                }
            }
            if let Some((callee_shape, param_idx)) = binding.lambda_param_of.as_ref() {
                if self.family_of_file(file) == Some(LangFamily::Kotlin) {
                    if let Some(ty) = self.kotlin_lambda_param_type(
                        file,
                        binding.scope.as_deref().or(scope),
                        callee_shape,
                        *param_idx,
                    ) {
                        return Some(ty);
                    }
                }
            }
            // A Kotlin local whose initializer states no type (`val vm =
            // createViewModel()`) is still the name the file types everywhere
            // else it is constructed (`val vm = ViewModel(..)`): the file-wide
            // maps below are asked instead of ending the answer here. Every
            // other family keeps the binding's word as final (SC9).
            let scoped = binding.scope.as_deref().and_then(|declaring_scope| {
                self.scoped_receiver_types
                    .get(&format!("{file}:{declaring_scope}:{name}"))
                    .cloned()
                    .or_else(|| {
                        (self.family_of_file(file) == Some(LangFamily::Python))
                            .then(|| {
                                self.python_pyfacts_receiver_type(file, declaring_scope, name, 0)
                            })
                            .flatten()
                    })
            });
            if scoped.is_some() || self.family_of_file(file) != Some(LangFamily::Kotlin) {
                return scoped;
            }
            if scope
                .and_then(|s| self.declaring_type_of(file, s))
                .is_some()
                || binding
                    .scope
                    .as_deref()
                    .and_then(|s| self.self_type_at(file, LangFamily::Kotlin, s))
                    .is_some()
            {
                return None;
            }
            return self
                .receiver_types
                .get(&format!("{file}:{name}"))
                .cloned()
                .or_else(|| self.lookup_declared_type_name(file, None, name))
                .or_else(|| self.imported_receiver_type(file, name));
        }
        if let Some(scope) = scope {
            if let Some(typed) = self
                .scoped_receiver_types
                .get(&format!("{file}:{scope}:{name}"))
            {
                return Some(typed.clone());
            }
            // This scope's own declaration only: the owner-less `file:name@type`
            // slot is the file-wide rung's, asked last, because it holds
            // whichever type in the file wrote that name.
            if let Some(typed) = self
                .declared_types
                .get(&format!("{file}:{scope}:{name}@type"))
            {
                return Self::admissible_nominal_type_for(self.family_of_file(file), typed);
            }
            if self.family_of_file(file) == Some(LangFamily::Python) {
                if let Some(typed) = self.python_pyfacts_receiver_type(file, scope, name, 0) {
                    return Some(typed);
                }
            }
            if self.scope_declares_local(file, scope, name) {
                return None;
            }
            // An implicit `self`: a bare name inside a method can be the
            // enclosing type's own member. Asked after the scope's own bindings
            // — a local named `lease` shadows the field `lease`, in every
            // language that allows both — and before the file-wide map, which
            // knows nothing about which type a name belongs to.
            if let Some(member) = self.member_declared_type(file, Some(scope), name) {
                return Some(member);
            }
            // A member the enclosing type constructs (`var engine = Other()`)
            // is typed under that type's own scope. Asked before the
            // file-wide maps below, which hold one slot per name and would
            // answer with a sibling type's same-named member.
            if let Some(owner) = self.declaring_type_of(file, scope) {
                if let Some(typed) = [
                    format!("{file}:{file}::{owner}:{name}"),
                    format!("{file}:{owner}:{name}"),
                ]
                .iter()
                .find_map(|key| self.scoped_receiver_types.get(key))
                {
                    return Some(typed.clone());
                }
            }
        }
        if let Some(owner) = scope.and_then(|s| self.declaring_type_of(file, s)) {
            // A method inside a type scope must never fall back to an owner-less class field
            // declared by a sibling class, nor should a member of the enclosing type fall back
            // to file-wide globals.
            if self.is_sibling_type_field(file, Some(owner), name)
                || self.has_type_field(file, owner, name)
            {
                return None;
            }
        }
        self.receiver_types
            .get(&format!("{file}:{name}"))
            .cloned()
            .or_else(|| self.lookup_declared_type_name(file, None, name))
            // Last, because every rung above is evidence written in this file
            // and an import is evidence about another one.
            .or_else(|| self.imported_receiver_type(file, name))
            // A Go package-level value is in scope in every file of its
            // package, with no import between them.
            .or_else(|| self.module_value_type(file, name))
            // A Svelte auto-subscription (`$store` in a `.svelte` file): only
            // after every literal-name lookup above returned `None` and only
            // when neither the enclosing scope nor the file declares a literal
            // `$store` variable.
            .or_else(|| {
                if !file.ends_with(".svelte") {
                    return None;
                }
                if self.scope_declares_local(file, file, name) {
                    return None;
                }
                let bare = Self::svelte_store_name(name)?;
                self.svelte_store_payload_for(file, scope, bare, 0)
            })
            // A Rust call's own value, used as a receiver: `make().run()`,
            // `open(p)?.read()`. Last, because a name this file binds is a
            // value and every rung above has already looked for it.
            .or_else(|| self.rust_call_value_type(file, scope, name))
    }

    pub(super) fn index_svelte_store_payloads(&mut self, ext: &Extraction) {
        use devmap_extract::model::SvelteStorePayloadKind;

        fn merge_payload<K: Ord>(map: &mut TrackedMap<K, Option<String>>, key: K, payload: &str) {
            match map.entry(key) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(Some(payload.to_string()));
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    if slot.get().as_deref() != Some(payload) {
                        slot.insert(None);
                    }
                }
            }
        }

        for fact in &ext.svelte_store_payloads {
            match fact.kind {
                SvelteStorePayloadKind::Binding => {
                    merge_payload(
                        &mut self.svelte_store_bindings,
                        (ext.file_path.clone(), fact.scope.clone(), fact.name.clone()),
                        &fact.payload_type,
                    );
                }
                SvelteStorePayloadKind::StoreType => {
                    merge_payload(
                        &mut self.svelte_store_types,
                        (ext.file_path.clone(), fact.name.clone()),
                        &fact.payload_type,
                    );
                    merge_payload(
                        &mut self.svelte_store_types_by_name,
                        fact.name.clone(),
                        &fact.payload_type,
                    );
                }
                SvelteStorePayloadKind::Factory => {
                    merge_payload(
                        &mut self.svelte_store_factories,
                        (ext.file_path.clone(), fact.name.clone()),
                        &fact.payload_type,
                    );
                }
            }
        }
    }

    /// `store` for a Svelte store auto-subscription `$store`, excluding Svelte
    /// 5 runes (`$state`, `$derived`, ...) and `$$` compiler variables.
    pub(super) fn svelte_store_name(name: &str) -> Option<&str> {
        let store = name.strip_prefix('$')?;
        let mut chars = store.chars();
        let first = chars.next()?;
        if !(first.is_ascii_alphabetic() || first == '_') {
            return None;
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        (!devmap_extract::languages::is_svelte_rune(store)).then_some(store)
    }

    /// Unwrap a Svelte store binding `store_name` visible in `(file, scope)` to
    /// its nominal payload type `T`.
    fn svelte_store_payload_for(
        &self,
        file: &str,
        scope: Option<&str>,
        store_name: &str,
        depth: usize,
    ) -> Option<String> {
        if depth >= Self::REEXPORT_CHAIN_MAX_DEPTH {
            return None;
        }

        // 1. Scoped binding in the current function/method.
        if let Some(s) = scope {
            if let Some(payload) = self
                .svelte_store_bindings
                .get(&(
                    file.to_string(),
                    Some(s.to_string()),
                    store_name.to_string(),
                ))
                .and_then(Option::as_deref)
            {
                return Self::admissible_nominal_type_for(Some(LangFamily::JsTs), payload);
            }
            if let Some(declared) = self
                .declared_types
                .get(&format!("{file}:{s}:{store_name}@type"))
            {
                if let Some(payload) = self.svelte_store_type_payload(file, declared) {
                    return Some(payload);
                }
            }
            if self.scope_declares_local(file, s, store_name) {
                return None;
            }
        }

        // 2. Module-level binding in the current file (including local factories,
        //    store-type annotations, and `const alias = onboardingStore.wizard`).
        if let Some(payload) = self.svelte_store_payload_in_module(file, store_name, depth) {
            return Some(payload);
        }

        // 3. Named import (following re-export chains).
        if let Some((declaring_file, declared)) = self
            .value_imports
            .get(&(file.to_string(), store_name.to_string()))
        {
            if let Some(payload) =
                self.svelte_store_payload_in_module(declaring_file, declared, depth + 1)
            {
                return Some(payload);
            }
            if let Some(terminal) = self
                .reexport_chains
                .get(&format!("{declaring_file}::{declared}"))
            {
                if let Some((orig_file, orig_name)) = terminal.rsplit_once("::") {
                    return self.svelte_store_payload_in_module(orig_file, orig_name, depth + 1);
                }
            }
        }

        None
    }

    /// Resolve a module-scope store binding `name` declared in `file` to its
    /// unwrapped nominal payload type `T`.
    fn svelte_store_payload_in_module(
        &self,
        file: &str,
        name: &str,
        depth: usize,
    ) -> Option<String> {
        if depth >= Self::REEXPORT_CHAIN_MAX_DEPTH {
            return None;
        }

        // Direct store binding (`Readable<T>`, `Writable<T>`, `writable<T>`,
        // `readable<T>`, typed `derived`, or module-level `{ subscribe }` object).
        if let Some(payload) = self
            .svelte_store_bindings
            .get(&(file.to_string(), None, name.to_string()))
            .and_then(Option::as_deref)
        {
            return Self::admissible_nominal_type_for(Some(LangFamily::JsTs), payload);
        }

        // Explicit store type annotation (e.g., `export const featureStore: FeatureStore = ...`).
        if let Some(declared) = self
            .receiver_types
            .get(&format!("{file}:{name}"))
            .or_else(|| self.declared_types.get(&format!("{file}:{name}@type")))
        {
            if let Some(payload) = self.svelte_store_type_payload(file, declared) {
                return Some(payload);
            }
        }

        // Module-level factory initializer (e.g., `export const repoStore = createRepoStore()`).
        if let Some((family, shape)) = self
            .module_value_factories
            .get(&(file.to_string(), name.to_string()))
        {
            if *family == LangFamily::JsTs {
                if let Some((callee_file, callee_qn)) =
                    self.resolve_factory_callee(LangFamily::JsTs, file, None, shape)
                {
                    let bare_callee = callee_qn.rsplit("::").next().unwrap_or(&callee_qn);
                    if let Some(payload) = self
                        .svelte_store_factories
                        .get(&(callee_file.clone(), bare_callee.to_string()))
                        .and_then(Option::as_deref)
                    {
                        return Self::admissible_nominal_type_for(Some(LangFamily::JsTs), payload);
                    }
                    if let Some(ret) = self.return_types.get(&(callee_file.clone(), callee_qn)) {
                        if let Some(payload) = self.svelte_store_type_payload(&callee_file, ret) {
                            return Some(payload);
                        }
                    }
                }
            }
        }

        // Module-level alias (`const setupWizard = onboardingStore.wizard`,
        // `const diagnosticHealth = diagnostics.health`, or `const alias = store`).
        if let Some(alias) = self
            .js_objects
            .get(file)
            .and_then(|objects| objects.alias_target(name))
        {
            if let Some((obj, prop)) = Self::one_hop_field(alias) {
                if let jsobjects::ObjectMember::Bound(target_file, target_qn) =
                    self.object_member_target(file, obj, prop, None)
                {
                    let target_name = target_qn.rsplit("::").next().unwrap_or(&target_qn);
                    return self.svelte_store_payload_in_module(
                        &target_file,
                        target_name,
                        depth + 1,
                    );
                }
                // Typed object property whose interface declares `prop: Readable<T>`
                // (e.g., `const diagnosticHealth = diagnostics.health`).
                let owner_ty = self.receiver_type_for(file, None, obj, None).or_else(|| {
                    let (decl_file, decl_name) = self
                        .value_imports
                        .get(&(file.to_string(), obj.to_string()))?;
                    self.receiver_types
                        .get(&format!("{decl_file}:{decl_name}"))
                        .or_else(|| {
                            self.declared_types
                                .get(&format!("{decl_file}:{decl_name}@type"))
                        })
                        .cloned()
                });
                if let Some(owner_ty) = owner_ty {
                    if let Some(owner_bare) =
                        Self::admissible_nominal_type_for(Some(LangFamily::JsTs), &owner_ty)
                    {
                        if let Some(payload) = self
                            .svelte_store_bindings
                            .get(&(file.to_string(), Some(owner_bare.clone()), prop.to_string()))
                            .and_then(Option::as_deref)
                        {
                            return Self::admissible_nominal_type_for(
                                Some(LangFamily::JsTs),
                                payload,
                            );
                        }
                        if let Some((owner_file, owner_name)) =
                            self.jsts_type_elsewhere(file, &owner_bare)
                        {
                            if let Some(payload) = self
                                .svelte_store_bindings
                                .get(&(owner_file, Some(owner_name), prop.to_string()))
                                .and_then(Option::as_deref)
                            {
                                return Self::admissible_nominal_type_for(
                                    Some(LangFamily::JsTs),
                                    payload,
                                );
                            }
                        }
                    }
                }
            } else if Self::is_plain_ident(alias) {
                return self.svelte_store_payload_for(file, None, alias, depth + 1);
            }
        }

        None
    }

    /// Unwrap a store interface/type-alias name (such as `FeatureStore extends Readable<FeatureState>`)
    /// to its nominal payload type `T`.
    fn svelte_store_type_payload(&self, file: &str, raw_type: &str) -> Option<String> {
        let type_name = Self::admissible_nominal_type_for(Some(LangFamily::JsTs), raw_type)?;
        let payload = self
            .svelte_store_types
            .get(&(file.to_string(), type_name.clone()))
            .and_then(Option::as_deref)
            .or_else(|| {
                self.svelte_store_types_by_name
                    .get(&type_name)
                    .and_then(Option::as_deref)
            })?;
        Self::admissible_nominal_type_for(Some(LangFamily::JsTs), payload)
    }

    /// The method `method` of `class_type`, or — in Rust, when the type
    /// declares no such method — of the type it `Deref`s to, through at most
    /// [`Self::RUST_DEREF_HOPS`] hops. The type that declared it comes back
    /// with the declaration.
    ///
    /// A type that declares the name itself, even ambiguously, ends the walk:
    /// auto-deref only reaches the target when the receiver's own type has no
    /// such method, and an ambiguity is the answer, not a reason to look
    /// further.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn receiver_method_through_deref(
        &self,
        ext: &Extraction,
        family: LangFamily,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        class_type: &str,
        method: &str,
        site_pos: usize,
    ) -> Option<(&(String, String), String)> {
        self.receiver_member_through_deref(
            &self.type_methods,
            ext,
            family,
            scope,
            receiver,
            binding,
            class_type,
            method,
            site_pos,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn receiver_field_through_deref(
        &self,
        ext: &Extraction,
        family: LangFamily,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        class_type: &str,
        field: &str,
        site_pos: usize,
    ) -> Option<(&(String, String), String)> {
        self.receiver_member_through_deref(
            &self.type_fields,
            ext,
            family,
            scope,
            receiver,
            binding,
            class_type,
            field,
            site_pos,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn receiver_member_through_deref<'a>(
        &'a self,
        table: &'a TypeMemberIndex,
        ext: &Extraction,
        family: LangFamily,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        class_type: &str,
        member: &str,
        site_pos: usize,
    ) -> Option<(&'a (String, String), String)> {
        let mut class_type = class_type.to_string();
        for _ in 0..=Self::RUST_DEREF_HOPS {
            let key = (family, class_type.clone(), member.to_string());
            if let Some(hits) = table.get(&key) {
                return self
                    .receiver_type_method(
                        ext,
                        scope,
                        receiver,
                        binding,
                        &class_type,
                        member,
                        site_pos,
                        hits,
                    )
                    .map(|hit| (hit, class_type));
            }
            if family != LangFamily::Rust {
                return None;
            }
            class_type = self.rust_deref_targets.get(&class_type)?.clone()?;
        }
        None
    }

    /// How many `Deref` hops a method lookup follows.
    pub(super) const RUST_DEREF_HOPS: usize = 4;

    /// The one method a Rust blanket impl declares under `method`, for a
    /// receiver whose own type (and every type it derefs to) declares none,
    /// gated to blanket impls whose target crate is the caller's crate or a
    /// declared Cargo dependency and whose blanket trait is in scope at the
    /// call site.
    ///
    /// The impl's bound is not checked — that needs the trait solver — so two
    /// in-scope blanket impls declaring the name abstain rather than pick one.
    /// One is bound as `UniqueGlobal` (HIGH), not `ReceiverType`: nothing about
    /// the receiver's type names it, only being the one in-scope blanket
    /// declaration of the name. It does not see a method the standard library
    /// supplies under the same name.
    pub(super) fn rust_blanket_method(
        &self,
        caller_file: &str,
        site_pos: Option<usize>,
        scope: Option<&str>,
        method: &str,
    ) -> Option<&(String, String)> {
        let mut eligible =
            self.rust_blanket_methods
                .get(method)?
                .iter()
                .filter(|(target_file, target_symbol)| {
                    self.rust_blanket_target_in_crate_scope(caller_file, target_file)
                        && self.rust_blanket_trait_in_scope(
                            caller_file,
                            site_pos,
                            scope,
                            target_file,
                            target_symbol,
                            method,
                        )
                });
        let first = eligible.next()?;
        if eligible.next().is_some() {
            return None;
        }
        Some(first)
    }

    /// `x` for the guard chains `x.borrow`, `x.borrow_mut`, `x.lock.unwrap`,
    /// `x.lock.expect`, `x.read.unwrap`, `x.write.unwrap` (and `expect`) the
    /// extractor spells a receiver `x.lock().unwrap()` as. A field that happens
    /// to share one of those names would be read the same way, which is why the
    /// root's type must still declare the method called on the result.
    pub(super) fn rust_wrapper_chain_root(receiver: &str) -> Option<&str> {
        let (root, chain) = receiver.split_once('.')?;
        matches!(
            chain,
            "borrow"
                | "borrow_mut"
                | "lock?"
                | "lock.unwrap"
                | "lock.expect"
                | "read?"
                | "read.unwrap"
                | "read.expect"
                | "write?"
                | "write.unwrap"
                | "write.expect"
        )
        .then_some(root)
        .filter(|root| Self::is_plain_ident(root))
    }

    /// The `Weak<T>` binding or field path a Rust receiver upgrades and then
    /// unwraps, as the extractor spells the receiver: `w.upgrade.unwrap`,
    /// `self.inner.rt.upgrade.expect`, `w.upgrade.ok_or_else.unwrap`,
    /// `w.upgrade()?` → the
    /// path before `upgrade`. An upgrade nothing unwraps is an `Option`, which
    /// has no `T` methods, and answers `None`.
    pub(super) fn rust_weak_upgrade_chain(receiver: &str) -> Option<&str> {
        // `w.upgrade()?.m()` emits `w.upgrade?` (or legacy `w.upgrade()?`),
        // and `w.upgrade().ok_or(..)?` emits `w.upgrade.ok_or?`.
        if let Some(body) = receiver
            .strip_suffix("()?")
            .or_else(|| receiver.strip_suffix('?'))
        {
            let upgraded = body
                .strip_suffix(".ok_or")
                .or_else(|| body.strip_suffix(".ok_or_else"))
                .unwrap_or(body);
            if let Some(chain) = upgraded.strip_suffix(devmap_extract::model::RUST_WEAK_UPGRADE) {
                return (!chain.is_empty() && chain.split('.').all(Self::is_plain_ident))
                    .then_some(chain);
            }
        }
        let unwrapped = receiver
            .strip_suffix(".unwrap")
            .or_else(|| receiver.strip_suffix(".expect"))?;
        let upgraded = unwrapped
            .strip_suffix(".ok_or")
            .or_else(|| unwrapped.strip_suffix(".ok_or_else"))
            .unwrap_or(unwrapped);
        let chain = upgraded.strip_suffix(devmap_extract::model::RUST_WEAK_UPGRADE)?;
        (!chain.is_empty() && chain.split('.').all(Self::is_plain_ident)).then_some(chain)
    }

    /// The `T` an unwrapped `{chain}.upgrade()` holds: the `{name}.<upgrade>`
    /// slot (`devmap_extract::model::RUST_UPGRADE_SLOT`) that a `Weak<T>`
    /// parameter, or the field the chain ends in, recorded. A path's owner is
    /// typed exactly as any receiver path is, and `self` is the type the
    /// scope is declared in.
    pub(super) fn rust_weak_upgrade_target(
        &self,
        file: &str,
        scope: Option<&str>,
        chain: &str,
    ) -> Option<String> {
        let slot = |name: &str| format!("{name}{}", devmap_extract::model::RUST_UPGRADE_SLOT);
        if Self::is_plain_ident(chain) {
            return self.lookup_declared_type_name(file, scope, &slot(chain));
        }
        let (prefix, field) = chain.rsplit_once('.')?;
        if !Self::is_plain_ident(field) {
            return None;
        }
        let owner = if Self::receiver_is_self(prefix) {
            self.declaring_type_of(file, scope?)?.to_string()
        } else {
            self.receiver_type_for(file, scope, prefix, None)?
        };
        self.field_type_through(file, scope, &owner, &slot(field))
    }

    /// The written type of the value a Rust receiver reads out of a standard
    /// container (`self.store.lock().unwrap()`, `ctx.items[0]`), from the slot
    /// the container's declaration filed
    /// (`devmap_extract::model::RUST_CONTAINER_SLOTS`, `RUST_ELEMENT_SLOT`).
    ///
    /// `binding` is the root's own, when the call site knows it. A bare name
    /// answers with what that binding holds (`LocalBinding::holds`), or, where
    /// `root_is_parameter` says the extractor checked that the name is the
    /// function's own parameter, with the slot the parameter filed.
    fn rust_container_value(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        root_is_parameter: bool,
    ) -> Option<String> {
        devmap_extract::model::rust_container_accesses(receiver).find_map(|access| {
            self.rust_container_holds(file, scope, access, binding, root_is_parameter)
        })
    }

    /// One reading of [`devmap_extract::model::rust_container_accesses`], looked up.
    fn rust_container_holds(
        &self,
        file: &str,
        scope: Option<&str>,
        (chain, method, slots): (&str, &str, &'static [&'static str]),
        binding: Option<&LocalBinding>,
        root_is_parameter: bool,
    ) -> Option<String> {
        use devmap_extract::model::RUST_CONTAINER_SLOTS;
        // The container is the standard one only if no indexed type of that
        // name answers the same method.
        let is_standard = |slot: &str| {
            !RUST_CONTAINER_SLOTS
                .iter()
                .filter(|(_, filed)| *filed == slot)
                .any(|(container, _)| {
                    self.type_methods.contains_key(&(
                        LangFamily::Rust,
                        (*container).to_string(),
                        method.to_string(),
                    ))
                })
        };
        let mut slots = slots.iter().filter(|slot| is_standard(slot));
        if Self::is_plain_ident(chain) {
            if !root_is_parameter {
                let (filed, held) = binding
                    .filter(|binding| binding.name == chain)?
                    .holds
                    .as_ref()?;
                return slots.any(|slot| slot == filed).then(|| held.clone());
            }
            return slots.find_map(|slot| {
                self.lookup_declared_type_name(file, scope, &format!("{chain}{slot}"))
            });
        }
        let (prefix, field) = chain.rsplit_once('.')?;
        let owner = if Self::receiver_is_self(prefix) {
            self.declaring_type_of(file, scope?)?.to_string()
        } else {
            self.receiver_type_for(file, scope, prefix, binding)?
        };
        // The extractor spells `self.open().unwrap()` and `self.open.unwrap()`
        // alike, and only the second reads the field.
        if self
            .type_methods
            .contains_key(&(LangFamily::Rust, owner.clone(), field.to_string()))
        {
            return None;
        }
        slots.find_map(|slot| {
            self.rust_field_raw_type_through(file, &owner, &format!("{field}{slot}"))
        })
    }

    /// [`Self::rust_container_value`] reduced to the type its methods are on.
    fn rust_container_value_type(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        root_is_parameter: bool,
    ) -> Option<String> {
        let held = self.rust_container_value(file, scope, receiver, binding, root_is_parameter)?;
        Self::admissible_nominal_type_for(Some(LangFamily::Rust), &held)
    }

    /// The types a Rust literal can have, as its receiver text spells it:
    /// a string literal is `str` (or `String` for a method both answer), a
    /// suffixed number is its suffix, an unsuffixed one any integer (or float)
    /// type, `true`/`false` a `bool`, a quoted character a `char`. Anything else
    /// is no literal.
    pub(super) fn rust_literal_types(receiver: &str) -> &'static [&'static str] {
        const INTS: &[&str] = &[
            "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
        ];
        const FLOATS: &[&str] = &["f32", "f64"];
        let text = receiver.trim();
        if text.starts_with('"') || text.starts_with("r\"") || text.starts_with("r#") {
            return &["str", "String"];
        }
        if text.starts_with('\'') {
            return &["char"];
        }
        if matches!(text, "true" | "false") {
            return &["bool"];
        }
        if !text.starts_with(|ch: char| ch.is_ascii_digit()) {
            return &[];
        }
        for ty in INTS.iter().chain(FLOATS) {
            if text.ends_with(ty) {
                return std::slice::from_ref(ty);
            }
        }
        if text.contains('.') || (text.contains('e') && !text.starts_with("0x")) {
            FLOATS
        } else {
            INTS
        }
    }

    /// The type of a Rust call's value spelled as a receiver.
    ///
    /// The extractor names a call receiver by the call's callee (`make().run()`
    /// → `make`, `m::make().run()` → `m.make`) and keeps the text of anything
    /// it cannot reduce (`open(p)?.read()` → `open(p)?`). None of those can be
    /// a binding — the caller has already established that — so the written
    /// name is a function and its declared return type, unwrapped as far as a
    /// `?` unwraps it, is the receiver's type.
    ///
    /// Refuses a scope that binds the name itself, and any callee that does not
    /// resolve to exactly one function.
    pub(super) fn rust_call_value_type(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
    ) -> Option<String> {
        if self.family_of_file(file)? != LangFamily::Rust {
            return None;
        }
        let (callee, unwrapped) = Self::rust_call_receiver_shape(receiver)?;
        if !callee.contains("::")
            && scope.is_some_and(|scope| self.scope_declares_local(file, scope, &callee))
        {
            return None;
        }
        let (callee_file, callee_identity) = self.rust_called_function(file, scope, &callee)?;
        self.rust_function_value_type(file, &callee_file, &callee_identity, unwrapped)
    }

    /// `(callee path, unwrapped)` for a receiver that can only be a call's
    /// value: `f`, `m.f`, `a::b.f`, or their `?`-unwrapped normalized forms
    /// (`f?`, `m.f?`, `a::b.f?`), as well as legacy `f(..)?` / `m::f(..)?`.
    /// The callee comes back as a `::` path.
    pub(super) fn rust_call_receiver_shape(receiver: &str) -> Option<(String, bool)> {
        let (body, unwrapped) = match receiver.strip_suffix('?') {
            Some(body) => (body, true),
            None => (receiver, false),
        };
        let callee = if body.ends_with(')') {
            let mut depth = 0usize;
            let mut open = None;
            for (index, ch) in body.char_indices().rev() {
                match ch {
                    ')' => depth += 1,
                    '(' => {
                        depth = depth.checked_sub(1)?;
                        if depth == 0 {
                            open = Some(index);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            &body[..open?]
        } else {
            body
        };
        let path = match callee.rsplit_once('.') {
            Some((module, name)) if !module.contains('.') => format!("{module}::{name}"),
            Some(_) => return None,
            None => callee.to_string(),
        };
        (!path.is_empty() && path.split("::").all(Self::is_plain_ident))
            .then_some((path, unwrapped))
    }

    /// The one Rust function a call path names: a bare name this file declares
    /// or imports, `module::f` for a module the file's own path rules place, or
    /// `Type::f` for the one associated function a type declares.
    pub(super) fn rust_called_function(
        &self,
        file: &str,
        scope: Option<&str>,
        path: &str,
    ) -> Option<(String, String)> {
        let Some((module, name)) = path.rsplit_once("::") else {
            let found = self
                .lookup_in_package(file, path)
                .filter(|(found_file, found)| {
                    self.symbol_kind_in(found_file, found) == Some(SymbolKind::Function)
                })
                .or_else(|| {
                    let (target, declared) = self.import_bindings.get(file)?.get(path)?;
                    let (target, declared) = self.declaring_site(target, declared);
                    self.lookup_in_package(&target, &declared)
                })?;
            return Some(found);
        };
        let _ = scope;
        if self.names_inline_modules_only(file, module) {
            return self
                .lookup_in_package(file, name)
                .filter(|(found_file, found)| {
                    self.symbol_kind_in(found_file, found) == Some(SymbolKind::Function)
                });
        }
        if let RustModulePlace::Unique(module_file) = self.rust_exact_module(file, module) {
            let (decl_file, decl_name) = self.declaring_site(&module_file, name);
            return self
                .lookup_in_package(&decl_file, &decl_name)
                .filter(|(found_file, found)| {
                    self.symbol_kind_in(found_file, found) == Some(SymbolKind::Function)
                });
        }
        let owner = module.rsplit("::").next()?;
        if owner.starts_with(|ch: char| ch.is_ascii_uppercase()) {
            if let Some(found) = self.unique_type_method(LangFamily::Rust, owner, name) {
                return Some(found);
            }
            if let Some(hits) =
                self.type_methods
                    .get(&(LangFamily::Rust, owner.to_string(), name.to_string()))
            {
                if let Some(picked) =
                    self.rust_pick_method_for_type_path(file, scope, module, name, hits)
                {
                    return Some(picked);
                }
            }
        }
        None
    }

    /// The nominal type a call to the function `(callee_file, callee)` yields
    /// at a call site in `file`, or `None` unless it names one indexed type.
    pub(super) fn rust_function_value_type(
        &self,
        file: &str,
        callee_file: &str,
        callee: &str,
        unwrapped: bool,
    ) -> Option<String> {
        let written = self
            .return_types
            .get(&(callee_file.to_string(), callee.to_string()))?;
        let value = if unwrapped {
            devmap_extract::rustsig::peel_result_or_option(written)
                .or_else(|| devmap_extract::rustsig::value_type(written, true))?
        } else {
            devmap_extract::rustsig::value_type(written, false)?
        };
        let mut nominal = Self::admissible_nominal_type_for(Some(LangFamily::Rust), value)?;
        if nominal == "Self" {
            nominal = self.declaring_type_of(callee_file, callee)?.to_string();
        }
        (self.unique_indexed_type(LangFamily::Rust, &nominal)
            || self.unique_indexed_trait(&nominal)
            || self.names_one_type_in_both(file, callee_file, &nominal)
            || (!value.contains("::")
                && self.rust_names_same_type_in_crate(file, callee_file, callee, &nominal)))
        .then_some(nominal)
    }

    /// Raw written return type of a resolved Rust function or associated
    /// function `(callee_file, callee)`, with standalone `Self` substituted by
    /// its declaring type. Preserves `Result`, `Option`, and `RUST_PRELUDE_TYPES`.
    fn rust_fn_raw_return_type(&self, callee_file: &str, callee: &str) -> Option<String> {
        let written = self
            .return_types
            .get(&(callee_file.to_string(), callee.to_string()))?
            .trim();
        if written.is_empty() {
            return None;
        }
        let substituted = match self.declaring_type_of(callee_file, callee) {
            Some(owner) => devmap_extract::rustsig::substitute_self(written, owner),
            None => written.to_string(),
        };
        Some(substituted)
    }

    /// Raw written return type of calling `method` on Rust type `base_type`,
    /// following `Deref` targets, trait default methods, and unique blanket
    /// impls, with standalone `Self` substituted by the declaring type.
    pub(super) fn rust_method_raw_return_type(
        &self,
        file: &str,
        scope: Option<&str>,
        base_type: &str,
        method: &str,
    ) -> Option<String> {
        let bare_base = base_type.rsplit("::").next().unwrap_or(base_type);
        let mut current_type = bare_base.to_string();
        let mut callee_hit = None;
        for hop in 0..=Self::RUST_DEREF_HOPS {
            let key = (LangFamily::Rust, current_type.clone(), method.to_string());
            if let Some(hits) = self.type_methods.get(&key) {
                callee_hit = match hits.as_slice() {
                    [(target_file, target_sym)] => Some((
                        target_file.clone(),
                        target_sym.clone(),
                        current_type.clone(),
                    )),
                    _ => self
                        .rust_pick_method_for_type_path(
                            file,
                            scope,
                            if hop == 0 { base_type } else { &current_type },
                            method,
                            hits,
                        )
                        .map(|(f, s)| (f, s, current_type.clone())),
                };
                break;
            }
            if let Some((found_file, found, _)) =
                self.inherited_method(LangFamily::Rust, &current_type, method)
            {
                callee_hit = Some((found_file, found, current_type.clone()));
                break;
            }
            match self
                .rust_deref_targets
                .get(&current_type)
                .and_then(|target| target.as_ref())
            {
                Some(next) => current_type = next.clone(),
                None => break,
            }
        }
        let (callee_file, callee, owner_name) = callee_hit.or_else(|| {
            let (target_file, target_sym) = self.rust_blanket_method(file, None, scope, method)?;
            Some((
                target_file.clone(),
                target_sym.clone(),
                bare_base.to_string(),
            ))
        })?;
        let written = self.return_types.get(&(callee_file, callee))?.trim();
        if written.is_empty() {
            return None;
        }
        Some(devmap_extract::rustsig::substitute_self(
            written,
            &owner_name,
        ))
    }

    /// Raw written declared type of `field` on Rust type `owner` (following
    /// `Deref` targets), preserving container wrappers like `Result`, `Option`,
    /// and `Vec`.
    fn rust_field_raw_type_through(&self, file: &str, owner: &str, field: &str) -> Option<String> {
        let mut current = owner.to_string();
        for _ in 0..=Self::RUST_DEREF_HOPS {
            if let Some(raw) = self.declared_slot(file, &current, field).or_else(|| {
                let (owner_file, owner_name) = self.rust_struct_elsewhere(file, &current)?;
                self.declared_slot(&owner_file, &owner_name, field)
            }) {
                return Some(raw);
            }
            if let Some(ty) = self.field_type_through(file, None, &current, field) {
                return Some(ty);
            }
            current = self.rust_deref_targets.get(&current)?.clone()?;
        }
        None
    }

    /// Maximum recursion depth for nested Rust `element_of` lookups (e.g.
    /// `self.batches.par_iter().for_each(|b| for item in &b.items)`), bounding
    /// cyclic or adversarial chains.
    const MAX_RUST_ELEMENT_DEPTH: usize = 8;

    /// Element nominal type for a Rust `LocalBinding::element_of` collection
    /// chain (`ext.calls`, `self.items`, etc.). Evaluates the collection's raw
    /// type via [`Self::rust_eval_expr_raw_type`] and peels only explicit
    /// collection wrappers (`Vec`, `VecDeque`, `HashSet`, `BTreeSet`, `[T]`,
    /// `[T; N]`) through references and deref wrappers (`Arc`, `Rc`, `Box`).
    /// Look up the Rust `LocalBinding` summary in force for `(file, scope,
    /// ident)` immediately preceding `site_byte`. When `site_byte` is `None`,
    /// succeeds only if every recorded use of `(file, scope, ident)` agrees.
    fn rust_local_binding_at<'a>(
        &'a self,
        file: &str,
        scope: &str,
        ident: &str,
        site_byte: Option<usize>,
    ) -> Option<(usize, &'a super::RustLocalSummary)> {
        let timeline = self.rust_local_bindings.get(&(
            file.to_string(),
            scope.to_string(),
            ident.to_string(),
        ))?;
        if timeline.is_empty() {
            return None;
        }
        if let Some(pos) = site_byte {
            let idx = timeline.partition_point(|(start_byte, _)| *start_byte < pos);
            if idx == 0 {
                return None;
            }
            let (start_byte, ref summary) = timeline[idx - 1];
            return Some((start_byte, summary));
        }
        if timeline.len() == 1 {
            let (start_byte, ref summary) = timeline[0];
            return Some((start_byte, summary));
        }
        None
    }

    fn rust_collection_element_type(
        &self,
        file: &str,
        scope: Option<&str>,
        source_shape: &str,
        site_byte: Option<usize>,
        depth: usize,
    ) -> Option<String> {
        if depth > Self::MAX_RUST_ELEMENT_DEPTH
            || source_shape.is_empty()
            || self.family_of_file(file) != Some(LangFamily::Rust)
        {
            return None;
        }
        let elem_raw = if let Some((prefix, field)) = source_shape.rsplit_once('.') {
            if !Self::is_plain_ident(field) || prefix.is_empty() {
                return None;
            }
            let prefix_raw =
                self.rust_eval_expr_raw_type_at(file, scope, prefix, None, site_byte, depth + 1)?;
            let base_type = Self::admissible_nominal_type_for(Some(LangFamily::Rust), &prefix_raw)?;
            let slot = format!("{field}{}", devmap_extract::model::RUST_ELEMENT_SLOT);
            if let Some(elem) = self.rust_field_raw_type_through(file, &base_type, &slot) {
                elem
            } else if let Some(field_raw) =
                self.rust_field_raw_type_through(file, &base_type, field)
            {
                devmap_extract::rustsig::peel_collection_element(&field_raw)?.to_string()
            } else {
                let raw = self.rust_eval_expr_raw_type_at(
                    file,
                    scope,
                    source_shape,
                    None,
                    site_byte,
                    depth + 1,
                )?;
                devmap_extract::rustsig::peel_collection_element(&raw)?.to_string()
            }
        } else {
            // Bare identifier: respect local shadowing first.
            if let Some(s) = scope {
                if let Some((_, (declared_type, initializer, element_of))) =
                    self.rust_local_binding_at(file, s, source_shape, site_byte)
                {
                    if declared_type.is_none() && initializer.is_some() && element_of.is_none() {
                        let raw = self.rust_eval_expr_raw_type_at(
                            file,
                            scope,
                            source_shape,
                            None,
                            site_byte,
                            depth + 1,
                        )?;
                        let elem = devmap_extract::rustsig::peel_collection_element(&raw)?;
                        let nominal =
                            Self::admissible_nominal_type_for(Some(LangFamily::Rust), elem)?;
                        if nominal == "Self" {
                            return self.declaring_type_of(file, s).map(str::to_string);
                        }
                        return Some(nominal);
                    }
                }
            }
            let slot = format!("{source_shape}{}", devmap_extract::model::RUST_ELEMENT_SLOT);
            if let Some(elem) = scope
                .and_then(|s| {
                    self.declared_types
                        .get(&format!("{file}:{s}:{slot}@type"))
                        .cloned()
                })
                .or_else(|| {
                    self.declared_types
                        .get(&format!("{file}:{slot}@type"))
                        .cloned()
                })
            {
                elem
            } else {
                let raw = self.rust_eval_expr_raw_type_at(
                    file,
                    scope,
                    source_shape,
                    None,
                    site_byte,
                    depth + 1,
                )?;
                devmap_extract::rustsig::peel_collection_element(&raw)?.to_string()
            }
        };
        let nominal = Self::admissible_nominal_type_for(Some(LangFamily::Rust), &elem_raw)?;
        if nominal == "Self" {
            return scope
                .and_then(|s| self.declaring_type_of(file, s))
                .map(str::to_string);
        }
        Some(nominal)
    }

    /// Raw written type of a plain Rust identifier used as the base of a chain
    /// or `?` expression (local binding, parameter, `self`, implicit `self`
    /// field, or resolved repo-local free function call).
    fn rust_base_ident_raw_type(
        &self,
        file: &str,
        scope: Option<&str>,
        ident: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
        site_byte: Option<usize>,
        depth: usize,
    ) -> Option<String> {
        if depth > 16 {
            return None;
        }
        if Self::receiver_is_self(ident) {
            return scope
                .and_then(|s| self.declaring_type_of(file, s))
                .map(str::to_string);
        }
        if let Some(b) = binding.filter(|b| b.name == ident) {
            if let Some(declared) = b.declared_type.as_deref() {
                let trimmed = declared.trim();
                if !trimmed.is_empty() {
                    if trimmed == "Self" {
                        return b
                            .scope
                            .as_deref()
                            .or(scope)
                            .and_then(|s| self.declaring_type_of(file, s))
                            .map(str::to_string);
                    }
                    return Some(trimmed.to_string());
                }
            }
            if let Some(from_facts) = Self::type_from_binding_facts_for(Some(LangFamily::Rust), b) {
                if from_facts == "Self" {
                    return b
                        .scope
                        .as_deref()
                        .or(scope)
                        .and_then(|s| self.declaring_type_of(file, s))
                        .map(str::to_string);
                }
                return Some(from_facts);
            }
            if let Some(from_header) = self.type_from_rust_header(file, scope, b) {
                return Some(from_header);
            }
            if let Some(source_shape) = b.element_of.as_deref() {
                if let Some(elem) = self.rust_collection_element_type(
                    file,
                    b.scope.as_deref().or(scope),
                    source_shape,
                    Some(b.start_byte),
                    depth + 1,
                ) {
                    return Some(elem);
                }
            }
            if let Some(scoped) = b.scope.as_deref().and_then(|declaring_scope| {
                self.scoped_receiver_types
                    .get(&format!("{file}:{declaring_scope}:{ident}"))
                    .cloned()
            }) {
                return Some(scoped);
            }
            return None;
        }
        if let Some(scope) = scope {
            if let Some((entry_byte, (declared_type, initializer, element_of))) =
                self.rust_local_binding_at(file, scope, ident, site_byte)
            {
                if let Some(declared) = declared_type.as_deref() {
                    let trimmed = declared.trim();
                    if matches!(trimmed, "[T]" | "Vec" | "VecDeque" | "HashSet" | "BTreeSet") {
                        if let Some(typed) = self
                            .declared_types
                            .get(&format!("{file}:{scope}:{ident}@type"))
                        {
                            return Some(typed.clone());
                        }
                    }
                    if !trimmed.is_empty() {
                        if trimmed == "Self" {
                            return self.declaring_type_of(file, scope).map(str::to_string);
                        }
                        return Some(trimmed.to_string());
                    }
                }
                if let Some(init) = initializer.as_deref() {
                    if let Some(from_init) =
                        Self::type_from_initializer_shape_for(Some(LangFamily::Rust), init)
                    {
                        if from_init == "Self" {
                            return self.declaring_type_of(file, scope).map(str::to_string);
                        }
                        return Some(from_init);
                    }
                    if let Some(from_header) =
                        self.type_from_rust_header_shape(file, Some(scope), init)
                    {
                        return Some(from_header);
                    }
                }
                if let Some(source_shape) = element_of.as_deref() {
                    return self.rust_collection_element_type(
                        file,
                        Some(scope),
                        source_shape,
                        Some(entry_byte),
                        depth + 1,
                    );
                }
                if initializer.is_some()
                    || self
                        .declared_types
                        .contains_key(&format!("{file}:{scope}:{ident}@type"))
                {
                    return None;
                }
                return self
                    .scoped_receiver_types
                    .get(&format!("{file}:{scope}:{ident}"))
                    .cloned();
            }
            if let Some(typed) = self
                .scoped_receiver_types
                .get(&format!("{file}:{scope}:{ident}"))
            {
                return Some(typed.clone());
            }
            if let Some(typed) = self
                .declared_types
                .get(&format!("{file}:{scope}:{ident}@type"))
            {
                return Some(typed.clone());
            }
            if self.scope_declares_local(file, scope, ident) {
                return None;
            }
            if let Some(member) = self.member_declared_type(file, Some(scope), ident) {
                return Some(member);
            }
            if let Some(owner) = self.declaring_type_of(file, scope) {
                if let Some(raw) = self.rust_field_raw_type_through(file, owner, ident) {
                    return Some(raw);
                }
            }
        }
        if let Some(typed) = self.receiver_types.get(&format!("{file}:{ident}")) {
            return Some(typed.clone());
        }
        if let Some(typed) = self.declared_types.get(&format!("{file}:{ident}@type")) {
            return Some(typed.clone());
        }
        if let Some(imported) = self.imported_receiver_type(file, ident) {
            return Some(imported);
        }
        // Not a value binding: check if it is a repo-local free function call.
        if Self::is_plain_ident(ident) {
            let (callee_file, callee) = self.rust_called_function(file, scope, ident)?;
            return self.rust_fn_raw_return_type(&callee_file, &callee);
        }
        None
    }

    /// Recursively evaluate the raw written Rust type of a call-result, member
    /// access, `.unwrap()`/`.expect()`/`.unwrap_or*()`, or `?` chain.
    ///
    /// Preserves `Result<T, E>`, `Option<T>`, and `RUST_PRELUDE_TYPES` so
    /// subsequent unwrap/`?` steps can peel one layer at a time and
    /// `classify_unresolved` can identify verified prelude call-results.
    /// Returns `None` for any unverified or external (`std::`, `core::`,
    /// `alloc::`) prefix so extension-trait calls stay fail-open.
    pub(super) fn rust_eval_expr_raw_type(
        &self,
        file: &str,
        scope: Option<&str>,
        expr: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
        depth: usize,
    ) -> Option<String> {
        self.rust_eval_expr_raw_type_at(
            file,
            scope,
            expr,
            binding,
            binding.map(|b| b.start_byte),
            depth,
        )
    }

    fn rust_eval_expr_raw_type_at(
        &self,
        file: &str,
        scope: Option<&str>,
        expr: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
        site_byte: Option<usize>,
        depth: usize,
    ) -> Option<String> {
        if depth > 16 || expr.is_empty() || self.family_of_file(file) != Some(LangFamily::Rust) {
            return None;
        }
        // Trailing `?` try-operator step: peel one Result/Option layer.
        if let Some(inner) = expr.strip_suffix('?') {
            if inner.is_empty() {
                return None;
            }
            // Legacy raw form `f(..)?` / `m::f(..)?`.
            if inner.ends_with(')') {
                let (callee, _) = Self::rust_call_receiver_shape(expr)?;
                if !callee.contains("::")
                    && scope.is_some_and(|s| self.scope_declares_local(file, s, &callee))
                {
                    return None;
                }
                let (callee_file, callee_id) = self.rust_called_function(file, scope, &callee)?;
                let raw = self.rust_fn_raw_return_type(&callee_file, &callee_id)?;
                return devmap_extract::rustsig::peel_result_or_option(&raw).map(str::to_string);
            }
            let raw =
                self.rust_eval_expr_raw_type_at(file, scope, inner, binding, site_byte, depth + 1)?;
            return devmap_extract::rustsig::peel_result_or_option(&raw).map(str::to_string);
        }

        // Dotted chain `prefix.member`.
        if let Some((prefix, member)) = expr.rsplit_once('.') {
            let is_tuple_index = Self::is_rust_tuple_index(member);
            if (!Self::is_plain_ident(member) && !is_tuple_index) || prefix.is_empty() {
                return None;
            }
            // Explicit Result/Option unwrapping methods peel one layer.
            if !is_tuple_index
                && matches!(
                    member,
                    "unwrap" | "expect" | "unwrap_or" | "unwrap_or_else" | "unwrap_or_default"
                )
            {
                if let Some(prefix_raw) = self.rust_eval_expr_raw_type_at(
                    file,
                    scope,
                    prefix,
                    binding,
                    site_byte,
                    depth + 1,
                ) {
                    if let Some(peeled) =
                        devmap_extract::rustsig::peel_result_or_option(&prefix_raw)
                    {
                        return Some(peeled.to_string());
                    }
                }
            }

            // Evaluate `prefix` as a value expression (variable, call, or chain).
            if let Some(prefix_raw) =
                self.rust_eval_expr_raw_type_at(file, scope, prefix, binding, site_byte, depth + 1)
            {
                // Keep `strip_outer_generic_args` strict: container wrappers
                // like `Result`, `Option`, `Vec` never implicitly unwrap to `T`.
                let base_type =
                    Self::admissible_nominal_type_for(Some(LangFamily::Rust), &prefix_raw)?;
                if let Some(field_raw) = self.rust_field_raw_type_through(file, &base_type, member)
                {
                    return Some(field_raw);
                }
                if is_tuple_index {
                    return None;
                }
                return self.rust_method_raw_return_type(file, scope, &base_type, member);
            }

            if is_tuple_index {
                return None;
            }

            // Static associated function (`Type::f`, `crate::Type::f`, `Self::f`)
            // or module-qualified free function (`mod::f`).
            if !prefix.contains('.') && !prefix.ends_with('?') {
                let valid_path = prefix.split("::").all(Self::is_plain_ident);
                if valid_path {
                    if prefix == "Self" {
                        let owner = self.declaring_type_of(file, scope?)?.to_string();
                        return self.rust_method_raw_return_type(file, scope, &owner, member);
                    }
                    let is_type_path = prefix
                        .rsplit("::")
                        .next()
                        .is_some_and(|tail| tail.starts_with(|ch: char| ch.is_ascii_uppercase()));
                    if is_type_path {
                        return self.rust_method_raw_return_type(file, scope, prefix, member);
                    }
                    let path = format!("{prefix}::{member}");
                    let (callee_file, callee_id) = self.rust_called_function(file, scope, &path)?;
                    return self.rust_fn_raw_return_type(&callee_file, &callee_id);
                }
            }
            return None;
        }

        // Base identifier (variable, parameter, `self`, or bare free function).
        self.rust_base_ident_raw_type(file, scope, expr, binding, site_byte, depth)
    }

    /// Nominal user type for a Rust call-result or chain after any explicit
    /// `.unwrap()`/`.expect()`/`.unwrap_or*()`/`?` peeling, keeping
    /// `strip_outer_generic_args` strict for container wrappers.
    pub(super) fn rust_call_or_chain_nominal_type(
        &self,
        file: &str,
        scope: Option<&str>,
        expr: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
    ) -> Option<String> {
        let raw = self.rust_eval_expr_raw_type(file, scope, expr, binding, 0)?;
        Self::admissible_nominal_type_for(Some(LangFamily::Rust), &raw)
    }

    /// Verified `RUST_PRELUDE_TYPES` outer type name (such as `Result`,
    /// `Option`, `String`, `Vec`) for a Rust call-result or chained receiver.
    ///
    /// Strictly excludes direct typed value bindings (`receiver == root` where
    /// `root` is a local/value binding), keeping PR #564 separate.
    pub(super) fn rust_call_or_chain_prelude_type(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
    ) -> Option<String> {
        let raw = self.rust_eval_expr_raw_type(file, scope, receiver, binding, 0)?;
        let outer = devmap_extract::rustsig::outer_type_name(&raw)?;
        crate::builtins::is_prelude_type(LangFamily::Rust, outer).then(|| outer.to_string())
    }

    /// A Rust receiver typed `T`, where `T` is a generic parameter of the
    /// calling fn: the one trait that bounds it (`fn f<T: Render>(t: &T)`), so
    /// the call reaches that trait's declaration of the method. A generic with
    /// no usable bound, or several, is no type at all — `None`, rather than
    /// letting a struct elsewhere that happens to be called `T` answer.
    /// Any other type, and every other family, passes through unchanged.
    pub(super) fn rust_generic_receiver_type(
        &self,
        file: &str,
        family: LangFamily,
        caller: Option<&str>,
        ty: String,
    ) -> Option<String> {
        use devmap_extract::rustsig::{generic_param, parse_header, GenericParam};
        if family != LangFamily::Rust {
            return Some(ty);
        }
        let Some(header) = caller
            .and_then(|caller| {
                self.rust_signatures
                    .get(&(file.to_string(), caller.to_string()))
            })
            .filter(|signature| signature.contains('<'))
            .and_then(|signature| parse_header(signature))
        else {
            return Some(ty);
        };
        match generic_param(&header, &ty) {
            GenericParam::NotDeclared => Some(ty),
            GenericParam::OneTrait(bound) => Some(bound.to_string()),
            GenericParam::Other => None,
        }
    }

    /// Whether exactly one indexed Rust declaration of this name exists and it
    /// is a trait: what `-> impl Render` / `-> Box<dyn Render>` names. A name
    /// that is a trait in one crate and a struct in another is not one.
    pub(super) fn unique_indexed_trait(&self, name: &str) -> bool {
        let mut rust = self.symbol_index.get(name).into_iter().flatten().filter(
            |(_, kind, candidate_family, _)| {
                LangFamily::Rust.admits(*candidate_family)
                    && matches!(
                        kind,
                        SymbolKind::Class
                            | SymbolKind::Struct
                            | SymbolKind::Enum
                            | SymbolKind::Interface
                            | SymbolKind::Trait
                    )
            },
        );
        matches!(
            (rust.next(), rust.next()),
            (Some((_, SymbolKind::Trait, _, _)), None)
        )
    }

    /// The type a Rust binding has according to a **function header** in the
    /// corpus — the half of binder typing one file cannot do alone, because
    /// the function is usually declared in another file. The extractor states
    /// the shape (see `devmap_extract::rustlocal`); this reads the header.
    ///
    /// * `T::f()` / `T::f()?`: `T` when every indexed `T::f` is declared to
    ///   return `Self` or `T` — through a `Result`/`Option` only when the call
    ///   was unwrapped, because a `Result<T>` is not a `T`. With no `T::new`
    ///   indexed, an un-unwrapped `T::new()` keeps the reading the
    ///   initializer shape always gave it.
    /// * `|f|k|p`: parameter `p` of the closure type `f` declares for its
    ///   argument `k`. `f` is bound only as this file binds it — its own
    ///   lexical scope or a `use` — never by a corpus-wide name match, which
    ///   would type the closure by some other crate's `f`.
    pub(super) fn type_from_rust_header(
        &self,
        file: &str,
        scope: Option<&str>,
        binding: &devmap_extract::model::LocalBinding,
    ) -> Option<String> {
        let shape = binding.initializer.as_deref()?;
        self.type_from_rust_header_shape(file, scope, shape)
    }

    fn type_from_rust_header_shape(
        &self,
        file: &str,
        scope: Option<&str>,
        shape: &str,
    ) -> Option<String> {
        use devmap_extract::rustsig;
        if let Some(closure) = shape.strip_prefix('|') {
            let mut parts = closure.split('|');
            let (callee, arg, param) = (parts.next()?, parts.next()?, parts.next()?);
            let (arg, param): (usize, usize) = (arg.parse().ok()?, param.parse().ok()?);
            let (callee_file, callee_identity) = self
                .lexical_target(file, LangFamily::Rust, scope, callee)
                .map(|identity| (file.to_string(), identity))
                .or_else(|| {
                    let (target_file, target_symbol) =
                        self.import_bindings.get(file)?.get(callee)?;
                    let (target_file, target_symbol) =
                        self.declaring_site(target_file, target_symbol);
                    self.lookup_in_package(&target_file, &target_symbol)
                })?;
            let header = self.rust_signatures.get(&(callee_file, callee_identity))?;
            let header = rustsig::parse_header(header)?;
            return Self::admissible_nominal_type_for(
                Some(LangFamily::Rust),
                rustsig::closure_parameter(&header, arg, param)?,
            );
        }
        if let Some(access) = shape.strip_suffix(devmap_extract::model::RUST_VALUE_OF) {
            return self.rust_container_value_type(file, scope, access, None, true);
        }
        // `{chain}.upgrade()?`: a `Weak<T>` field or binding upgraded and
        // unwrapped. Not a function's value, so not a header question.
        if let Some(chain) = shape
            .strip_suffix("()?")
            .and_then(|call| call.strip_suffix(devmap_extract::model::RUST_WEAK_UPGRADE))
        {
            return self.rust_weak_upgrade_target(file, scope, chain);
        }
        // `{chain}.clone()`: a local bound to a clone of a plain path has the
        // path's type, because `Clone::clone` returns `Self`.
        if let Some(chain) = shape.strip_suffix(devmap_extract::model::RUST_CLONE_OF) {
            if chain.is_empty() || !chain.split('.').all(Self::is_plain_ident) {
                return None;
            }
            if Self::receiver_is_self(chain) {
                return self.declaring_type_of(file, scope?).map(str::to_string);
            }
            return self.receiver_type_for(file, scope, chain, None);
        }
        let (call, unwrapped) = match shape.strip_suffix("()?") {
            Some(call) => (call, true),
            None => (shape.strip_suffix("()")?, false),
        };
        // `f()?` / `m::f()?` — a free function's value, not an associated
        // function's. The last path segment before the name is a module (or
        // absent) rather than a capitalised type.
        let names_a_type = call.rsplit_once("::").is_some_and(|(owner, _)| {
            owner
                .rsplit("::")
                .next()
                .is_some_and(|last| last.starts_with(|ch: char| ch.is_ascii_uppercase()))
        });
        if !names_a_type {
            if !call.contains("::")
                && scope.is_some_and(|scope| self.scope_declares_local(file, scope, call))
            {
                return None;
            }
            let (callee_file, callee) = self.rust_called_function(file, scope, call)?;
            return self.rust_function_value_type(file, &callee_file, &callee, unwrapped);
        }
        let (written_type, function) = call.split_once("::")?;
        if !Self::is_plain_ident(written_type) || !Self::is_plain_ident(function) {
            return None;
        }
        let type_name = if written_type == "Self" {
            self.declaring_type_of(file, scope?)?.to_string()
        } else {
            written_type.to_string()
        };
        let Some(hits) =
            self.type_methods
                .get(&(LangFamily::Rust, type_name.clone(), function.to_string()))
        else {
            if function == "new" && !unwrapped {
                return Some(type_name);
            }
            if function == "default" && !unwrapped {
                return self.rust_visible_default_type(file, &type_name);
            }
            return None;
        };
        let every_hit_returns_it = hits.iter().all(|(hit_file, hit_identity)| {
            self.rust_signatures
                .get(&(hit_file.clone(), hit_identity.clone()))
                .and_then(|header| rustsig::parse_header(header))
                .is_some_and(|header| rustsig::returns_type(&header, &type_name, unwrapped))
        });
        (!hits.is_empty() && every_hit_returns_it).then_some(type_name)
    }

    /// Whether `type_name` names a visible indexed Rust concrete type (`Struct`
    /// or `Enum`) from `file` for the unindexed `T::default()` (`#[derive(Default)]`)
    /// fallback. Rejects non-local/external imports and non-type symbols.
    fn rust_visible_default_type(&self, file: &str, type_name: &str) -> Option<String> {
        if self.names_a_non_local_import(file, type_name) {
            return None;
        }
        if let Some((target_file, original)) = self
            .import_bindings
            .get(file)
            .and_then(|bindings| bindings.get(type_name))
        {
            let target_name = if !original.is_empty() && original != "*" {
                original.as_str()
            } else {
                type_name
            };
            let visible = self.symbol_index.get(target_name).is_some_and(|entries| {
                entries.iter().any(|(path, kind, family, identity)| {
                    path == target_file
                        && *family == LangFamily::Rust
                        && matches!(kind, SymbolKind::Struct | SymbolKind::Enum)
                        && self.candidate_is_visible_from(LangFamily::Rust, file, path, identity)
                })
            });
            return visible.then(|| target_name.to_string());
        }
        let visible = self.symbol_index.get(type_name).is_some_and(|entries| {
            entries.iter().any(|(path, kind, family, identity)| {
                *family == LangFamily::Rust
                    && matches!(kind, SymbolKind::Struct | SymbolKind::Enum)
                    && self.candidate_is_visible_from(LangFamily::Rust, file, path, identity)
            })
        });
        visible.then(|| type_name.to_string())
    }

    /// Walks a structured `ReceiverChainKind::ValueChain` (`ctx.engine`,
    /// `this.engine.clock`, `new ServiceBuilder().client.getStore()`) through
    /// typed steps: [`Self::field_type_through`] for fields,
    /// [`Self::method_return_nominal_type`] for method calls, and direct
    /// nominal typing for constructors. Falls back to `segments` field walking
    /// for legacy chains whose `steps` are empty. Returns `None` for
    /// `TypeQualifier` chains so package/namespace-qualified static calls
    /// resolve directly against their target type.
    pub(super) fn resolve_structured_receiver_chain(
        &self,
        file: &str,
        scope: Option<&str>,
        chain: &devmap_extract::model::ReceiverChain,
        binding: Option<&devmap_extract::model::LocalBinding>,
    ) -> Option<String> {
        use devmap_extract::model::{ReceiverChainKind, ReceiverChainStepKind};

        if chain.kind != ReceiverChainKind::ValueChain {
            return None;
        }
        if !chain.steps.is_empty() {
            let family = self.family_of_file(file)?;
            let (first, rest) = chain.steps.split_first()?;
            let mut remaining = rest;
            let mut current = match first.kind {
                ReceiverChainStepKind::Constructor => {
                    Self::admissible_nominal_type_for(Some(family), &first.name)?
                }
                ReceiverChainStepKind::Root => {
                    if Self::receiver_is_self(&first.name)
                        || (family == LangFamily::Php && first.name == "static")
                    {
                        scope
                            .and_then(|s| self.declaring_type_of(file, s))?
                            .to_string()
                    } else if let Some(ty) = self.receiver_type_for(
                        file,
                        scope,
                        &first.name,
                        binding.filter(|b| b.name == first.name),
                    ) {
                        ty
                    } else if family == LangFamily::JsTs
                        && rest
                            .first()
                            .is_some_and(|step| step.kind == ReceiverChainStepKind::MethodCall)
                    {
                        let shape = format!("{}.{}", first.name, rest[0].name);
                        let (callee_file, callee) =
                            self.resolve_factory_callee(family, file, scope, &shape)?;
                        let written = self.return_types.get(&(callee_file, callee))?.trim();
                        let ty = Self::admissible_nominal_type_for(Some(family), written)?;
                        remaining = &rest[1..];
                        ty
                    } else if !rest.is_empty()
                        && first.name.starts_with(|c: char| c.is_ascii_uppercase())
                    {
                        // Static type root for chains like `ServiceBuilder.create().save()`
                        // or `ServiceBuilder::create()->save()`.
                        Self::admissible_nominal_type_for(Some(family), &first.name)?
                    } else {
                        return None;
                    }
                }
                ReceiverChainStepKind::MethodCall => {
                    let from_owner = scope
                        .and_then(|s| self.declaring_type_of(file, s))
                        .and_then(|owner| {
                            self.method_return_nominal_type(family, file, scope, owner, &first.name)
                        });
                    if let Some(ty) = from_owner {
                        ty
                    } else {
                        let (callee_file, callee) =
                            self.resolve_factory_callee(family, file, scope, &first.name)?;
                        let written = self.return_types.get(&(callee_file, callee))?.trim();
                        Self::admissible_nominal_type_for(Some(family), written)?
                    }
                }
                ReceiverChainStepKind::Field => return None,
            };

            for step in remaining {
                current = match step.kind {
                    ReceiverChainStepKind::Field => {
                        let field_ty = self.field_type_through(file, scope, &current, &step.name);
                        if field_ty.is_some() {
                            field_ty?
                        } else if family == LangFamily::Ruby {
                            // Ruby zero-arg method calls share syntax with property
                            // accesses (`obj.get_store.save`). When both a field and a
                            // method share a name, `field_type_through` above wins for
                            // `Field` hops while `MethodCall` hops only consult methods.
                            self.method_return_nominal_type(
                                family, file, scope, &current, &step.name,
                            )?
                        } else {
                            return None;
                        }
                    }
                    ReceiverChainStepKind::MethodCall => {
                        self.method_return_nominal_type(family, file, scope, &current, &step.name)?
                    }
                    ReceiverChainStepKind::Constructor => {
                        Self::admissible_nominal_type_for(Some(family), &step.name)?
                    }
                    ReceiverChainStepKind::Root => return None,
                };
            }
            return Some(current);
        }

        if chain.segments.len() < 2 {
            return None;
        }
        let (root, fields) = chain.segments.split_first()?;
        let mut current = if Self::receiver_is_self(root) {
            scope
                .and_then(|s| self.declaring_type_of(file, s))?
                .to_string()
        } else {
            self.receiver_type_for(file, scope, root, binding.filter(|b| b.name == *root))?
        };
        for field in fields {
            current = self.field_type_through(file, scope, &current, field)?;
        }
        Some(current)
    }

    /// Walks C++ (`ctx->engine`) and PHP (`$ctx->engine`, `$this?->engine`)
    /// arrow-separated field chains through [`Self::field_type_through`].
    fn resolve_arrow_receiver_chain(
        &self,
        file: &str,
        scope: Option<&str>,
        chain: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
    ) -> Option<String> {
        let mut segments = Vec::new();
        for part in chain.split("?->") {
            for sub in part.split("->") {
                let seg = sub.trim();
                if seg.is_empty() {
                    return None;
                }
                segments.push(seg);
            }
        }
        if segments.len() < 2 {
            return None;
        }
        let (root, fields) = segments.split_first()?;
        let mut current = if Self::receiver_is_self(root) {
            scope
                .and_then(|s| self.declaring_type_of(file, s))?
                .to_string()
        } else {
            self.receiver_type_for(file, scope, root, binding.filter(|b| b.name == *root))?
        };
        for field in fields {
            let member = field.trim_start_matches('$');
            if !Self::is_plain_ident(member) {
                return None;
            }
            current = self.field_type_through(file, scope, &current, field)?;
        }
        Some(current)
    }

    /// Evaluates the nominal receiver type of a dotted member access or method
    /// chain: `root.step1.step2`, `Builder.new.with_x`, or Rust constructor
    /// chains like `Client::new().send()` (`Client.new`) and
    /// `crate_a::Client::new().send()` (`crate_a::Client.new`).
    pub(super) fn resolve_chained_receiver_type(
        &self,
        file: &str,
        scope: Option<&str>,
        chain: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
    ) -> Option<String> {
        let family = self.family_of_file(file)?;
        if family == LangFamily::Rust {
            if let Some(ty) = self.rust_call_or_chain_nominal_type(file, scope, chain, binding) {
                return Some(ty);
            }
        }
        let (prefix, raw_member) = Self::split_last_member(chain)?;
        let (member, is_call) = if family == LangFamily::JsTs {
            match Self::called_receiver(raw_member) {
                Some(callee) => (callee, true),
                None => (raw_member, false),
            }
        } else {
            (raw_member, false)
        };
        let is_tuple_index = family == LangFamily::Rust && Self::is_rust_tuple_index(member);
        if !Self::is_plain_ident(member) && !is_tuple_index {
            return None;
        }
        let root = Self::path_root(prefix);
        if let Some(base_type) =
            self.receiver_type_for(file, scope, prefix, binding.filter(|b| b.name == root))
        {
            // 1. Check if member is a declared field on base_type (skipped when
            //    `()` marks an explicit call so a field cannot shadow a method).
            if !is_call {
                if let Some(field_type) = self.field_type_through(file, scope, &base_type, member) {
                    return Some(field_type);
                }
            }
            if is_tuple_index {
                return None;
            }

            // 2. Check if member is a method on base_type
            if let Some(ty) =
                self.method_return_nominal_type(family, file, scope, &base_type, member)
            {
                return Some(ty);
            }
            if family == LangFamily::JsTs {
                return self.evaluate_ts_fluent_chain(file, scope, chain, binding);
            }
            return None;
        }
        if is_tuple_index {
            return None;
        }

        // Namespace-rooted TypeScript factory chain: `z.string().regex(...)` or
        // `z.object(...).partial()` where `z` is a namespace import or
        // re-exported namespace rather than a typed value.
        if family == LangFamily::JsTs && Self::is_plain_ident(prefix) {
            if let Some((callee_file, callee)) =
                self.resolve_factory_callee(family, file, scope, &format!("{prefix}.{member}"))
            {
                if let Some(written) = self.return_types.get(&(callee_file, callee)) {
                    if let Some(ty) =
                        Self::admissible_nominal_type_for(Some(family), written.trim())
                    {
                        return Some(ty);
                    }
                }
            }
        }

        // Multi-step TypeScript fluent chain fallback (`z.string().min().max()`,
        // `z.core.string().min()`, `z.object().nullable().refine()`).
        if family == LangFamily::JsTs {
            if let Some(ty) = self.evaluate_ts_fluent_chain(file, scope, chain, binding) {
                return Some(ty);
            }
        }

        // Rust constructor / associated function prefix: `Client::new().send()`
        // (`Client.new`) or `crate_a::Client::new().send()` (`crate_a::Client.new`).
        // Arbitrary path chains without a known constructor or method return
        // type abstain because `method_return_nominal_type` requires an indexed
        // method with a written return type.
        if family == LangFamily::Rust && !prefix.contains('.') {
            let valid_type_path = prefix.split("::").all(Self::is_plain_ident)
                && prefix
                    .rsplit("::")
                    .next()
                    .is_some_and(|tail| tail.starts_with(|ch: char| ch.is_ascii_uppercase()));
            if valid_type_path {
                let base_type = if prefix == "Self" {
                    self.declaring_type_of(file, scope?)?.to_string()
                } else {
                    prefix.to_string()
                };
                return self.method_return_nominal_type(family, file, scope, &base_type, member);
            }
        }
        None
    }

    /// Split the rightmost `.`, `->`, or `?->` member access off a receiver
    /// chain (`a.b.c` -> `("a.b", "c")`, `$this->a->b` -> `("$this->a", "b")`).
    fn split_last_member(chain: &str) -> Option<(&str, &str)> {
        let dot = chain.rfind('.');
        let arrow = chain.rfind("->");
        match (dot, arrow) {
            (Some(d), Some(a)) if a > d => {
                let prefix = chain[..a].strip_suffix('?').unwrap_or(&chain[..a]);
                Some((prefix, &chain[a + 2..]))
            }
            (Some(d), _) => Some((&chain[..d], &chain[d + 1..])),
            (None, Some(a)) => {
                let prefix = chain[..a].strip_suffix('?').unwrap_or(&chain[..a]);
                Some((prefix, &chain[a + 2..]))
            }
            (None, None) => None,
        }
    }

    /// Evaluates the nominal return type of calling `method` on `base_type`.
    /// Handles builder patterns where the method returns `Self`, `&mut Self`,
    /// or `this` by propagating `base_type`.
    pub(super) fn method_return_nominal_type(
        &self,
        family: LangFamily,
        file: &str,
        scope: Option<&str>,
        base_type: &str,
        method: &str,
    ) -> Option<String> {
        if family == LangFamily::Kotlin
            && base_type == "String"
            && Self::kotlin_stdlib_string_method(method)
        {
            return Some("String".to_string());
        }
        let bare_base = base_type.rsplit("::").next().unwrap_or(base_type);
        let key = (family, bare_base.to_string(), method.to_string());
        let (callee_file, callee) = if let Some(hits) = self.type_methods.get(&key) {
            match hits.as_slice() {
                [(target_file, target_sym)] => (target_file.clone(), target_sym.clone()),
                _ if family == LangFamily::Rust => {
                    self.rust_pick_method_for_type_path(file, scope, base_type, method, hits)?
                }
                _ => return None, // ambiguous methods abstain
            }
        } else if let Some((found_file, found, _)) =
            self.inherited_method(family, bare_base, method)
        {
            (found_file, found)
        } else if family == LangFamily::Rust {
            let (target_file, target_sym) = self.rust_blanket_method(file, None, scope, method)?;
            (target_file.clone(), target_sym.clone())
        } else {
            return None;
        };

        let written = self
            .return_types
            .get(&(callee_file.clone(), callee.clone()))?;
        let written = written.trim();

        // Builder pattern: method returns Self / &mut Self / this
        if written == "Self"
            || written == "&Self"
            || written == "&mut Self"
            || written == "mut Self"
            || written == "this"
            || written.starts_with("Self<")
        {
            return Some(bare_base.to_string());
        }

        // Rust signature value unwrapping
        if family == LangFamily::Rust {
            if let Some(val) = devmap_extract::rustsig::value_type(written, false) {
                if val == "Self" {
                    return Some(bare_base.to_string());
                }
                if let Some(nominal) =
                    Self::admissible_nominal_type_for(Some(LangFamily::Rust), val)
                {
                    if nominal == "Self" {
                        return Some(bare_base.to_string());
                    }
                    return Some(nominal);
                }
            }
        }

        let mut nominal = Self::admissible_nominal_type_for(Some(family), written)?;
        if nominal == "Self" {
            nominal = bare_base.to_string();
        }
        Some(nominal)
    }

    /// Fluent-chain-only variant of [`Self::method_return_nominal_type`] for
    /// TypeScript builder methods whose written return type is `this` or an
    /// indexed parameterized nominal type (`ZodNullable<this>`,
    /// `ZodFunction<Args, Out>`).
    fn ts_fluent_method_return_nominal_type(
        &self,
        file: &str,
        scope: Option<&str>,
        base_type: &str,
        method: &str,
    ) -> Option<String> {
        if let Some(nominal) =
            self.method_return_nominal_type(LangFamily::JsTs, file, scope, base_type, method)
        {
            return Some(nominal);
        }
        let bare_base = base_type.rsplit("::").next().unwrap_or(base_type);
        let key = (LangFamily::JsTs, bare_base.to_string(), method.to_string());
        let (callee_file, callee) = if let Some(hits) = self.type_methods.get(&key) {
            match hits.as_slice() {
                [(target_file, target_sym)] => (target_file.clone(), target_sym.clone()),
                _ => return None,
            }
        } else if let Some((found_file, found, _)) =
            self.inherited_method(LangFamily::JsTs, bare_base, method)
        {
            (found_file, found)
        } else {
            return None;
        };
        let written = self.return_types.get(&(callee_file, callee))?.trim();
        self.ts_admissible_nominal_return_type(written, Some(bare_base))
    }

    /// Maximum segments evaluated in a single TypeScript fluent expression
    /// chain (`z.string().min().max().regex()`).
    const TS_FLUENT_CHAIN_MAX_STEPS: usize = 32;

    /// Builtin / standard-library TypeScript container and utility generics
    /// whose outer name must never be treated as a user nominal builder type.
    const TS_NON_NOMINAL_GENERICS: &'static [&'static str] = &[
        "Array",
        "ReadonlyArray",
        "Set",
        "ReadonlySet",
        "Map",
        "ReadonlyMap",
        "WeakMap",
        "WeakSet",
        "Promise",
        "PromiseLike",
        "Record",
        "Partial",
        "Required",
        "Readonly",
        "Pick",
        "Omit",
        "Exclude",
        "Extract",
        "NonNullable",
        "ReturnType",
        "Parameters",
        "InstanceType",
        "Awaited",
        "Iterable",
        "AsyncIterable",
        "Iterator",
        "Generator",
        "AsyncGenerator",
    ];

    /// Extracts an admissible TypeScript nominal type from a written return
    /// type, handling `this` builder propagation, transparent TS wrappers
    /// (`T | null`, `Readonly<T>`), and indexed parameterized nominal types
    /// (`ZodNullable<this>`, `ZodObject<T>`, `ZodFunction<Args, Out>`) while
    /// refusing builtin container/utility generics (`Promise<T>`, `Array<T>`,
    /// `Map<K, V>`).
    pub(super) fn ts_admissible_nominal_return_type(
        &self,
        written: &str,
        current_base: Option<&str>,
    ) -> Option<String> {
        let trimmed = written.trim();
        if trimmed == "this" {
            return current_base.map(str::to_string);
        }
        if let Some(nominal) = Self::admissible_nominal_type_for(Some(LangFamily::JsTs), trimmed) {
            return Some(nominal);
        }
        let s = Self::strip_type_prefixes(trimmed);
        let s = Self::normalize_ts_nominal_wrappers(s)?;
        let open = s.find('<')?;
        if !s.ends_with('>') || s.contains('*') {
            return None;
        }
        let mut depth = 0usize;
        for (idx, ch) in s[open..].char_indices() {
            match ch {
                '<' => depth += 1,
                '>' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 && open + idx + 1 != s.len() {
                        return None;
                    }
                }
                _ => {}
            }
        }
        if depth != 0 {
            return None;
        }
        let outer = s[..open].trim();
        let bare = outer.rsplit('.').next()?.trim();
        if !Self::is_plain_ident(bare) || Self::TS_NON_NOMINAL_GENERICS.contains(&bare) {
            return None;
        }
        let indexed_nominal = self.symbol_index.get(bare).is_some_and(|hits| {
            hits.iter().any(|(_, kind, fam, _)| {
                *fam == LangFamily::JsTs
                    && matches!(kind, SymbolKind::Class | SymbolKind::Interface)
            })
        });
        indexed_nominal.then(|| bare.to_string())
    }

    /// Evaluates a TypeScript fluent expression chain of arbitrary bounded
    /// length (`z.string().min().max()`, `z.core.string().min()`,
    /// `z.object().nullable().refine()`, `z.function().input()`, or
    /// value-rooted `schema.min().max()`), enforcing a nominal type check at
    /// every step and abstaining immediately when any step lacks nominal
    /// return-type evidence.
    pub(super) fn evaluate_ts_fluent_chain(
        &self,
        file: &str,
        scope: Option<&str>,
        chain: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
    ) -> Option<String> {
        let mut segments: Vec<(&str, bool)> = Vec::new();
        for raw in chain.split('.') {
            let (name, is_call) = match Self::called_receiver(raw) {
                Some(callee) => (callee, true),
                None => (raw, false),
            };
            if !Self::is_plain_ident(name) {
                return None;
            }
            segments.push((name, is_call));
            if segments.len() > Self::TS_FLUENT_CHAIN_MAX_STEPS {
                return None;
            }
        }
        if segments.len() < 2 {
            return None;
        }

        let root_name = segments[0].0;
        let root_shadowed = binding.is_some_and(|b| b.name == root_name)
            || scope.is_some_and(|s| self.scope_shadows(LangFamily::JsTs, file, s, root_name));

        // 1. Determine the starting nominal type and the first remaining step.
        let mut start: Option<(String, usize)> = None;

        // 1a. Value-rooted chain (`this.builder.step`, `schema.min.max`).
        if Self::receiver_is_self(root_name) {
            if let Some(owner) = scope.and_then(|s| self.declaring_type_of(file, s)) {
                start = Some((owner.to_string(), 1));
            }
        } else if let Some(base_ty) = self.receiver_type_for(
            file,
            scope,
            root_name,
            binding.filter(|b| b.name == root_name),
        ) {
            start = Some((base_ty, 1));
        }

        // 1b. Namespace-rooted factory call (`z.string()`, `z.core.string()`):
        // walk 1+ namespace segments over `ts_export_graph` to locate the
        // factory function and seed the chain with its nominal return type.
        if start.is_none() && !root_shadowed {
            for ns_len in 1..segments.len() {
                if segments[..ns_len].iter().any(|(_, is_call)| *is_call) {
                    break;
                }
                let ns_prefix: String = segments[..ns_len]
                    .iter()
                    .map(|(seg, _)| *seg)
                    .collect::<Vec<_>>()
                    .join(".");
                let factory_name = segments[ns_len].0;
                if let Some((callee_file, callee)) = self.ts_export_graph_resolve_receiver_member(
                    file,
                    scope,
                    &ns_prefix,
                    factory_name,
                ) {
                    if let Some(written) = self.return_types.get(&(callee_file, callee)) {
                        if let Some(ty) =
                            self.ts_admissible_nominal_return_type(written.trim(), None)
                        {
                            start = Some((ty, ns_len + 1));
                            break;
                        }
                    }
                }
            }
        }

        // 1c. Bare imported or same-file factory root (`string().min().max()`).
        if start.is_none() && !root_shadowed {
            if let Some((callee_file, callee)) =
                self.resolve_factory_callee(LangFamily::JsTs, file, scope, root_name)
            {
                if let Some(written) = self.return_types.get(&(callee_file, callee)) {
                    if let Some(ty) = self.ts_admissible_nominal_return_type(written.trim(), None) {
                        start = Some((ty, 1));
                    }
                }
            }
        }

        let (mut current, next_idx) = start?;

        // 2. Propagate nominal types across every remaining fluent step.
        for &(member, is_call) in &segments[next_idx..] {
            if !is_call {
                if let Some(field_ty) = self.field_type_through(file, scope, &current, member) {
                    current = field_ty;
                    continue;
                }
            }
            current = self.ts_fluent_method_return_nominal_type(file, scope, &current, member)?;
        }

        Some(current)
    }

    /// `root.field` or `root->field` with exactly one hop of plain identifiers
    /// — the shape `w.Priority.valid()`, `h.engine.tick()`, and
    /// `$this->engine->tick()` need. Deeper chains and `::` paths are refused:
    /// those need inference this resolver does not do (or are peeled by
    /// [`Self::resolve_chained_receiver_type`]).
    pub(super) fn one_hop_field(receiver: &str) -> Option<(&str, &str)> {
        if receiver.contains("::") {
            return None;
        }
        let (root, field) = receiver
            .split_once('.')
            .or_else(|| receiver.split_once("?->"))
            .or_else(|| receiver.split_once("->"))?;
        if root.is_empty()
            || field.is_empty()
            || field.contains('.')
            || field.contains("->")
            || !Self::is_receiver_ident(root)
            || !Self::is_plain_ident(field)
        {
            return None;
        }
        Some((root, field))
    }

    fn is_receiver_ident(name: &str) -> bool {
        Self::is_plain_ident(name.strip_prefix('$').unwrap_or(name))
    }

    pub(super) fn is_plain_ident(name: &str) -> bool {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    /// Whether `name` is a Rust tuple-struct positional field index (`"0"`, `"1"`, ...).
    pub(super) fn is_rust_tuple_index(name: &str) -> bool {
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit())
    }

    /// Nominal type from a binding's written annotation or simple initializer.
    ///
    /// Refuses generics, trait objects, and anything that is not a single
    /// path-ending identifier — those need real inference.
    pub(super) fn type_from_binding_facts_for(
        family: Option<LangFamily>,
        binding: &devmap_extract::model::LocalBinding,
    ) -> Option<String> {
        if let Some(declared) = binding.declared_type.as_deref() {
            if let Some(ty) = Self::admissible_nominal_type_for(family, declared) {
                return Some(ty);
            }
        }
        binding
            .initializer
            .as_deref()
            .and_then(|init| Self::type_from_initializer_shape_for(family, init))
    }

    pub(super) fn type_from_initializer_shape_for(
        family: Option<LangFamily>,
        init: &str,
    ) -> Option<String> {
        let init = init.trim();
        if let Some(ty) = init.strip_suffix("::new") {
            return Self::admissible_nominal_type_for(family, ty);
        }
        if let Some(ty) = init.strip_suffix("{..}") {
            return Self::admissible_nominal_type_for(family, ty);
        }
        if let Some(ty) = init.strip_suffix("::default") {
            return Self::admissible_nominal_type_for(family, ty);
        }
        if let Some(ty) = init.strip_suffix(".default") {
            return Self::admissible_nominal_type_for(family, ty);
        }
        if let Some(ty) = init.strip_suffix("::builder") {
            return Self::admissible_nominal_type_for(family, ty);
        }
        if let Some(ty) = init.strip_suffix(".builder") {
            return Self::admissible_nominal_type_for(family, ty);
        }
        None
    }

    /// Strip outer balanced generic arguments (`Store<Postgres>` -> `Store`,
    /// `crate_a::Store::<Db>` -> `crate_a::Store`, `Client<'a>` -> `Client`).
    /// Returns `None` if `<` is unbalanced, followed by trailing tokens such as
    /// `?` or `!`, contains a Kotlin star projection `*`, or names a standard
    /// container wrapper that must never be conflated with a nominal user type.
    fn strip_outer_generic_args(s: &str) -> Option<&str> {
        let lt = s.find('<')?;
        if !s.ends_with('>') {
            return None;
        }
        let mut depth = 0usize;
        for (offset, ch) in s[lt..].char_indices() {
            match ch {
                '<' => depth += 1,
                '>' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 && lt + offset + 1 != s.len() {
                        return None;
                    }
                }
                _ => {}
            }
        }
        if depth != 0 {
            return None;
        }
        let inner = s[lt + 1..s.len() - 1].trim();
        if inner == "*" {
            return None;
        }
        let head = s[..lt].trim().trim_end_matches("::").trim();
        if head.is_empty() || head.contains(['<', '>', ',']) {
            return None;
        }
        let bare = head.rsplit("::").next()?.rsplit('.').next()?.trim();
        // Container wrappers own their own methods and must never unwrap to T
        // (see `devmap_extract::deref`) nor resolve parameterized stdlib
        // collections as nominal user types.
        const CONTAINER_WRAPPERS: &[&str] = &[
            "Vec",
            "Option",
            "Result",
            "Mutex",
            "RwLock",
            "RefCell",
            "Cell",
            "Weak",
            "weak_ptr",
            "List",
            "MutableList",
            "Map",
            "MutableMap",
            "Set",
            "MutableSet",
        ];
        if CONTAINER_WRAPPERS.contains(&bare) {
            return None;
        }
        Some(head)
    }

    /// Extract the normalized nominal type path (preserving `::` module
    /// qualifiers) from a written Rust type like `&'a mut Arc<crate_a::Store<Db>>`.
    pub(super) fn rust_nominal_type_path(raw: &str) -> Option<String> {
        let mut s = raw.trim();
        loop {
            let next = s
                .strip_prefix('&')
                .or_else(|| s.strip_prefix('*'))
                .or_else(|| s.strip_prefix("mut "))
                .or_else(|| {
                    s.strip_prefix('\'').and_then(|rest| {
                        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
                        (end > 0 && rest[end..].starts_with(char::is_whitespace))
                            .then(|| rest[end..].trim_start())
                    })
                });
            match next {
                Some(rest) => s = rest.trim_start(),
                None => break,
            }
        }
        s = devmap_extract::deref::strip_deref_transparent(s);
        let s = match s.strip_prefix("dyn ").or_else(|| s.strip_prefix("impl ")) {
            Some(bounds) => devmap_extract::rustsig::single_trait_bound(bounds)?,
            None => s,
        };
        let s = if s.contains('<') {
            Self::strip_outer_generic_args(s)?
        } else {
            s
        };
        if s.is_empty()
            || s.contains('<')
            || s.contains('>')
            || s.contains(',')
            || s.starts_with("dyn ")
            || s.starts_with("impl ")
        {
            return None;
        }
        let s = s.trim();
        (!s.is_empty() && s.split("::").all(Self::is_plain_ident)).then(|| s.to_string())
    }

    /// Strip leading references, pointers, Rust `mut` and lifetimes, and the C
    /// elaborated-type keywords and qualifiers (`const`, `struct`, `class`,
    /// `union`, `enum`), plus trailing C/C++ `*` and `&` declarator marks.
    fn strip_type_prefixes(mut s: &str) -> &str {
        loop {
            s = s.trim();
            let next = s
                .strip_prefix('&')
                .or_else(|| s.strip_prefix('*'))
                .or_else(|| {
                    ["mut", "const", "struct", "class", "union", "enum"]
                        .into_iter()
                        .find_map(|kw| {
                            s.strip_prefix(kw)
                                .filter(|rest| rest.starts_with(char::is_whitespace))
                        })
                })
                .or_else(|| {
                    s.strip_prefix('\'').and_then(|rest| {
                        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
                        (end > 0 && rest[end..].starts_with(char::is_whitespace))
                            .then(|| rest[end..].trim_start())
                    })
                });
            match next {
                Some(rest) => s = rest.trim_start(),
                None => break,
            }
        }
        s.trim_end_matches(['*', '&']).trim_end()
    }

    pub(super) fn admissible_nominal_type(raw: &str) -> Option<String> {
        Self::admissible_nominal_type_for(None, raw)
    }

    pub(super) fn admissible_nominal_type_for(
        family: Option<LangFamily>,
        raw: &str,
    ) -> Option<String> {
        let mut s = Self::strip_type_prefixes(raw);
        // A deref-transparent wrapper is not a generic this needs to refuse:
        // `shared_ptr<Service>` *is* a `Service` as far as member access goes.
        //
        // This is the second of the two places that rule is enforced, and it is
        // not redundant with the extractor's. The extractor unwraps a parse
        // *node*, which covers a parameter's written type; a C++ local binding
        // reaches here as the raw text `shared_ptr<Service>` from a different
        // producer, and hit the `contains('<')` refusal below. Measured: the
        // type reference `probe -> Service` resolved while the call
        // `probe -> Service.wait_tick` did not, because the two facts came down
        // different paths and only one had been taught the rule.
        //
        // The *list* is shared — `crate::deref` is the single owner — so the
        // two enforcement points cannot come to disagree about which wrappers
        // are transparent. `Vec<Service>` is still refused here, exactly as
        // before, because `Vec` is not in that list.
        s = devmap_extract::deref::strip_deref_transparent(s);
        s = Self::strip_type_prefixes(s);
        // TypeScript/JS normalization: unwrap balanced outer parentheses,
        // single-nominal nullable unions (`T | null`, `T | undefined`), and
        // `Readonly<T>`. Multi-type unions (`A | B`) and container generics
        // (`Array<T>`, `Map<K, V>`, unawaited `Promise<T>`) are refused.
        s = Self::normalize_ts_nominal_wrappers(s)?;
        // C# awaitable wrappers (`Task<T>` and `ValueTask<T>`, including
        // `System.Threading.Tasks.`-qualified spellings and nullable `T?`):
        // an awaited call returning `Task<Order>` or `ValueTask<Order>` yields
        // `Order`. Collection generics (`List<Order>`, `IEnumerable<Order>`)
        // and multi-argument generics are NOT unwrapped and stay refused below.
        if let Some(awaited) = Self::unwrap_csharp_awaitable(s) {
            s = awaited;
        }
        // A Rust trait object or opaque type, `dyn Render` / `impl Render`: the
        // value is "some Render", so the trait is the type a method on it is
        // looked up in — which reaches the trait's declaration of the method,
        // never an impl's (see `protocol_dispatch`). Only one named bound
        // qualifies; auto traits and lifetimes add nothing a method can come
        // from, but `dyn A + B` names two traits and is refused.
        let s = match s.strip_prefix("dyn ").or_else(|| s.strip_prefix("impl ")) {
            Some(bounds) => devmap_extract::rustsig::single_trait_bound(bounds)?,
            None => s,
        };
        // Outside Rust (whose generics `strip_outer_generic_args` handles,
        // refusing container wrappers) and JS/TS (whose container generics
        // stay refused): parameterized generic nominal types like `List<String>` or
        // `Map<String, List<Int>>` yield their outer nominal constructor when
        // unqualified, balanced, and non-nullable/non-wildcard (`kg.Z3`).
        // Qualified generic names (`Map.Entry<K, V>`, `ext.Repo<T>`), trailing
        // `?` / `!`, and star projections (`*`) remain refused.
        let s = if family == Some(LangFamily::Rust) && s.contains('<') {
            Self::strip_outer_generic_args(s)?
        } else if family != Some(LangFamily::JsTs) && s.contains('<') {
            let open = s.find('<')?;
            if !s.ends_with('>') || s.contains('*') {
                return None;
            }
            let mut depth = 0usize;
            for (idx, ch) in s[open..].char_indices() {
                match ch {
                    '<' => depth += 1,
                    '>' => {
                        depth = depth.checked_sub(1)?;
                        if depth == 0 && open + idx + 1 != s.len() {
                            return None;
                        }
                    }
                    _ => {}
                }
            }
            if depth != 0 {
                return None;
            }
            let base = s[..open].trim();
            if !Self::is_plain_ident(base) {
                return None;
            }
            base
        } else {
            s
        };
        if s.is_empty()
            || s.contains('<')
            || s.contains('>')
            || s.contains(',')
            || s.contains('|')
            || s.starts_with("dyn ")
            || s.starts_with("impl ")
        {
            return None;
        }
        if s.contains('\\') {
            let stripped = s.strip_prefix('\\').unwrap_or(s);
            let valid = !stripped.is_empty() && stripped.split('\\').all(Self::is_plain_ident);
            return valid.then(|| s.to_string());
        }
        let bare = s.rsplit("::").next()?.rsplit('.').next()?.trim();
        Self::is_plain_ident(bare).then(|| bare.to_string())
    }

    /// Normalize TypeScript/JS transparent wrappers around a single nominal
    /// type: outer parentheses, single-nominal nullable unions (`T | null`,
    /// `T | undefined`), and `Readonly<T>`. Refuses multi-type unions (`A | B`)
    /// and multi-argument or container generics (`Array<T>`, `Map<K, V>`,
    /// `Promise<T>`).
    fn normalize_ts_nominal_wrappers(mut s: &str) -> Option<&str> {
        for _ in 0..16 {
            let trimmed = s.trim();
            if trimmed != s {
                s = trimmed;
                continue;
            }
            if let Some(inner) = Self::strip_balanced_parens(s) {
                s = inner;
                continue;
            }
            if let Some(single) = Self::unwrap_nullable_union(s)? {
                s = single;
                continue;
            }
            if let Some(inner) = Self::unwrap_single_generic(s, "Readonly") {
                s = inner;
                continue;
            }
            break;
        }
        Some(s)
    }

    /// Unwrap an awaited `Promise<T>` return type before applying
    /// [`Self::admissible_nominal_type_for`] with the caller's language
    /// family. Unawaited `Promise<T>` never reaches here and remains refused
    /// by `admissible_nominal_type_for`.
    pub(super) fn admissible_awaited_nominal_type_for(
        family: Option<LangFamily>,
        raw: &str,
    ) -> Option<String> {
        let mut s = raw.trim();
        for _ in 0..8 {
            if let Some(inner) = Self::strip_balanced_parens(s) {
                s = inner;
                continue;
            }
            if let Some(single) = Self::unwrap_nullable_union(s)? {
                s = single;
                continue;
            }
            if let Some(inner) = Self::unwrap_single_generic(s, "Promise") {
                return Self::admissible_nominal_type_for(family, inner);
            }
            break;
        }
        Self::admissible_nominal_type_for(family, s)
    }

    fn strip_balanced_parens(s: &str) -> Option<&str> {
        let inner = s.strip_prefix('(')?.strip_suffix(')')?;
        let mut depth = 0i32;
        for ch in inner.chars() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth < 0 {
                        return None;
                    }
                }
                _ => {}
            }
        }
        (depth == 0).then_some(inner.trim())
    }

    /// If `s` contains a top-level `|`, returns `Some(Some(branch))` when
    /// exactly one branch is non-nullish (`null`/`undefined`), or `None` when
    /// the union is multi-type (`A | B`) or empty. Returns `Some(None)` when
    /// `s` has no top-level `|`.
    fn unwrap_nullable_union(s: &str) -> Option<Option<&str>> {
        let mut parts: Vec<&str> = Vec::new();
        let mut angle = 0i32;
        let mut paren = 0i32;
        let mut bracket = 0i32;
        let mut brace = 0i32;
        let mut start = 0usize;
        for (idx, ch) in s.char_indices() {
            match ch {
                '<' => angle += 1,
                '>' => angle -= 1,
                '(' => paren += 1,
                ')' => paren -= 1,
                '[' => bracket += 1,
                ']' => bracket -= 1,
                '{' => brace += 1,
                '}' => brace -= 1,
                '|' if angle == 0 && paren == 0 && bracket == 0 && brace == 0 => {
                    parts.push(s[start..idx].trim());
                    start = idx + 1;
                }
                _ => {}
            }
        }
        if parts.is_empty() {
            return Some(None);
        }
        parts.push(s[start..].trim());
        let mut non_nullish = parts
            .into_iter()
            .filter(|part| !part.is_empty() && *part != "null" && *part != "undefined");
        let only = non_nullish.next()?;
        if non_nullish.next().is_some() {
            return None;
        }
        Some(Some(only))
    }

    /// Unwrap `Wrapper<T>` when the outer name equals `wrapper` and there is
    /// exactly one type argument (no top-level comma inside `<...>`).
    fn unwrap_single_generic<'a>(s: &'a str, wrapper: &str) -> Option<&'a str> {
        let open = s.find('<')?;
        let inner = s.strip_suffix('>')?.get(open + 1..)?;
        let head = s.get(..open)?.trim();
        if head != wrapper {
            return None;
        }
        let mut depth = 0i32;
        for ch in inner.chars() {
            match ch {
                '<' => depth += 1,
                '>' => depth -= 1,
                ',' if depth == 0 => return None,
                _ => {}
            }
        }
        (depth == 0).then_some(inner.trim())
    }

    /// Unwrap a single-argument C# `Task<T>` or `ValueTask<T>` wrapper (with
    /// optional `System.Threading.Tasks.` / `global::` prefix and optional
    /// nullable `?` suffix on the wrapper or inner type). Returns `None` for
    /// any other generic (including `List<T>`, `IEnumerable<T>`, or multi-arg
    /// generics).
    fn unwrap_csharp_awaitable(raw: &str) -> Option<&str> {
        let text = raw.trim().trim_end_matches('?').trim();
        let open = text.find('<')?;
        let inner = text.strip_suffix('>')?.get(open + 1..)?;
        let outer = text
            .get(..open)?
            .trim()
            .strip_prefix("global::")
            .unwrap_or_else(|| text.get(..open).unwrap_or("").trim());
        let bare_outer = outer.rsplit('.').next()?.rsplit("::").next()?.trim();
        if !matches!(bare_outer, "Task" | "ValueTask") {
            return None;
        }
        // Reject multi-argument generics (`Task<A, B>`).
        let mut depth = 0i32;
        for ch in inner.chars() {
            match ch {
                '<' => depth += 1,
                '>' => depth -= 1,
                ',' if depth == 0 => return None,
                _ => {}
            }
        }
        if depth != 0 {
            return None;
        }
        let inner = inner.trim().trim_end_matches('?').trim();
        (!inner.is_empty()).then_some(inner)
    }

    pub(super) fn lookup_declared_type_name(
        &self,
        file: &str,
        scope: Option<&str>,
        name: &str,
    ) -> Option<String> {
        let family = self.family_of_file(file);
        if let Some(scope) = scope {
            if let Some(typed) = self
                .declared_types
                .get(&format!("{file}:{scope}:{name}@type"))
            {
                return Self::admissible_nominal_type_for(family, typed);
            }
        }
        self.declared_types
            .get(&format!("{file}:{name}@type"))
            .and_then(|typed| Self::admissible_nominal_type_for(family, typed))
    }

    /// The declared type of a member named `name` on the type `scope` sits in.
    ///
    /// What a bare receiver means in a language with an implicit `self`:
    /// `lease.revalidate()` written inside `Holder.run` is `self.lease`, and
    /// `Holder`'s own declaration of `lease` is the file's written answer.
    ///
    /// Reads the *owner-scoped* key, which is the only one a member writes, so
    /// a namesake member on a sibling type in the same file cannot answer here.
    /// Swift, Kotlin, Scala, C#, Java, Python, Ruby and PHP all spell field
    /// access this way; Rust and Go cannot, and reach fields through
    /// [`Self::field_type_on`] instead.
    pub(super) fn member_declared_type(
        &self,
        file: &str,
        scope: Option<&str>,
        name: &str,
    ) -> Option<String> {
        let enclosing = self.declaring_type_of(file, scope?)?;
        // `declaring_type_of` reduces to the bare name; the key is written with
        // the qualified spelling the extractor recorded.
        let qualified = format!("{file}::{enclosing}");
        self.declared_types
            .get(&format!("{file}:{qualified}:{name}@type"))
            .and_then(|typed| Self::admissible_nominal_type(typed))
            // A Kotlin extension is written beside neither its receiver type
            // nor that type's properties: `val Task.label get() = title..`
            // reads `Task.title` as an implicit member, declared where `Task`
            // is. Asked of the one file that declares the type.
            .or_else(|| {
                let family = self.family_of_file(file)?;
                if family != LangFamily::Kotlin {
                    return None;
                }
                let mut owners = self
                    .symbol_index
                    .get(enclosing)?
                    .iter()
                    .filter(|(path, kind, owner_family, _)| {
                        path != file
                            && *owner_family == family
                            && matches!(kind, SymbolKind::Class | SymbolKind::Struct)
                    })
                    .map(|(path, _, _, _)| path.as_str());
                let owner = owners.next()?;
                if owners.next().is_some() {
                    return None;
                }
                self.declared_types
                    .get(&format!("{owner}:{owner}::{enclosing}:{name}@type"))
                    .and_then(|typed| Self::admissible_nominal_type(typed))
            })
            .or_else(|| self.field_initializer_type(file, enclosing, name))
    }

    /// The type a field's own initializer gives it: what the factory
    /// declares it returns, or, for Python's `self.engine = Engine()`, the
    /// class the call names.
    ///
    /// The one reader of `field_initializers`, so the implicit-`self` rung
    /// ([`Self::member_declared_type`]) and the explicit `self.field` rung
    /// ([`Self::field_type_on`]) answer from the same fact. Keyed by the owning
    /// class like every declared slot: class A's `self.engine = Engine()`
    /// never types class B's `engine` in the same file.
    pub(super) fn field_initializer_type(
        &self,
        file: &str,
        owner: &str,
        field: &str,
    ) -> Option<String> {
        if self
            .poisoned_receiver_keys
            .contains(&format!("{file}:{field}:field-initializer-unowned"))
        {
            return None;
        }
        let shape = self
            .field_initializers
            .get(&format!("{file}:{file}::{owner}:{field}"))?;
        let family = self.family_of_file(file)?;
        if family == LangFamily::Python
            && self.python_class_named(file, Some(file), shape).is_some()
        {
            return Some(shape.clone());
        }
        if family == LangFamily::JsTs {
            if let Some(ty) = Self::type_from_initializer_shape_for(Some(family), shape) {
                return Some(ty);
            }
        }
        let owner_scope = (family == LangFamily::Kotlin).then(|| format!("{file}::{owner}"));
        let cta = (family == LangFamily::Kotlin)
            .then(|| {
                self.kotlin_binding_type_args.get(&(
                    file.to_string(),
                    format!("{file}::{owner}"),
                    field.to_string(),
                ))
            })
            .flatten()
            .map(value_types::CallTypeArgs::Kotlin);
        self.factory_return_type_with_args(family, file, owner_scope.as_deref(), shape, cta)
    }

    /// Swift: the type of `Owner.member`, `Owner` being the one visible type of
    /// that name (`Shell.requesting.withLock()`, `static let requesting =
    /// Mutex(..)`). The member's type is read where `Owner` is declared, and
    /// handed on only when its name means one type in the corpus.
    fn swift_type_member_type(&self, file: &str, owner: &str, member: &str) -> Option<String> {
        if self.family_of_file(file) != Some(LangFamily::Swift) {
            return None;
        }
        let mut owners =
            self.symbol_index
                .get(owner)?
                .iter()
                .filter(|(path, kind, family, identity)| {
                    *family == LangFamily::Swift
                        && matches!(
                            kind,
                            SymbolKind::Class | SymbolKind::Struct | SymbolKind::Enum
                        )
                        && self.candidate_is_visible_from(LangFamily::Swift, file, path, identity)
                });
        let (owner_file, ..) = owners.next()?;
        if owners.next().is_some() {
            return None;
        }
        let nominal = self.field_type_on(owner_file, owner, member)?;
        self.unique_indexed_type(LangFamily::Swift, &nominal)
            .then_some(nominal)
    }

    /// Record `self.<field> = callee(..)` as `field`'s initializer on the class
    /// that owns the method it is written in, however deeply a closure inside
    /// that method nests it.
    ///
    /// A field is not one type when the file says two things about it, and the
    /// entry is then dropped for good, because a winner picked by extraction
    /// order is the confidently-wrong answer. That covers two different shapes
    /// (in `__init__` and again in a reset method), a callee name the writing
    /// function binds itself (a parameter or a rebound local is not the
    /// imported class), and an assignment whose owning class cannot be found,
    /// which poisons the field name for the whole file. The same shape written
    /// twice is one fact.
    pub(super) fn record_python_field_initializer(
        &mut self,
        ext: &Extraction,
        calls: &CallIndex<'_>,
        reference: &ExtractedReference,
        field: &str,
    ) {
        if !matches!(
            reference.kind,
            ReferenceKind::Call | ReferenceKind::Constructor
        ) {
            return;
        }
        let file = ext.file_path.as_str();
        let (Some(scope), Some(shape)) = (
            reference.enclosing_symbol.as_deref(),
            reference.initializer_shape(calls),
        ) else {
            return;
        };
        let Some(owner) = self.python_owning_class(file, scope) else {
            self.poisoned_receiver_keys
                .insert(format!("{file}:{field}:field-initializer-unowned"));
            return;
        };
        let key = format!("{file}:{file}::{owner}:{field}");
        let poison = format!("{key}:field-initializer");
        if self.poisoned_receiver_keys.contains(&poison) {
            return;
        }
        let callee_root = shape.split('.').next().unwrap_or(&shape);
        let shadowed = self.python_name_is_rebound(file, scope, callee_root);
        match self.field_initializers.get(&key) {
            _ if shadowed => {
                self.field_initializers.remove(&key);
                self.poisoned_receiver_keys.insert(poison);
            }
            Some(existing) if *existing != shape => {
                self.field_initializers.remove(&key);
                self.poisoned_receiver_keys.insert(poison);
            }
            Some(_) => {}
            None => {
                self.field_initializers.insert(key, shape);
            }
        }
    }

    /// Record `self.<field>: T` as the declared type of `field` on the class
    /// that owns the method it is written in, in the slot a class-body
    /// annotation fills. Two different annotations declare neither.
    pub(super) fn record_python_field_annotation(
        &mut self,
        ext: &Extraction,
        reference: &ExtractedReference,
        field: &str,
    ) {
        let file = ext.file_path.as_str();
        let Some(owner) = reference
            .enclosing_symbol
            .as_deref()
            .and_then(|scope| self.python_owning_class(file, scope))
        else {
            return;
        };
        Self::bind_receiver(
            &mut self.declared_types,
            &mut self.poisoned_receiver_keys,
            format!("{file}:{file}::{owner}:{field}@type"),
            &reference.name,
        );
    }

    /// Record `this.<field> = new Foo()` / `this.<field> = makeFoo()` as
    /// `field`'s initializer on the JS/TS class that owns the constructor or
    /// method it is written in.
    ///
    /// Reuses the exact conflict-poisoning and shadowing rules of
    /// [`Self::record_python_field_initializer`]: two distinct shapes or a
    /// shadowed callee name poison the key permanently, and an assignment with
    /// no enclosing class poisons the field name for the file.
    pub(super) fn record_jsts_field_initializer(
        &mut self,
        ext: &Extraction,
        calls: &CallIndex<'_>,
        reference: &ExtractedReference,
        field: &str,
    ) {
        if !matches!(
            reference.kind,
            ReferenceKind::Call | ReferenceKind::Constructor
        ) {
            return;
        }
        let file = ext.file_path.as_str();
        let (Some(scope), Some(shape)) = (
            reference.enclosing_symbol.as_deref(),
            reference.initializer_shape(calls),
        ) else {
            return;
        };
        let Some(owner) = self.jsts_enclosing_or_self_class(file, scope) else {
            self.poisoned_receiver_keys
                .insert(format!("{file}:{field}:field-initializer-unowned"));
            return;
        };
        let key = format!("{file}:{file}::{owner}:{field}");
        let poison = format!("{key}:field-initializer");
        if self.poisoned_receiver_keys.contains(&poison) {
            return;
        }
        let callee_expr = shape.strip_prefix("await ").unwrap_or(&shape);
        let callee_root = callee_expr
            .strip_suffix("{..}")
            .unwrap_or(callee_expr)
            .split('.')
            .next()
            .unwrap_or(callee_expr);
        let shadowed = self.scope_declares_local(file, scope, callee_root);
        match self.field_initializers.get(&key) {
            _ if shadowed => {
                self.field_initializers.remove(&key);
                self.poisoned_receiver_keys.insert(poison);
            }
            Some(existing) if *existing != shape => {
                self.field_initializers.remove(&key);
                self.poisoned_receiver_keys.insert(poison);
            }
            Some(_) => {}
            None => {
                self.field_initializers.insert(key, shape);
            }
        }
    }

    /// Whether two JS/TS declared type names represent compatible readonly and
    /// mutable views of the same standard collection (`ReadonlyMap`/`Map`,
    /// `ReadonlySet`/`Set`, `ReadonlyArray`/`Array`), so pairing an annotation
    /// like `ReadonlyMap<K, V>` with `new Map()` does not self-poison.
    pub(super) fn jsts_compatible_declared_type(existing: &str, incoming: &str) -> bool {
        matches!(
            (existing, incoming),
            ("ReadonlyArray", "Array")
                | ("Array", "ReadonlyArray")
                | ("ReadonlyMap", "Map")
                | ("Map", "ReadonlyMap")
                | ("ReadonlySet", "Set")
                | ("Set", "ReadonlySet")
        )
    }

    /// The JS/TS class a symbol is written inside, or the class itself when
    /// `symbol` is the class declaration (e.g. a class field definition).
    pub(super) fn jsts_enclosing_or_self_class(&self, file: &str, symbol: &str) -> Option<String> {
        self.jsts_class_scope(file, symbol)
            .or_else(|| self.jsts_owning_class(file, symbol))
    }

    /// The JS/TS class a symbol is written inside, walking out through
    /// enclosing callables (`constructor`, methods, nested arrow functions).
    fn jsts_owning_class(&self, file: &str, symbol: &str) -> Option<String> {
        let mut current = symbol.to_string();
        for _ in 0..64 {
            let parent = self
                .symbol_parents
                .get(&(file.to_string(), current.clone()))
                .filter(|parent| *parent != file)?
                .clone();
            if let Some(class) = self.jsts_class_scope(file, &parent) {
                return Some(class);
            }
            current = parent;
        }
        None
    }

    fn jsts_class_scope(&self, file: &str, scope: &str) -> Option<String> {
        let tail = scope.rsplit("::").next().filter(|tail| !tail.is_empty())?;
        let bare = tail.rsplit('.').next().unwrap_or(tail);
        self.symbol_index
            .get(bare)
            .into_iter()
            .flatten()
            .any(|(path, kind, family, identity)| {
                let declared = identity.rsplit("::").next().unwrap_or(identity);
                path == file
                    && *kind == SymbolKind::Class
                    && LangFamily::JsTs.admits(*family)
                    && (declared == tail || declared.ends_with(&format!(".{tail}")))
            })
            .then(|| tail.to_string())
    }

    /// The class a Python symbol is written inside, walking out through the
    /// functions and lambdas between: a closure in `C.__init__` writes `C`'s
    /// `self`. `None` when no enclosing class is found.
    pub(super) fn python_owning_class(&self, file: &str, symbol: &str) -> Option<String> {
        let mut current = symbol.to_string();
        for _ in 0..64 {
            let parent = self
                .symbol_parents
                .get(&(file.to_string(), current.clone()))
                .filter(|parent| *parent != file)?
                .clone();
            // The nearest class wins: a class written inside a method owns the
            // `self` its own methods write, and never the outer class's.
            if let Some(class) = self.python_class_scope(file, &parent) {
                return Some(class);
            }
            current = parent;
        }
        None
    }

    /// Type of `field` on the type `owner` names where it is read in `file`.
    ///
    /// Every family but Python writes the owner's field slots under the file the
    /// reader is in ([`Self::field_type_on`]). A Python class is named by its
    /// declaring file, which is not the reading file when the class was
    /// imported or came out of a factory: `result.loss_log` in `run.py`, with
    /// `loss_log: ZqLog` written in `class Holder` in `trainer.py`. So the
    /// owner's own file is asked, and the field's written type — a name in
    /// *that* file's scope — is handed on only when it denotes one class from
    /// the reader's scope as well: the corpus declares it once, or both files
    /// bind the name to the same declaration. The `factory_return_type` rule.
    pub(super) fn field_type_through(
        &self,
        file: &str,
        scope: Option<&str>,
        owner: &str,
        field: &str,
    ) -> Option<String> {
        let family = self.family_of_file(file);
        if let Some(
            family @ (LangFamily::Rust
            | LangFamily::Java
            | LangFamily::CSharp
            | LangFamily::CStyle
            | LangFamily::Php
            | LangFamily::Ruby),
        ) = family
        {
            return self
                .field_type_on(file, owner, field)
                .or_else(|| self.field_type_elsewhere(family, file, owner, field));
        }
        if family == Some(LangFamily::JsTs) {
            return self
                .field_type_on(file, owner, field)
                .or_else(|| self.jsts_field_type_elsewhere(file, owner, field));
        }
        if family != Some(LangFamily::Python) {
            return self.field_type_on(file, owner, field);
        }
        let owner = Self::admissible_nominal_type(owner)?;
        let Some((owner_file, identity)) = self
            .python_class_named(file, scope, &owner)
            .or_else(|| self.python_unique_class(&owner))
        else {
            // A class this file declares inside a callable or a class names no
            // file-level class; its slots are the reading file's own.
            return self.field_type_on(file, &owner, field);
        };
        let type_key = identity.rsplit("::").next().unwrap_or(&identity);
        // `types.ParamType` names a class through the module its file imports;
        // the bare last segment alone would match any namesake.
        if let Some(written) = self
            .declared_slot(&owner_file, type_key, field)
            .filter(|written| written.contains('.'))
        {
            let (_, identity) =
                self.python_class_named(&owner_file, Some(&owner_file), &written)?;
            let nominal = Self::python_type_key(&identity).to_string();
            return self
                .unique_indexed_type(LangFamily::Python, &nominal)
                .then_some(nominal);
        }
        let mut nominal = self.field_type_on(&owner_file, type_key, field)?;
        // The annotation is a name in the owner's file: an alias there is the
        // class it aliases, and an import this walk cannot follow names nothing.
        if owner_file != file {
            nominal = self.python_annotation_class(&owner_file, &nominal)?;
        }
        (owner_file == file
            || self.unique_indexed_type(LangFamily::Python, &nominal)
            || self.names_one_type_in_both(file, &owner_file, &nominal))
        .then_some(nominal)
    }

    /// Whether `name` uniquely indexes as an `Interface` or `Trait` (or
    /// `Module` in Ruby) in `family`, allowing cross-file fields typed by an
    /// interface or mixin to pass type-identity validation.
    fn unique_indexed_interface_or_mixin(&self, family: LangFamily, name: &str) -> bool {
        self.symbol_index.get(name).is_some_and(|candidates| {
            let mut files: BTreeSet<&str> = BTreeSet::new();
            for (path, kind, candidate_family, _) in candidates {
                if !family.admits(*candidate_family) {
                    continue;
                }
                let ok = matches!(kind, SymbolKind::Interface | SymbolKind::Trait)
                    || (family == LangFamily::Ruby && *kind == SymbolKind::Module);
                if ok {
                    files.insert(path.as_str());
                } else if matches!(kind, SymbolKind::Class | SymbolKind::Struct) {
                    return false;
                }
            }
            files.len() == 1
        })
    }

    /// A field of a type declared in *another* file: e.g. `self.inner.rt`
    /// written in `buffer.rs` with `struct Inner { rt: Arc<Runtime> }` in
    /// `inner.rs`, or `$this->engine->tick()` in PHP / `self.engine.tick()` in
    /// Ruby / fields on imported types in Java, C#, and C++.
    ///
    /// The field slots are keyed by the declaring file, so the reading file's
    /// own lookup cannot see them. The owner is the file this one binds the
    /// name to via an import, else the unique same-family class/struct of that
    /// name in the corpus; the field's written type, a name in the owner's
    /// file, is handed on only when it names one type from the reader's side as
    /// well — the rule [`Self::field_type_through`] applies to Python.
    fn field_type_elsewhere(
        &self,
        family: LangFamily,
        file: &str,
        owner: &str,
        field: &str,
    ) -> Option<String> {
        let (owner_file, owner) = self.type_elsewhere(family, file, owner)?;
        let nominal = self.field_type_on(&owner_file, &owner, field)?;
        (self.unique_indexed_type(family, &nominal)
            || self.names_one_type_in_both(file, &owner_file, &nominal)
            || if family == LangFamily::Rust {
                self.rust_field_names_same_type_in_crate(file, &owner_file, &owner, field, &nominal)
            } else {
                self.unique_indexed_interface_or_mixin(family, &nominal)
            })
        .then_some(nominal)
    }

    /// [`Self::rust_names_same_type_in_crate`] for the type `nominal` of a field
    /// written on the struct `owner` in `owner_file`.
    fn rust_field_names_same_type_in_crate(
        &self,
        file: &str,
        owner_file: &str,
        owner: &str,
        field: &str,
        nominal: &str,
    ) -> bool {
        // A qualified field type (`engine: other::Engine`) is recorded by its
        // last segment, which in the owner's scope may be another type. The
        // extractor does not record the path of a `Weak<other::Engine>` operand,
        // so that one is read as the bare name.
        let slot_owner = format!("{owner_file}::{owner}");
        if self
            .declared_receiver_slot(owner_file, &slot_owner, field, None, "@mod")
            .is_some()
        {
            return false;
        }
        let mut owners = self
            .rust_nominal_declarations(owner)
            .filter(|(path, _)| *path == owner_file);
        let (Some((_, identity)), None) = (owners.next(), owners.next()) else {
            return false;
        };
        self.rust_names_same_type_in_crate(file, owner_file, identity, nominal)
    }

    /// Whether a file belongs to the crate `file` belongs to: they share a
    /// crate root, or, when the module graph places either in none, the same
    /// manifest. A file neither can place shares a crate with nothing.
    fn rust_same_crate_as(&self, file: &str) -> impl Fn(&str) -> bool + '_ {
        let file_roots = self.rust_module_graph.crate_roots_of(file);
        let file_crate_key = self.rust_crate_key(file);
        move |other| {
            if !file_roots.is_empty() {
                let other_roots = self.rust_module_graph.crate_roots_of(other);
                if !other_roots.is_empty() {
                    return other_roots.iter().any(|r| file_roots.contains(r));
                }
            }
            file_crate_key != super::rust_site_scope::NO_MANIFEST
                && self.rust_crate_key(other) == file_crate_key
        }
    }

    /// The files declaring a Rust struct or enum `name`, one entry per
    /// declaration, with its identity.
    fn rust_nominal_declarations(&self, name: &str) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.symbol_index
            .get(name)
            .into_iter()
            .flatten()
            .filter(|(_, kind, family, _)| {
                LangFamily::Rust.admits(*family)
                    && matches!(kind, SymbolKind::Struct | SymbolKind::Enum)
            })
            .map(|(path, _, _, identity)| (path.as_str(), &**identity))
    }

    /// Whether the type name `nominal`, written on the declaration `written_on`
    /// of `written_file`, names the one struct or enum so called in the crate
    /// that file and `file` share, whatever other crates call theirs.
    ///
    /// The name must reach that declaration through `written_file`'s own `use`
    /// and module scope: a `use other::Engine;` there makes it another crate's
    /// type although this crate declares an `Engine` too. A name `file` itself
    /// binds to a different declaration is refused as well, because the method
    /// rungs read it in that scope.
    fn rust_names_same_type_in_crate(
        &self,
        file: &str,
        written_file: &str,
        written_on: &str,
        nominal: &str,
    ) -> bool {
        let in_crate = self.rust_same_crate_as(file);
        if !in_crate(written_file) {
            return false;
        }
        let mut declared = self
            .rust_nominal_declarations(nominal)
            .filter(|(path, _)| in_crate(path));
        let (Some((home, _)), None) = (declared.next(), declared.next()) else {
            return false;
        };
        let Some(scope_id) = self.rust_module_scope_of(written_file, written_on) else {
            return false;
        };
        self.rust_type_origin(written_file, scope_id, nominal)
            .one()
            .is_some_and(|(origin, _)| origin == home)
            && self
                .rust_type_origin(file, 0, nominal)
                .one()
                .is_none_or(|(origin, _)| origin == home)
    }

    /// Whether a member found under the bare name `type_name` belongs to
    /// another crate's type of that name rather than to the one `file`'s crate
    /// declares.
    ///
    /// The member tables are keyed by bare type name, so a method only the
    /// other crate's `Engine` declares is the sole hit for this crate's as
    /// well. It is refused when `target_file` is in a crate with its own
    /// `type_name`, `file`'s crate declares exactly one, and `file` does
    /// not have the other in scope at `site_pos`. A member of a third crate (an
    /// extension trait) stays. Whether the receiver's type was spelled by path
    /// ([`Self::rust_receiver_type_may_be_foreign`]), or written in another
    /// file where the name is the other crate's
    /// ([`Self::rust_receiver_type_is_written_as`]), is the caller's to ask.
    fn rust_member_is_a_namesakes(
        &self,
        file: &str,
        type_name: &str,
        target_file: &str,
        site_pos: usize,
    ) -> bool {
        if self.rust_nominal_declarations(type_name).nth(1).is_none() {
            return false;
        }
        let in_crate = self.rust_same_crate_as(file);
        if in_crate(target_file) {
            return false;
        }
        let in_target_crate = self.rust_same_crate_as(target_file);
        self.rust_nominal_declarations(type_name)
            .filter(|(path, _)| in_crate(path))
            .count()
            == 1
            && self
                .rust_nominal_declarations(type_name)
                .any(|(path, _)| in_target_crate(path))
            && self.rust_site_scope.get(file).is_none_or(|scopes| {
                self.rust_type_origin(file, scopes.scope_at(site_pos), type_name)
                    .one()
                    .is_none_or(|(origin, _)| in_crate(&origin))
            })
    }

    /// Whether a member in `target_file`, found under the bare name
    /// `type_name`, is refused for `receiver` because it belongs to another
    /// crate's type of that name ([`Self::rust_member_is_a_namesakes`]) and
    /// nothing says the receiver is that other type: neither a path the
    /// calling file spells ([`Self::rust_receiver_type_may_be_foreign`]) nor
    /// the scope of the declaration that typed the receiver
    /// ([`Self::rust_receiver_type_is_written_as`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn rust_refuses_a_namesakes_member(
        &self,
        ext: &Extraction,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
        type_name: &str,
        target_file: &str,
        site_pos: usize,
    ) -> bool {
        self.rust_member_is_a_namesakes(&ext.file_path, type_name, target_file, site_pos)
            && !Self::rust_receiver_type_may_be_foreign(ext, scope, receiver, binding, type_name)
            && !self.rust_receiver_type_is_written_as(
                ext,
                scope,
                receiver,
                binding,
                type_name,
                target_file,
            )
    }

    /// Whether the declaration that supplied `receiver`'s type writes
    /// `type_name` as the type `target_file`'s crate declares.
    ///
    /// A receiver read through a field (`h.engine`) or made by a method
    /// (`h.engine()`) has the type that field or that return type names, and
    /// the name is one in the scope of the file that wrote it. When that file
    /// imports the other crate's `Engine`, or spells it by path, the receiver
    /// is the other crate's although the calling file never says so, and
    /// [`Self::rust_member_is_a_namesakes`], which reads the calling file's
    /// scope, must not refuse its members.
    ///
    /// `false` when the writing declaration cannot be found, or names this
    /// crate's type: the refusal then stands.
    fn rust_receiver_type_is_written_as(
        &self,
        ext: &Extraction,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
        type_name: &str,
        target_file: &str,
    ) -> bool {
        self.rust_receiver_type_origin_file(ext, scope, receiver, binding, type_name)
            .is_some_and(|origin| self.rust_same_crate_as(target_file)(&origin))
    }

    /// The file declaring the `type_name` that the field or method supplying
    /// `receiver`'s type names, read in the scope that wrote it.
    fn rust_receiver_type_origin_file(
        &self,
        ext: &Extraction,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&devmap_extract::model::LocalBinding>,
        type_name: &str,
    ) -> Option<String> {
        let file = ext.file_path.as_str();
        if receiver.contains("::") {
            return None;
        }
        // The last hop names a field or a method of the type before it. A
        // method call's receiver arrives with or without its `()`.
        let (prefix, member) = Self::split_last_member(receiver)?;
        let member = member.strip_suffix("()").unwrap_or(member);
        if !Self::is_plain_ident(member) && !Self::is_rust_tuple_index(member) {
            return None;
        }
        let owner = if Self::receiver_is_self(prefix) {
            scope
                .and_then(|s| self.declaring_type_of(file, s))?
                .to_string()
        } else {
            let prefix_binding = binding.filter(|b| b.name == prefix);
            self.receiver_type_for(file, scope, prefix, prefix_binding)
                .or_else(|| self.resolve_chained_receiver_type(file, scope, prefix, None))?
        };
        let owner_file = if self
            .rust_nominal_declarations(&owner)
            .any(|(path, _)| path == file)
        {
            file.to_string()
        } else {
            self.rust_struct_elsewhere(file, &owner)?.0
        };
        let mut owners = self
            .rust_nominal_declarations(&owner)
            .filter(|(path, _)| *path == owner_file);
        let (Some((_, identity)), None) = (owners.next(), owners.next()) else {
            return None;
        };
        // The type as written: its qualifier when it has one, and the
        // declaration whose module scope reads it.
        let (qualifier, written_file, written_on) =
            if self.field_type_on(&owner_file, &owner, member).as_deref() == Some(type_name) {
                let slot_owner = format!("{owner_file}::{owner}");
                (
                    self.declared_receiver_slot(&owner_file, &slot_owner, member, None, "@mod")
                        .map(str::to_string),
                    owner_file,
                    identity.to_string(),
                )
            } else {
                let hits = self.type_methods.get(&(
                    LangFamily::Rust,
                    owner.clone(),
                    member.to_string(),
                ))?;
                // The impl may sit in another file of the owner's crate.
                let in_owner_crate = self.rust_same_crate_as(&owner_file);
                let mut of_owner = hits.iter().filter(|(path, _)| in_owner_crate(path));
                let (Some((callee_file, callee)), None) = (of_owner.next(), of_owner.next()) else {
                    return None;
                };
                let written = self
                    .return_types
                    .get(&(callee_file.clone(), callee.clone()))?;
                let mut paths = written
                    .split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == ':'))
                    .filter(|path| path.rsplit("::").next() == Some(type_name));
                let (Some(path), None) = (paths.next(), paths.next()) else {
                    return None;
                };
                (
                    path.rsplit_once("::").map(|(module, _)| module.to_string()),
                    callee_file.clone(),
                    callee.clone(),
                )
            };
        let scope_id = self.rust_module_scope_of(&written_file, &written_on)?;
        let outcome = match qualifier {
            Some(module) => self.rust_resolve_type_path_origin(
                &written_file,
                0,
                scope_id,
                &format!("{module}::{type_name}"),
            ),
            None => self.rust_type_origin(&written_file, scope_id, type_name),
        };
        outcome.one().map(|(origin, _)| origin)
    }

    /// The module scope of `written_file` that holds the declaration
    /// `written_on`.
    fn rust_module_scope_of(&self, written_file: &str, written_on: &str) -> Option<usize> {
        let module = written_on
            .strip_prefix(written_file)
            .and_then(|rest| rest.strip_prefix("::"))
            .unwrap_or(written_on)
            .rsplit_once("::")
            .map_or("", |(module, _)| module);
        self.rust_site_scope
            .get(written_file)
            .and_then(|scope| scope.module_scope_for_path_str(module))
    }

    /// The file declaring the Rust struct `owner` when it is not `file`: the
    /// file this one imports it from, else the one Rust struct of that name.
    fn rust_struct_elsewhere(&self, file: &str, owner: &str) -> Option<(String, String)> {
        self.type_elsewhere(LangFamily::Rust, file, owner)
    }

    /// The file declaring a `family` class/struct `owner` when it is not
    /// `file`: the file this one imports it from, else the unique same-family
    /// class/struct of that name.
    fn type_elsewhere(
        &self,
        family: LangFamily,
        file: &str,
        owner: &str,
    ) -> Option<(String, String)> {
        let owner = Self::admissible_nominal_type(owner)?;
        let imported = self
            .import_bindings
            .get(file)
            .and_then(|bindings| bindings.get(&owner))
            .map(|(target_file, _)| target_file.clone());
        let owner_file = imported.or_else(|| {
            // A file that imports the name from outside the index, or from a
            // local module the index does not hold, has said which `owner` it
            // means, and the in-repo type of that name is not it. A glob
            // import from either counts too: a name a file neither declares
            // nor imports by name is in scope only through a glob, and that one
            // may be where it comes from.
            if self.names_a_non_local_import(file, &owner) {
                return None;
            }
            // Outside Rust an interface, trait or (Ruby) module can own
            // the field too: Java/C# interface constants, PHP traits, and
            // Ruby mixin `@ivar`s.
            let candidates: Vec<&str> = self
                .symbol_index
                .get(&owner)?
                .iter()
                .filter(|(_, kind, candidate_family, _)| {
                    family.admits(*candidate_family)
                        && (matches!(kind, SymbolKind::Struct | SymbolKind::Class)
                            || (family != LangFamily::Rust
                                && matches!(kind, SymbolKind::Interface | SymbolKind::Trait))
                            || (family == LangFamily::Ruby && *kind == SymbolKind::Module))
                })
                .map(|(path, ..)| path.as_str())
                .collect();
            if family == LangFamily::Rust {
                let parents = self.rust_module_graph.parent_files_of(file);
                if !parents.is_empty() {
                    let parent_hits: Vec<&str> = candidates
                        .iter()
                        .copied()
                        .filter(|path| parents.iter().any(|p| p == path))
                        .collect();
                    if parent_hits.len() == 1 {
                        return Some(parent_hits[0].to_string());
                    }
                    if parent_hits.len() > 1 {
                        return None;
                    }
                }
                let in_crate = self.rust_same_crate_as(file);
                let same_crate_hits: Vec<&str> = candidates
                    .iter()
                    .copied()
                    .filter(|candidate| in_crate(candidate))
                    .collect();
                if same_crate_hits.len() == 1 {
                    return Some(same_crate_hits[0].to_string());
                }
                if same_crate_hits.len() > 1 {
                    return None;
                }
            }
            (candidates.len() == 1).then(|| candidates[0].to_string())
        })?;
        (owner_file != file).then_some((owner_file, owner))
    }

    /// Cross-file field lookup for `LangFamily::JsTs`, mirroring
    /// [`Self::field_type_elsewhere`]: follows `import_bindings` or the
    /// unique indexed `Class`/`Struct`/`Interface` declaration in `JsTs`, then
    /// hands back the field's nominal type only when it denotes one type from
    /// the reader's side as well.
    fn jsts_field_type_elsewhere(&self, file: &str, owner: &str, field: &str) -> Option<String> {
        let (owner_file, owner_name) = self.jsts_type_elsewhere(file, owner)?;
        let nominal = self.field_type_on(&owner_file, &owner_name, field)?;
        (self.unique_indexed_type(LangFamily::JsTs, &nominal)
            || self.unique_js_ts_interface(&nominal)
            || self.names_one_type_in_both(file, &owner_file, &nominal))
        .then_some(nominal)
    }

    /// The file and declared name of the JS/TS class or interface `owner` when
    /// it is declared outside `file`.
    fn jsts_type_elsewhere(&self, file: &str, owner: &str) -> Option<(String, String)> {
        let owner = Self::admissible_nominal_type(owner)?;
        let imported = self
            .import_bindings
            .get(file)
            .and_then(|bindings| bindings.get(&owner))
            .map(|(target_file, original)| {
                let name = if !original.is_empty() && original != "*" && original != "default" {
                    original.clone()
                } else {
                    owner.clone()
                };
                (target_file.clone(), name)
            });
        let (owner_file, owner_name) = imported.or_else(|| {
            if self.names_a_non_local_import(file, &owner) {
                return None;
            }
            let mut decls = self
                .symbol_index
                .get(&owner)?
                .iter()
                .filter(|(_, kind, family, _)| {
                    LangFamily::JsTs.admits(*family)
                        && matches!(
                            kind,
                            SymbolKind::Class | SymbolKind::Struct | SymbolKind::Interface
                        )
                });
            let (path, ..) = decls.next()?;
            decls
                .next()
                .is_none()
                .then(|| (path.clone(), owner.clone()))
        })?;
        (owner_file != file).then_some((owner_file, owner_name))
    }

    /// The deref-transparent wrappers a Rust receiver holds its value
    /// through, outermost first (see `devmap_extract::deref::rust_wrapper_answers`),
    /// when the call site can tell: a binding's own `held_by`, a local bound
    /// to an unwrapped `Weak` upgrade or to a clone of a path (the path's
    /// wrappers), an unwrapped `Weak` upgrade written as the receiver, or a
    /// field chain ending in a field whose declaration recorded them
    /// (`model::RUST_HELD_BY`), in this file or the one declaring the owner.
    /// An upgrade counts only when the upgraded chain is a `Weak`: a user
    /// method called `upgrade` returns what it declares. A clone of another
    /// local reaches here already followed by the extractor, which can see
    /// which binding the name meant; `binding` is the receiver's own, found at
    /// the call, and no other name is looked up there. `None` is "not held
    /// through one, or not known", never a guess.
    pub(super) fn rust_held_by(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        depth: usize,
    ) -> Option<String> {
        if depth > Self::RUST_DEREF_HOPS || receiver.is_empty() {
            return None;
        }
        let weak_upgrade = |text: &str| {
            Self::upgraded_chain(text)
                .is_some_and(|chain| self.rust_weak_upgrade_target(file, scope, chain).is_some())
        };
        if weak_upgrade(receiver) {
            return Some(devmap_extract::deref::RUST_UPGRADED.to_string());
        }
        if let Some(held) = self.rust_container_value(file, scope, receiver, binding, false) {
            return devmap_extract::rustsig::holding_wrappers(&held);
        }
        if Self::is_plain_ident(receiver) {
            let binding = binding.filter(|binding| binding.name == receiver)?;
            if let Some(wrapper) = &binding.held_by {
                return devmap_extract::deref::is_rust_held_by(wrapper).then(|| wrapper.clone());
            }
            let initializer = binding.initializer.as_deref()?;
            if weak_upgrade(initializer) {
                return Some(devmap_extract::deref::RUST_UPGRADED.to_string());
            }
            if let Some(access) = initializer.strip_suffix(devmap_extract::model::RUST_VALUE_OF) {
                return self
                    .rust_container_value(file, scope, access, None, true)
                    .and_then(|held| devmap_extract::rustsig::holding_wrappers(&held));
            }
            let chain = initializer.strip_suffix(devmap_extract::model::RUST_CLONE_OF)?;
            return (chain != receiver)
                .then(|| self.rust_held_by(file, scope, chain, None, depth + 1))
                .flatten();
        }
        if !receiver.split('.').all(Self::is_plain_ident) {
            return None;
        }
        let (prefix, field) = receiver.rsplit_once('.')?;
        let owner = if Self::receiver_is_self(prefix) {
            self.declaring_type_of(file, scope?)?.to_string()
        } else {
            self.receiver_type_for(
                file,
                scope,
                prefix,
                binding.filter(|b| b.name == Self::path_root(prefix)),
            )?
        };
        let slot = format!("{field}{}", devmap_extract::model::RUST_HELD_BY);
        let wrapper = self.declared_slot(file, &owner, &slot).or_else(|| {
            let (owner_file, owner) = self.rust_struct_elsewhere(file, &owner)?;
            self.declared_slot(&owner_file, &owner, &slot)
        })?;
        devmap_extract::deref::is_rust_held_by(&wrapper).then_some(wrapper)
    }

    /// The chain a Rust receiver upgrades in place, `w` of `w.upgrade()?`,
    /// `self.w.upgrade().unwrap()` or `w.upgrade().expect("..")`, as written or
    /// as the extractor records a receiver (`self.w.upgrade.unwrap`, the `?`
    /// and the parentheses dropped). The caller confirms the chain is a `Weak`:
    /// the recorded form cannot tell `.upgrade()` from a field named
    /// `upgrade`. What the call meets is the `Arc`/`Rc` the upgrade yields,
    /// or, not unwrapped, the `Option` holding it; the operand's own method of
    /// the name runs in neither.
    fn upgraded_chain(receiver: &str) -> Option<&str> {
        let mut rest = receiver.trim();
        for _ in 0..4 {
            let next = rest
                .strip_suffix('?')
                .map(str::trim_end)
                .or_else(|| rest.strip_suffix(".unwrap()"))
                .or_else(|| rest.strip_suffix(".unwrap"))
                .or_else(|| rest.strip_suffix(".expect"))
                .or_else(|| {
                    rest.strip_suffix(')')
                        .and_then(|call| call.rsplit_once(".expect("))
                        .map(|(inner, _)| inner)
                });
            match next {
                Some(inner) => rest = inner,
                None => break,
            }
        }
        let rest = rest.strip_suffix("()").unwrap_or(rest);
        rest.strip_suffix(devmap_extract::model::RUST_WEAK_UPGRADE)
            .filter(|chain| !chain.is_empty() && chain.split('.').all(Self::is_plain_ident))
    }

    /// What a declaration filed under `slot` on `owner` in `file`, as written:
    /// the same keys [`Self::field_type_on`] reads, without its nominal-type
    /// filter, for slots that hold something other than a type name
    /// (`model::RUST_HELD_BY`'s `Box/Arc`).
    fn declared_slot(&self, file: &str, owner: &str, slot: &str) -> Option<String> {
        let owner = Self::admissible_nominal_type(owner)?;
        [
            format!("{file}:{file}::{owner}:{slot}@type"),
            format!("{file}:{owner}:{slot}@type"),
        ]
        .iter()
        .find_map(|key| self.declared_types.get(key))
        .cloned()
    }

    /// The one Python class called `name` in the corpus, as `(declaring file,
    /// identity)`; `None` when none or several declare it.
    fn python_unique_class(&self, name: &str) -> Option<(String, String)> {
        let mut classes = self
            .symbol_index
            .get(name)?
            .iter()
            .filter(|(_, kind, family, _)| {
                *kind == SymbolKind::Class && *family == LangFamily::Python
            });
        let (path, _, _, identity) = classes.next()?;
        classes
            .next()
            .is_none()
            .then(|| (path.clone(), identity.to_string()))
    }

    /// Type of `field` on `owner`, from the field Type ref indexed at build.
    ///
    /// PHP property declarations record the `$` sigil (`public Engine $engine;`)
    /// while member access spells the name without it (`$this->engine`); Ruby
    /// `@ivar` slots are tried with and without the sigil.
    pub(super) fn field_type_on(&self, file: &str, owner: &str, field: &str) -> Option<String> {
        self.field_type_on_exact(file, owner, field)
            .or_else(|| match self.family_of_file(file) {
                Some(LangFamily::Php) if !field.starts_with('$') => {
                    self.field_type_on_exact(file, owner, &format!("${field}"))
                }
                Some(LangFamily::Ruby) => {
                    if let Some(stripped) = field.strip_prefix('@') {
                        self.field_type_on_exact(file, owner, stripped)
                    } else {
                        self.field_type_on_exact(file, owner, &format!("@{field}"))
                    }
                }
                _ => None,
            })
    }

    fn field_type_on_exact(&self, file: &str, owner: &str, field: &str) -> Option<String> {
        let family = self.family_of_file(file);
        let owner = Self::admissible_nominal_type_for(family, owner)?;
        // A namespace-qualified PHP owner (`Acme\Core\Engine`, admitted whole
        // by `admissible_nominal_type_for`) keys its field slots by the bare
        // class name, like every other declaration in its file.
        let owner = match owner.rsplit_once('\\') {
            Some((_, last)) => last.to_string(),
            None => owner,
        };
        let keys = [
            format!("{file}:{file}::{owner}:{field}@type"),
            format!("{file}:{owner}:{field}@type"),
        ];
        for key in &keys {
            if let Some(typed) = self
                .declared_types
                .get(key)
                .and_then(|t| Self::admissible_nominal_type_for(family, t))
            {
                return Some(typed);
            }
        }
        // Unique Class/Struct hit for the field when the Type ref only
        // populated the scoped receiver map. Keyed by the owning class like
        // the declared slots above: the owner-less `file:field` key is one
        // slot per file, so another class's same-named field would answer.
        [
            format!("{file}:{file}::{owner}:{field}"),
            format!("{file}:{owner}:{field}"),
        ]
        .iter()
        .find_map(|key| self.scoped_receiver_types.get(key))
        .and_then(|t| Self::admissible_nominal_type_for(family, t))
        // No annotation and no field Type ref: the initializer is the file's
        // only statement of the type, the same fallback the implicit-`self`
        // rung takes. A declaration always outranks it.
        .or_else(|| self.field_initializer_type(file, &owner, field))
    }

    /// Whether `owner` declares `field` as a typed or initialized member.
    fn has_type_field(&self, file: &str, owner: &str, field: &str) -> bool {
        if self.has_type_field_exact(file, owner, field) {
            return true;
        }
        !field.starts_with('$')
            && self.family_of_file(file) == Some(LangFamily::Php)
            && self.has_type_field_exact(file, owner, &format!("${field}"))
    }

    fn has_type_field_exact(&self, file: &str, owner: &str, field: &str) -> bool {
        [
            format!("{file}:{file}::{owner}:{field}"),
            format!("{file}:{owner}:{field}"),
            format!("{file}:{file}::{owner}:{field}@type"),
            format!("{file}:{owner}:{field}@type"),
        ]
        .iter()
        .any(|key| {
            self.scoped_receiver_types.contains_key(key)
                || self.declared_types.contains_key(key)
                || self.field_initializers.contains_key(key)
        })
    }

    /// Whether any type in `file` other than `except_type` declares `name` as a member or field.
    fn is_sibling_type_field(&self, file: &str, except_type: Option<&str>, name: &str) -> bool {
        let prefix = format!("{file}:");
        let suffix_type = format!(":{name}@type");
        let suffix_mod = format!(":{name}@mod");
        let suffix_bare = format!(":{name}");

        let matches_sibling = |key: &str| {
            if !key.starts_with(&prefix) {
                return false;
            }
            let is_match = key.ends_with(&suffix_type)
                || key.ends_with(&suffix_mod)
                || key.ends_with(&suffix_bare);
            if !is_match {
                return false;
            }
            let without_file = &key[prefix.len()..];
            let Some((scope_part, _)) = without_file.rsplit_once(':') else {
                return false; // file-wide key
            };
            if scope_part.is_empty() {
                return false;
            }
            let declaring_type = scope_part.rsplit("::").next().unwrap_or(scope_part);
            if let Some(except) = except_type {
                declaring_type != except
            } else {
                true
            }
        };

        self.declared_types
            .range(prefix.clone()..)
            .take_while(|(k, _)| k.starts_with(&prefix))
            .any(|(k, _)| matches_sibling(k))
            || self
                .scoped_receiver_types
                .range(prefix.clone()..)
                .take_while(|(k, _)| k.starts_with(&prefix))
                .any(|(k, _)| matches_sibling(k))
            || self
                .field_initializers
                .range(prefix.clone()..)
                .take_while(|(k, _)| k.starts_with(&prefix))
                .any(|(k, _)| matches_sibling(k))
    }

    /// In Swift, SwiftUI `@Environment(Type.self) private var field` declares an environment property.
    /// In extraction, this manifests as:
    /// - Reference to `Environment` (kind Type)
    /// - Followed by reference to the injected Type `T` (kind Name or Type)
    /// - Followed by reference to `self` (kind Name)
    /// - Preceding a Field symbol `field` in the same enclosing struct/class with no intervening symbols.
    pub(super) fn index_swift_environment_properties(&mut self, ext: &Extraction) {
        if ext.language != "swift" {
            return;
        }
        for sym in &ext.symbols {
            if sym.kind != SymbolKind::Field {
                continue;
            }
            let field_start = sym.span.start_byte;
            let Some(owner) = sym.qualified_name.rsplit_once('.').map(|(o, _)| o) else {
                continue;
            };
            let refs_before: Vec<_> = ext
                .references
                .iter()
                .filter(|r| {
                    r.enclosing_symbol.as_deref() == Some(owner)
                        && r.span.end_byte <= field_start
                        && field_start.saturating_sub(r.span.end_byte) <= 50
                })
                .collect();
            for window in refs_before.windows(3) {
                if window[0].name == "Environment"
                    && window[0].kind == ReferenceKind::Type
                    && window[2].name == "self"
                    && window[2].kind == ReferenceKind::Name
                {
                    let intervening = ext.symbols.iter().any(|s| {
                        s.span.start_byte >= window[2].span.end_byte
                            && s.span.end_byte <= field_start
                    });
                    if !intervening {
                        let type_name = &window[1].name;
                        Self::bind_receiver(
                            &mut self.scoped_receiver_types,
                            &mut self.poisoned_receiver_keys,
                            format!("{}:{}:{}", ext.file_path, owner, sym.name),
                            type_name,
                        );
                        Self::bind_receiver(
                            &mut self.declared_types,
                            &mut self.poisoned_receiver_keys,
                            format!("{}:{}:{}@type", ext.file_path, owner, sym.name),
                            type_name,
                        );
                    }
                }
            }
        }
    }
}
