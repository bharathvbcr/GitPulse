//! Which declaration a member of a JS/TS module-scope object is.
//!
//! `export const debugLogger = { ...core, clear: clearLogs }` has members its
//! literal does not spell (`core`'s) and members whose value is another
//! declaration (`clearLogs`). The extractor records how each const object is
//! built and every later write that can change it, in source order
//! ([`JsObjectFact`]); this reads those steps the way JavaScript applies them,
//! last write first:
//!
//! * a key written in place, or forwarded from an identifier, is that
//!   declaration — an explicit key after a spread beats it, a later spread
//!   beats an earlier one, a later `w.k = f` beats both;
//! * a spread, `Object.assign` source or alias is followed through the import
//!   binding to the source object's own steps, up to
//!   [`Resolver::REEXPORT_CHAIN_MAX_DEPTH`] hops;
//! * anything the extraction could not name — a spread of a call's result, a
//!   computed key, a write through an escaped reference, a source in a file
//!   that is not indexed — may define any key, so the walk abstains for every
//!   key it has not yet answered, and a cycle abstains too;
//! * a write that may not run (under a condition, or inside a callable) makes
//!   the keys it touches uncertain: abstain for them, never bind through it.
//!
//! **When a use sees a step.** A use at module level sees only the steps that
//! precede it in the file; a use inside a function body runs later, so it sees
//! every unconditional module-level step. A write inside a callable may have
//! run before any use, so every use abstains for the keys it touches. A spread
//! copies its source as the source stood at the spread, so a same-file source
//! is read only up to the spread. Writes made from *another* file are not
//! visible here (the extraction of that file does not name this one's objects).
//!
//! An abstention is not "the key is absent": only a walk that reaches the first
//! step having met no unknown says [`ObjectMember::Absent`].

use super::*;

/// One file's object facts, indexed once by const name so a call is a lookup
/// and not a scan of the file.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct FileObjects {
    declarations: BTreeMap<String, Vec<JsObjectFact>>,
    /// Writes and escapes, by the name they were written through, in source
    /// order.
    writes: BTreeMap<String, Vec<JsObjectFact>>,
    /// Plain-identifier alias targets: `const a = w` files `a` under `w`.
    aliases: BTreeMap<String, Vec<String>>,
    /// Locals this file binds with a default import (`import lg from './m'`):
    /// a value, not a module, whose members are the default export's.
    default_imports: BTreeSet<String>,
}

impl FileObjects {
    fn new(ext: &Extraction) -> Self {
        let mut index = Self::default();
        for import in &ext.imports {
            for (name, local) in import.imported_names.iter().zip(&import.local_names) {
                if name == "default" {
                    index.default_imports.insert(local.clone());
                }
            }
            // The fallback spelling of `import X from './m'` records only the
            // alias, with no imported names.
            if import.imported_names.is_empty() {
                if let Some(alias) = &import.alias {
                    index.default_imports.insert(alias.clone());
                }
            }
        }
        let facts = &ext.js_objects;
        for fact in facts {
            if fact.declaration {
                if let Some(target) = fact.alias_of.as_deref().filter(|t| !t.contains('.')) {
                    index
                        .aliases
                        .entry(target.to_string())
                        .or_default()
                        .push(fact.name.clone());
                }
                index
                    .declarations
                    .entry(fact.name.clone())
                    .or_default()
                    .push(fact.clone());
            } else {
                index
                    .writes
                    .entry(fact.name.clone())
                    .or_default()
                    .push(fact.clone());
            }
        }
        index
    }

    pub(super) fn alias_target(&self, name: &str) -> Option<&str> {
        let [decl] = self.declarations.get(name)?.as_slice() else {
            return None;
        };
        decl.alias_of.as_deref()
    }

    /// `name` and every name that is, transitively, an alias of it declared in
    /// this file. Bounded by the file's own alias count and cycle-safe.
    fn family<'a>(&'a self, name: &'a str) -> Vec<&'a str> {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut order = Vec::new();
        let mut queue = vec![name];
        while let Some(next) = queue.pop() {
            if !seen.insert(next) {
                continue;
            }
            order.push(next);
            if let Some(children) = self.aliases.get(next) {
                queue.extend(children.iter().map(String::as_str));
            }
        }
        order
    }
}

/// What a name used as a spread source, alias or receiver denotes.
enum ObjectRef {
    /// A module-scope const object this corpus declares.
    Object(String, String),
    /// A whole module (`import * as core`, `require('./core')`): its members
    /// are the file's own top-level declarations.
    Namespace(String),
    Unknown,
}

pub(super) enum ObjectMember {
    /// The member's declaration: `(file, symbol identity)`.
    Bound(String, String),
    /// No step defines it and every step was readable.
    Absent,
    /// A step that may define it could not be read.
    Abstain,
}

struct Step<'a> {
    part: &'a JsObjectPart,
    conditional: bool,
    /// Byte offset the step runs at, in its own file.
    at: usize,
}

impl Resolver {
    pub(super) fn index_js_objects(&mut self, ext: &Extraction) {
        if !ext.js_objects.is_empty() {
            self.js_objects
                .insert(ext.file_path.clone(), FileObjects::new(ext));
        }
    }

    fn declared_object(&self, file: &str, name: &str) -> bool {
        self.js_objects
            .get(file)
            .is_some_and(|objects| objects.declarations.contains_key(name))
    }

    /// A value `name` that module `module_file` publishes, as an object this
    /// corpus declares — directly or through a re-export chain.
    fn object_in_module(&self, module_file: &str, name: &str) -> ObjectRef {
        if self.declared_object(module_file, name) {
            return ObjectRef::Object(module_file.to_string(), name.to_string());
        }
        if let Some((file, declared)) = self
            .reexport_chains
            .get(&format!("{module_file}::{name}"))
            .and_then(|terminal| terminal.rsplit_once("::"))
        {
            if declared == "*" {
                return ObjectRef::Namespace(file.to_string());
            }
            if self.declared_object(file, declared) {
                return ObjectRef::Object(file.to_string(), declared.to_string());
            }
        }
        ObjectRef::Unknown
    }

    /// What `reference` — `name` or `ns.name`, as written in `file` — denotes.
    fn object_ref(&self, file: &str, reference: &str) -> ObjectRef {
        if let Some((root, member)) = reference.split_once('.') {
            if self.is_value_import(file, root) {
                return ObjectRef::Unknown;
            }
            return match self.import_bindings.get(file).and_then(|b| b.get(root)) {
                Some((module_file, _)) => self.object_in_module(module_file, member),
                None => ObjectRef::Unknown,
            };
        }
        if self.declared_object(file, reference) {
            return ObjectRef::Object(file.to_string(), reference.to_string());
        }
        if let Some((declaring_file, declared)) = self
            .value_imports
            .get(&(file.to_string(), reference.to_string()))
        {
            return self.object_in_module(declaring_file, declared);
        }
        let Some((module_file, imported)) = self
            .import_bindings
            .get(file)
            .and_then(|bindings| bindings.get(reference))
        else {
            return ObjectRef::Unknown;
        };
        if imported == "*" {
            return ObjectRef::Namespace(module_file.clone());
        }
        let is_default = self
            .js_objects
            .get(file)
            .is_some_and(|objects| objects.default_imports.contains(reference));
        if !is_default {
            return ObjectRef::Namespace(module_file.clone());
        }
        // A default import names the module's default export, which is an
        // object only when `export default name` points at a const the file
        // declares; an anonymous default has no name to follow.
        let declared = self.default_exports.get(module_file).map(String::as_str);
        match declared {
            Some(declared) => self.object_in_module(module_file, declared),
            None => ObjectRef::Unknown,
        }
    }

    /// The declaration a forwarded identifier names in `file`: a named import,
    /// or a top-level declaration of the file itself.
    fn forwarded_declaration(&self, file: &str, identifier: &str) -> ObjectMember {
        let named = match self
            .import_bindings
            .get(file)
            .and_then(|bindings| bindings.get(identifier))
        {
            Some((target_file, target_symbol)) => {
                self.lookup_in_package(target_file, target_symbol)
            }
            None => self.lookup_in_package(file, identifier),
        };
        match named {
            Some((found_file, symbol)) => ObjectMember::Bound(found_file, symbol),
            None => ObjectMember::Abstain,
        }
    }

    fn object_member_walk(
        &self,
        file: &str,
        value: &str,
        member: &str,
        limit: Option<usize>,
        trail: &mut Vec<(String, String)>,
    ) -> ObjectMember {
        let key = (file.to_string(), value.to_string());
        if trail.len() >= Self::REEXPORT_CHAIN_MAX_DEPTH || trail.contains(&key) {
            return ObjectMember::Abstain;
        }
        let Some(objects) = self.js_objects.get(file) else {
            return ObjectMember::Abstain;
        };
        let Some([declaration]) = objects.declarations.get(value).map(Vec::as_slice) else {
            // Two declarations of one name: which ran last is not a fact the
            // extraction holds.
            return ObjectMember::Abstain;
        };

        // An alias is the object it names, not a copy: delegate to it. A write
        // through an alias lands in the target's own family when the target is
        // in this file; when it is in another file those writes are not
        // visible there, so the answer is withheld.
        if let Some(target) = declaration.alias_of.as_deref() {
            if let ObjectRef::Object(target_file, target_value) = self.object_ref(file, target) {
                let same_file = target_file == file;
                if !same_file
                    && objects
                        .family(value)
                        .iter()
                        .any(|name| objects.writes.contains_key(*name))
                {
                    return ObjectMember::Abstain;
                }
                trail.push(key);
                let answer = self.object_member_walk(
                    &target_file,
                    &target_value,
                    member,
                    if same_file { limit } else { None },
                    trail,
                );
                trail.pop();
                return answer;
            }
            // Alias of a module-scope factory singleton (`const prefs = interfaceStore;`).
            if let Some((declaring_file, shape)) = self.js_module_value_factory(file, target) {
                if objects
                    .family(value)
                    .iter()
                    .any(|name| objects.writes.contains_key(*name))
                {
                    return ObjectMember::Abstain;
                }
                if let Some((factory_file, factory_qname)) =
                    self.resolve_factory_callee(LangFamily::JsTs, &declaring_file, None, &shape)
                {
                    trail.push(key);
                    let answer = self.factory_object_member_walk(
                        &factory_file,
                        &factory_qname,
                        member,
                        trail,
                    );
                    trail.pop();
                    return answer;
                }
            }
        }

        let mut steps: Vec<Step> = declaration
            .parts
            .iter()
            .map(|part| Step {
                part,
                conditional: false,
                at: declaration.start_byte,
            })
            .collect();
        let mut writes: Vec<&JsObjectFact> = objects
            .family(value)
            .into_iter()
            .filter_map(|name| objects.writes.get(name))
            .flatten()
            .filter(|write| {
                write.in_callable
                    || (write.start_byte > declaration.start_byte
                        && limit.is_none_or(|limit| write.start_byte < limit))
            })
            .collect();
        // Callable writes run at an unknown time: last, so they outrank
        // nothing they could not already overwrite, and conditional.
        writes.sort_by_key(|write| (write.in_callable, write.start_byte));
        for write in writes {
            steps.extend(write.parts.iter().map(|part| Step {
                part,
                conditional: write.conditional || write.in_callable,
                at: write.start_byte,
            }));
        }
        trail.push(key);
        let answer = self.apply_steps(file, member, &steps, trail);
        trail.pop();
        answer
    }

    fn apply_steps(
        &self,
        file: &str,
        member: &str,
        steps: &[Step],
        trail: &mut Vec<(String, String)>,
    ) -> ObjectMember {
        for step in steps.iter().rev() {
            match step.part {
                JsObjectPart::Inline(key) if key == member => {
                    if step.conditional {
                        return ObjectMember::Abstain;
                    }
                    // The extractor files a member under its owner's own
                    // identity, which is the file-qualified name; the owner is
                    // the declaration this step belongs to.
                    return self.inline_member(file, member, trail);
                }
                JsObjectPart::Forward {
                    key,
                    value: forwarded,
                } if key == member => {
                    if step.conditional {
                        return ObjectMember::Abstain;
                    }
                    return self.forwarded_declaration(file, forwarded);
                }
                JsObjectPart::Opaque(key) if key == member => return ObjectMember::Abstain,
                JsObjectPart::Spread(reference) => {
                    let answer = match self.object_ref(file, reference) {
                        ObjectRef::Object(source_file, source) => {
                            let limit = (source_file == file).then_some(step.at);
                            self.object_member_walk(&source_file, &source, member, limit, trail)
                        }
                        ObjectRef::Namespace(module_file) => {
                            match self.lookup_in_package(&module_file, member) {
                                Some((found_file, symbol)) => {
                                    ObjectMember::Bound(found_file, symbol)
                                }
                                None => ObjectMember::Abstain,
                            }
                        }
                        ObjectRef::Unknown => ObjectMember::Abstain,
                    };
                    match answer {
                        ObjectMember::Absent => {}
                        // A spread that may not run can only add doubt.
                        _ if step.conditional => return ObjectMember::Abstain,
                        decided => return decided,
                    }
                }
                JsObjectPart::Unknown => return ObjectMember::Abstain,
                _ => {}
            }
        }
        ObjectMember::Absent
    }

    /// The symbol a member written in place is: `file::owner.member`, where
    /// `owner` is the innermost object on the walk's trail.
    fn inline_member(&self, file: &str, member: &str, trail: &[(String, String)]) -> ObjectMember {
        let Some((_, owner)) = trail.last() else {
            return ObjectMember::Abstain;
        };
        let qualified = format!("{file}::{owner}.{member}");
        let declared = self.symbol_index.get(&qualified).and_then(|hits| {
            hits.iter()
                .find(|(path, _, _, identity)| path == file && **identity == *qualified)
        });
        match declared {
            Some(_) => ObjectMember::Bound(file.to_string(), qualified),
            None => ObjectMember::Abstain,
        }
    }

    fn factory_has_readable_shape(&self, factory_file: &str, factory_qname: &str) -> bool {
        if let Some(written) = self
            .return_types
            .get(&(factory_file.to_string(), factory_qname.to_string()))
        {
            if let Some(nominal) = Self::admissible_nominal_type(written) {
                let names_indexed_nominal = self.symbol_index.get(&nominal).is_some_and(|hits| {
                    hits.iter().any(|(_, kind, family, _)| {
                        LangFamily::JsTs.admits(*family)
                            && matches!(
                                kind,
                                SymbolKind::Class | SymbolKind::Struct | SymbolKind::Interface
                            )
                    })
                });
                if names_indexed_nominal {
                    return false;
                }
            }
        }
        let Some(bare) = factory_qname.rsplit("::").next() else {
            return false;
        };
        let fact_name = format!("{bare}()");
        self.js_objects
            .get(factory_file)
            .and_then(|objects| objects.declarations.get(&fact_name))
            .is_some_and(|decls| decls.len() == 1)
    }

    /// Resolve `member` on the object literal returned by JS/TS factory
    /// `(factory_file, factory_qname)`, whose shape was recorded under
    /// `format!("{bare}()")` in `self.js_objects`.
    ///
    /// When the factory declares an explicit nominal return type that names an
    /// indexed JS/TS class, struct, or interface (e.g. `function makeCtl(): Ctl`),
    /// that written contract belongs to Rung 1 (`factory_return_type`), so this
    /// structural object walk defers rather than bypassing a nominal ambiguity.
    fn factory_object_member_walk(
        &self,
        factory_file: &str,
        factory_qname: &str,
        member: &str,
        trail: &mut Vec<(String, String)>,
    ) -> ObjectMember {
        if !self.factory_has_readable_shape(factory_file, factory_qname) {
            return ObjectMember::Absent;
        }
        let Some(bare) = factory_qname.rsplit("::").next() else {
            return ObjectMember::Absent;
        };
        let fact_name = format!("{bare}()");
        let key = (factory_file.to_string(), fact_name.clone());
        if trail.len() >= Self::REEXPORT_CHAIN_MAX_DEPTH || trail.contains(&key) {
            return ObjectMember::Abstain;
        }
        let Some(objects) = self.js_objects.get(factory_file) else {
            return ObjectMember::Absent;
        };
        let Some([declaration]) = objects.declarations.get(&fact_name).map(Vec::as_slice) else {
            return ObjectMember::Absent;
        };
        trail.push(key);
        let answer = self.apply_factory_parts(
            factory_file,
            factory_qname,
            member,
            &declaration.parts,
            declaration.start_byte,
            trail,
        );
        trail.pop();
        answer
    }

    fn apply_factory_parts(
        &self,
        factory_file: &str,
        factory_qname: &str,
        member: &str,
        parts: &[JsObjectPart],
        at: usize,
        trail: &mut Vec<(String, String)>,
    ) -> ObjectMember {
        for part in parts.iter().rev() {
            match part {
                JsObjectPart::Inline(key) if key == member => {
                    let qualified = format!("{factory_qname}.{member}");
                    let declared = self.symbol_index.get(&qualified).and_then(|hits| {
                        hits.iter().find(|(path, _, _, identity)| {
                            path == factory_file && **identity == *qualified
                        })
                    });
                    return match declared {
                        Some(_) => ObjectMember::Bound(factory_file.to_string(), qualified),
                        None => ObjectMember::Abstain,
                    };
                }
                JsObjectPart::Forward {
                    key,
                    value: forwarded,
                } if key == member => {
                    // 1. Inner function/method declared inside the factory
                    //    (e.g. `function add() {} ... return { add }`).
                    if let Some(children) = self.scope_children.get(&(
                        factory_file.to_string(),
                        factory_qname.to_string(),
                        forwarded.clone(),
                    )) {
                        let callables: Vec<&Arc<str>> = children
                            .iter()
                            .filter(|(kind, _)| {
                                matches!(kind, SymbolKind::Function | SymbolKind::Method)
                            })
                            .map(|(_, id)| id)
                            .collect();
                        if let [only] = callables.as_slice() {
                            return ObjectMember::Bound(factory_file.to_string(), only.to_string());
                        }
                        if !callables.is_empty() {
                            return ObjectMember::Abstain;
                        }
                    }
                    // 2. Local variable inside the factory (e.g. `const { subscribe } = writable()`):
                    //    do not leak out to a module-level or imported namesake.
                    if self.scope_declares_local(factory_file, factory_qname, forwarded) {
                        return ObjectMember::Abstain;
                    }
                    // 3. Module-level or imported declaration in `factory_file`.
                    return self.forwarded_declaration(factory_file, forwarded);
                }
                JsObjectPart::Opaque(key) if key == member => return ObjectMember::Abstain,
                JsObjectPart::Spread(reference) => {
                    if let Some(callee) = reference.strip_suffix("()") {
                        let answer = match self.resolve_factory_callee(
                            LangFamily::JsTs,
                            factory_file,
                            Some(factory_qname),
                            callee,
                        ) {
                            Some((sub_file, sub_qname))
                                if self.factory_has_readable_shape(&sub_file, &sub_qname) =>
                            {
                                self.factory_object_member_walk(
                                    &sub_file, &sub_qname, member, trail,
                                )
                            }
                            _ => ObjectMember::Abstain,
                        };
                        match answer {
                            ObjectMember::Absent => continue,
                            decided => return decided,
                        }
                    }
                    let root = reference.split('.').next().unwrap_or(reference);
                    if self.scope_declares_local(factory_file, factory_qname, root) {
                        return ObjectMember::Abstain;
                    }
                    let answer = match self.object_ref(factory_file, reference) {
                        ObjectRef::Object(source_file, source) => {
                            let limit = (source_file == factory_file).then_some(at);
                            self.object_member_walk(&source_file, &source, member, limit, trail)
                        }
                        ObjectRef::Namespace(module_file) => {
                            match self.lookup_in_package(&module_file, member) {
                                Some((found_file, symbol)) => {
                                    ObjectMember::Bound(found_file, symbol)
                                }
                                None => ObjectMember::Abstain,
                            }
                        }
                        ObjectRef::Unknown => {
                            if let Some((declaring_file, shape)) =
                                self.js_module_value_factory(factory_file, reference)
                            {
                                match self.resolve_factory_callee(
                                    LangFamily::JsTs,
                                    &declaring_file,
                                    None,
                                    &shape,
                                ) {
                                    Some((sub_file, sub_qname))
                                        if self
                                            .factory_has_readable_shape(&sub_file, &sub_qname) =>
                                    {
                                        self.factory_object_member_walk(
                                            &sub_file, &sub_qname, member, trail,
                                        )
                                    }
                                    _ => ObjectMember::Abstain,
                                }
                            } else {
                                ObjectMember::Abstain
                            }
                        }
                    };
                    match answer {
                        ObjectMember::Absent => {}
                        decided => return decided,
                    }
                }
                JsObjectPart::Unknown => return ObjectMember::Abstain,
                _ => {}
            }
        }
        ObjectMember::Absent
    }

    /// What a call `receiver.member()` written in `file` reaches when
    /// `receiver` is a module-scope const object built in place, by spread, by
    /// `Object.assign` or as an alias, in this file or another. `use_at` is the
    /// call's byte offset when it is written at module level, `None` inside a
    /// callable.
    pub(super) fn object_member_target(
        &self,
        file: &str,
        receiver: &str,
        member: &str,
        use_at: Option<usize>,
    ) -> ObjectMember {
        let ObjectRef::Object(object_file, object) = self.object_ref(file, receiver) else {
            return ObjectMember::Absent;
        };
        let limit = if object_file == file { use_at } else { None };
        self.object_member_walk(&object_file, &object, member, limit, &mut Vec::new())
    }

    /// A receiver the extractor wrote as a call's result, and the callee it
    /// names: `useNav()` for a member destructured out of
    /// `const { goBack } = useNav()`. The call is not at the use site, so
    /// [`Self::is_chained_factory_receiver`] cannot see it; the spelling says
    /// it instead, and the extractor's receivers carry no `()` otherwise.
    pub(super) fn called_receiver(receiver: &str) -> Option<&str> {
        receiver
            .strip_suffix("()")
            .filter(|callee| !callee.is_empty() && !callee.contains('('))
    }

    /// Whether `ext` contains an inner call to `receiver` starting at the same
    /// byte as `span` and ending strictly before it — i.e., `receiver(...).m`.
    /// Distinguishes `createPanelTabCounts().report()` from a property lookup
    /// on the function object itself (`createPanelTabCounts.report()`).
    pub(super) fn is_chained_factory_receiver(
        ext: &Extraction,
        span: &devmap_extract::Span,
        receiver: &str,
    ) -> bool {
        let (expected_recv, expected_callee) = match receiver.rsplit_once('.') {
            Some((r, c)) => (Some(r), c),
            None => (None, receiver),
        };
        ext.calls.iter().any(|inner| {
            inner.span.start_byte == span.start_byte
                && inner.span.end_byte < span.end_byte
                && inner.callee_name == expected_callee
                && inner.receiver_expr.as_deref() == expected_recv
        })
    }

    /// What a call or member reference `receiver.member` written in `file`
    /// reaches when `receiver` holds the object literal returned by a JS/TS
    /// factory function:
    ///
    /// * a local binding `const counts = createPanelTabCounts(); counts.report()`
    /// * a module-scope singleton (same-file or imported)
    ///   `export const interfaceStore = createInterfaceStore(); interfaceStore.applyPreset(p)`
    /// * a direct chained factory call `createPanelTabCounts().report()`
    pub(super) fn factory_member_target(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
        site_binding: Option<&devmap_extract::LocalBinding>,
        chained_call: bool,
        member: &str,
    ) -> ObjectMember {
        let resolved_factory = if let Some(binding) = site_binding {
            // A local binding shadows module scope; only follow it when the
            // binding names `receiver` itself and its initializer is a factory
            // call.
            if binding.name != receiver {
                return ObjectMember::Absent;
            }
            binding.initializer.as_deref().and_then(|shape| {
                self.resolve_factory_callee(LangFamily::JsTs, file, binding.scope.as_deref(), shape)
            })
        } else {
            let first = receiver.split('.').next().unwrap_or(receiver);
            if scope.is_some_and(|s| self.scope_declares_local(file, s, first)) {
                return ObjectMember::Absent;
            }
            if let Some((declaring_file, shape)) = self.js_module_value_factory(file, receiver) {
                self.resolve_factory_callee(LangFamily::JsTs, &declaring_file, None, &shape)
            } else if chained_call {
                // Direct chained call `createPanelTabCounts().report(...)`:
                // `receiver_identity` records the callee name as the receiver.
                self.resolve_factory_callee(LangFamily::JsTs, file, scope, receiver)
            } else {
                None
            }
        };
        let Some((factory_file, factory_qname)) = resolved_factory else {
            return ObjectMember::Absent;
        };
        self.factory_object_member_walk(&factory_file, &factory_qname, member, &mut Vec::new())
    }
}
