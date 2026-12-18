//! The Java route verdict: what the ladder asks for a bare Java name instead of
//! the global-namesake rung (`docs/devmap/design/cstyle-import-using-lookup-rules.md`,
//! J-R1..J-R5, J-T1, and §10.2–§10.3; Fable ruling Q1).

use super::names::JavaRoute;
use super::*;

/// Why an abstention could not be a binding. Spelled into the ledger reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Why {
    /// A supertype in the enclosing chain is outside the index (or unresolved):
    /// it may declare the name.
    ExternalSupertype,
    /// A static on-demand import names a class the index does not hold.
    UnindexedStaticImport,
    /// Something the extractor does not emit may supply it (a field, a member
    /// of a local class).
    UnseenMember,
}

impl Why {
    fn text(self) -> &'static str {
        match self {
            Why::ExternalSupertype => {
                "an enclosing class has a supertype outside the index, which may declare it"
            }
            Why::UnindexedStaticImport => {
                "a static on-demand import names a class outside the index, which may declare it"
            }
            Why::UnseenMember => {
                "a member the extractor does not emit (an outer-class member seen from a nested class, a field) may be meant"
            }
        }
    }
}

fn abstain(reason: String) -> Resolution {
    Resolution::Unresolved { reason }
}

impl Resolver {
    /// Resolve a Java `super.m()`, `super::m`, or qualified `Interface.super.m()`
    /// call via package-aware `jvm_heritage` lookup.
    ///
    /// Returns `None` on abstention so `resolve_all.rs`'s fail-closed super guard
    /// records `superclass dispatch requires a proven base declaration` with zero
    /// self-edges.
    pub(super) fn java_super_call_resolution(
        &self,
        ext: &Extraction,
        call: &ExtractedCall,
    ) -> Option<Resolution> {
        let qualifier = call
            .receiver_chain
            .as_ref()
            .filter(|chain| {
                chain.kind == devmap_extract::model::ReceiverChainKind::TypeQualifier
                    && !chain.segments.is_empty()
            })
            .map(|chain| chain.segments.join("."));
        let site = NameSite {
            file: ext.file_path.as_str(),
            language: "java",
            enclosing: call.caller_symbol.as_deref(),
            byte_offset: call.span.start_byte,
            call: true,
        };
        let id = self.java_super_method_target(&site, &call.callee_name, qualifier.as_deref())?;
        let row = self.jvm_decl(&id)?;
        let receiver_type = row
            .container_segments()
            .last()
            .map_or_else(String::new, |segment| (*segment).to_string());
        Some(Resolution::ReceiverType {
            target_symbol: row.symbol.clone(),
            target_file: id.file.to_string(),
            receiver_type,
        })
    }

    /// The resolution of a bare Java call (`receiver_expr` is `None`) that no earlier
    /// rung bound. Always `Some`: the global-namesake rung is never asked.
    pub(super) fn java_bare_call_resolution(
        &self,
        ext: &Extraction,
        call: &ExtractedCall,
    ) -> Resolution {
        deps::record_bucket(deps::whole_bucket_id(deps::TableId::JvmTables));
        let file = ext.file_path.as_str();
        let name = call.callee_name.as_str();
        let site = NameSite {
            file,
            language: "java",
            enclosing: call.caller_symbol.as_deref(),
            byte_offset: call.span.start_byte,
            call: true,
        };

        // Constructor call (`new T(..)`): strictly read the constructed type
        // from the `type` node span before `(` (FIX #4), never from arguments
        // such as `new Box((a.Box) o)` or `new Box(new a.Box())`.
        if let Some(type_span) = self.java_ctor_type_span(file, &call.span) {
            if self.is_pre_qualifier_adjacent(file, &type_span) {
                return abstain(format!(
                    "java: qualified type in pre-TypeQualifier extraction ({name:?})"
                ));
            }
            let spelling = self.java_written_spelling(file, &type_span, name);
            return self.java_type_resolution(file, &site, spelling, "constructor call");
        }
        // Fallback for pre-`JavaFacts` old payloads without `constructor_type_spans`:
        // take only the earliest matching `Type` reference inside `call.span`
        // (the constructed type before any argument list).
        if !self.file_has_java_facts(file) {
            if let Some(first_type_ref) = ext
                .references
                .iter()
                .filter(|reference| {
                    reference.kind == ReferenceKind::Type
                        && reference.name == name
                        && call.span.start_byte <= reference.span.start_byte
                        && reference.span.end_byte <= call.span.end_byte
                })
                .min_by_key(|reference| reference.span.start_byte)
            {
                if self.is_pre_qualifier_adjacent(file, &first_type_ref.span) {
                    return abstain(format!(
                        "java: qualified type in pre-TypeQualifier extraction ({name:?})"
                    ));
                }
                let spelling = self.java_written_spelling(file, &first_type_ref.span, name);
                return self.java_type_resolution(file, &site, spelling, "constructor call");
            }
        }

        if self
            .jvm_imports
            .get(file)
            .is_some_and(|imports| imports.unreadable_static)
        {
            return abstain(format!(
                "java: {file} has an import static that carries no member (an extraction from before extract-v98 M1), so what {name:?} may be imported as is unknown"
            ));
        }
        let verdict = self.resolve_name(&site, name, Namespace::Method);
        match verdict {
            NameVerdict::Decl(id) => self.java_bind_method(ext, &site, name, &[id]),
            NameVerdict::Overloads(ids) => {
                if ids.len() == 1 {
                    self.java_bind_method(ext, &site, name, &ids)
                } else {
                    abstain(format!(
                        "java: method {name:?} is declared by {} classes that this file's static imports or supertypes name, and the call records no arity",
                        ids.len()
                    ))
                }
            }
            NameVerdict::Ambiguous(ids) => abstain(format!(
                "java: method {name:?} is declared by {} classes that this file's static imports or supertypes name (two sources tie)",
                ids.len()
            )),
            NameVerdict::External(path) => abstain(format!(
                "java: static import {path} names a declaration outside the index"
            )),
            NameVerdict::MaybeExternal => abstain(format!(
                "java: {name:?} is not bound: {}",
                self.java_why(&site, name).text()
            )),
            NameVerdict::Unbound => abstain(format!(
                "java: no route names method {name:?} (no enclosing-class member, no static import)"
            )),
            NameVerdict::Local | NameVerdict::Unmodelled => abstain(format!(
                "java: {file} has no declaration facts, so a route for {name:?} cannot be read"
            )),
        }
    }

    /// Look up the constructed `type` span for a Java `object_creation_expression`
    /// recorded in `JavaFacts::constructor_type_spans`.
    fn java_ctor_type_span(&self, file: &str, call_span: &Span) -> Option<Span> {
        let spans = self.jvm_ctor_type_spans.get(file)?;
        let idx = spans.partition_point(|entry| {
            (entry.call_start, entry.call_end) < (call_span.start_byte, call_span.end_byte)
        });
        spans
            .get(idx)
            .filter(|entry| {
                entry.call_start == call_span.start_byte && entry.call_end == call_span.end_byte
            })
            .map(|entry| Span {
                start_byte: entry.type_start,
                end_byte: entry.type_end,
            })
    }

    /// The resolution of a Java `Type`, `Heritage`, `HeritageInterface`,
    /// `Constructor`, or `TypeQualifier` reference.
    pub(super) fn java_type_reference_resolution(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
    ) -> Option<Resolution> {
        if !matches!(
            reference.kind,
            ReferenceKind::Type
                | ReferenceKind::Heritage
                | ReferenceKind::HeritageInterface
                | ReferenceKind::Constructor
                | ReferenceKind::TypeQualifier
        ) {
            return None;
        }
        let file = ext.file_path.as_str();
        let name = reference.name.as_str();
        // BLOCK #1 & #2: fail closed on pre-`TypeQualifier` payloads whenever
        // a plain `Type` leaf sits immediately after another plain `Type` leaf
        // (`p.Base` / `a.Repo`) inside this reference's span.
        if self.is_pre_qualifier_adjacent(file, &reference.span) {
            return Some(abstain(format!(
                "java: qualified type in pre-TypeQualifier extraction ({name:?})"
            )));
        }
        let site = NameSite {
            file,
            language: "java",
            enclosing: reference.enclosing_symbol.as_deref(),
            byte_offset: reference.span.start_byte,
            call: false,
        };
        let spelling = self.java_written_spelling(file, &reference.span, name);
        Some(self.java_type_resolution(file, &site, spelling, "type reference"))
    }

    /// Resolve a bare Java `ReferenceKind::Name` used as a static receiver
    /// (`Tag.SelfClose`, `Tag.of(...)`) in the Type namespace (§10.3). Returns
    /// `Some(resolution)` only when it binds an in-repo type; otherwise `None`
    /// so ordinary field/value reads stay silent.
    pub(super) fn java_static_receiver_resolution(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
    ) -> Option<Resolution> {
        let file = ext.file_path.as_str();
        let name = reference.name.as_str();
        if let Some(scope) = reference.enclosing_symbol.as_deref() {
            if self.scope_declares_local(file, scope, name) {
                return None;
            }
        }
        // Only bare identifiers actually appearing as the `object` receiver of
        // a Java `field_access` or `method_invocation` (`Tag.SelfClose`, `Tag.of(...)`).
        let is_receiver = self
            .jvm_static_receiver_sites
            .get(file)
            .is_some_and(|sites| sites.binary_search(&reference.span.start_byte).is_ok());
        if !is_receiver {
            return None;
        }
        let site = NameSite {
            file,
            language: "java",
            enclosing: reference.enclosing_symbol.as_deref(),
            byte_offset: reference.span.start_byte,
            call: false,
        };
        let resolution = self.java_type_resolution(file, &site, name, "static receiver");
        resolution.target().is_some().then_some(resolution)
    }

    /// Whether an unbound Java `ReferenceKind::TypeQualifier` is a proven
    /// package-prefix segment (`com`, `java`, `util`, `p` of `p.Base`) rather
    /// than a class qualifier (`Map` of `Map.Entry` under `import java.util.Map;`,
    /// `Thread` of `Thread.State`).
    ///
    /// Only proven package-prefix segments are suppressed from the unresolved
    /// ledger (§10.2 rule 2, BLOCK #3).
    pub(super) fn java_type_qualifier_is_package_segment(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
    ) -> bool {
        let file = ext.file_path.as_str();
        let spelling = self.java_written_spelling(file, &reference.span, &reference.name);
        let head = spelling.split('.').next().unwrap_or(spelling);
        let site = NameSite {
            file,
            language: "java",
            enclosing: reference.enclosing_symbol.as_deref(),
            byte_offset: reference.span.start_byte,
            call: false,
        };
        !self.java_head_is_type_name(&site, head)
    }

    /// The spelling the author wrote for the type `name` inside `region`: its
    /// qualifier included (`p.Base`, `AAClass.BBClass`, `Range.Spans`) when it
    /// was written with one, else `name`.
    fn java_written_spelling<'a>(&'a self, file: &str, region: &Span, name: &'a str) -> &'a str {
        self.jvm_qualified_types
            .get(file)
            .and_then(|qualified| jvm_tables::written_spelling(qualified, region, name))
            .unwrap_or(name)
    }

    fn java_type_resolution(
        &self,
        file: &str,
        site: &NameSite<'_>,
        name: &str,
        what: &str,
    ) -> Resolution {
        // Scoped Java type parameter shadows same-package types, single-type
        // imports, and `java.lang` (FIX #2, FIX #3, Lane NIT 1, JLS 6.4.1).
        if !name.contains('.') && self.java_in_scope_type_parameter(file, site.byte_offset, name) {
            if crate::builtins::is_java_lang_type(name) {
                return abstain(format!(
                    "java: in-scope type parameter {name:?} shadows java.lang.{name}"
                ));
            }
            return abstain(format!(
                "java: in-scope type parameter {name:?} shadows type lookup"
            ));
        }
        match self.resolve_name(site, name, Namespace::Type) {
            NameVerdict::Decl(id) => {
                let Some(row) = self.jvm_decl(&id) else {
                    return abstain(format!("java: {what} {name:?} names no declaration row"));
                };
                let target_file = id.file.to_string();
                let target_symbol = row.symbol.clone();
                if target_file == file {
                    return Resolution::SameFile {
                        target_symbol,
                        target_file,
                    };
                }
                if name.contains('.') {
                    return Resolution::ImportScoped {
                        target_symbol,
                        target_file,
                        imported_from: name.to_string(),
                    };
                }
                match self.java_route_of(site, name, Namespace::Type, row) {
                    JavaRoute::Import(imported_from) => Resolution::ImportScoped {
                        target_symbol,
                        target_file,
                        imported_from,
                    },
                    JavaRoute::EnclosingChain => Resolution::ReceiverType {
                        target_symbol,
                        target_file,
                        receiver_type: row
                            .container_segments()
                            .last()
                            .map_or_else(String::new, |segment| (*segment).to_string()),
                    },
                    JavaRoute::SamePackage => Resolution::SamePackage {
                        target_symbol,
                        target_file,
                        package_name: row.package.as_str().to_string(),
                    },
                }
            }
            NameVerdict::Overloads(ids) | NameVerdict::Ambiguous(ids) => abstain(format!(
                "java: {what} {name:?} names {} types that tie at one rank (two packages or imports declare it)",
                ids.len()
            )),
            // Split the `java.lang` refusal reasons cleanly (Lane NIT 1):
            // - on pre-`JavaFacts` payloads declaring a type-parameter list,
            //   keep the file-wide type-parameter caution;
            // - when another package in the repo declares a namesake, say so
            //   truthfully (never claiming a type-parameter list!).
            NameVerdict::External(path) if path.starts_with("java.lang.") => {
                if !self.file_has_java_facts(file) && self.file_declares_type_parameters(file) {
                    abstain(format!(
                        "java: {what} {name:?} is possibly a type parameter (this file declares a type-parameter list), so it may not be {path}"
                    ))
                } else if self.jvm_source_declares(name) {
                    abstain(format!(
                        "java: {what} {name:?} names {path}, a java.lang type with an in-repo namesake in another package"
                    ))
                } else {
                    abstain(format!(
                        "java: {what} {name:?} names {path}, a type outside the index"
                    ))
                }
            }
            NameVerdict::External(path) => abstain(format!(
                "java: {what} {name:?} names {path}, a type outside the index"
            )),
            NameVerdict::MaybeExternal => {
                if self.java_chain_has_unresolved_supertype_for_types(site) {
                    abstain(format!(
                        "java: external supertype may declare member type {name:?}"
                    ))
                } else {
                    abstain(format!(
                        "java: {what} {name:?} may name a type of a type-on-demand import or supertype outside the index"
                    ))
                }
            }
            NameVerdict::Unbound => abstain(format!(
                "java: no route names type {name:?} (no import, same-package type, enclosing type or java.lang name)"
            )),
            NameVerdict::Local if !name.contains('.') => match self.java_local_type(site, name) {
                Some(symbol) => Resolution::SameFile {
                    target_symbol: symbol.to_string(),
                    target_file: file.to_string(),
                },
                None => abstain(format!(
                    "java: type {name:?} is a local of the enclosing scope, not a declaration"
                )),
            },
            NameVerdict::Local | NameVerdict::Unmodelled => abstain(format!(
                "java: {file} has no declaration facts, so a route for type {name:?} cannot be read"
            )),
        }
    }

    fn java_bind_method(
        &self,
        ext: &Extraction,
        site: &NameSite<'_>,
        name: &str,
        ids: &[DeclId],
    ) -> Resolution {
        let file = ext.file_path.as_str();
        let [id] = ids else {
            return abstain(format!("java: method {name:?} has no single declaration"));
        };
        let Some(row) = self.jvm_decl(id) else {
            return abstain(format!("java: method {name:?} names no declaration row"));
        };
        let target_file = id.file.to_string();
        let target_symbol = row.symbol.clone();
        if target_file == file {
            return Resolution::SameFile {
                target_symbol,
                target_file,
            };
        }
        match self.java_route_of(site, name, Namespace::Method, row) {
            JavaRoute::Import(imported_from) => Resolution::ImportScoped {
                target_symbol,
                target_file,
                imported_from,
            },
            JavaRoute::EnclosingChain | JavaRoute::SamePackage => {
                let receiver_type = row
                    .container_segments()
                    .last()
                    .map_or_else(String::new, |segment| (*segment).to_string());
                Resolution::ReceiverType {
                    target_symbol,
                    target_file,
                    receiver_type,
                }
            }
        }
    }

    fn java_why(&self, site: &NameSite<'_>, name: &str) -> Why {
        let _ = name;
        if self.jvm_imports.get(site.file).is_some_and(|imports| {
            imports.stars.iter().any(|star| {
                star.is_static
                    && self
                        .jvm_decls(&star.source)
                        .iter()
                        .all(|row| !is_type_row(row))
            })
        }) {
            return Why::UnindexedStaticImport;
        }
        if self.java_chain_has_unresolved_supertype(site) {
            return Why::ExternalSupertype;
        }
        Why::UnseenMember
    }
}

fn is_type_row(row: &JvmDecl) -> bool {
    matches!(
        row.kind,
        SymbolKind::Class
            | SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Interface
            | SymbolKind::Trait
    )
}
