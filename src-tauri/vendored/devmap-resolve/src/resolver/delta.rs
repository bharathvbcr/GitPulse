//! File-scoped delta index updates (`Resolver::update_extractions_delta`).
//!
//! Instead of rebuilding the entire corpus index from scratch on every
//! incremental build, this module:
//! 1. Verifies that changed/deleted files do not mutate any cross-file global
//!    table (re-export chains, heritage/supertypes, Rust module graph / globs /
//!    macros / deref / blanket / slice impls, Python dynamic `__all__` / star
//!    imports, Go type model, Svelte store types, structural types, etc.).
//!    If any global surface mutated or an unsupported language / structural path
//!    change occurred, returns [`DeltaIndexOutcome::FallbackRequired`] before
//!    mutating any state so the caller falls back cleanly to `index_extractions`.
//! 2. Removes prior contributions of changed/deleted files from all per-file
//!    and shared tables, collecting every touched key.
//! 3. Re-runs the shared per-file Pass 1 and Pass 2 helpers (`index_file_pass1`,
//!    `apply_rust_macro_facts_for_file`, `index_file_pass2`,
//!    `index_rust_local_bindings_for_file`) and preserves sorted `file_path`
//!    ordering inside shared candidate `Vec`s so bucket fingerprints remain
//!    bit-for-bit identical to a cold `index_extractions`.
//! 4. Moves the buckets of touched keys, and their tables' whole-table buckets,
//!    from what each key held before the edit to what it holds now.

use std::collections::{BTreeSet, HashMap};
use std::hash::Hash;

use devmap_extract::model::{
    rust_mod_declaration_name, Extraction, ParseOutcome, ReferenceKind, SymbolKind,
};

use super::deps::{self, BucketSet, DetHasher, Fingerprint, NotedEntries, TrackedMap, TrackedSet};
use super::snapshot::{DeltaIndexOutcome, FileSurfaceDigest};
use super::{LangFamily, Resolver};

/// Languages whose per-file indexing is supported by `update_extractions_delta`.
///
/// The second list is the data, markup and script languages that contribute
/// nothing to the index beyond the tables every file writes (symbols,
/// selectors, members, scope locals, import bindings), all of which the update
/// removes and re-inserts, the names it compares for whoever imports them, and
/// the heritage, exports and parse loss the surface hash covers. It names
/// languages, not families: a language nobody has checked lands in `Generic`
/// too, and has to be read against `index_file_pass1` and `index_file_pass2`
/// before it is added. Not here, because a corpus-wide table is built from
/// their facts and this update does not maintain it: Java, Kotlin and Scala
/// (`jvm_*`), Swift, the C family, C#, PHP and Ruby.
pub(super) fn is_delta_supported_language(language: &str) -> bool {
    matches!(
        LangFamily::from_lang(language),
        LangFamily::JsTs | LangFamily::Rust | LangFamily::Python | LangFamily::Go
    ) || matches!(
        language,
        "markdown"
            | "json"
            | "yaml"
            | "toml"
            | "config"
            | "css"
            | "shell"
            | "sql"
            | "hcl"
            | "protobuf"
            | "powershell"
    )
}

/// Hash every property of `ext` that feeds a whole-corpus / cross-file global
/// table. If this hash is unchanged across an edit to `ext`, every cross-file
/// global table built between Pass 1 and Pass 2 (or after Pass 2) is guaranteed
/// identical.
pub(super) fn compute_global_surface_hash(ext: &Extraction) -> u64 {
    let mut h = DetHasher::new();
    let family = LangFamily::from_lang(&ext.language);
    family.hash(&mut h);
    ext.language.fingerprint(&mut h);

    // 1. Parse-loss / unvouched / constrained state of a Go file, which decides
    //    for its package. [`Resolver::parse_state_moved`] has the others.
    if ext.file_path.ends_with(".go") {
        ext.parse_outcome.may_have_lost_declarations().hash(&mut h);
        matches!(
            ext.parse_outcome,
            ParseOutcome::Clean | ParseOutcome::Partial { .. }
        )
        .hash(&mut h);
        ext.go_member_names.is_some().hash(&mut h);
        ext.go_build_constrained.hash(&mut h);
    }

    // 2. Heritage (`supertypes` / `subtypes` / `ruby_mixin_includers`).
    for r in &ext.references {
        if matches!(
            r.kind,
            ReferenceKind::Heritage | ReferenceKind::HeritageInterface
        ) {
            deps::fingerprint_debug(&r.kind, &mut h);
            r.name.fingerprint(&mut h);
            r.enclosing_symbol.fingerprint(&mut h);
        }
    }

    // 3. Exports & re-exports (`default_exports`, `reexport_chains`,
    //    `star_export_files`, `rust_restricted_*`, `rust_module_globs`,
    //    `rust_opaque_publishers`, `rust_glob_collisions`).
    //    Exclude `span` so line/byte shifts in a file do not trigger false fallbacks.
    if family == LangFamily::JsTs {
        Resolver::is_js_module(ext).hash(&mut h);
    }
    //
    //    A symbol published under its own name is left out: it is in no such
    //    table. Whoever imports it is found by name
    //    ([`Resolver::published_names_moved`]), and one that republishes an
    //    import is hashed with that import below. Rust keeps them, because a
    //    crate's exported names are in `rust_crate_macros`.
    let feeds_a_table = |export: &&devmap_extract::model::ExtractedExport| {
        family == LangFamily::Rust
            || export.module_specifier.is_some()
            || export.local_name.as_deref() != Some(export.exported_name.as_str())
    };
    for export in ext.exports.iter().filter(feeds_a_table) {
        export.exported_name.fingerprint(&mut h);
        export.local_name.fingerprint(&mut h);
        export.module_specifier.fingerprint(&mut h);
    }

    // 4. Rust cross-file global tables.
    if family == LangFamily::Rust {
        ext.rust_inline_modules.fingerprint(&mut h);
        ext.rust_deref_targets.fingerprint(&mut h);
        ext.rust_blanket_impl_params.fingerprint(&mut h);

        // `rust_declared_method_names` and `rust_slice_impl_types`
        let mut rust_methods: BTreeSet<&str> = BTreeSet::new();
        let mut slice_types: BTreeSet<&str> = BTreeSet::new();
        for sym in &ext.symbols {
            if sym.kind == SymbolKind::Method {
                rust_methods.insert(sym.name.as_str());
                if let Some(type_name) = sym
                    .parent_symbol
                    .as_deref()
                    .and_then(|p| p.rsplit("::").next())
                {
                    if Resolver::is_rust_slice_impl_key(type_name) {
                        slice_types.insert(type_name);
                    }
                }
            }
        }
        rust_methods.len().hash(&mut h);
        for m in rust_methods {
            m.fingerprint(&mut h);
        }
        slice_types.len().hash(&mut h);
        for t in slice_types {
            t.fingerprint(&mut h);
        }

        // `rust_aliased_names`, `rust_module_graph` (`mod` decls),
        // `rust_scope_globs`, `rust_scope_named`, `rust_glob_names`,
        // `rust_crate_macros` (`use` / `extern crate` / globs).
        // Which of them stand in the file's own module, and which globs in a
        // block of it, decides the tables an import feeds.
        let scope = super::rust_site_scope::RustFileScope::build(ext);
        for imp in &ext.imports {
            let at = imp.span.start_byte;
            scope.is_root_scope_at(at).hash(&mut h);
            let is_mod_decl = rust_mod_declaration_name(&imp.raw_import).is_some();
            let is_glob = imp.alias.as_deref() == Some(".") && !is_mod_decl;
            if is_glob {
                (
                    scope.is_root_block_glob(at),
                    scope.has_cross_file_glob_at(at),
                )
                    .hash(&mut h);
            }
            let is_pub = imp.raw_import.trim_start().starts_with("pub");
            let is_alias = imp.alias.is_some()
                || imp
                    .imported_names
                    .iter()
                    .zip(&imp.local_names)
                    .any(|(i, l)| i != l);
            if is_mod_decl || is_glob || is_pub || is_alias {
                imp.raw_import.fingerprint(&mut h);
                imp.module_specifier.fingerprint(&mut h);
                imp.imported_names.fingerprint(&mut h);
                imp.local_names.fingerprint(&mut h);
                imp.alias.fingerprint(&mut h);
            } else {
                // `rust_scope_named` records unaliased module-level `use`s too.
                imp.module_specifier.fingerprint(&mut h);
                imp.imported_names.fingerprint(&mut h);
                imp.local_names.fingerprint(&mut h);
            }
        }

        // Macro / crate-level scope facts (excluding byte offsets).
        if let Some(facts) = ext.rust_scope_facts.as_ref() {
            1u8.hash(&mut h);
            facts.item_macros.fingerprint(&mut h);
            facts.restricted_visibility.len().hash(&mut h);
            for (_, vis) in &facts.restricted_visibility {
                vis.fingerprint(&mut h);
            }
            if let Some(m) = facts.macros.as_ref() {
                1u8.hash(&mut h);
                m.facts_version.hash(&mut h);
                m.defined.fingerprint(&mut h);
                // `RustFileScope::root_macro_statics`, which globs of the file
                // read from other files.
                // Only an invocation at the file root publishes, so one that
                // moves between the root and an inline module or a block changes
                // the set without changing a name.
                for call in m.calls.iter().filter(|call| !call.declares.is_empty()) {
                    let nested = facts
                        .scopes
                        .iter()
                        .any(|span| span.start <= call.start && call.start < span.end);
                    nested.hash(&mut h);
                    call.declares.fingerprint(&mut h);
                }
                m.inert.len().hash(&mut h);
                for inert in &m.inert {
                    inert.name.fingerprint(&mut h);
                    inert.invokes.fingerprint(&mut h);
                }
                m.macro_use.hash(&mut h);
                // Crate-wide through `RustCrateMacros`: which prelude macros a
                // bare name can mean, so whether a crate macro that invokes one
                // is inert and whether a `thread_local!` file is an opaque glob
                // publisher - in files this one never names.
                m.no_std.hash(&mut h);
                m.no_implicit_prelude.hash(&mut h);
                m.macro_use_mods.fingerprint(&mut h);
                m.extern_crates.len().hash(&mut h);
                for ec in &m.extern_crates {
                    ec.name.fingerprint(&mut h);
                    ec.alias.fingerprint(&mut h);
                    ec.macro_use.hash(&mut h);
                }
            } else {
                0u8.hash(&mut h);
            }
        } else {
            0u8.hash(&mut h);
        }
    }

    // 5. Python star imports.
    if family == LangFamily::Python {
        // What `from m import *` binds in every file that writes it.
        let all_scope = format!("{}::__all__", ext.file_path);
        for (_, name) in ext.scope_locals.iter().filter(|(s, _)| *s == all_scope) {
            name.fingerprint(&mut h);
        }
        for imp in &ext.imports {
            if imp.alias.as_deref() == Some(".") || imp.imported_names.iter().any(|n| n == "*") {
                imp.raw_import.fingerprint(&mut h);
                imp.module_specifier.fingerprint(&mut h);
                imp.imported_names.fingerprint(&mut h);
                imp.local_names.fingerprint(&mut h);
                imp.alias.fingerprint(&mut h);
            }
        }
    }

    // 6. Go global tables (`go_package`, `go_member_names`, `go_model`
    //    declarations/signatures/imports).
    if family == LangFamily::Go {
        ext.go_package.fingerprint(&mut h);
        ext.go_member_names.fingerprint(&mut h);
        if let Some(facts) = ext.go_facts.as_ref() {
            1u8.hash(&mut h);
            facts.truncated.hash(&mut h);
            deps::fingerprint_debug(&facts.types, &mut h);
            // Without `start`/`end`: a body edit shifts the span of every
            // function after it, and `GoModel` stores none of them.
            facts.funcs.len().hash(&mut h);
            for func in &facts.funcs {
                func.qualified_name.fingerprint(&mut h);
                func.name.fingerprint(&mut h);
                deps::fingerprint_debug(&func.recv, &mut h);
                func.type_params.fingerprint(&mut h);
                deps::fingerprint_debug(&func.params, &mut h);
                deps::fingerprint_debug(&func.results, &mut h);
            }
            deps::fingerprint_debug(&facts.vars, &mut h);
        } else {
            0u8.hash(&mut h);
        }
        // `GoModel::index` records imports of the Go file.
        for imp in &ext.imports {
            imp.alias.fingerprint(&mut h);
            imp.module_specifier.fingerprint(&mut h);
        }
    }

    // 7. JS/TS/Svelte cross-file structural & store-type tables.
    if family == LangFamily::JsTs {
        // Where a shape is written is read by nothing here; an edit above it
        // moves the offset and not the shape.
        for shape in &ext.structural_shapes {
            let mut shape = shape.clone();
            *shape.start_byte_mut() = 0;
            deps::fingerprint_debug(&shape, &mut h);
        }
        deps::fingerprint_debug(&ext.svelte_store_payloads, &mut h);
        // Local exports (`export { ns }`, `export { a as b }`) can republish
        // imported bindings into `ts_export_graph`; hash matching imports so
        // editing an import specifier behind a re-export triggers fallback.
        let local_exported: BTreeSet<&str> = ext
            .exports
            .iter()
            .filter(|e| e.module_specifier.is_none())
            .filter_map(|e| e.local_name.as_deref())
            .filter(|n| !n.is_empty() && *n != "default")
            .collect();
        if !local_exported.is_empty() {
            for imp in &ext.imports {
                let touches = imp
                    .alias
                    .as_deref()
                    .is_some_and(|a| local_exported.contains(a))
                    || imp
                        .local_names
                        .iter()
                        .any(|l| local_exported.contains(l.as_str()));
                if touches {
                    imp.module_specifier.fingerprint(&mut h);
                    imp.imported_names.fingerprint(&mut h);
                    imp.local_names.fingerprint(&mut h);
                    imp.alias.fingerprint(&mut h);
                }
            }
        }
    }

    h.finish_non_zero()
}

/// Hash the exported symbol names of `ext` (used to detect if a file that is
/// the target of another file's glob re-export changed its published surface).
fn compute_exported_names_hash(ext: &Extraction) -> u64 {
    let mut h = DetHasher::new();
    let mut names: BTreeSet<&str> = BTreeSet::new();
    for sym in &ext.symbols {
        if sym.is_exported && sym.kind != SymbolKind::File {
            names.insert(sym.name.as_str());
        }
    }
    names.len().hash(&mut h);
    for n in names {
        n.fingerprint(&mut h);
    }
    h.finish_non_zero()
}

/// Remove all entries from a `TrackedMap<(String, A), V>` whose `.0 == file`,
/// returning the removed keys and noting in `before` what each held.
fn remove_tuple2_by_file<A: Ord + Hash + Clone + Default, V: Fingerprint>(
    map: &mut TrackedMap<(String, A), V>,
    file: &str,
    before: &mut NotedEntries,
) -> Vec<(String, A)> {
    let mut removed = Vec::new();
    for (k, _) in map.as_untracked().range((file.to_string(), A::default())..) {
        if k.0 != file {
            break;
        }
        map.note_fingerprint(k, before);
        removed.push(k.clone());
    }
    for k in &removed {
        map.remove(k);
    }
    removed
}

/// Remove all entries from a `TrackedMap<(String, A, B), V>` whose `.0 == file`,
/// returning the removed keys and noting in `before` what each held.
fn remove_tuple3_by_file<
    A: Ord + Hash + Clone + Default,
    B: Ord + Hash + Clone + Default,
    V: Fingerprint,
>(
    map: &mut TrackedMap<(String, A, B), V>,
    file: &str,
    before: &mut NotedEntries,
) -> Vec<(String, A, B)> {
    let mut removed = Vec::new();
    for (k, _) in map
        .as_untracked()
        .range((file.to_string(), A::default(), B::default())..)
    {
        if k.0 != file {
            break;
        }
        map.note_fingerprint(k, before);
        removed.push(k.clone());
    }
    for k in &removed {
        map.remove(k);
    }
    removed
}

/// Remove all entries from a `TrackedSet<(String, A)>` whose `.0 == file`,
/// returning the removed keys and noting in `before` what each held.
fn remove_set_tuple2_by_file<A: Ord + Hash + Clone + Default>(
    set: &mut TrackedSet<(String, A)>,
    file: &str,
    before: &mut NotedEntries,
) -> Vec<(String, A)> {
    let mut removed = Vec::new();
    for k in set.as_untracked().range((file.to_string(), A::default())..) {
        if k.0 != file {
            break;
        }
        set.note_fingerprint(k, before);
        removed.push(k.clone());
    }
    for k in &removed {
        set.remove(k);
    }
    removed
}

/// Remove all entries from a `TrackedSet<(String, A, B)>` whose `.0 == file`,
/// returning the removed keys and noting in `before` what each held.
fn remove_set_tuple3_by_file<A: Ord + Hash + Clone + Default, B: Ord + Hash + Clone + Default>(
    set: &mut TrackedSet<(String, A, B)>,
    file: &str,
    before: &mut NotedEntries,
) -> Vec<(String, A, B)> {
    let mut removed = Vec::new();
    for k in set
        .as_untracked()
        .range((file.to_string(), A::default(), B::default())..)
    {
        if k.0 != file {
            break;
        }
        set.note_fingerprint(k, before);
        removed.push(k.clone());
    }
    for k in &removed {
        set.remove(k);
    }
    removed
}

/// Remove all entries from a `TrackedMap<String, V>` whose key starts with `prefix`,
/// returning the removed keys and noting in `before` what each held.
fn remove_map_prefix<V: Fingerprint>(
    map: &mut TrackedMap<String, V>,
    prefix: &str,
    before: &mut NotedEntries,
) -> Vec<String> {
    let mut removed = Vec::new();
    for (k, _) in map.as_untracked().range(prefix.to_string()..) {
        if !k.starts_with(prefix) {
            break;
        }
        map.note_fingerprint(k, before);
        removed.push(k.clone());
    }
    for k in &removed {
        map.remove(k);
    }
    removed
}

/// Remove all entries from a `TrackedSet<String>` whose key starts with `prefix`,
/// returning the removed keys and noting in `before` what each held.
fn remove_set_prefix(
    set: &mut TrackedSet<String>,
    prefix: &str,
    before: &mut NotedEntries,
) -> Vec<String> {
    let mut removed = Vec::new();
    for k in set.as_untracked().range(prefix.to_string()..) {
        if !k.starts_with(prefix) {
            break;
        }
        set.note_fingerprint(k, before);
        removed.push(k.clone());
    }
    for k in &removed {
        set.remove(k);
    }
    removed
}

/// Collect all keys in a `TrackedMap<(String, A), V>` whose `.0 == file`.
fn collect_tuple2_by_file<A: Ord + Hash + Clone + Default, V>(
    map: &TrackedMap<(String, A), V>,
    file: &str,
    out: &mut BTreeSet<(String, A)>,
) {
    for (k, _) in map.as_untracked().range((file.to_string(), A::default())..) {
        if k.0 != file {
            break;
        }
        out.insert(k.clone());
    }
}

/// Collect all keys in a `TrackedMap<(String, A, B), V>` whose `.0 == file`.
fn collect_tuple3_by_file<A: Ord + Hash + Clone + Default, B: Ord + Hash + Clone + Default, V>(
    map: &TrackedMap<(String, A, B), V>,
    file: &str,
    out: &mut BTreeSet<(String, A, B)>,
) {
    for (k, _) in map
        .as_untracked()
        .range((file.to_string(), A::default(), B::default())..)
    {
        if k.0 != file {
            break;
        }
        out.insert(k.clone());
    }
}

/// Collect all keys in a `TrackedSet<(String, A)>` whose `.0 == file`.
fn collect_set_tuple2_by_file<A: Ord + Hash + Clone + Default>(
    set: &TrackedSet<(String, A)>,
    file: &str,
    out: &mut BTreeSet<(String, A)>,
) {
    for k in set.as_untracked().range((file.to_string(), A::default())..) {
        if k.0 != file {
            break;
        }
        out.insert(k.clone());
    }
}

/// Collect all keys in a `TrackedSet<(String, A, B)>` whose `.0 == file`.
fn collect_set_tuple3_by_file<A: Ord + Hash + Clone + Default, B: Ord + Hash + Clone + Default>(
    set: &TrackedSet<(String, A, B)>,
    file: &str,
    out: &mut BTreeSet<(String, A, B)>,
) {
    for k in set
        .as_untracked()
        .range((file.to_string(), A::default(), B::default())..)
    {
        if k.0 != file {
            break;
        }
        out.insert(k.clone());
    }
}

/// Collect all keys in a `TrackedMap<String, V>` starting with `prefix`.
fn collect_map_prefix<V>(map: &TrackedMap<String, V>, prefix: &str, out: &mut BTreeSet<String>) {
    for (k, _) in map.as_untracked().range(prefix.to_string()..) {
        if !k.starts_with(prefix) {
            break;
        }
        out.insert(k.clone());
    }
}

/// Collect all keys in a `TrackedSet<String>` starting with `prefix`.
fn collect_set_prefix(set: &TrackedSet<String>, prefix: &str, out: &mut BTreeSet<String>) {
    for k in set.as_untracked().range(prefix.to_string()..) {
        if !k.starts_with(prefix) {
            break;
        }
        out.insert(k.clone());
    }
}

/// Bring the buckets of `keys` in a `TrackedMap`, and the table's own, from
/// what `before` noted to what the table holds now.
fn refresh_map_keys<K: Ord + Hash, V: Fingerprint>(
    map: &TrackedMap<K, V>,
    keys: &BTreeSet<K>,
    before: &NotedEntries,
    fps: &mut deps::BucketMap,
    mutated: &mut BucketSet,
) {
    for k in keys {
        map.refresh_key_fingerprint(k, before, fps, mutated);
    }
}

/// Bring the buckets of `keys` in a `TrackedSet`, and the table's own, from
/// what `before` noted to what the table holds now. Returns whether any moved.
fn refresh_set_keys<K: Ord + Hash>(
    set: &TrackedSet<K>,
    keys: &BTreeSet<K>,
    before: &NotedEntries,
    fps: &mut deps::BucketMap,
    mutated: &mut BucketSet,
) -> bool {
    let known = mutated.len();
    for k in keys {
        set.refresh_key_fingerprint(k, before, fps, mutated);
    }
    mutated.len() != known
}

/// Re-order newly appended entries for `changed_files` inside a shared `Vec`
/// keyed by `file_path` so that elements stay in ascending `file_path` order
/// (matching the sorted-corpus order produced by cold `index_extractions`).
/// Uses a stable sort on `file_path` so intra-file declaration order is
/// preserved verbatim.
fn stabilize_by_file<T, F: Fn(&T) -> &str>(vec: &mut [T], file_of: F) {
    if vec.len() > 1 {
        vec.sort_by(|a, b| file_of(a).cmp(file_of(b)));
    }
}

/// Ephemeral per-file shared-table keys computed on demand for changed files
/// during [`Resolver::update_extractions_delta`]. Never retained inside
/// [`Resolver`] or serialized into snapshots.
#[derive(Debug, Default)]
struct SharedTableKeys {
    symbol_index_keys: Vec<String>,
    selector_keys: Vec<String>,
    entry_name_keys: Vec<String>,
    type_method_keys: Vec<(LangFamily, String, String)>,
    type_field_keys: Vec<(LangFamily, String, String)>,
    go_package_symbol_keys: Vec<(String, String, String)>,
    go_package_method_keys: Vec<(String, String, String)>,
    inert_value_keys: Vec<String>,
}

impl Resolver {
    /// Compute lightweight [`FileSurfaceDigest`] for pre-flight delta validation.
    pub(super) fn compute_file_surface_digest(ext: &Extraction) -> FileSurfaceDigest {
        FileSurfaceDigest {
            language: ext.language.clone(),
            global_surface_hash: compute_global_surface_hash(ext),
            exported_names_hash: compute_exported_names_hash(ext),
        }
    }

    /// Compute the eight shared-table key lists contributed by `ext` on demand.
    fn compute_shared_table_keys(&self, ext: &Extraction) -> SharedTableKeys {
        let family = LangFamily::from_lang(&ext.language);
        let mut symbol_index_keys: BTreeSet<String> = BTreeSet::new();
        let mut selector_keys: BTreeSet<String> = BTreeSet::new();
        let mut type_method_keys: BTreeSet<(LangFamily, String, String)> = BTreeSet::new();
        let mut type_field_keys: BTreeSet<(LangFamily, String, String)> = BTreeSet::new();
        let mut go_package_symbol_keys: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut go_package_method_keys: BTreeSet<(String, String, String)> = BTreeSet::new();

        for sym in &ext.symbols {
            symbol_index_keys.insert(sym.name.clone());
            symbol_index_keys.insert(sym.qualified_name.clone());

            let is_swift_enum_case = family == LangFamily::Swift
                && sym.kind == SymbolKind::Field
                && !sym.is_member_property();
            if sym.kind == SymbolKind::Method || is_swift_enum_case || sym.kind == SymbolKind::Field
            {
                if let Some(type_name) = sym
                    .parent_symbol
                    .as_deref()
                    .and_then(|parent| parent.rsplit("::").next())
                    .map(|tail| {
                        if family == LangFamily::CStyle {
                            tail.rsplit('.').next().unwrap_or(tail)
                        } else {
                            tail
                        }
                    })
                {
                    let key = (family, type_name.to_string(), sym.name.clone());
                    if sym.kind == SymbolKind::Field && !is_swift_enum_case {
                        type_field_keys.insert(key);
                    } else {
                        type_method_keys.insert(key);
                    }
                }
            }
            if matches!(sym.kind, SymbolKind::MarkupAnchor | SymbolKind::StyleRule) {
                selector_keys.insert(sym.name.clone());
            }
        }

        if let Some(pkg) = ext.go_package.as_deref().filter(|p| !p.is_empty()) {
            let dir = Self::parent_dir(&ext.file_path);
            for sym in &ext.symbols {
                if sym.kind == SymbolKind::File {
                    continue;
                }
                let file_level = sym
                    .parent_symbol
                    .as_deref()
                    .is_none_or(|parent| parent == ext.file_path);
                if file_level {
                    go_package_symbol_keys.insert((dir.clone(), pkg.to_string(), sym.name.clone()));
                }
                if sym.kind == SymbolKind::Method && Self::go_name_is_unexported(&sym.name) {
                    go_package_method_keys.insert((dir.clone(), pkg.to_string(), sym.name.clone()));
                }
            }
        }

        // Entry names (only populated for Metal / entry-name languages, but collect cleanly).
        let mut entry_name_keys: BTreeSet<String> = BTreeSet::new();
        for (name, files) in self.entry_names.as_untracked() {
            if files.iter().any(|f| f == &ext.file_path) {
                entry_name_keys.insert(name.clone());
            }
        }

        // Inert values contributed by this file (`{file}::...`).
        let mut inert_value_keys = Vec::new();
        let prefix = format!("{}::", ext.file_path);
        for k in self.inert_values.as_untracked().range(prefix.clone()..) {
            if !k.starts_with(&prefix) {
                break;
            }
            inert_value_keys.push(k.clone());
        }

        SharedTableKeys {
            symbol_index_keys: symbol_index_keys.into_iter().collect(),
            selector_keys: selector_keys.into_iter().collect(),
            entry_name_keys: entry_name_keys.into_iter().collect(),
            type_method_keys: type_method_keys.into_iter().collect(),
            type_field_keys: type_field_keys.into_iter().collect(),
            go_package_symbol_keys: go_package_symbol_keys.into_iter().collect(),
            go_package_method_keys: go_package_method_keys.into_iter().collect(),
            inert_value_keys,
        }
    }

    /// Check whether `file_path` is a target of any Rust glob re-export in the
    /// corpus. A JS/TS `export * from` asks for every name of its target, which
    /// [`Self::published_names_moved`] compares.
    pub(super) fn is_glob_reexport_target(&self, file_path: &str) -> bool {
        if self
            .rust_module_globs
            .as_untracked()
            .values()
            .any(|targets| targets.iter().any(|t| t == file_path))
        {
            return true;
        }
        if self
            .rust_restricted_module_globs
            .as_untracked()
            .values()
            .any(|targets| targets.iter().any(|t| t.target == file_path))
        {
            return true;
        }
        false
    }

    /// Apply a file-scoped delta update to this already-indexed [`Resolver`].
    ///
    /// Removes prior contributions of `changed` files (derived on demand from
    /// `prior_changed`), inserts new contributions of `changed`, and recomputes
    /// only mutated bucket fingerprints.
    ///
    /// If any invariant required for soundness is violated (new file added,
    /// missing or mismatched prior extraction for a changed file, unsupported
    /// language, deleted file with global/structural impact, or mutation of any
    /// cross-file global table), returns [`DeltaIndexOutcome::FallbackRequired`]
    /// **without** mutating `self`.
    pub fn update_extractions_delta(
        &mut self,
        changed: &[Extraction],
        prior_changed: &[Extraction],
        deleted: &[String],
    ) -> DeltaIndexOutcome {
        if !self.fingerprints_built
            || !self.disabled_rungs.is_empty()
            || !self.rust_interim_files.as_untracked().is_empty()
        {
            return DeltaIndexOutcome::FallbackRequired(
                "resolver snapshot is not delta-eligible".to_string(),
            );
        }

        // Fast no-op path.
        if changed.is_empty() && deleted.is_empty() {
            return DeltaIndexOutcome::Applied {
                mutated_buckets: BTreeSet::new(),
                inert_values_changed: false,
                resolver_mutated: false,
            };
        }

        // File deletions alter directory/basename/crate/package-root tables
        // (`files_by_dir`, `unique_basename`, `py_package_parents`,
        // `rust_crate_roots`, `max_indexed_path_depth`, `rust_module_graph`).
        // Fall back cleanly on deletions to guarantee 100% parity.
        if !deleted.is_empty() {
            return DeltaIndexOutcome::FallbackRequired(format!(
                "{} deleted file(s) require full index rebuild",
                deleted.len()
            ));
        }

        let prior_by_path: HashMap<&str, &Extraction> = prior_changed
            .iter()
            .map(|ext| (ext.file_path.as_str(), ext))
            .collect();

        // Pre-flight validation before mutating ANY table.
        let mut new_hashes: Vec<(u64, u64)> = Vec::with_capacity(changed.len());
        let mut prior_exts: Vec<&Extraction> = Vec::with_capacity(changed.len());
        let mut surface_digests_changed = false;
        let asked: BTreeSet<u64> = changed
            .iter()
            .flat_map(|ext| self.imported_keys(ext))
            .collect();
        let mut new_chains: Vec<(String, Option<String>)> = Vec::new();
        for ext in changed {
            let Some(old_digest) = self.file_surface_digests.get(&ext.file_path) else {
                return DeltaIndexOutcome::FallbackRequired(format!(
                    "new file added: {}",
                    ext.file_path
                ));
            };
            let Some(&prior_ext) = prior_by_path.get(ext.file_path.as_str()) else {
                return DeltaIndexOutcome::FallbackRequired(format!(
                    "prior extraction unavailable for {}",
                    ext.file_path
                ));
            };
            if prior_ext.language != old_digest.language
                || compute_global_surface_hash(prior_ext) != old_digest.global_surface_hash
                || compute_exported_names_hash(prior_ext) != old_digest.exported_names_hash
            {
                return DeltaIndexOutcome::FallbackRequired(format!(
                    "prior extraction digest mismatch for {}",
                    ext.file_path
                ));
            }
            if !is_delta_supported_language(&ext.language) {
                return DeltaIndexOutcome::FallbackRequired(format!(
                    "unsupported language for delta index: {}",
                    ext.language
                ));
            }
            if ext.language != old_digest.language {
                return DeltaIndexOutcome::FallbackRequired(format!(
                    "file language changed: {}",
                    ext.file_path
                ));
            }
            if ext.language == "rust" && ext.rust_scope_facts.is_none() {
                return DeltaIndexOutcome::FallbackRequired(format!(
                    "missing rust_scope_facts: {}",
                    ext.file_path
                ));
            }
            let new_global_hash = compute_global_surface_hash(ext);
            if new_global_hash != old_digest.global_surface_hash {
                return DeltaIndexOutcome::FallbackRequired(format!(
                    "global surface mutated in {}",
                    ext.file_path
                ));
            }
            let new_exported_hash = compute_exported_names_hash(ext);
            if new_exported_hash != old_digest.exported_names_hash {
                if self.is_glob_reexport_target(&ext.file_path) {
                    return DeltaIndexOutcome::FallbackRequired(format!(
                        "glob re-export target mutated: {}",
                        ext.file_path
                    ));
                }
                surface_digests_changed = true;
            }
            if let Some(why) = self.published_names_moved(prior_ext, ext) {
                return DeltaIndexOutcome::FallbackRequired(format!("{why}: {}", ext.file_path));
            }
            if LangFamily::from_lang(&ext.language) == LangFamily::Python {
                match self.python_edit_chains(prior_ext, ext, changed, &asked) {
                    Ok(chains) => new_chains.extend(chains),
                    Err(why) => {
                        return DeltaIndexOutcome::FallbackRequired(format!(
                            "{why}: {}",
                            ext.file_path
                        ));
                    }
                }
            }
            new_hashes.push((new_global_hash, new_exported_hash));
            prior_exts.push(prior_ext);
        }

        if let Some(name) = self.type_standing_moved(&prior_exts, changed) {
            return DeltaIndexOutcome::FallbackRequired(format!(
                "the type name `{name}` became unique, or stopped being it"
            ));
        }

        if let Some(why) = self.parse_state_moved(changed) {
            return DeltaIndexOutcome::FallbackRequired(why);
        }

        // Compute prior shared-table keys on demand BEFORE mutating any table
        // (including `entry_names` and `inert_values`).
        let prior_keys: Vec<SharedTableKeys> = prior_exts
            .iter()
            .map(|ext| self.compute_shared_table_keys(ext))
            .collect();

        // What every entry this update may touch holds before it is touched, so
        // Phase 4 can take exactly that out of the entry's buckets. The per-file
        // tables note it as Phase 1 removes a file's entries (a key Phase 2 adds
        // beyond those was absent). The shared tables are keyed by name, and a
        // name the incoming extraction adds may already be held for another
        // file, so both sides' keys are noted here.
        let mut before = NotedEntries::default();
        let incoming: Vec<SharedTableKeys> = changed
            .iter()
            .map(|ext| self.compute_shared_table_keys(ext))
            .collect();
        for keys in prior_keys.iter().chain(&incoming) {
            for k in &keys.symbol_index_keys {
                self.symbol_index.note_fingerprint(k, &mut before);
            }
            for k in &keys.selector_keys {
                self.selector_symbols.note_fingerprint(k, &mut before);
            }
            for k in &keys.type_method_keys {
                self.type_methods.note_fingerprint(k, &mut before);
            }
            for k in &keys.type_field_keys {
                self.type_fields.note_fingerprint(k, &mut before);
            }
            for k in &keys.go_package_symbol_keys {
                self.go_package_symbols.note_fingerprint(k, &mut before);
            }
            for k in &keys.go_package_method_keys {
                self.go_package_methods.note_fingerprint(k, &mut before);
            }
            for k in &keys.inert_value_keys {
                self.inert_values.note_fingerprint(k, &mut before);
            }
        }
        drop(incoming);
        // `entry_names` keys are read back from the table, not derived from the
        // extraction, so the incoming side cannot be listed yet. The table is
        // small (shader entry points): every name in it is noted.
        for k in self.entry_names.as_untracked().keys() {
            self.entry_names.note_fingerprint(k, &mut before);
        }

        // What a block glob provides is held under the position of its `use`. The
        // surface hash has the file's imports in order, so the nth is the nth.
        let mut t_rust_glob_names: BTreeSet<(String, usize)> = BTreeSet::new();
        for (prior, next) in prior_exts.iter().zip(changed) {
            let mut moved = Vec::new();
            for (was, is) in prior.imports.iter().zip(&next.imports) {
                let (was, is) = (was.span.start_byte, is.span.start_byte);
                let key = (next.file_path.clone(), was);
                if was != is && self.rust_glob_names.as_untracked().contains_key(&key) {
                    moved.push((key, (next.file_path.clone(), is)));
                }
            }
            for key in moved.iter().flat_map(|(was, is)| [was, is]) {
                self.rust_glob_names.note_fingerprint(key, &mut before);
                t_rust_glob_names.insert(key.clone());
            }
            let held: Vec<_> = moved
                .into_iter()
                .filter_map(|(was, is)| Some((is, self.rust_glob_names.remove(&was)?)))
                .collect();
            self.rust_glob_names.extend(held);
        }

        // Build Pass2Universe once before mutating per-file entries (file path
        // set is unchanged so `file_symbols.keys()` and `rust_crate_roots` are
        // invariant).
        let universe = self.build_pass2_universe();

        // Track every key touched across removal and re-insertion so we only
        // refresh mutated bucket fingerprints.
        let mut t_symbol_index: BTreeSet<String> = BTreeSet::new();
        let mut t_file_symbols: BTreeSet<String> = BTreeSet::new();
        let mut t_selector_symbols: BTreeSet<String> = BTreeSet::new();
        let mut t_entry_names: BTreeSet<String> = BTreeSet::new();
        let mut t_type_methods: BTreeSet<(LangFamily, String, String)> = BTreeSet::new();
        let mut t_type_fields: BTreeSet<(LangFamily, String, String)> = BTreeSet::new();
        let mut t_go_pkg_syms: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_go_pkg_methods: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_inert_values: BTreeSet<String> = BTreeSet::new();
        let mut t_receiver_types: BTreeSet<String> = BTreeSet::new();
        let mut t_scoped_receiver_types: BTreeSet<String> = BTreeSet::new();
        let mut t_poisoned_receiver_keys: BTreeSet<String> = BTreeSet::new();
        let mut t_declared_types: BTreeSet<String> = BTreeSet::new();
        let mut t_field_initializers: BTreeSet<String> = BTreeSet::new();
        let mut t_rust_signatures: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_unexported_symbols: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_shared_identities: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_return_types: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_qualified_names: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_symbol_parents: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_scope_children: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_scope_locals: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_uppercase_local_names: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_value_imports: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_module_value_types: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_module_value_members: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_module_value_factories: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_rust_import_targets: BTreeSet<(String, usize, String)> = BTreeSet::new();
        let mut t_rust_cfg_bodies: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_rust_method_impls: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_rust_local_bindings: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_svelte_store_bindings: BTreeSet<(String, Option<String>, String)> =
            BTreeSet::new();
        let mut t_svelte_store_factories: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_python_bases: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_python_decorated: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_python_class_enclosers: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_python_scoped_imports: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_python_ambiguous_scoped: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_py_local_rebindings: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_py_multi_bound_locals: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_py_callable_params: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_py_attr_assigns: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_py_tuple_unpacks: BTreeSet<(String, String, String)> = BTreeSet::new();
        let mut t_py_return_shapes: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_py_fixtures: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_py_fixture_functions: BTreeSet<(String, String)> = BTreeSet::new();
        let mut t_py_parametrized_params: BTreeSet<(String, String)> = BTreeSet::new();

        // Phase 1: Remove prior contributions of every changed file.
        for (ext, old_keys) in changed.iter().zip(&prior_keys) {
            let file = ext.file_path.as_str();

            // Shared tables keyed by symbol / type / package name.
            for k in &old_keys.symbol_index_keys {
                t_symbol_index.insert(k.clone());
                if let Some(entries) = self.symbol_index.as_mut_untracked().get_mut(k) {
                    entries.retain(|e| e.0 != file);
                    if entries.is_empty() {
                        self.symbol_index.remove(k);
                    }
                }
            }
            for k in &old_keys.selector_keys {
                t_selector_symbols.insert(k.clone());
                if let Some(entries) = self.selector_symbols.as_mut_untracked().get_mut(k) {
                    entries.retain(|e| e.file != file);
                    if entries.is_empty() {
                        self.selector_symbols.remove(k);
                    }
                }
            }
            for k in &old_keys.entry_name_keys {
                t_entry_names.insert(k.clone());
                if let Some(entries) = self.entry_names.as_mut_untracked().get_mut(k) {
                    entries.retain(|f| f != file);
                    if entries.is_empty() {
                        self.entry_names.remove(k);
                    }
                }
            }
            for k in &old_keys.type_method_keys {
                t_type_methods.insert(k.clone());
                if let Some(entries) = self.type_methods.as_mut_untracked().get_mut(k) {
                    entries.retain(|e| e.0 != file);
                    if entries.is_empty() {
                        self.type_methods.remove(k);
                    }
                }
            }
            for k in &old_keys.type_field_keys {
                t_type_fields.insert(k.clone());
                if let Some(entries) = self.type_fields.as_mut_untracked().get_mut(k) {
                    entries.retain(|e| e.0 != file);
                    if entries.is_empty() {
                        self.type_fields.remove(k);
                    }
                }
            }
            for k in &old_keys.go_package_symbol_keys {
                t_go_pkg_syms.insert(k.clone());
                if let Some(entries) = self.go_package_symbols.as_mut_untracked().get_mut(k) {
                    entries.retain(|e| e.0 != file);
                    if entries.is_empty() {
                        self.go_package_symbols.remove(k);
                    }
                }
            }
            for k in &old_keys.go_package_method_keys {
                t_go_pkg_methods.insert(k.clone());
                if let Some(entries) = self.go_package_methods.as_mut_untracked().get_mut(k) {
                    entries.retain(|e| e.0 != file);
                    if entries.is_empty() {
                        self.go_package_methods.remove(k);
                    }
                }
            }
            for k in &old_keys.inert_value_keys {
                t_inert_values.insert(k.clone());
                self.inert_values.remove(k);
            }

            // Direct `file`-keyed maps/sets.
            t_file_symbols.insert(file.to_string());
            self.file_symbols.note_fingerprint(file, &mut before);
            self.file_symbols.remove(file);
            self.path_module_bindings
                .note_fingerprint(file, &mut before);
            self.path_module_bindings.remove(file);
            self.py_search_dirs.note_fingerprint(file, &mut before);
            self.py_search_dirs.remove(file);
            self.rust_site_scope.note_fingerprint(file, &mut before);
            self.rust_site_scope.remove(file);
            self.rust_impl_row_files.note_fingerprint(file, &mut before);
            self.rust_impl_row_files.remove(file);
            self.import_bindings.note_fingerprint(file, &mut before);
            self.import_bindings.remove(file);
            self.external_imports.note_fingerprint(file, &mut before);
            self.external_imports.remove(file);
            self.unindexed_local_imports
                .note_fingerprint(file, &mut before);
            self.unindexed_local_imports.remove(file);
            self.external_module_roots
                .note_fingerprint(file, &mut before);
            self.external_module_roots.remove(file);
            self.local_module_roots.note_fingerprint(file, &mut before);
            self.local_module_roots.remove(file);
            self.rust_cargo_external_roots
                .note_fingerprint(file, &mut before);
            self.rust_cargo_external_roots.remove(file);
            self.python_import_binds.note_fingerprint(file, &mut before);
            self.python_import_binds.remove(file);
            self.py_facts_extracted.note_fingerprint(file, &mut before);
            self.py_facts_extracted.remove(file);
            self.js_objects.note_fingerprint(file, &mut before);
            self.js_objects.remove(file);

            // `{file}:`-prefixed string maps/sets.
            let colon_prefix = format!("{file}:");
            t_receiver_types.extend(remove_map_prefix(
                &mut self.receiver_types,
                &colon_prefix,
                &mut before,
            ));
            t_scoped_receiver_types.extend(remove_map_prefix(
                &mut self.scoped_receiver_types,
                &colon_prefix,
                &mut before,
            ));
            t_poisoned_receiver_keys.extend(remove_set_prefix(
                &mut self.poisoned_receiver_keys,
                &colon_prefix,
                &mut before,
            ));
            t_declared_types.extend(remove_map_prefix(
                &mut self.declared_types,
                &colon_prefix,
                &mut before,
            ));
            t_field_initializers.extend(remove_map_prefix(
                &mut self.field_initializers,
                &colon_prefix,
                &mut before,
            ));

            // `(file, ...)` composite-keyed maps/sets.
            t_rust_signatures.extend(remove_tuple2_by_file(
                &mut self.rust_signatures,
                file,
                &mut before,
            ));
            t_unexported_symbols.extend(remove_set_tuple2_by_file(
                &mut self.unexported_symbols,
                file,
                &mut before,
            ));
            t_shared_identities.extend(remove_set_tuple2_by_file(
                &mut self.shared_identities,
                file,
                &mut before,
            ));
            t_return_types.extend(remove_tuple2_by_file(
                &mut self.return_types,
                file,
                &mut before,
            ));
            t_qualified_names.extend(remove_tuple2_by_file(
                &mut self.qualified_names,
                file,
                &mut before,
            ));
            t_symbol_parents.extend(remove_tuple2_by_file(
                &mut self.symbol_parents,
                file,
                &mut before,
            ));
            t_scope_children.extend(remove_tuple3_by_file(
                &mut self.scope_children,
                file,
                &mut before,
            ));
            t_scope_locals.extend(remove_set_tuple3_by_file(
                &mut self.scope_locals,
                file,
                &mut before,
            ));
            t_uppercase_local_names.extend(remove_set_tuple2_by_file(
                &mut self.uppercase_local_names,
                file,
                &mut before,
            ));
            t_value_imports.extend(remove_tuple2_by_file(
                &mut self.value_imports,
                file,
                &mut before,
            ));
            t_module_value_types.extend(remove_tuple2_by_file(
                &mut self.module_value_types,
                file,
                &mut before,
            ));
            t_module_value_members.extend(remove_tuple2_by_file(
                &mut self.module_value_members,
                file,
                &mut before,
            ));
            t_module_value_factories.extend(remove_tuple2_by_file(
                &mut self.module_value_factories,
                file,
                &mut before,
            ));
            t_rust_import_targets.extend(remove_tuple3_by_file(
                &mut self.rust_import_targets,
                file,
                &mut before,
            ));
            t_rust_cfg_bodies.extend(remove_set_tuple2_by_file(
                &mut self.rust_cfg_bodies,
                file,
                &mut before,
            ));
            t_rust_method_impls.extend(remove_tuple3_by_file(
                &mut self.rust_method_impls,
                file,
                &mut before,
            ));
            t_rust_local_bindings.extend(remove_tuple3_by_file(
                &mut self.rust_local_bindings,
                file,
                &mut before,
            ));
            t_svelte_store_bindings.extend(remove_tuple3_by_file(
                &mut self.svelte_store_bindings,
                file,
                &mut before,
            ));
            t_svelte_store_factories.extend(remove_tuple2_by_file(
                &mut self.svelte_store_factories,
                file,
                &mut before,
            ));
            t_python_bases.extend(remove_tuple2_by_file(
                &mut self.python_bases,
                file,
                &mut before,
            ));
            t_python_decorated.extend(remove_set_tuple2_by_file(
                &mut self.python_decorated,
                file,
                &mut before,
            ));
            t_python_class_enclosers.extend(remove_tuple2_by_file(
                &mut self.python_class_enclosers,
                file,
                &mut before,
            ));
            t_python_scoped_imports.extend(remove_tuple2_by_file(
                &mut self.python_scoped_import_bindings,
                file,
                &mut before,
            ));
            t_python_ambiguous_scoped.extend(remove_set_tuple2_by_file(
                &mut self.python_ambiguous_scoped_imports,
                file,
                &mut before,
            ));
            t_py_local_rebindings.extend(remove_set_tuple3_by_file(
                &mut self.py_local_rebindings,
                file,
                &mut before,
            ));
            t_py_multi_bound_locals.extend(remove_set_tuple3_by_file(
                &mut self.py_multi_bound_locals,
                file,
                &mut before,
            ));
            t_py_callable_params.extend(remove_set_tuple3_by_file(
                &mut self.py_callable_params,
                file,
                &mut before,
            ));
            t_py_attr_assigns.extend(remove_tuple3_by_file(
                &mut self.py_attr_assigns,
                file,
                &mut before,
            ));
            t_py_tuple_unpacks.extend(remove_tuple3_by_file(
                &mut self.py_tuple_unpacks,
                file,
                &mut before,
            ));
            t_py_return_shapes.extend(remove_tuple2_by_file(
                &mut self.py_return_shapes,
                file,
                &mut before,
            ));
            t_py_fixtures.extend(remove_tuple2_by_file(
                &mut self.py_fixtures,
                file,
                &mut before,
            ));
            t_py_fixture_functions.extend(remove_set_tuple2_by_file(
                &mut self.py_fixture_functions,
                file,
                &mut before,
            ));
            t_py_parametrized_params.extend(remove_tuple2_by_file(
                &mut self.py_parametrized_params,
                file,
                &mut before,
            ));
        }

        let t_rust_crates = self.update_parse_state(changed, &mut before);

        // Phase 2: Re-index each changed file using the shared Pass 1 + Pass 2
        // helpers.
        let mut scratch_slice_types = BTreeSet::new();
        for ext in changed {
            // Note: for Go files, `index_file_pass1` calls `go_model.index` which
            // would append duplicate entries into `go_model.pkgs` if we ran it
            // when `go_model` is already populated. Since `global_surface_hash`
            // already verified `go_model` inputs are unchanged, we skip
            // `go_model.index` by temporarily saving/restoring or guarding —
            // better: run Pass 1 and for Go files skip duplicate `go_model.index`.
            // Wait: `go_model.index` is ONLY called inside `index_file_pass1` for
            // Go files. Let's check: we can simply not re-call `go_model.index`
            // during delta by passing a flag `index_go_model: bool`!
            self.index_file_pass1_inner(ext, &mut scratch_slice_types, false);
        }
        // Both follow globs from file to file, so every changed file has to be
        // back in the tables first: one still missing reads as a file the index
        // never had, whose names may be anything.
        self.update_rust_opaque_publishers(changed, &mut before);
        for ext in changed {
            self.apply_rust_macro_facts_for_file(ext);
        }
        // Pass 2 reads the chains.
        let mut t_reexport_chains: BTreeSet<String> = BTreeSet::new();
        for (key, end) in new_chains {
            self.reexport_chains.note_fingerprint(&key, &mut before);
            match end {
                Some(end) => self.reexport_chains.insert(key.clone(), end),
                None => self.reexport_chains.remove(&key),
            };
            t_reexport_chains.insert(key);
        }
        let asked_before = self.imported_names.len();
        for ext in changed {
            self.index_file_pass2(ext, &universe, &mut scratch_slice_types);
            self.index_rust_local_bindings_for_file(ext);
        }

        // Phase 3: Collect newly inserted keys, stabilize shared `Vec` ordering
        // so fingerprints match cold `index_extractions`, and update
        // `file_surface_digests`.
        for (ext, &(global_hash, exported_hash)) in changed.iter().zip(&new_hashes) {
            let file = ext.file_path.as_str();
            let new_keys = self.compute_shared_table_keys(ext);

            for k in &new_keys.symbol_index_keys {
                t_symbol_index.insert(k.clone());
            }
            for k in &new_keys.selector_keys {
                t_selector_symbols.insert(k.clone());
            }
            for k in &new_keys.entry_name_keys {
                t_entry_names.insert(k.clone());
            }
            for k in &new_keys.type_method_keys {
                t_type_methods.insert(k.clone());
            }
            for k in &new_keys.type_field_keys {
                t_type_fields.insert(k.clone());
            }
            for k in &new_keys.go_package_symbol_keys {
                t_go_pkg_syms.insert(k.clone());
            }
            for k in &new_keys.go_package_method_keys {
                t_go_pkg_methods.insert(k.clone());
            }
            for k in &new_keys.inert_value_keys {
                t_inert_values.insert(k.clone());
            }

            let colon_prefix = format!("{file}:");
            collect_map_prefix(&self.receiver_types, &colon_prefix, &mut t_receiver_types);
            collect_map_prefix(
                &self.scoped_receiver_types,
                &colon_prefix,
                &mut t_scoped_receiver_types,
            );
            collect_set_prefix(
                &self.poisoned_receiver_keys,
                &colon_prefix,
                &mut t_poisoned_receiver_keys,
            );
            collect_map_prefix(&self.declared_types, &colon_prefix, &mut t_declared_types);
            collect_map_prefix(
                &self.field_initializers,
                &colon_prefix,
                &mut t_field_initializers,
            );

            collect_tuple2_by_file(&self.rust_signatures, file, &mut t_rust_signatures);
            collect_set_tuple2_by_file(&self.unexported_symbols, file, &mut t_unexported_symbols);
            collect_set_tuple2_by_file(&self.shared_identities, file, &mut t_shared_identities);
            collect_tuple2_by_file(&self.return_types, file, &mut t_return_types);
            collect_tuple2_by_file(&self.qualified_names, file, &mut t_qualified_names);
            collect_tuple2_by_file(&self.symbol_parents, file, &mut t_symbol_parents);
            collect_tuple3_by_file(&self.scope_children, file, &mut t_scope_children);
            collect_set_tuple3_by_file(&self.scope_locals, file, &mut t_scope_locals);
            collect_set_tuple2_by_file(
                &self.uppercase_local_names,
                file,
                &mut t_uppercase_local_names,
            );
            collect_tuple2_by_file(&self.value_imports, file, &mut t_value_imports);
            collect_tuple2_by_file(&self.module_value_types, file, &mut t_module_value_types);
            collect_tuple2_by_file(
                &self.module_value_members,
                file,
                &mut t_module_value_members,
            );
            collect_tuple2_by_file(
                &self.module_value_factories,
                file,
                &mut t_module_value_factories,
            );
            collect_tuple3_by_file(&self.rust_import_targets, file, &mut t_rust_import_targets);
            collect_set_tuple2_by_file(&self.rust_cfg_bodies, file, &mut t_rust_cfg_bodies);
            collect_tuple3_by_file(&self.rust_method_impls, file, &mut t_rust_method_impls);
            collect_tuple3_by_file(&self.rust_local_bindings, file, &mut t_rust_local_bindings);
            collect_tuple3_by_file(
                &self.svelte_store_bindings,
                file,
                &mut t_svelte_store_bindings,
            );
            collect_tuple2_by_file(
                &self.svelte_store_factories,
                file,
                &mut t_svelte_store_factories,
            );
            collect_tuple2_by_file(&self.python_bases, file, &mut t_python_bases);
            collect_set_tuple2_by_file(&self.python_decorated, file, &mut t_python_decorated);
            collect_tuple2_by_file(
                &self.python_class_enclosers,
                file,
                &mut t_python_class_enclosers,
            );
            collect_tuple2_by_file(
                &self.python_scoped_import_bindings,
                file,
                &mut t_python_scoped_imports,
            );
            collect_set_tuple2_by_file(
                &self.python_ambiguous_scoped_imports,
                file,
                &mut t_python_ambiguous_scoped,
            );
            collect_set_tuple3_by_file(&self.py_local_rebindings, file, &mut t_py_local_rebindings);
            collect_set_tuple3_by_file(
                &self.py_multi_bound_locals,
                file,
                &mut t_py_multi_bound_locals,
            );
            collect_set_tuple3_by_file(&self.py_callable_params, file, &mut t_py_callable_params);
            collect_tuple3_by_file(&self.py_attr_assigns, file, &mut t_py_attr_assigns);
            collect_tuple3_by_file(&self.py_tuple_unpacks, file, &mut t_py_tuple_unpacks);
            collect_tuple2_by_file(&self.py_return_shapes, file, &mut t_py_return_shapes);
            collect_tuple2_by_file(&self.py_fixtures, file, &mut t_py_fixtures);
            collect_set_tuple2_by_file(
                &self.py_fixture_functions,
                file,
                &mut t_py_fixture_functions,
            );
            collect_tuple2_by_file(
                &self.py_parametrized_params,
                file,
                &mut t_py_parametrized_params,
            );

            self.file_surface_digests.insert(
                file.to_string(),
                FileSurfaceDigest {
                    language: ext.language.clone(),
                    global_surface_hash: global_hash,
                    exported_names_hash: exported_hash,
                },
            );
        }

        // Stabilize ordering inside shared `Vec`s touched by changed files.
        for k in &t_symbol_index {
            if let Some(v) = self.symbol_index.as_mut_untracked().get_mut(k) {
                stabilize_by_file(v, |e| e.0.as_str());
            }
        }
        for k in &t_selector_symbols {
            if let Some(v) = self.selector_symbols.as_mut_untracked().get_mut(k) {
                stabilize_by_file(v, |e| e.file.as_str());
            }
        }
        for k in &t_entry_names {
            if let Some(v) = self.entry_names.as_mut_untracked().get_mut(k) {
                v.sort();
            }
        }
        for k in &t_type_methods {
            if let Some(v) = self.type_methods.as_mut_untracked().get_mut(k) {
                stabilize_by_file(v, |e| e.0.as_str());
            }
        }
        for k in &t_type_fields {
            if let Some(v) = self.type_fields.as_mut_untracked().get_mut(k) {
                stabilize_by_file(v, |e| e.0.as_str());
            }
        }
        for k in &t_go_pkg_syms {
            if let Some(v) = self.go_package_symbols.as_mut_untracked().get_mut(k) {
                stabilize_by_file(v, |e| e.0.as_str());
            }
        }
        for k in &t_go_pkg_methods {
            if let Some(v) = self.go_package_methods.as_mut_untracked().get_mut(k) {
                stabilize_by_file(v, |e| e.0.as_str());
            }
        }

        // Phase 4: Recompute fingerprints ONLY for touched buckets.
        let mut mutated = BucketSet::default();
        let fps = &mut self.bucket_fingerprints;

        refresh_map_keys(
            &self.symbol_index,
            &t_symbol_index,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.file_symbols,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.selector_symbols,
            &t_selector_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.entry_names,
            &t_entry_names,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.type_methods,
            &t_type_methods,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.type_fields,
            &t_type_fields,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.go_package_symbols,
            &t_go_pkg_syms,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.go_package_methods,
            &t_go_pkg_methods,
            &before,
            fps,
            &mut mutated,
        );
        let inert_values_changed = refresh_set_keys(
            &self.inert_values,
            &t_inert_values,
            &before,
            fps,
            &mut mutated,
        );

        // Parse state.
        refresh_set_keys(
            &self.declaration_loss_scopes,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.python_dynamic_all,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.rust_opaque_publishers,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.rust_crate_macros,
            &t_rust_crates,
            &before,
            fps,
            &mut mutated,
        );

        // File-keyed tables.
        refresh_map_keys(
            &self.path_module_bindings,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.py_search_dirs,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.rust_site_scope,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.rust_impl_row_files,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.import_bindings,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.external_imports,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.unindexed_local_imports,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.external_module_roots,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.local_module_roots,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.rust_cargo_external_roots,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.python_import_binds,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.py_facts_extracted,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.js_objects,
            &t_file_symbols,
            &before,
            fps,
            &mut mutated,
        );

        // Prefix-keyed tables.
        refresh_map_keys(
            &self.receiver_types,
            &t_receiver_types,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.scoped_receiver_types,
            &t_scoped_receiver_types,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.poisoned_receiver_keys,
            &t_poisoned_receiver_keys,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.declared_types,
            &t_declared_types,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.field_initializers,
            &t_field_initializers,
            &before,
            fps,
            &mut mutated,
        );

        // Composite `(file, ...)`-keyed tables.
        refresh_map_keys(
            &self.rust_signatures,
            &t_rust_signatures,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.unexported_symbols,
            &t_unexported_symbols,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.shared_identities,
            &t_shared_identities,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.return_types,
            &t_return_types,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.qualified_names,
            &t_qualified_names,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.symbol_parents,
            &t_symbol_parents,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.scope_children,
            &t_scope_children,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.scope_locals,
            &t_scope_locals,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.uppercase_local_names,
            &t_uppercase_local_names,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.value_imports,
            &t_value_imports,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.module_value_types,
            &t_module_value_types,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.module_value_members,
            &t_module_value_members,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.module_value_factories,
            &t_module_value_factories,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.rust_glob_names,
            &t_rust_glob_names,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.rust_import_targets,
            &t_rust_import_targets,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.rust_cfg_bodies,
            &t_rust_cfg_bodies,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.rust_method_impls,
            &t_rust_method_impls,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.rust_local_bindings,
            &t_rust_local_bindings,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.svelte_store_bindings,
            &t_svelte_store_bindings,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.svelte_store_factories,
            &t_svelte_store_factories,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.python_bases,
            &t_python_bases,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.python_decorated,
            &t_python_decorated,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.python_class_enclosers,
            &t_python_class_enclosers,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.reexport_chains,
            &t_reexport_chains,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.python_scoped_import_bindings,
            &t_python_scoped_imports,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.python_ambiguous_scoped_imports,
            &t_python_ambiguous_scoped,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.py_local_rebindings,
            &t_py_local_rebindings,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.py_multi_bound_locals,
            &t_py_multi_bound_locals,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.py_callable_params,
            &t_py_callable_params,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.py_attr_assigns,
            &t_py_attr_assigns,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.py_tuple_unpacks,
            &t_py_tuple_unpacks,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.py_return_shapes,
            &t_py_return_shapes,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.py_fixtures,
            &t_py_fixtures,
            &before,
            fps,
            &mut mutated,
        );
        refresh_set_keys(
            &self.py_fixture_functions,
            &t_py_fixture_functions,
            &before,
            fps,
            &mut mutated,
        );
        refresh_map_keys(
            &self.py_parametrized_params,
            &t_py_parametrized_params,
            &before,
            fps,
            &mut mutated,
        );

        let mutated_buckets = Self::into_sorted_buckets(mutated);
        let resolver_mutated = !mutated_buckets.is_empty()
            || inert_values_changed
            || surface_digests_changed
            || self.imported_names.len() != asked_before;
        DeltaIndexOutcome::Applied {
            mutated_buckets,
            inert_values_changed,
            resolver_mutated,
        }
    }
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use crate::resolver::ResolutionStateSnapshot;
    use crate::ResolutionLimits;
    use devmap_extract::extract_file;

    fn extract(path: &str, src: &str) -> Extraction {
        extract_file(path, src)
    }

    #[test]
    fn delta_index_matches_cold_index_across_ts_rust_python_go() {
        let manifests = devmap_extract::ProjectManifests::default();
        let initial = vec![
            extract("a.ts", "export function helper() { return 1; }\n"),
            extract(
                "b.ts",
                "import { helper } from './a';\nexport function run() { return helper(); }\n",
            ),
            extract(
                "lib.rs",
                "pub fn add(a: i32, b: i32) -> i32 { a + b }\npub fn use_add() -> i32 { add(1, 2) }\n",
            ),
            extract(
                "mod.py",
                "def compute(x):\n    return x + 1\n\ndef caller():\n    return compute(2)\n",
            ),
            extract(
                "main.go",
                "package main\nfunc work() int { return 1 }\nfunc main() { _ = work() }\n",
            ),
        ];

        let mut cold_v1 = Resolver::new();
        cold_v1.index_project_manifests(&manifests);
        cold_v1.index_extractions(&initial);

        // Round-trip through snapshot bytes.
        let snap_bytes = cold_v1.to_snapshot_bytes().expect("snapshot bytes");
        let mut delta =
            Resolver::from_snapshot_bytes(&snap_bytes, &manifests).expect("load snapshot");
        assert_eq!(
            delta.bucket_fingerprints_sorted(),
            cold_v1.bucket_fingerprints_sorted(),
            "loaded snapshot fingerprints must equal original"
        );

        // Edit body + add a local helper in TS, Rust, Python, Go.
        let edited_b = extract(
            "b.ts",
            "import { helper } from './a';\nfunction localOnly() { return 42; }\nexport function run() { return helper() + localOnly(); }\n",
        );
        let edited_rs = extract(
            "lib.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b + 1 }\npub fn use_add() -> i32 { add(3, 4) }\n",
        );
        let edited_py = extract(
            "mod.py",
            "def compute(x):\n    return x + 2\n\ndef caller():\n    return compute(9)\n",
        );
        let edited_go = extract(
            "main.go",
            "package main\nfunc work() int { return 2 }\nfunc main() { _ = work() }\n",
        );

        let prior_changed = vec![
            initial[1].clone(),
            initial[2].clone(),
            initial[3].clone(),
            initial[4].clone(),
        ];
        let outcome = delta.update_extractions_delta(
            &[
                edited_b.clone(),
                edited_rs.clone(),
                edited_py.clone(),
                edited_go.clone(),
            ],
            &prior_changed,
            &[],
        );
        match outcome {
            DeltaIndexOutcome::Applied {
                mutated_buckets, ..
            } => {
                assert!(!mutated_buckets.is_empty());
            }
            DeltaIndexOutcome::FallbackRequired(reason) => {
                panic!("expected Applied, got FallbackRequired({reason})");
            }
        }

        let updated_corpus = vec![
            initial[0].clone(),
            edited_b,
            edited_rs,
            edited_py,
            edited_go,
        ];
        let mut cold_v2 = Resolver::new();
        cold_v2.index_project_manifests(&manifests);
        cold_v2.index_extractions(&updated_corpus);

        assert_eq!(
            delta.bucket_fingerprints_sorted(),
            cold_v2.bucket_fingerprints_sorted(),
            "delta-updated bucket fingerprints must match cold index_extractions bit-for-bit"
        );

        // Now verify `resolve_delta_with_limits` produces bit-for-bit identical
        // edges & unresolved references compared to cold `resolve_all_with_limits`.
        let mut r1 = Resolver::new();
        r1.index_project_manifests(&manifests);
        r1.index_extractions(&initial);
        let initial_reuse = r1
            .resolve_all_with_limits_reusing(
                &initial,
                ResolutionLimits::default(),
                Default::default(),
            )
            .expect("initial resolve");
        let initial_state = ResolutionStateSnapshot::from_full_resolve(
            &initial,
            initial_reuse.result.edges,
            initial_reuse.result.unresolved,
            initial_reuse.file_index_deps,
            initial_reuse.budget,
        );
        let state_bytes = initial_state.to_bytes().expect("encode resolution state");
        let mut loaded_state =
            ResolutionStateSnapshot::from_bytes(&state_bytes).expect("decode resolution state");

        let changed = vec![
            updated_corpus[1].clone(),
            updated_corpus[2].clone(),
            updated_corpus[3].clone(),
            updated_corpus[4].clone(),
        ];
        let changed_set: BTreeSet<String> = changed.iter().map(|e| e.file_path.clone()).collect();
        let outcome = r1.update_extractions_delta(&changed, &prior_changed, &[]);
        let mutated = match outcome {
            DeltaIndexOutcome::Applied {
                mutated_buckets, ..
            } => mutated_buckets,
            DeltaIndexOutcome::FallbackRequired(r) => panic!("unexpected fallback: {r}"),
        };
        let invalidated_paths = loaded_state.invalidated_files(&mutated, &changed_set);
        let invalidated: Vec<Extraction> = updated_corpus
            .iter()
            .filter(|e| invalidated_paths.contains(&e.file_path))
            .cloned()
            .collect();
        r1.resolve_delta_with_limits(
            &changed,
            &invalidated,
            &[],
            &mut loaded_state,
            ResolutionLimits::default(),
        )
        .expect("delta resolve");

        let delta_result = loaded_state.into_resolution_result(&r1);
        let cold_result = cold_v2
            .resolve_all_with_limits(&updated_corpus, ResolutionLimits::default())
            .expect("cold resolve");

        assert_eq!(
            serde_json::to_string(&delta_result.edges).unwrap(),
            serde_json::to_string(&cold_result.edges).unwrap(),
            "delta-resolved edges must match cold resolve_all bit-for-bit"
        );
        assert_eq!(
            serde_json::to_string(&delta_result.unresolved).unwrap(),
            serde_json::to_string(&cold_result.unresolved).unwrap(),
            "delta-resolved unresolved ledger must match cold resolve_all bit-for-bit"
        );
    }

    /// A field assigned two types has none. When an edit takes the second
    /// assignment away, the note of the conflict must go with it: an update
    /// clears an edited file's rows by the start of their keys.
    #[test]
    fn a_field_gets_its_type_back_when_the_conflict_is_edited_away() {
        const PY: &str = "from work import Foo, Bar\n\nclass A:\n    def __init__(self):\n        \
            self.x = Foo()\n\n    def go(self):\n        self.x.run()\n";
        const TS: &str = "import { Foo, Bar } from './work';\nexport class A {\n  \
            constructor() { this.x = new Foo(); }\n  go() { this.x.run(); }\n}\n";
        let work_py = extract(
            "work.py",
            "class Foo:\n    def run(self):\n        pass\n\nclass Bar:\n    def run(self):\n        pass\n",
        );
        let work_ts = extract(
            "work.ts",
            "export class Foo { run() {} }\nexport class Bar { run() {} }\n",
        );
        let conflicting_py = format!("{PY}\n    def reset(self):\n        self.x = Bar()\n");
        let conflicting_ts = TS.replace("  go()", "  reset() { this.x = new Bar(); }\n  go()");
        let before = vec![
            work_py.clone(),
            work_ts.clone(),
            extract("a.py", &conflicting_py),
            extract("a.ts", &conflicting_ts),
        ];
        let after = vec![work_py, work_ts, extract("a.py", PY), extract("a.ts", TS)];
        let bound = |edges: &[crate::ResolvedEdge]| {
            edges
                .iter()
                .filter(|edge| {
                    edge.source_symbol.ends_with("::A.go")
                        && edge.target_symbol.ends_with("::Foo.run")
                })
                .count()
        };

        let mut resolver = Resolver::new();
        resolver.index_extractions(&before);
        let first = resolver
            .resolve_all_with_limits_reusing(
                &before,
                ResolutionLimits::default(),
                Default::default(),
            )
            .expect("first resolve");
        assert_eq!(bound(&first.result.edges), 0, "fixture");
        let mut state = ResolutionStateSnapshot::from_full_resolve(
            &before,
            first.result.edges,
            first.result.unresolved,
            first.file_index_deps,
            first.budget,
        );

        let changed = vec![after[2].clone(), after[3].clone()];
        let changed_set: BTreeSet<String> = changed.iter().map(|e| e.file_path.clone()).collect();
        let mutated = match resolver.update_extractions_delta(&changed, &before[2..], &[]) {
            DeltaIndexOutcome::Applied {
                mutated_buckets, ..
            } => mutated_buckets,
            DeltaIndexOutcome::FallbackRequired(r) => panic!("unexpected fallback: {r}"),
        };
        let invalidated_paths = state.invalidated_files(&mutated, &changed_set);
        let invalidated: Vec<Extraction> = after
            .iter()
            .filter(|e| invalidated_paths.contains(&e.file_path))
            .cloned()
            .collect();
        resolver
            .resolve_delta_with_limits(
                &changed,
                &invalidated,
                &[],
                &mut state,
                ResolutionLimits::default(),
            )
            .expect("delta resolve");
        let updated = state.into_resolution_result(&resolver);

        let mut cold = Resolver::new();
        cold.index_extractions(&after);
        let expected = cold
            .resolve_all_with_limits(&after, ResolutionLimits::default())
            .expect("cold resolve");
        assert_eq!(bound(&expected.edges), 2, "fixture");
        assert_eq!(bound(&updated.edges), 2);
        assert_eq!(
            resolver.bucket_fingerprints_sorted(),
            cold.bucket_fingerprints_sorted()
        );
    }

    /// A Go body edit that changes the file's length moves the span of every
    /// later function and nothing another file can see: the delta path takes it,
    /// and the Go model it keeps is the one a cold index builds, byte for byte.
    #[test]
    fn a_length_changing_go_body_edit_stays_on_the_delta_path() {
        let manifests = devmap_extract::ProjectManifests::default();
        let source = |body: &str| {
            format!(
                "package main\n\
                 type Box[T any] struct {{ item T }}\n\
                 type Tick struct{{}}\n\
                 func (t Tick) Fire() int {{ return 1 }}\n\
                 func work() int {{ {body} }}\n\
                 func (b *Box[T]) Get() T {{ return b.item }}\n\
                 func Pick[T any](b *Box[T]) T {{ return b.Get() }}\n\
                 func main() {{ _ = work(); b := &Box[Tick]{{}}; b.Get().Fire(); Pick(b).Fire() }}\n"
            )
        };
        let initial = vec![extract("main.go", &source("return 1"))];
        let edited = vec![extract(
            "main.go",
            &source("total := 1; total += 41; return total"),
        )];

        let mut delta = Resolver::new();
        delta.index_project_manifests(&manifests);
        delta.index_extractions(&initial);
        let outcome = delta.update_extractions_delta(&edited, &initial, &[]);
        assert!(
            matches!(outcome, DeltaIndexOutcome::Applied { .. }),
            "{outcome:?}"
        );

        let mut cold = Resolver::new();
        cold.index_project_manifests(&manifests);
        cold.index_extractions(&edited);
        assert_eq!(
            delta.bucket_fingerprints_sorted(),
            cold.bucket_fingerprints_sorted()
        );
        // The whole snapshot is not comparable: some of its hash sets encode in
        // iteration order. The Go model, which holds the signatures, is.
        let model = |resolver: &Resolver| {
            crate::resolver::bincodec::to_bytes(&resolver.go_model).expect("encode Go model")
        };
        assert!(
            model(&delta) == model(&cold),
            "a delta-updated Go model must be a cold one"
        );
        let resolved = |resolver: &Resolver| {
            let result = resolver
                .resolve_all_with_limits(&edited, ResolutionLimits::default())
                .expect("resolve");
            (
                serde_json::to_string(&result.edges).unwrap(),
                serde_json::to_string(&result.unresolved).unwrap(),
            )
        };
        let (edges, unresolved) = resolved(&delta);
        assert!(edges.contains("Tick.Fire"), "{edges}");
        assert_eq!((edges, unresolved), resolved(&cold));
    }

    /// Every part of a Go signature other files read still forces a full index.
    #[test]
    fn a_go_signature_edit_still_falls_back() {
        let manifests = devmap_extract::ProjectManifests::default();
        let base = "package main\ntype A struct{}\ntype B struct{}\nfunc (a A) F(x int) int { return x }\nfunc G[T any](t T) T { return t }\n";
        let initial = vec![extract("main.go", base)];
        for (what, from, to) in [
            ("parameter", "F(x int)", "F(x string)"),
            ("result", "F(x int) int", "F(x int) string"),
            ("receiver", "(a A) F", "(a B) F"),
            ("receiver pointer", "(a A) F", "(a *A) F"),
            ("name", "func G[", "func H["),
            ("type parameter", "G[T any](t T) T", "G[U any](t U) U"),
            ("function added", "func G[", "func N() {}\nfunc G["),
        ] {
            let edited = extract("main.go", &base.replacen(from, to, 1));
            let mut resolver = Resolver::new();
            resolver.index_project_manifests(&manifests);
            resolver.index_extractions(&initial);
            let outcome = resolver.update_extractions_delta(&[edited], &initial, &[]);
            assert!(
                matches!(outcome, DeltaIndexOutcome::FallbackRequired(_)),
                "{what}: {outcome:?}"
            );
        }
    }

    #[test]
    fn delta_index_falls_back_cleanly_on_global_surface_mutation() {
        let manifests = devmap_extract::ProjectManifests::default();
        let initial = vec![
            extract("base.ts", "export class Base { run() {} }\n"),
            extract("sub.ts", "export class Sub { run() {} }\n"),
        ];
        let mut resolver = Resolver::new();
        resolver.index_project_manifests(&manifests);
        resolver.index_extractions(&initial);

        // Adding heritage (`extends Base`) mutates `supertypes` / `subtypes`.
        let edited_sub = extract(
            "sub.ts",
            "import { Base } from './base';\nexport class Sub extends Base { run() {} }\n",
        );
        let outcome = resolver.update_extractions_delta(&[edited_sub], &[initial[1].clone()], &[]);
        assert!(
            matches!(outcome, DeltaIndexOutcome::FallbackRequired(_)),
            "heritage change must trigger FallbackRequired"
        );

        // Adding a new file must trigger FallbackRequired.
        let added = extract("new.ts", "export function added() {}\n");
        let outcome = resolver.update_extractions_delta(&[added], &[], &[]);
        assert!(
            matches!(outcome, DeltaIndexOutcome::FallbackRequired(_)),
            "new file must trigger FallbackRequired"
        );

        // Deleting a file must trigger FallbackRequired.
        let outcome = resolver.update_extractions_delta(&[], &[], &["sub.ts".to_string()]);
        assert!(
            matches!(outcome, DeltaIndexOutcome::FallbackRequired(_)),
            "deleted file must trigger FallbackRequired"
        );
    }

    #[test]
    fn delta_index_falls_back_when_prior_extraction_missing_or_mismatched() {
        let manifests = devmap_extract::ProjectManifests::default();
        let initial = vec![
            extract("a.ts", "export function helper() { return 1; }\n"),
            extract(
                "b.ts",
                "import { helper } from './a';\nexport function run() { return helper(); }\n",
            ),
        ];
        let mut resolver = Resolver::new();
        resolver.index_project_manifests(&manifests);
        resolver.index_extractions(&initial);
        let fps_before = resolver.bucket_fingerprints_sorted();

        let edited_b = extract(
            "b.ts",
            "import { helper } from './a';\nfunction localOnly() { return 2; }\nexport function run() { return helper() + localOnly(); }\n",
        );

        // Missing prior extraction must trigger FallbackRequired without mutating state.
        let missing = resolver.update_extractions_delta(std::slice::from_ref(&edited_b), &[], &[]);
        assert!(
            matches!(missing, DeltaIndexOutcome::FallbackRequired(ref msg) if msg.contains("prior extraction unavailable")),
            "expected FallbackRequired for missing prior extraction, got {missing:?}"
        );
        assert_eq!(resolver.bucket_fingerprints_sorted(), fps_before);

        // Mismatched prior extraction (different global surface / exported names) must also fall back.
        let stale_prior = extract(
            "b.ts",
            "import { helper } from './a';\nexport function renamed() { return helper(); }\n",
        );
        let mismatched = resolver.update_extractions_delta(&[edited_b], &[stale_prior], &[]);
        assert!(
            matches!(mismatched, DeltaIndexOutcome::FallbackRequired(ref msg) if msg.contains("digest mismatch")),
            "expected FallbackRequired for mismatched prior extraction, got {mismatched:?}"
        );
        assert_eq!(resolver.bucket_fingerprints_sorted(), fps_before);
    }

    #[test]
    fn resolver_omits_per_file_key_lists_and_compacts_ts_export_graph() {
        // Guardrail: Resolver stores only lightweight per-file surface digests,
        // never the 8 per-file Vec key lists (`FileIndexMeta` was >200 bytes).
        assert!(
            std::mem::size_of::<FileSurfaceDigest>() <= 48,
            "FileSurfaceDigest must stay lightweight (got {} bytes)",
            std::mem::size_of::<FileSurfaceDigest>()
        );

        let manifests = devmap_extract::ProjectManifests::default();
        let corpus = vec![
            extract("leaf1.ts", "export function alpha() { return 1; }\n"),
            extract(
                "leaf2.ts",
                "const internal = 42;\nfunction beta() { return internal; }\n",
            ),
            extract("barrel.ts", "export { alpha } from './leaf1';\n"),
        ];

        let mut resolver = Resolver::new();
        resolver.index_project_manifests(&manifests);
        resolver.index_extractions(&corpus);

        // Only `barrel.ts` has a re-export edge; `leaf1.ts` and `leaf2.ts` must
        // not allocate empty `TsModuleExportNode` entries in `ts_export_graph`.
        let ts_graph = resolver.ts_export_graph.as_untracked();
        assert_eq!(
            ts_graph.len(),
            1,
            "ts_export_graph should only retain modules with re-export edges, got keys: {:?}",
            ts_graph.keys().collect::<Vec<_>>()
        );
        assert!(ts_graph.contains_key("barrel.ts"));
        assert!(!ts_graph.contains_key("leaf1.ts"));
        assert!(!ts_graph.contains_key("leaf2.ts"));

        // Verify old DMRSLV05 header is cleanly rejected on load.
        let mut snap = resolver.to_snapshot_bytes().expect("snapshot bytes");
        assert_eq!(&snap[..8], b"DMRSLV06");
        snap[..8].copy_from_slice(b"DMRSLV05");
        let err = match Resolver::from_snapshot_bytes(&snap, &manifests) {
            Ok(_) => panic!("DMRSLV05 snapshot must be rejected cleanly"),
            Err(err) => err,
        };
        assert!(
            !err.is_empty(),
            "rejected DMRSLV05 snapshot should return a diagnostic error"
        );
    }
}
