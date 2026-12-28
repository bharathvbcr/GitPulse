use super::*;

impl Resolver {
    pub(super) fn import_local_name(lang: &str, specifier: &str) -> String {
        if lang == "go" {
            specifier
                .rsplit('/')
                .next()
                .unwrap_or(specifier)
                .to_string()
        } else if lang == "rust" {
            // Rust's path separator is `::`, and splitting on `.` returns the
            // whole specifier — so `use serde_json::*;` used to record its
            // module handle as the literal `"serde_json::*"`, a name no call
            // site can mention. Nothing depended on that before X41 because no
            // Rust `use` reached this function with a real path at all.
            specifier
                .rsplit("::")
                .next()
                .unwrap_or(specifier)
                .to_string()
        } else {
            specifier
                .rsplit('.')
                .next()
                .unwrap_or(specifier)
                .to_string()
        }
    }

    /// Whether a bare `name()` written in `caller` can reach the same-file
    /// symbol of that name.
    ///
    /// Two shapes can:
    ///
    /// - the symbol is declared at **file level**, which every language allows
    ///   a bare name to reach; or
    /// - the symbol and the caller are declared by the **same type**, and the
    ///   language supplies the receiver implicitly — `g()` inside
    ///   `class A { void f() { g(); } void g() {} }` is a real call in C++,
    ///   Java and C#.
    ///
    /// The second is refused for the four families where it is demonstrably not
    /// a call: Python and Go need the receiver written (`self.g()`, `r.g()`),
    /// JavaScript needs `this.g()`, and Rust needs `self.g()` or `Type::g()`.
    /// Those are exactly the families this crate resolves with confidence, and
    /// the audited defect — a top-level `invoke()` binding to `C.run` — is
    /// refused for every family by the file-level test above.
    ///
    /// Permissive elsewhere on purpose: allowing the sibling shape is today's
    /// behaviour, so a family whose scoping rules are not stated here keeps
    /// resolving exactly as it did rather than silently losing edges.
    pub(super) fn bare_name_is_in_scope(
        &self,
        file_path: &str,
        family: LangFamily,
        caller: Option<&str>,
        callee_name: &str,
    ) -> bool {
        let parent_of = |qualified: &str| {
            self.symbol_parents
                .get(&(file_path.to_string(), qualified.to_string()))
        };
        let callee_qualified = self.qualified_for(file_path, callee_name);
        let Some(callee_parent) = parent_of(&callee_qualified) else {
            // Not indexed as a symbol of this file, so nothing claims it is in
            // scope. Abstain rather than assume.
            return false;
        };
        if callee_parent == file_path {
            return true;
        }
        if Self::family_needs_explicit_receiver(family) {
            return false;
        }
        caller
            .and_then(parent_of)
            .is_some_and(|caller_parent| caller_parent == callee_parent)
    }

    /// Families in which a method is unreachable without a written receiver.
    ///
    /// Python and Go require it in the signature and at the call site
    /// (`self.g()`, `r.g()`), JavaScript and TypeScript require `this.g()`, and
    /// Rust requires `self.g()` or `Type::g()`. C++, Java, C#, Kotlin, Swift,
    /// Ruby and the rest are *not* listed: they supply the receiver implicitly,
    /// so a bare sibling call is a real call there and must keep resolving.
    pub(super) fn family_needs_explicit_receiver(family: LangFamily) -> bool {
        matches!(
            family,
            LangFamily::Python | LangFamily::JsTs | LangFamily::Go | LangFamily::Rust
        )
    }

    /// Whether `file` declares `bare_name` at file level rather than inside a
    /// type or another callable.
    pub(super) fn declared_at_file_level(&self, file: &str, bare_name: &str) -> bool {
        let qualified = self.qualified_for(file, bare_name);
        self.symbol_parents
            .get(&(file.to_string(), qualified))
            .is_some_and(|parent| parent == file)
    }

    /// Whether a receiver expression denotes the enclosing scope itself.
    ///
    /// These are the spellings across the indexed languages: `self` (Python,
    /// Rust, Swift), `this` (JS/TS, Java, C#, PHP's `$this`), `cls` (Python
    /// classmethods), `me` (VB). A receiver in this set names the object the
    /// current code is already inside, so a sibling declaration in the same
    /// file is a real candidate; any other receiver names something else, and
    /// matching it against this file's symbols by bare name is a guess.
    pub(super) fn receiver_is_self(receiver: &str) -> bool {
        matches!(receiver, "self" | "this" | "cls" | "$this" | "me" | "Self")
    }

    /// Whether a Rust `self` receiver written inside `caller` is the method's
    /// `self` value.
    ///
    /// The path form arrives as [`Self::rust_module_self_path`], not `self`,
    /// so this is only the field form. A function owned by a type can have a
    /// `self` parameter, and there `self.f()` is a method call on a value,
    /// which no free function can answer (`self.spawn()` inside
    /// `impl SpawnExt for Command` is std's `Command::spawn`, not this file's
    /// `spawn`). A free-function caller can only have written the path, and
    /// that path is not this receiver.
    pub(super) fn rust_self_is_a_value(
        &self,
        file: &str,
        caller: Option<&str>,
        receiver: Option<&str>,
    ) -> bool {
        receiver == Some("self")
            && caller
                .and_then(|caller| {
                    self.symbol_parents
                        .get(&(file.to_string(), caller.to_string()))
                })
                .is_some_and(|parent| parent != file)
    }

    /// The extractor's spelling of the module keyword in `self::name`.
    ///
    /// A trailing `::` is not a legal value receiver, and [`receiver_is_self`]
    /// does not match it. [`rust_qualified_call`] still means the keyword
    /// `self` when it is handed that keyword; callers map this spelling back
    /// only on the path rung.
    pub(super) fn rust_module_self_path(receiver: &str) -> bool {
        receiver == "self::"
    }

    /// The one file-level function `file` declares as `name`.
    ///
    /// A method of the same bare name is filed under its type, so it is not in
    /// this list. Two file-level functions with different identities abstain;
    /// the same identity repeated (one `#[cfg]` pair) is one function.
    pub(super) fn rust_file_level_function(&self, file: &str, name: &str) -> Option<String> {
        let hits =
            self.scope_children
                .get(&(file.to_string(), file.to_string(), name.to_string()))?;
        let mut found: Option<&str> = None;
        for (kind, identity) in hits {
            if *kind != SymbolKind::Function {
                continue;
            }
            match found {
                None => found = Some(identity.as_ref()),
                Some(previous) if previous == identity.as_ref() => {}
                Some(_) => return None,
            }
        }
        found.map(str::to_string)
    }

    /// How far the supertype walk may climb.
    ///
    /// A bound rather than a cycle check alone: `class A(B)` / `class B(A)` is
    /// not the only pathology, and a generated hierarchy thousands deep would
    /// cost a lookup per level per call site. Eight covers every hierarchy this
    /// resolver has been pointed at; past it the rung abstains, which loses an
    /// edge and invents nothing.
    pub(super) const HERITAGE_WALK_MAX_DEPTH: usize = 8;

    /// The type `symbol` is declared by, or `None` when it is declared at file
    /// level.
    ///
    /// Read from `symbol_parents` — the extractor's own answer — and reduced to
    /// the bare name the same way `type_methods` reduces `parent_symbol` when
    /// it is built, so the two cannot key differently. Deliberately **not** a
    /// split of the method's qualified name on `.`: `Outer.Inner.method` and a
    /// module-level `a.b` are the same string to that rule and different facts.
    pub(super) fn declaring_type_of(&self, file: &str, symbol: &str) -> Option<&str> {
        self.symbol_parents
            .get(&(file.to_string(), symbol.to_string()))
            .filter(|parent| *parent != file)
            .and_then(|parent| parent.rsplit("::").next())
            .filter(|type_name| !type_name.is_empty())
    }

    /// What `self` / `Self` denotes at a call attributed to `caller_symbol`.
    ///
    /// Usually the caller is a *member* of a type and the answer is its parent,
    /// which is all `declaring_type_of` gives. But a call can be attributed to
    /// the type itself — a Swift `private static func` body, a property
    /// initializer, a Python class-body statement — and then the parent is the
    /// file, `declaring_type_of` abstains, and X42 never runs even though the
    /// enclosing type is sitting in the caller's own name.
    ///
    /// Measured: 9 Swift targets on a 306-file corpus lost their last
    /// non-structural inbound edge to exactly this, every one a
    /// `Self.staticMethod()` whose caller symbol was the `struct`. The rung
    /// could not see the type because it only ever looked one level *up*.
    ///
    /// The caller must be a type **declared in this file**: the answer is the
    /// key `type_methods` is built with, so an unqualified match elsewhere
    /// would dispatch `self.m()` onto a namesake in another file. Ambiguity
    /// inside the file is left to the caller's own `local.len() > 1` guard,
    /// which already abstains when one name declares the method twice.
    ///
    /// `Module` is in the list because Ruby's `module M; def self.m` is this
    /// exact shape and `self` there *is* `M`. The kind is shared with Go
    /// packages, TypeScript namespaces, C# namespaces and Terraform blocks, so
    /// it was admitted only after checking each: none of them ever reaches here,
    /// because a namespace-level call arrives with no caller symbol at all and
    /// the others have no `self` keyword to spell.
    pub(super) fn self_type_at(
        &self,
        file: &str,
        family: LangFamily,
        caller_symbol: &str,
    ) -> Option<String> {
        if let Some(parent) = self.declaring_type_of(file, caller_symbol) {
            let parent = if family == LangFamily::CStyle {
                parent.rsplit('.').next().unwrap_or(parent)
            } else {
                parent
            };
            return Some(parent.to_string());
        }
        let declares_a_type_here = self
            .symbol_index
            .get(caller_symbol)
            .into_iter()
            .flatten()
            .any(|(path, kind, candidate_family, _)| {
                path == file
                    && family.admits(*candidate_family)
                    && matches!(
                        kind,
                        SymbolKind::Class
                            | SymbolKind::Struct
                            | SymbolKind::Enum
                            | SymbolKind::Interface
                            | SymbolKind::Trait
                            | SymbolKind::Module
                    )
            });
        if !declares_a_type_here {
            return None;
        }
        // Reduced exactly as `declaring_type_of` reduces a parent, so a caller
        // that *is* a type and a caller that is *inside* one key identically.
        caller_symbol
            .rsplit("::")
            .next()
            .map(|tail| {
                if family == LangFamily::CStyle {
                    tail.rsplit('.').next().unwrap_or(tail)
                } else {
                    tail
                }
            })
            .filter(|type_name| !type_name.is_empty())
            .map(str::to_string)
    }

    /// Swift: whether `target`, a nested type, cannot be named by its bare
    /// spelling from where `caller` sits.
    ///
    /// A type nested in `A` is a member of `A`: it is found unqualified inside
    /// `A`, inside a type nested in `A`, in an `extension A` (in any file) and
    /// in a subtype of `A` — and nowhere else. A bare `Inner` written in an
    /// unrelated type or a free function names some other `Inner`, so the one
    /// namesake the global rung finds is a fabricated callee. `false` for a
    /// top-level target, for a target that is not a type, and for a name a
    /// `typealias` somewhere may rebind (the alias, not the spelling, then
    /// decides, and this has no way to read it).
    ///
    /// The nesting is read from the declarations' qualified names, because the
    /// extractor parents a nested type's own members to the bare inner name
    /// (`a_nested_type_is_a_known_extractor_gap_not_a_rung_gap`), which alone
    /// loses the outer type.
    pub(super) fn swift_nested_type_is_out_of_scope(
        &self,
        file: &str,
        caller: Option<&str>,
        target_file: &str,
        target: &str,
    ) -> bool {
        let is_type = |kind: SymbolKind| {
            matches!(
                kind,
                SymbolKind::Class | SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Interface
            )
        };
        let target_is_a_type =
            self.symbol_index
                .get(target)
                .into_iter()
                .flatten()
                .any(|(path, kind, _, identity)| {
                    path == target_file && **identity == *target && is_type(*kind)
                });
        let Some(outer) = self
            .declaring_type_of(target_file, target)
            .filter(|_| target_is_a_type)
        else {
            return false;
        };
        let name = target.rsplit(['.', ':']).next().unwrap_or(target);
        if self.swift_type_aliases.contains_key(name) {
            return false;
        }
        let Some(caller_type) =
            caller.and_then(|caller| self.self_type_at(file, LangFamily::Swift, caller))
        else {
            return true;
        };
        let inside = |written: &str| {
            written == outer
                || written
                    .strip_prefix(outer)
                    .is_some_and(|rest| rest.starts_with('.'))
        };
        if inside(&caller_type) {
            return false;
        }
        // The caller's own type, declared in its file, with the nesting its
        // qualified name carries (`A.Inner` for the type whose members are
        // parented to `Inner`).
        // A nested type's qualified name keeps only its immediate parent
        // (`M.Deep` inside `A.M`), so the outer type is found by climbing:
        // each type's parent, resolved by its bare name within the file, up to
        // the target's outer type.
        let file_prefix = format!("{file}::");
        let type_named = |bare: &str| -> Vec<String> {
            self.symbol_index
                .get(bare)
                .into_iter()
                .flatten()
                .filter(|(path, kind, _, _)| path == file && is_type(*kind))
                .map(|(_, _, _, identity)| identity.to_string())
                .collect()
        };
        let mut climbing = type_named(caller_type.rsplit('.').next().unwrap_or(&caller_type));
        let mut climbed: BTreeSet<String> = BTreeSet::new();
        for _ in 0..Self::HERITAGE_WALK_MAX_DEPTH * 4 {
            let mut parents: Vec<String> = Vec::new();
            for identity in climbing.drain(..) {
                if !climbed.insert(identity.clone()) {
                    continue;
                }
                if identity.strip_prefix(&file_prefix).is_some_and(inside) {
                    return false;
                }
                if let Some(parent) = self
                    .symbol_parents
                    .get(&(file.to_string(), identity))
                    .and_then(|parent| parent.strip_prefix(&file_prefix))
                {
                    if inside(parent) {
                        return false;
                    }
                    parents.extend(type_named(parent.rsplit('.').next().unwrap_or(parent)));
                }
            }
            if parents.is_empty() {
                break;
            }
            climbing = parents;
        }
        // A subtype sees the member types of its supertypes.
        let outer_name = outer.rsplit('.').next().unwrap_or(outer);
        let mut frontier = vec![caller_type];
        let mut visited: BTreeSet<String> = BTreeSet::new();
        for _ in 0..Self::HERITAGE_WALK_MAX_DEPTH {
            let mut next = Vec::new();
            for name in frontier.drain(..) {
                if !visited.insert(name.clone()) {
                    continue;
                }
                for base in self
                    .supertypes
                    .get(&(LangFamily::Swift, name))
                    .into_iter()
                    .flatten()
                {
                    if base == outer_name {
                        return false;
                    }
                    next.push(base.clone());
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        true
    }

    /// Whether exactly one indexed file declares a type of this name.
    ///
    /// The identifiability test for the supertype walk. `type_methods` and
    /// `supertypes` are both flat by bare type name, so a chain that passes
    /// through a name two files declare is a chain this resolver cannot follow
    /// — and following it anyway would dispatch on whichever declaration the
    /// merge happened to produce.
    /// Whether the index declares a type of this name in `family`.
    pub(super) fn declares_type(&self, family: LangFamily, type_name: &str) -> bool {
        self.symbol_index.get(type_name).into_iter().flatten().any(
            |(_, kind, candidate_family, _)| {
                family.admits(*candidate_family)
                    && matches!(
                        kind,
                        SymbolKind::Class
                            | SymbolKind::Struct
                            | SymbolKind::Enum
                            | SymbolKind::Interface
                    )
            },
        )
    }

    pub(super) fn type_name_is_identifiable(&self, family: LangFamily, type_name: &str) -> bool {
        let mut files: BTreeSet<&str> = BTreeSet::new();
        for (path, kind, candidate_family, _) in
            self.symbol_index.get(type_name).into_iter().flatten()
        {
            if family.admits(*candidate_family)
                && matches!(
                    kind,
                    SymbolKind::Class
                        | SymbolKind::Struct
                        | SymbolKind::Enum
                        | SymbolKind::Interface
                        | SymbolKind::Trait
                )
            {
                files.insert(path.as_str());
            }
        }
        files.len() <= 1
    }

    /// Whether a Rust `type_name` (and optional receiver `@mod` qualifier) refers
    /// to an external crate or Rust stdlib root in `caller_file` rather than a
    /// local type declared in `caller_file`.
    ///
    /// Same-file declarations stay local even if a nested test module in the
    /// same file imports an external namesake.
    pub(super) fn rust_type_is_external_in_caller(
        &self,
        caller_file: &str,
        type_name: &str,
        receiver_mod_qualifier: Option<&str>,
    ) -> bool {
        let declared_in_caller = self.symbol_index.get(type_name).into_iter().flatten().any(
            |(path, kind, candidate_family, _)| {
                path == caller_file
                    && LangFamily::Rust.admits(*candidate_family)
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
        if declared_in_caller {
            return false;
        }
        if let Some(qualifier) = receiver_mod_qualifier {
            let root = Self::path_root(qualifier);
            if crate::builtins::is_reserved_module_root(LangFamily::Rust, root) {
                return true;
            }
            if let Some(imports) = self.external_imports.get(caller_file) {
                if imports.contains_key(qualifier) || imports.contains_key(root) {
                    return true;
                }
            }
            if self
                .external_module_roots
                .get(caller_file)
                .is_some_and(|roots| roots.contains(root))
                || self
                    .rust_cargo_external_roots
                    .get(caller_file)
                    .is_some_and(|roots| roots.contains(root))
            {
                return true;
            }
        }
        if self
            .external_imports
            .get(caller_file)
            .is_some_and(|imports| imports.contains_key(type_name))
        {
            return true;
        }
        if self
            .import_bindings
            .get(caller_file)
            .is_some_and(|bindings| bindings.contains_key(type_name))
        {
            return false;
        }
        // A split-file child module writing `use super::*;` inherits its parent
        // module's external imports (e.g. `use tree_sitter::{Node, Tree};` in
        // `treesitter.rs` used from `treesitter/calls.rs`).
        let mut current = vec![caller_file.to_string()];
        for _ in 0..4 {
            let mut next = Vec::new();
            for file in &current {
                let has_super_glob = self
                    .rust_site_scope
                    .get(file)
                    .is_some_and(|scope| scope.visible_globs(0).contains(&"super"));
                if !has_super_glob {
                    continue;
                }
                for parent in self.rust_module_graph.parent_files_of(file) {
                    let parent_declares_local =
                        self.symbol_index.get(type_name).into_iter().flatten().any(
                            |(path, kind, candidate_family, _)| {
                                path == &parent
                                    && LangFamily::Rust.admits(*candidate_family)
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
                    if parent_declares_local {
                        return false;
                    }
                    if self
                        .external_imports
                        .get(&parent)
                        .is_some_and(|imports| imports.contains_key(type_name))
                    {
                        return true;
                    }
                    next.push(parent);
                }
            }
            if next.is_empty() {
                break;
            }
            current = next;
        }
        false
    }

    /// The indexed type declares no member of this name on itself, on any
    /// supertype, or — for Rust — on a type it derefs to.
    ///
    /// False when the name is not one indexed declaration (an external
    /// annotation, or two files declaring it): absence is only meaningful for
    /// a type this index can see uniquely. A method that exists but is
    /// ambiguous is present — `contains_key`, not a unique hit — so an
    /// abstention is not relabelled as a missing member.
    ///
    /// For Rust, also returns false when `caller_file` imports `type_name` or
    /// its receiver `@mod` qualifier from an external crate or reserved stdlib
    /// root, so unrelated single-file local namesakes do not suppress
    /// `UnresolvedClass::External` classification.
    pub(super) fn indexed_type_lacks_member(
        &self,
        family: LangFamily,
        caller_file: &str,
        type_name: &str,
        receiver_mod_qualifier: Option<&str>,
        method: &str,
    ) -> bool {
        let mut files: BTreeSet<&str> = BTreeSet::new();
        let mut only_interfaces = true;
        for (path, kind, candidate_family, _) in
            self.symbol_index.get(type_name).into_iter().flatten()
        {
            if family.admits(*candidate_family)
                && matches!(
                    kind,
                    SymbolKind::Class
                        | SymbolKind::Struct
                        | SymbolKind::Enum
                        | SymbolKind::Interface
                        | SymbolKind::Trait
                )
            {
                files.insert(path.as_str());
                only_interfaces &= *kind == SymbolKind::Interface;
            }
        }
        // A TypeScript `type X = number` is indexed as an `Interface` and
        // declares no member symbols, as does `interface P { x: number }`.
        // Neither says what the value's members are, so only an interface
        // with at least one method of its own can show a member absent.
        if family == LangFamily::JsTs
            && only_interfaces
            && !self.type_declares_any_method(family, type_name)
        {
            return false;
        }
        if files.len() != 1 {
            return false;
        }
        if family == LangFamily::Rust
            && self.rust_type_is_external_in_caller(caller_file, type_name, receiver_mod_qualifier)
        {
            return false;
        }
        !self.member_reachable(family, type_name, method)
    }

    pub(super) fn type_declares_any_method(&self, family: LangFamily, type_name: &str) -> bool {
        self.type_methods
            .range((family, type_name.to_string(), String::new())..)
            .next()
            .is_some_and(|((f, t, _), _)| *f == family && t == type_name)
    }

    pub(super) fn type_has_method(
        &self,
        family: LangFamily,
        type_name: &str,
        method: &str,
    ) -> bool {
        self.type_methods
            .contains_key(&(family, type_name.to_string(), method.to_string()))
    }

    /// `method` on `type_name`, or on a Rust `Deref` target within
    /// [`Self::RUST_DEREF_HOPS`].
    pub(super) fn type_or_deref_has_method(
        &self,
        family: LangFamily,
        type_name: &str,
        method: &str,
    ) -> bool {
        if self.type_has_method(family, type_name, method) {
            return true;
        }
        if family != LangFamily::Rust {
            return false;
        }
        let mut current = type_name.to_string();
        for _ in 0..Self::RUST_DEREF_HOPS {
            let Some(next) = self.rust_deref_targets.get(&current).and_then(Clone::clone) else {
                return false;
            };
            if self.type_has_method(family, &next, method) {
                return true;
            }
            current = next;
        }
        false
    }

    /// Whether `method` is declared on `type_name` or any supertype within
    /// [`Self::HERITAGE_WALK_MAX_DEPTH`], counting an ambiguous declaration as
    /// present.
    pub(super) fn member_reachable(
        &self,
        family: LangFamily,
        type_name: &str,
        method: &str,
    ) -> bool {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut frontier = vec![type_name.to_string()];
        for _ in 0..Self::HERITAGE_WALK_MAX_DEPTH {
            let mut next = Vec::new();
            for name in frontier.drain(..) {
                if !seen.insert(name.clone()) {
                    continue;
                }
                if self.type_or_deref_has_method(family, &name, method) {
                    return true;
                }
                for supertype in self.supertypes.get(&(family, name)).into_iter().flatten() {
                    next.push(supertype.clone());
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        false
    }

    /// Swift: a bare call to a `Method` declared on some type `Owner` is only
    /// in scope inside `Owner` or a subtype of `Owner`. Outside that hierarchy
    /// a `UniqueGlobal` hit on an unrelated type's method is a false edge.
    pub(super) fn swift_method_is_out_of_scope(
        &self,
        file: &str,
        caller: Option<&str>,
        target_file: &str,
        target: &str,
    ) -> bool {
        let bare = target.rsplit(['.', ':']).next().unwrap_or(target);
        // Swift custom operators (`static func <+>(lhs:rhs:)`) are declared as
        // `Method` symbols on a type but invoked bare from any scope.
        if !bare.is_empty() && !bare.chars().any(|c| c.is_alphanumeric() || c == '_') {
            return false;
        }
        let target_is_method = self.symbol_index.get(bare).into_iter().flatten().any(
            |(path, kind, family, identity)| {
                path == target_file
                    && *family == LangFamily::Swift
                    && *kind == SymbolKind::Method
                    && **identity == *target
            },
        );
        if !target_is_method {
            return false;
        }
        let Some(target_owner) = self.declaring_type_of(target_file, target) else {
            return false;
        };
        let target_owner_bare = target_owner.rsplit('.').next().unwrap_or(target_owner);
        let Some(caller_type) = caller.and_then(|c| self.self_type_at(file, LangFamily::Swift, c))
        else {
            return true;
        };
        let caller_bare = caller_type
            .rsplit('.')
            .next()
            .unwrap_or(&caller_type)
            .to_string();
        if caller_type == target_owner || caller_bare == target_owner_bare {
            return false;
        }
        // Walk supertypes of `caller_type` to see if `target_owner` is inherited.
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut frontier = vec![caller_type, caller_bare];
        for _ in 0..Self::HERITAGE_WALK_MAX_DEPTH {
            let mut next = Vec::new();
            for name in frontier.drain(..) {
                if !seen.insert(name.clone()) {
                    continue;
                }
                for sup in self
                    .supertypes
                    .get(&(LangFamily::Swift, name))
                    .into_iter()
                    .flatten()
                {
                    let sup_bare = sup.rsplit('.').next().unwrap_or(sup.as_str());
                    if sup == target_owner || sup_bare == target_owner_bare {
                        return false;
                    }
                    next.push(sup.clone());
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        true
    }

    /// Swift: a bare call cannot reach a declaration in a different Swift
    /// module unless the caller's file shares a module with the target or
    /// explicitly imports one of the target's modules.
    pub(super) fn swift_module_is_out_of_scope(&self, ext: &Extraction, target_file: &str) -> bool {
        if ext.file_path == target_file {
            return false;
        }
        let Some(target_modules) = self
            .swift_module_by_file
            .get(target_file)
            .filter(|mods| !mods.is_empty())
        else {
            return false;
        };
        if let Some(caller_modules) = self.swift_module_by_file.get(&ext.file_path) {
            if caller_modules.iter().any(|m| target_modules.contains(m)) {
                return false;
            }
        }
        let imported = ext.imports.iter().any(|imp| {
            self.swift_module_named_by(&imp.module_specifier)
                .is_some_and(|m| target_modules.iter().any(|tm| tm == m))
        });
        !imported
    }

    /// Shared `UniqueGlobal` scope guard across calls, references, and route
    /// bindings.
    ///
    /// - Python has no implicit cross-file globals: an unimported bare name
    ///   never reaches a declaration in another file, so `UniqueGlobal` must
    ///   abstain whenever `target_file != ext.file_path`.
    /// - Swift declarations in another module are unreachable without sharing
    ///   or importing that module (`swift_module_is_out_of_scope`). For bare
    ///   Swift sites (`check_swift_bare_scope`), nested types and methods are
    ///   additionally restricted to their declaring type / subtype hierarchy
    ///   (`swift_nested_type_is_out_of_scope`, `swift_method_is_out_of_scope`).
    pub(super) fn unique_global_is_out_of_scope(
        &self,
        ext: &Extraction,
        family: LangFamily,
        caller: Option<&str>,
        target_file: &str,
        target_identity: &str,
        check_swift_bare_scope: bool,
    ) -> bool {
        if family == LangFamily::Python && target_file != ext.file_path {
            return true;
        }
        if family == LangFamily::Swift {
            if self.swift_module_is_out_of_scope(ext, target_file) {
                return true;
            }
            if check_swift_bare_scope
                && (self.swift_nested_type_is_out_of_scope(
                    &ext.file_path,
                    caller,
                    target_file,
                    target_identity,
                ) || self.swift_method_is_out_of_scope(
                    &ext.file_path,
                    caller,
                    target_file,
                    target_identity,
                ))
            {
                return true;
            }
        }
        false
    }

    /// Whether a build plugin may import `target` into `caller` with no
    /// `import` line. See [`Self::bare_call_module_boundary_out_of_scope`].
    fn js_auto_import_reaches(caller: &str, target: &str) -> bool {
        let under = |path: &str, dir: &str| {
            path.rsplit_once('/')
                .is_some_and(|(parents, _)| parents.split('/').any(|part| part == dir))
        };
        // `utils/` and `stores/` are ordinary names elsewhere, so the caller has
        // to be a Vue file, a composable or a Nuxt server handler as well.
        under(target, "composables")
            || ((caller.ends_with(".vue") || under(caller, "composables"))
                && (under(target, "utils") || under(target, "stores")))
            || (under(caller, "server") && under(target, "server") && under(target, "utils"))
    }

    /// Module- and package-boundary guard for bare `UniqueGlobal` call sites.
    ///
    /// - Go has no implicit cross-package bare globals: an unimported bare call
    ///   cannot cross a package directory boundary unless the caller has a
    ///   dot-import (`import . "..."`).
    /// - JS/TS ES modules (`.ts`, `.tsx`, `.mts`, `.cts`, `.mjs`, `.cjs`,
    ///   `.svelte`, `.vue`, `.astro`) do not expose bare cross-file globals to
    ///   importing modules unless the target is an ambient `.d.ts`/`.d.mts`/
    ///   `.d.cts` declaration or HTML `<script>`.
    /// - Nuxt, and `unplugin-auto-import` in a Vue project, import what is
    ///   declared under `composables/`, `utils/` and `stores/` without an
    ///   `import` line, so a call into one of those is not declined for lacking
    ///   it. Only paths are read, so no other file's edit changes the answer.
    pub(super) fn bare_call_module_boundary_out_of_scope(
        &self,
        ext: &Extraction,
        family: LangFamily,
        target_file: &str,
    ) -> bool {
        if target_file == ext.file_path {
            return false;
        }
        if family == LangFamily::Go {
            let same_package = Self::parent_dir(&ext.file_path) == Self::parent_dir(target_file);
            let has_dot_import = ext
                .imports
                .iter()
                .any(|imp| imp.alias.as_deref() == Some("."));
            return !same_package && !has_dot_import;
        }
        if family == LangFamily::JsTs {
            let is_ambient_or_html = target_file.ends_with(".d.ts")
                || target_file.ends_with(".d.mts")
                || target_file.ends_with(".d.cts")
                || ext.language == "html"
                || target_file.ends_with(".html");
            if !is_ambient_or_html && !ext.imports.is_empty() {
                let is_module_path = |p: &str| {
                    p.ends_with(".ts")
                        || p.ends_with(".tsx")
                        || p.ends_with(".mts")
                        || p.ends_with(".cts")
                        || p.ends_with(".mjs")
                        || p.ends_with(".cjs")
                        || p.ends_with(".svelte")
                        || p.ends_with(".vue")
                        || p.ends_with(".astro")
                };
                if is_module_path(target_file)
                    && !Self::js_auto_import_reaches(&ext.file_path, target_file)
                {
                    return true;
                }
            }
        }
        false
    }
}
