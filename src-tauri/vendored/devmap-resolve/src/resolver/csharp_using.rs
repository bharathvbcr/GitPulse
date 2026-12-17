//! C# `using` directives (`using Ns;`, `using Alias = Target;`,
//! `using static Type;`, `global using ...;`) and enclosing-namespace lookup
//! (`ft-b9d21ab4` C# slice).
//!
//! Strictly scoped to [`LangFamily::CSharp`] with zero impact on C/C++, Java,
//! or Kotlin. Implements the rules documented in
//! `docs/devmap/design/cstyle-import-using-lookup-rules.md` §11.3:
//!
//! - **External `using static Ext.Util;`**: blocks `UniqueGlobal 0.9` binding
//!   to an unrelated in-repo namesake, recording `UnresolvedClass::External`
//!   with an exact ledger reason naming the external static target.
//! - **In-repo `using static MyNs.Util;`**: resolves bare static calls to
//!   `MyNs.Util.<fn>` via `Resolution::ImportScoped`, abstaining honestly when
//!   two in-scope `using static` types both supply the member.
//! - **In-repo `using MyNs;` + enclosing namespace preference**: resolves
//!   types, heritage, constructors, and `Type.Member()` calls in C# scope order
//!   (enclosing namespace chain innermost-outward, then active `using Ns;`
//!   directives), disambiguating same-named types across namespaces.
//! - **`using Alias = MyNs.Target;`**: resolves `Alias.<member>()`,
//!   `new Alias()`, and `Alias` type references (and blocks `UniqueGlobal 0.9`
//!   when the alias target is external).
//! - **`global using` and pre-extraction payloads (`!ext.csharp_using_extracted`)**:
//!   fail closed cleanly to `Unmodelled` (`Resolution::Unresolved` with exact
//!   ledger reason) rather than fabricating `UniqueGlobal 0.9`.

use super::*;
use devmap_extract::model::CSharpUsingKind;

type CSharpTarget = (String, String, SymbolKind);

/// Corpus-wide C# namespace, type, and member index built during
/// [`Resolver::index_extractions`].
#[derive(Default)]
pub(super) struct CSharpIndex {
    /// Every dotted namespace path declared in any indexed C# file (plus all
    /// dotted prefixes: `"A.B"` inserts `"A"` and `"A.B"`).
    known_namespaces: BTreeSet<String>,
    /// `(namespace_path, bare_type_name)` -> `(file, qualified_name, kind)`.
    /// `namespace_path` is `""` for global-namespace types.
    ns_types: BTreeMap<(String, String), Vec<CSharpTarget>>,
    /// Full dotted type FQN (`"MyNs.Util"`, `"MyNs.Outer.Inner"`, `"GlobalType"`)
    /// -> `(file, qualified_name, kind)`.
    type_by_fqn: BTreeMap<String, Vec<CSharpTarget>>,
    /// `(type_fqn, member_name)` -> `(file, qualified_name, kind)` for methods,
    /// functions, fields, and constants declared directly inside that type.
    type_members: BTreeMap<(String, String), Vec<CSharpTarget>>,
    /// True when any indexed C# file contains a `global using ...;` directive.
    corpus_has_global_using: bool,
}

impl CSharpIndex {
    pub(super) fn clear(&mut self) {
        self.known_namespaces.clear();
        self.ns_types.clear();
        self.type_by_fqn.clear();
        self.type_members.clear();
        self.corpus_has_global_using = false;
    }
}

/// Verdict of C# bare-call lookup (`f()`, `new T()`, `new Alias()`).
pub(super) enum CSharpBareVerdict {
    /// Unambiguously bound via `using static`, `using Alias = ...`,
    /// `using Ns;`, or enclosing namespace.
    Bind(Resolution),
    /// Blocked by an external `using static` or external alias target; must
    /// never fall through to `UniqueGlobal 0.9`.
    External { module: String, reason: String },
    /// Ambiguous across multiple in-scope `using static` or `using` targets;
    /// must never fall through to `UniqueGlobal 0.9`.
    Ambiguous {
        class: UnresolvedClass,
        reason: String,
    },
    /// Pre-extraction payload (`!ext.csharp_using_extracted`) or `global using`
    /// active; fails closed cleanly rather than fabricating `UniqueGlobal 0.9`.
    Unmodelled { reason: String },
    /// No C# `using`/namespace evidence applies; let the existing ladder run.
    PassThrough,
}

/// Verdict of C# qualified-call lookup (`Alias.M()`, `MyNs.Target.M()`,
/// `Target.M()`, `new MyNs.Target()`, `new NsAlias.Target()`).
pub(super) enum CSharpQualifiedVerdict {
    Bind(Resolution),
    External { module: String, reason: String },
    Ambiguous { reason: String },
    Unresolved { reason: String },
    Unmodelled { reason: String },
    Unmatched,
}

/// Verdict of C# `Type` / `Heritage` / `Constructor` reference lookup.
pub(super) enum CSharpTypeRefVerdict {
    Bind(Resolution),
    External { module: String, reason: String },
    Ambiguous { reason: String },
    Unmodelled { reason: String },
    PassThrough,
}

#[derive(Debug, Clone)]
enum TypeLookup {
    Bound { fqn: String, resolution: Resolution },
    External { module: String, reason: String },
    Ambiguous { reason: String },
    GlobalUsingUnmodelled { reason: String },
    NotFound,
}

fn is_csharp_type_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Class | SymbolKind::Struct | SymbolKind::Enum | SymbolKind::Interface
    )
}

fn is_csharp_member_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Method | SymbolKind::Function | SymbolKind::Field | SymbolKind::Variable
    )
}

fn enclosing_ns_chain(ext: &Extraction, byte: usize) -> Vec<String> {
    let mut chain = Vec::new();
    if let Some(scope) = ext.csharp_namespace_at(byte) {
        let mut cur = scope.path.as_str();
        while !cur.is_empty() {
            chain.push(cur.to_string());
            match cur.rsplit_once('.') {
                Some((prefix, _)) => cur = prefix,
                None => break,
            }
        }
    }
    chain.push(String::new());
    chain
}

fn active_non_global_usings_at(
    ext: &Extraction,
    byte: usize,
) -> Vec<&devmap_extract::model::CSharpUsingFact> {
    let mut active: Vec<&devmap_extract::model::CSharpUsingFact> = ext
        .csharp_usings
        .iter()
        .filter(|u| {
            !u.is_global && u.scope_span.start_byte <= byte && byte <= u.scope_span.end_byte
        })
        .collect();
    // Innermost scope first; deterministic tie-break by target/alias.
    active.sort_by_key(|u| {
        (
            u.scope_span
                .end_byte
                .saturating_sub(u.scope_span.start_byte),
            u.scope_span.start_byte,
            u.target.as_str(),
            u.alias.as_deref().unwrap_or(""),
        )
    });
    active
}

impl Resolver {
    /// Populate [`Resolver::csharp_index`] from all indexed C# extractions.
    pub(super) fn index_csharp_extractions(&mut self, extractions: &[Extraction]) {
        self.csharp_index.clear();
        for ext in extractions {
            if LangFamily::from_lang(&ext.language) != LangFamily::CSharp {
                continue;
            }
            if ext.csharp_usings.iter().any(|u| u.is_global) {
                self.csharp_index.corpus_has_global_using = true;
            }
            for scope in &ext.csharp_namespace_scopes {
                let mut cur = scope.path.as_str();
                while !cur.is_empty() {
                    self.csharp_index.known_namespaces.insert(cur.to_string());
                    match cur.rsplit_once('.') {
                        Some((prefix, _)) => cur = prefix,
                        None => break,
                    }
                }
            }

            // Collect all type declarations in this file with their byte spans
            // so we can determine nested type chains (`Outer.Inner`) and exact
            // member ownership regardless of how `parent_symbol` is formatted.
            let type_syms: Vec<(usize, usize, &str, &str, SymbolKind)> = ext
                .symbols
                .iter()
                .filter(|sym| is_csharp_type_kind(sym.kind))
                .map(|sym| {
                    (
                        sym.span.start_byte,
                        sym.span.end_byte,
                        sym.name.as_str(),
                        sym.qualified_name.as_str(),
                        sym.kind,
                    )
                })
                .collect();

            // Compute each type's full dotted FQN (enclosing namespace + nested
            // type chain).
            let mut type_fqns: Vec<(usize, usize, String, String, SymbolKind)> =
                Vec::with_capacity(type_syms.len());
            for &(start, end, name, qname, kind) in &type_syms {
                let ns = ext
                    .csharp_namespace_at(start)
                    .map(|s| s.path.as_str())
                    .unwrap_or("");
                let mut enclosing_types: Vec<(usize, &str)> = type_syms
                    .iter()
                    .filter(|&&(o_start, o_end, _, o_qname, _)| {
                        o_qname != qname
                            && o_start <= start
                            && end <= o_end
                            && (o_start, o_end) != (start, end)
                    })
                    .map(|&(o_start, o_end, o_name, _, _)| (o_end - o_start, o_name))
                    .collect();
                // Outermost enclosing type first.
                enclosing_types.sort_by_key(|a| std::cmp::Reverse(a.0));
                let mut type_parts: Vec<&str> =
                    enclosing_types.into_iter().map(|(_, n)| n).collect();
                type_parts.push(name);
                let type_chain = type_parts.join(".");
                let fqn = if ns.is_empty() {
                    type_chain.clone()
                } else {
                    format!("{ns}.{type_chain}")
                };

                // Top-level types in a namespace are indexed under `(ns, name)`.
                if !type_chain.contains('.') {
                    let entry = self
                        .csharp_index
                        .ns_types
                        .entry((ns.to_string(), name.to_string()))
                        .or_default();
                    let candidate = (ext.file_path.clone(), qname.to_string(), kind);
                    if !entry.contains(&candidate) {
                        entry.push(candidate);
                    }
                }
                let fqn_entry = self
                    .csharp_index
                    .type_by_fqn
                    .entry(fqn.clone())
                    .or_default();
                let candidate = (ext.file_path.clone(), qname.to_string(), kind);
                if !fqn_entry.contains(&candidate) {
                    fqn_entry.push(candidate);
                }
                type_fqns.push((start, end, fqn, qname.to_string(), kind));
            }

            // Index members directly inside their innermost enclosing type.
            for sym in &ext.symbols {
                if !is_csharp_member_kind(sym.kind) {
                    continue;
                }
                let owner = type_fqns
                    .iter()
                    .filter(|(t_start, t_end, _, _, _)| {
                        *t_start <= sym.span.start_byte && sym.span.end_byte <= *t_end
                    })
                    .min_by_key(|(t_start, t_end, _, _, _)| t_end - t_start);
                if let Some((_, _, owner_fqn, _, _)) = owner {
                    let entry = self
                        .csharp_index
                        .type_members
                        .entry((owner_fqn.clone(), sym.name.clone()))
                        .or_default();
                    let candidate = (ext.file_path.clone(), sym.qualified_name.clone(), sym.kind);
                    if !entry.contains(&candidate) {
                        entry.push(candidate);
                    }
                }
            }
        }
    }

    fn csharp_has_global_using(&self, ext: &Extraction) -> bool {
        self.csharp_index.corpus_has_global_using || ext.csharp_usings.iter().any(|u| u.is_global)
    }

    fn resolve_csharp_type_fqn(&self, target: &str, ns_chain: &[String]) -> Option<String> {
        if self.csharp_index.type_by_fqn.contains_key(target) {
            return Some(target.to_string());
        }
        for ns in ns_chain {
            if ns.is_empty() {
                continue;
            }
            let candidate = format!("{ns}.{target}");
            if self.csharp_index.type_by_fqn.contains_key(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    fn lookup_csharp_type_in_scope(
        &self,
        ext: &Extraction,
        byte: usize,
        bare_name: &str,
    ) -> TypeLookup {
        let ns_chain = enclosing_ns_chain(ext, byte);
        let active = active_non_global_usings_at(ext, byte);

        // 1. In-scope `using Alias = Target;` (innermost scope wins).
        if let Some(alias_fact) = active
            .iter()
            .find(|u| u.kind == CSharpUsingKind::Alias && u.alias.as_deref() == Some(bare_name))
        {
            if let Some(fqn) = self.resolve_csharp_type_fqn(&alias_fact.target, &ns_chain) {
                let hits = self
                    .csharp_index
                    .type_by_fqn
                    .get(&fqn)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if hits.len() == 1 {
                    let (file, qname, _) = &hits[0];
                    return TypeLookup::Bound {
                        fqn,
                        resolution: Resolution::ImportScoped {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                            imported_from: format!("{bare_name} = {}", alias_fact.target),
                        },
                    };
                }
                if hits.len() > 1 {
                    return TypeLookup::Ambiguous {
                        reason: format!(
                            "C# alias `{bare_name} = {}` matches {} declarations",
                            alias_fact.target,
                            hits.len()
                        ),
                    };
                }
            }
            return TypeLookup::External {
                module: alias_fact.target.clone(),
                reason: format!(
                    "C# alias `{bare_name} = {}` targets an external type; refusing global fallback",
                    alias_fact.target
                ),
            };
        }

        // 2. Enclosing namespace chain (innermost namespace outward to global `""`).
        for ns in &ns_chain {
            if let Some(hits) = self
                .csharp_index
                .ns_types
                .get(&(ns.clone(), bare_name.to_string()))
            {
                if hits.len() == 1 {
                    let (file, qname, _) = &hits[0];
                    let fqn = if ns.is_empty() {
                        bare_name.to_string()
                    } else {
                        format!("{ns}.{bare_name}")
                    };
                    let resolution = if file == &ext.file_path {
                        Resolution::SameFile {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                        }
                    } else {
                        Resolution::SamePackage {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                            package_name: if ns.is_empty() {
                                "<global>".to_string()
                            } else {
                                ns.clone()
                            },
                        }
                    };
                    return TypeLookup::Bound { fqn, resolution };
                }
                if hits.len() > 1 {
                    return TypeLookup::Ambiguous {
                        reason: format!(
                            "ambiguous C# type `{bare_name}` in enclosing namespace `{ns}` ({} declarations)",
                            hits.len()
                        ),
                    };
                }
            }
        }

        // 3. Active `using Namespace;` directives (grouped by lexical scope,
        //    innermost scope outward).
        let ns_usings: Vec<&devmap_extract::model::CSharpUsingFact> = active
            .iter()
            .copied()
            .filter(|u| u.kind == CSharpUsingKind::Namespace)
            .collect();
        let mut scope_idx = 0;
        while scope_idx < ns_usings.len() {
            let scope_span = &ns_usings[scope_idx].scope_span;
            let mut end_idx = scope_idx + 1;
            while end_idx < ns_usings.len() && &ns_usings[end_idx].scope_span == scope_span {
                end_idx += 1;
            }
            let mut hits: Vec<(String, String, String, String)> = Vec::new();
            for fact in &ns_usings[scope_idx..end_idx] {
                if let Some(ns_hits) = self
                    .csharp_index
                    .ns_types
                    .get(&(fact.target.clone(), bare_name.to_string()))
                {
                    for (file, qname, _) in ns_hits {
                        let fqn = format!("{}.{bare_name}", fact.target);
                        if !hits.iter().any(|(f, q, _, _)| f == file && q == qname) {
                            hits.push((file.clone(), qname.clone(), fqn, fact.target.clone()));
                        }
                    }
                }
            }
            if hits.len() == 1 {
                let (file, qname, fqn, imported_from) = hits.remove(0);
                return TypeLookup::Bound {
                    fqn,
                    resolution: Resolution::ImportScoped {
                        target_symbol: qname,
                        target_file: file,
                        imported_from,
                    },
                };
            }
            if hits.len() > 1 {
                return TypeLookup::Ambiguous {
                    reason: format!(
                        "ambiguous C# type `{bare_name}` across multiple `using` namespaces ({} candidates)",
                        hits.len()
                    ),
                };
            }
            scope_idx = end_idx;
        }

        // 4. `global using` present -> fail closed cleanly to Unmodelled.
        if self.csharp_has_global_using(ext) {
            return TypeLookup::GlobalUsingUnmodelled {
                reason: format!(
                    "C# `global using` directives are present; implicit global-using lookup for `{bare_name}` is unmodelled"
                ),
            };
        }

        TypeLookup::NotFound
    }

    fn resolve_csharp_member_on_fqn(
        &self,
        ext: &Extraction,
        type_fqn: &str,
        member: &str,
        imported_from: Option<String>,
        same_package_ns: Option<String>,
    ) -> Option<Result<Resolution, String>> {
        let hits = self
            .csharp_index
            .type_members
            .get(&(type_fqn.to_string(), member.to_string()))?;
        if hits.len() == 1 {
            let (file, qname, _) = &hits[0];
            let resolution = if file == &ext.file_path {
                Resolution::SameFile {
                    target_symbol: qname.clone(),
                    target_file: file.clone(),
                }
            } else if let Some(imported) = imported_from {
                Resolution::ImportScoped {
                    target_symbol: qname.clone(),
                    target_file: file.clone(),
                    imported_from: imported,
                }
            } else {
                Resolution::SamePackage {
                    target_symbol: qname.clone(),
                    target_file: file.clone(),
                    package_name: same_package_ns.unwrap_or_else(|| type_fqn.to_string()),
                }
            };
            Some(Ok(resolution))
        } else if hits.len() > 1 {
            Some(Err(format!(
                "ambiguous C# member `{type_fqn}.{member}` ({} declarations)",
                hits.len()
            )))
        } else {
            None
        }
    }

    /// Resolve a bare C# call (`Foo()`, `new Target()`, `new Alias()`).
    ///
    /// Called after `SameFile` and `ImplicitReceiver` (enclosing/inherited
    /// class members always hide `using static` in C#), and BEFORE `UniqueGlobal`.
    pub(super) fn resolve_csharp_bare_call(
        &self,
        ext: &Extraction,
        call: &ExtractedCall,
    ) -> CSharpBareVerdict {
        if !ext.csharp_using_extracted {
            return CSharpBareVerdict::Unmodelled {
                reason: format!(
                    "C# `using` directives were not extracted for `{}` (pre-extraction payload); refusing global fallback for `{}`",
                    ext.file_path, call.callee_name
                ),
            };
        }

        let byte = call.span.start_byte;
        let ns_chain = enclosing_ns_chain(ext, byte);
        let active = active_non_global_usings_at(ext, byte);

        // 1. Check active `using static Type;` directives (grouped by scope,
        //    innermost scope outward).
        let static_usings: Vec<&devmap_extract::model::CSharpUsingFact> = active
            .iter()
            .copied()
            .filter(|u| u.kind == CSharpUsingKind::Static)
            .collect();
        let mut idx = 0;
        let mut external_statics: Vec<String> = Vec::new();
        while idx < static_usings.len() {
            let scope_span = &static_usings[idx].scope_span;
            let mut end_idx = idx + 1;
            while end_idx < static_usings.len() && &static_usings[end_idx].scope_span == scope_span
            {
                end_idx += 1;
            }
            let mut hits: Vec<(String, String, String)> = Vec::new();
            for fact in &static_usings[idx..end_idx] {
                if let Some(type_fqn) = self.resolve_csharp_type_fqn(&fact.target, &ns_chain) {
                    if let Some(members) = self
                        .csharp_index
                        .type_members
                        .get(&(type_fqn.clone(), call.callee_name.clone()))
                    {
                        for (file, qname, _) in members {
                            if !hits.iter().any(|(f, q, _)| f == file && q == qname) {
                                hits.push((file.clone(), qname.clone(), type_fqn.clone()));
                            }
                        }
                    }
                } else if !external_statics.contains(&fact.target) {
                    external_statics.push(fact.target.clone());
                }
            }
            if hits.len() == 1 {
                let (file, qname, type_fqn) = hits.remove(0);
                return CSharpBareVerdict::Bind(Resolution::ImportScoped {
                    target_symbol: qname,
                    target_file: file,
                    imported_from: type_fqn,
                });
            }
            if hits.len() > 1 {
                return CSharpBareVerdict::Ambiguous {
                    class: UnresolvedClass::Unresolved,
                    reason: format!(
                        "ambiguous C# `using static` call `{}` matched {} in-repo types",
                        call.callee_name,
                        hits.len()
                    ),
                };
            }
            idx = end_idx;
        }

        // An active external `using static Ext.Util;` blocks `UniqueGlobal 0.9`
        // binding to an unrelated in-repo namesake.
        if let Some(ext_target) = external_statics.first() {
            return CSharpBareVerdict::External {
                module: ext_target.clone(),
                reason: format!(
                    "bare call `{}` may resolve via external C# `using static {ext_target}`; refusing global fallback",
                    call.callee_name
                ),
            };
        }

        // 2. Constructor call (`new Target()` or `new Alias()`): check if this
        //    call span corresponds to a `ReferenceKind::Constructor` reference
        //    so `new Target()` / `new Alias()` resolves through C# type scope.
        let is_constructor_call = ext.references.iter().any(|r| {
            r.kind == ReferenceKind::Constructor
                && call.span.start_byte <= r.span.start_byte
                && r.span.end_byte <= call.span.end_byte
                && r.name == call.callee_name
        });
        if is_constructor_call {
            match self.lookup_csharp_type_in_scope(ext, byte, &call.callee_name) {
                TypeLookup::Bound { resolution, .. } => {
                    return CSharpBareVerdict::Bind(resolution);
                }
                TypeLookup::External { module, reason } => {
                    return CSharpBareVerdict::External { module, reason };
                }
                TypeLookup::Ambiguous { reason } => {
                    return CSharpBareVerdict::Ambiguous {
                        class: UnresolvedClass::Unresolved,
                        reason,
                    };
                }
                TypeLookup::GlobalUsingUnmodelled { reason } => {
                    return CSharpBareVerdict::Unmodelled { reason };
                }
                TypeLookup::NotFound => {}
            }
        }

        // 3. `global using` present anywhere in the file or C# corpus -> fail
        //    closed cleanly to `Unmodelled` instead of fabricating `UniqueGlobal`.
        if self.csharp_has_global_using(ext) {
            return CSharpBareVerdict::Unmodelled {
                reason: format!(
                    "C# `global using` directives are present; implicit global-using bare-call lookup for `{}` is unmodelled",
                    call.callee_name
                ),
            };
        }

        CSharpBareVerdict::PassThrough
    }

    /// Resolve a qualified C# call (`Alias.M()`, `MyNs.Target.M()`,
    /// `Target.M()`, `new MyNs.Target()`, `new NsAlias.Target()`).
    pub(super) fn resolve_csharp_qualified_call(
        &self,
        ext: &Extraction,
        call: &ExtractedCall,
        recv: &str,
    ) -> CSharpQualifiedVerdict {
        if !ext.csharp_using_extracted {
            return CSharpQualifiedVerdict::Unmodelled {
                reason: format!(
                    "C# `using` directives were not extracted for `{}` (pre-extraction payload); refusing global fallback for `{recv}.{}`",
                    ext.file_path, call.callee_name
                ),
            };
        }

        let byte = call.span.start_byte;
        let first_seg = recv.split('.').next().unwrap_or(recv);
        // Never hijack a local variable/parameter receiver (`var u = ...; u.M()`).
        if ext.local_binding_at(byte, first_seg).is_some() {
            return CSharpQualifiedVerdict::Unmatched;
        }

        let ns_chain = enclosing_ns_chain(ext, byte);
        let active = active_non_global_usings_at(ext, byte);
        let normalized_recv = recv.strip_prefix("global::").unwrap_or(recv);
        let (head, tail) = match normalized_recv.split_once('.') {
            Some((h, t)) => (h, Some(t)),
            None => (normalized_recv, None),
        };

        // 1. Alias prefix (`using Alias = MyNs.Target; Alias.M();` or
        //    `using N = MyNs; new N.Target();` / `N.Target.M();`).
        if let Some(alias_fact) = active
            .iter()
            .find(|u| u.kind == CSharpUsingKind::Alias && u.alias.as_deref() == Some(head))
        {
            let expanded = match tail {
                Some(rest) => format!("{}.{rest}", alias_fact.target),
                None => alias_fact.target.clone(),
            };
            let import_label = format!("{head} = {}", alias_fact.target);
            if let Some(type_fqn) = self.resolve_csharp_type_fqn(&expanded, &ns_chain) {
                return match self.resolve_csharp_member_on_fqn(
                    ext,
                    &type_fqn,
                    &call.callee_name,
                    Some(import_label),
                    None,
                ) {
                    Some(Ok(res)) => CSharpQualifiedVerdict::Bind(res),
                    Some(Err(reason)) => CSharpQualifiedVerdict::Ambiguous { reason },
                    None => CSharpQualifiedVerdict::Unresolved {
                        reason: format!(
                            "C# alias `{head} = {}` resolves to indexed type `{type_fqn}` which declares no `{}`",
                            alias_fact.target, call.callee_name
                        ),
                    },
                };
            }
            // Alias to an in-repo namespace (`using N = MyNs; new N.Target();`).
            if self.csharp_index.known_namespaces.contains(&expanded) {
                if let Some(hits) = self
                    .csharp_index
                    .ns_types
                    .get(&(expanded.clone(), call.callee_name.clone()))
                {
                    if hits.len() == 1 {
                        let (file, qname, _) = &hits[0];
                        return CSharpQualifiedVerdict::Bind(Resolution::ImportScoped {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                            imported_from: import_label,
                        });
                    }
                    if hits.len() > 1 {
                        return CSharpQualifiedVerdict::Ambiguous {
                            reason: format!(
                                "ambiguous C# type `{expanded}.{}` via alias `{head}`",
                                call.callee_name
                            ),
                        };
                    }
                }
                return CSharpQualifiedVerdict::Unresolved {
                    reason: format!(
                        "C# namespace alias `{head} = {}` declares no `{}`",
                        alias_fact.target, call.callee_name
                    ),
                };
            }
            return CSharpQualifiedVerdict::External {
                module: alias_fact.target.clone(),
                reason: format!(
                    "C# alias `{head} = {}` targets an external namespace/type; refusing global fallback",
                    alias_fact.target
                ),
            };
        }

        // 2. Full FQN type receiver (`MyNs.Util.Helper()`).
        if let Some(type_fqn) = self.resolve_csharp_type_fqn(normalized_recv, &ns_chain) {
            let same_ns = ns_chain
                .iter()
                .find(|ns| !ns.is_empty() && type_fqn.starts_with(&format!("{ns}.")))
                .cloned();
            let imported_from = if same_ns.is_none() {
                Some(type_fqn.clone())
            } else {
                None
            };
            if let Some(outcome) = self.resolve_csharp_member_on_fqn(
                ext,
                &type_fqn,
                &call.callee_name,
                imported_from,
                same_ns,
            ) {
                return match outcome {
                    Ok(res) => CSharpQualifiedVerdict::Bind(res),
                    Err(reason) => CSharpQualifiedVerdict::Ambiguous { reason },
                };
            }
        }

        // 3. Full FQN namespace receiver on constructor (`new MyNs.Target()`).
        if self.csharp_index.known_namespaces.contains(normalized_recv) {
            if let Some(hits) = self
                .csharp_index
                .ns_types
                .get(&(normalized_recv.to_string(), call.callee_name.clone()))
            {
                if hits.len() == 1 {
                    let (file, qname, _) = &hits[0];
                    let in_same_ns = ns_chain.iter().any(|ns| ns == normalized_recv);
                    let res = if file == &ext.file_path {
                        Resolution::SameFile {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                        }
                    } else if in_same_ns {
                        Resolution::SamePackage {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                            package_name: normalized_recv.to_string(),
                        }
                    } else {
                        Resolution::ImportScoped {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                            imported_from: normalized_recv.to_string(),
                        }
                    };
                    return CSharpQualifiedVerdict::Bind(res);
                }
                if hits.len() > 1 {
                    return CSharpQualifiedVerdict::Ambiguous {
                        reason: format!(
                            "ambiguous C# type `{normalized_recv}.{}` ({} declarations)",
                            call.callee_name,
                            hits.len()
                        ),
                    };
                }
            }
        }

        // 4. Bare type receiver (`Target.Method()`): resolve `Target` via
        //    enclosing namespace or active `using Ns;` directives so two
        //    namespaces declaring `Target` disambiguate cleanly.
        if tail.is_none() {
            match self.lookup_csharp_type_in_scope(ext, byte, head) {
                TypeLookup::Bound {
                    fqn, resolution, ..
                } => {
                    let (imported_from, same_pkg) = match &resolution {
                        Resolution::ImportScoped { imported_from, .. } => {
                            (Some(imported_from.clone()), None)
                        }
                        Resolution::SamePackage { package_name, .. } => {
                            (None, Some(package_name.clone()))
                        }
                        _ => (None, None),
                    };
                    if let Some(outcome) = self.resolve_csharp_member_on_fqn(
                        ext,
                        &fqn,
                        &call.callee_name,
                        imported_from,
                        same_pkg,
                    ) {
                        return match outcome {
                            Ok(res) => CSharpQualifiedVerdict::Bind(res),
                            Err(reason) => CSharpQualifiedVerdict::Ambiguous { reason },
                        };
                    }
                }
                TypeLookup::External { module, reason } => {
                    return CSharpQualifiedVerdict::External { module, reason };
                }
                TypeLookup::Ambiguous { reason } => {
                    return CSharpQualifiedVerdict::Ambiguous { reason };
                }
                TypeLookup::GlobalUsingUnmodelled { reason } => {
                    return CSharpQualifiedVerdict::Unmodelled { reason };
                }
                TypeLookup::NotFound => {}
            }
        }

        CSharpQualifiedVerdict::Unmatched
    }

    /// Resolve a C# `Type`, `Heritage`, `HeritageInterface`, or `Constructor`
    /// reference via C# aliases, enclosing namespace chain, and `using Ns;`.
    pub(super) fn resolve_csharp_type_reference(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
    ) -> CSharpTypeRefVerdict {
        let name = reference.name.rsplit('.').next().unwrap_or(&reference.name);
        if name.is_empty() {
            return CSharpTypeRefVerdict::PassThrough;
        }
        if !ext.csharp_using_extracted {
            return CSharpTypeRefVerdict::Unmodelled {
                reason: format!(
                    "C# `using` directives were not extracted for `{}` (pre-extraction payload); refusing global fallback for `{name}`",
                    ext.file_path
                ),
            };
        }

        let byte = reference.span.start_byte;
        let ns_chain = enclosing_ns_chain(ext, byte);
        let active = active_non_global_usings_at(ext, byte);

        // Qualified type reference (`Alias.Target`, `MyNs.Target`) via
        // `receiver_expr`, `TypeQualifier`, or dotted `reference.name`.
        let qualifier_owned: Option<String> = reference
            .receiver_expr
            .clone()
            .or_else(|| {
                self.type_qualifier_of(&ext.file_path, reference)
                    .map(str::to_string)
            })
            .or_else(|| {
                reference
                    .name
                    .rsplit_once('.')
                    .map(|(prefix, _)| prefix.to_string())
            });

        if let Some(raw_qual) = qualifier_owned.as_deref() {
            let qual = raw_qual.strip_prefix("global::").unwrap_or(raw_qual);
            let (head, tail) = match qual.split_once('.') {
                Some((h, t)) => (h, Some(t)),
                None => (qual, None),
            };
            if let Some(alias_fact) = active
                .iter()
                .find(|u| u.kind == CSharpUsingKind::Alias && u.alias.as_deref() == Some(head))
            {
                let expanded_ns = match tail {
                    Some(rest) => format!("{}.{rest}", alias_fact.target),
                    None => alias_fact.target.clone(),
                };
                let full = format!("{expanded_ns}.{name}");
                if let Some(fqn) = self.resolve_csharp_type_fqn(&full, &ns_chain) {
                    if let Some(hits) = self.csharp_index.type_by_fqn.get(&fqn) {
                        if hits.len() == 1 {
                            let (file, qname, _) = &hits[0];
                            return CSharpTypeRefVerdict::Bind(Resolution::ImportScoped {
                                target_symbol: qname.clone(),
                                target_file: file.clone(),
                                imported_from: format!("{head} = {}", alias_fact.target),
                            });
                        }
                        if hits.len() > 1 {
                            return CSharpTypeRefVerdict::Ambiguous {
                                reason: format!(
                                    "ambiguous C# qualified type `{qual}.{name}` via alias `{head}`"
                                ),
                            };
                        }
                    }
                }
                if !self.csharp_index.known_namespaces.contains(&expanded_ns)
                    && self
                        .resolve_csharp_type_fqn(&expanded_ns, &ns_chain)
                        .is_none()
                {
                    return CSharpTypeRefVerdict::External {
                        module: alias_fact.target.clone(),
                        reason: format!(
                            "C# alias `{head} = {}` targets an external namespace/type; refusing global fallback",
                            alias_fact.target
                        ),
                    };
                }
                return CSharpTypeRefVerdict::PassThrough;
            }

            let full = format!("{qual}.{name}");
            if let Some(fqn) = self.resolve_csharp_type_fqn(&full, &ns_chain) {
                if let Some(hits) = self.csharp_index.type_by_fqn.get(&fqn) {
                    if hits.len() == 1 {
                        let (file, qname, _) = &hits[0];
                        let in_same_ns = ns_chain.iter().any(|ns| ns == qual);
                        let res = if file == &ext.file_path {
                            Resolution::SameFile {
                                target_symbol: qname.clone(),
                                target_file: file.clone(),
                            }
                        } else if in_same_ns {
                            Resolution::SamePackage {
                                target_symbol: qname.clone(),
                                target_file: file.clone(),
                                package_name: qual.to_string(),
                            }
                        } else {
                            Resolution::ImportScoped {
                                target_symbol: qname.clone(),
                                target_file: file.clone(),
                                imported_from: qual.to_string(),
                            }
                        };
                        return CSharpTypeRefVerdict::Bind(res);
                    }
                    if hits.len() > 1 {
                        return CSharpTypeRefVerdict::Ambiguous {
                            reason: format!("ambiguous C# qualified type `{full}`"),
                        };
                    }
                }
            }
            return CSharpTypeRefVerdict::PassThrough;
        }

        // Bare type reference (`Target`, `Alias`).
        match self.lookup_csharp_type_in_scope(ext, byte, name) {
            TypeLookup::Bound { resolution, .. } => CSharpTypeRefVerdict::Bind(resolution),
            TypeLookup::External { module, reason } => {
                CSharpTypeRefVerdict::External { module, reason }
            }
            TypeLookup::Ambiguous { reason } => CSharpTypeRefVerdict::Ambiguous { reason },
            TypeLookup::GlobalUsingUnmodelled { reason } => {
                CSharpTypeRefVerdict::Unmodelled { reason }
            }
            TypeLookup::NotFound => CSharpTypeRefVerdict::PassThrough,
        }
    }
}
