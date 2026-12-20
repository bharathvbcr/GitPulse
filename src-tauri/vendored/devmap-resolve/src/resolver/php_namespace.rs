//! Corpus-wide PHP namespace index, `use` alias resolution, and Composer PSR-4
//! fallback.
//!
//! Strictly isolated to [`LangFamily::Php`] so C#, JVM, C/C++, and other
//! resolvers incur zero behavioral change. Modeled on `csharp_using.rs`:
//!
//! - Indexes every declared PHP class, interface, trait, enum, top-level
//!   function, and type member under its full backslash-separated FQN
//!   (`Acme\Core\Engine`, `Acme\Core\helper`).
//! - Resolves PHP `use` statements against `PhpNamespaceIndex` first,
//!   abstaining cleanly whenever two indexed PHP files declare the same FQN
//!   rather than picking an arbitrary winner by input order.
//! - Falls back to `composer.json` PSR-4/PSR-0 mappings
//!   (`import_path.rs::php_composer_candidates`, backed by
//!   `devmap_extract::composer`) and then static PHP roots only when
//!   `PhpNamespaceIndex` has no match.
//! - Disambiguates same-named PHP classes across namespaces during type,
//!   heritage, constructor, static-call, and typed-receiver method resolution
//!   using per-file `use` alias tables and enclosing `namespace_definition`
//!   scopes.

use super::*;
use devmap_extract::model::{PhpUseFact, PhpUseKind};

type PhpTarget = (String, String, SymbolKind);

/// Corpus-wide PHP namespace, symbol, and member index built during
/// [`Resolver::index_extractions`].
///
/// Every table is a tracked dependency bucket (like `CSharpIndex`), so a
/// file whose resolution read a PHP FQN is re-resolved when that FQN's
/// declarations change instead of being reused from a stale snapshot.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct PhpNamespaceIndex {
    /// Every declared PHP namespace path (plus all backslash prefixes:
    /// `"Acme\\Core"` inserts `"Acme"` and `"Acme\\Core"`).
    known_namespaces: TrackedSet<String>,
    /// Full FQN (`"Acme\\Core\\Engine"`, `"Acme\\Core\\helper"`, `"GlobalFn"`)
    /// -> declaring `(file, qualified_name, kind)`.
    fqn_symbols: TrackedMap<String, Vec<PhpTarget>>,
    /// Full type FQN (`Class | Interface | Trait | Enum`) -> declarations.
    fqn_types: TrackedMap<String, Vec<PhpTarget>>,
    /// Full top-level function FQN -> declarations.
    fqn_functions: TrackedMap<String, Vec<PhpTarget>>,
    /// `(type_fqn, member_name)` -> methods, fields, constants declared
    /// directly inside that type.
    type_members: TrackedMap<(String, String), Vec<PhpTarget>>,
}

impl Default for PhpNamespaceIndex {
    fn default() -> Self {
        Self {
            known_namespaces: TrackedSet::new(TableId::PhpKnownNamespaces),
            fqn_symbols: TrackedMap::new(TableId::PhpFqnSymbols),
            fqn_types: TrackedMap::new(TableId::PhpFqnTypes),
            fqn_functions: TrackedMap::new(TableId::PhpFqnFunctions),
            type_members: TrackedMap::new(TableId::PhpTypeMembers),
        }
    }
}

impl PhpNamespaceIndex {
    pub(super) fn clear(&mut self) {
        self.known_namespaces.clear();
        self.fqn_symbols.clear();
        self.fqn_types.clear();
        self.fqn_functions.clear();
        self.type_members.clear();
    }

    pub(super) fn write_fingerprints(&self, out: &mut deps::BucketMap) {
        self.known_namespaces.write_fingerprints(out);
        self.fqn_symbols.write_fingerprints(out);
        self.fqn_types.write_fingerprints(out);
        self.fqn_functions.write_fingerprints(out);
        self.type_members.write_fingerprints(out);
    }
}

/// Outcome of resolving a PHP `use` specifier to a declaring file via
/// [`PhpNamespaceIndex`].
pub(super) enum PhpUseFileLookup {
    /// Exactly one indexed PHP file declares this FQN.
    Unique(String),
    /// Two or more indexed PHP files declare the same FQN (sorted). The
    /// caller abstains unless a governing `composer.json` mapping names
    /// exactly which of them the autoloader loads.
    Ambiguous(Vec<String>),
    /// No indexed PHP symbol matches this FQN; caller may try PSR-4 fallback.
    NotFound,
}

/// Outcome of resolving a PHP type reference or call through
/// [`PhpNamespaceIndex`] and per-file `use` aliases.
pub(super) enum PhpVerdict {
    Bind(Resolution),
    Ambiguous { reason: String },
    PassThrough,
}

enum PhpTypeLookup {
    Bound {
        fqn: String,
        resolution: Resolution,
    },
    Ambiguous {
        reason: String,
    },
    /// Explicitly aliased to a target not present in the corpus; do not fall
    /// back to same-namespace or flat global lookup.
    ExternalAlias,
    NotFound,
}

fn is_php_type_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Class | SymbolKind::Interface | SymbolKind::Trait | SymbolKind::Enum
    )
}

fn is_php_member_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Method | SymbolKind::Function | SymbolKind::Field | SymbolKind::Variable
    )
}

fn normalize_php_name(raw: &str) -> String {
    raw.trim().trim_matches('\\').to_string()
}

fn enclosing_php_namespace(ext: &Extraction, byte: usize) -> &str {
    ext.php_namespace_at(byte)
        .map(|scope| scope.path.as_str())
        .unwrap_or("")
}

fn active_php_uses_at(ext: &Extraction, byte: usize, kind: PhpUseKind) -> Vec<&PhpUseFact> {
    let mut active: Vec<&PhpUseFact> = ext
        .php_uses
        .iter()
        .filter(|u| {
            u.kind == kind && u.scope_span.start_byte <= byte && byte <= u.scope_span.end_byte
        })
        .collect();
    // Innermost scope first; deterministic tie-break by alias/target.
    active.sort_by_key(|u| {
        (
            u.scope_span
                .end_byte
                .saturating_sub(u.scope_span.start_byte),
            u.scope_span.start_byte,
            u.alias.as_str(),
            u.target.as_str(),
        )
    });
    active
}

impl Resolver {
    /// Populate [`Resolver::php_index`] from all indexed PHP extractions.
    pub(super) fn index_php_extractions(&mut self, extractions: &[Extraction]) {
        self.php_index.clear();
        for ext in extractions {
            if LangFamily::from_lang(&ext.language) != LangFamily::Php {
                continue;
            }
            for scope in &ext.php_namespace_scopes {
                let mut cur = scope.path.as_str();
                while !cur.is_empty() {
                    self.php_index.known_namespaces.insert(cur.to_string());
                    match cur.rsplit_once('\\') {
                        Some((prefix, _)) => cur = prefix,
                        None => break,
                    }
                }
            }

            // Collect type declarations with byte spans so members attach to
            // their enclosing type's FQN.
            let mut type_fqns: Vec<(usize, usize, String)> = Vec::new();
            for sym in &ext.symbols {
                if !is_php_type_kind(sym.kind) {
                    continue;
                }
                let ns = sym
                    .php_namespace
                    .as_deref()
                    .or_else(|| {
                        ext.php_namespace_at(sym.span.start_byte)
                            .map(|s| s.path.as_str())
                    })
                    .unwrap_or("");
                let fqn = if ns.is_empty() {
                    sym.name.clone()
                } else {
                    format!("{ns}\\{}", sym.name)
                };
                let candidate = (ext.file_path.clone(), sym.qualified_name.clone(), sym.kind);
                let type_entry = self.php_index.fqn_types.entry(fqn.clone()).or_default();
                if !type_entry.contains(&candidate) {
                    type_entry.push(candidate.clone());
                }
                let sym_entry = self.php_index.fqn_symbols.entry(fqn.clone()).or_default();
                if !sym_entry.contains(&candidate) {
                    sym_entry.push(candidate);
                }
                type_fqns.push((sym.span.start_byte, sym.span.end_byte, fqn));
            }

            // Index members inside types and top-level functions in namespaces.
            for sym in &ext.symbols {
                if sym.kind == SymbolKind::File || is_php_type_kind(sym.kind) {
                    continue;
                }
                let owner = type_fqns
                    .iter()
                    .filter(|(t_start, t_end, _)| {
                        *t_start <= sym.span.start_byte && sym.span.end_byte <= *t_end
                    })
                    .min_by_key(|(t_start, t_end, _)| t_end - t_start);
                if let Some((_, _, owner_fqn)) = owner {
                    if is_php_member_kind(sym.kind) {
                        let entry = self
                            .php_index
                            .type_members
                            .entry((owner_fqn.clone(), sym.name.clone()))
                            .or_default();
                        let candidate =
                            (ext.file_path.clone(), sym.qualified_name.clone(), sym.kind);
                        if !entry.contains(&candidate) {
                            entry.push(candidate);
                        }
                    }
                } else if sym.kind == SymbolKind::Function {
                    let ns = sym
                        .php_namespace
                        .as_deref()
                        .or_else(|| {
                            ext.php_namespace_at(sym.span.start_byte)
                                .map(|s| s.path.as_str())
                        })
                        .unwrap_or("");
                    let fqn = if ns.is_empty() {
                        sym.name.clone()
                    } else {
                        format!("{ns}\\{}", sym.name)
                    };
                    let candidate = (ext.file_path.clone(), sym.qualified_name.clone(), sym.kind);
                    let fn_entry = self.php_index.fqn_functions.entry(fqn.clone()).or_default();
                    if !fn_entry.contains(&candidate) {
                        fn_entry.push(candidate.clone());
                    }
                    let sym_entry = self.php_index.fqn_symbols.entry(fqn).or_default();
                    if !sym_entry.contains(&candidate) {
                        sym_entry.push(candidate);
                    }
                }
            }
        }
    }

    /// Resolve a PHP `use` specifier (`Acme\Core\Engine`, `Acme\Core\helper`)
    /// to its declaring file via [`PhpNamespaceIndex`].
    ///
    /// Abstains cleanly (`Ambiguous`) when two or more indexed PHP files
    /// declare the same FQN.
    pub(super) fn resolve_php_use_file(&self, specifier: &str) -> PhpUseFileLookup {
        let norm = normalize_php_name(specifier);
        if norm.is_empty() {
            return PhpUseFileLookup::NotFound;
        }
        let Some(hits) = self.php_index.fqn_symbols.get(&norm) else {
            return PhpUseFileLookup::NotFound;
        };
        let mut files: BTreeSet<&str> = BTreeSet::new();
        for (file, _, _) in hits {
            files.insert(file.as_str());
        }
        match files.len() {
            0 => PhpUseFileLookup::NotFound,
            1 => PhpUseFileLookup::Unique(files.into_iter().next().unwrap().to_string()),
            _ => PhpUseFileLookup::Ambiguous(files.into_iter().map(str::to_string).collect()),
        }
    }

    fn lookup_php_fqn_type(
        &self,
        ext: &Extraction,
        fqn: &str,
        imported_from: Option<String>,
        same_ns: Option<String>,
    ) -> PhpTypeLookup {
        let Some(hits) = self.php_index.fqn_types.get(fqn) else {
            return PhpTypeLookup::NotFound;
        };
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
            } else if let Some(ns) = same_ns {
                Resolution::SamePackage {
                    target_symbol: qname.clone(),
                    target_file: file.clone(),
                    package_name: if ns.is_empty() {
                        "<global>".to_string()
                    } else {
                        ns
                    },
                }
            } else {
                Resolution::ImportScoped {
                    target_symbol: qname.clone(),
                    target_file: file.clone(),
                    imported_from: fqn.to_string(),
                }
            };
            PhpTypeLookup::Bound {
                fqn: fqn.to_string(),
                resolution,
            }
        } else if hits.len() > 1 {
            PhpTypeLookup::Ambiguous {
                reason: format!(
                    "ambiguous PHP type `{fqn}` declared in {} files",
                    hits.len()
                ),
            }
        } else {
            PhpTypeLookup::NotFound
        }
    }

    fn resolve_php_type_in_scope(
        &self,
        ext: &Extraction,
        byte: usize,
        written: &str,
    ) -> PhpTypeLookup {
        let trimmed = written.trim();
        if trimmed.is_empty() {
            return PhpTypeLookup::NotFound;
        }
        let enclosing_ns = enclosing_php_namespace(ext, byte);
        let active_uses = active_php_uses_at(ext, byte, PhpUseKind::Class);

        // 1. Fully qualified name starting with `\` (e.g. `\Billing\Client`).
        if let Some(rest) = trimmed.strip_prefix('\\') {
            let fqn = normalize_php_name(rest);
            return self.lookup_php_fqn_type(ext, &fqn, Some(fqn.clone()), None);
        }

        // 2. Qualified name without leading `\` (e.g. `Sub\Client` or `B\Client`
        //    where `use Billing as B;`).
        if let Some((head, tail)) = trimmed.split_once('\\') {
            if let Some(alias_fact) = active_uses.iter().find(|u| u.alias == head) {
                let expanded = normalize_php_name(&format!("{}\\{tail}", alias_fact.target));
                return match self.lookup_php_fqn_type(
                    ext,
                    &expanded,
                    Some(format!("{head} = {}", alias_fact.target)),
                    None,
                ) {
                    PhpTypeLookup::NotFound => PhpTypeLookup::ExternalAlias,
                    other => other,
                };
            }
            if !enclosing_ns.is_empty() {
                let rel_fqn = normalize_php_name(&format!("{enclosing_ns}\\{trimmed}"));
                let res =
                    self.lookup_php_fqn_type(ext, &rel_fqn, None, Some(enclosing_ns.to_string()));
                if !matches!(res, PhpTypeLookup::NotFound) {
                    return res;
                }
            }
            // Also try as direct FQN (covers cases where the extractor dropped
            // a leading `\`, e.g. `new \App\Deep()` recorded as `recv="App", callee="Deep"`).
            let direct = normalize_php_name(trimmed);
            return self.lookup_php_fqn_type(ext, &direct, Some(direct.clone()), None);
        }

        // 3. Unqualified name: check active `use` alias/import first.
        if let Some(use_fact) = active_uses.iter().find(|u| u.alias == trimmed) {
            let label = if use_fact.target.rsplit('\\').next() == Some(trimmed) {
                use_fact.target.clone()
            } else {
                format!("{trimmed} = {}", use_fact.target)
            };
            return match self.lookup_php_fqn_type(ext, &use_fact.target, Some(label), None) {
                PhpTypeLookup::NotFound => PhpTypeLookup::ExternalAlias,
                other => other,
            };
        }

        // 4. Same enclosing namespace (or global namespace if `enclosing_ns` is empty).
        let candidate_fqn = if enclosing_ns.is_empty() {
            trimmed.to_string()
        } else {
            format!("{enclosing_ns}\\{trimmed}")
        };
        self.lookup_php_fqn_type(ext, &candidate_fqn, None, Some(enclosing_ns.to_string()))
    }

    fn resolve_php_member_on_fqn(
        &self,
        ext: &Extraction,
        type_fqn: &str,
        member: &str,
    ) -> PhpVerdict {
        let Some(hits) = self
            .php_index
            .type_members
            .get(&(type_fqn.to_string(), member.to_string()))
        else {
            return PhpVerdict::PassThrough;
        };
        if hits.len() == 1 {
            let (file, qname, _) = &hits[0];
            let resolution = if file == &ext.file_path {
                Resolution::SameFile {
                    target_symbol: qname.clone(),
                    target_file: file.clone(),
                }
            } else {
                Resolution::ReceiverType {
                    target_symbol: qname.clone(),
                    target_file: file.clone(),
                    receiver_type: type_fqn.to_string(),
                }
            };
            PhpVerdict::Bind(resolution)
        } else if hits.len() > 1 {
            PhpVerdict::Ambiguous {
                reason: format!(
                    "ambiguous PHP member `{type_fqn}::{member}` ({} declarations)",
                    hits.len()
                ),
            }
        } else {
            PhpVerdict::PassThrough
        }
    }

    /// Whether every indexed declaration of `type_fqn` is an interface or a
    /// trait.
    fn php_fqn_is_protocol(&self, type_fqn: &str) -> bool {
        self.php_index.fqn_types.get(type_fqn).is_some_and(|hits| {
            !hits.is_empty()
                && hits
                    .iter()
                    .all(|(_, _, kind)| matches!(kind, SymbolKind::Interface | SymbolKind::Trait))
        })
    }

    /// Resolve a PHP `Type`, `Heritage`, `HeritageInterface`, or `Constructor`
    /// reference via [`PhpNamespaceIndex`] and per-file `use` aliases.
    pub(super) fn resolve_php_type_reference(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
    ) -> PhpVerdict {
        let written = reference.name.trim();
        if written.is_empty() {
            return PhpVerdict::PassThrough;
        }
        match self.resolve_php_type_in_scope(ext, reference.span.start_byte, written) {
            PhpTypeLookup::Bound { resolution, .. } => PhpVerdict::Bind(resolution),
            PhpTypeLookup::Ambiguous { reason } => PhpVerdict::Ambiguous { reason },
            PhpTypeLookup::ExternalAlias | PhpTypeLookup::NotFound => PhpVerdict::PassThrough,
        }
    }

    /// Resolve a method call on a PHP typed receiver (`$this->client->charge()`,
    /// `$client->charge()`) whose declared type is `written_type` (which may be
    /// an alias like `BillingClient`, a qualified name like `\Billing\Client` or
    /// `Sub\Client`, or a same-namespace class name).
    pub(super) fn resolve_php_method_on_type(
        &self,
        ext: &Extraction,
        byte: usize,
        written_type: &str,
        method_name: &str,
    ) -> PhpVerdict {
        match self.resolve_php_type_in_scope(ext, byte, written_type) {
            // A receiver typed by an interface or trait is a call through it:
            // `protocol_dispatch` (interface-only dispatch) owns that edge and
            // its implementor fan-out, so binding the interface's own
            // declaration here would cut the fan-out short.
            PhpTypeLookup::Bound { fqn, .. } if self.php_fqn_is_protocol(&fqn) => {
                PhpVerdict::PassThrough
            }
            PhpTypeLookup::Bound { fqn, .. } => {
                self.resolve_php_member_on_fqn(ext, &fqn, method_name)
            }
            PhpTypeLookup::Ambiguous { reason } => PhpVerdict::Ambiguous { reason },
            PhpTypeLookup::ExternalAlias | PhpTypeLookup::NotFound => PhpVerdict::PassThrough,
        }
    }

    /// Resolve a qualified PHP call:
    /// - `new \Billing\Client()` / `new Sub\Client()` (constructor with namespace receiver)
    /// - `\Acme\Core\helper()` (namespace-qualified function call)
    /// - `BillingClient::make()` / `Client::make()` (static method call on a class)
    pub(super) fn resolve_php_qualified_call(
        &self,
        ext: &Extraction,
        call: &ExtractedCall,
        recv: &str,
    ) -> PhpVerdict {
        // Instance receivers (`$this`, `$client`, `$this->client`) and class
        // keywords (`self`, `static`, `parent`) are handled by the typed /
        // implicit-receiver rungs, not here.
        if recv.starts_with('$') || matches!(recv, "self" | "static" | "parent") {
            return PhpVerdict::PassThrough;
        }
        let byte = call.span.start_byte;
        let is_constructor = ext.references.iter().any(|r| {
            r.kind == ReferenceKind::Constructor
                && call.span.start_byte <= r.span.start_byte
                && r.span.end_byte <= call.span.end_byte
                && r.name == call.callee_name
        });
        if is_constructor {
            let combined = format!("{recv}\\{}", call.callee_name);
            return match self.resolve_php_type_in_scope(ext, byte, &combined) {
                PhpTypeLookup::Bound { resolution, .. } => PhpVerdict::Bind(resolution),
                PhpTypeLookup::Ambiguous { reason } => PhpVerdict::Ambiguous { reason },
                PhpTypeLookup::ExternalAlias | PhpTypeLookup::NotFound => PhpVerdict::PassThrough,
            };
        }

        // Static method call on a class (`BillingClient::make()`, `Client::make()`).
        match self.resolve_php_type_in_scope(ext, byte, recv) {
            PhpTypeLookup::Bound { fqn, .. } => {
                let verdict = self.resolve_php_member_on_fqn(ext, &fqn, &call.callee_name);
                if !matches!(verdict, PhpVerdict::PassThrough) {
                    return verdict;
                }
            }
            PhpTypeLookup::Ambiguous { reason } => return PhpVerdict::Ambiguous { reason },
            PhpTypeLookup::ExternalAlias | PhpTypeLookup::NotFound => {}
        }

        // Namespace-qualified function call (`\Acme\Core\helper()` or `Sub\helper()`).
        let combined = normalize_php_name(&format!("{recv}\\{}", call.callee_name));
        let enclosing_ns = enclosing_php_namespace(ext, byte);
        let candidates: Vec<String> = if !enclosing_ns.is_empty() {
            vec![format!("{enclosing_ns}\\{combined}"), combined.clone()]
        } else {
            vec![combined.clone()]
        };
        for fqn in candidates {
            if let Some(hits) = self.php_index.fqn_functions.get(&fqn) {
                if hits.len() == 1 {
                    let (file, qname, _) = &hits[0];
                    let resolution = if file == &ext.file_path {
                        Resolution::SameFile {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                        }
                    } else {
                        Resolution::ImportScoped {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                            imported_from: fqn,
                        }
                    };
                    return PhpVerdict::Bind(resolution);
                }
                if hits.len() > 1 {
                    return PhpVerdict::Ambiguous {
                        reason: format!(
                            "ambiguous PHP function `{fqn}` ({} declarations)",
                            hits.len()
                        ),
                    };
                }
            }
        }

        PhpVerdict::PassThrough
    }

    /// Resolve a bare PHP call:
    /// - `new BillingClient()` / `new Client()` (constructor)
    /// - `aliased_fn()` / same-namespace `helper()` (function)
    pub(super) fn resolve_php_bare_call(
        &self,
        ext: &Extraction,
        call: &ExtractedCall,
    ) -> PhpVerdict {
        let byte = call.span.start_byte;
        let is_constructor = ext.references.iter().any(|r| {
            r.kind == ReferenceKind::Constructor
                && call.span.start_byte <= r.span.start_byte
                && r.span.end_byte <= call.span.end_byte
                && r.name == call.callee_name
        });
        if is_constructor {
            return match self.resolve_php_type_in_scope(ext, byte, &call.callee_name) {
                PhpTypeLookup::Bound { resolution, .. } => PhpVerdict::Bind(resolution),
                PhpTypeLookup::Ambiguous { reason } => PhpVerdict::Ambiguous { reason },
                PhpTypeLookup::ExternalAlias | PhpTypeLookup::NotFound => PhpVerdict::PassThrough,
            };
        }

        // Check `use function ...;` aliases first.
        let active_fn_uses = active_php_uses_at(ext, byte, PhpUseKind::Function);
        if let Some(use_fact) = active_fn_uses.iter().find(|u| u.alias == call.callee_name) {
            if let Some(hits) = self.php_index.fqn_functions.get(&use_fact.target) {
                if hits.len() == 1 {
                    let (file, qname, _) = &hits[0];
                    return PhpVerdict::Bind(Resolution::ImportScoped {
                        target_symbol: qname.clone(),
                        target_file: file.clone(),
                        imported_from: use_fact.target.clone(),
                    });
                }
                if hits.len() > 1 {
                    return PhpVerdict::Ambiguous {
                        reason: format!(
                            "ambiguous PHP function `{}` ({} declarations)",
                            use_fact.target,
                            hits.len()
                        ),
                    };
                }
            }
        }

        // Same-namespace function lookup.
        let enclosing_ns = enclosing_php_namespace(ext, byte);
        if !enclosing_ns.is_empty() {
            let fqn = format!("{enclosing_ns}\\{}", call.callee_name);
            if let Some(hits) = self.php_index.fqn_functions.get(&fqn) {
                if hits.len() == 1 {
                    let (file, qname, _) = &hits[0];
                    let resolution = if file == &ext.file_path {
                        Resolution::SameFile {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                        }
                    } else {
                        Resolution::SamePackage {
                            target_symbol: qname.clone(),
                            target_file: file.clone(),
                            package_name: enclosing_ns.to_string(),
                        }
                    };
                    return PhpVerdict::Bind(resolution);
                }
                if hits.len() > 1 {
                    return PhpVerdict::Ambiguous {
                        reason: format!(
                            "ambiguous PHP function `{fqn}` ({} declarations)",
                            hits.len()
                        ),
                    };
                }
            }
        }

        PhpVerdict::PassThrough
    }
}
