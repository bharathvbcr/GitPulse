use super::rust_site_scope::{RustPick, RustVisResult, Site};
use super::*;

impl Resolver {
    /// The modules a Swift file is compiled into.
    ///
    /// A `Package.swift` target owns the folders it names exclusively (the
    /// deepest claim wins); otherwise every XcodeGen target listing a folder
    /// above the file compiles it, so `Shared/` belongs to both targets that
    /// list it. A file no manifest claims falls back to the path heuristic
    /// (`swift_module_of`), which is right for the conventional layouts.
    pub(super) fn swift_modules_of(&self, file: &str) -> Vec<String> {
        let claim = |target: &devmap_extract::SwiftTarget| -> Option<usize> {
            target
                .paths
                .iter()
                .filter(|path| {
                    file == path.as_str()
                        || file
                            .strip_prefix(path.as_str())
                            .is_some_and(|rest| rest.starts_with('/'))
                })
                .map(String::len)
                .max()
        };
        let mut package: Vec<(usize, &str)> = Vec::new();
        let mut project: BTreeSet<&str> = BTreeSet::new();
        for target in &self.swift_targets {
            let Some(depth) = claim(target) else {
                continue;
            };
            if target.package {
                package.push((depth, target.name.as_str()));
            } else {
                project.insert(target.name.as_str());
            }
        }
        if let Some(deepest) = package.iter().map(|(depth, _)| *depth).max() {
            let names: BTreeSet<String> = package
                .iter()
                .filter(|(depth, _)| *depth == deepest)
                .map(|(_, name)| name.to_string())
                .collect();
            return names.into_iter().collect();
        }
        if !project.is_empty() {
            return project.into_iter().map(str::to_string).collect();
        }
        devmap_extract::languages::swift_module_of(file)
            .into_iter()
            .collect()
    }

    /// Whether a module `file` is compiled into declares a top-level `name`
    /// anywhere — in which case that declaration, and not an import's, is what
    /// the name means in `file`.
    pub(super) fn own_module_declares(&self, file: &str, name: &str) -> bool {
        self.swift_module_by_file.get(file).is_some_and(|modules| {
            modules.iter().any(|module| {
                self.swift_module_symbols
                    .contains_key(&(module.clone(), name.to_string()))
            })
        })
    }

    pub(super) fn same_swift_module_target(
        &self,
        file: &str,
        name: &str,
        accept: impl Fn(SymbolKind) -> bool,
    ) -> Option<(String, String, String)> {
        let mut answers: BTreeSet<(String, String, String)> = BTreeSet::new();
        for module in self.swift_module_by_file.get(file)? {
            let Some(hits) = self
                .swift_module_symbols
                .get(&(module.clone(), name.to_string()))
            else {
                continue;
            };
            let mut visible = hits.iter().filter(|(path, symbol, kind)| {
                path != file
                    && accept(*kind)
                    && self.candidate_is_visible_from(LangFamily::Swift, file, path, symbol)
            });
            let Some((target_file, target_symbol, _)) = visible.next() else {
                continue;
            };
            if visible.next().is_some() {
                return None;
            }
            answers.insert((target_file.clone(), target_symbol.clone(), module.clone()));
        }
        let mut answers = answers.into_iter();
        let first = answers.next()?;
        // A target per module that resolves the name to different files has no
        // single answer for a file compiled into both.
        answers
            .all(|other| other.0 == first.0 && other.1 == first.1)
            .then_some(first)
    }

    /// The Swift module a specifier names, if this corpus indexed one.
    pub(super) fn swift_module_named_by<'a>(&'a self, specifier: &'a str) -> Option<&'a str> {
        let first = specifier
            .split('.')
            .next()
            .filter(|part| !part.is_empty())?;
        if self.swift_module_files.contains_key(first) {
            return Some(first);
        }
        let last = specifier.rsplit('.').next()?;
        self.swift_module_files.contains_key(last).then_some(last)
    }

    /// The file in an imported Swift module that uniquely declares `name`.
    pub(super) fn swift_file_declaring(&self, specifier: &str, name: &str) -> Option<String> {
        let module = self.swift_module_named_by(specifier)?;
        let hits = self
            .swift_module_symbols
            .get(&(module.to_string(), name.to_string()))?;
        let mut visible = hits
            .iter()
            .filter(|(_, _, kind)| *kind != SymbolKind::Method);
        let (file, _, _) = visible.next()?;
        visible.next().is_none().then(|| file.clone())
    }

    pub(super) fn resolve_swift_import(&self, specifier: &str) -> Vec<String> {
        let Some(module) = self.swift_module_named_by(specifier) else {
            return Vec::new();
        };
        self.swift_module_files
            .get(module)
            .map(|files| files.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub(super) fn swift_import_edge_targets(&self, specifier: &str) -> Vec<String> {
        self.swift_module_named_by(specifier)
            .map(|module| vec![format!("module:{module}")])
            .unwrap_or_default()
    }

    /// Module names this Swift file imported that resolved to no indexed file.
    ///
    /// Both the local handle and the specifier are collected: a kinded
    /// `import struct Foundation.Date` records `Date → Foundation`, and
    /// classification needs `Foundation` as the module that was imported.
    pub(super) fn imported_swift_modules(&self, file: &str) -> Vec<String> {
        let Some(map) = self.external_imports.get(file) else {
            return Vec::new();
        };
        let mut modules = BTreeSet::new();
        for (local, specifier) in map {
            for name in [local.as_str(), specifier.as_str()] {
                if let Some(root) = name.split('.').next().filter(|part| !part.is_empty()) {
                    modules.insert(root.to_string());
                }
            }
        }
        modules.into_iter().collect()
    }

    pub(super) fn declared_receiver_slot<'a>(
        &'a self,
        file_path: &str,
        enclosing_symbol: &str,
        root: &str,
        binding: Option<&LocalBinding>,
        slot: &str,
    ) -> Option<&'a str> {
        let scope = match binding {
            Some(binding) => binding.scope.as_deref(),
            None => Some(enclosing_symbol),
        };
        let scoped = |slot: &str| {
            scope.and_then(|scope| {
                self.declared_types
                    .get(&format!("{file_path}:{scope}:{root}{slot}"))
            })
        };
        // A known capture belongs only to its recorded declaring scope. A
        // missing annotation there cannot inherit a sibling's imported type.
        let scope_knows =
            binding.is_some() || scoped("@mod").is_some() || scoped("@type").is_some();
        if scope_knows {
            scoped(slot).map(String::as_str)
        } else {
            self.declared_types
                .get(&format!("{file_path}:{root}{slot}"))
                .map(String::as_str)
        }
    }

    /// The declaration `module_file` publishes as `name`: one it declares, else
    /// the one a re-export chain ends at.
    ///
    /// A namespace handle over a barrel (`import * as ui from './index'`, then
    /// `ui.buildTab()`) asks the barrel for a name the barrel only re-exports.
    /// The named-import path already follows the chain
    /// (`export { buildTab } from './tabs'`, `export * from './filters'`); the
    /// member path asked the barrel's own declarations and found none, so every
    /// call through a namespace over a barrel was lost.
    pub(super) fn lookup_module_member_from(
        &self,
        family: super::LangFamily,
        caller_file: &str,
        caller_site: super::rust_site_scope::Site,
        module_file: &str,
        name: &str,
    ) -> Option<(String, String)> {
        // The default export is the module's own statement, never a hop (a hop
        // keyed `file::default` is a name `export *` would republish): it
        // answers a member `default` of this module and of no module over it.
        if name == "default" {
            if let Some(local) = self.default_exports.get(module_file) {
                return self.lookup_in_package(module_file, local);
            }
        }
        self.lookup_in_package(module_file, name)
            .or_else(|| {
                let terminal = self
                    .reexport_chains
                    .get(&format!("{module_file}::{name}"))?;
                let (file, declared) = terminal.rsplit_once("::")?;
                self.lookup_in_package(file, declared)
            })
            .or_else(|| {
                (family == super::LangFamily::JsTs)
                    .then(|| self.ts_export_graph_resolve_member(module_file, name))
                    .flatten()
            })
            .or_else(|| {
                if family != super::LangFamily::Rust {
                    return None;
                }
                let (file, declared) =
                    self.rust_restricted_terminal_at(caller_file, caller_site, module_file, name)?;
                self.lookup_in_package(&file, &declared)
            })
    }

    pub(super) fn lookup_in_package(&self, file: &str, name: &str) -> Option<(String, String)> {
        let hits = self.symbol_index.get(name)?;
        let eligible = |path: &str, identity: &str| self.declared_at_file_level(path, identity);
        let local: Vec<_> = hits
            .iter()
            .filter(|(path, _, _, identity)| path == file && eligible(path, identity))
            .collect();
        if local.len() == 1 {
            return Some((file.to_string(), local[0].3.to_string()));
        }
        if !local.is_empty() || !file.ends_with(".go") {
            return None;
        }
        let dir = Self::parent_dir(file);
        let package = self.go_package_by_file.get(file)?;
        let mut candidates: Vec<_> = hits
            .iter()
            .filter(|(path, _, _, identity)| {
                path.ends_with(".go")
                    && !path.ends_with("_test.go")
                    && Self::parent_dir(path) == dir
                    && self.go_package_by_file.get(path) == Some(package)
                    && eligible(path, identity)
            })
            .map(|(path, _, _, identity)| (path.clone(), identity.to_string()))
            .collect();
        candidates.sort();
        candidates.dedup();
        (candidates.len() == 1).then(|| candidates.pop().unwrap())
    }

    /// A call written against an interface (a Go interface, a Swift protocol):
    /// the interface method is a symbol, so its direct callers are every call
    /// written against it, and each in-repo implementer is a possible runtime
    /// target. The one place that shape is built, whichever language found it.
    ///
    /// With no implementer the direct edge is the whole answer, returned as an
    /// ordinary `ReceiverType` for the generic emission to write. Otherwise the
    /// direct edge is pushed here and the returned [`Resolution::Dispatch`] is
    /// emitted per candidate — or, past [`DISPATCH_FANOUT_CAP`], as one ledger
    /// row — by the generic emission.
    pub(super) fn dispatch_through_interface(
        &self,
        ext: &Extraction,
        call: &ExtractedCall,
        edges: &mut Vec<ResolvedEdge>,
        interface: &str,
        (iface_file, iface_symbol): (String, String),
        targets: Vec<(String, String)>,
    ) -> Arc<Resolution> {
        let direct = Arc::new(Resolution::ReceiverType {
            target_symbol: iface_symbol.clone(),
            target_file: iface_file.clone(),
            receiver_type: interface.to_string(),
        });
        if targets.is_empty() {
            return direct;
        }
        let caller = call
            .caller_symbol
            .clone()
            .unwrap_or_else(|| ext.file_path.clone());
        edges.push(ResolvedEdge::resolved(
            ext.file_path.clone(),
            iface_file.clone(),
            caller,
            self.qualified_for(&iface_file, &iface_symbol),
            EdgeKind::Calls,
            direct,
            None,
        ));
        Arc::new(Resolution::Dispatch {
            candidates: targets.into(),
            via_file: iface_file,
            via_symbol: iface_symbol,
        })
    }

    /// Resolve extracted Python `dynamic_dispatch` (`getattr(receiver, name)(..)`)
    /// sites for a single file.
    ///
    /// Owner-scoped (`self`/`cls`) sites with a non-empty literal prefix bind to
    /// matching methods on the enclosing class at [`Confidence::LOW`]
    /// ([`Resolution::Dispatch`], strictly below the 0.90 confident-edge
    /// threshold) up to [`DISPATCH_FANOUT_CAP`]. Unbounded sites, non-owner
    /// receivers, zero-match prefixes, and sites exceeding [`DISPATCH_FANOUT_CAP`]
    /// abstain with an explicit `dynamic_dispatch:` unresolved ledger row.
    pub(super) fn resolve_dynamic_dispatches(
        &self,
        ext: &Extraction,
        edges: &mut Vec<ResolvedEdge>,
        unresolved: &mut Vec<UnresolvedReference>,
    ) {
        for dd in &ext.dynamic_dispatch {
            let caller_sym = dd
                .caller_symbol
                .clone()
                .unwrap_or_else(|| ext.file_path.clone());
            let callee_label = match dd.name_prefix.as_deref().filter(|p| !p.is_empty()) {
                Some(prefix) if dd.name_is_literal => prefix.to_string(),
                Some(prefix) => format!("{prefix}*"),
                None => "getattr".to_string(),
            };
            let site = Some(SiteBytes {
                start: dd.start_byte,
                end: dd.start_byte,
            });

            let record_unresolved = |unresolved: &mut Vec<UnresolvedReference>, reason: String| {
                unresolved.push(UnresolvedReference {
                    source_file: ext.file_path.clone(),
                    source_symbol: caller_sym.clone(),
                    callee_name: callee_label.clone(),
                    kind: UnresolvedKind::Call,
                    resolution: Arc::new(Resolution::Unresolved { reason }),
                    class: UnresolvedClass::Unresolved,
                    receiver: dd.receiver.clone(),
                    site,
                });
            };

            let Some(prefix) = dd.name_prefix.as_deref().filter(|p| !p.is_empty()) else {
                record_unresolved(
                    unresolved,
                    format!(
                        "dynamic_dispatch: unbounded getattr target on {:?}",
                        dd.receiver.as_deref().unwrap_or("<expr>")
                    ),
                );
                continue;
            };

            let is_owner_receiver = matches!(dd.receiver.as_deref(), Some("self" | "cls"));
            if !is_owner_receiver {
                record_unresolved(
                    unresolved,
                    format!(
                        "dynamic_dispatch: non-owner getattr receiver {:?} for prefix {prefix:?}",
                        dd.receiver.as_deref().unwrap_or("<expr>")
                    ),
                );
                continue;
            }

            let Some(enclosing_type) = dd
                .caller_symbol
                .as_deref()
                .and_then(|caller| self.self_type_at(&ext.file_path, LangFamily::Python, caller))
            else {
                record_unresolved(
                    unresolved,
                    format!(
                        "dynamic_dispatch: no enclosing class for {} with prefix {prefix:?}",
                        caller_sym
                    ),
                );
                continue;
            };

            let mut candidates: Vec<(String, String)> = ext
                .symbols
                .iter()
                .filter(|sym| sym.kind == SymbolKind::Method)
                .filter(|sym| {
                    self.declaring_type_of(&ext.file_path, &sym.qualified_name)
                        .is_some_and(|owner| owner == enclosing_type)
                })
                .filter(|sym| {
                    if dd.name_is_literal {
                        sym.name == prefix
                    } else {
                        sym.name.starts_with(prefix)
                    }
                })
                .map(|sym| (ext.file_path.clone(), sym.qualified_name.clone()))
                .collect();
            candidates.sort();
            candidates.dedup();

            if candidates.is_empty() {
                record_unresolved(
                    unresolved,
                    format!(
                        "dynamic_dispatch: no methods matching prefix {prefix:?} on {enclosing_type}"
                    ),
                );
                continue;
            }

            if candidates.len() > DISPATCH_FANOUT_CAP {
                record_unresolved(
                    unresolved,
                    format!(
                        "dynamic_dispatch: prefix {prefix:?} on {enclosing_type} matched {} methods (exceeds fan-out cap {DISPATCH_FANOUT_CAP})",
                        candidates.len()
                    ),
                );
                continue;
            }

            let recv_display = dd.receiver.as_deref().unwrap_or("self");
            let detail = if dd.name_is_literal {
                format!("dynamic_dispatch getattr({recv_display}, {prefix:?})")
            } else {
                format!("dynamic_dispatch getattr({recv_display}, {prefix:?}*)")
            };
            let resolution = Arc::new(Resolution::Dispatch {
                candidates: candidates.clone().into(),
                via_file: ext.file_path.clone(),
                via_symbol: detail.clone(),
            });
            for (target_f, target_sym) in &candidates {
                edges.push(ResolvedEdge::resolved(
                    ext.file_path.clone(),
                    target_f.clone(),
                    caller_sym.clone(),
                    self.qualified_for(target_f, target_sym),
                    EdgeKind::Calls,
                    Arc::clone(&resolution),
                    Some(detail.clone()),
                ));
            }
        }
    }

    /// Swift: `Meter(v: 1).bump()` — a receiver that is itself a construction
    /// is a value of the constructed type. The text must be exactly one call of
    /// a capitalised name (generic arguments allowed) and the name must be an
    /// indexed class, struct or enum; a capitalised *function* returning
    /// something else, or a chain (`Meter(v: 1).scaled().bump()`), is not typed.
    pub(super) fn swift_constructed_receiver(&self, file: &str, receiver: &str) -> Option<String> {
        if !file.ends_with(".swift") || !receiver.ends_with(')') {
            return None;
        }
        let open = receiver.find('(')?;
        let head = receiver[..open].trim();
        let head = head.split('<').next().unwrap_or(head);
        if !head.chars().next().is_some_and(char::is_uppercase) || !Self::is_plain_ident(head) {
            return None;
        }
        // One call spanning the whole text: the parentheses balance only at the end.
        let mut depth = 0usize;
        for (index, ch) in receiver.char_indices().skip_while(|(i, _)| *i < open) {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 && index + 1 != receiver.len() {
                        return None;
                    }
                }
                _ => {}
            }
        }
        let declared = self
            .symbol_index
            .get(head)?
            .iter()
            .any(|(_, kind, family, _)| {
                *family == LangFamily::Swift
                    && matches!(
                        kind,
                        SymbolKind::Class | SymbolKind::Struct | SymbolKind::Enum
                    )
            });
        declared.then(|| head.to_string())
    }

    /// Swift: `base.padding().badge()` — a receiver that is one method call on a
    /// receiver this resolver can type is a value of that method's written
    /// return type.
    ///
    /// The method is the one `type_methods` holds under the receiver's type, or
    /// the one level of its supertypes that declares it once (a protocol
    /// extension's default included); an overload set, a generic, an optional,
    /// a collection or a tuple result types nothing, because the written text
    /// does not say which value reaches the next call. An opaque result
    /// (`some View`, `any View`) is the protocol it names — a call on it is a
    /// call through that protocol. The result must be one declared type: a name
    /// two files declare is a type this resolver cannot dispatch on.
    /// `(prefix, method)` of a receiver that is exactly one method call on a
    /// plain receiver: `base.padding()` is `("base", "padding")`. The `(` read
    /// is the one that closes with the final `)`; a string or character literal
    /// in the arguments can hold an unbalanced paren, so none is read. A call on
    /// an optional (`a?.m()`, `a!.m()`) is not one: the value is wrapped.
    pub(super) fn swift_call_chain_split(receiver: &str) -> Option<(&str, &str)> {
        if !receiver.ends_with(')') {
            return None;
        }
        let mut depth = 0usize;
        let mut open = None;
        for (index, ch) in receiver.char_indices().rev() {
            match ch {
                '"' | '\'' | '\\' => return None,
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
        let (prefix, method) = receiver[..open?].rsplit_once('.')?;
        (Self::is_plain_ident(method) && !prefix.is_empty() && !prefix.ends_with(['?', '!']))
            .then_some((prefix, method))
    }

    /// The one in-repo extension method `method` an array receiver can mean:
    /// `commands.argumentsForHelp()` with `commands: [Command.Type]`, or
    /// `[Help.self].getHelpNames()`.
    ///
    /// An array has no declaration in the tree, so only an extension of `Array`,
    /// of a protocol `Array` conforms to, or of the written array type can hold
    /// the method. A name the standard library also gives arrays, and a name two
    /// such extensions declare, bind nothing: which one runs is overload
    /// resolution.
    pub(super) fn swift_array_extension_method(
        &self,
        file: &str,
        receiver: &str,
        binding: Option<&LocalBinding>,
        method: &str,
    ) -> Option<(String, String)> {
        const ARRAY_AND_ITS_PROTOCOLS: [&str; 7] = [
            "Array",
            "BidirectionalCollection",
            "Collection",
            "MutableCollection",
            "RandomAccessCollection",
            "RangeReplaceableCollection",
            "Sequence",
        ];
        let array = match binding {
            Some(local) if local.name == receiver => local.declared_type.as_deref()?,
            _ => receiver,
        };
        // `[a: b]` is a dictionary, and `[a][0]` an element.
        let inner = array.strip_prefix('[')?.strip_suffix(']')?;
        if inner.contains([':', '[', ']']) || Self::swift_stdlib_array_method(method) {
            return None;
        }
        let mut found: BTreeSet<&(String, String)> = BTreeSet::new();
        for owner in ARRAY_AND_ITS_PROTOCOLS.into_iter().chain([array]) {
            let key = (LangFamily::Swift, owner.to_string(), method.to_string());
            found.extend(
                self.type_methods
                    .get(&key)
                    .into_iter()
                    .flatten()
                    .filter(|hit| {
                        self.candidate_is_visible_from(LangFamily::Swift, file, &hit.0, &hit.1)
                    }),
            );
        }
        let mut found = found.into_iter();
        let only = found.next()?;
        found.next().is_none().then(|| only.clone())
    }

    /// The methods the standard library gives every array.
    fn swift_stdlib_array_method(method: &str) -> bool {
        matches!(
            method,
            "allSatisfy"
                | "append"
                | "compactMap"
                | "contains"
                | "count"
                | "difference"
                | "distance"
                | "drop"
                | "dropFirst"
                | "dropLast"
                | "elementsEqual"
                | "enumerated"
                | "filter"
                | "first"
                | "firstIndex"
                | "flatMap"
                | "forEach"
                | "formIndex"
                | "index"
                | "indices"
                | "insert"
                | "joined"
                | "last"
                | "lastIndex"
                | "lexicographicallyPrecedes"
                | "makeIterator"
                | "map"
                | "max"
                | "min"
                | "move"
                | "partition"
                | "popLast"
                | "prefix"
                | "randomElement"
                | "reduce"
                | "remove"
                | "removeAll"
                | "removeFirst"
                | "removeLast"
                | "removeSubrange"
                | "replaceSubrange"
                | "reserveCapacity"
                | "reverse"
                | "reversed"
                | "shuffle"
                | "shuffled"
                | "sort"
                | "sorted"
                | "split"
                | "starts"
                | "suffix"
                | "swapAt"
                | "trimmingPrefix"
        )
    }

    pub(super) fn swift_chained_receiver(
        &self,
        file: &str,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
    ) -> Option<String> {
        if !file.ends_with(".swift") {
            return None;
        }
        let (prefix, method) = Self::swift_call_chain_split(receiver)?;
        let root = Self::path_root(prefix);
        let base = self.receiver_type_for(
            file,
            scope,
            prefix,
            binding.filter(|binding| binding.name == root),
        )?;
        let key = (LangFamily::Swift, base.clone(), method.to_string());
        let (callee_file, callee) = match self.type_methods.get(&key) {
            Some(hits) => {
                let visible: Vec<&(String, String)> = hits
                    .iter()
                    .filter(|hit| self.swift_member_hit_is_visible_from(file, hit, &base))
                    .collect();
                match visible.as_slice() {
                    [only] if hits.len() == 1 => (only.0.clone(), only.1.clone()),
                    _ => return None,
                }
            }
            None => {
                let (found_file, found, _) =
                    self.inherited_method(LangFamily::Swift, &base, method)?;
                (found_file, found)
            }
        };
        let written = self
            .return_types
            .get(&(callee_file.clone(), callee.clone()))?;
        let written = written
            .trim()
            .strip_prefix("some ")
            .or_else(|| written.trim().strip_prefix("any "))
            .unwrap_or_else(|| written.trim());
        let mut nominal = Self::admissible_nominal_type(written)?;
        if nominal == "Self" {
            // `-> Self` is the receiver's own concrete type, whichever
            // supertype's extension declared the method: the next call is then
            // resolved against that type, an override included.
            nominal = base.clone();
        } else {
            // A return type that is a generic parameter of the function
            // (`id<Item>(_:) -> Item`: a second unassigned mention, the clause)
            // or of its type (`Box<Element>`: a mention on the type's own
            // header) is not the same-named declared type.
            let mentions = self
                .swift_unassigned_type_mentions
                .get(&(callee_file.clone(), callee.clone(), nominal.clone()))
                .copied()
                .unwrap_or(0);
            let owner = self
                .declaring_type_of(&callee_file, &callee)
                .map(|owner| owner.rsplit('.').next().unwrap_or(owner).to_string());
            if mentions != 1
                || owner.is_some_and(|owner| {
                    self.swift_type_header_mentions
                        .contains(&(owner, nominal.clone()))
                })
            {
                return None;
            }
        }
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

    /// Swift: the method `type_name` inherits from a supertype it conforms to —
    /// a protocol-extension default or a base class's method — when exactly one
    /// supertype level declares it once. Abstains on every ambiguity, as
    /// [`Self::implicit_receiver_target`] does.
    pub(super) fn inherited_method(
        &self,
        family: LangFamily,
        type_name: &str,
        method: &str,
    ) -> Option<(String, String, String)> {
        self.inherited_member_in_table(&self.type_methods, family, type_name, method)
    }

    pub(super) fn inherited_field(
        &self,
        family: LangFamily,
        type_name: &str,
        field: &str,
    ) -> Option<(String, String, String)> {
        self.inherited_member_in_table(&self.type_fields, family, type_name, field)
    }

    fn inherited_member_in_table(
        &self,
        table: &TypeMemberIndex,
        family: LangFamily,
        type_name: &str,
        member: &str,
    ) -> Option<(String, String, String)> {
        let mut frontier: Vec<String> = self
            .supertypes
            .get(&(family, type_name.to_string()))
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        visited.insert(type_name.to_string());
        for _ in 0..Self::HERITAGE_WALK_MAX_DEPTH {
            let mut found: BTreeSet<(String, String, String)> = BTreeSet::new();
            let mut next: Vec<String> = Vec::new();
            for name in frontier.drain(..) {
                if !visited.insert(name.clone()) {
                    continue;
                }
                if !self.type_name_is_identifiable(family, &name) {
                    return None;
                }
                if let Some(hits) = table.get(&(family, name.clone(), member.to_string())) {
                    let [hit] = hits.as_slice() else {
                        return None;
                    };
                    found.insert((hit.0.clone(), hit.1.clone(), name.clone()));
                }
                next.extend(
                    self.supertypes
                        .get(&(family, name))
                        .into_iter()
                        .flatten()
                        .cloned(),
                );
            }
            match found.len() {
                0 => {}
                1 => return found.into_iter().next(),
                _ => return None,
            }
            if next.is_empty() {
                return None;
            }
            frontier = next;
        }
        None
    }

    /// Rust: the file of the one trait `name` that `call_file` itself names, when
    /// other declarations share the bare name.
    ///
    /// Exactly one trait of the name must exist in the corpus, and the calling
    /// file must declare it or bind the name through an import (a glob included)
    /// to the file that does. A namesake trait, or a calling file with no such
    /// evidence, gives `None`: the dispatch candidates are keyed by the bare
    /// trait name, so with two traits they could belong to either.
    fn rust_trait_named_by(
        &self,
        family: LangFamily,
        call_file: &str,
        name: &str,
    ) -> Option<String> {
        if family != LangFamily::Rust {
            return None;
        }
        let mut traits = self
            .symbol_index
            .get(name)?
            .iter()
            .filter(|(_, kind, candidate, _)| {
                family.admits(*candidate) && matches!(kind, SymbolKind::Trait)
            })
            .map(|(path, ..)| path.as_str());
        let trait_file = traits.next()?;
        if traits.any(|path| path != trait_file) {
            return None;
        }
        let named_here = trait_file == call_file
            || self
                .import_bindings
                .get(call_file)
                .and_then(|bindings| bindings.get(name))
                .is_some_and(|(file, _)| file == trait_file);
        named_here.then(|| trait_file.to_string())
    }

    /// Swift: the protocol method `method` of `protocol`, and the in-repo
    /// conformers' declarations of it. Rust: the same for a trait and its
    /// `impl Trait for Type` implementors.
    ///
    /// `None` unless `protocol` is one indexed protocol declaration that
    /// declares `method` exactly once. The conformers are the protocol's
    /// transitive subtypes (`subtypes` is built from the `: Greeter`
    /// conformance lists, extensions included); a conformer that does not write
    /// the method inherits a protocol-extension default, which is the direct
    /// target already. A protocol that refines another contributes its own
    /// conformers and is not itself a candidate.
    pub(super) fn protocol_dispatch(
        &self,
        family: LangFamily,
        call_file: &str,
        protocol: &str,
        method: &str,
    ) -> Option<ProtocolDispatch> {
        let is_protocol = self.symbol_index.get(protocol).is_some_and(|hits| {
            let mut found = false;
            let all_protocol = hits
                .iter()
                .filter(|(_, _, candidate, _)| family.admits(*candidate))
                .all(|(_, kind, _, _)| {
                    found = true;
                    matches!(kind, SymbolKind::Interface | SymbolKind::Trait)
                });
            found && all_protocol
        });
        // A name another declaration shares - a struct called like the trait -
        // is no reason to refuse a Rust trait the calling file itself names.
        let named_trait_file = if is_protocol && self.type_name_is_identifiable(family, protocol) {
            None
        } else {
            Some(self.rust_trait_named_by(family, call_file, protocol)?)
        };
        let mut declared = self
            .type_methods
            .get(&(family, protocol.to_string(), method.to_string()))?
            .clone();
        if let Some(trait_file) = &named_trait_file {
            declared.retain(|(file, _)| file == trait_file);
        }
        declared.sort();
        declared.dedup();
        let [direct] = declared.as_slice() else {
            return None;
        };
        let mut candidates: BTreeSet<(String, String)> = BTreeSet::new();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut frontier = vec![protocol.to_string()];
        for _ in 0..Self::HERITAGE_WALK_MAX_DEPTH {
            let mut next = Vec::new();
            for name in frontier.drain(..) {
                for sub in self.subtypes.get(&(family, name)).into_iter().flatten() {
                    if !visited.insert(sub.clone()) {
                        continue;
                    }
                    if let Some(hits) =
                        self.type_methods
                            .get(&(family, sub.clone(), method.to_string()))
                    {
                        if family == LangFamily::Rust {
                            for (hit_file, hit_symbol) in hits {
                                if let Some(records) = self.rust_method_impls.get(&(
                                    hit_file.clone(),
                                    sub.clone(),
                                    method.to_string(),
                                )) {
                                    let matching: Vec<_> = records
                                        .iter()
                                        .filter(|r| r.symbol.is_empty() || r.symbol == *hit_symbol)
                                        .collect();
                                    let check = if matching.is_empty() {
                                        records.iter().collect::<Vec<_>>()
                                    } else {
                                        matching
                                    };
                                    let matches_protocol =
                                        check.iter().any(|rec| match &rec.kind {
                                            devmap_extract::model::RustImplKind::TraitImpl {
                                                trait_path,
                                            } => {
                                                trait_path.rsplit("::").next().unwrap_or(trait_path)
                                                    == protocol
                                            }
                                            _ => false,
                                        });
                                    if matches_protocol {
                                        candidates.insert((hit_file.clone(), hit_symbol.clone()));
                                    }
                                } else if !self.rust_impl_row_files.contains(hit_file.as_str())
                                    && !self.rust_interim_files.contains_key(hit_file.as_str())
                                {
                                    candidates.insert((hit_file.clone(), hit_symbol.clone()));
                                }
                            }
                        } else {
                            candidates.extend(hits.iter().cloned());
                        }
                    }
                    next.push(sub.clone());
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        candidates.remove(direct);
        let from_test = devmap_extract::wiring::is_test_path(call_file);
        let targets: Vec<(String, String)> = candidates
            .into_iter()
            .filter(|(file, _)| from_test || !devmap_extract::wiring::is_test_path(file))
            .collect();
        Some((direct.clone(), targets))
    }

    /// Ruby: the module method `method` of `module`, and the declarations of
    /// `method` on classes/modules that `include` or `prepend` it (via
    /// `ruby_mixin_includers` from `heritage.rs:collect_ruby_mixins`).
    ///
    /// Returns `None` unless `module` uniquely indexes as `SymbolKind::Module`
    /// in `LangFamily::Ruby` and declares `method` once, ensuring concrete
    /// Ruby classes never fan out to subclasses. Filters test-only implementers
    /// out of production callers.
    pub(super) fn ruby_mixin_dispatch(
        &self,
        call_file: &str,
        module: &str,
        method: &str,
    ) -> Option<ProtocolDispatch> {
        let mut module_files: BTreeSet<&str> = BTreeSet::new();
        let hits = self.symbol_index.get(module)?;
        for (path, kind, candidate, _) in hits {
            if !LangFamily::Ruby.admits(*candidate) {
                continue;
            }
            if *kind != SymbolKind::Module {
                return None;
            }
            module_files.insert(path.as_str());
        }
        if module_files.len() != 1 {
            return None;
        }
        let mut declared = self
            .type_methods
            .get(&(LangFamily::Ruby, module.to_string(), method.to_string()))?
            .clone();
        declared.sort();
        declared.dedup();
        let [direct] = declared.as_slice() else {
            return None;
        };
        let mut candidates: BTreeSet<(String, String)> = BTreeSet::new();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        let mut frontier = vec![module.to_string()];
        for _ in 0..Self::HERITAGE_WALK_MAX_DEPTH {
            let mut next = Vec::new();
            for name in frontier.drain(..) {
                for includer in self.ruby_mixin_includers.get(&name).into_iter().flatten() {
                    if !visited.insert(includer.clone()) {
                        continue;
                    }
                    if let Some(method_hits) = self.type_methods.get(&(
                        LangFamily::Ruby,
                        includer.clone(),
                        method.to_string(),
                    )) {
                        candidates.extend(method_hits.iter().cloned());
                    }
                    next.push(includer.clone());
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        candidates.remove(direct);
        let from_test = devmap_extract::wiring::is_test_path(call_file);
        let targets: Vec<(String, String)> = candidates
            .into_iter()
            .filter(|(file, _)| from_test || !devmap_extract::wiring::is_test_path(file))
            .collect();
        Some((direct.clone(), targets))
    }

    /// The one `type_methods` hit a typed receiver dispatches to.
    ///
    /// `type_methods` is keyed by the *bare* type name, so `(Go, "Client",
    /// "Zzembed")` holds both `rpc.Client.Zzembed` and `llm.Client.Zzembed`
    /// when two packages declare a `Client`. One hit is the answer, as it always
    /// was. Several are refused — except in the one case Go's scoping settles:
    /// a type spelled **unqualified, in the caller's own file**, means the type
    /// the caller's package block declares ([`Self::go_own_package_method`]).
    ///
    /// `class_type` cannot say which case it is: the binding facts record
    /// `&rpc.Client{}` as `Client{..}` and `c *rpc.Client` as `Client`, and a
    /// type reached through a field or a call is spelled relative to whichever
    /// package declared *that*. So the spelling is read again, from the
    /// references the extractor emitted for this variable
    /// ([`Self::go_receiver_spelled_bare`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn receiver_type_method<'a>(
        &self,
        ext: &Extraction,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        class_type: &str,
        method: &str,
        site_pos: usize,
        hits: &'a [(String, String)],
    ) -> Option<&'a (String, String)> {
        // Swift: a `private`/`fileprivate` type, or member, of another file is
        // not a candidate for a name written here. Two files can each declare
        // an `Rng` and only the one this file can see is the receiver's type;
        // a lone hit that this file cannot see is no answer at all.
        if ext.language == "swift" {
            let visible: Vec<&(String, String)> = hits
                .iter()
                .filter(|hit| {
                    self.swift_member_hit_is_visible_from(&ext.file_path, hit, class_type)
                })
                .collect();
            return visible
                .first()
                .copied()
                .filter(|first| visible.iter().all(|hit| hit == first));
        }
        // Rust: reject receivers typed by an external/stdlib qualifier or
        // external import (without a same-file declaration), and filter hits by
        // crate visibility before any sole-hit return runs.
        if ext.language == "rust" {
            if self.rust_receiver_is_external(ext, scope, receiver, binding, class_type) {
                return None;
            }
            let visible: Vec<&(String, String)> = hits
                .iter()
                .filter(|hit| self.rust_member_hit_is_visible_from(&ext.file_path, hit, class_type))
                .collect();
            let first_file = &visible.first()?.0;
            if visible.iter().all(|(path, _)| path == first_file)
                && self.rust_refuses_a_namesakes_member(
                    ext, scope, receiver, binding, class_type, first_file, site_pos,
                )
            {
                return None;
            }
            if let Some(first) = visible
                .first()
                .copied()
                .filter(|first| visible.iter().all(|hit| hit == first))
            {
                return Some(first);
            }
            if visible.iter().all(|(path, _)| path == &visible[0].0) {
                if let Some(one) = Self::one_cfg_identity(&visible) {
                    return Some(one);
                }
            }
            // Several visible hits: the written type path and the site's
            // scope (below) decide which one is meant.
        }
        // JS/TS: the module's own scope says which namesake is meant.
        let all: Vec<&(String, String)> = hits.iter().collect();
        if let Some(scoped) = self.js_module_scoped_hits(&ext.file_path, class_type, &all) {
            return scoped
                .first()
                .copied()
                .filter(|first| scoped.iter().all(|hit| hit == first));
        }
        // Overloads of one method are several hits that name one identity
        // (`add(Int)` / `add(String)` both mint `Calc.add`): one target.
        if let Some(first) = hits
            .first()
            .filter(|first| hits.iter().all(|hit| hit == *first))
        {
            return Some(first);
        }
        let scope = binding.and_then(|b| b.scope.as_deref()).or(scope);
        if ext.language == "rust" {
            let written_path =
                Self::rust_receiver_written_type_path(ext, scope, receiver, binding, class_type)?;
            if !self.rust_interim_files.contains_key(&ext.file_path) {
                if let Some(site_scope) = self
                    .rust_site_scope
                    .get(&ext.file_path)
                    .filter(|s| s.is_known())
                {
                    let site_scope_id = site_scope.scope_at(site_pos);
                    if site_scope.is_in_gated_twin_module(site_scope_id) {
                        return None;
                    }
                    let home = self
                        .rust_resolve_type_path_origin(
                            &ext.file_path,
                            site_pos,
                            site_scope_id,
                            &written_path,
                        )
                        .one()?;
                    return match self.rust_pick_method(
                        &home,
                        hits,
                        method,
                        &ext.file_path,
                        site_scope_id,
                    ) {
                        RustPick::One((target_file, target_symbol)) => {
                            if matches!(
                                self.rust_item_visible_at(
                                    LangFamily::Rust,
                                    &ext.file_path,
                                    Site::of(site_pos),
                                    &target_file,
                                    &target_symbol,
                                ),
                                RustVisResult::Hidden { .. }
                            ) {
                                return None;
                            }
                            hits.iter()
                                .find(|(f, s)| *f == target_file && *s == target_symbol)
                        }
                        RustPick::None | RustPick::Abstain(_) => None,
                    };
                }
            }
            if written_path != class_type {
                return None;
            }
            return self.rust_same_file_method(ext, class_type, hits);
        }
        if ext.language != "go" || !Self::go_receiver_spelled_bare(ext, scope, receiver, class_type)
        {
            return None;
        }
        self.go_own_package_method(ext, class_type, hits)
    }

    fn rust_qualified_root_for_type<'a>(raw: &'a str, class_type: &str) -> Option<&'a str> {
        let mut s = raw.trim();
        loop {
            let next = s
                .strip_prefix('&')
                .or_else(|| s.strip_prefix('*'))
                .or_else(|| s.strip_prefix("mut "))
                .or_else(|| s.strip_prefix("dyn "))
                .or_else(|| s.strip_prefix("impl "));
            match next {
                Some(rest) => s = rest.trim_start(),
                None => break,
            }
        }
        if s.starts_with('\'') {
            if let Some((_, rest)) = s.split_once(char::is_whitespace) {
                s = rest.trim_start();
            }
        }
        if let Some(rest) = s.strip_prefix("mut ") {
            s = rest.trim_start();
        }
        let head = s
            .split('<')
            .next()
            .unwrap_or(s)
            .trim()
            .trim_end_matches("::");
        let prefix = head.strip_suffix(class_type)?.strip_suffix("::")?;
        let root = prefix.split("::").next()?.trim();
        (!root.is_empty()).then_some(root)
    }

    fn rust_receiver_is_external(
        &self,
        ext: &Extraction,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        class_type: &str,
    ) -> bool {
        let is_external_root = |q: &str| {
            crate::builtins::is_reserved_module_root(LangFamily::Rust, q)
                || self
                    .external_imports
                    .get(&ext.file_path)
                    .is_some_and(|imports| imports.contains_key(q))
                || self
                    .external_module_roots
                    .get(&ext.file_path)
                    .is_some_and(|roots| roots.contains(q))
        };
        if Self::path_root(receiver) == receiver {
            let enclosing = scope.unwrap_or(&ext.file_path);
            if let Some(qualifier) =
                self.declared_receiver_slot(&ext.file_path, enclosing, receiver, binding, "@mod")
            {
                // The `@mod` slot holds the whole written qualifier
                // (`std::process` for `&mut std::process::Command`), so the
                // crate it names is its first segment.
                if is_external_root(Self::path_root(qualifier)) {
                    return true;
                }
            }
        }
        if let Some(binding) = binding {
            if let Some(root) = binding
                .declared_type
                .as_deref()
                .and_then(|ty| Self::rust_qualified_root_for_type(ty, class_type))
            {
                if is_external_root(root) {
                    return true;
                }
            }
            if let Some(init) = binding.initializer.as_deref() {
                let init = init.trim();
                let ty = init
                    .strip_suffix("::new")
                    .or_else(|| init.strip_suffix("{..}"))
                    .or_else(|| init.strip_suffix("::default"))
                    .or_else(|| init.strip_suffix("::builder"));
                if let Some(root) =
                    ty.and_then(|ty| Self::rust_qualified_root_for_type(ty, class_type))
                {
                    if is_external_root(root) {
                        return true;
                    }
                }
            }
        }
        let effective_scope = binding.and_then(|b| b.scope.as_deref()).or(scope);
        for reference in ext.references.iter().filter(|reference| {
            reference.kind == ReferenceKind::Call
                && reference.assigned_to.as_deref() == Some(receiver)
                && reference.enclosing_symbol.as_deref() == effective_scope
        }) {
            let call_recv = reference.receiver_expr.as_deref().or_else(|| {
                ext.calls.iter().find_map(|call| {
                    (call.callee_name == reference.name
                        && call.span.start_byte <= reference.span.start_byte
                        && call.span.end_byte >= reference.span.end_byte)
                        .then_some(call.receiver_expr.as_deref())
                        .flatten()
                })
            });
            if let Some(root) =
                call_recv.and_then(|recv| Self::rust_qualified_root_for_type(recv, class_type))
            {
                if is_external_root(root) {
                    return true;
                }
            }
        }
        let has_same_file_decl = ext.symbols.iter().any(|sym| {
            sym.name == class_type
                && matches!(
                    sym.kind,
                    SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Trait
                )
        });
        !has_same_file_decl
            && self
                .external_imports
                .get(&ext.file_path)
                .is_some_and(|imports| imports.contains_key(class_type))
    }

    /// Whether the type of `receiver` may have come from a path rather than from
    /// the bare name `class_type`: the binding or constructor spells one
    /// (`beta::Engine::new()`), the value is another module's (`beta::make()`),
    /// or the file writes `beta::Engine` somewhere. Such a receiver need not be
    /// the `Engine` of the caller's crate.
    pub(super) fn rust_receiver_type_may_be_foreign(
        ext: &Extraction,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        class_type: &str,
    ) -> bool {
        let leaves_the_crate = |shape: &str| {
            shape.contains("::")
                && !["crate::", "self::", "super::"]
                    .iter()
                    .any(|root| shape.starts_with(root))
        };
        let scope = binding.and_then(|b| b.scope.as_deref()).or(scope);
        leaves_the_crate(receiver)
            || binding
                .and_then(|b| b.initializer.as_deref())
                .is_some_and(leaves_the_crate)
            || Self::rust_receiver_written_type_path(ext, scope, receiver, binding, class_type)
                .is_some_and(|path| path.contains("::"))
            || Self::rust_file_qualifies_type(ext, class_type)
    }

    /// Whether `ext` spells a type `type_name` by path anywhere.
    fn rust_file_qualifies_type(ext: &Extraction, type_name: &str) -> bool {
        let written: BTreeSet<(usize, usize)> = ext
            .references
            .iter()
            .filter(|written| written.kind == ReferenceKind::Type && written.name == type_name)
            .map(|written| (written.span.start_byte, written.span.end_byte))
            .collect();
        if written.is_empty() {
            return false;
        }
        let starts: BTreeSet<usize> = written.iter().map(|&(start, _)| start).collect();
        ext.references.iter().any(|qualifier| {
            qualifier.kind == ReferenceKind::TypeQualifier
                && (written.contains(&(qualifier.span.start_byte, qualifier.span.end_byte))
                    || starts.contains(&(qualifier.span.end_byte + 2)))
        })
    }

    /// Extract the written Rust type path (bare like `Client` or qualified like
    /// `crate_a::Client`) for `receiver` when it ends in `class_type`.
    /// Returns `None` if no written spelling is present or if conflicting
    /// spellings exist.
    pub(super) fn rust_receiver_written_type_path(
        ext: &Extraction,
        scope: Option<&str>,
        receiver: &str,
        binding: Option<&LocalBinding>,
        class_type: &str,
    ) -> Option<String> {
        let mut found: Option<String> = None;
        let mut saw_qualifier = false;
        let record = |found: &mut Option<String>, candidate: String| -> bool {
            let tail = candidate.rsplit("::").next().unwrap_or(&candidate);
            if tail != class_type
                || !candidate.split("::").all(Self::is_plain_ident)
                || candidate.is_empty()
            {
                return true;
            }
            match found {
                None => {
                    *found = Some(candidate);
                    true
                }
                Some(prev) if prev == &candidate => true,
                Some(_) => false,
            }
        };

        // 1. Inspect the extractor's references for this binding first:
        //    `binding.declared_type` records `&other::Repo` as bare `Repo`,
        //    whereas `ext.references` carries the exact qualifier tokens
        //    preceding `Repo`.
        for reference in ext.references.iter().filter(|reference| {
            reference.assigned_to.as_deref() == Some(receiver)
                && reference.enclosing_symbol.as_deref() == scope
        }) {
            match reference.kind {
                ReferenceKind::TypeQualifier => {
                    saw_qualifier = true;
                }
                ReferenceKind::Type if reference.name == class_type => {
                    if let Some(qual) = ext.references.iter().find(|other| {
                        other.kind == ReferenceKind::TypeQualifier
                            && other.assigned_to.as_deref() == Some(receiver)
                            && other.enclosing_symbol.as_deref() == scope
                            && other.span.start_byte == reference.span.start_byte
                            && other.span.end_byte == reference.span.end_byte
                    }) {
                        if !record(&mut found, format!("{}::{}", qual.name, reference.name)) {
                            return None;
                        }
                    } else {
                        let mut segments: Vec<&str> = vec![reference.name.as_str()];
                        let mut cursor_start = reference.span.start_byte;
                        while let Some(qual) = ext.references.iter().find(|other| {
                            other.assigned_to.as_deref() == Some(receiver)
                                && other.enclosing_symbol.as_deref() == scope
                                && other.span.end_byte + 2 == cursor_start
                        }) {
                            segments.push(qual.name.as_str());
                            cursor_start = qual.span.start_byte;
                        }
                        segments.reverse();
                        if !record(&mut found, segments.join("::")) {
                            return None;
                        }
                    }
                }
                ReferenceKind::Constructor if reference.name == class_type => {
                    let written = reference.span.end_byte - reference.span.start_byte;
                    if written == reference.name.len()
                        && !record(&mut found, reference.name.clone())
                    {
                        return None;
                    }
                }
                ReferenceKind::Call => {
                    let call_recv = reference.receiver_expr.as_deref().or_else(|| {
                        ext.calls.iter().find_map(|call| {
                            (call.callee_name == reference.name
                                && call.span.start_byte <= reference.span.start_byte
                                && call.span.end_byte >= reference.span.end_byte)
                                .then_some(call.receiver_expr.as_deref())
                                .flatten()
                        })
                    });
                    if let Some(call_recv) = call_recv {
                        let head = call_recv
                            .split('<')
                            .next()
                            .unwrap_or(call_recv)
                            .trim()
                            .trim_end_matches("::");
                        if !record(&mut found, head.to_string()) {
                            return None;
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(path) = found {
            if saw_qualifier && !path.contains("::") {
                return None;
            }
            return Some(path);
        }
        if saw_qualifier {
            return None;
        }

        // 2. Constructor / associated function chain receiver, e.g. `Client.new`,
        //    `crate_a::Client.new`, `Client.new.with_x`, or `crate_a::Client::new()?`.
        if let Some((head, _)) = receiver.split_once('.') {
            if let Some(path) = Self::rust_nominal_type_path(head) {
                if !record(&mut found, path) {
                    return None;
                }
            }
        } else if let Some(body) = receiver
            .strip_suffix("()?")
            .or_else(|| receiver.strip_suffix("()"))
        {
            if let Some((owner, _)) = body.rsplit_once("::") {
                if let Some(path) = Self::rust_nominal_type_path(owner) {
                    if !record(&mut found, path) {
                        return None;
                    }
                }
            }
        }
        if found.is_some() {
            return found;
        }

        // 3. Fallback to `binding.declared_type` / `binding.initializer` when
        //    no reference carried the spelling.
        if let Some(binding) = binding {
            if let Some(declared) = binding.declared_type.as_deref() {
                if let Some(path) = Self::rust_nominal_type_path(declared) {
                    if !record(&mut found, path) {
                        return None;
                    }
                }
            }
            if let Some(init) = binding.initializer.as_deref() {
                let init = init.trim();
                let raw_ty = init
                    .strip_suffix("::new")
                    .or_else(|| init.strip_suffix("::new()"))
                    .or_else(|| init.strip_suffix("::new()?"))
                    .or_else(|| init.strip_suffix("{..}"))
                    .or_else(|| init.strip_suffix("::default"))
                    .or_else(|| init.strip_suffix("::default()"))
                    .or_else(|| init.strip_suffix("::builder"))
                    .or_else(|| init.strip_suffix("::builder()"));
                if let Some(raw_ty) = raw_ty {
                    if let Some(path) = Self::rust_nominal_type_path(raw_ty) {
                        if !record(&mut found, path) {
                            return None;
                        }
                    }
                }
            }
        }
        found
    }

    pub(super) fn rust_same_file_method<'a>(
        &self,
        ext: &Extraction,
        class_type: &str,
        hits: &'a [(String, String)],
    ) -> Option<&'a (String, String)> {
        let type_count = ext
            .symbols
            .iter()
            .filter(|sym| {
                sym.name == class_type
                    && matches!(
                        sym.kind,
                        SymbolKind::Struct
                            | SymbolKind::Enum
                            | SymbolKind::Trait
                            | SymbolKind::Class
                            | SymbolKind::Interface
                    )
            })
            .count();
        if type_count == 0 || (type_count > 1 && !ext.rust_inline_modules.is_empty()) {
            return None;
        }
        let imported_by_name = ext.imports.iter().any(|imp| {
            imp.local_names.iter().any(|n| n == class_type)
                || (imp.local_names.is_empty()
                    && imp.imported_names.iter().any(|n| n == class_type))
        });
        if imported_by_name {
            return None;
        }
        let mut own: Vec<&(String, String)> = hits
            .iter()
            .filter(|(path, _)| path == &ext.file_path)
            .collect();
        own.sort();
        own.dedup();
        // Two bodies of one method used to share a qualified name, so dedup
        // left one pair. The later body is `base@<start>`. That is still one
        // method: the earliest span kept `base`, and the call targets that.
        Self::one_cfg_identity(&own)
    }

    /// One hit, or the unsuffixed name when every hit is a cfg copy of it.
    ///
    /// Two different methods in this file stay unresolved. A suffix whose base
    /// is not itself a hit is a real name, not a copy.
    pub(super) fn one_cfg_identity<'a>(
        own: &[&'a (String, String)],
    ) -> Option<&'a (String, String)> {
        if own.is_empty() {
            return None;
        }
        let names: BTreeSet<&str> = own.iter().map(|(_, qname)| qname.as_str()).collect();
        let mut base: Option<&str> = None;
        for (_, qname) in own {
            let canonical = devmap_extract::model::cfg_canonical(qname, &names);
            match base {
                None => base = Some(canonical),
                Some(previous) if previous == canonical => {}
                Some(_) => return None,
            }
        }
        let base = base?;
        own.iter()
            .find(|(_, qname)| qname.as_str() == base)
            .copied()
    }

    /// Whether this file wrote `receiver`'s type as a bare `class_type`, and
    /// never as a qualified one.
    ///
    /// The Go extractor ties each typed name to the variable it types through
    /// `assigned_to`: a parameter or method receiver `c *Client` is a `Type`
    /// reference, `c := &Client{}` a `Constructor` reference, and a qualified
    /// parameter type `c *rpc.Client` adds a `TypeQualifier` reference naming
    /// `rpc`. A composite literal carries no qualifier reference, but its span
    /// is the written type, so `rpc.Client{}` is the `Client` whose span is
    /// longer than its name.
    ///
    /// Refuses any qualified spelling of the variable in the scope, and a type
    /// nothing here wrote for it: one learned from a call's return, or a
    /// field's (`h.Inner` names no variable, so no reference is assigned to
    /// it, and its type is spelled in the package that declared the field).
    pub(super) fn go_receiver_spelled_bare(
        ext: &Extraction,
        scope: Option<&str>,
        receiver: &str,
        class_type: &str,
    ) -> bool {
        let mut bare = false;
        for reference in ext.references.iter().filter(|reference| {
            reference.assigned_to.as_deref() == Some(receiver)
                && reference.enclosing_symbol.as_deref() == scope
        }) {
            match reference.kind {
                ReferenceKind::TypeQualifier => return false,
                ReferenceKind::Type if reference.name == class_type => bare = true,
                ReferenceKind::Constructor if reference.name == class_type => {
                    let written = reference.span.end_byte - reference.span.start_byte;
                    if written != reference.name.len() {
                        return false;
                    }
                    bare = true;
                }
                _ => {}
            }
        }
        bare
    }

    /// The method `class_type` declares in `file`'s own Go package, when the
    /// package block is where a bare `class_type` written in `file` points.
    ///
    /// The type's declaration is [`Self::lookup_in_package`]'s answer — this
    /// file, then the one non-test file of its `(directory, package clause)`
    /// — and the method must sit in that same package, under the build-tag
    /// rule [`Self::same_package_target`] states: a non-test file does not see
    /// a `_test.go` declaration. A file with a dot-import refuses outright: it
    /// puts another package's names in this file's scope, so even a bare
    /// `Client` can mean someone else's.
    pub(super) fn go_own_package_method<'a>(
        &self,
        ext: &Extraction,
        class_type: &str,
        hits: &'a [(String, String)],
    ) -> Option<&'a (String, String)> {
        if ext
            .imports
            .iter()
            .any(|imp| imp.alias.as_deref() == Some("."))
        {
            return None;
        }
        let file = ext.file_path.as_str();
        let (declaring_file, _) = self.lookup_in_package(file, class_type)?;
        let dir = Self::parent_dir(&declaring_file);
        let package = self.go_package_by_file.get(&declaring_file)?;
        let source_is_test = file.ends_with("_test.go");
        let mut own: Vec<&(String, String)> = hits
            .iter()
            .filter(|(path, _)| {
                path.ends_with(".go")
                    && Self::parent_dir(path) == dir
                    && self.go_package_by_file.get(path) == Some(package)
                    && (source_is_test || !path.ends_with("_test.go"))
            })
            .collect();
        own.sort();
        own.dedup();
        match own.as_slice() {
            [only] => Some(*only),
            _ => None,
        }
    }
}
