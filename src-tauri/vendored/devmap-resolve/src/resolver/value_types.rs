use super::*;

/// One file's spans in order of their starts, asked which lie inside another.
///
/// Every module-level declaration asks what its own span holds. Scanning the
/// file for each costs the square of a long run of `const b = a;`.
struct SpanIndex<'a, T> {
    by_start: Vec<(&'a Span, &'a T)>,
}

impl<'a, T> SpanIndex<'a, T> {
    fn new(items: impl Iterator<Item = (&'a Span, &'a T)>) -> Self {
        let mut by_start: Vec<_> = items.collect();
        by_start.sort_by_key(|(span, _)| span.start_byte);
        Self { by_start }
    }

    /// The items whose span starts and ends inside `outer`, by start.
    fn within<'i>(&'i self, outer: &'i Span) -> impl Iterator<Item = &'a T> + 'i {
        let first = self
            .by_start
            .partition_point(|(span, _)| span.start_byte < outer.start_byte);
        self.by_start[first..]
            .iter()
            .take_while(|(span, _)| span.start_byte <= outer.end_byte)
            .filter(|(span, _)| span.end_byte <= outer.end_byte)
            .map(|(_, item)| *item)
    }
}

#[derive(Clone, Copy)]
pub(super) enum CallTypeArgs<'a> {
    Kotlin(&'a devmap_extract::model::KotlinCallTypeArg),
    Cpp(&'a devmap_extract::model::CppCallTypeArg),
}

impl Resolver {
    /// The one indexed `Class`/`Struct` called `name` in a family `family`
    /// admits, or `None` when there is no such type or more than one.
    ///
    /// The same test the receiver maps have always applied before binding a
    /// name to a type: a type the corpus declares twice cannot be dispatched
    /// on, so it types nothing.
    pub(super) fn unique_indexed_type(&self, family: LangFamily, name: &str) -> bool {
        self.symbol_index.get(name).is_some_and(|candidates| {
            candidates
                .iter()
                .filter(|(_, kind, candidate_family, _)| {
                    family.admits(*candidate_family)
                        && (matches!(kind, SymbolKind::Class | SymbolKind::Struct)
                            || (family == LangFamily::Kotlin && *kind == SymbolKind::Interface))
                })
                .count()
                == 1
        })
    }

    pub(super) fn has_any_indexed_type(&self, family: LangFamily, name: &str) -> bool {
        self.symbol_index.get(name).is_some_and(|candidates| {
            candidates.iter().any(|(_, kind, candidate_family, _)| {
                family.admits(*candidate_family)
                    && matches!(
                        kind,
                        SymbolKind::Class | SymbolKind::Struct | SymbolKind::Interface
                    )
            })
        })
    }

    /// Fill [`Self::module_value_types`] for one file.
    ///
    /// A module-scope value is typed by its declaration's **initializer** —
    /// the outermost reference the extractor attached to the declared name
    /// inside the declaration's own span. "Outermost" is the earliest start:
    /// in `new Service(makeDep())` the constructor begins before its
    /// arguments, and every argument carries the same `assigned_to`, so taking
    /// any of them would type the singleton by its dependency. A tie at the
    /// earliest offset is two readings of one expression and abstains.
    ///
    /// Withdrawn — never re-answered — when anything else in the file assigns
    /// the name a constructor or call: a second module-level assignment, or a
    /// function that reassigns it (`function swap() { svc = new Other(); }`).
    /// A function-local of the same name is indistinguishable from that
    /// reassignment in the extraction, so it withdraws the answer too; that
    /// costs an abstention, where reading it the other way would cost a
    /// confidently wrong edge.
    /// Record the module-scope JS/TS values nothing can call.
    ///
    /// A `Variable` the extractor tagged [`devmap_extract::model::JS_LITERAL_CONSTANT`]
    /// holds a number, a string, a regular expression, or an array or object of
    /// such: none is callable, so an edge `Calls` it is a false one. The import rung bound
    /// `import { DEFAULT_SCOPE } from './x'; DEFAULT_SCOPE()` to the constant,
    /// and a barrel made the same shape reachable through more specifiers.
    ///
    /// Only a declaration the extractor read as literal is recorded. `const hook =
    /// createHook()`, `const alias = other` and `const { a } = obj` all carry a
    /// call or a name, so they stay targets: what they hold is not known.
    pub(super) fn index_inert_values(&mut self, ext: &Extraction, family: LangFamily) {
        if family != LangFamily::JsTs {
            return;
        }
        // A symbol's identity is its kind, its file and its name. The set is
        // keyed `file::name`, which a function and a variable of one name share
        // (`exports.x = 3; function x() {}`), so a name is recorded only when
        // the literal-constant variable is the one symbol of it in the file:
        // demoting a call at the function would be a false demotion.
        let mut by_name: BTreeMap<&str, usize> = BTreeMap::new();
        for symbol in &ext.symbols {
            *by_name.entry(symbol.qualified_name.as_str()).or_default() += 1;
        }
        for symbol in &ext.symbols {
            if symbol.kind != SymbolKind::Variable
                || symbol.parent_symbol.as_deref() != Some(ext.file_path.as_str())
            {
                continue;
            }
            if symbol.signature.as_deref() == Some(devmap_extract::model::JS_LITERAL_CONSTANT)
                && by_name.get(symbol.qualified_name.as_str()).copied() == Some(1)
            {
                self.inert_values.insert(symbol.qualified_name.clone());
            }
        }
    }

    pub(super) fn index_module_value_types(&mut self, ext: &Extraction, family: LangFamily) {
        let mut declarations: BTreeMap<&str, Vec<&Span>> = BTreeMap::new();
        for symbol in &ext.symbols {
            if symbol.kind == SymbolKind::Variable
                && symbol.parent_symbol.as_deref() == Some(ext.file_path.as_str())
            {
                declarations
                    .entry(symbol.name.as_str())
                    .or_default()
                    .push(&symbol.span);
            }
        }
        // An unexported Go package var is no symbol — the extractor publishes
        // only exported package bindings — but its initializer is bound to its
        // name at package scope. Go has no package-level statements other than
        // declarations, and forbids declaring a name twice in a package, so the
        // whole file is that declaration's span: every package-scope reference
        // bound to the name belongs to it.
        if ext.language == "go" {
            if let Some(file_span) = ext
                .symbols
                .iter()
                .find(|symbol| symbol.kind == SymbolKind::File)
                .map(|symbol| &symbol.span)
            {
                for reference in &ext.references {
                    let Some(bound) = reference.assigned_to.as_deref() else {
                        continue;
                    };
                    if reference.enclosing_symbol.is_none()
                        && matches!(
                            reference.kind,
                            ReferenceKind::Constructor | ReferenceKind::Call
                        )
                        && !declarations.contains_key(bound)
                    {
                        declarations.insert(bound, vec![file_span]);
                    }
                }
            }
        }
        if declarations.is_empty() {
            return;
        }
        // Members are read only for a value import, which Go does not have —
        // and a Go declaration's span may be the whole file, which would make
        // every symbol in it a member.
        let member_spans = (ext.language != "go").then(|| {
            let symbols = SpanIndex::new(ext.symbols.iter().map(|symbol| (&symbol.span, symbol)));
            let reads = SpanIndex::new(
                ext.references
                    .iter()
                    .filter(|reference| {
                        reference.enclosing_symbol.is_none()
                            && reference.receiver_expr.is_none()
                            && matches!(reference.kind, ReferenceKind::Name)
                    })
                    .map(|reference| (&reference.span, reference)),
            );
            (symbols, reads)
        });
        // The constructions and calls assigned to each declared name, in the
        // order the file's references hold them.
        let mut assigned: std::collections::HashMap<&str, Vec<&ExtractedReference>> =
            std::collections::HashMap::new();
        for reference in &ext.references {
            if !matches!(
                reference.kind,
                ReferenceKind::Constructor | ReferenceKind::Call
            ) {
                continue;
            }
            if let Some(bound) = reference.assigned_to.as_deref() {
                if declarations.contains_key(bound) {
                    assigned.entry(bound).or_default().push(reference);
                }
            }
        }
        let calls = CallIndex::new(&ext.calls);
        for (name, spans) in declarations {
            // Two module-level declarations of one name: the type is whichever
            // ran last, which is not a fact the extraction holds.
            let [span] = spans.as_slice() else {
                continue;
            };
            // What the declaration itself spells: methods written inside it,
            // and names it reads at module scope (`{ get, post }`). A name read
            // inside one of those methods' bodies has an enclosing symbol and
            // is not a member.
            if let Some((symbols, reads)) = &member_spans {
                let members: BTreeSet<String> = symbols
                    .within(span)
                    .filter(|symbol| symbol.name != name)
                    .map(|symbol| symbol.name.clone())
                    .chain(reads.within(span).map(|reference| reference.name.clone()))
                    .collect();
                if !members.is_empty() {
                    self.module_value_members
                        .insert((ext.file_path.clone(), name.to_string()), members);
                }
            }
            let mut earliest: Option<(usize, &ExtractedReference)> = None;
            let mut tied = false;
            let mut reassigned = false;
            for reference in assigned.get(name).into_iter().flatten().copied() {
                let in_declaration = reference.enclosing_symbol.is_none()
                    && reference.span.start_byte >= span.start_byte
                    && reference.span.end_byte <= span.end_byte;
                if !in_declaration {
                    reassigned = true;
                    break;
                }
                if reference.kind == ReferenceKind::Call
                    && family == LangFamily::JsTs
                    && reference.initializer_shape(&calls).is_some_and(|shape| {
                        matches!(
                            shape.as_str(),
                            "$state" | "$state.raw" | "$derived" | "untrack"
                        )
                    })
                {
                    continue;
                }
                match earliest {
                    Some((start, _)) if reference.span.start_byte > start => {}
                    Some((start, _)) if reference.span.start_byte == start => tied = true,
                    _ => {
                        earliest = Some((reference.span.start_byte, reference));
                        tied = false;
                    }
                }
            }
            if reassigned || tied {
                continue;
            }
            let Some((_, initializer)) = earliest else {
                continue;
            };
            let key = (ext.file_path.clone(), name.to_string());
            if self.unique_indexed_type(family, &initializer.name) {
                self.module_value_types
                    .insert(key, initializer.name.clone());
            } else if initializer.kind == ReferenceKind::Call {
                // A factory. Its declaration may sit in a file not yet indexed,
                // so the shape is kept and resolved when it is read.
                if let Some(shape) = initializer.initializer_shape(&calls) {
                    self.module_value_factories.insert(key, (family, shape));
                }
            }
        }
    }

    /// The class a module-scope value `name` declared in `file` is an instance
    /// of, following a re-export chain to the file that declares it, and — for
    /// Go — to the sibling file of the same package that declares it.
    pub(super) fn module_value_type(&self, file: &str, name: &str) -> Option<String> {
        if let Some(found) = self.module_value_type_in(file, name) {
            return Some(found);
        }
        if let Some(terminal) = self.reexport_chains.get(&format!("{file}::{name}")) {
            let (declaring_file, declared) = terminal.rsplit_once("::")?;
            return self.module_value_type_in(declaring_file, declared);
        }
        self.go_package_value_type(file, name)
    }

    /// The type one file's own declaration of `name` gives it: a constructor
    /// initializer recorded at index time, or a factory resolved now.
    pub(super) fn module_value_type_in(&self, file: &str, name: &str) -> Option<String> {
        let key = (file.to_string(), name.to_string());
        if let Some(found) = self.module_value_types.get(&key) {
            return Some(found.clone());
        }
        let (family, shape) = self.module_value_factories.get(&key)?;
        // The factory's receiver may be another module value, whose own factory
        // is asked in turn. `x = x.go()`, or two values built from each other,
        // come back to the first question, which has no answer.
        thread_local! {
            static ASKED: std::cell::RefCell<Vec<(String, String)>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        struct Asked;
        impl Drop for Asked {
            fn drop(&mut self) {
                ASKED.with_borrow_mut(|asked| asked.pop());
            }
        }
        let _asked = ASKED.with_borrow_mut(|asked| {
            (asked.len() < Self::MODULE_VALUE_MAX_DEPTH && !asked.contains(&key)).then(|| {
                asked.push(key);
                Asked
            })
        })?;
        self.factory_return_type(*family, file, None, shape)
    }

    /// How many module values, each built by a call on the next, are followed.
    /// The walk recurses, so its depth is bounded; a value past it has no type.
    const MODULE_VALUE_MAX_DEPTH: usize = 32;

    /// A Go package-level value declared in another file of `file`'s package.
    ///
    /// A Go package is one namespace spread over its files, so
    /// `defaultRegistry.Add()` in `register.go` names the `var` in
    /// `registry.go` with no import between them. Only an answer every
    /// declaring file agrees on is given: two build-constrained files may each
    /// declare the name, and they need not agree.
    pub(super) fn go_package_value_type(&self, file: &str, name: &str) -> Option<String> {
        if !file.ends_with(".go") || !Self::is_plain_ident(name) {
            return None;
        }
        let package = self.go_package_by_file.get(file)?;
        let mut found: Option<String> = None;
        for sibling in self.go_files_in_dir(&Self::parent_dir(file)) {
            if sibling == file || self.go_package_by_file.get(&sibling) != Some(package) {
                continue;
            }
            let key = (sibling.clone(), name.to_string());
            if !self.module_value_types.contains_key(&key)
                && !self.module_value_factories.contains_key(&key)
            {
                continue;
            }
            let typed = self.module_value_type_in(&sibling, name)?;
            match &found {
                Some(existing) if existing != &typed => return None,
                _ => found = Some(typed),
            }
        }
        found
    }

    /// The language family a file was indexed under, read from its own `File`
    /// symbol so it cannot disagree with the family its symbols carry.
    pub(super) fn family_of_file(&self, file: &str) -> Option<LangFamily> {
        self.symbol_index
            .get(file)?
            .iter()
            .find_map(|(path, kind, family, _)| {
                (path == file && *kind == SymbolKind::File).then_some(*family)
            })
    }

    /// Resolve a factory call `shape` written in `file` (inside `scope`) to the
    /// one declaration `(callee_file, callee_qualified_name)` it calls, using
    /// only deterministic rungs (same-file, named import, imported module
    /// handle, or unique static method).
    pub(super) fn resolve_factory_callee(
        &self,
        family: LangFamily,
        file: &str,
        scope: Option<&str>,
        shape: &str,
    ) -> Option<(String, String)> {
        let shape = shape.trim();
        if shape.ends_with("{..}") || shape.ends_with("::new") {
            // Constructor shapes have their own rung, which needs no callee.
            return None;
        }
        let operator = (family == LangFamily::Swift
            && !shape.is_empty()
            && !shape.chars().any(|c| c.is_alphanumeric() || c == '_'))
        .then(|| {
            // `a <+> b`: the operator's own declaration says what it returns.
            let mut declared =
                self.symbol_index
                    .get(shape)?
                    .iter()
                    .filter(|(_, kind, candidate, _)| {
                        *kind == SymbolKind::Method && family.admits(*candidate)
                    });
            let (file, _, _, identity) = declared.next()?;
            declared
                .next()
                .is_none()
                .then(|| (file.clone(), identity.to_string()))
        });
        if let Some(found) = operator {
            found
        } else if let Some((owner, function)) = shape.rsplit_once("::") {
            let owner = owner.rsplit("::").next()?;
            self.unique_type_method(family, owner, function)
        } else if let Some((receiver, function)) = shape.rsplit_once('.') {
            let root = Self::path_root(receiver);
            let shadowed = scope.is_some_and(|scope| self.scope_shadows(family, file, scope, root));
            if !Self::is_plain_ident(function) || (shadowed && family != LangFamily::CSharp) {
                return None;
            }
            if Self::is_plain_ident(receiver) && !shadowed {
                let module = self
                    .import_binding_at(family, file, scope, receiver)
                    .filter(|_| !self.is_value_import(file, receiver));
                match module {
                    Some((module_file, _)) => {
                        if family == LangFamily::JsTs {
                            self.lookup_module_member_from(
                                family,
                                file,
                                super::rust_site_scope::Site::of(0),
                                module_file,
                                function,
                            )
                        } else {
                            self.lookup_in_package(module_file, function)
                        }
                    }
                    // `Svc.create()`: a static factory on a type this corpus
                    // declares once.
                    None if self.unique_indexed_type(family, receiver) => {
                        self.unique_type_method(family, receiver, function)
                    }
                    None => {
                        if family == LangFamily::CStyle {
                            let ns = receiver.replace('.', "::");
                            let hits = self.cpp_ns_call_targets(file, &ns, function);
                            if hits.len() == 1 {
                                return hits.into_iter().next();
                            }
                        }
                        let base_type = self.receiver_type_for(file, scope, receiver, None)?;
                        let key = (family, base_type, function.to_string());
                        self.type_methods.get(&key)?.first().cloned()
                    }
                }
            } else {
                if let Some(base_type) = self.receiver_type_for(file, scope, receiver, None) {
                    let key = (family, base_type, function.to_string());
                    if let Some(hit) = self.type_methods.get(&key).and_then(|v| v.first()).cloned()
                    {
                        return Some(hit);
                    }
                }
                if family == LangFamily::JsTs && !shadowed {
                    return self
                        .ts_export_graph_resolve_receiver_member(file, scope, receiver, function);
                }
                None
            }
        } else {
            if !Self::is_plain_ident(shape)
                || scope.is_some_and(|scope| self.scope_shadows(family, file, scope, shape))
            {
                return None;
            }
            if family == LangFamily::Kotlin {
                if let Some(owner) = scope
                    .and_then(|s| self.self_type_at(file, LangFamily::Kotlin, s))
                    .or_else(|| {
                        scope
                            .and_then(|s| s.strip_prefix(&format!("{file}::")))
                            .filter(|rest| !rest.is_empty() && !rest.contains('.'))
                            .map(str::to_string)
                    })
                {
                    if let Some(hits) =
                        self.type_methods
                            .get(&(LangFamily::Kotlin, owner, shape.to_string()))
                    {
                        let same_file: Vec<_> =
                            hits.iter().filter(|(path, _)| path == file).collect();
                        if same_file.len() == 1 {
                            return Some(same_file[0].clone());
                        }
                        if same_file.len() > 1 {
                            return None;
                        }
                    }
                }
            }
            match self.lookup_in_package(file, shape) {
                Some(found) => Some(found),
                None => {
                    if family == LangFamily::CStyle {
                        let hits = self.cpp_ns_call_targets(file, "", shape);
                        if hits.len() == 1 {
                            return hits.into_iter().next();
                        }
                    }
                    if family == LangFamily::Swift {
                        if let Some((target_file, target_sym, _)) =
                            self.same_swift_module_target(file, shape, |kind| {
                                matches!(kind, SymbolKind::Function | SymbolKind::Method)
                            })
                        {
                            return Some((target_file, target_sym));
                        }
                    }
                    if family == LangFamily::Python
                        && !self.python_bare_name_has_one_provider(file, shape)
                    {
                        return None;
                    }
                    let (target, declared) = self.import_binding_at(family, file, scope, shape)?;
                    self.lookup_in_package(target, declared)
                }
            }
        }
    }

    /// Look up the factory call `(declaring_file, factory_shape)` that
    /// initialized a JS/TS module-scope `const` reached as `receiver` in
    /// `file` — same-file, named import, re-export chain, default import, or
    /// `ns.value` on a namespace import.
    pub(super) fn js_module_value_factory(
        &self,
        file: &str,
        receiver: &str,
    ) -> Option<(String, String)> {
        let lookup_in = |module_file: &str, name: &str| -> Option<(String, String)> {
            if let Some((LangFamily::JsTs, shape)) = self
                .module_value_factories
                .get(&(module_file.to_string(), name.to_string()))
            {
                return Some((module_file.to_string(), shape.clone()));
            }
            if let Some((terminal_file, terminal_name)) = self
                .reexport_chains
                .get(&format!("{module_file}::{name}"))
                .and_then(|terminal| terminal.rsplit_once("::"))
            {
                if let Some((LangFamily::JsTs, shape)) = self
                    .module_value_factories
                    .get(&(terminal_file.to_string(), terminal_name.to_string()))
                {
                    return Some((terminal_file.to_string(), shape.clone()));
                }
            }
            None
        };
        if Self::is_plain_ident(receiver) {
            if let Some(found) = lookup_in(file, receiver) {
                return Some(found);
            }
            if let Some((declaring_file, declared)) = self
                .value_imports
                .get(&(file.to_string(), receiver.to_string()))
            {
                return lookup_in(declaring_file, declared);
            }
            if let Some((module_file, _)) = self
                .import_bindings
                .get(file)
                .and_then(|bindings| bindings.get(receiver))
            {
                if let Some(declared) = self.default_exports.get(module_file) {
                    return lookup_in(module_file, declared);
                }
            }
            return None;
        }
        let (root, member) = Self::one_hop_field(receiver)?;
        if self.is_value_import(file, root) {
            return None;
        }
        let (module_file, _) = self.import_bindings.get(file)?.get(root)?;
        lookup_in(module_file, member)
    }

    /// The nominal type a factory call returns, from the callee's written
    /// return type: `NewRegistry` → `Registry` for `func NewRegistry()
    /// *Registry`, `svc.make` → `Svc`, `Svc::open` → `Svc`.
    ///
    /// The callee is found the way the call ladder would find it, and only by
    /// rungs that name one declaration: a file-level function of this file (or
    /// of its Go package), a named import, a member of an imported module
    /// handle, or an associated function of a type. A bare callee the scope
    /// binds itself — a parameter or a local closure named `make` — is not the
    /// module's `make`, so it abstains. The answer must be a single indexed
    /// class or struct; a generic, a tuple, `Promise<T>` or an optional names
    /// no type a method can be dispatched on, and `admissible_nominal_type`
    /// refuses each.
    pub(super) fn factory_return_type(
        &self,
        family: LangFamily,
        file: &str,
        scope: Option<&str>,
        shape: &str,
    ) -> Option<String> {
        self.factory_return_type_with_args(family, file, scope, shape, None)
    }

    pub(super) fn factory_return_type_with_args(
        &self,
        family: LangFamily,
        file: &str,
        scope: Option<&str>,
        shape: &str,
        call_type_args: Option<CallTypeArgs<'_>>,
    ) -> Option<String> {
        let (awaited, shape) = match shape.strip_prefix("await ") {
            Some(rest) => (true, rest),
            None => (false, shape),
        };
        if family == LangFamily::Kotlin {
            if let Some((recv, method)) = shape.trim().rsplit_once('.') {
                if Self::kotlin_stdlib_string_method(method)
                    && self.receiver_type_for(file, scope, recv, None).as_deref() == Some("String")
                {
                    return Some("String".to_string());
                }
            }
        }
        let cpp_cta = match call_type_args {
            Some(CallTypeArgs::Cpp(cta)) => Some(cta),
            _ => None,
        };
        if family == LangFamily::CStyle
            && matches!(
                shape.trim(),
                "std.make_unique" | "std.make_shared" | "::std.make_unique" | "::std.make_shared"
            )
        {
            return self.cpp_stdlib_smart_ptr_type(file, cpp_cta?);
        }
        if family == LangFamily::JsTs && shape.contains("().") {
            return self.structural_value_nominal_type(file, scope, shape);
        }
        let Some((callee_file, callee)) = self.resolve_factory_callee(family, file, scope, shape)
        else {
            if family == LangFamily::CStyle && matches!(shape.trim(), "make_unique" | "make_shared")
            {
                return self.cpp_stdlib_smart_ptr_type(file, cpp_cta?);
            }
            return None;
        };
        // A Python callable a decorator may wrap returns whatever the decorator
        // makes of it, not what its own annotation says.
        if family == LangFamily::Python
            && self
                .python_decorated
                .contains(&(callee_file.clone(), callee.clone()))
        {
            return None;
        }
        let Some(written) = self
            .return_types
            .get(&(callee_file.clone(), callee.clone()))
        else {
            if family == LangFamily::JsTs {
                return self.structural_value_nominal_type(file, scope, shape);
            }
            return None;
        };
        let mut from_call_site = false;
        let instantiated_cpp: Option<String> = if family == LangFamily::CStyle {
            if let Some(fact) = self
                .cpp_template_fn_facts
                .get(&(callee_file.clone(), callee.clone()))
            {
                let (substituted, did_sub) =
                    Self::cpp_instantiate_template_return(written, &fact.type_params, cpp_cta)?;
                from_call_site = did_sub;
                Some(substituted)
            } else {
                None
            }
        } else {
            None
        };
        let effective_written = instantiated_cpp.as_deref().unwrap_or(written.as_str());
        let mut nominal = if awaited {
            Self::admissible_awaited_nominal_type_for(Some(family), effective_written)?
        } else {
            Self::admissible_nominal_type_for(Some(family), effective_written)?
        };
        if nominal == "Self" {
            nominal = self.declaring_type_of(&callee_file, &callee)?.to_string();
        }
        if family == LangFamily::Kotlin {
            if let Some(fact) = self
                .kotlin_fn_facts
                .get(&(callee_file.clone(), callee.clone()))
            {
                if let Some(tp_idx) = fact.type_params.iter().position(|tp| tp == &nominal) {
                    let Some(CallTypeArgs::Kotlin(cta)) = call_type_args else {
                        return None;
                    };
                    let instantiated = cta.type_args.get(tp_idx).or_else(|| {
                        fact.class_type_params.iter().find_map(|(arg_idx, tp)| {
                            (tp == &nominal).then(|| {
                                cta.class_arg_types
                                    .iter()
                                    .find_map(|(idx, ty)| (idx == arg_idx).then_some(ty))
                            })?
                        })
                    })?;
                    nominal = Self::admissible_nominal_type(instantiated)?;
                    from_call_site = true;
                }
            }
            // Validate Kotlin return types against the lexical/package/import
            // scope where the type name was written so external imports,
            // aliases, nested classes, and other packages' namesakes never
            // hijack the receiver type.
            let type_site_file = if from_call_site {
                file
            } else {
                callee_file.as_str()
            };
            let site = names::NameSite {
                file: type_site_file,
                language: "kotlin",
                enclosing: None,
                byte_offset: 0,
                call: false,
            };
            match self.resolve_name(&site, &nominal, names::Namespace::Type) {
                names::NameVerdict::Decl(id) => {
                    // Only accept top-level Kotlin classes/interfaces (never a
                    // Java class, a nested type reached bare, or a `typealias`
                    // which the Kotlin extractor records as `SymbolKind::Struct`).
                    let is_kotlin_top_level = id.file.ends_with(".kt")
                        && self.jvm_row_of(&id).is_some_and(|idx| {
                            let row = &self.jvm_decl_rows[idx];
                            row.top_level
                                && matches!(row.kind, SymbolKind::Class | SymbolKind::Interface)
                        });
                    if !is_kotlin_top_level {
                        return None;
                    }
                    // Must still be unique or resolve to the same type in both files.
                    if self.unique_indexed_type(LangFamily::Kotlin, &nominal)
                        || (id.file.as_ref() == file && id.file.as_ref() == callee_file.as_str())
                    {
                        return Some(nominal);
                    }
                    return None;
                }
                names::NameVerdict::External(fqn) if fqn.starts_with("kotlin.") => {
                    // Default-imported Kotlin stdlib receiver type (e.g.
                    // `List<String>`, `Map<String, List<Int>>`, `String`).
                    if !self.has_any_indexed_type(LangFamily::Kotlin, &nominal) {
                        return Some(nominal);
                    }
                    return None;
                }
                names::NameVerdict::Unbound | names::NameVerdict::MaybeExternal => {
                    // Unindexed receiver type in the same file when no repo
                    // Kotlin type or external import shares the name.
                    if !from_call_site
                        && callee_file == file
                        && !self.has_any_indexed_type(LangFamily::Kotlin, &nominal)
                        && !self
                            .external_imports
                            .get(type_site_file)
                            .is_some_and(|m| m.contains_key(&nominal))
                        && !self
                            .unindexed_local_imports
                            .get(type_site_file)
                            .is_some_and(|m| m.contains_key(&nominal))
                    {
                        return Some(nominal);
                    }
                    return None;
                }
                _ => return None,
            }
        }
        // The annotation is a name in the callee's file, which the caller may
        // not share: read it there (an alias is the class it aliases).
        if family == LangFamily::Python && callee_file != file {
            nominal = self.python_annotation_class(&callee_file, &nominal)?;
        }
        let type_check_file = if from_call_site {
            file
        } else {
            callee_file.as_str()
        };
        (self.unique_indexed_type(family, &nominal)
            || (family == LangFamily::JsTs && self.unique_js_ts_interface(&nominal))
            || self.names_one_type_in_both(file, type_check_file, &nominal))
        .then_some(nominal)
    }

    /// Resolve `std::make_unique<T>(...)` / `std::make_shared<T>(...)` directly
    /// from the call-site template type argument when it names a single
    /// unambiguous in-repo nominal type.
    fn cpp_stdlib_smart_ptr_type(
        &self,
        file: &str,
        cta: &devmap_extract::model::CppCallTypeArg,
    ) -> Option<String> {
        let [only] = cta.type_args.as_slice() else {
            return None;
        };
        let nominal = Self::admissible_nominal_type_for(Some(LangFamily::CStyle), only)?;
        (self.unique_indexed_type(LangFamily::CStyle, &nominal)
            || self.names_one_type_in_both(file, file, &nominal))
        .then_some(nominal)
    }

    /// Resolve a C++ stdlib smart-pointer factory call (`std::make_unique<T>`,
    /// `std::make_shared<T>`, or unqualified `make_unique<T>` / `make_shared<T>`)
    /// to a constructor `Calls -> T` target when `T` is a single admissible
    /// nominal type that resolves unambiguously in the repository.
    pub(super) fn resolve_cpp_stdlib_smart_ptr_ctor(
        &self,
        ext: &Extraction,
        call: &ExtractedCall,
    ) -> Option<Resolution> {
        if !matches!(call.callee_name.as_str(), "make_unique" | "make_shared") {
            return None;
        }
        if !matches!(
            call.receiver_expr.as_deref(),
            None | Some("std") | Some("::std")
        ) {
            return None;
        }
        let cta = ext
            .cpp_call_type_args
            .iter()
            .find(|cta| cta.start_byte == call.span.start_byte)?;
        let [only] = cta.type_args.as_slice() else {
            return None;
        };
        let nominal = Self::admissible_nominal_type_for(Some(LangFamily::CStyle), only)?;
        if let Some((target_file, target_symbol)) = self.lookup_in_package(&ext.file_path, &nominal)
        {
            let is_nominal = self.symbol_index.get(&nominal).is_some_and(|candidates| {
                candidates
                    .iter()
                    .any(|(path, kind, candidate_family, identity)| {
                        *path == target_file
                            && **identity == *target_symbol
                            && LangFamily::CStyle.admits(*candidate_family)
                            && matches!(kind, SymbolKind::Class | SymbolKind::Struct)
                    })
            });
            if is_nominal {
                return Some(if target_file == ext.file_path {
                    Resolution::SameFile {
                        target_symbol,
                        target_file,
                    }
                } else {
                    Resolution::ImportScoped {
                        target_symbol,
                        target_file,
                        imported_from: format!("std::{}", call.callee_name),
                    }
                });
            }
        }
        let candidates = self.symbol_index.get(&nominal)?;
        let mut hits = candidates.iter().filter(|(_, kind, candidate_family, _)| {
            LangFamily::CStyle.admits(*candidate_family)
                && matches!(kind, SymbolKind::Class | SymbolKind::Struct)
        });
        let (target_file, _, _, target_symbol) = hits.next()?;
        if hits.next().is_some() {
            return None;
        }
        Some(if target_file == &ext.file_path {
            Resolution::SameFile {
                target_symbol: target_symbol.to_string(),
                target_file: target_file.clone(),
            }
        } else {
            Resolution::ImportScoped {
                target_symbol: target_symbol.to_string(),
                target_file: target_file.clone(),
                imported_from: format!("std::{}", call.callee_name),
            }
        })
    }

    /// Substitute C++ template type parameters in a written return type string
    /// (e.g. `std::unique_ptr<T>` with `T = Service` -> `std::unique_ptr<Service>`)
    /// before `CPP_DEREF_TRANSPARENT` unwrapping.
    ///
    /// Returns `Some((instantiated, did_substitute))` on success, or `None` to
    /// abstain when a referenced type parameter is missing a call-site argument
    /// or participates in a dependent member type (`T::type`).
    fn cpp_instantiate_template_return(
        written: &str,
        type_params: &[String],
        cta: Option<&devmap_extract::model::CppCallTypeArg>,
    ) -> Option<(String, bool)> {
        let mut out = String::with_capacity(written.len());
        let mut did_sub = false;
        let bytes = written.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b.is_ascii_alphabetic() || b == b'_' {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let ident = &written[start..i];
                let prev_is_qualifier = written[..start].trim_end().ends_with("::")
                    || written[..start].trim_end().ends_with('.');
                let next_is_qualifier = written[i..].trim_start().starts_with("::");
                if !prev_is_qualifier {
                    if let Some(tp_idx) = type_params.iter().position(|tp| tp == ident) {
                        if next_is_qualifier {
                            return None;
                        }
                        let arg = cta?.type_args.get(tp_idx)?;
                        out.push_str(arg);
                        did_sub = true;
                        continue;
                    }
                }
                out.push_str(ident);
            } else {
                let ch = written[i..].chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        Some((out, did_sub))
    }

    pub(super) fn unique_js_ts_interface(&self, name: &str) -> bool {
        let Some(candidates) = self.symbol_index.get(name) else {
            return false;
        };
        let mut count = 0usize;
        for (_, kind, candidate_family, _) in candidates {
            if !LangFamily::JsTs.admits(*candidate_family) {
                continue;
            }
            if matches!(
                kind,
                SymbolKind::Class | SymbolKind::Struct | SymbolKind::Interface
            ) {
                count += 1;
                if count > 1 {
                    return false;
                }
            }
        }
        count == 1
    }

    /// Whether the callable `scope` binds `name` itself, so a read of it there is
    /// not the module's or an import's. Python asks its scope walk, which also
    /// sees a nested `def`/`class` and the enclosing functions; a function-scope
    /// import is not a shadow here, because the import lookup reads it.
    pub(super) fn scope_shadows(
        &self,
        family: LangFamily,
        file: &str,
        scope: &str,
        name: &str,
    ) -> bool {
        if family == LangFamily::Python {
            return scope != file
                && matches!(
                    self.python_scope_lookup(file, scope, name, 0),
                    Some(super::pytypes::ScopeHit::Local)
                );
        }
        self.scope_declares_local(file, scope, name)
    }

    /// Whether `nominal`, read where the factory wrote it and where the call is
    /// written, is the same one type declaration.
    ///
    /// A type name is what a receiver map holds, and the method rung reads it
    /// in the *caller's* scope — which is how `client := &Client{}` dispatches
    /// in a corpus with a `Client` in every package. A factory's return type is
    /// written in the *callee's* scope, so a name the corpus declares twice is
    /// only safe to hand on when both scopes bind it to one declaration: the
    /// same file, or the same Go package. Anywhere else the caller's `Client`
    /// may be another type, and the corpus-wide uniqueness test decides.
    pub(super) fn names_one_type_in_both(
        &self,
        file: &str,
        callee_file: &str,
        nominal: &str,
    ) -> bool {
        let Some(here) = self.lookup_in_package(file, nominal) else {
            return false;
        };
        if self.lookup_in_package(callee_file, nominal).as_ref() != Some(&here) {
            return false;
        }
        self.symbol_index.get(nominal).is_some_and(|candidates| {
            candidates
                .iter()
                .any(|(path, kind, candidate_family, identity)| {
                    *path == here.0
                        && **identity == *here.1
                        && (matches!(kind, SymbolKind::Class | SymbolKind::Struct)
                            || (*kind == SymbolKind::Interface
                                && LangFamily::JsTs.admits(*candidate_family)))
                })
        })
    }

    /// The one method `type_name` declares called `method`, as `(file,
    /// qualified name)`, or `None` when it declares none or the type name is
    /// declared twice.
    pub(super) fn unique_type_method(
        &self,
        family: LangFamily,
        type_name: &str,
        method: &str,
    ) -> Option<(String, String)> {
        let hits = self
            .type_methods
            .get(&(family, type_name.to_string(), method.to_string()))?;
        let [only] = hits.as_slice() else {
            return None;
        };
        Some(only.clone())
    }

    /// The type of a receiver this file reaches through an import: a named
    /// import of a module-scope instance (`import { svc }`, `from m import
    /// svc`), or one member of an imported module handle (`ns.svc`,
    /// `service_module.service`).
    pub(super) fn imported_receiver_type(&self, file: &str, receiver: &str) -> Option<String> {
        if Self::is_plain_ident(receiver) {
            let (declaring_file, declared) = self
                .value_imports
                .get(&(file.to_string(), receiver.to_string()))?;
            return self.module_value_type(declaring_file, declared);
        }
        let (root, member) = Self::one_hop_field(receiver)?;
        if self.is_value_import(file, root) {
            return None;
        }
        let (module_file, _) = self.import_bindings.get(file)?.get(root)?;
        self.module_value_type(module_file, member)
    }

    /// Whether `member` may be read as a module-level declaration when it is
    /// reached through `receiver`, a name `file` imports.
    ///
    /// A module handle: always — that is what a module member is. An imported
    /// type (`Page.SystematicReview`, `SvcClass.build()`): always, the static
    /// shape. A named import of any other value: only when the value's own
    /// declaration spells the member, which is the object-literal namespace
    /// (`api = { get }`), and never when it is a typed instance — rung 1 owns
    /// that answer, and a method its class lacks is not the module's function.
    pub(super) fn module_member_admitted(&self, file: &str, receiver: &str, member: &str) -> bool {
        let Some((declaring_file, declared)) = self
            .value_imports
            .get(&(file.to_string(), receiver.to_string()))
        else {
            return true;
        };
        if self.imports_a_type(file, receiver) {
            return true;
        }
        if self.module_value_type(declaring_file, declared).is_some() {
            return false;
        }
        self.module_value_members
            .get(&(declaring_file.clone(), declared.clone()))
            .is_some_and(|members| members.contains(member))
    }

    /// Whether `local` in `file` is a named import of a declared value rather
    /// than a module handle. See [`Self::value_imports`].
    pub(super) fn is_value_import(&self, file: &str, local: &str) -> bool {
        self.value_imports
            .contains_key(&(file.to_string(), local.to_string()))
    }

    /// Whether the value `local` imports into `file` is itself a type
    /// declaration. `SvcClass.build()` on an imported class is a static call,
    /// and the literal-type rung below the import rungs answers it; only a
    /// non-type value stops the ladder when its type is unknown.
    pub(super) fn imports_a_type(&self, file: &str, local: &str) -> bool {
        let Some((declaring_file, declared)) = self
            .value_imports
            .get(&(file.to_string(), local.to_string()))
        else {
            return false;
        };
        self.declares_type_at(Some(declaring_file), declared)
    }

    /// Whether `file` declares a class, struct, enum, interface or trait
    /// named `name`; with no `file`, whether any file does.
    pub(super) fn declares_type_at(&self, file: Option<&str>, name: &str) -> bool {
        self.symbol_index.get(name).is_some_and(|candidates| {
            candidates.iter().any(|(path, kind, _, _)| {
                file.is_none_or(|file| path == file)
                    && matches!(
                        kind,
                        SymbolKind::Class
                            | SymbolKind::Struct
                            | SymbolKind::Enum
                            | SymbolKind::Interface
                            | SymbolKind::Trait
                    )
            })
        })
    }

    /// Whether the declaration a named import binds owns a member `member` in
    /// its own file — a factory whose returned object literal declares it
    /// (`registryAdapter(run).tagsForDigest()`), recorded by the extractor as
    /// `registryAdapter.tagsForDigest`. The literal-type rung answers that
    /// shape from the import's own declaring file, so the import-scoped stop
    /// must leave it to that rung rather than pre-empt it.
    pub(super) fn imported_declaration_owns(
        &self,
        family: LangFamily,
        file: &str,
        local: &str,
        member: &str,
    ) -> bool {
        let Some((declaring_file, declared)) = self
            .value_imports
            .get(&(file.to_string(), local.to_string()))
        else {
            return false;
        };
        self.type_methods
            .get(&(family, declared.clone(), member.to_string()))
            .is_some_and(|hits| hits.iter().any(|(path, _)| path == declaring_file))
    }

    /// Record `key -> type_name`, poisoning the key if a second type claims it.
    ///
    /// Last-write-wins here is what made SC9 a *confidently wrong* answer rather
    /// than a missing one: the loser of the race still got resolved, at
    /// DETERMINISTIC confidence, to the wrong type.
    pub(super) fn bind_receiver(
        map: &mut deps::TrackedMap<String, String>,
        poisoned: &mut deps::TrackedSet<String>,
        key: String,
        type_name: &str,
    ) {
        if poisoned.contains(&key) {
            return;
        }
        match map.get(&key) {
            Some(existing) if existing != type_name => {
                map.remove(&key);
                poisoned.insert(key);
            }
            _ => {
                map.insert(key, type_name.to_string());
            }
        }
    }
}

#[cfg(test)]
mod span_index_tests {
    use super::*;

    /// The index holds what a scan of every span finds, for nested, touching,
    /// overlapping, empty and repeated spans alike.
    #[test]
    fn a_span_index_finds_what_a_scan_finds() {
        let mut spans = Vec::new();
        for start in (0..7).rev() {
            for end in start..7 {
                let span = Span {
                    start_byte: start,
                    end_byte: end,
                };
                spans.push(span.clone());
                spans.push(span);
            }
        }
        let index = SpanIndex::new(spans.iter().map(|span| (span, span)));
        for outer in &spans {
            let mut found: Vec<_> = index.within(outer).map(std::ptr::from_ref).collect();
            let mut scanned: Vec<_> = spans
                .iter()
                .filter(|inner| {
                    inner.start_byte >= outer.start_byte && inner.end_byte <= outer.end_byte
                })
                .map(std::ptr::from_ref)
                .collect();
            found.sort();
            scanned.sort();
            assert_eq!(found, scanned, "inside {outer:?}");
        }
    }
}
