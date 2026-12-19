//! C++ `using` declarations/directives, namespace aliases, and enclosing-namespace
//! lookup (Track B2: `ft-b9d21ab4`, M2 + M3).
//!
//! Implements the compiler-probed C++ bare-name and qualified-name lookup rules
//! from `docs/devmap/design/cstyle-import-using-lookup-rules.md` (§2, §3, §4,
//! §6, §11):
//!
//! - **C-R1 (`using Q::N;`)**: binds indexed in-repo `Q::N`, or classifies
//!   external `Q` as `External` and blocks `UniqueGlobal 0.9` binding to an
//!   unrelated in-repo namesake.
//! - **C-R2 (`using namespace Q;`)**: injects `Q` into the nearest enclosing
//!   namespace containing both the directive and `Q` (LCP). External `Q` blocks
//!   `UniqueGlobal 0.9` for names with in-repo namesakes and abstains on
//!   competition with cross-file enclosing/global declarations; multiple
//!   competing in-repo namespaces abstain as ambiguous.
//! - **C-R3 (lexical hiding)**: innermost scope wins (block `using_declaration`,
//!   enclosing class members, enclosing namespace chain, global).
//! - **Namespace aliases (`namespace a = b::c;`)**: expands alias prefixes on
//!   qualified calls (`a::f()`, `a::S::m()`) and `using` targets.
//! - **Pre-M2 payloads (`!ext.cpp_using_extracted`)**: fails closed with an
//!   explicit unmodelled reason rather than fabricating `UniqueGlobal 0.9`.
//! - **No `using` evidence**: returns [`CppBareVerdict::Unmodelled`], leaving
//!   the existing global rung intact to protect ADL (`C9`) and transitive
//!   includes (`C11`).

use super::*;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CppSymbolEntry {
    file: String,
    qualified_name: String,
    kind: SymbolKind,
    /// True for TU-private `static` free functions and anonymous-namespace
    /// declarations (`namespace { ... }`), visible only inside `file`.
    tu_private: bool,
}

impl Fingerprint for CppSymbolEntry {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        self.file.fingerprint(h);
        self.qualified_name.fingerprint(h);
        self.kind.fingerprint(h);
        self.tu_private.fingerprint(h);
    }
}

/// Corpus-wide C++ namespace and symbol lookup index built during
/// [`Resolver::index_extractions`].
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CppIndex {
    /// Every non-anonymous `::`-joined namespace path declared anywhere in the
    /// indexed CStyle corpus (including prefixes: `"a::b"` inserts `"a"` and
    /// `"a::b"`).
    known_namespaces: TrackedSet<String>,
    /// Parent namespace path (`""` for global) -> inline child full namespace
    /// paths (`"foo::v1"`).
    inline_namespaces: TrackedMap<String, Vec<String>>,
    /// `(namespace_path, bare_name)` -> non-anonymous declarations directly
    /// visible in `namespace_path` (including inline children; TU-private
    /// `static` free functions are tagged via `tu_private`).
    ns_symbols: TrackedMap<(String, String), Vec<CppSymbolEntry>>,
    /// `(file_path, non_anon_enclosing_ns, bare_name)` -> TU-private
    /// anonymous-namespace declarations (`namespace { ... }`), kept separate
    /// from `ns_symbols` so they never collide with cross-file symbols in the
    /// enclosing named namespace or leak across translation units.
    anon_symbols: TrackedMap<(String, String, String), Vec<CppSymbolEntry>>,
    /// `(namespace_path, type_name, member_name)` -> class/struct methods
    /// reachable via `ns::Type::member()`.
    ns_type_members: TrackedMap<(String, String, String), Vec<(String, String)>>,
    /// Bare names of indexed CStyle types (`Class`/`Struct`/`Enum`/`Interface`),
    /// used to separate `Class::method` from out-of-line `ns::func` definitions.
    type_names: TrackedSet<String>,
    /// `(file, qualified_name)` of indexed CStyle types.
    type_identities: TrackedSet<(String, String)>,
}

impl Default for CppIndex {
    fn default() -> Self {
        Self {
            known_namespaces: TrackedSet::new(TableId::CppKnownNamespaces),
            inline_namespaces: TrackedMap::new(TableId::CppInlineNamespaces),
            ns_symbols: TrackedMap::new(TableId::CppNsSymbols),
            anon_symbols: TrackedMap::new(TableId::CppAnonSymbols),
            ns_type_members: TrackedMap::new(TableId::CppNsTypeMembers),
            type_names: TrackedSet::new(TableId::CppTypeNames),
            type_identities: TrackedSet::new(TableId::CppTypeIdentities),
        }
    }
}

impl CppIndex {
    pub(super) fn clear(&mut self) {
        self.known_namespaces.clear();
        self.inline_namespaces.clear();
        self.ns_symbols.clear();
        self.anon_symbols.clear();
        self.ns_type_members.clear();
        self.type_names.clear();
        self.type_identities.clear();
    }

    pub(super) fn write_fingerprints(&self, out: &mut deps::BucketMap) {
        self.known_namespaces.write_fingerprints(out);
        self.inline_namespaces.write_fingerprints(out);
        self.ns_symbols.write_fingerprints(out);
        self.anon_symbols.write_fingerprints(out);
        self.ns_type_members.write_fingerprints(out);
        self.type_names.write_fingerprints(out);
        self.type_identities.write_fingerprints(out);
    }
}

/// Verdict of C++ bare-name lookup before the `SameFile` / `UniqueGlobal` rungs.
pub(super) enum CppBareVerdict {
    /// Unambiguously bound by an in-repo `using`, enclosing class, or enclosing
    /// namespace declaration.
    Bind(Resolution),
    /// Blocked by an external `using` declaration or unindexed `using namespace`
    /// directive; must not fall through to `UniqueGlobal 0.9`.
    External { module: String, reason: String },
    /// Ambiguous or unindexed in-repo route; must not fall through to
    /// `UniqueGlobal 0.9`.
    Ambiguous {
        class: UnresolvedClass,
        reason: String,
    },
    /// Pre-M2 C++ payload (`!ext.cpp_using_extracted`); fails closed instead of
    /// silently assuming the file has zero `using` directives/declarations.
    PreM2Unmodelled { reason: String },
    /// No `using`/namespace evidence applies (e.g. ADL or transitive include);
    /// the existing global ladder runs unchanged (Fable amendment 3).
    Unmodelled,
}

/// Outcome of evaluating one `using Q::N;` declaration.
#[derive(Default)]
struct UsingDeclEval {
    in_repo_hits: Vec<(String, String)>,
    external: Option<(String, String)>,
    unindexed_in_repo: Option<(String, String)>,
}

/// Verdict of C++ qualified-call lookup (`ns::f()`, `alias::f()`, `::f()`,
/// `ns::S::m()`).
pub(super) enum CppQualifiedVerdict {
    Bind(Resolution),
    External {
        module: String,
        reason: String,
    },
    Ambiguous {
        reason: String,
    },
    Unresolved {
        reason: String,
    },
    /// Receiver is not a proven C++ namespace, alias, or global qualifier
    /// (e.g. a plain `Type::static_method()` or expression); fall through.
    Unmatched,
}

fn is_objc_selector_identity(identity: &str) -> bool {
    let tail = identity.rsplit("::").next().unwrap_or(identity);
    let leaf = tail.rsplit('.').next().unwrap_or(tail);
    leaf.starts_with('-') || leaf.starts_with('+')
}

/// Whether `path` is a C/C++/CUDA header file (`.h`/`.hh`/`.hpp`/`.hxx`/`.cuh`).
pub(super) fn is_cpp_header_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    matches!(
        lower.rsplit_once('.').map(|(_, ext)| ext),
        Some("h" | "hh" | "hpp" | "hxx" | "cuh")
    )
}

/// Whether `path` is a C/C++/Objective-C/CUDA non-header implementation file
/// (`.cpp`/`.cc`/`.cxx`/`.C`/`.c`/`.m`/`.mm`/`.cu`).
pub(super) fn is_cpp_impl_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    matches!(
        lower.rsplit_once('.').map(|(_, ext)| ext),
        Some("cpp" | "cc" | "cxx" | "c" | "m" | "mm" | "cu")
    )
}

/// Within a single `(namespace, name)` bucket, when header declaration(s)
/// coexist with a unique non-header implementation definition (e.g.
/// `mlx/ops.h::mlx.core.zeros` + `mlx/ops.cpp::mlx.core.zeros`), prefer the
/// unique implementation definition. Multi-definition collisions (2+ `.cpp`
/// files, or 2+ headers with no unique `.cpp` definition) remain ambiguous.
fn prefer_unique_cpp_impl_over_headers(hits: Vec<(String, String)>) -> Vec<(String, String)> {
    if hits.len() <= 1 {
        return hits;
    }
    let impls: Vec<(String, String)> = hits
        .iter()
        .filter(|(file, _)| !is_cpp_header_file(file))
        .cloned()
        .collect();
    if hits.len() > impls.len() && impls.len() == 1 {
        impls
    } else {
        hits
    }
}

/// Whether `ext` is a C++ / CUDA / Metal / Objective-C++ file governed by C++
/// `using` and namespace lookup rules. Plain C (`.c`, C-parsed `.h`) and pure
/// Objective-C (`.m`) return `false`.
pub(super) fn is_cpp_extraction(ext: &Extraction) -> bool {
    let code_lang = devmap_extract::model::code_language_of(&ext.language, &ext.engine);
    matches!(code_lang, "cpp" | "cuda" | "metal") || ext.file_path.ends_with(".mm")
}

/// Strip template argument lists (`<...>`) from a single C++ scope segment
/// (e.g. `Vec<int>` -> `Vec`).
fn strip_template_args(seg: &str) -> &str {
    seg.split('<').next().unwrap_or(seg).trim()
}

/// Longest common prefix of two namespace segment slices (C-R2: nearest
/// enclosing namespace containing both the directive and its target).
fn longest_common_prefix(a: &[String], b: &[String]) -> Vec<String> {
    a.iter()
        .zip(b.iter())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x.clone())
        .collect()
}

fn non_anon_segments(path: &[String]) -> Vec<String> {
    path.iter()
        .filter(|seg| seg.as_str() != "anon")
        .cloned()
        .collect()
}

fn format_qualified(ns: &str, member: &str) -> String {
    if ns.is_empty() {
        format!("::{member}")
    } else {
        format!("{ns}::{member}")
    }
}

/// Parse a `::`-separated C++ qualifier receiver (`"a::b"`, `"::ext"`, `"::"`,
/// `"alias"`). Returns `None` if the receiver contains expression syntax
/// (`.`, `(`, `[`, whitespace, operators) rather than a scope path.
fn parse_cpp_qualifier(recv: &str) -> Option<(bool, Vec<String>)> {
    let trimmed = recv.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "::" {
        return Some((true, Vec::new()));
    }
    let (leading_global, rest) = match trimmed.strip_prefix("::") {
        Some(after) => (true, after),
        None => (false, trimmed),
    };
    let mut segments = Vec::new();
    for raw in rest.split("::") {
        let seg = strip_template_args(raw);
        if seg.is_empty()
            || !seg
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            return None;
        }
        segments.push(seg.to_string());
    }
    (!segments.is_empty()).then_some((leading_global, segments))
}

impl Resolver {
    /// Populate [`Resolver::cpp_index`] from all indexed CStyle extractions.
    pub(super) fn index_cpp_extractions(&mut self, extractions: &[Extraction]) {
        self.cpp_index.clear();

        // Pass 1: discover every declared C++ namespace, inline namespace, and
        // CStyle type across the corpus.
        for ext in extractions {
            if LangFamily::from_lang(&ext.language) != LangFamily::CStyle {
                continue;
            }
            for scope in &ext.cpp_namespace_scopes {
                let clean = non_anon_segments(&scope.path);
                if !clean.is_empty() {
                    for depth in 1..=clean.len() {
                        self.cpp_index
                            .known_namespaces
                            .insert(clean[..depth].join("::"));
                    }
                    if scope.is_inline && !scope.is_anonymous {
                        let parent = clean[..clean.len() - 1].join("::");
                        let full = clean.join("::");
                        let children = self.cpp_index.inline_namespaces.entry(parent).or_default();
                        if !children.contains(&full) {
                            children.push(full);
                        }
                    }
                }
            }
            for sym in &ext.symbols {
                if matches!(
                    sym.kind,
                    SymbolKind::Class
                        | SymbolKind::Struct
                        | SymbolKind::Enum
                        | SymbolKind::Interface
                ) {
                    self.cpp_index.type_names.insert(sym.name.clone());
                    self.cpp_index
                        .type_identities
                        .insert((ext.file_path.clone(), sym.qualified_name.clone()));
                }
            }
        }

        // Pass 2: index symbols into `(namespace_path, name)` and
        // `(namespace_path, type_name, member_name)`.
        for ext in extractions {
            if LangFamily::from_lang(&ext.language) != LangFamily::CStyle {
                continue;
            }
            let file_names: BTreeSet<&str> = ext
                .symbols
                .iter()
                .map(|symbol| symbol.qualified_name.as_str())
                .collect();

            for sym in &ext.symbols {
                if sym.kind == SymbolKind::File {
                    continue;
                }
                let identity =
                    devmap_extract::model::cfg_canonical(sym.qualified_name.as_str(), &file_names)
                        .to_string();
                let is_tu_static = self
                    .unexported_symbols
                    .contains(&(ext.file_path.clone(), identity.clone()));

                let scope_opt = ext.cpp_namespace_at(sym.span.start_byte);
                let (ns_segs, is_anon) = match scope_opt {
                    Some(scope) => (
                        non_anon_segments(&scope.path),
                        scope.is_anonymous || scope.path.iter().any(|seg| seg == "anon"),
                    ),
                    None => (Vec::new(), false),
                };
                let tu_private = is_tu_static || is_anon;

                // Collect every inline-propagated enclosing namespace path for
                // this symbol (e.g. `foo::v1` also registers in `foo` when `v1`
                // is `inline namespace v1`).
                let visible_ns_paths = |base_segs: &[String]| -> Vec<String> {
                    let mut paths = vec![base_segs.join("::")];
                    let mut cur = base_segs.to_vec();
                    while !cur.is_empty() {
                        let full = cur.join("::");
                        let parent = cur[..cur.len() - 1].join("::");
                        let is_inline = self
                            .cpp_index
                            .inline_namespaces
                            .get(&parent)
                            .is_some_and(|children| children.contains(&full));
                        if is_inline {
                            if !paths.contains(&parent) {
                                paths.push(parent);
                            }
                            cur.pop();
                        } else {
                            break;
                        }
                    }
                    paths
                };

                if sym.kind == SymbolKind::Method {
                    let parent_sym = sym.parent_symbol.as_deref().unwrap_or(&ext.file_path);
                    let parent_tail = parent_sym
                        .strip_prefix(&format!("{}::", ext.file_path))
                        .unwrap_or(parent_sym);
                    let parent_as_ns = parent_tail.replace('.', "::");
                    let parent_is_known_type = self
                        .cpp_index
                        .type_identities
                        .contains(&(ext.file_path.clone(), parent_sym.to_string()))
                        || parent_tail
                            .rsplit('.')
                            .next()
                            .is_some_and(|leaf| self.cpp_index.type_names.contains(leaf));

                    // Out-of-line namespace function `int mylib::trimx(int v) {}`
                    // parses with `owner = "mylib"` (`SymbolKind::Method`) when
                    // `mylib` is a namespace rather than a class.
                    if !parent_is_known_type
                        && self.cpp_index.known_namespaces.contains(&parent_as_ns)
                    {
                        let mut full_segs = ns_segs.clone();
                        for seg in parent_tail.split('.') {
                            if seg != "anon" && !seg.is_empty() {
                                full_segs.push(seg.to_string());
                            }
                        }
                        // If `parent_tail` already includes `ns_segs` (as
                        // `Declaration::parent_symbol` emits `ns.owner`), use
                        // `parent_tail` directly.
                        let target_segs: Vec<String> = parent_tail
                            .split('.')
                            .filter(|seg| !seg.is_empty() && *seg != "anon")
                            .map(str::to_string)
                            .collect();
                        let use_segs = if self
                            .cpp_index
                            .known_namespaces
                            .contains(&target_segs.join("::"))
                        {
                            target_segs
                        } else {
                            full_segs
                        };
                        for ns_path in visible_ns_paths(&use_segs) {
                            let entries = self
                                .cpp_index
                                .ns_symbols
                                .entry((ns_path, sym.name.clone()))
                                .or_default();
                            if !entries
                                .iter()
                                .any(|e| e.file == ext.file_path && e.qualified_name == identity)
                            {
                                entries.push(CppSymbolEntry {
                                    file: ext.file_path.clone(),
                                    qualified_name: identity.clone(),
                                    kind: SymbolKind::Function,
                                    tu_private,
                                });
                            }
                        }
                    } else if let Some(type_name) = parent_tail.rsplit('.').next() {
                        let type_ns_segs: Vec<String> = match parent_tail.rsplit_once('.') {
                            Some((prefix, _)) => prefix
                                .split('.')
                                .filter(|seg| !seg.is_empty() && *seg != "anon")
                                .map(str::to_string)
                                .collect(),
                            None => ns_segs.clone(),
                        };
                        for ns_path in visible_ns_paths(&type_ns_segs) {
                            let members = self
                                .cpp_index
                                .ns_type_members
                                .entry((ns_path, type_name.to_string(), sym.name.clone()))
                                .or_default();
                            let entry = (ext.file_path.clone(), identity.clone());
                            if !members.contains(&entry) {
                                members.push(entry);
                            }
                        }
                    }
                } else if is_anon {
                    for ns_path in visible_ns_paths(&ns_segs) {
                        let entries = self
                            .cpp_index
                            .anon_symbols
                            .entry((ext.file_path.clone(), ns_path, sym.name.clone()))
                            .or_default();
                        if !entries
                            .iter()
                            .any(|e| e.file == ext.file_path && e.qualified_name == identity)
                        {
                            entries.push(CppSymbolEntry {
                                file: ext.file_path.clone(),
                                qualified_name: identity.clone(),
                                kind: sym.kind,
                                tu_private: true,
                            });
                        }
                    }
                } else {
                    for ns_path in visible_ns_paths(&ns_segs) {
                        let entries = self
                            .cpp_index
                            .ns_symbols
                            .entry((ns_path, sym.name.clone()))
                            .or_default();
                        if !entries
                            .iter()
                            .any(|e| e.file == ext.file_path && e.qualified_name == identity)
                        {
                            entries.push(CppSymbolEntry {
                                file: ext.file_path.clone(),
                                qualified_name: identity.clone(),
                                kind: sym.kind,
                                tu_private,
                            });
                        }
                    }
                }
            }
        }
    }

    /// Active C++ `using` / `namespace alias` facts at `call_byte` in `ext`.
    fn cpp_active_usings_at(ext: &Extraction, call_byte: usize) -> Vec<&CppUsingFact> {
        ext.cpp_usings
            .iter()
            .filter(|u| {
                u.scope_span.start_byte <= call_byte
                    && call_byte <= u.scope_span.end_byte
                    && (u.in_class_scope || u.start_byte < call_byte)
            })
            .collect()
    }

    /// Enclosing non-anonymous namespace segments at a C++ call/reference site.
    fn cpp_caller_namespace_at(
        &self,
        ext: &Extraction,
        site_byte: usize,
        caller_symbol: Option<&str>,
    ) -> Vec<String> {
        if let Some(scope) = ext.cpp_namespace_at(site_byte) {
            let clean = non_anon_segments(&scope.path);
            if !clean.is_empty() {
                return clean;
            }
        }
        // Out-of-line definition at file scope: `void a::S::m() { f(); }` or
        // `int mylib::g() { f(); }`.
        if let Some(caller) = caller_symbol {
            let tail = caller
                .strip_prefix(&format!("{}::", ext.file_path))
                .unwrap_or(caller);
            let parts: Vec<&str> = tail.split('.').collect();
            if parts.len() >= 2 {
                for prefix_len in (1..parts.len()).rev() {
                    let candidate = parts[..prefix_len].join("::");
                    if self.cpp_index.known_namespaces.contains(&candidate) {
                        return parts[..prefix_len]
                            .iter()
                            .map(|s| (*s).to_string())
                            .collect();
                    }
                }
            }
        }
        Vec::new()
    }

    /// Expand a leading `namespace alias = ...` segment if active at `site_byte`.
    /// Each chained hop resolves at the preceding alias's own `start_byte` so an
    /// inner shadowing alias cannot hijack an outer alias definition.
    /// Returns `(leading_global, expanded_segments, alias_name_if_expanded)`.
    fn cpp_expand_namespace_alias(
        &self,
        ext: &Extraction,
        site_byte: usize,
        mut leading_global: bool,
        mut segments: Vec<String>,
    ) -> (bool, Vec<String>, Option<String>) {
        let mut cur_byte = site_byte;
        let mut expanded_alias: Option<String> = None;
        for _ in 0..8 {
            if leading_global || segments.is_empty() {
                break;
            }
            let active = Self::cpp_active_usings_at(ext, cur_byte);
            let head = &segments[0];
            // Pick innermost lexical scope; within the same scope pick the
            // latest declaration preceding `cur_byte`.
            let found = active
                .iter()
                .copied()
                .filter(|u| {
                    u.kind == CppUsingKind::NamespaceAlias
                        && u.local_name.as_deref() == Some(head.as_str())
                })
                .min_by_key(|u| {
                    (
                        u.scope_span.end_byte - u.scope_span.start_byte,
                        usize::MAX - u.start_byte,
                    )
                });
            let Some(alias) = found else {
                break;
            };
            if expanded_alias.is_none() {
                expanded_alias = Some(head.clone());
            }
            let rest = segments.split_off(1);
            let (resolved_base, in_repo) = self.cpp_resolve_namespace_path(
                &non_anon_segments(&alias.enclosing_namespace),
                alias.leading_global,
                &alias.target_path,
            );
            let mut next: Vec<String> = if in_repo && !resolved_base.is_empty() {
                leading_global = true;
                resolved_base.split("::").map(str::to_string).collect()
            } else {
                leading_global = alias.leading_global;
                alias.target_path.clone()
            };
            next.extend(rest);
            segments = next;
            cur_byte = alias.start_byte;
        }
        (leading_global, segments, expanded_alias)
    }

    /// Resolve a namespace segment slice against `enclosing_ns` (unless
    /// `leading_global` is set), returning `(canonical_ns, is_in_repo)`.
    fn cpp_resolve_namespace_path(
        &self,
        enclosing_ns: &[String],
        leading_global: bool,
        ns_segments: &[String],
    ) -> (String, bool) {
        if ns_segments.is_empty() {
            return (String::new(), true);
        }
        if !leading_global {
            for depth in (1..=enclosing_ns.len()).rev() {
                let mut combined = enclosing_ns[..depth].to_vec();
                combined.extend(ns_segments.iter().cloned());
                let candidate = combined.join("::");
                if self.cpp_index.known_namespaces.contains(&candidate) {
                    return (candidate, true);
                }
            }
        }
        let global_candidate = ns_segments.join("::");
        let in_repo = self.cpp_index.known_namespaces.contains(&global_candidate);
        (global_candidate, in_repo)
    }

    /// Lookup visible callable/type targets in `ns_path` for `name`.
    pub(super) fn cpp_ns_call_targets(
        &self,
        caller_file: &str,
        ns_path: &str,
        name: &str,
    ) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .cpp_index
            .ns_symbols
            .get(&(ns_path.to_string(), name.to_string()))
            .into_iter()
            .flatten()
            .filter(|entry| {
                (!entry.tu_private || entry.file == caller_file)
                    && !Self::never_a_call_target(LangFamily::CStyle, entry.kind)
            })
            .map(|entry| (entry.file.clone(), entry.qualified_name.clone()))
            .collect();
        out.sort();
        out.dedup();
        prefer_unique_cpp_impl_over_headers(out)
    }

    /// Lookup TU-private anonymous-namespace targets declared in `caller_file`
    /// under `ns_path` for `name`.
    fn cpp_anon_call_targets(
        &self,
        caller_file: &str,
        ns_path: &str,
        name: &str,
    ) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .cpp_index
            .anon_symbols
            .get(&(
                caller_file.to_string(),
                ns_path.to_string(),
                name.to_string(),
            ))
            .into_iter()
            .flatten()
            .filter(|entry| !Self::never_a_call_target(LangFamily::CStyle, entry.kind))
            .map(|entry| (entry.file.clone(), entry.qualified_name.clone()))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Evaluate a single `using Q::N;` declaration fact.
    /// Namespace aliases inside `Q` are expanded at `fact.start_byte` (the
    /// point of the `using` declaration), never at a later call site.
    fn cpp_eval_using_declaration(&self, ext: &Extraction, fact: &CppUsingFact) -> UsingDeclEval {
        let Some((member, ns_raw)) = fact.target_path.split_last() else {
            return UsingDeclEval::default();
        };
        if ns_raw.is_empty() {
            // `using ::trimx;` -> global namespace
            let hits = self.cpp_ns_call_targets(&ext.file_path, "", member);
            if hits.is_empty() {
                return UsingDeclEval {
                    unindexed_in_repo: Some((format!("::{member}"), "::".to_string())),
                    ..UsingDeclEval::default()
                };
            }
            return UsingDeclEval {
                in_repo_hits: hits,
                ..UsingDeclEval::default()
            };
        }
        let (leading_global, expanded_ns, _) = self.cpp_expand_namespace_alias(
            ext,
            fact.start_byte,
            fact.leading_global,
            ns_raw.to_vec(),
        );
        let encl = non_anon_segments(&fact.enclosing_namespace);
        let (resolved_ns, is_in_repo) =
            self.cpp_resolve_namespace_path(&encl, leading_global, &expanded_ns);
        let qualified = format_qualified(&resolved_ns, member);
        if !is_in_repo {
            // Check if `ns_raw` actually names an in-repo class (e.g.
            // `using Base::f;` in a class body).
            if fact.in_class_scope {
                if let Some((type_name, type_ns_raw)) = expanded_ns.split_last() {
                    let (type_ns, _) =
                        self.cpp_resolve_namespace_path(&encl, leading_global, type_ns_raw);
                    if let Some(members) = self.cpp_index.ns_type_members.get(&(
                        type_ns,
                        type_name.clone(),
                        member.clone(),
                    )) {
                        return UsingDeclEval {
                            in_repo_hits: members.clone(),
                            ..UsingDeclEval::default()
                        };
                    }
                }
            }
            return UsingDeclEval {
                external: Some((qualified, resolved_ns)),
                ..UsingDeclEval::default()
            };
        }
        let hits = self.cpp_ns_call_targets(&ext.file_path, &resolved_ns, member);
        if hits.is_empty() {
            UsingDeclEval {
                unindexed_in_repo: Some((qualified, resolved_ns)),
                ..UsingDeclEval::default()
            }
        } else {
            UsingDeclEval {
                in_repo_hits: hits,
                ..UsingDeclEval::default()
            }
        }
    }

    /// Evaluate a C++ bare call (`receiver_expr.is_none()`), walking lexical
    /// scopes from innermost to outermost per C-R1..C-R5.
    pub(super) fn resolve_cpp_bare_call(
        &self,
        ext: &Extraction,
        call: &ExtractedCall,
    ) -> CppBareVerdict {
        if !ext.cpp_using_extracted {
            return CppBareVerdict::PreM2Unmodelled {
                reason: "cpp: pre-M2 extraction lacks using/namespace tables (unmodelled)"
                    .to_string(),
            };
        }

        let callee = call.callee_name.as_str();
        let site_byte = call.span.start_byte;

        // A local variable / parameter in scope shadows functions and `using`
        // declarations (C-R3); leave it to the normal `LocalBinding` path.
        if ext.local_binding_at(site_byte, callee).is_some()
            || call
                .caller_symbol
                .as_deref()
                .is_some_and(|caller| self.scope_declares_local(&ext.file_path, caller, callee))
        {
            return CppBareVerdict::Unmodelled;
        }

        let active = Self::cpp_active_usings_at(ext, site_byte);

        // Identify the enclosing callable's span (if inside a function/method)
        // so we can separate block-scope `using` declarations inside the
        // function from namespace/file-scope ones outside it.
        let caller_span: Option<(usize, usize)> = call.caller_symbol.as_deref().and_then(|csym| {
            ext.symbols
                .iter()
                .find(|s| {
                    s.qualified_name == csym
                        && matches!(s.kind, SymbolKind::Function | SymbolKind::Method)
                        && s.span.start_byte <= site_byte
                        && site_byte <= s.span.end_byte
                })
                .map(|s| (s.span.start_byte, s.span.end_byte))
        });

        let is_block_using = |u: &CppUsingFact| -> bool {
            !u.in_class_scope
                && caller_span.is_some_and(|(cs, ce)| {
                    u.scope_span.start_byte >= cs && u.scope_span.end_byte <= ce
                })
        };

        // 1. Block-scope `using_declaration`s (innermost block first — C-R3, C7).
        let block_decls: Vec<&CppUsingFact> = active
            .iter()
            .copied()
            .filter(|u| {
                u.kind == CppUsingKind::Declaration
                    && u.local_name.as_deref() == Some(callee)
                    && is_block_using(u)
            })
            .collect();
        if let Some(min_width) = block_decls
            .iter()
            .map(|u| u.scope_span.end_byte - u.scope_span.start_byte)
            .min()
        {
            let innermost: Vec<&CppUsingFact> = block_decls
                .into_iter()
                .filter(|u| u.scope_span.end_byte - u.scope_span.start_byte == min_width)
                .collect();
            return self.cpp_verdict_from_using_decls(ext, callee, &innermost);
        }

        // 2. Enclosing class/struct members (C-R3, C8): a member of the
        // enclosing class (or its base class) hides outer `using` declarations.
        // Skip Objective-C selector methods (`T.-x` / `T.+x` in `.mm` files),
        // which never have C++ implicit-`this` bare dispatch.
        if let Some(caller) = call
            .caller_symbol
            .as_deref()
            .filter(|c| !is_objc_selector_identity(c))
        {
            if self
                .self_type_at(&ext.file_path, LangFamily::CStyle, caller)
                .is_some()
            {
                if let Some(answer) = self.implicit_receiver_target(
                    &ext.file_path,
                    LangFamily::CStyle,
                    caller,
                    callee,
                    call.span.start_byte,
                ) {
                    match answer {
                        ImplicitReceiverAnswer::Unique {
                            target_file,
                            target_symbol,
                            receiver_type,
                        } if !is_objc_selector_identity(&target_symbol) => {
                            let res = if target_file == ext.file_path {
                                Resolution::SameFile {
                                    target_symbol,
                                    target_file,
                                }
                            } else {
                                Resolution::ReceiverType {
                                    target_symbol,
                                    target_file,
                                    receiver_type,
                                }
                            };
                            return CppBareVerdict::Bind(res);
                        }
                        ImplicitReceiverAnswer::Unique { .. } => {}
                        ImplicitReceiverAnswer::VirtualOverride => {
                            return CppBareVerdict::Ambiguous {
                                class: UnresolvedClass::Unresolved,
                                reason:
                                    "cpp: implicit-this member is overridden by an indexed subclass"
                                        .to_string(),
                            };
                        }
                        ImplicitReceiverAnswer::HeritageCap(reason) => {
                            return CppBareVerdict::Ambiguous {
                                class: UnresolvedClass::Unresolved,
                                reason,
                            };
                        }
                    }
                }
                // Class-scope `using Base::f;` when `Base` is external or
                // unindexed.
                let class_decls: Vec<&CppUsingFact> = active
                    .iter()
                    .copied()
                    .filter(|u| {
                        u.in_class_scope
                            && u.kind == CppUsingKind::Declaration
                            && u.local_name.as_deref() == Some(callee)
                    })
                    .collect();
                if !class_decls.is_empty() {
                    return self.cpp_verdict_from_using_decls(ext, callee, &class_decls);
                }
            }
        }

        // 3. Enclosing namespace chain from innermost to global `""` (C-R1,
        // C-R2, C-R3, C5, C6).
        let caller_ns = self.cpp_caller_namespace_at(ext, site_byte, call.caller_symbol.as_deref());

        // Pre-resolve active `using namespace Q;` directives with their LCP
        // injection namespace (C-R2). Expand any namespace alias at the
        // directive's own declaration site (`u.start_byte`), not the later
        // call site, so inner block aliases never rewrite an outer directive.
        let resolved_directives: Vec<(Vec<String>, String, bool)> = active
            .iter()
            .copied()
            .filter(|u| u.kind == CppUsingKind::Directive && !u.in_class_scope)
            .map(|u| {
                let encl = non_anon_segments(&u.enclosing_namespace);
                let (leading_global, expanded, _) = self.cpp_expand_namespace_alias(
                    ext,
                    u.start_byte,
                    u.leading_global,
                    u.target_path.clone(),
                );
                let (resolved_q, is_in_repo) =
                    self.cpp_resolve_namespace_path(&encl, leading_global, &expanded);
                let q_segs: Vec<String> = if resolved_q.is_empty() {
                    Vec::new()
                } else {
                    resolved_q.split("::").map(str::to_string).collect()
                };
                let lcp = longest_common_prefix(&encl, &q_segs);
                (lcp, resolved_q, is_in_repo)
            })
            .collect();

        for depth in (0..=caller_ns.len()).rev() {
            let ns_segs = &caller_ns[..depth];
            let ns_str = ns_segs.join("::");

            // (a) Direct declarations in this namespace, plus TU-private
            // anonymous-namespace declarations in the caller's file at this
            // enclosing namespace level.
            let direct_hits = self.cpp_ns_call_targets(&ext.file_path, &ns_str, callee);
            let anon_hits = self.cpp_anon_call_targets(&ext.file_path, &ns_str, callee);

            // (b) Namespace/file-scope `using_declaration`s at this level.
            let mut using_decl_hits: Vec<(String, String)> = Vec::new();
            let mut using_decl_source: Option<String> = None;
            let mut external_decls: Vec<(String, String)> = Vec::new();
            let mut unindexed_decls: Vec<(String, String)> = Vec::new();

            for u in active.iter().copied().filter(|u| {
                u.kind == CppUsingKind::Declaration
                    && !u.in_class_scope
                    && !is_block_using(u)
                    && u.local_name.as_deref() == Some(callee)
                    && non_anon_segments(&u.enclosing_namespace) == ns_segs
            }) {
                let eval = self.cpp_eval_using_declaration(ext, u);
                if !eval.in_repo_hits.is_empty() && using_decl_source.is_none() {
                    using_decl_source = Some(u.target_path.join("::"));
                }
                using_decl_hits.extend(eval.in_repo_hits);
                if let Some(ext_pair) = eval.external {
                    external_decls.push(ext_pair);
                }
                if let Some(unidx_pair) = eval.unindexed_in_repo {
                    unindexed_decls.push(unidx_pair);
                }
            }

            // (c) `using namespace Q;` directives injected at this level (LCP == ns_segs).
            let mut directive_hits: Vec<(String, String)> = Vec::new();
            let mut directive_source: Option<String> = None;
            let mut external_directives: Vec<String> = Vec::new();

            for (lcp, resolved_q, is_in_repo) in &resolved_directives {
                if lcp.as_slice() != ns_segs {
                    continue;
                }
                if *is_in_repo {
                    let hits = self.cpp_ns_call_targets(&ext.file_path, resolved_q, callee);
                    if !hits.is_empty() && directive_source.is_none() {
                        directive_source = Some(resolved_q.clone());
                    }
                    directive_hits.extend(hits);
                } else if !external_directives.contains(resolved_q) {
                    external_directives.push(resolved_q.clone());
                }
            }

            let mut all_hits: Vec<(String, String)> = Vec::new();
            all_hits.extend(direct_hits.iter().cloned());
            all_hits.extend(anon_hits.iter().cloned());
            all_hits.extend(using_decl_hits.iter().cloned());
            all_hits.extend(directive_hits.iter().cloned());
            all_hits.sort();
            all_hits.dedup();

            // When no explicit `using` declaration or in-repo directive
            // participates at this level, a unique same-file declaration (an
            // anonymous-namespace helper or a same-file `static`/helper) wins
            // over cross-file ambiguity (`SameFile`).
            let no_using_override = external_decls.is_empty()
                && unindexed_decls.is_empty()
                && using_decl_hits.is_empty()
                && directive_hits.is_empty();
            let unique_same_file_target = if no_using_override {
                let same_file_direct: Vec<(String, String)> = direct_hits
                    .iter()
                    .filter(|(file, _)| file == &ext.file_path)
                    .cloned()
                    .collect();
                if anon_hits.len() == 1 && same_file_direct.is_empty() {
                    Some(anon_hits[0].clone())
                } else if anon_hits.is_empty() && same_file_direct.len() == 1 {
                    Some(same_file_direct[0].clone())
                } else {
                    None
                }
            } else {
                None
            };

            // 1. External `using_declaration` (C1 / C1b / ks2/cpp4).
            if let Some((qualified, ext_ns)) = external_decls.first() {
                if all_hits.is_empty() {
                    return CppBareVerdict::External {
                        module: qualified.clone(),
                        reason: format!(
                            "cpp: using-declaration names external namespace \"{ext_ns}\""
                        ),
                    };
                }
                return CppBareVerdict::Ambiguous {
                    class: UnresolvedClass::Unresolved,
                    reason: format!(
                        "cpp: ambiguous between external using-declaration \"{qualified}\" and in-repo declaration"
                    ),
                };
            }

            // 2. In-repo `using_declaration` whose target symbol was not indexed.
            if let Some((qualified, target_ns)) = unindexed_decls.first() {
                if all_hits.is_empty() {
                    return CppBareVerdict::Ambiguous {
                        class: UnresolvedClass::Unresolved,
                        reason: format!(
                            "cpp: using-declaration \"{qualified}\" names unindexed symbol in namespace \"{target_ns}\""
                        ),
                    };
                }
            }

            // 3. Active external `using namespace ext;` at this scope (C3, C3b, C4, C6).
            if let Some(ext_ns) = external_directives.first() {
                // In a compiling C++/Metal TU (`using namespace std;` /
                // `using namespace metal;`), a function defined directly in
                // this very file at this scope does not conflict with the
                // external namespace (else the TU would not compile).
                if let Some((target_file, target_symbol)) = unique_same_file_target {
                    return CppBareVerdict::Bind(Resolution::SameFile {
                        target_symbol,
                        target_file,
                    });
                }
                if !all_hits.is_empty() {
                    return CppBareVerdict::Ambiguous {
                        class: UnresolvedClass::Unresolved,
                        reason: format!(
                            "cpp: ambiguous between using-directive on unindexed namespace \"{ext_ns}\" and enclosing/global declaration"
                        ),
                    };
                }
                if self.family_declares(LangFamily::CStyle, callee)
                    && !crate::builtins::is_builtin(LangFamily::CStyle, callee)
                {
                    return CppBareVerdict::External {
                        module: ext_ns.clone(),
                        reason: format!(
                            "cpp: using-directive on unindexed namespace \"{ext_ns}\" may supply \"{callee}\" (unmodelled)"
                        ),
                    };
                }
                // No in-repo namesake exists (or it's a C/C++ builtin): nothing
                // to protect from `UniqueGlobal`.
                continue;
            }

            // 4. In-repo hits found at this namespace level.
            if !all_hits.is_empty() {
                if let Some((target_file, target_symbol)) = unique_same_file_target {
                    return CppBareVerdict::Bind(Resolution::SameFile {
                        target_symbol,
                        target_file,
                    });
                }
                if all_hits.len() == 1 {
                    let (target_file, target_symbol) = all_hits.into_iter().next().unwrap();
                    let via_using = !using_decl_hits.is_empty() || !directive_hits.is_empty();
                    if via_using {
                        let res = if target_file == ext.file_path {
                            Resolution::SameFile {
                                target_symbol,
                                target_file,
                            }
                        } else {
                            Resolution::ImportScoped {
                                target_symbol,
                                target_file,
                                imported_from: using_decl_source
                                    .or(directive_source)
                                    .unwrap_or_else(|| callee.to_string()),
                            }
                        };
                        return CppBareVerdict::Bind(res);
                    }
                    if !ns_segs.is_empty() {
                        // Enclosing namespace match (C5 / same-namespace
                        // preference over unrelated namespaces).
                        let res = if target_file == ext.file_path {
                            Resolution::SameFile {
                                target_symbol,
                                target_file,
                            }
                        } else {
                            Resolution::SamePackage {
                                target_symbol,
                                target_file,
                                package_name: ns_str,
                            }
                        };
                        return CppBareVerdict::Bind(res);
                    }
                    // Global scope with no `using` involved: bind same-file
                    // directly, and leave cross-file globals (`C11` / `b6`) to
                    // the existing global rung (`UniqueGlobal 0.9`) unchanged.
                    if target_file == ext.file_path {
                        return CppBareVerdict::Bind(Resolution::SameFile {
                            target_symbol,
                            target_file,
                        });
                    }
                    return CppBareVerdict::Unmodelled;
                }
                return CppBareVerdict::Ambiguous {
                    class: UnresolvedClass::Unresolved,
                    reason: format!(
                        "cpp: ambiguous call to \"{callee}\" ({} candidates in scope)",
                        all_hits.len()
                    ),
                };
            }
        }

        // No `using` or enclosing-namespace evidence matched: stay `Unmodelled`
        // so ADL (`C9`) and transitive includes (`C11`) keep working.
        CppBareVerdict::Unmodelled
    }

    fn cpp_verdict_from_using_decls(
        &self,
        ext: &Extraction,
        callee: &str,
        decls: &[&CppUsingFact],
    ) -> CppBareVerdict {
        let mut hits: Vec<(String, String)> = Vec::new();
        let mut source_label: Option<String> = None;
        let mut external_decls: Vec<(String, String)> = Vec::new();
        let mut unindexed_decls: Vec<(String, String)> = Vec::new();

        for fact in decls {
            let eval = self.cpp_eval_using_declaration(ext, fact);
            if !eval.in_repo_hits.is_empty() && source_label.is_none() {
                source_label = Some(fact.target_path.join("::"));
            }
            hits.extend(eval.in_repo_hits);
            if let Some(e) = eval.external {
                external_decls.push(e);
            }
            if let Some(u) = eval.unindexed_in_repo {
                unindexed_decls.push(u);
            }
        }
        hits.sort();
        hits.dedup();

        if let Some((qualified, ext_ns)) = external_decls.first() {
            if hits.is_empty() {
                return CppBareVerdict::External {
                    module: qualified.clone(),
                    reason: format!("cpp: using-declaration names external namespace \"{ext_ns}\""),
                };
            }
            return CppBareVerdict::Ambiguous {
                class: UnresolvedClass::Unresolved,
                reason: format!(
                    "cpp: ambiguous between external using-declaration \"{qualified}\" and in-repo declaration"
                ),
            };
        }
        if hits.len() == 1 {
            let (target_file, target_symbol) = hits.into_iter().next().unwrap();
            let res = if target_file == ext.file_path {
                Resolution::SameFile {
                    target_symbol,
                    target_file,
                }
            } else {
                Resolution::ImportScoped {
                    target_symbol,
                    target_file,
                    imported_from: source_label.unwrap_or_else(|| callee.to_string()),
                }
            };
            return CppBareVerdict::Bind(res);
        }
        if hits.len() > 1 {
            return CppBareVerdict::Ambiguous {
                class: UnresolvedClass::Unresolved,
                reason: format!(
                    "cpp: ambiguous using-declarations for \"{callee}\" ({} candidates)",
                    hits.len()
                ),
            };
        }
        if let Some((qualified, target_ns)) = unindexed_decls.first() {
            return CppBareVerdict::Ambiguous {
                class: UnresolvedClass::Unresolved,
                reason: format!(
                    "cpp: using-declaration \"{qualified}\" names unindexed symbol in namespace \"{target_ns}\""
                ),
            };
        }
        CppBareVerdict::Unmodelled
    }

    /// Evaluate a qualified C++ call (`ns::f()`, `a::b::f()`, `alias::f()`,
    /// `::f()`, `a::S::m()`, `alias::S::m()`).
    pub(super) fn resolve_cpp_qualified_call(
        &self,
        ext: &Extraction,
        call: &ExtractedCall,
        recv: &str,
    ) -> CppQualifiedVerdict {
        let Some((leading_global, segments)) = parse_cpp_qualifier(recv) else {
            return CppQualifiedVerdict::Unmatched;
        };
        let site_byte = call.span.start_byte;
        let callee = call.callee_name.as_str();

        // Value receiver (`s.m()`, `p->m()`): if `recv` is a single identifier
        // bound as a local/parameter, do not treat it as a namespace.
        if !leading_global && segments.len() == 1 {
            let root = segments[0].as_str();
            if ext.local_binding_at(site_byte, root).is_some()
                || call
                    .caller_symbol
                    .as_deref()
                    .is_some_and(|caller| self.scope_declares_local(&ext.file_path, caller, root))
            {
                return CppQualifiedVerdict::Unmatched;
            }
        }

        // Global-qualified `::f()`.
        if leading_global && segments.is_empty() {
            let hits = self.cpp_ns_call_targets(&ext.file_path, "", callee);
            return match hits.len() {
                1 => {
                    let (target_file, target_symbol) = hits.into_iter().next().unwrap();
                    let res = if target_file == ext.file_path {
                        Resolution::SameFile {
                            target_symbol,
                            target_file,
                        }
                    } else {
                        Resolution::ImportScoped {
                            target_symbol,
                            target_file,
                            imported_from: "::".to_string(),
                        }
                    };
                    CppQualifiedVerdict::Bind(res)
                }
                0 => CppQualifiedVerdict::Unresolved {
                    reason: format!(
                        "cpp: global-qualified call \"::{callee}\" has no indexed declaration"
                    ),
                },
                n => CppQualifiedVerdict::Ambiguous {
                    reason: format!(
                        "cpp: ambiguous global-qualified call \"::{callee}\" ({n} candidates)"
                    ),
                },
            };
        }

        let caller_ns = self.cpp_caller_namespace_at(ext, site_byte, call.caller_symbol.as_deref());
        let (eff_global, expanded, expanded_alias) =
            self.cpp_expand_namespace_alias(ext, site_byte, leading_global, segments);

        // 1. Check whether `expanded` names a known in-repo namespace (`ns::f()`,
        //    `a::b::f()`, `alias::f()`).
        let (resolved_ns, ns_in_repo) =
            self.cpp_resolve_namespace_path(&caller_ns, eff_global, &expanded);
        if ns_in_repo {
            let hits = self.cpp_ns_call_targets(&ext.file_path, &resolved_ns, callee);
            return match hits.len() {
                1 => {
                    let (target_file, target_symbol) = hits.into_iter().next().unwrap();
                    let res = if target_file == ext.file_path {
                        Resolution::SameFile {
                            target_symbol,
                            target_file,
                        }
                    } else {
                        Resolution::ImportScoped {
                            target_symbol,
                            target_file,
                            imported_from: resolved_ns,
                        }
                    };
                    CppQualifiedVerdict::Bind(res)
                }
                0 => CppQualifiedVerdict::Unresolved {
                    reason: format!(
                        "cpp: qualified call \"{recv}::{callee}\" has no indexed declaration in namespace \"{resolved_ns}\""
                    ),
                },
                n => CppQualifiedVerdict::Ambiguous {
                    reason: format!(
                        "cpp: ambiguous qualified call \"{recv}::{callee}\" ({n} candidates in namespace \"{resolved_ns}\")"
                    ),
                },
            };
        }

        // 2. Check whether `expanded` names `<namespace>::<Type>` (`a::S::m()`,
        //    `alias::S::m()`).
        if expanded.len() >= 2 {
            let (type_name, type_ns_raw) = expanded.split_last().unwrap();
            let (type_ns, type_ns_in_repo) =
                self.cpp_resolve_namespace_path(&caller_ns, eff_global, type_ns_raw);
            if type_ns_in_repo {
                if let Some(members) = self.cpp_index.ns_type_members.get(&(
                    type_ns.clone(),
                    type_name.clone(),
                    callee.to_string(),
                )) {
                    let mut uniq = members.clone();
                    uniq.sort();
                    uniq.dedup();
                    let uniq = prefer_unique_cpp_impl_over_headers(uniq);
                    return match uniq.len() {
                        1 => {
                            let (target_file, target_symbol) = uniq.into_iter().next().unwrap();
                            CppQualifiedVerdict::Bind(Resolution::ReceiverType {
                                target_symbol,
                                target_file,
                                receiver_type: format!("{type_ns}::{type_name}"),
                            })
                        }
                        n if n > 1 => CppQualifiedVerdict::Ambiguous {
                            reason: format!(
                                "cpp: ambiguous qualified member call \"{recv}::{callee}\" ({n} candidates)"
                            ),
                        },
                        _ => CppQualifiedVerdict::Unmatched,
                    };
                }
            }
        }

        // 3. If a `namespace alias = ext::sub;` was expanded to an external
        //    namespace, record an explicit external classification rather than
        //    falling through to `UninferredReceiver`.
        if let Some(alias_name) = expanded_alias {
            let target_ns = expanded.join("::");
            return CppQualifiedVerdict::External {
                module: format_qualified(&target_ns, callee),
                reason: format!(
                    "cpp: namespace alias \"{alias_name}\" targets external namespace \"{target_ns}\""
                ),
            };
        }

        // 4. Multi-segment or leading-`::` qualified path (`::ext::f()`,
        //    `ext::sub::f()`) that matched neither an in-repo namespace nor a
        //    namespaced type.
        if leading_global || expanded.len() >= 2 {
            let target_ns = expanded.join("::");
            return CppQualifiedVerdict::External {
                module: format_qualified(&target_ns, callee),
                reason: format!(
                    "cpp: qualified call \"{recv}::{callee}\" targets unindexed namespace \"{target_ns}\""
                ),
            };
        }

        // Single-segment `S::m()` or `s.m()` that is not a known namespace or
        // alias: let Rung 2d (`type_methods`) and `classify_unresolved` handle it.
        CppQualifiedVerdict::Unmatched
    }

    /// Resolve a non-call qualified C++ reference (e.g. `&a::b::foo`,
    /// `alias::MyType`) through the C++ namespace/alias index.
    pub(super) fn resolve_cpp_qualified_reference(
        &self,
        ext: &Extraction,
        reference: &ExtractedReference,
        receiver: &str,
        name: &str,
    ) -> Option<ResolvedEdge> {
        let (leading_global, segments) = parse_cpp_qualifier(receiver)?;
        let site_byte = reference.span.start_byte;
        let caller_ns =
            self.cpp_caller_namespace_at(ext, site_byte, reference.enclosing_symbol.as_deref());
        let (eff_global, expanded, _) =
            self.cpp_expand_namespace_alias(ext, site_byte, leading_global, segments);
        let (resolved_ns, ns_in_repo) =
            self.cpp_resolve_namespace_path(&caller_ns, eff_global, &expanded);
        if !ns_in_repo {
            return None;
        }
        let hits = self.cpp_ns_call_targets(&ext.file_path, &resolved_ns, name);
        if hits.len() != 1 {
            return None;
        }
        let (target_file, target_symbol) = hits.into_iter().next().unwrap();
        let res = if target_file == ext.file_path {
            Resolution::SameFile {
                target_symbol: target_symbol.clone(),
                target_file: target_file.clone(),
            }
        } else {
            Resolution::ImportScoped {
                target_symbol: target_symbol.clone(),
                target_file: target_file.clone(),
                imported_from: if resolved_ns.is_empty() {
                    "::".to_string()
                } else {
                    resolved_ns
                },
            }
        };
        self.reference_edge(ext, &target_file, &target_symbol, reference, res)
    }
}
