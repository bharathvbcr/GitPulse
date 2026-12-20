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

/// Global using directives and `.csproj` diagnostics belonging to a single C#
/// project root (`""` for files with no enclosing `.csproj`).
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct CSharpProjectGlobalUsings {
    /// Global `using Ns;` targets (`global using Ns;`, `.csproj` `<Using Include="Ns" />`,
    /// and `<ImplicitUsings>` SDK namespaces).
    namespaces: Vec<String>,
    /// Global `using static Type;` targets (`global using static Type;`,
    /// `.csproj` `<Using Include="Type" Static="true" />`).
    statics: Vec<String>,
    /// Global `using Alias = Target;` directives (`(alias, target)`).
    aliases: Vec<(String, String)>,
    /// Explicit fail-closed diagnostics from malformed/dynamic `.csproj` files.
    unmodelled_reasons: Vec<String>,
    /// True when `<ImplicitUsings>enable</ImplicitUsings>` is active.
    implicit_usings: bool,
}

impl Fingerprint for CSharpProjectGlobalUsings {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl CSharpProjectGlobalUsings {
    fn add_namespace(&mut self, ns: String) {
        if !ns.is_empty() && !self.namespaces.contains(&ns) {
            self.namespaces.push(ns);
        }
    }

    fn add_static(&mut self, target: String) {
        if !target.is_empty() && !self.statics.contains(&target) {
            self.statics.push(target);
        }
    }

    fn add_alias(&mut self, alias: String, target: String) {
        if !alias.is_empty() && !target.is_empty() {
            let pair = (alias, target);
            if !self.aliases.contains(&pair) {
                self.aliases.push(pair);
            }
        }
    }

    fn add_fact(&mut self, fact: &devmap_extract::model::CSharpUsingFact) {
        match fact.kind {
            CSharpUsingKind::Namespace => self.add_namespace(fact.target.clone()),
            CSharpUsingKind::Static => self.add_static(fact.target.clone()),
            CSharpUsingKind::Alias => {
                if let Some(alias) = &fact.alias {
                    self.add_alias(alias.clone(), fact.target.clone());
                }
            }
        }
    }
}

/// Corpus-wide C# namespace, type, and member index built during
/// [`Resolver::index_extractions`].
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CSharpIndex {
    /// Every dotted namespace path declared in any indexed C# file (plus all
    /// dotted prefixes: `"A.B"` inserts `"A"` and `"A.B"`).
    known_namespaces: TrackedSet<String>,
    /// Exact declared namespace path (`"MyApp.Services"`) -> sorted set of
    /// indexed `.cs` files that declare that namespace.
    namespace_files: TrackedMap<String, BTreeSet<String>>,
    /// `(namespace_path, bare_type_name)` -> `(file, qualified_name, kind)`.
    /// `namespace_path` is `""` for global-namespace types.
    ns_types: TrackedMap<(String, String), Vec<CSharpTarget>>,
    /// Full dotted type FQN (`"MyNs.Util"`, `"MyNs.Outer.Inner"`, `"GlobalType"`)
    /// -> `(file, qualified_name, kind)`.
    type_by_fqn: TrackedMap<String, Vec<CSharpTarget>>,
    /// `(type_fqn, member_name)` -> `(file, qualified_name, kind)` for methods,
    /// functions, fields, and constants declared directly inside that type.
    type_members: TrackedMap<(String, String), Vec<CSharpTarget>>,
    /// `file_path` -> owning `.csproj` project root directory (`""` default bucket).
    file_project_root: TrackedMap<String, String>,
    /// Project-partitioned global using directives keyed by `.csproj` root ID.
    project_global_usings: TrackedMap<String, CSharpProjectGlobalUsings>,
}

impl Default for CSharpIndex {
    fn default() -> Self {
        Self {
            known_namespaces: TrackedSet::new(TableId::CSharpKnownNamespaces),
            namespace_files: TrackedMap::new(TableId::CSharpNamespaceFiles),
            ns_types: TrackedMap::new(TableId::CSharpNsTypes),
            type_by_fqn: TrackedMap::new(TableId::CSharpTypeByFqn),
            type_members: TrackedMap::new(TableId::CSharpTypeMembers),
            file_project_root: TrackedMap::new(TableId::CSharpFileProjectRoot),
            project_global_usings: TrackedMap::new(TableId::CSharpProjectGlobalUsings),
        }
    }
}

impl CSharpIndex {
    pub(super) fn clear(&mut self) {
        self.known_namespaces.clear();
        self.namespace_files.clear();
        self.ns_types.clear();
        self.type_by_fqn.clear();
        self.type_members.clear();
        self.file_project_root.clear();
        self.project_global_usings.clear();
    }

    pub(super) fn write_fingerprints(&self, out: &mut deps::BucketMap) {
        self.known_namespaces.write_fingerprints(out);
        self.namespace_files.write_fingerprints(out);
        self.ns_types.write_fingerprints(out);
        self.type_by_fqn.write_fingerprints(out);
        self.type_members.write_fingerprints(out);
        self.file_project_root.write_fingerprints(out);
        self.project_global_usings.write_fingerprints(out);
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
    /// Populate [`Resolver::csharp_index`] from all indexed C# extractions and
    /// `.csproj` manifests.
    pub(super) fn index_csharp_extractions(&mut self, extractions: &[Extraction]) {
        self.csharp_index.clear();

        // Seed project-scoped global usings from discovered `.csproj` manifests.
        for proj in &self.csharp_projects {
            let entry = self
                .csharp_index
                .project_global_usings
                .entry(proj.dir.clone())
                .or_default();
            for diag in &proj.unmodelled_diagnostics {
                if !entry.unmodelled_reasons.contains(diag) {
                    entry.unmodelled_reasons.push(diag.clone());
                }
            }
            if proj.implicit_usings {
                entry.implicit_usings = true;
                for ns in devmap_extract::csproj::implicit_usings_for_sdk(proj.sdk.as_deref()) {
                    if !proj.removed_usings.iter().any(|r| r == ns) {
                        entry.add_namespace(ns.to_string());
                    }
                }
            }
            for fact in &proj.usings {
                if !proj.removed_usings.iter().any(|r| r == &fact.target) {
                    entry.add_fact(fact);
                }
            }
        }

        for ext in extractions {
            if LangFamily::from_lang(&ext.language) != LangFamily::CSharp {
                continue;
            }
            let project_root = ext
                .csharp_project_root
                .clone()
                .or_else(|| {
                    devmap_extract::nearest_csharp_project_dir(
                        &ext.file_path,
                        &self.csharp_projects,
                    )
                    .map(str::to_string)
                })
                .unwrap_or_default();
            self.csharp_index
                .file_project_root
                .insert(ext.file_path.clone(), project_root.clone());
            if ext.csharp_usings.iter().any(|u| u.is_global) {
                let entry = self
                    .csharp_index
                    .project_global_usings
                    .entry(project_root)
                    .or_default();
                for u in ext.csharp_usings.iter().filter(|u| u.is_global) {
                    entry.add_fact(u);
                }
            }
            for scope in &ext.csharp_namespace_scopes {
                if !scope.path.is_empty() {
                    self.csharp_index
                        .namespace_files
                        .entry(scope.path.clone())
                        .or_default()
                        .insert(ext.file_path.clone());
                }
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

    /// Resolve a C# `using` specifier (`using Ns;`, `using static Type;`,
    /// `using Alias = Target;`, `global using ...;`) to the sorted set of
    /// indexed `.cs` files declaring that type FQN or namespace, excluding
    /// `current_file` itself. External namespaces/types return an empty list.
    pub(super) fn resolve_csharp_import(&self, current_file: &str, specifier: &str) -> Vec<String> {
        let trimmed = specifier.trim();
        let stripped = trimmed
            .strip_prefix("global::")
            .unwrap_or(trimmed)
            .replace("::", ".");
        let target = stripped.trim_matches('.');
        if target.is_empty() {
            return Vec::new();
        }
        let mut files: BTreeSet<String> = BTreeSet::new();
        if let Some(types) = self.csharp_index.type_by_fqn.get(target) {
            for (file, _, _) in types {
                if file != current_file {
                    files.insert(file.clone());
                }
            }
        }
        if let Some(ns_files) = self.csharp_index.namespace_files.get(target) {
            for file in ns_files {
                if file != current_file {
                    files.insert(file.clone());
                }
            }
        }
        files.into_iter().collect()
    }

    fn csharp_project_globals(&self, ext: &Extraction) -> Option<&CSharpProjectGlobalUsings> {
        let root = self
            .csharp_index
            .file_project_root
            .get(&ext.file_path)
            .map(String::as_str)
            .or(ext.csharp_project_root.as_deref())
            .unwrap_or("");
        self.csharp_index.project_global_usings.get(root)
    }

    fn lookup_global_alias<'a>(
        globals: &'a CSharpProjectGlobalUsings,
        alias_name: &str,
    ) -> Option<Result<&'a str, usize>> {
        let matches: Vec<&str> = globals
            .aliases
            .iter()
            .filter(|(a, _)| a == alias_name)
            .map(|(_, t)| t.as_str())
            .collect();
        match matches.as_slice() {
            [] => None,
            [only] => Some(Ok(*only)),
            many => Some(Err(many.len())),
        }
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

        // 4. Project-scoped global usings (only from `ext`'s owning `.csproj` project).
        if let Some(globals) = self.csharp_project_globals(ext) {
            if let Some(diag) = globals.unmodelled_reasons.first() {
                return TypeLookup::GlobalUsingUnmodelled {
                    reason: format!(
                        "C# project configuration is unmodelled ({diag}); refusing global fallback for `{bare_name}`"
                    ),
                };
            }

            // 4a. Project global `using Alias = Target;`.
            match Self::lookup_global_alias(globals, bare_name) {
                Some(Ok(target)) => {
                    if let Some(fqn) = self.resolve_csharp_type_fqn(target, &ns_chain) {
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
                                    imported_from: format!("global {bare_name} = {target}"),
                                },
                            };
                        }
                        if hits.len() > 1 {
                            return TypeLookup::Ambiguous {
                                reason: format!(
                                    "C# global alias `{bare_name} = {target}` matches {} declarations",
                                    hits.len()
                                ),
                            };
                        }
                    }
                    return TypeLookup::External {
                        module: target.to_string(),
                        reason: format!(
                            "C# global alias `{bare_name} = {target}` targets an external type; refusing global fallback"
                        ),
                    };
                }
                Some(Err(count)) => {
                    return TypeLookup::Ambiguous {
                        reason: format!(
                            "ambiguous C# global alias `{bare_name}` ({count} competing definitions)"
                        ),
                    };
                }
                None => {}
            }

            // 4b. Project global `using Namespace;` (including `.csproj` `<Using>` and `<ImplicitUsings>`).
            let mut hits: Vec<(String, String, String, String)> = Vec::new();
            let mut first_external_ns: Option<&str> = None;
            for ns in &globals.namespaces {
                if let Some(ns_hits) = self
                    .csharp_index
                    .ns_types
                    .get(&(ns.clone(), bare_name.to_string()))
                {
                    for (file, qname, _) in ns_hits {
                        let fqn = format!("{ns}.{bare_name}");
                        if !hits.iter().any(|(f, q, _, _)| f == file && q == qname) {
                            hits.push((file.clone(), qname.clone(), fqn, ns.clone()));
                        }
                    }
                } else if first_external_ns.is_none()
                    && !self.csharp_index.known_namespaces.contains(ns)
                {
                    first_external_ns = Some(ns.as_str());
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
                        "ambiguous C# type `{bare_name}` across multiple project global `using` namespaces ({} candidates)",
                        hits.len()
                    ),
                };
            }
            if let Some(ext_ns) = first_external_ns {
                return TypeLookup::External {
                    module: ext_ns.to_string(),
                    reason: format!(
                        "C# type `{bare_name}` may resolve via external project global using `{ext_ns}`; refusing global fallback"
                    ),
                };
            }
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

        // 3. Project-scoped global `using static Type;` directives (only from
        //    `ext`'s owning `.csproj` project).
        if let Some(globals) = self.csharp_project_globals(ext) {
            if let Some(diag) = globals.unmodelled_reasons.first() {
                return CSharpBareVerdict::Unmodelled {
                    reason: format!(
                        "C# project configuration is unmodelled ({diag}); refusing global fallback for `{}`",
                        call.callee_name
                    ),
                };
            }
            let mut hits: Vec<(String, String, String)> = Vec::new();
            let mut external_global_statics: Vec<String> = Vec::new();
            for target in &globals.statics {
                if let Some(type_fqn) = self.resolve_csharp_type_fqn(target, &ns_chain) {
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
                } else if !external_global_statics.contains(target) {
                    external_global_statics.push(target.clone());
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
                        "ambiguous C# project global `using static` call `{}` matched {} in-repo types",
                        call.callee_name,
                        hits.len()
                    ),
                };
            }
            if let Some(ext_target) = external_global_statics.first() {
                return CSharpBareVerdict::External {
                    module: ext_target.clone(),
                    reason: format!(
                        "bare call `{}` may resolve via external C# global `using static {ext_target}`; refusing global fallback",
                        call.callee_name
                    ),
                };
            }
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

        // 4. Project-scoped global `using Alias = Target;` prefix (`GlobalAlias.M()`,
        //    `new GlobalNsAlias.Target()`, or external global alias blocking UniqueGlobal).
        if let Some(globals) = self.csharp_project_globals(ext) {
            if let Some(diag) = globals.unmodelled_reasons.first() {
                return CSharpQualifiedVerdict::Unmodelled {
                    reason: format!(
                        "C# project configuration is unmodelled ({diag}); refusing global fallback for `{recv}.{}`",
                        call.callee_name
                    ),
                };
            }
            match Self::lookup_global_alias(globals, head) {
                Some(Ok(alias_target)) => {
                    let expanded = match tail {
                        Some(rest) => format!("{alias_target}.{rest}"),
                        None => alias_target.to_string(),
                    };
                    let import_label = format!("global {head} = {alias_target}");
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
                                    "C# global alias `{head} = {alias_target}` resolves to indexed type `{type_fqn}` which declares no `{}`",
                                    call.callee_name
                                ),
                            },
                        };
                    }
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
                                        "ambiguous C# type `{expanded}.{}` via global alias `{head}`",
                                        call.callee_name
                                    ),
                                };
                            }
                        }
                        return CSharpQualifiedVerdict::Unresolved {
                            reason: format!(
                                "C# global namespace alias `{head} = {alias_target}` declares no `{}`",
                                call.callee_name
                            ),
                        };
                    }
                    return CSharpQualifiedVerdict::External {
                        module: alias_target.to_string(),
                        reason: format!(
                            "C# global alias `{head} = {alias_target}` targets an external namespace/type; refusing global fallback"
                        ),
                    };
                }
                Some(Err(count)) => {
                    return CSharpQualifiedVerdict::Ambiguous {
                        reason: format!(
                            "ambiguous C# global alias `{head}` ({count} competing definitions)"
                        ),
                    };
                }
                None => {}
            }
        }

        // 5. Bare type receiver (`Target.Method()`): resolve `Target` via
        //    enclosing namespace, active `using Ns;`, or project global usings.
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

            // Project-scoped global alias prefix on qualified type reference (`GlobalNsAlias.Target`).
            if let Some(globals) = self.csharp_project_globals(ext) {
                if let Some(diag) = globals.unmodelled_reasons.first() {
                    return CSharpTypeRefVerdict::Unmodelled {
                        reason: format!(
                            "C# project configuration is unmodelled ({diag}); refusing global fallback for `{qual}.{name}`"
                        ),
                    };
                }
                match Self::lookup_global_alias(globals, head) {
                    Some(Ok(alias_target)) => {
                        let expanded_ns = match tail {
                            Some(rest) => format!("{alias_target}.{rest}"),
                            None => alias_target.to_string(),
                        };
                        let aliased_full = format!("{expanded_ns}.{name}");
                        if let Some(fqn) = self.resolve_csharp_type_fqn(&aliased_full, &ns_chain) {
                            if let Some(hits) = self.csharp_index.type_by_fqn.get(&fqn) {
                                if hits.len() == 1 {
                                    let (file, qname, _) = &hits[0];
                                    return CSharpTypeRefVerdict::Bind(Resolution::ImportScoped {
                                        target_symbol: qname.clone(),
                                        target_file: file.clone(),
                                        imported_from: format!("global {head} = {alias_target}"),
                                    });
                                }
                                if hits.len() > 1 {
                                    return CSharpTypeRefVerdict::Ambiguous {
                                        reason: format!(
                                            "ambiguous C# qualified type `{qual}.{name}` via global alias `{head}`"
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
                                module: alias_target.to_string(),
                                reason: format!(
                                    "C# global alias `{head} = {alias_target}` targets an external namespace/type; refusing global fallback"
                                ),
                            };
                        }
                    }
                    Some(Err(count)) => {
                        return CSharpTypeRefVerdict::Ambiguous {
                            reason: format!(
                                "ambiguous C# global alias `{head}` ({count} competing definitions)"
                            ),
                        };
                    }
                    None => {}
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
