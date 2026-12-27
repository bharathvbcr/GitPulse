use super::*;

impl Resolver {
    /// Bare-name miss: [`NoNamesake`] when the corpus has no symbol of that
    /// name, otherwise [`Unresolved`].
    ///
    /// Absence is evidence only where every declaration in scope was read. A
    /// call in a file whose parse may have lost a declaration — or, for Go, in
    /// a package one of whose files may have — is [`Unresolved`] even with no
    /// namesake: the declaration may be the one the parser dropped. On
    /// scholarlm at 155f2e82 every call to `readHybridSearchRequestBody` was
    /// filed `no_namesake` (explained, so silent) because its declaration sat
    /// inside an ERROR region of `search.go`.
    pub(super) fn bare_name_miss(&self, file_path: &str, callee_name: &str) -> UnresolvedClass {
        if self.symbol_index.contains_key(callee_name)
            || self.declaration_may_be_lost_for(file_path)
        {
            UnresolvedClass::Unresolved
        } else {
            UnresolvedClass::NoNamesake
        }
    }

    /// Whether a declaration visible to a bare name in `file_path` may have
    /// been lost to the parse: in the file itself, or in its Go package.
    fn declaration_may_be_lost_for(&self, file_path: &str) -> bool {
        self.declaration_loss_scopes.contains(file_path)
            || (file_path.ends_with(".go")
                && self
                    .declaration_loss_scopes
                    .contains(&format!("go:{}", Self::parent_dir(file_path))))
    }

    /// Resolve a spelling in the nearest declaring scope, retaining the full
    /// identity. A sibling function's nested declaration is never in scope.
    pub(super) fn lexical_target(
        &self,
        file: &str,
        family: LangFamily,
        caller: Option<&str>,
        name: &str,
    ) -> Option<String> {
        self.lexical_scope_target(file, family, None, caller, name, false, false)
    }

    /// [`Self::lexical_target`] restricted to type declarations (`Struct`,
    /// `Class`, `Enum`, `Interface`, `Trait`) in the same file.
    ///
    /// Used for C-family `Type` / `Heritage` references where
    /// `settle_c_family_type_collisions` disambiguated a same-named type and
    /// callable into distinct identities (`file::typedef.X` vs `file::X` or
    /// `file::struct.X` vs `file::X`) so a type reference still resolves at
    /// `SameFile` instead of abstaining on the callable namesake.
    pub(super) fn lexical_type_target(
        &self,
        file: &str,
        family: LangFamily,
        caller: Option<&str>,
        name: &str,
    ) -> Option<String> {
        self.lexical_scope_target(file, family, None, caller, name, false, true)
    }

    /// Whether `identity` is an Objective-C method that a bare C-syntax call
    /// (`bar()`) can never invoke.
    ///
    /// Objective-C has no implicit `self` for bare calls: methods are reached
    /// only through `[receiver selector]` (`message_expression`, which sets
    /// `receiver_expr: Some(...)`), never through a bare `call_expression`.
    /// In a pure `.m` file every `SymbolKind::Method` is an Objective-C method.
    /// In an Objective-C++ `.mm` file C++ `struct`/`class` methods coexist
    /// with Objective-C methods (`T.-bar` / `T.+bar`); only the `-`/`+`
    /// Objective-C selector methods are excluded, so C++ implicit-`this` calls
    /// inside `struct W` keep binding.
    fn is_objc_bare_call_excluded_method(
        file: &str,
        language: Option<&str>,
        kind: SymbolKind,
        identity: &str,
    ) -> bool {
        if language != Some("objc") || kind != SymbolKind::Method {
            return false;
        }
        if !file.ends_with(".mm") {
            return true;
        }
        let tail = identity.rsplit("::").next().unwrap_or(identity);
        let leaf = tail.rsplit('.').next().unwrap_or(tail);
        leaf.starts_with('-') || leaf.starts_with('+')
    }

    /// [`Self::lexical_target`] for a bare **call**: a Kotlin property of an
    /// enclosing class is skipped and the walk goes on outward. `val log = "t"`
    /// in a class does not hide a top-level `fun log()` from `log("x")`, because
    /// a call can only reach the function (a property is reached through a
    /// receiver, and the walk is otherwise stopped by it and refused by the
    /// call filter). Accepted residual: a function-typed property whose type is
    /// not indexed is called by Kotlin where this binds the outer function.
    pub(super) fn lexical_call_target(
        &self,
        file: &str,
        family: LangFamily,
        language: &str,
        caller: Option<&str>,
        name: &str,
    ) -> Option<String> {
        self.lexical_scope_target(file, family, Some(language), caller, name, true, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn lexical_scope_target(
        &self,
        file: &str,
        family: LangFamily,
        language: Option<&str>,
        caller: Option<&str>,
        name: &str,
        for_a_call: bool,
        types_only: bool,
    ) -> Option<String> {
        // Absent everywhere: no scope can declare it.
        let declared = self.symbol_index.get(name)?;
        // A Kotlin `typealias` spells a type declared elsewhere: a use of its
        // name reaches that declaration, as it did before the alias was a node
        // (see `drop_kotlin_aliases_shadowing_a_declaration`), so a same-file
        // alias must not hide it from the walk.
        let alias_spells_a_class = family == LangFamily::Kotlin
            && declared.iter().any(|(_, kind, declared_family, _)| {
                *declared_family == LangFamily::Kotlin
                    && Self::kotlin_declaration_an_alias_yields_to(*kind)
            });
        let mut scope = caller.unwrap_or(file);
        for _ in 0..1024 {
            let mut candidates = self
                .scope_children
                .get(&(file.to_string(), scope.to_string(), name.to_string()))
                .into_iter()
                .flatten()
                .filter(|(kind, _)| {
                    !types_only
                        || matches!(
                            kind,
                            SymbolKind::Class
                                | SymbolKind::Struct
                                | SymbolKind::Enum
                                | SymbolKind::Interface
                                | SymbolKind::Trait
                        )
                })
                .filter(|(kind, _)| {
                    !Self::family_needs_explicit_receiver(family) || *kind != SymbolKind::Method
                })
                .filter(|(kind, identity)| {
                    !(for_a_call
                        && Self::is_objc_bare_call_excluded_method(
                            file,
                            language,
                            *kind,
                            identity.as_ref(),
                        ))
                })
                .filter(|(kind, _)| !(for_a_call && Self::is_kotlin_member_property(family, *kind)))
                // The right-hand side of `typealias T = pkg.T` names another
                // declaration, never the alias it sits in.
                .filter(|(kind, identity)| {
                    !(family == LangFamily::Kotlin
                        && *kind == SymbolKind::Struct
                        && (alias_spells_a_class || Some(identity.as_ref()) == caller))
                })
                .map(|(_, identity)| identity.as_ref());
            if let Some(first) = candidates.next() {
                return candidates
                    .all(|other| other == first)
                    .then(|| first.to_string());
            }
            if scope == file {
                return None;
            }
            let next = self
                .symbol_parents
                .get(&(file.to_string(), scope.to_string()))
                .map(String::as_str)
                .unwrap_or(file);
            if next == scope {
                return None;
            }
            scope = next;
        }
        None
    }

    /// A local binding whose initializer this file extracted as a nested
    /// callable: `const walk = (folders) => { walk(folders); }; walk([])`.
    ///
    /// Unlike [`Self::lexical_target`], this does **not** walk up to the file
    /// scope. Walking up would turn `const walk = getWalk(); walk()` into a
    /// call of a module-level `walk`, which is the RA1 defect. Matching only
    /// a symbol whose parent is the caller (or the callee itself, for the
    /// recursive call inside that arrow) is the one case the binding's value
    /// is the extracted function.
    ///
    /// A bare name in Go is never a method: a method is reachable only through
    /// a receiver, so `Rebuild(1)` written inside `func (Holder) Rebuild()`
    /// names the package function, not the method it sits in, and `delete(m,
    /// k)` inside `func (c *cache) delete` is the builtin. The caller's own
    /// identity matches below (a function calling itself), which for a method
    /// caller used to answer a self-edge at DETERMINISTIC. The same holds for
    /// an Objective-C method calling a bare C function of the same name.
    pub(super) fn local_extracted_callee(
        &self,
        file: &str,
        family: LangFamily,
        language: &str,
        caller: Option<&str>,
        name: &str,
    ) -> Option<String> {
        let caller = caller?;
        let hits = self.symbol_index.get(name)?;
        let mut candidates = hits.iter().filter_map(|(path, kind, _, identity)| {
            if path != file {
                return None;
            }
            if (family == LangFamily::Go && *kind == SymbolKind::Method)
                || Self::is_objc_bare_call_excluded_method(
                    file,
                    Some(language),
                    *kind,
                    identity.as_ref(),
                )
                || Self::never_a_call_target(family, *kind)
            {
                return None;
            }
            let identity = identity.as_ref();
            if identity == caller {
                return Some(identity);
            }
            self.symbol_parents
                .get(&(file.to_string(), identity.to_string()))
                .is_some_and(|parent| parent == caller)
                .then_some(identity)
        });
        let first = candidates.next()?;
        candidates
            .all(|other| other == first)
            .then(|| first.to_string())
    }

    /// The callable `sym` is declared inside, when it is a local function (the
    /// smallest enclosing symbol is a function or method). A local function's
    /// recorded parent is the file, so containment is the only fact that tells
    /// `a`'s `helper` from `b`'s; a member, an extension, a companion member
    /// and a top-level function all answer `None`, so they stay siblings.
    pub(super) fn innermost_container<'a>(
        ext: &'a Extraction,
        sym: &ExtractedSymbol,
    ) -> Option<&'a str> {
        ext.symbols
            .iter()
            .filter(|other| {
                other.kind != SymbolKind::File
                    && other.span.start_byte <= sym.span.start_byte
                    && sym.span.end_byte <= other.span.end_byte
                    && (other.span.start_byte, other.span.end_byte)
                        != (sym.span.start_byte, sym.span.end_byte)
            })
            .min_by_key(|other| other.span.end_byte - other.span.start_byte)
            .filter(|other| matches!(other.kind, SymbolKind::Function | SymbolKind::Method))
            .map(|other| other.qualified_name.as_str())
    }

    /// Whether `resolution` binds a call written inside `caller` back to
    /// `caller` itself where `caller` is one of several same-named callables of
    /// one container (overloads share one id).
    ///
    /// Real recursion binds there too, and nothing recorded about the call (no
    /// arity) separates it from a call to a sibling overload, so the ladder
    /// abstains rather than assert either; the accepted cost is a recursion
    /// inside one overload of a real pair.
    pub(super) fn is_overload_self_call(
        &self,
        file: &str,
        caller: &str,
        resolution: Option<&Resolution>,
    ) -> bool {
        let Some(
            Resolution::SameFile {
                target_symbol,
                target_file,
            }
            | Resolution::ReceiverType {
                target_symbol,
                target_file,
                ..
            },
        ) = resolution
        else {
            return false;
        };
        target_symbol == caller
            && target_file == file
            && self
                .shared_identities
                .contains(&(file.to_string(), caller.to_string()))
    }

    /// The leftmost segment of a dotted, scoped or slashed path.
    ///
    /// One owner for a split that `classify_unresolved` was doing inline and
    /// `index_extractions` now needs too — `metrics.counters.Inc()` is evidence
    /// about `metrics`, `std::fs::write()` about `std`, and a Go specifier
    /// `example.com/pkg/sub` about `example.com`. All three separators, because
    /// the caller does not know which language wrote the string.
    pub(super) fn path_root(path: &str) -> &str {
        let trimmed = path.strip_prefix("::").unwrap_or(path);
        let root = trimmed
            .split("::")
            .next()
            .unwrap_or(trimmed)
            .split('.')
            .next()
            .unwrap_or(trimmed)
            .split("?->")
            .next()
            .unwrap_or(trimmed)
            .split("->")
            .next()
            .unwrap_or(trimmed)
            .split('/')
            .next()
            .unwrap_or(trimmed);
        root.strip_suffix("()")
            .filter(|s| !s.is_empty())
            .unwrap_or(root)
    }

    /// Whether any indexed file this family may resolve into declares `name`.
    ///
    /// The corpus's veto over a name table. A rung that says "the language
    /// declares this" must not fire where the *repository* declares it too:
    /// there the ladder either bound the reference already or abstained between
    /// several declarations, and an abstention filed as "expected" is a real
    /// ambiguity hidden behind a label. Any symbol kind counts — a struct, a
    /// trait and a function named `Default` are all reasons to abstain.
    pub(super) fn family_declares(&self, family: LangFamily, name: &str) -> bool {
        self.symbol_index.get(name).is_some_and(|hits| {
            hits.iter()
                .any(|(_, _, candidate_family, _)| family.admits(*candidate_family))
        })
    }

    /// Whether `file` can name an indexed declaration spelled `name`: one in its
    /// own module, in a module it imports, or in a file no manifest places. A
    /// `protocol View` in a package the file does not import is not a candidate
    /// for its SwiftUI `View`, so it does not veto the SDK's.
    fn swift_can_name(&self, file: &str, name: &str) -> bool {
        let modules_of = |path: &str| {
            self.swift_module_by_file
                .get(path)
                .filter(|modules| !modules.is_empty())
        };
        self.symbol_index.get(name).is_some_and(|hits| {
            hits.iter().any(|(target, _, family, _)| {
                if !LangFamily::Swift.admits(*family) {
                    return false;
                }
                let Some(declaring) = modules_of(target) else {
                    return true;
                };
                let shares = |path: &str| {
                    modules_of(path).is_some_and(|own| own.iter().any(|m| declaring.contains(m)))
                };
                // An import of an indexed module binds that module's names.
                target == file
                    || shares(file)
                    || self
                        .import_bindings
                        .get(file)
                        .is_some_and(|bound| bound.values().any(|(from, _)| shares(from)))
            })
        })
    }

    /// Whether the corpus declares a non-member symbol in `family` that shadows
    /// a host-global object name (e.g., `class Date`, `class Document`,
    /// `function process`, `const window = ...`).
    ///
    /// Member declarations (`SymbolKind::Field` and `SymbolKind::Method`) live
    /// on a receiver object (`foo.location`, `worker.process()`) and do not
    /// shadow the runtime's global object.
    pub(super) fn host_global_is_shadowed(&self, family: LangFamily, name: &str) -> bool {
        self.symbol_index.get(name).is_some_and(|hits| {
            hits.iter().any(|(_, kind, candidate_family, _)| {
                family.admits(*candidate_family)
                    && !matches!(kind, SymbolKind::Field | SymbolKind::Method)
            })
        })
    }

    /// Whether the Rust corpus declares its own type/trait/module symbol
    /// shadowing a prelude type name. Preserves real corpus shadowing while
    /// allowing non-type symbols (such as `SymbolKind::Method` named `Drop`)
    /// and idiomatic `type Result<T> = std::result::Result<T, E>` aliases
    /// (`SymbolKind::Interface` with no declared `Result` methods) to remain
    /// stdlib prelude types/traits.
    fn rust_prelude_type_is_shadowed(&self, name: &str) -> bool {
        let Some(hits) = self.symbol_index.get(name) else {
            return false;
        };
        let rust_type_hits: Vec<_> = hits
            .iter()
            .filter(|(_, kind, candidate_family, _)| {
                LangFamily::Rust.admits(*candidate_family)
                    && matches!(
                        kind,
                        SymbolKind::Struct
                            | SymbolKind::Enum
                            | SymbolKind::Trait
                            | SymbolKind::Interface
                            | SymbolKind::Class
                            | SymbolKind::Module
                    )
            })
            .collect();
        if rust_type_hits.is_empty() {
            return false;
        }
        if name == "Result"
            && rust_type_hits
                .iter()
                .all(|(_, kind, _, _)| *kind == SymbolKind::Interface)
            && !self
                .type_methods
                .keys()
                .any(|(fam, ty, _)| *fam == LangFamily::Rust && ty == "Result")
        {
            return false;
        }
        true
    }

    fn prelude_type_is_shadowed(&self, family: LangFamily, name: &str) -> bool {
        if family == LangFamily::Rust {
            self.rust_prelude_type_is_shadowed(name)
        } else {
            self.family_declares(family, name)
        }
    }

    /// Whether `ty` is a Rust slice or array impl key such as `[u8]`, `[T]`,
    /// `[u8; 4]`, or `&[u8]`.
    pub(super) fn is_rust_slice_impl_key(ty: &str) -> bool {
        let trimmed = ty.trim().trim_start_matches('&').trim();
        let trimmed = trimmed.strip_prefix("mut ").map_or(trimmed, str::trim);
        trimmed.starts_with('[') && trimmed.ends_with(']')
    }

    /// Whether the Rust corpus declares a method or trait-default method named
    /// `callee_name` on `type_name` or its stdlib deref peer (`str`/`String`,
    /// `Path`/`PathBuf`, `Vec`/`[T]`, `OsStr`/`OsString`, `CStr`/`CString`),
    /// including concrete slice/array impl keys such as `[u8]` when `type_name`
    /// is canonical `[T]` or `Vec`.
    ///
    /// Guards direct-value `Builtin`/`External` classification so repo-local
    /// extension traits (`StrExt`, `PathExt`, `CmdExt`, `SliceExt`) stay
    /// fail-open instead of being hidden behind a stdlib label.
    fn rust_type_has_local_method_or_extension(&self, type_name: &str, callee_name: &str) -> bool {
        let has_on = |ty: &str| {
            if self.type_methods.contains_key(&(
                LangFamily::Rust,
                ty.to_string(),
                callee_name.to_string(),
            )) {
                return true;
            }
            self.supertypes
                .get(&(LangFamily::Rust, ty.to_string()))
                .is_some_and(|traits| {
                    traits.iter().any(|tr| {
                        self.type_methods.contains_key(&(
                            LangFamily::Rust,
                            tr.clone(),
                            callee_name.to_string(),
                        ))
                    })
                })
        };
        let peers: &[&str] = match type_name {
            "str" | "String" => &["str", "String"],
            "Path" | "PathBuf" => &["Path", "PathBuf"],
            "Vec" | "[T]" => &["Vec", "[T]"],
            "OsStr" | "OsString" => &["OsStr", "OsString"],
            "CStr" | "CString" => &["CStr", "CString"],
            other => &[other],
        };
        if peers.iter().any(|ty| has_on(ty)) {
            return true;
        }
        if matches!(type_name, "Vec" | "[T]") || Self::is_rust_slice_impl_key(type_name) {
            return self
                .rust_slice_impl_types
                .get()
                .iter()
                .any(|slice_ty| has_on(slice_ty));
        }
        false
    }

    /// Extracts `(qualifier, type_name)` from a Rust `LocalBinding::initializer`
    /// when the binding's direct RHS is an associated constructor with an
    /// established return-type contract (infallible constructors such as
    /// `Vec::new()`, `String::from()`, `BTreeMap::new()`,
    /// `std::process::Command::new()`, or explicitly unwrapped `?`/`.unwrap()`
    /// fallible constructors such as `std::ffi::CString::new()?`).
    ///
    /// Reading from `LocalBinding::initializer` keeps facts specific to the
    /// originating binding (preventing leakage across shadowed `let` bindings
    /// and excluding nested argument calls like `Some(String::new())`).
    fn rust_binding_constructor_hint(
        &self,
        binding: &LocalBinding,
    ) -> Option<(Option<String>, String)> {
        let shape = binding.initializer.as_deref()?;
        let (call, unwrapped) = match shape.strip_suffix("()?") {
            Some(call) => (call, true),
            None => (shape.strip_suffix("()")?, false),
        };
        let (owner_path, method) = call.rsplit_once("::")?;
        if !Self::is_plain_ident(method) {
            return None;
        }
        let (qualifier, type_name) = match owner_path.rsplit_once("::") {
            Some((qual, ty)) => (Some(qual), ty),
            None => (None, owner_path),
        };
        if type_name.is_empty()
            || type_name == "Self"
            || matches!(
                type_name,
                "Rc" | "Arc" | "Box" | "RefCell" | "Cell" | "Mutex" | "RwLock"
            )
            || !Self::is_plain_ident(type_name)
            || !type_name.starts_with(|c: char| c.is_ascii_uppercase())
        {
            return None;
        }
        if let Some(qual) = qualifier {
            if !qual.split("::").all(Self::is_plain_ident) {
                return None;
            }
            if matches!(Self::path_root(qual), "crate" | "super" | "self") {
                return None;
            }
        }
        let contract_matches = if !unwrapped {
            matches!(method, "default" | "from" | "from_iter")
                || matches!(
                    (type_name, method),
                    ("Vec", "new" | "with_capacity" | "from_raw_parts")
                        | ("String", "new" | "with_capacity")
                        | (
                            "HashMap"
                                | "BTreeMap"
                                | "HashSet"
                                | "BTreeSet"
                                | "VecDeque"
                                | "BinaryHeap"
                                | "LinkedList",
                            "new" | "with_capacity" | "with_hasher" | "with_capacity_and_hasher"
                        )
                        | ("PathBuf" | "OsString", "new" | "with_capacity")
                        | ("Command", "new")
                        | (
                            "Duration",
                            "new"
                                | "from_secs"
                                | "from_millis"
                                | "from_micros"
                                | "from_nanos"
                                | "from_secs_f32"
                                | "from_secs_f64"
                        )
                        | ("Instant" | "SystemTime", "now")
                        | (
                            "BufReader" | "BufWriter" | "LineWriter",
                            "new" | "with_capacity"
                        )
                        | ("Cursor", "new")
                        | (
                            "AtomicBool"
                                | "AtomicUsize"
                                | "AtomicIsize"
                                | "AtomicU8"
                                | "AtomicU16"
                                | "AtomicU32"
                                | "AtomicU64"
                                | "AtomicI8"
                                | "AtomicI16"
                                | "AtomicI32"
                                | "AtomicI64"
                                | "AtomicPtr",
                            "new"
                        )
                        | (
                            "OnceLock"
                                | "LazyLock"
                                | "Condvar"
                                | "Barrier"
                                | "OpenOptions"
                                | "DirBuilder",
                            "new"
                        )
                )
        } else {
            matches!(
                (type_name, method),
                ("CString", "new")
                    | ("File", "open" | "create" | "create_new")
                    | (
                        "TcpStream" | "TcpListener" | "UdpSocket",
                        "connect" | "bind"
                    )
                    | ("String", "from_utf8" | "from_utf16")
                    | (
                        "NonZeroU8"
                            | "NonZeroU16"
                            | "NonZeroU32"
                            | "NonZeroU64"
                            | "NonZeroU128"
                            | "NonZeroUsize"
                            | "NonZeroI8"
                            | "NonZeroI16"
                            | "NonZeroI32"
                            | "NonZeroI64"
                            | "NonZeroI128"
                            | "NonZeroIsize",
                        "new"
                    )
            )
        };
        if !contract_matches {
            return None;
        }
        if let Some(qual) = qualifier {
            if !crate::builtins::is_reserved_module_root(LangFamily::Rust, Self::path_root(qual))
                && self.rust_corpus_declares_type(type_name)
            {
                return None;
            }
        } else if self.rust_corpus_declares_type(type_name) {
            return None;
        }
        Some((qualifier.map(str::to_string), type_name.to_string()))
    }

    /// Whether any Java, Kotlin, Scala or Groovy file of the corpus declares a
    /// symbol of this name, of any kind.
    pub(super) fn jvm_source_declares(&self, name: &str) -> bool {
        self.symbol_index.get(name).is_some_and(|hits| {
            hits.iter().any(|(file, _, _, _)| {
                matches!(
                    file.rsplit_once('.').map(|(_, extension)| extension),
                    Some("java" | "kt" | "kts" | "scala" | "groovy")
                )
            })
        })
    }

    /// Why a JS/TS import that found nothing found nothing, when the module it
    /// names withholds the name: a default over an `export *` barrel, which
    /// never forwards `default`, or a CommonJS export the file does not prove.
    ///
    /// `default_import` says the callee is bound by `import X from '…'`.
    ///
    /// The import is looked up the way the call ladder looked it up: a bare
    /// callee through its own binding, a one-segment receiver (`t.name()`,
    /// `t` from `require`) through the receiver's.
    pub(super) fn abstention_reason(
        &self,
        family: LangFamily,
        file: &str,
        scope: Option<&str>,
        receiver: Option<&str>,
        callee: &str,
        default_import: bool,
    ) -> Option<String> {
        if family != LangFamily::JsTs {
            return None;
        }
        let (target, name) = match receiver {
            None => {
                let (target, imported) = self.import_binding_at(family, file, scope, callee)?;
                (target.clone(), imported.clone())
            }
            Some(receiver) if !receiver.is_empty() && !receiver.contains(['.', '(', '[']) => {
                let (target, _) = self.import_binding_at(family, file, scope, receiver)?;
                (target.clone(), callee.to_string())
            }
            Some(_) => return None,
        };
        // A whole-module handle called as a function is the module's default,
        // and so is the name a default import binds (the binding table keeps the
        // importer's own spelling for it).
        let name = if name == "*" || (default_import && receiver.is_none()) {
            "default"
        } else {
            name.as_str()
        };
        if self.scope_locals.contains(&(
            target.clone(),
            target.clone(),
            format!("{}{name}", devmap_extract::model::CJS_WITHHELD_PREFIX),
        )) {
            return Some(
                "commonjs export withheld: assigned more than once, or `module.exports` is reassigned in the file"
                    .to_string(),
            );
        }
        (name == "default"
            && self.star_export_files.contains(&target)
            && !self.default_exports.contains_key(&target))
        .then(|| "default is not re-exported by `export *`".to_string())
    }

    /// Whether a bare type name in `file_path` is a `java.lang` type, as far as
    /// the index can prove: a Java file, a `java.lang` spelling, no JVM-language
    /// declaration of it, and not shadowed by a type parameter.
    ///
    /// On fresh extractions carrying `JavaFacts` (scoped per-name type
    /// parameters), in-scope type parameters are already classified as
    /// `LocalBinding` before `classify_unresolved` runs, so `String` in
    /// `class Holder<T>` is truthfully `java.lang.String`. Pre-`JavaFacts`
    /// payloads still fail closed on `FILE_DECLARES_TYPE_PARAMETERS`.
    pub(super) fn claims_java_lang(&self, file_path: &str, name: &str) -> bool {
        file_path.ends_with(".java")
            && crate::builtins::is_java_lang_type(name)
            && !self.jvm_source_declares(name)
            && (self.file_has_java_facts(file_path)
                || !self.file_declares_type_parameters(file_path))
    }

    /// Whether the extractor saw a Java type-parameter list in `file_path`.
    pub(super) fn file_declares_type_parameters(&self, file_path: &str) -> bool {
        self.scope_locals.contains(&(
            file_path.to_string(),
            file_path.to_string(),
            devmap_extract::model::FILE_DECLARES_TYPE_PARAMETERS.to_string(),
        ))
    }

    /// Whether an unresolved Java type reference to `name` stayed unexplained
    /// only because its file declares a type-parameter list: the name is a
    /// `java.lang` spelling that [`Self::claims_java_lang`] refused.
    pub(super) fn is_possibly_a_type_parameter(&self, file_path: &str, name: &str) -> bool {
        file_path.ends_with(".java")
            && crate::builtins::is_java_lang_type(name)
            && !self.jvm_source_declares(name)
            && self.file_declares_type_parameters(file_path)
    }

    /// Why a call that failed the resolution ladder has no edge (SC18).
    ///
    /// Ordered by strength of evidence, and **fail-open toward `Unresolved`**:
    /// every rung must prove its claim, and a call that proves nothing keeps the
    /// label that means "this may be a defect". Mislabelling a real failure as
    /// expected is the only outcome here that loses information.
    pub(super) fn classify_unresolved(
        &self,
        file_path: &str,
        family: LangFamily,
        callee_name: &str,
        receiver: Option<&str>,
        enclosing_symbol: &str,
        position: UsePosition<'_>,
    ) -> UnresolvedClass {
        // X40. A name in type position is classified from type-position
        // evidence, and only then from the value-position ladder below.
        //
        // Ordered the way the value rungs are: file-specific evidence (the
        // qualifier the author wrote) outranks a name list, for the same reason
        // an import outranks the host-global table.
        if let UsePosition::Type {
            types: Some(typed),
            scope,
        } = position
        {
            // `t *testing.T`. The extractor splits the written type into a bare
            // name for dispatch and a `TypeQualifier` sibling for provenance
            // (SC25), so by the time the bare `T` fails the ladder the qualifier
            // is the only thing that still knows where it came from. Read
            // through `declared_types`, which is where that sibling was
            // indexed, and scope-only for the SC9 reason: a qualifier this
            // scope wrote may not speak for a same-named binding in another.
            let qualifier = self.qualifier_declared_in(file_path, scope, typed);
            if let Some(qualifier) = qualifier {
                let root = qualifier.split("::").next().unwrap_or(qualifier);
                if let Some(module) = self
                    .external_imports
                    .get(file_path)
                    .and_then(|imports| imports.get(qualifier).or_else(|| imports.get(root)))
                {
                    return UnresolvedClass::External {
                        module: module.clone(),
                    };
                }
                // A repo-relative qualifier that named no indexed file is an
                // index gap, exactly as it is for a call — never `External`.
                if self
                    .unindexed_local_imports
                    .get(file_path)
                    .is_some_and(|imports| {
                        imports.contains_key(qualifier) || imports.contains_key(root)
                    })
                {
                    return UnresolvedClass::Unresolved;
                }
            }
        }

        // Swift: an operator no indexed type overloads is the standard
        // library's, whatever its operands are.
        if family == LangFamily::Swift
            && !callee_name.is_empty()
            && !callee_name.chars().any(|c| c.is_alphanumeric() || c == '_')
            && !self.symbol_index.contains_key(callee_name)
        {
            return UnresolvedClass::NoNamesake;
        }

        // The enclosing scope's own binding beats every wider authority, so it
        // is asked first. A parameter named `len` shadows Go's builtin, and a
        // parameter named `useState` shadows the import: in both cases the call
        // goes to the local value, and answering from the wider table would be
        // the right label for the wrong reason.
        //
        // Only *bare* callees: `x.handler()` is a method on some `x`, and the
        // fact that this scope also binds a `handler` says nothing about it.
        //
        // In Rust, value and type namespaces are separate, so a value local
        // (e.g. `let str = ...` or `fn f(str: &str)`) must never shadow or
        // classify a Rust `UsePosition::Type` reference as `LocalBinding`.
        let skip_local_for_rust_type =
            family == LangFamily::Rust && matches!(position, UsePosition::Type { .. });
        if receiver.is_none()
            && !skip_local_for_rust_type
            && self.scope_declares_local(file_path, enclosing_symbol, callee_name)
        {
            return UnresolvedClass::LocalBinding;
        }

        let external = self.external_imports.get(file_path);
        // An import whose specifier is repo-relative and whose target is not
        // indexed. Consulted at every point `external` is, and *ahead* of it in
        // no case — the two maps are disjoint by construction — but ahead of the
        // host-global table for the same reason `external` is: `from .helpers
        // import fetch` is file-specific evidence about what `fetch` is, and it
        // must not be answered from a list of runtime globals.
        let local_gap = self.unindexed_local_imports.get(file_path);

        let Some(receiver) = receiver else {
            // `useState()`: the bare name is itself an imported binding.
            if let Some(module) = external.and_then(|imports| imports.get(callee_name)) {
                return UnresolvedClass::External {
                    module: module.clone(),
                };
            }
            // `from .helpers import thing`: the import proves the name is
            // *inside* this repository, so failing to resolve it is an index
            // gap. That is the tier that means "this may be a defect", never
            // `External`, which is printed as expected and not worth acting on.
            if local_gap.is_some_and(|imports| imports.contains_key(callee_name)) {
                return UnresolvedClass::Unresolved;
            }
            // A module-scope binding of the file itself (`const fetchThing =
            // vi.fn()`). After the two import rungs, not with the enclosing
            // scope's own binding above: a `const { x } = require('m')` is a
            // module-scope declarator too, and the import is what says where
            // it came from.
            if self.file_scope_declares(file_path, callee_name) {
                return UnresolvedClass::LocalBinding;
            }
            // Type names obey the same binding precedence as callees:
            // `use other::String` and a generic `<String>` both shadow the
            // prelude. Qualified types were handled above; only a bare name
            // with no stronger origin may be explained by a name table.
            if matches!(position, UsePosition::Type { .. }) {
                if crate::builtins::is_reserved_module_root(family, callee_name) {
                    return UnresolvedClass::External {
                        module: callee_name.to_string(),
                    };
                }
                if crate::builtins::is_prelude_type(family, callee_name)
                    && !self.prelude_type_is_shadowed(family, callee_name)
                {
                    return UnresolvedClass::Builtin;
                }
                // J-T1, the last route of a Java type name: declaration, same
                // package and imports have all failed, so `java.lang` is what is
                // left. C, C++ and C# have a `String` of their own, so it is the Java *file*
                // that gates the table, and a JVM-language declaration of the
                // name anywhere in the corpus keeps the miss unexplained: it may
                // be a bind failure, not the JDK's type. A namesake in another
                // language (Go's `String()` method) is no evidence either way.
                if self.claims_java_lang(file_path, callee_name) {
                    return UnresolvedClass::External {
                        module: format!("java.lang.{callee_name}"),
                    };
                }
            }
            // Written imports outrank the language/prelude table. In
            // particular, `from .missing import len` is an index gap rather
            // than a builtin merely because its spelling matches one.
            if crate::builtins::is_builtin(family, callee_name) {
                return UnresolvedClass::Builtin;
            }
            if family == LangFamily::Swift && !self.swift_can_name(file_path, callee_name) {
                if crate::builtins::is_prelude_type(family, callee_name) {
                    return UnresolvedClass::Builtin;
                }
                let modules = self.imported_swift_modules(file_path);
                if let Some(module) = crate::builtins::swift_sdk_module(
                    modules.iter().map(String::as_str),
                    callee_name,
                ) {
                    return UnresolvedClass::External {
                        module: module.to_string(),
                    };
                }
            }
            // `setTimeout()` / `fetch()`: no import binds it because the
            // runtime puts it on the global object. Checked *after* the import
            // rung on purpose — an explicit `import { fetch } from 'node-fetch'`
            // is file-specific evidence and outranks a global name list.
            if let Some(environment) = crate::builtins::host_global_environment(family, callee_name)
            {
                return UnresolvedClass::HostGlobal {
                    environment: environment.to_string(),
                };
            }
            // `from numpy import *`: nothing binds `zeros` by name, but the
            // star import is where it may have come from, which is the evidence
            // that kept it from a namesake. Last, so that a name an explicit
            // import, a builtin or a host global already accounts for keeps
            // the more specific label.
            if let Some(module) = external.and_then(|imports| imports.get(STAR_IMPORT)) {
                return UnresolvedClass::External {
                    module: module.clone(),
                };
            }
            if local_gap.is_some_and(|imports| imports.contains_key(STAR_IMPORT)) {
                return UnresolvedClass::Unresolved;
            }
            return self.bare_name_miss(file_path, callee_name);
        };

        // A path receiver is rooted at its leftmost segment, so
        // `metrics.counters.Inc()` is evidence about `metrics` and
        // `std::fs::write()` is evidence about `std`. Both separators are
        // handled because Rust's `scoped_identifier` receivers use `::`.
        let root = Self::path_root(receiver);
        let (receiver_binding, receiver_kind, receiver_dom_type) = match position {
            UsePosition::Value {
                receiver_binding,
                receiver_kind,
                receiver_dom_type,
            } => (receiver_binding, receiver_kind, receiver_dom_type),
            UsePosition::Type { .. } => (None, None, None),
        };

        let declared = |slot: &str| {
            self.declared_receiver_slot(file_path, enclosing_symbol, root, receiver_binding, slot)
        };
        let rust_ctor_hint = (family == LangFamily::Rust && receiver == root)
            .then(|| receiver_binding.and_then(|b| self.rust_binding_constructor_hint(b)))
            .flatten();
        let rust_direct_type = (family == LangFamily::Rust && receiver == root)
            .then(|| {
                receiver_binding
                    .and_then(|b| b.declared_type.as_deref())
                    .or_else(|| rust_ctor_hint.as_ref().map(|(_, ty)| ty.as_str()))
                    .or_else(|| declared("@type"))
            })
            .flatten();
        let rust_direct_mod = (family == LangFamily::Rust && receiver == root)
            .then(|| {
                rust_ctor_hint
                    .as_ref()
                    .and_then(|(q, _)| q.as_deref())
                    .or_else(|| declared("@mod"))
            })
            .flatten();
        let rust_direct_extension_guard = rust_direct_type
            .is_some_and(|ty| self.rust_type_has_local_method_or_extension(ty, callee_name));

        if let Some(imports) = external {
            // `strings.TrimSpace()` / `assert.Equal()`: the receiver is the
            // local handle for a module that resolved to no indexed file.
            // A captured value or local binding bearing that name is a different binding.
            if receiver_binding.is_none()
                && !self.scope_declares_local(file_path, enclosing_symbol, root)
            {
                if let Some(module) = imports.get(root) {
                    return UnresolvedClass::External {
                        module: module.clone(),
                    };
                }
            }

            // SC25. `t.Fatalf()` where `t` is a `*testing.T`: the receiver is a
            // value, not a module handle, so the lookup above cannot see it.
            // Its *declared type* is the evidence — if that type name is itself
            // an imported binding whose module is outside the corpus, then the
            // method belongs to that module and could never have resolved.
            //
            // The scoped binding is authoritative *as a unit*, across both
            // slots. Falling back per-slot is the SC9 defect wearing a new
            // shape: given `TestOne(t *testing.T)` and `useTracker(t *Tracker)`
            // in one file, `t.RecordMissing()` finds no scoped qualifier —
            // `Tracker` is unqualified — and a per-slot fallback then answers
            // from the file-wide `t -> testing` left by the *other* function,
            // declaring a local type's method external at full confidence.
            //
            // So: if this scope says anything at all about the receiver, only
            // this scope may speak for it.
            let allow_external_receiver =
                family != LangFamily::Rust || (receiver == root && !rust_direct_extension_guard);

            // `t *testing.T`: the type is written with its package, and that
            // package is the import that resolved to nothing.
            if allow_external_receiver {
                let mod_qual = if family == LangFamily::Rust {
                    rust_direct_mod
                } else {
                    declared("@mod")
                };
                if let Some(module) = mod_qual.and_then(|q| imports.get(q)) {
                    return UnresolvedClass::External {
                        module: module.clone(),
                    };
                }
                // `use reqwest::Client; c: &Client`: no qualifier survives at the
                // use site, but the bare type name is itself an imported binding.
                let typed = if family == LangFamily::Rust {
                    rust_direct_type
                } else {
                    declared("@type")
                };
                if let Some(module) = typed.and_then(|t| imports.get(t)) {
                    return UnresolvedClass::External {
                        module: module.clone(),
                    };
                }
            }
        }

        // Rust direct value receivers whose declared `@mod` qualifier is rooted
        // at a reserved stdlib crate (`std::`, `core::`, `alloc::`) or a
        // file-visible external module root (including declared Cargo
        // dependencies), even when the file has no external `use` imports.
        // Strictly gated on `receiver == root` and repo-local extension-trait
        // abstention.
        if family == LangFamily::Rust && receiver == root && !rust_direct_extension_guard {
            if let Some(q) = rust_direct_mod {
                let mod_root = Self::path_root(q);
                let is_local_root = self
                    .local_module_roots
                    .get(file_path)
                    .is_some_and(|roots| roots.contains(mod_root));
                if !is_local_root
                    && (crate::builtins::is_reserved_module_root(LangFamily::Rust, mod_root)
                        || self
                            .external_module_roots
                            .get(file_path)
                            .is_some_and(|roots| roots.contains(mod_root)))
                {
                    return UnresolvedClass::External {
                        module: mod_root.to_string(),
                    };
                }
            }
        }

        // Swift, Rust, and JS/TS prelude (and Swift SDK) methods on a typed value.
        // SC25's import-handle lookup cannot see `s.count` / `v.len()` / `set.has()`
        // where the receiver's declared type is a language prelude type rather than
        // an imported binding. Prelude answers without an import; Swift SDK
        // types answer only when this file imported that module.
        //
        // For Rust and JS/TS, require `receiver == root` (or a direct `this.<field>`
        // receiver in JS/TS) so chained receivers stay untouched: a method called on
        // an intermediate expression does not inherit the root's prelude type.
        // Also veto when `local_gap` names `declared_type` so an unindexed
        // local import outranks the prelude table.
        let jsts_this_field = family == LangFamily::JsTs
            && receiver
                .strip_prefix("this.")
                .is_some_and(|field| !field.is_empty() && !field.contains('.'));
        if matches!(
            family,
            LangFamily::Swift | LangFamily::Rust | LangFamily::JsTs
        ) && (family == LangFamily::Swift || receiver == root || jsts_this_field)
        {
            let declared_type = if jsts_this_field {
                let owner_scope = self
                    .jsts_enclosing_or_self_class(file_path, enclosing_symbol)
                    .map(|owner| format!("{file_path}::{owner}"));
                owner_scope.as_deref().and_then(|field_scope| {
                    let bare_field = receiver.strip_prefix("this.")?;
                    self.declared_types
                        .get(&format!("{file_path}:{field_scope}:{receiver}@type"))
                        .or_else(|| {
                            self.declared_types
                                .get(&format!("{file_path}:{field_scope}:{bare_field}@type"))
                        })
                        .map(String::as_str)
                })
            } else if family == LangFamily::Rust {
                rust_direct_type
            } else {
                self.declared_receiver_slot(
                    file_path,
                    enclosing_symbol,
                    root,
                    receiver_binding,
                    "@type",
                )
            };
            if let Some(declared_type) = declared_type {
                let vetoed_by_local_gap = matches!(family, LangFamily::Rust | LangFamily::JsTs)
                    && local_gap.is_some_and(|imports| imports.contains_key(declared_type));
                let vetoed_by_external = family == LangFamily::JsTs
                    && external.is_some_and(|imports| imports.contains_key(declared_type));
                let open_index_record = family == LangFamily::JsTs && declared_type == "Record";
                if !vetoed_by_local_gap
                    && !vetoed_by_external
                    && !open_index_record
                    && !(family == LangFamily::Rust && rust_direct_extension_guard)
                    && crate::builtins::is_prelude_type(family, declared_type)
                    && !self.prelude_type_is_shadowed(family, declared_type)
                {
                    return UnresolvedClass::Builtin;
                }
                if family == LangFamily::Swift && !self.swift_can_name(file_path, declared_type) {
                    let modules = self.imported_swift_modules(file_path);
                    if let Some(module) = crate::builtins::swift_sdk_module(
                        modules.iter().map(String::as_str),
                        declared_type,
                    ) {
                        return UnresolvedClass::External {
                            module: module.to_string(),
                        };
                    }
                }
            }
        }

        // `helpers.thing()` where `helpers` came from `from . import helpers`
        // and that module is not indexed. The receiver *is* typed — by an
        // import — so this is not an uninferred receiver; it is the same index
        // gap as the bare case above.
        if receiver_binding.is_none() && local_gap.is_some_and(|imports| imports.contains_key(root))
        {
            return UnresolvedClass::Unresolved;
        }

        // X43. The receiver is a **module path** rather than a value.
        //
        // `std::fs::write(...)` reached `UninferredReceiver`, the tier that
        // means "the receiver is a value whose type we could not infer", and
        // `std::fs` is not a value at all. 2,128 rows on this repository, plus
        // 373 rooted at `serde_json` — a crate the file's own `use` lines name,
        // whose *root* is a key no handle-keyed map above holds, because Rust
        // makes a crate addressable by path without a `use` of the root.
        //
        // Two shapes, and the test differs because the evidence does:
        //
        // * a receiver containing `::` whose every segment is a plain
        //   identifier is a path *syntactically* — no binding in these
        //   languages can contain `::`, so this cannot mistake a local for a
        //   module. It is also what keeps a chained-call receiver out: the text
        //   `std::fs::write("out.txt", body)` has a segment with parentheses,
        //   so `unwrap()` on its result stays an uninferred receiver, which is
        //   what it is.
        // * a bare root is only a module if the enclosing scope does **not**
        //   bind that name. `serde_json::from_str(x)` reduces to the receiver
        //   `serde_json`, and `let serde_json = build(); serde_json.take()`
        //   reduces to the same string — the scope's own binding tables are the
        //   only thing that separates them, and they are asked in the same
        //   direction the `LocalBinding` rung asks them.
        // A positive use-site fact is authoritative even for an untyped
        // capture. Absence is not proof of no binding: older/hand-built
        // extractions may omit site facts, so retain their wider evidence.
        let root_is_a_value_here =
            self.root_is_a_value(file_path, enclosing_symbol, root, receiver_binding);
        // The bare shape requires the receiver to *be* the root and nothing
        // else. `std::fs::write("out.txt", body)` as the receiver of `unwrap()`
        // is also rooted at `std`, and it is an expression, not a module — the
        // whole point of the tier it belongs in.
        let bare_module_handle =
            receiver == root && Self::receiver_is_module_path(&format!("{root}::x"));
        if Self::receiver_is_module_path(receiver) || (bare_module_handle && !root_is_a_value_here)
        {
            // Repo-relative by construction: `crate::missing::helper()` cannot
            // name anything outside this tree, so a miss is an index gap and
            // keeps the tier that says a human should look.
            // These module roots are Rust evidence. A Python closure's
            // `self.member`, or a Rust `self.field`, is a value access. The
            // reduced receiver "self" cannot distinguish `self::item` from
            // `self.item`, so only a surviving `self::module` path proves a
            // module; keep the bare ambiguous form in the attribution gaps.
            if family == LangFamily::Rust
                && ((matches!(root, "crate" | "super")
                    || (root == "self" && Self::receiver_is_module_path(receiver)))
                    || (root != "self"
                        && self
                            .local_module_roots
                            .get(file_path)
                            .is_some_and(|roots| roots.contains(root))))
            {
                return UnresolvedClass::ModulePath;
            }
            if crate::builtins::is_reserved_module_root(family, root)
                || self
                    .external_module_roots
                    .get(file_path)
                    .is_some_and(|roots| roots.contains(root))
            {
                return UnresolvedClass::External {
                    module: root.to_string(),
                };
            }
            // The receiver is a **prelude type**, not a module and not a value:
            // `Vec::new()`, `String::from(s)`, `Default::default()`,
            // `Option::Some`. These reached `UninferredReceiver`, the tier that
            // means "the receiver is a value whose type we could not infer",
            // and `Vec` is not a value at all — the language's own standard
            // library declares it, so no indexed file can ever own the method.
            // Measured on this repository: 1,532 rows, led by `Vec` (777),
            // `String` (514) and `Default` (169).
            //
            // The same sentence the Swift rung two blocks above already makes
            // for `s.count` where `s` is a `String`, in the language whose
            // spelling for it is a path rather than a value. It carries the
            // same veto, and the veto is the point: a repository that declares
            // its own `Vec` keeps `Vec::new` in the attribution gaps, because
            // there the corpus — not the prelude — is the authority.
            //
            // Placed after the module-root rungs on purpose. A `use
            // other::Vec` made this file's `Vec` something else, and that
            // import is file-specific evidence that outranks a name table —
            // the rule the bare-name ladder states where it checks imports
            // before `is_builtin`.
            if family != LangFamily::JsTs
                && !root_is_a_value_here
                && receiver == root
                && crate::builtins::is_prelude_type(family, root)
                && !self.prelude_type_is_shadowed(family, root)
            {
                return UnresolvedClass::Builtin;
            }
        } else if family == LangFamily::Rust
            && receiver != root
            && !Self::receiver_is_module_path(receiver)
            && !root_is_a_value_here
            && !crate::builtins::is_reserved_module_root(LangFamily::Rust, root)
            && !self
                .local_module_roots
                .get(file_path)
                .is_some_and(|roots| roots.contains(root))
            && self
                .rust_cargo_external_roots
                .get(file_path)
                .is_some_and(|roots| roots.contains(root))
            && !rust_direct_extension_guard
            && !self.rust_declared_method_names.contains(callee_name)
            && self.rust_chain_is_clean_external(receiver)
        {
            return UnresolvedClass::External {
                module: root.to_string(),
            };
        }

        // X48. The receiver is rooted at a **host global object**.
        //
        // `console.log(...)`, `JSON.stringify(x)`, `process.env`,
        // `Math.floor(n)`. These reached `UninferredReceiver`, the tier that
        // means "the receiver is a value whose type we could not infer" — and
        // `console` is not a receiver whose type could not be inferred, it is
        // one whose type the runtime states. Same argument X43 made for
        // `std::fs`, in the language whose globals are objects rather than
        // modules. Measured: 126 of the 316 JS `uninferred_receiver` rows on
        // this repository, 7,408 of 58,904 across scholarlm's JS/TS.
        //
        // Three guards, and the table alone is never enough.
        //
        // The receiver must **be** the root and nothing else — the same shape
        // X43's `bare_module_handle` requires, and here it is load-bearing in a
        // way the `::` version is not. X44 reduces a receiver *structurally*,
        // so `JSON.stringify(rows)` as the receiver of `.padStart(…)` is
        // recorded as `JSON.stringify` with the parentheses gone: after that
        // reduction a call result and a property read are the same string, and
        // no test on the text can separate them. `process.env.PWD` is therefore
        // **not** claimed, and that is an abstention rather than an oversight —
        // it costs rows and invents nothing. Separating them needs the
        // extractor to keep "this was a call" in the reduced receiver, which is
        // `ExtractedCall::receiver_expr`'s shape and a change of its own.
        //
        // The enclosing scope must not bind the root, which
        // `root_is_a_value_here` already answers. And the corpus gets the last
        // word: a repository that declares its own `Date` keeps `Date.parse` in
        // the defect tier, which is the veto `is_prelude_type` opens with. The
        // file's own imports needed no test here — an import of the root
        // returned `External` several rungs above.
        // With AST-derived `ReceiverKind::PropertyPath`, multi-segment pure
        // property paths (`process.env.PWD`, `window.location`, `document.body`)
        // are proven free of intermediate calls, while `CallResult` chains
        // (`JSON.stringify(x).trim()`) stay guarded. Legacy payloads without
        // `receiver_kind` keep the conservative `receiver == root` requirement.
        //
        // The corpus veto ignores `SymbolKind::Field` and `SymbolKind::Method`
        // so object properties or class methods named `location`, `process`, or
        // `document` do not shadow the runtime global object.
        let host_global_path_ok = match receiver_kind {
            Some(devmap_extract::model::ReceiverKind::PropertyPath) => true,
            Some(_) => false,
            None => receiver == root && Self::receiver_is_property_path(receiver),
        };
        if !root_is_a_value_here && host_global_path_ok {
            if let Some(environment) = crate::builtins::host_global_object(family, root) {
                if !self.host_global_is_shadowed(family, root) {
                    return UnresolvedClass::HostGlobal {
                        environment: environment.to_string(),
                    };
                }
            }
        }

        // JS/TS literal receivers (`"x".repeat(4)`, `/foo/.test(s)`,
        // `[...items].map(f)`): classified strictly by AST receiver kind (with
        // string-literal text fallback for cached payloads predating v147),
        // never by `callee_name`.
        if family == LangFamily::JsTs && matches!(position, UsePosition::Value { .. }) {
            let is_literal = match receiver_kind {
                Some(
                    devmap_extract::model::ReceiverKind::StringLiteral
                    | devmap_extract::model::ReceiverKind::RegexLiteral
                    | devmap_extract::model::ReceiverKind::ArrayLiteral,
                ) => true,
                Some(_) => false,
                None => Self::is_jsts_string_literal_receiver(receiver),
            };
            if is_literal {
                return UnresolvedClass::Builtin;
            }
        }

        // JS/TS/Svelte/HTML DOM-typed receivers: either a direct DOM call or
        // property-chain receiver (`document.querySelector(...).click()`,
        // `btn.classList.add(...)`, `el.closest('.row').getAttribute(...)`) or
        // a local/module variable initialized from an unshadowed `document`
        // query/creation API (`const btn = document.getElementById('x'); btn.click()`).
        //
        // Disabled whenever `document` or `Document` (or the propagated DOM
        // type itself) is shadowed by a corpus declaration or file import.
        if family == LangFamily::JsTs && matches!(position, UsePosition::Value { .. }) {
            let dom_type = receiver_dom_type.or_else(|| {
                (receiver == root)
                    .then(|| receiver_binding.and_then(|b| b.dom_type))
                    .flatten()
            });
            if let Some(dom_type) = dom_type {
                let dom_name = dom_type.as_str();
                let vetoed_by_import = local_gap.is_some_and(|imports| {
                    imports.contains_key("Document") || imports.contains_key(dom_name)
                }) || external.is_some_and(|imports| {
                    imports.contains_key("Document") || imports.contains_key(dom_name)
                });
                if !vetoed_by_import
                    && !self.host_global_is_shadowed(family, "document")
                    && !self.prelude_type_is_shadowed(family, "Document")
                    && crate::builtins::is_prelude_type(family, dom_name)
                    && !self.prelude_type_is_shadowed(family, dom_name)
                {
                    return UnresolvedClass::Builtin;
                }
            }
        }

        // Rust call-result and chained receivers returning `Result`, `Option`,
        // or another `RUST_PRELUDE_TYPES` member from a resolved repo-local
        // declaration (e.g. `Store::open(&p).unwrap()`, `resolver.resolve_all(&e).unwrap()`,
        // `git_text()?.trim()`). Strictly excludes direct typed value bindings
        // (`receiver == root && root_is_a_value_here`, handled separately) and
        // never classifies unverified `std::`/`core::`/`alloc::` chains.
        if family == LangFamily::Rust && !(receiver == root && root_is_a_value_here) {
            let scope = (!enclosing_symbol.is_empty() && enclosing_symbol != file_path)
                .then_some(enclosing_symbol);
            if let Some(prelude_ty) =
                self.rust_call_or_chain_prelude_type(file_path, scope, receiver, receiver_binding)
            {
                if !self.rust_prelude_type_is_shadowed(&prelude_ty) {
                    return UnresolvedClass::Builtin;
                }
            }
        }

        // Rust string and numeric literal receivers (`"abc".to_string()`,
        // `r#"raw"#.trim()`, `b"bytes".len()`, `42u32.checked_add(1)`,
        // `3.14f64.abs()`): repo-local extension traits and blanket impls
        // already ran in rung 1a, so an unresolved call on a literal is a
        // builtin primitive method, not an uninferred receiver.
        if family == LangFamily::Rust && Self::is_rust_literal_receiver(receiver) {
            return UnresolvedClass::Builtin;
        }

        // No symbol of this family carries the member's name, so there is no
        // owner for type inference to find: every edge ends at an indexed
        // symbol, and none could end here. The evidence `bare_name_miss`
        // stands on, asked of a receiver. Measured at generation 4144: 827 of
        // the 837 JavaScript `uninferred_receiver` rows (`push`, `includes`,
        // `length`) named a member no JavaScript or TypeScript file declares.
        // A namesake in another family is no candidate — `family.admits` is
        // the same scoping the binding rungs use.
        if !self.family_declares(family, callee_name) {
            return UnresolvedClass::NoNamesake;
        }

        // A receiver we could not type. Not a defect — naming its owner needs
        // real type inference — but distinct from a bare-name failure, and by
        // far the larger group.
        UnresolvedClass::UninferredReceiver
    }

    /// Whether a Rust receiver expression is a string or numeric literal
    /// (e.g. `"abc"`, `r#"raw"#`, `b"bytes"`, `42u32`, `3.14f64`, `0xff_usize`).
    ///
    /// Rejects chained expressions (`"abc".trim`), ranges (`0..10`), and
    /// arithmetic (`1 + 2`) so only direct literal receivers classify as
    /// `UnresolvedClass::Builtin`.
    pub(super) fn is_rust_literal_receiver(receiver: &str) -> bool {
        let text = receiver.trim();
        if text.is_empty() {
            return false;
        }
        // String / byte-string / c-string literals (normal and raw, including
        // long literals truncated with `...` or `…` by `bound_receiver_text`).
        let truncated = text.ends_with("...") || text.ends_with('…');
        if (text.starts_with('"') || text.starts_with("b\"") || text.starts_with("c\""))
            && (text.ends_with('"') || truncated)
        {
            return true;
        }
        if (text.starts_with("r\"") || text.starts_with("br\"") || text.starts_with("cr\""))
            && (text.ends_with('"') || truncated)
        {
            return true;
        }
        if (text.starts_with("r#") || text.starts_with("br#") || text.starts_with("cr#"))
            && (text.ends_with('#') || truncated)
        {
            return true;
        }
        // Numeric literals: must start with an ASCII digit and contain only
        // valid Rust integer/float literal characters plus optional suffix.
        if !text.starts_with(|ch: char| ch.is_ascii_digit()) || text.contains("..") {
            return false;
        }
        const SUFFIXES: &[&str] = &[
            "isize", "usize", "i128", "u128", "i64", "u64", "i32", "u32", "i16", "u16", "i8", "u8",
            "f64", "f32",
        ];
        let core = SUFFIXES
            .iter()
            .find_map(|suffix| text.strip_suffix(suffix))
            .unwrap_or(text);
        if core.is_empty() {
            return false;
        }
        if let Some(hex) = core.strip_prefix("0x").or_else(|| core.strip_prefix("0X")) {
            return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit() || b == b'_');
        }
        if let Some(oct) = core.strip_prefix("0o").or_else(|| core.strip_prefix("0O")) {
            return !oct.is_empty() && oct.bytes().all(|b| (b'0'..=b'7').contains(&b) || b == b'_');
        }
        if let Some(bin) = core.strip_prefix("0b").or_else(|| core.strip_prefix("0B")) {
            return !bin.is_empty() && bin.bytes().all(|b| matches!(b, b'0' | b'1' | b'_'));
        }
        let mut dots = 0usize;
        for b in core.bytes() {
            if b == b'.' {
                dots += 1;
                if dots > 1 {
                    return false;
                }
            } else if !(b.is_ascii_digit() || matches!(b, b'_' | b'e' | b'E' | b'+' | b'-')) {
                return false;
            }
        }
        true
    }

    /// Whether a receiver expression is a dotted run of plain identifiers.
    ///
    /// The `.` twin of [`Self::receiver_is_module_path`], and it exists for the
    /// same reason: `process` and `process.env` are the objects themselves,
    /// while `JSON.stringify(x)` as the receiver of `.length` is an
    /// *expression* that merely starts at one. A segment carrying parentheses,
    /// brackets, quotes or whitespace disqualifies the whole receiver, so the
    /// chained case keeps the tier it belongs in.
    pub(super) fn receiver_is_property_path(receiver: &str) -> bool {
        !receiver.is_empty()
            && receiver.split('.').all(|segment| {
                let ident = segment.strip_prefix('$').unwrap_or(segment);
                !ident.is_empty()
                    && ident
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '_')
            })
    }

    /// Whether `receiver` is a single JS/TS string literal (`"..."`, `'...'`,
    /// or `` `...` ``), including long single literals truncated with `\u{2026}`
    /// by `bound_receiver_text`.
    ///
    /// Rejects compound expressions that merely start with a string literal
    /// (such as `"x".repeat` or `"a" === "b"`) by requiring the matching
    /// unescaped closing delimiter to appear at the very end of `receiver`.
    fn is_jsts_string_literal_receiver(receiver: &str) -> bool {
        let mut chars = receiver.chars().peekable();
        let Some(open) = chars.next() else {
            return false;
        };
        match open {
            '"' | '\'' => {
                let mut escaped = false;
                let mut saw_body = false;
                let mut last_char = None;
                while let Some(ch) = chars.next() {
                    last_char = Some(ch);
                    if escaped {
                        escaped = false;
                        saw_body = true;
                        continue;
                    }
                    if ch == '\\' {
                        escaped = true;
                        saw_body = true;
                        continue;
                    }
                    if ch == open {
                        return chars.peek().is_none();
                    }
                    saw_body = true;
                }
                saw_body && last_char == Some('\u{2026}')
            }
            '`' => {
                let mut escaped = false;
                let mut interp_depth: usize = 0;
                let mut inner_quote: Option<char> = None;
                let mut saw_body = false;
                let mut last_char = None;
                while let Some(ch) = chars.next() {
                    last_char = Some(ch);
                    if interp_depth == 0 {
                        if escaped {
                            escaped = false;
                            saw_body = true;
                            continue;
                        }
                        if ch == '\\' {
                            escaped = true;
                            saw_body = true;
                            continue;
                        }
                        if ch == '$' && chars.peek() == Some(&'{') {
                            let _ = chars.next();
                            interp_depth = 1;
                            saw_body = true;
                            continue;
                        }
                        if ch == '`' {
                            return chars.peek().is_none();
                        }
                        saw_body = true;
                    } else if let Some(q) = inner_quote {
                        if escaped {
                            escaped = false;
                        } else if ch == '\\' {
                            escaped = true;
                        } else if ch == q {
                            inner_quote = None;
                        }
                        saw_body = true;
                    } else {
                        match ch {
                            '\'' | '"' => inner_quote = Some(ch),
                            '{' => interp_depth += 1,
                            '}' => interp_depth -= 1,
                            _ => {}
                        }
                        saw_body = true;
                    }
                }
                saw_body && last_char == Some('\u{2026}')
            }
            _ => false,
        }
    }

    /// Whether a Rust chained receiver expression is a clean chain rooted at a
    /// crate/module/type path (e.g. `tempfile.tempdir`,
    /// `rusqlite::Connection.open?`, `tempfile.tempdir.unwrap.path`), without
    /// unreduced syntax (closures, blocks, parentheses) or callback combinators
    /// that can introduce an arbitrary repo-local type mid-chain.
    fn rust_chain_is_clean_external(&self, receiver: &str) -> bool {
        let mut segments = receiver.split('.');
        let Some(first) = segments.next() else {
            return false;
        };
        let first_base = first.strip_suffix('?').unwrap_or(first);
        let first_clean = Self::receiver_is_module_path(first_base)
            || Self::receiver_is_module_path(&format!("{first_base}::x"));
        if !first_clean {
            return false;
        }
        let mut saw_chain_step = false;
        for seg in segments {
            saw_chain_step = true;
            let step = seg.strip_suffix('?').unwrap_or(seg);
            if step.is_empty()
                || !step
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_')
            {
                return false;
            }
            if matches!(
                step,
                "map"
                    | "and_then"
                    | "flat_map"
                    | "filter_map"
                    | "map_or"
                    | "map_or_else"
                    | "fold"
                    | "try_fold"
                    | "try_for_each"
                    | "unwrap_or_else"
                    | "or_else"
                    | "ok_or_else"
            ) {
                return false;
            }
            if step.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && self.rust_corpus_declares_type(step)
            {
                return false;
            }
        }
        saw_chain_step
    }

    /// Whether a receiver expression is a module **path** rather than a value.
    ///
    /// Syntactic on purpose. A binding cannot contain `::` in any language this
    /// resolver types receivers for, so a `::`-joined run of plain identifiers
    /// is a path and nothing else. Requiring *every* segment to be an
    /// identifier is what excludes a chained call whose text happens to contain
    /// a path — `std::fs::write("out.txt", body)` as the receiver of `unwrap()`
    /// — from being read as one.
    pub(super) fn receiver_is_module_path(receiver: &str) -> bool {
        let rest = receiver.strip_prefix("::").unwrap_or(receiver);
        receiver.contains("::")
            && !rest.is_empty()
            && rest.split("::").all(|segment| {
                !segment.is_empty()
                    && segment
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '_')
            })
    }

    /// Whether an import specifier names something inside this repository *by
    /// construction*, whatever the corpus contains.
    ///
    /// A relative specifier is resolved against the importing file's own
    /// directory, so it cannot reach outside the tree. `crate::` and `self::`
    /// are the Rust spellings of the same fact. Everything else — `requests`,
    /// `react`, `example.com/m/pkg` — may or may not be external, and only a
    /// failed lookup plus a non-relative specifier is evidence that it is.
    pub(super) fn specifier_is_repo_relative(specifier: &str) -> bool {
        let specifier = specifier.trim_matches(|c| c == '\'' || c == '"');
        specifier.starts_with('.')
            || matches!(specifier, "self" | "super" | "crate")
            || specifier.starts_with("self::")
            || specifier.starts_with("super::")
            || specifier.starts_with("crate::")
    }

    /// Return the module path that should be resolved for one imported name.
    /// Python's `from . import module` names the child module in the import
    /// list, while named imports in the other supported languages keep the
    /// module specifier unchanged.
    pub(super) fn import_spec_for_name(module_specifier: &str, imported_name: &str) -> String {
        if !imported_name.is_empty()
            && imported_name != "*"
            && module_specifier.chars().all(|character| character == '.')
        {
            Self::python_submodule_spec(module_specifier, imported_name)
        } else {
            module_specifier.to_string()
        }
    }

    /// Record `name` as the crate rooted at `root`, abstaining when another
    /// root already claims it.
    ///
    /// A crate with both a `lib.rs` and a `main.rs` is one crate with one root,
    /// not two claimants. Two *directories* of the same name are the ambiguity
    /// this abstains on.
    pub(super) fn claim_rust_crate_name(
        rust_crate_roots: &mut BTreeMap<String, Option<String>>,
        name: String,
        root: String,
    ) {
        match rust_crate_roots.entry(name) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(Some(root));
            }
            std::collections::btree_map::Entry::Occupied(mut held) => {
                if held.get().as_deref() != Some(root.as_str()) {
                    held.insert(None);
                }
            }
        }
    }
}
