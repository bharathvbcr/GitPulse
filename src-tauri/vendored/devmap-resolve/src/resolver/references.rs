use super::gotypes::GoMemberRef;
use super::ts_chain_types::TsChainMember;
use super::*;

impl Resolver {
    /// A member reference resolved through its receiver.
    ///
    /// Two rungs, both of which the call ladder already walks, in the same
    /// order and with the same evidence:
    ///
    /// 1. **Typed receiver.** `cfg` was bound by `cfg = GatesConfig()`, so
    ///    `cfg.enabled` names `GatesConfig.enabled`. The scoped binding is
    ///    preferred over the file-wide one for the SC9 reason: a file-wide
    ///    fallback once declared a local type's method external at full
    ///    confidence.
    /// 2. **Imported receiver.** `cmd` was bound by `from pkg import cmd`, so
    ///    `cmd.baseline` names `pkg/cmd.py::baseline`. This is what makes a
    ///    decorator registration — `app.command(...)(cmd.baseline)` — a use.
    ///
    /// Neither rung guesses. A receiver that is neither typed nor imported
    /// yields `None` and the reference stays unresolved, which is the honest
    /// answer: naming the member alone would be the bare-name global lookup
    /// this function refuses on purpose.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_member_reference(
        &self,
        ext: &Extraction,
        family: LangFamily,
        reference: &ExtractedReference,
        receiver: &str,
        name: &str,
        go_index: Option<&GoFileIndex>,
        go_unresolved: &mut Option<(UnresolvedClass, String)>,
    ) -> Option<ResolvedEdge> {
        // Go: evaluate non-call selector expressions (`recv.Field`,
        // `recv.Method`) through `GoFacts::member_sites` and `GoModel` before
        // the legacy bare-name `receiver_type_for` ladder. When `GoModel`
        // proves the receiver is external or declares no such member, stop
        // here and suppress bare-name fallbacks.
        if family == LangFamily::Go && reference.kind == ReferenceKind::Name {
            if let Some(index) = go_index {
                match self.go_member_reference(ext, index, reference) {
                    GoMemberRef::Field {
                        file,
                        symbol,
                        receiver_type,
                    }
                    | GoMemberRef::MethodValue {
                        file,
                        symbol,
                        receiver_type,
                    } => {
                        return self.reference_edge(
                            ext,
                            &file,
                            &symbol,
                            reference,
                            Resolution::ReceiverType {
                                target_symbol: symbol.clone(),
                                target_file: file.clone(),
                                receiver_type,
                            },
                        );
                    }
                    GoMemberRef::External(module) => {
                        let reason = format!(
                            "the receiver's type is declared in {module}, outside the index"
                        );
                        *go_unresolved = Some((UnresolvedClass::External { module }, reason));
                        return None;
                    }
                    GoMemberRef::Absent { receiver_type } => {
                        let reason = format!(
                            "the receiver is a {receiver_type}, which declares no member {name:?}"
                        );
                        *go_unresolved = Some((UnresolvedClass::UnresolvedMember, reason));
                        return None;
                    }
                    GoMemberRef::Pass => {}
                }
            }
        }
        // A `self::name` path is not a value. Resolving it here, and stopping
        // when this module has no such free item, is what keeps the value-self
        // rung below from returning on a miss before the path is considered.
        if family == LangFamily::Rust && Self::rust_module_self_path(receiver) {
            let site = Site::of(reference.span.start_byte);
            if let Some(target) = self.rust_file_level_function(&ext.file_path, name) {
                if matches!(
                    self.rust_path_value_ref_visible_at(
                        family,
                        &ext.file_path,
                        site,
                        &ext.file_path,
                        &target
                    ),
                    super::rust_site_scope::RustVisResult::Hidden { .. }
                ) {
                    return None;
                }
                let shown = target.clone();
                return self.reference_edge(
                    ext,
                    &ext.file_path,
                    &shown,
                    reference,
                    Resolution::SameFile {
                        target_symbol: target,
                        target_file: ext.file_path.clone(),
                    },
                );
            }
            if let Some(found) =
                self.rust_qualified_call(&ext.file_path, "self", name, true, site, true)
            {
                let (target_file, target_symbol) = found.target()?;
                if matches!(
                    self.rust_path_value_ref_visible_at(
                        family,
                        &ext.file_path,
                        site,
                        target_file,
                        target_symbol
                    ),
                    super::rust_site_scope::RustVisResult::Hidden { .. }
                ) {
                    return None;
                }
                return self.reference_edge(
                    ext,
                    target_file,
                    target_symbol,
                    reference,
                    found.clone(),
                );
            }
            return None;
        }
        let binding = {
            let root = Self::path_root(receiver);
            ext.local_binding_at(reference.span.start_byte, root)
                .or_else(|| ext.local_binding_at(reference.span.start_byte, receiver))
        };
        // Rust: `value.name` that is not a call is a FIELD read. A method can
        // only be named as a value through a path (`Type::method`), never as
        // `value.method`, so a reference whose receiver is a value — the `self`
        // parameter, a dotted chain such as `self.inner`, or a local or
        // parameter — queries ONLY `type_fields` (through deref chains) and
        // never falls through to `type_methods`.
        if family == LangFamily::Rust
            && (receiver == "self" || receiver.contains('.') || binding.is_some())
        {
            if receiver == "self" {
                if let Some(ImplicitReceiverAnswer::Unique {
                    target_file,
                    target_symbol,
                    receiver_type,
                }) = reference.enclosing_symbol.as_deref().and_then(|caller| {
                    self.implicit_receiver_field_target(&ext.file_path, family, caller, name)
                }) {
                    return self.reference_edge(
                        ext,
                        &target_file,
                        &target_symbol,
                        reference,
                        Resolution::ReceiverType {
                            target_symbol: self.qualified_for(&target_file, &target_symbol),
                            target_file: target_file.clone(),
                            receiver_type,
                        },
                    );
                }
            }
            if let Some(class_type) = self.receiver_type_for(
                &ext.file_path,
                reference.enclosing_symbol.as_deref(),
                receiver,
                binding,
            ) {
                if let Some(((target_file, target_symbol), receiver_type)) = self
                    .receiver_field_through_deref(
                        ext,
                        family,
                        reference.enclosing_symbol.as_deref(),
                        receiver,
                        binding,
                        &class_type,
                        name,
                        reference.span.start_byte,
                    )
                {
                    return self.reference_edge(
                        ext,
                        target_file,
                        target_symbol,
                        reference,
                        Resolution::ReceiverType {
                            target_symbol: self.qualified_for(target_file, target_symbol),
                            target_file: target_file.clone(),
                            receiver_type,
                        },
                    );
                }
            }
            return None;
        }
        if family == LangFamily::JsTs {
            match self.ts_chain_member(
                &ext.file_path,
                reference.enclosing_symbol.as_deref(),
                receiver,
                binding,
                name,
                true,
            ) {
                TsChainMember::Found { file, symbol } => {
                    let receiver_type = self
                        .declaring_type_of(&file, &symbol)
                        .unwrap_or(receiver)
                        .to_string();
                    return self.reference_edge(
                        ext,
                        &file,
                        &symbol,
                        reference,
                        Resolution::ReceiverType {
                            target_symbol: self.qualified_for(&file, &symbol),
                            target_file: file.clone(),
                            receiver_type,
                        },
                    );
                }
                TsChainMember::OnlyOnNamesake => return None,
                TsChainMember::NotDecided => {}
            }
        }
        // Rust struct/enum-variant destructuring patterns (`let S { a, .. } = s`,
        // `match e { E::V { a, .. } => .. }`): `receiver` is the written type or
        // `Enum::Variant` path, resolved strictly against `type_fields`. The
        // extractor records no access mode for a pattern and one for every path
        // in an expression, which is what tells them apart: `.map(Item::score)`
        // names a method and goes on to the method rungs.
        //
        // The owner is the last segment, unless the one before it is a type: then
        // the last is a variant, whose fields the enum owns, and a struct that
        // shares the variant's name is a different declaration.
        if family == LangFamily::Rust
            && binding.is_none()
            && !receiver.contains('.')
            && reference.access_mode.is_none()
        {
            let mut parts = receiver.rsplit("::").map(str::trim);
            let last = parts.next();
            let owner = match parts.next() {
                Some(prev) if prev.starts_with(|c: char| c.is_uppercase()) => Some(prev),
                _ => last,
            };
            let owner = owner
                .filter(|name| !name.is_empty() && !matches!(*name, "self" | "super" | "crate"));
            if let Some(candidate) = owner {
                if let Some(((target_file, target_symbol), receiver_type)) = self
                    .receiver_field_through_deref(
                        ext,
                        family,
                        reference.enclosing_symbol.as_deref(),
                        receiver,
                        None,
                        candidate,
                        name,
                        reference.span.start_byte,
                    )
                {
                    return self.reference_edge(
                        ext,
                        target_file,
                        target_symbol,
                        reference,
                        Resolution::ReceiverType {
                            target_symbol: self.qualified_for(target_file, target_symbol),
                            target_file: target_file.clone(),
                            receiver_type,
                        },
                    );
                }
            }
        }
        let receiver_type = self.receiver_type_for(
            &ext.file_path,
            reference.enclosing_symbol.as_deref(),
            receiver,
            binding,
        );
        // Python: a field/attribute read (`Engine(1).size`) or method value on
        // a class written at the reference, or of a typed receiver, through the
        // file's own class identity and the declared C3 bases — querying
        // `type_fields` before falling back to `type_methods`.
        let python_written = (family == LangFamily::Python)
            .then(|| {
                receiver_type.clone().or_else(|| {
                    (binding.is_none() && Self::is_plain_ident(receiver))
                        .then(|| receiver.to_string())
                })
            })
            .flatten();
        let python_class = python_written.as_deref().and_then(|written| {
            let field_res = self.python_field_on(
                &ext.file_path,
                reference.enclosing_symbol.as_deref(),
                written,
                name,
            );
            match field_res {
                Ok(Some(found)) => Some(Some(found)),
                Ok(None) => self
                    .python_method_on(
                        &ext.file_path,
                        reference.enclosing_symbol.as_deref(),
                        written,
                        name,
                    )
                    .ok(),
                Err(()) => None,
            }
        });
        let class_is_known = python_class.is_some();
        if let Some(Some(found)) = python_class {
            return self.reference_edge(
                ext,
                &found.file,
                &found.symbol,
                reference,
                Resolution::ReceiverType {
                    target_symbol: found.symbol.clone(),
                    target_file: found.file.clone(),
                    receiver_type: found.declaring_type,
                },
            );
        }
        if let Some(class_type) = receiver_type.filter(|_| !class_is_known) {
            let go_prod_blocks_test = |target_file: &str| {
                family == LangFamily::Go
                    && !ext.file_path.ends_with("_test.go")
                    && target_file.ends_with("_test.go")
            };
            if let Some(((target_file, target_symbol), receiver_type)) = self
                .receiver_field_through_deref(
                    ext,
                    family,
                    reference.enclosing_symbol.as_deref(),
                    receiver,
                    binding,
                    &class_type,
                    name,
                    reference.span.start_byte,
                )
            {
                if !go_prod_blocks_test(target_file) {
                    return self.reference_edge(
                        ext,
                        target_file,
                        target_symbol,
                        reference,
                        Resolution::ReceiverType {
                            target_symbol: self.qualified_for(target_file, target_symbol),
                            target_file: target_file.clone(),
                            receiver_type,
                        },
                    );
                }
            }
            if matches!(
                family,
                LangFamily::Swift | LangFamily::Go | LangFamily::JsTs
            ) && !self
                .type_fields
                .contains_key(&(family, class_type.clone(), name.to_string()))
            {
                if let Some((target_file, target_symbol, receiver_type)) =
                    self.inherited_field(family, &class_type, name)
                {
                    if !go_prod_blocks_test(&target_file) {
                        return self.reference_edge(
                            ext,
                            &target_file,
                            &target_symbol,
                            reference,
                            Resolution::ReceiverType {
                                target_symbol: self.qualified_for(&target_file, &target_symbol),
                                target_file: target_file.clone(),
                                receiver_type,
                            },
                        );
                    }
                }
            }
            if let Some(((target_file, target_symbol), receiver_type)) = self
                .receiver_method_through_deref(
                    ext,
                    family,
                    reference.enclosing_symbol.as_deref(),
                    receiver,
                    binding,
                    &class_type,
                    name,
                    reference.span.start_byte,
                )
            {
                return self.reference_edge(
                    ext,
                    target_file,
                    target_symbol,
                    reference,
                    Resolution::ReceiverType {
                        target_symbol: self.qualified_for(target_file, target_symbol),
                        target_file: target_file.clone(),
                        receiver_type,
                    },
                );
            }
            // Swift and JS/TS: a member the type does not write is the one a
            // superclass supplies, as it is for a call.
            if matches!(family, LangFamily::Swift | LangFamily::JsTs)
                && !self
                    .type_methods
                    .contains_key(&(family, class_type.clone(), name.to_string()))
            {
                if let Some((target_file, target_symbol, receiver_type)) =
                    self.inherited_method(family, &class_type, name)
                {
                    return self.reference_edge(
                        ext,
                        &target_file,
                        &target_symbol,
                        reference,
                        Resolution::ReceiverType {
                            target_symbol: self.qualified_for(&target_file, &target_symbol),
                            target_file: target_file.clone(),
                            receiver_type,
                        },
                    );
                }
            }
        }

        // A Rust associated function or method named as a value by its type:
        // `.map(Item::score)`. The receiver is the type itself, written at the
        // use site, so there is no binding to type — the call ladder's rung 2d
        // reads it the same way. Corroborated by this file (declared here or
        // imported here), never by the name existing somewhere in the corpus.
        if family == LangFamily::Rust
            && Self::is_plain_ident(receiver)
            && !Self::receiver_is_self(receiver)
            && receiver.starts_with(|ch: char| ch.is_ascii_uppercase())
            && binding.is_none()
        {
            let site = Site::of(reference.span.start_byte);
            let picked = if self.rung_enabled(super::RUST_TYPE_PATH_RUNG) {
                self.rust_type_value_target(&ext.file_path, receiver, name, site)
            } else {
                let key = (family, receiver.to_string(), name.to_string());
                self.type_methods
                    .get(&key)
                    .and_then(|hits| self.type_method_target(&ext.file_path, receiver, hits, site))
                    .map(|(f, s)| (f.to_string(), s.to_string()))
            };
            if let Some((target_file, target_symbol)) = picked {
                if matches!(
                    self.rust_type_and_member_visible_at(
                        family,
                        &ext.file_path,
                        site,
                        &target_file,
                        receiver,
                        &target_symbol,
                    ),
                    super::rust_site_scope::RustVisResult::Hidden { .. }
                ) {
                    return None;
                }
                let qualified = self.qualified_for(&target_file, &target_symbol);
                return self.reference_edge(
                    ext,
                    &target_file,
                    &target_symbol,
                    reference,
                    Resolution::ReceiverType {
                        target_symbol: qualified,
                        target_file: target_file.clone(),
                        receiver_type: receiver.to_string(),
                    },
                );
            }
            return None;
        }

        // Swift: `Meter.privDouble` passed by name is a member of the type the
        // receiver spells — the reference half of call rung 2d. The type must be
        // corroborated by this file, as `type_method_target` requires.
        if family == LangFamily::Swift
            && Self::is_plain_ident(receiver)
            && receiver.chars().next().is_some_and(char::is_uppercase)
        {
            let key = (family, receiver.to_string(), name.to_string());
            for table in [&self.type_fields, &self.type_methods] {
                if let Some((target_file, target_symbol)) = table.get(&key).and_then(|hits| {
                    self.type_method_target(
                        &ext.file_path,
                        receiver,
                        hits,
                        Site::of(reference.span.start_byte),
                    )
                }) {
                    return self.reference_edge(
                        ext,
                        target_file,
                        target_symbol,
                        reference,
                        Resolution::ReceiverType {
                            target_symbol: self.qualified_for(target_file, target_symbol),
                            target_file: target_file.to_string(),
                            receiver_type: receiver.to_string(),
                        },
                    );
                }
            }
        }

        // A Rust item named through a module path:
        // `commands::run` in `generate_handler![..]`, `.map(util::helper)`,
        // `crate::query_match::StartQuery`, `crate::runner::Runner`. The
        // call ladder's rung 2d' places the module the same way and binds a
        // function, struct, variable, enum, or trait in the one file that path
        // names. A bare first segment is a module only when nothing here binds
        // that name.
        if family == LangFamily::Rust && !Self::receiver_is_self(receiver) {
            let site = Site::of(reference.span.start_byte);
            let bare_root_is_free = !Self::is_plain_ident(receiver)
                || (binding.is_none()
                    && !self.root_is_a_value(
                        &ext.file_path,
                        reference
                            .enclosing_symbol
                            .as_deref()
                            .unwrap_or(&ext.file_path),
                        receiver,
                        None,
                    )
                    && !self.rust_import_rung_declines(family, &ext.file_path, receiver, site)
                    && self
                        .import_binding_for_site(
                            family,
                            &ext.file_path,
                            reference.enclosing_symbol.as_deref(),
                            receiver,
                            site,
                        )
                        .is_none());
            if bare_root_is_free {
                if let Some(found) =
                    self.rust_qualified_call(&ext.file_path, receiver, name, true, site, true)
                {
                    let (target_file, target_symbol) = found.target()?;
                    return self.reference_edge(
                        ext,
                        target_file,
                        target_symbol,
                        reference,
                        found.clone(),
                    );
                }
            }
        }

        // C++ namespace-qualified or alias-qualified non-call reference
        // (`&a::b::foo`, `alias::MyType`).
        if family == LangFamily::CStyle && cpp_using::is_cpp_extraction(ext) {
            if let Some(edge) = self.resolve_cpp_qualified_reference(ext, reference, receiver, name)
            {
                return Some(edge);
            }
        }

        // X47. 1b, the reference half of X42: an implicit receiver dispatches
        // on the type the reference is written inside. `bus.subscribe(
        // self.on_done)` names `Service.on_done` — the method used as a value —
        // and the call ladder has known that since X42 while this one did not.
        //
        // After the typed-receiver rung above, for X42's reason: a scope that
        // writes `this = Other()` has said what `this` is. Before the import
        // rung below, for the opposite one — `self.run` cannot mean an imported
        // free function in any language here, so the import rung is refused for
        // an implicit receiver outright.
        let implicit = Self::receiver_is_self(receiver) && !Self::rust_module_self_path(receiver);
        if implicit {
            let answer = reference.enclosing_symbol.as_deref().and_then(|caller| {
                self.implicit_receiver_field_target(&ext.file_path, family, caller, name)
                    .or_else(|| {
                        self.implicit_receiver_target(
                            &ext.file_path,
                            family,
                            caller,
                            name,
                            reference.span.start_byte,
                        )
                    })
            })?;
            match answer {
                ImplicitReceiverAnswer::Unique {
                    target_file,
                    target_symbol,
                    receiver_type,
                } => {
                    // The declaration's own identity, not the bare spelling:
                    // `qualified_for` answers a bare name only when the file
                    // declares it once, and a second type spelling it left the
                    // edge pointing at `x`, which is no symbol anywhere.
                    return self.reference_edge(
                        ext,
                        &target_file,
                        &target_symbol.clone(),
                        reference,
                        Resolution::ReceiverType {
                            target_symbol,
                            target_file: target_file.clone(),
                            receiver_type,
                        },
                    );
                }
                // Same rule as the call ladder: an overridden `self.m` is not a
                // deterministic reference target. Returning `None` here refuses
                // the import fallthrough for an implicit receiver.
                ImplicitReceiverAnswer::VirtualOverride
                | ImplicitReceiverAnswer::HeritageCap(_) => return None,
            }
        }

        // A Python module handle loaded by file path. Before the local-binding
        // refusal below, because a function-scoped handle *is* a local
        // binding — the one local whose value is known.
        if let Some(module_file) = self.path_module_for(ext, reference.span.start_byte, receiver) {
            let (resolved_file, resolved_symbol) = self.lookup_in_package(module_file, name)?;
            return self.reference_edge(
                ext,
                &resolved_file,
                &resolved_symbol,
                reference,
                Resolution::ImportScoped {
                    target_symbol: self.qualified_for(&resolved_file, &resolved_symbol),
                    target_file: resolved_file.clone(),
                    imported_from: receiver.to_string(),
                },
            );
        }
        // JS/TS: a member of a module-scope const object (spread, alias,
        // forwarding, inline) or a factory-returned object referenced as a
        // value (e.g. `onclick={interfaceStore.resetZoom}`), matching call
        // ladder rung 2a''.
        if family == LangFamily::JsTs {
            let called = Self::called_receiver(receiver);
            let receiver = called.unwrap_or(receiver);
            let first = receiver.split('.').next().unwrap_or(receiver);
            let first_binding = ext.local_binding_at(reference.span.start_byte, first);
            let exact_binding = if first == receiver {
                binding.or(first_binding)
            } else {
                binding.filter(|b| b.name == receiver)
            };
            let shadowed = first_binding.is_some()
                || exact_binding.is_some()
                || reference
                    .enclosing_symbol
                    .as_deref()
                    .is_some_and(|scope| self.scope_declares_local(&ext.file_path, scope, first));
            let chained_call = called.is_some()
                || Self::is_chained_factory_receiver(ext, &reference.span, receiver);
            let answer = if !shadowed {
                let use_at = reference
                    .enclosing_symbol
                    .is_none()
                    .then_some(reference.span.start_byte);
                match self.object_member_target(&ext.file_path, receiver, name, use_at) {
                    jsobjects::ObjectMember::Absent => {
                        match self.structural_member_target(
                            &ext.file_path,
                            reference.enclosing_symbol.as_deref(),
                            receiver,
                            None,
                            None,
                            chained_call,
                            name,
                            true,
                        ) {
                            jsobjects::ObjectMember::Absent => self.factory_member_target(
                                &ext.file_path,
                                reference.enclosing_symbol.as_deref(),
                                receiver,
                                None,
                                chained_call,
                                name,
                            ),
                            decided => decided,
                        }
                    }
                    decided => decided,
                }
            } else if exact_binding.is_some() {
                match self.structural_member_target(
                    &ext.file_path,
                    reference.enclosing_symbol.as_deref(),
                    receiver,
                    first_binding,
                    exact_binding,
                    false,
                    name,
                    true,
                ) {
                    jsobjects::ObjectMember::Absent => self.factory_member_target(
                        &ext.file_path,
                        reference.enclosing_symbol.as_deref(),
                        receiver,
                        exact_binding,
                        false,
                        name,
                    ),
                    decided => decided,
                }
            } else if first_binding.is_some() {
                self.structural_member_target(
                    &ext.file_path,
                    reference.enclosing_symbol.as_deref(),
                    receiver,
                    first_binding,
                    None,
                    false,
                    name,
                    true,
                )
            } else {
                jsobjects::ObjectMember::Absent
            };
            match answer {
                jsobjects::ObjectMember::Bound(target_file, target_symbol) => {
                    let resolution = if target_file == ext.file_path {
                        Resolution::SameFile {
                            target_symbol: target_symbol.clone(),
                            target_file: target_file.clone(),
                        }
                    } else {
                        Resolution::ImportScoped {
                            target_symbol: target_symbol.clone(),
                            target_file: target_file.clone(),
                            imported_from: receiver.to_string(),
                        }
                    };
                    return self.reference_edge(
                        ext,
                        &target_file,
                        &target_symbol,
                        reference,
                        resolution,
                    );
                }
                jsobjects::ObjectMember::Abstain => return None,
                jsobjects::ObjectMember::Absent => {}
            }
        }
        let local_binding_blocks = ext
            .local_binding_at(reference.span.start_byte, receiver)
            .is_some()
            && !(family == LangFamily::Python
                && self.python_scoped_import_not_rebound(
                    &ext.file_path,
                    reference.enclosing_symbol.as_deref(),
                    receiver,
                ));
        if local_binding_blocks {
            return None;
        }
        // The call ladder's rung-2b rule, for the same reason.
        if !self.module_member_admitted(&ext.file_path, receiver, name) {
            return None;
        }
        let site = Site::of(reference.span.start_byte);
        if self.rust_import_rung_declines(family, &ext.file_path, receiver, site) {
            return None;
        }
        let (module_file, imported) = self.import_binding_for_site(
            family,
            &ext.file_path,
            reference.enclosing_symbol.as_deref(),
            receiver,
            site,
        )?;
        let (resolved_file, resolved_symbol) = if family == LangFamily::Rust
            && !self.imports_a_type(&ext.file_path, receiver)
            && !self.declares_type_at(None, imported)
        {
            self.lookup_module_member_from(family, &ext.file_path, site, module_file, name)?
        } else {
            self.lookup_in_package(module_file, name)?
        };
        if matches!(
            self.rust_path_value_ref_visible_at(
                family,
                &ext.file_path,
                site,
                &resolved_file,
                &resolved_symbol
            ),
            super::rust_site_scope::RustVisResult::Hidden { .. }
        ) {
            return None;
        }
        self.reference_edge(
            ext,
            &resolved_file,
            &resolved_symbol,
            reference,
            Resolution::ImportScoped {
                target_symbol: self.qualified_for(&resolved_file, &resolved_symbol),
                target_file: resolved_file.clone(),
                imported_from: receiver.to_string(),
            },
        )
    }

    /// The module a written type was qualified by, for a reference in type
    /// position: `search` for `paper search.Paper`.
    ///
    /// The one reader of the `@mod` half of `declared_types`, so the resolution
    /// ladder and [`Self::classify_unresolved`] cannot key that index two ways.
    /// Scoped-first for the SC9 reason: a qualifier this scope wrote does not
    /// speak for a same-named binding in another.
    ///
    /// `None` for a bare type, and for a `TypeQualifier` reference itself —
    /// that row *is* the qualifier, and asking what qualifies it would key on
    /// its own binding and answer with itself.
    pub(super) fn type_qualifier_of(
        &self,
        file: &str,
        reference: &ExtractedReference,
    ) -> Option<&str> {
        if reference.kind != ReferenceKind::Type {
            return None;
        }
        let typed = reference.assigned_to.as_deref()?;
        self.qualifier_declared_in(file, reference.enclosing_symbol.as_deref(), typed)
    }

    /// The `@mod` slot for `typed` as written in `scope`.
    ///
    /// A binding written inside a scope is read from that scope's slot alone.
    /// The annotation and its `TypeQualifier` sibling share an enclosing symbol,
    /// so a qualified type is always in its own scope's slot; a miss there
    /// means the binding is bare. Falling back to the file-wide slot on a miss
    /// let `params json.RawMessage` in one function qualify a bare
    /// `var params t` in another. The file-wide slot answers only for a
    /// reference with no enclosing scope (empty `scope` counts as none).
    pub(super) fn qualifier_declared_in(
        &self,
        file: &str,
        scope: Option<&str>,
        typed: &str,
    ) -> Option<&str> {
        let key = match scope.filter(|scope| !scope.is_empty()) {
            Some(scope) => format!("{file}:{scope}:{typed}@mod"),
            None => format!("{file}:{typed}@mod"),
        };
        self.declared_types.get(&key).map(String::as_str)
    }

    /// X46. The type `Self` names in a Rust type annotation, or `None` where
    /// the keyword cannot be given a concrete answer.
    ///
    /// `fn with_god_nodes(self, …) -> Self` returns the type written at the top
    /// of its `impl` block, and that type is `symbol_parents`' answer for the
    /// method — the extractor's own record, reduced the same way
    /// [`Self::declaring_type_of`] reduces it, never a split of the qualified
    /// name on `.`. `impl Render for Widget` puts `Widget` there and not
    /// `Render`, which is what makes this the implementor and not the trait.
    ///
    /// Abstains inside a `trait`. There `Self` is whatever type implements it —
    /// not the trait, and not a type this resolver can name — so answering with
    /// the trait would emit a DETERMINISTIC edge asserting a return type no
    /// implementation has. That is the opposite of X42's answer for
    /// `Self::blank()` in the same position, and deliberately: a *method* named
    /// there is one the trait really does declare.
    ///
    /// Rust only. `Self` is a type keyword in Swift too, but inside a `class`
    /// it means the dynamic type — a subclass this rung would silently name the
    /// base of — so Swift keeps the honest abstention until someone measures it.
    pub(super) fn rust_self_type(&self, file: &str, scope: Option<&str>) -> Option<&str> {
        let enclosing = self.declaring_type_of(file, scope?)?;
        matches!(
            self.symbol_kind_in(file, enclosing)?,
            SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Class
        )
        .then_some(enclosing)
    }

    /// Whether one of `file`'s own import tables binds `qualifier` — the three
    /// halves the import walk splits every specifier into: resolved to an
    /// indexed file, external to the corpus, or repo-relative and unindexed.
    ///
    /// The same three maps [`Self::classify_unresolved`] consults, asked here
    /// as one question: does this file state where that module comes from?
    pub(super) fn qualifier_is_bound(&self, file: &str, qualifier: &str) -> bool {
        self.import_bindings
            .get(file)
            .is_some_and(|bindings| bindings.contains_key(qualifier))
            || self
                .external_imports
                .get(file)
                .is_some_and(|imports| imports.contains_key(qualifier))
            || self
                .unindexed_local_imports
                .get(file)
                .is_some_and(|imports| imports.contains_key(qualifier))
    }

    pub(super) fn resolve_name_reference(
        &self,
        ext: &Extraction,
        family: LangFamily,
        reference: &ExtractedReference,
        go_index: Option<&GoFileIndex>,
        go_unresolved: &mut Option<(UnresolvedClass, String)>,
    ) -> Option<ResolvedEdge> {
        let name = reference.name.rsplit('.').next().unwrap_or(&reference.name);
        if name.is_empty() {
            return None;
        }
        // Java type, heritage, constructor, and qualifier references are answered
        // directly by the Java route verdict in exact JLS rank order (rank 1
        // qualified -> rank 2 local/type-param -> rank 3 enclosing/inherited ->
        // rank 4 explicit import -> rank 5 same package -> rank 6 star -> rank 7
        // java.lang), before the generic same-file / import_bindings rungs below
        // can preempt rank 2/3 or bind a bare qualifier segment.
        if ext.language == "java"
            && matches!(
                reference.kind,
                ReferenceKind::Type
                    | ReferenceKind::Heritage
                    | ReferenceKind::HeritageInterface
                    | ReferenceKind::Constructor
                    | ReferenceKind::TypeQualifier
            )
        {
            let resolution = self.java_type_reference_resolution(ext, reference)?;
            let (target_file, target_symbol) = resolution.target()?;
            let (target_file, target_symbol) = (target_file.to_string(), target_symbol.to_string());
            return self.reference_edge(ext, &target_file, &target_symbol, reference, resolution);
        }
        // C# `using` / `using Alias = ...` / enclosing-namespace lookup for
        // Type, Heritage, and Constructor references (strictly `LangFamily::CSharp`).
        if family == LangFamily::CSharp
            && matches!(
                reference.kind,
                ReferenceKind::Type
                    | ReferenceKind::Heritage
                    | ReferenceKind::HeritageInterface
                    | ReferenceKind::Constructor
            )
        {
            match self.resolve_csharp_type_reference(ext, reference) {
                csharp_using::CSharpTypeRefVerdict::Bind(resolution) => {
                    let (target_file, target_symbol) = resolution.target()?;
                    let (target_file, target_symbol) =
                        (target_file.to_string(), target_symbol.to_string());
                    return self.reference_edge(
                        ext,
                        &target_file,
                        &target_symbol,
                        reference,
                        resolution,
                    );
                }
                csharp_using::CSharpTypeRefVerdict::External { .. }
                | csharp_using::CSharpTypeRefVerdict::Ambiguous { .. }
                | csharp_using::CSharpTypeRefVerdict::Unmodelled { .. } => {
                    return None;
                }
                csharp_using::CSharpTypeRefVerdict::PassThrough => {}
            }
        }
        // PHP namespace-qualified / aliased / same-namespace type lookup
        // (`php_namespace.rs`, strictly `LangFamily::Php`).
        if family == LangFamily::Php
            && matches!(
                reference.kind,
                ReferenceKind::Type
                    | ReferenceKind::Heritage
                    | ReferenceKind::HeritageInterface
                    | ReferenceKind::Constructor
            )
        {
            match self.resolve_php_type_reference(ext, reference) {
                php_namespace::PhpVerdict::Bind(resolution) => {
                    let (target_file, target_symbol) = resolution.target()?;
                    let (target_file, target_symbol) =
                        (target_file.to_string(), target_symbol.to_string());
                    return self.reference_edge(
                        ext,
                        &target_file,
                        &target_symbol,
                        reference,
                        resolution,
                    );
                }
                php_namespace::PhpVerdict::Ambiguous { .. } => {
                    return None;
                }
                php_namespace::PhpVerdict::PassThrough => {}
            }
        }
        // Rust type, heritage, and type-qualifier references are answered
        // directly by the dedicated Rust type route (enforcing Rust namespace,
        // `SymbolKind::Trait` for `HeritageInterface`, strict qualified path
        // resolution, and pre-upgrade fail-closed semantics) before the generic
        // bare-name ladder.
        if family == LangFamily::Rust
            && matches!(
                reference.kind,
                ReferenceKind::Type
                    | ReferenceKind::Heritage
                    | ReferenceKind::HeritageInterface
                    | ReferenceKind::TypeQualifier
            )
        {
            return self.resolve_rust_type_reference(ext, reference);
        }
        if matches!(
            reference.kind,
            ReferenceKind::Name | ReferenceKind::Call | ReferenceKind::Constructor
        ) && reference.receiver_expr.is_none()
            && ext
                .local_binding_at(reference.span.start_byte, name)
                .is_some()
        {
            return None;
        }
        // X46. `Self` in type position is read as the name of the type the item
        // is written inside, and then answered by the ordinary rungs — so this
        // is a substitution, not a rung. The unresolved ledger keeps `Self`
        // where the substitution finds no type: what failed is the keyword the
        // author wrote, and renaming a failure is not reporting it.
        let name = (family == LangFamily::Rust && reference.kind == ReferenceKind::Type)
            .then(|| {
                (name == "Self")
                    .then(|| {
                        self.rust_self_type(&ext.file_path, reference.enclosing_symbol.as_deref())
                    })
                    .flatten()
            })
            .flatten()
            .unwrap_or(name);
        let prefer_types = matches!(
            reference.kind,
            ReferenceKind::Type | ReferenceKind::Heritage | ReferenceKind::HeritageInterface
        );
        let is_type = |kind: SymbolKind| {
            if family == LangFamily::Rust && reference.kind == ReferenceKind::HeritageInterface {
                return kind == SymbolKind::Trait;
            }
            matches!(
                kind,
                SymbolKind::Class
                    | SymbolKind::Struct
                    | SymbolKind::Enum
                    | SymbolKind::Interface
                    | SymbolKind::Trait
            )
                // A Ruby module is what `include` mixes in, and the only thing
                // its heritage position can name besides a class.
                || (family == LangFamily::Ruby && kind == SymbolKind::Module)
        };
        // What the same-file rung accepts in type and heritage position.
        //
        // TypeScript and Rust keep types and values in separate namespaces, so
        // a `const Foo` and a `type Foo` coexist and an annotation means the
        // type — the kind filter is what chooses between them. Python has one
        // namespace: a type is whatever a module-scope name is bound to, and
        // the aliases a typed codebase writes most are assignments —
        // `Purpose = Literal[…]`, `T = TypeVar("T")`, `UserId = NewType(…)` —
        // as is a base class built at runtime (`Base = declarative_base()`).
        // The binding lexical scope found is the only candidate there is, so
        // refusing it left every one of them with no reader and reported dead.
        //
        // JavaScript and TypeScript keep the filter for annotations and for
        // interface `extends` clauses (which name types), but a class's
        // `extends` takes an expression evaluated at runtime — `class Admin
        // extends Mixed` with `const Mixed = mixin(Base)` is the mixin idiom —
        // while `implements` is `HeritageInterface` and stays filtered.
        //
        // Same-file only. The global rung below has no scope proof, and the
        // import rung never filtered by kind.
        let source_is_interface = reference
            .enclosing_symbol
            .as_deref()
            .is_some_and(|enclosing| self.declares_interface(&ext.file_path, enclosing));
        let is_lexical_type = |kind: SymbolKind| {
            is_type(kind)
                || (kind == SymbolKind::Variable
                    && (family == LangFamily::Python
                        || (family == LangFamily::JsTs
                            && reference.kind == ReferenceKind::Heritage
                            && !source_is_interface)))
        };

        // X45. A *qualified* type is resolved by its qualifier, before any
        // rung that reads the bare name.
        //
        // `paper search.Paper` is split by the extractor into a `Type`
        // reference carrying the bare `Paper` — which is what dispatch needs —
        // and a `TypeQualifier` sibling carrying `search`, paired by the
        // binding they annotate (SC25). Until now only `classify_unresolved`
        // read that sibling, and only to *label* the failure; the ladder itself
        // reduced the written type to `Paper` and then answered as though the
        // author had written a bare name. On scholarlm that costs every
        // `search.Paper` outside the package: `Paper` is declared by two
        // packages, so the global tier abstains — correctly — and the one piece
        // of evidence that says which is discarded.
        //
        // First, not last, because the failure it prevents is a wrong answer
        // rather than a missing one: in a file that itself declares a `T`,
        // `t *testing.T` matched the same-file rung and bound a foreign type to
        // a local one at DETERMINISTIC. A qualifier the ladder cannot follow
        // still falls through — an unindexed module is a gap, not a veto.
        if let Some(qualifier) = self.type_qualifier_of(&ext.file_path, reference) {
            if let Some(edge) = self.resolve_member_reference(
                ext,
                family,
                reference,
                qualifier,
                name,
                go_index,
                go_unresolved,
            ) {
                return Some(edge);
            }
            // The qualifier could not be followed. Where the file's own import
            // tables *bind* it, that is an answer and not an absence: the
            // module is external to the corpus, or repo-relative and unindexed,
            // and either way no declaration reachable by the bare name can be
            // the one written. Falling through would hand the reference to the
            // rungs that read the name alone — which is how `t *testing.T`
            // bound to a local `type T struct`. In Rust, external and stdlib
            // paths (`std::...`, `core::...`, `alloc::...`, or unbound crate
            // prefixes) are written without a `use` of their root, so an
            // unfollowed Rust `TypeQualifier` must also abstain rather than
            // falling through to bare-name resolution.
            if family == LangFamily::Rust || self.qualifier_is_bound(&ext.file_path, qualifier) {
                return None;
            }
        }

        // X47. A reference *with a receiver* names something that receiver
        // owns, and the two rungs that can prove which one are the member
        // rungs. They ran last, after the bare-name rungs below, so the ones
        // that cannot see a receiver answered first: `self.on_done` in a file
        // with a module-level `def on_done` resolved to that free function at
        // `SameFile` and `DETERMINISTIC`, handing it a caller it does not have
        // and shielding it from the dead-code pass. That is the same
        // fabricated-caller defect the call ladder's rung 2c was written to
        // stop, in the ladder it was never applied to.
        //
        // So a receiver is asked first and then **disqualifies** every rung
        // below that reads the bare name alone — including the global tier.
        // Falling through to UniqueGlobal here for `obj.attr` is the same
        // fabricated-caller defect the call ladder's receiver gate stops.
        let receiver = reference.receiver_expr.as_deref();
        if let Some(receiver) = receiver {
            if let Some(edge) = self.resolve_member_reference(
                ext,
                family,
                reference,
                receiver,
                name,
                go_index,
                go_unresolved,
            ) {
                return Some(edge);
            }
            return None;
        }
        let implicit_receiver = false;

        let site = Site::of(reference.span.start_byte);
        let declined_by_import = family == LangFamily::Rust
            && matches!(
                self.rust_origin_at(&ext.file_path, name, site),
                Some(
                    super::rust_site_scope::RustOrigin::Named
                        | super::rust_site_scope::RustOrigin::Glob
                        | super::rust_site_scope::RustOrigin::Absent
                )
            );
        if receiver.is_none() && !declined_by_import {
            let lexical = if family == LangFamily::CStyle && prefer_types {
                self.lexical_type_target(
                    &ext.file_path,
                    family,
                    reference.enclosing_symbol.as_deref(),
                    name,
                )
            } else {
                self.lexical_target(
                    &ext.file_path,
                    family,
                    reference.enclosing_symbol.as_deref(),
                    name,
                )
            };
            if let Some(identity) = lexical {
                if self.file_declares_as(&ext.file_path, &identity, |kind| {
                    !prefer_types || is_lexical_type(kind)
                }) {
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

        // Swift: a bare name inside a type is `self.name`, and the member may be
        // one the lexical walk cannot see — a superclass's, a protocol
        // extension's, or the type's own declared in another file. Without this
        // such a read was dropped silently, and the property it names reported
        // dead.
        if family == LangFamily::Swift
            && receiver.is_none()
            && reference.kind == ReferenceKind::Name
        {
            if let Some(caller) = reference.enclosing_symbol.as_deref() {
                if let Some(ImplicitReceiverAnswer::Unique {
                    target_file,
                    target_symbol,
                    receiver_type,
                }) = self
                    .implicit_receiver_field_target(&ext.file_path, family, caller, name)
                    .or_else(|| {
                        self.implicit_receiver_target(
                            &ext.file_path,
                            family,
                            caller,
                            name,
                            reference.span.start_byte,
                        )
                    })
                {
                    return self.reference_edge(
                        ext,
                        &target_file,
                        &target_symbol,
                        reference,
                        Resolution::ReceiverType {
                            target_symbol: target_symbol.clone(),
                            target_file: target_file.clone(),
                            receiver_type,
                        },
                    );
                }
            }
        }

        let mut bound_by_unfollowable_import = false;
        if receiver.is_none() && !self.rust_import_rung_declines(family, &ext.file_path, name, site)
        {
            if let Some((target_f, target_sym)) = self.import_binding_for_site(
                family,
                &ext.file_path,
                reference.enclosing_symbol.as_deref(),
                name,
                site,
            ) {
                if let Some((resolved_file, resolved_sym)) = self
                    .lookup_in_package(target_f, target_sym)
                    .filter(|(resolved_file, resolved_sym)| {
                        (family != LangFamily::Rust
                            || reference.kind != ReferenceKind::HeritageInterface
                            || self.file_declares_as(resolved_file, resolved_sym, is_type))
                            && (family != LangFamily::CStyle
                                || self.candidate_is_visible_from(
                                    family,
                                    &ext.file_path,
                                    resolved_file,
                                    resolved_sym,
                                ))
                    })
                {
                    if matches!(
                        self.rust_item_visible_at(
                            family,
                            &ext.file_path,
                            site,
                            &resolved_file,
                            &resolved_sym,
                        ),
                        super::rust_site_scope::RustVisResult::Hidden { .. }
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

        // X45. The package block, for the reference half of the ladder.
        //
        // `func score(paper Paper)` in `search/rank.go` names the `Paper` its
        // own package declares in `search/provider.go`. Measured on scholarlm,
        // 1,770 rows of the defect tier were exactly this — `Paper` 455,
        // `Hypothesis` 449, `AgentSession` 338 — because two packages of that
        // corpus declare `Paper` and the global tier below abstains between
        // them, as it should. The package block is the evidence that says
        // which, and it is written at the top of both files.
        //
        // After the `Name` refusal above, deliberately: a bare identifier
        // mention is the one shape this function declines rather than fails,
        // and a package-scope rung must not be the thing that widens it.
        //
        // Bare names only, for the X47 reason: `search.Paper` written inside
        // package `api` names `search`'s type, and asking `api`'s own package
        // block about the bare `Paper` would answer a question nobody asked.
        if family == LangFamily::Go && receiver.is_none() {
            if let Some((target_file, target_symbol, package_name)) =
                self.same_package_target(&ext.file_path, name, |kind| {
                    !prefer_types || is_type(kind)
                })
            {
                return self.reference_edge(
                    ext,
                    &target_file,
                    name,
                    reference,
                    Resolution::SamePackage {
                        target_symbol,
                        target_file: target_file.clone(),
                        package_name,
                    },
                );
            }
        }
        if family == LangFamily::Swift && receiver.is_none() {
            if let Some((target_file, target_symbol, package_name)) =
                self.same_swift_module_target(&ext.file_path, name, |kind| {
                    !prefer_types || is_type(kind)
                })
            {
                return self.reference_edge(
                    ext,
                    &target_file,
                    &target_symbol.clone(),
                    reference,
                    Resolution::SamePackage {
                        target_symbol,
                        target_file: target_file.clone(),
                        package_name,
                    },
                );
            }
        }

        // Name identifiers unique-global to a unique function in another file.
        // That binds `except Exception as e` / `print(e)` / `for _, segment`
        // to a unique `def e` / `func segment` across the language family.
        // Same-file and import-scoped remain; Calls still unique-global.
        //
        // This guards the **global** tier below, and it used to sit above the
        // two scope rungs as well — which caught them by position rather than
        // by the argument. The argument is about matching a bare name *across
        // the family*, where two packages can each declare `Version` and the
        // name alone cannot say which was meant. Inside one package that is not
        // an inference at all: Go's spec puts every package-level identifier in
        // the package block, and `same_package_target` abstains outright when
        // the package declares the name twice
        // (`a_name_the_package_declares_twice_is_an_abstention_not_a_choice`).
        // The same-file and import-scoped rungs have already run by here, so a
        // local variable or an imported name has bound above and cannot reach
        // the package block by mistake.
        //
        // What the refusal cost while it stood above them: a package-level
        // *constant* read as a bare name produced no edge at all, so
        // `cmd/devcouncil/version.go` — whose `Version` `main.go` prints on
        // three lines — was reported by `unwired_candidates` as a file nothing
        // depends on. Types and calls were unaffected, which is why it survived:
        // they do not arrive as `ReferenceKind::Name`.
        //
        // `a_bare_name_still_does_not_reach_another_package` holds the other
        // half, so moving this cannot quietly become deleting it.
        if matches!(reference.kind, ReferenceKind::Name) {
            // §10.3: a bare Java class name used as a static receiver
            // (`Tag.SelfClose`, `Tag.of(...)`) resolves through the Java Type
            // namespace (same package + imports + enclosing types) when not
            // shadowed by a local binding.
            if ext.language == "java" && reference.receiver_expr.is_none() {
                if let Some(resolution) = self.java_static_receiver_resolution(ext, reference) {
                    if let Some((target_file, target_symbol)) = resolution.target() {
                        let (target_file, target_symbol) =
                            (target_file.to_string(), target_symbol.to_string());
                        return self.reference_edge(
                            ext,
                            &target_file,
                            &target_symbol,
                            reference,
                            resolution,
                        );
                    }
                }
            }
            if ext.language == "kotlin"
                && reference.receiver_expr.is_none()
                && !bound_by_unfollowable_import
            {
                if let Some(resolution) = self.kotlin_same_package_name_resolution(ext, reference) {
                    if let Some((target_file, target_symbol)) = resolution.target() {
                        let (target_file, target_symbol) =
                            (target_file.to_string(), target_symbol.to_string());
                        return self.reference_edge(
                            ext,
                            &target_file,
                            &target_symbol,
                            reference,
                            resolution,
                        );
                    }
                }
            }
            return None;
        }

        // The call ladder's own classification, not a second copy of it: a name
        // the file imports from outside the tree (or may take from a star
        // import of one), a builtin and a host global all say what the name is,
        // and a repository declaration that merely shares the spelling is no
        // evidence about it. This replaced a JS/TS-only import test and a
        // nine-name Python list.
        if bound_by_unfollowable_import
            || self.bare_name_has_other_evidence(
                &ext.file_path,
                family,
                name,
                reference.enclosing_symbol.as_deref(),
            )
        {
            return None;
        }
        if let Some(hits) = self.symbol_index.get(name) {
            let family_hits: Vec<_> = hits
                .iter()
                .filter(|(path, kind, candidate_family, identity)| {
                    family.admits(*candidate_family)
                        && (!prefer_types || is_type(*kind))
                        // X47, the same restriction X42 put on the call
                        // ladder's global rung: `self.on_done` names a member
                        // of the enclosing type, and a module-level function is
                        // not one.
                        && (!implicit_receiver || matches!(kind, SymbolKind::Method))
                        && (*candidate_family != LangFamily::Go
                            || Self::go_symbol_visible_from(&ext.file_path, path, name))
                        && (*candidate_family != LangFamily::CStyle
                            || self.candidate_is_visible_from(
                                family,
                                &ext.file_path,
                                path,
                                identity,
                            ))
                })
                .collect();
            let single_target = if family_hits.len() == 1 {
                Some(family_hits[0])
            } else if prefer_types
                && !family_hits.is_empty()
                && family_hits
                    .iter()
                    .all(|hit| hit.0 == family_hits[0].0 && hit.3 == family_hits[0].3)
            {
                // Conditional-compilation copies (`#if` / `#[cfg]`) of one type
                // in the same file (e.g. `xxhash.h`'s `#if`/`#elif`/`#else`
                // `typedef ... XXH32_hash_t`) share one canonical `(path, identity)`
                // from `cfg_canonical` and remain one unique target.
                Some(family_hits[0])
            } else {
                None
            };
            if let Some((target_f, _, _, target_identity)) = single_target {
                // `A.Inner` arrives as a `Type` reference for `A` and one for
                // `Inner`, the second starting one byte (the dot) after the
                // first ends. A qualified spelling names its outer type, so
                // only a bare Swift reference is checked against nested-type
                // and method scope (while module scope applies to all Swift
                // references).
                let check_swift_bare_scope = reference.name == name
                    && self.type_qualifier_of(&ext.file_path, reference).is_none()
                    && !ext.references.iter().any(|written| {
                        written.kind == ReferenceKind::Type
                            && written.enclosing_symbol == reference.enclosing_symbol
                            && written.span.end_byte + 1 == reference.span.start_byte
                    });
                if self.unique_global_is_out_of_scope(
                    ext,
                    family,
                    reference.enclosing_symbol.as_deref(),
                    target_f,
                    target_identity,
                    check_swift_bare_scope,
                ) || self.rust_unique_rung_declines(family, &ext.file_path, name, target_f, site)
                    || !self.candidate_is_visible_from(
                        family,
                        &ext.file_path,
                        target_f,
                        target_identity,
                    )
                    || matches!(
                        self.rust_item_visible_at(
                            family,
                            &ext.file_path,
                            site,
                            target_f,
                            target_identity,
                        ),
                        super::rust_site_scope::RustVisResult::Hidden { .. }
                    )
                {
                    return None;
                }
                return self.reference_edge(
                    ext,
                    target_f,
                    target_identity,
                    reference,
                    Resolution::UniqueGlobal {
                        target_symbol: target_identity.to_string(),
                        target_file: target_f.clone(),
                        family,
                    },
                );
            }
        }
        None
    }

    /// The edge kind, and its detail, for a call site that resolved to
    /// `target_symbol` in `target_file`.
    ///
    /// A call edge must name something that runs. In Go and Rust a composite
    /// literal (`args{}`, `Error(..)`) or a conversion names a *type*, and the
    /// extractor records it as a call site because it is written like one. The
    /// ladder binds it correctly, but a `Calls` edge to a struct says "this
    /// runs the struct", which a compiler never agrees with: measured against
    /// `go/types` on this repository, 1,304 of 8,634 Go `Calls` pairs (15%) and
    /// 53 Rust ones targeted a `Struct` and none was a call. The same site is
    /// emitted as the existing `References` kind (detail `Constructor`, the
    /// reference kind the extractor gives a composite literal), so the type
    /// still has an inbound use for liveness, impact and neighbors; it is no
    /// longer a callee.
    ///
    /// Only Go and Rust, and only for a target the index proves is a type
    /// declaration. Other families keep `Calls`: a class call in Python or
    /// Kotlin and a Swift initializer do run code. A target the index cannot
    /// place stays a `Calls` edge.
    pub(super) fn call_site_edge_kind(
        &self,
        family: LangFamily,
        target_file: &str,
        target_symbol: &str,
    ) -> (EdgeKind, Option<String>) {
        if matches!(family, LangFamily::Go | LangFamily::Rust)
            && self.declares_only_a_type(target_file, target_symbol)
        {
            return (
                EdgeKind::References,
                Some(format!("{:?}", ReferenceKind::Constructor)),
            );
        }
        (EdgeKind::Calls, None)
    }

    /// Whether every declaration of `symbol` in `file` is a type (struct,
    /// enum, interface or trait). False when the index holds no such
    /// declaration, so an unplaceable target is never reclassified.
    fn declares_only_a_type(&self, file: &str, symbol: &str) -> bool {
        let identity = self.qualified_for(file, symbol);
        let tail = identity.rsplit("::").next().unwrap_or(&identity);
        let bare = tail.rsplit('.').next().unwrap_or(tail);
        let Some(hits) = self
            .symbol_index
            .get(symbol)
            .or_else(|| self.symbol_index.get(bare))
        else {
            return false;
        };
        let mut seen = false;
        for (path, kind, _, declared) in hits {
            if path != file || (declared.as_ref() != identity && declared.as_ref() != symbol) {
                continue;
            }
            if !matches!(
                kind,
                SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Interface | SymbolKind::Trait
            ) {
                return false;
            }
            seen = true;
        }
        seen
    }

    /// The kind `file` declares `name` as, when it declares it exactly once.
    ///
    /// `then_some` **evaluates its argument**, so `(len == 1).then_some(v[0])`
    /// indexes the vector before the length test can guard it: a name the
    /// symbol index holds for *other* files and not for this one panicked with
    /// "the len is 0 but the index is 0". It stood because every caller had
    /// already proved the name was in this file — X46 added one that had not,
    /// and the crash was a build abort rather than a wrong answer. `then` takes
    /// a closure and is evaluated only on the true branch.
    pub(super) fn symbol_kind_in(&self, file: &str, name: &str) -> Option<SymbolKind> {
        self.symbol_index.get(name).and_then(|hits| {
            let file_hits: Vec<_> = hits
                .iter()
                .filter(|(path, _, _, _)| path == file)
                .map(|(_, kind, _, _)| *kind)
                .collect();
            // Two `#[cfg]` variants of one fn share an identity. `len == 1`
            // treated that as "no kind", so a Name reference that
            // `lexical_target` had already uniquely identified — a fn item
            // passed as a value — produced no edge and the fn was
            // confident-dead. Agreeing kinds are one kind.
            let first = *file_hits.first()?;
            file_hits.iter().all(|kind| *kind == first).then_some(first)
        })
    }

    /// Whether `file` declares `identity` as at least one kind `admits`.
    ///
    /// `identity` is the qualified name [`Self::lexical_target`] answered
    /// with, and `symbol_index` holds every declaration under its qualified
    /// name as well as its bare one, so the hits are the declarations of that
    /// one identity and never a same-named member elsewhere in the file.
    ///
    /// The same-file rung's question, which is not [`Self::symbol_kind_in`]'s.
    /// That one answers "what kind is this?" and abstains when the file's
    /// declarations disagree — right for a caller that dispatches on the kind.
    /// The rung only asks whether a declaration the reference may name is
    /// there, and lexical scope has already proved which identity it is. A
    /// name declared twice with two kinds on purpose is TypeScript's companion
    /// idiom — `const User = z.object(…)` beside
    /// `type User = z.infer<typeof User>` — and the abstention left every
    /// annotation of `User` in its own file, and every value read of it, with
    /// no target.
    pub(super) fn file_declares_as(
        &self,
        file: &str,
        identity: &str,
        admits: impl Fn(SymbolKind) -> bool,
    ) -> bool {
        self.symbol_index.get(identity).is_some_and(|hits| {
            hits.iter()
                .any(|(path, kind, _, _)| path == file && admits(*kind))
        })
    }

    /// Resolve one [`ReferenceKind::Selector`] against markup and stylesheet
    /// declarations only.
    ///
    /// Two rungs, and deliberately no third:
    ///
    /// 1. **This file.** A component's `<style>` is scoped to it by every
    ///    framework that has one, and a `data-*` hook is queried by the script
    ///    beside it, so a declaration in the same file is the answer whenever
    ///    there is one — deterministic, exactly as `SameFile` is for code.
    /// 2. **Exactly one file in the repository.** A global stylesheet declares
    ///    `.btn` once and every component that writes `class="btn"` means that
    ///    one. Rated `UniqueGlobal`, the same rung and the same confidence the
    ///    code ladder gives a name with one declaration.
    ///
    /// Several files and no same-file match is **no edge**. Two components that
    /// each scope a `.card` are two different `.card`s, and picking one would
    /// assert a relationship between unrelated components; the honest answer is
    /// that this index cannot say which, and `AmbiguousGlobal` would still put a
    /// speculative edge in the graph.
    pub(super) fn resolve_selector_reference(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
    ) -> Option<ResolvedEdge> {
        let declaring = self.selector_symbols.get(&reference.name)?;
        let (target_file, resolution) = if declaring
            .iter()
            .any(|declaration| declaration.file == ext.file_path)
        {
            (
                ext.file_path.clone(),
                Resolution::SameFile {
                    target_symbol: reference.name.clone(),
                    target_file: ext.file_path.clone(),
                },
            )
        } else if declaring.len() == 1 && self.may_cross_files(reference, &declaring[0]) {
            let target = declaring[0].file.clone();
            (
                target.clone(),
                Resolution::UniqueNamespaced {
                    target_symbol: reference.name.clone(),
                    target_file: target,
                },
            )
        } else {
            return None;
        };
        self.reference_edge(ext, &target_file, &reference.name, reference, resolution)
    }

    /// Every Metal shader entry point `ext` declares, into `entry_names`. See
    /// [`Extraction::metal_entry_points`] — a shader's private helper, which the
    /// host can never look up, is never a target.
    pub(super) fn index_entry_names(&mut self, ext: &Extraction) {
        for symbol in ext.metal_entry_points() {
            let declaring = self.entry_names.entry(symbol.name.clone()).or_default();
            if let Err(at) = declaring.binary_search(&ext.file_path) {
                declaring.insert(at, ext.file_path.clone());
            }
        }
    }

    /// Resolve one [`ReferenceKind::EntryName`] against runtime entry points
    /// only.
    ///
    /// One rung: **exactly one file declares an entry point of that name.** A
    /// runtime library is built from every shader source together, and two
    /// files declaring one name would not link, so two candidates mean the
    /// index holds two libraries — a tuning copy beside the real kernels, say —
    /// and which one this string loads is not in the source. That is no edge,
    /// as it is for a selector two components scope.
    ///
    /// **Who names it.** A string inside a function is that function's. One in
    /// a `const` or `static` initializer (`assigned_to` names the item) is
    /// dispatched by whatever reads the item: when the item is itself a symbol
    /// — a `pub const` — it is the source, and the reads already edge to it;
    /// when it is not — a private const, which the extractor does not emit —
    /// each function in this file that reads it is a source, since a private
    /// item has no reader anywhere else. A string nothing narrower owns stays
    /// with the file.
    pub(super) fn resolve_entry_name_reference(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
    ) -> Vec<ResolvedEdge> {
        let Some([target_file]) = self.entry_names.get(&reference.name).map(Vec::as_slice) else {
            return Vec::new();
        };
        let edge = |source: &ExtractedReference| {
            let resolution = Resolution::UniqueNamespaced {
                target_symbol: reference.name.clone(),
                target_file: target_file.clone(),
            };
            self.reference_edge(ext, target_file, &reference.name, source, resolution)
        };
        let item = reference
            .assigned_to
            .as_deref()
            .filter(|_| reference.enclosing_symbol.is_none());
        let Some(item) = item else {
            return edge(reference).into_iter().collect();
        };
        let item_symbol = format!("{}::{item}", ext.file_path);
        if ext
            .symbols
            .iter()
            .any(|symbol| symbol.qualified_name == item_symbol)
        {
            let mut owned = reference.clone();
            owned.enclosing_symbol = Some(item_symbol);
            return edge(&owned).into_iter().collect();
        }
        let mut readers: Vec<&str> = ext
            .references
            .iter()
            .filter(|read| {
                read.kind == ReferenceKind::Name
                    && read.name == item
                    && matches!(read.receiver_expr.as_deref(), None | Some("Self"))
            })
            .filter_map(|read| read.enclosing_symbol.as_deref())
            .collect();
        readers.sort_unstable();
        readers.dedup();
        if readers.is_empty() {
            return edge(reference).into_iter().collect();
        }
        readers
            .into_iter()
            .filter_map(|reader| {
                let mut owned = reference.clone();
                owned.enclosing_symbol = Some(reader.to_string());
                edge(&owned)
            })
            .collect()
    }

    /// Whether a selector may reach a declaration in *another* file at all.
    ///
    /// Uniqueness is not sufficient here, which is what separates this rung from
    /// the code ladder's. A name declared exactly once is still unreachable when
    /// the two ends are scoped to different components, and an edge between them
    /// is false rather than uncertain. Two ways for it to be reachable, and
    /// nothing else:
    ///
    /// 1. **The declaration is global.** A `.css`/`.scss`/`.less` file, or a
    ///    `<style>` in a plain `.html` page, applies to the whole document, so
    ///    every component that names one of its classes means that one.
    /// 2. **The name is an `id`.** An id is unique *per document*, not per
    ///    component, so one component's `aria-controls="task-archive-dock"`
    ///    naming another's `id` is the ordinary correct case — it is how an ARIA
    ///    relationship is written across a page.
    ///
    /// Everything else abstains. Measured on GitPulse, this is the difference
    /// between 672 cross-file edges with three wrong ones and 669 with none: the
    /// three were `.selected`, `.sheet-body` and `.status`, each declared in one
    /// component's scoped `<style>` and named by a different component's markup,
    /// where the real declaration is either global CSS this index never saw or
    /// absent altogether.
    ///
    /// **A third clause was considered and removed**, which is worth recording
    /// because it reads as obviously right: *the reference is global*, on the
    /// grounds that a rule in a global stylesheet selects across the whole
    /// document. It has no correct producer. A stylesheet's selectors are read as
    /// *declarations*, not uses, so a global sheet emits almost no references to
    /// admit — and the one shape the clause did admit was wrong: a plain page's
    /// `class="x"` reaching a `.x` that only a component scopes, which that
    /// component's compiled CSS cannot match.
    ///
    /// The residual, stated rather than implied: clause 2 assumes the two
    /// components render into the same document, which is true of a single-page
    /// application and is not something this index proves. Two separately-mounted
    /// pages could each carry an element with that id and the edge would join the
    /// wrong pair. That is why an id crossing files is rated `HIGH` and never
    /// `DETERMINISTIC`.
    pub(super) fn may_cross_files(
        &self,
        reference: &ExtractedReference,
        declaration: &SelectorDeclaration,
    ) -> bool {
        declaration.in_global_sheet || reference.name.starts_with('#')
    }

    /// Whether `symbol` in `file` is an interface (protocol, trait) declaration.
    pub(super) fn declares_interface(&self, file: &str, symbol: &str) -> bool {
        let bare = symbol.rsplit("::").next().unwrap_or(symbol);
        self.symbol_index.get(bare).is_some_and(|hits| {
            hits.iter().any(|(path, kind, _, identity)| {
                path == file
                    && *kind == SymbolKind::Interface
                    && (identity.as_ref() == symbol || identity.rsplit("::").next() == Some(bare))
            })
        })
    }

    /// Resolve the canonical `source_symbol` for a heritage reference.
    ///
    /// When the declaring type exists in `ext.symbols`, its local
    /// `enclosing_symbol` is already canonical. For Swift, an `extension Type:
    /// Protocol` in a separate file emits no duplicate type symbol for `Type`,
    /// so `enclosing_symbol` is absent from `ext.symbols`; resolve its bare
    /// type name through `same_swift_module_target` or unique-global type
    /// lookup, and abstain (`None`) when the extended type is unindexed or
    /// ambiguous instead of inventing a phantom source symbol.
    pub(super) fn resolve_heritage_source_symbol(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
    ) -> Option<String> {
        let Some(enclosing) = reference.enclosing_symbol.as_deref() else {
            return Some(ext.file_path.clone());
        };
        if ext
            .symbols
            .iter()
            .any(|symbol| symbol.qualified_name == enclosing)
        {
            return Some(enclosing.to_string());
        }
        if LangFamily::from_lang(&ext.language) != LangFamily::Swift {
            return Some(enclosing.to_string());
        }
        let bare = enclosing.rsplit("::").next().unwrap_or(enclosing);
        if bare.is_empty() {
            return None;
        }
        let is_swift_type = |kind: SymbolKind| {
            matches!(
                kind,
                SymbolKind::Class
                    | SymbolKind::Struct
                    | SymbolKind::Enum
                    | SymbolKind::Interface
                    | SymbolKind::Trait
            )
        };
        if let Some((decl_file, decl_symbol, _)) =
            self.same_swift_module_target(&ext.file_path, bare, is_swift_type)
        {
            return Some(self.qualified_for(&decl_file, &decl_symbol));
        }
        let hits: Vec<_> = self
            .symbol_index
            .get(bare)?
            .iter()
            .filter(|(path, kind, candidate_family, identity)| {
                *candidate_family == LangFamily::Swift
                    && is_swift_type(*kind)
                    && self.candidate_is_visible_from(
                        LangFamily::Swift,
                        &ext.file_path,
                        path,
                        identity,
                    )
            })
            .collect();
        let first = hits.first()?;
        if hits.iter().all(|hit| hit.0 == first.0 && hit.3 == first.3) {
            Some(self.qualified_for(&first.0, &first.3))
        } else {
            None
        }
    }

    pub(super) fn reference_edge(
        &self,
        ext: &Extraction,
        target_file: &str,
        target_sym: &str,
        reference: &ExtractedReference,
        resolution: Resolution,
    ) -> Option<ResolvedEdge> {
        let target_symbol = self.qualified_for(target_file, target_sym);
        let source_symbol = if matches!(
            reference.kind,
            ReferenceKind::Heritage | ReferenceKind::HeritageInterface
        ) {
            self.resolve_heritage_source_symbol(ext, reference)?
        } else {
            reference
                .enclosing_symbol
                .clone()
                .unwrap_or_else(|| ext.file_path.clone())
        };
        // The confidence comes from the rung that found the target, exactly as
        // it does for a call. This function used to stamp every reference
        // `DETERMINISTIC`, including the bare-name `UniqueGlobal` rung, so a
        // reference resolved on evidence the call ladder rates `HIGH` outranked
        // that call — and a `min_confidence = 1.0` query kept the weaker one.
        Some(ResolvedEdge::resolved(
            ext.file_path.clone(),
            target_file.to_string(),
            source_symbol.clone(),
            target_symbol,
            // The edge kind follows the reference kind, so `Extends` and
            // `Implements` come out of the ladder that already exists — same
            // rungs, same confidences, an ambiguous supertype resolving to
            // nothing as usual. Both variants were declared with no producer;
            // every reference to them was a label map or a string parser.
            match reference.kind {
                // Swift, Kotlin and Python write a base class and an interface
                // in one syntax, so the extractor can only say `Extends`. The
                // resolver knows what the supertype is: an indexed interface is
                // implemented, not extended. TypeScript separates `extends` and
                // `implements` in its grammar, so interface-to-interface
                // inheritance stays `Extends`.
                ReferenceKind::Heritage
                    if self.declares_interface(target_file, target_sym)
                        && !(LangFamily::from_lang(&ext.language) == LangFamily::JsTs
                            && self.declares_interface(&ext.file_path, &source_symbol)) =>
                {
                    EdgeKind::Implements
                }
                ReferenceKind::Heritage => EdgeKind::Extends,
                ReferenceKind::HeritageInterface => EdgeKind::Implements,
                _ => EdgeKind::References,
            },
            Arc::new(resolution),
            Some(format!("{:?}", reference.kind)),
        ))
    }

    /// Start the module ladder at the deepest rung that could match an indexed
    /// file, instead of at the specifier's full length.
    ///
    /// The ladder builds a candidate path from `parts`, probes it, pops one
    /// segment and repeats — so it visits every prefix of `parts` from longest
    /// to shortest, and its cost is quadratic in `parts.len()`. That length is
    /// bounded only by the extractor's source-size limit, which makes a single
    /// `use crate::a::a::…;` line a build-length stall.
    ///
    /// Lossless, because the rungs it skips are exactly the ones that could not
    /// have matched: a candidate path with more `/`-separated components than
    /// the deepest path this resolver indexed is absent from `file_symbols` by
    /// construction, so `contains_key` on it is `false` without being asked.
    /// Every shorter prefix is still visited, in the same order, because the
    /// ladder continues to pop from the truncated vector.
    ///
    /// See [`Self::max_indexed_path_depth`] for the measurement.
    pub(super) fn trim_to_indexed_depth(&self, parts: &mut Vec<&str>) {
        // `+ 1` because `crate::a::b` probes `src/a/b.rs`, which has one more
        // path component than the specifier has segments. Deliberately
        // generous: this must never cut a rung that could have matched.
        let ceiling = self.max_indexed_path_depth.get().saturating_add(1);
        if parts.len() > ceiling {
            parts.truncate(ceiling);
        }
    }

    /// Where an absolute Python import `py_path` (`pkg/util`) may live, beyond
    /// the repository root and `src/`: the source roots of every manifest
    /// governing `current_file`, nearest manifest first, and failing those the
    /// one directory that holds a top-level package of that name. Each root
    /// yields the module file and the package `__init__.py`.
    pub(super) fn python_root_candidates(&self, current_file: &str, py_path: &str) -> Vec<String> {
        let mut roots: Vec<&str> = self
            .python_manifest_roots
            .iter()
            .filter(|set| set.dir.is_empty() || current_file.starts_with(&format!("{}/", set.dir)))
            .flat_map(|set| set.roots.iter().map(String::as_str))
            .collect();
        let first = py_path.split('/').next().unwrap_or(py_path);
        // The standard library owns its names: a repository directory called
        // `logging` is not evidence about `import logging`, so the fallback
        // abstains for them like it does for a name two directories hold.
        if let Some(parents) = self
            .py_package_parents
            .get(first)
            .filter(|_| !crate::builtins::is_python_stdlib_module(first))
        {
            // Held by two directories, it names neither: abstain.
            if parents.len() == 1 {
                roots.extend(parents.iter().map(String::as_str));
            }
        }
        roots
            .into_iter()
            .filter(|root| !root.is_empty())
            .flat_map(|root| {
                [
                    format!("{root}/{py_path}.py"),
                    format!("{root}/{py_path}/__init__.py"),
                ]
            })
            .collect()
    }
}
