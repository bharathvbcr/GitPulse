use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use rayon::prelude::*;

use devmap_extract::model::*;

use crate::model::*;

pub mod bincodec;
mod delta;
mod deps;
use deps::{Fingerprint, TableId, TrackedMap, TrackedSet, TrackedValue, TrackedVec};
mod glob_memo;
mod gotypes;
mod inference;
mod jsobjects;
mod parse_state;
mod published;
mod snapshot;
pub use snapshot::DeltaIndexOutcome;
mod structural;

/// A protocol method's own declaration, and the conformers' declarations of it:
/// `(file, symbol)` pairs.
type ProtocolDispatch = ((String, String), Vec<(String, String)>);
use devmap_extract::tsconfig::TsProject;
use devmap_extract::{GoModule, ProjectManifests};
use gotypes::{GoCall, GoFileIndex, GoModel, DISPATCH_FANOUT_CAP};

mod pytypes;
use pytypes::PythonImportBind;

/// The key a wildcard import (`from m import *`, `export * from 'm'`) takes in
/// `external_imports` and `unindexed_local_imports` when its module is not
/// indexed. Not a spelling any identifier can have, so it never collides with a
/// bound name; it is read by [`Resolver::names_a_non_local_import`], which is
/// why a star import blocks bare-name binding to a namesake.
const STAR_IMPORT: &str = "*";

/// One package-level declaration, as [`Resolver::go_package_symbols`] holds it:
/// the file that declares it, its qualified name, and its kind.
type PackageDecl = (String, String, SymbolKind);

/// Candidate file, kind, language family, and stable qualified identity.
type IndexedSymbol = (String, SymbolKind, LangFamily, Arc<str>);

type CandidateSet = Arc<[(String, String)]>;

/// Outcome of the X42 implicit-receiver lookup (`self.m()` / `this.m()` / …).
///
/// `VirtualOverride` is distinct from “no answer”: a unique declaration on the
/// enclosing type (or a unique inherited one) is still the wrong *deterministic*
/// target when an indexed subtype overrides the same name, because `self` can
/// be that subtype at runtime. Call-site emission must abstain into the
/// unresolved ledger rather than fall through to `SameFile`.
/// Where a Rust path's first segment can be placed.
///
/// `Keyword` is `crate` / `self` / `super`. `Crate` is one indexed crate
/// root of that name. `Child` is a module file under this module and not
/// a crate. `Ambiguous` is a name two crates claim, or a name that is both
/// a child module and a crate. `Unknown` is everything else — `std`, an
/// external crate, a path this file does not contain — and the call ladder
/// leaves it for classification.
enum RustPathRoot {
    Keyword,
    Crate(String),
    Child,
    Ambiguous,
    Unknown,
}

enum RustModulePlace {
    Unique(String),
    Ambiguous,
    Absent,
}

enum ImplicitReceiverAnswer {
    Unique {
        target_file: String,
        target_symbol: String,
        receiver_type: String,
    },
    VirtualOverride,
    /// The Python heritage walk reached a bound before it could answer; the
    /// reason names the bound.
    HeritageCap(String),
}

fn escaped_evidence_bytes(value: &str) -> u64 {
    value.bytes().fold(0u64, |total, byte| {
        // Ordinary printable ASCII is literal in both compact JSON and Rust
        // Debug strings. Keep the six-byte bound for quotes, backslashes,
        // control characters and each UTF-8 byte that may need escaping.
        total.saturating_add(
            if (0x20..=0x7e).contains(&byte) && !matches!(byte, b'"' | b'\\') {
                1
            } else {
                6
            },
        )
    })
}

/// One shared answer to "which declarations does this bare name have, seen
/// from here".
struct GlobalCandidates {
    /// The sorted, distinct targets — or, when a budget cut the set short, its
    /// retained prefix (empty when the lookup was skipped).
    rows: CandidateSet,
    /// How many *distinct targets* the name has. Two declarations that share a
    /// file and a graph identity — `#ifdef` variants of one C function, the
    /// overloads of one method — are one target: an edge names the identity, so
    /// binding to it is true of every declaration at once. Meaningless when
    /// [`Self::cap`] says the lookup was skipped.
    declarations: usize,
    /// Set when a budget degraded this set; see [`CandidateCap`].
    cap: Option<CandidateCap>,
    /// Index bucket IDs read while computing this candidate set, replayed on
    /// cache hits so every caller records the same cross-file dependencies.
    deps: Vec<u64>,
}

/// How a resolution budget degraded one candidate set. Only ever built under
/// [`LimitPolicy::Degrade`]; under `Refuse` the budget is an error instead.
struct CandidateCap {
    /// The budget that was exceeded, by [`ResolutionLimitError::resource`].
    limit: Arc<str>,
    /// `false` when the lookup was skipped outright, so `declarations` and
    /// `rows` say nothing about the name.
    looked_up: bool,
    /// Distinct targets the list held before the cut, so a capped row's dropped
    /// count is `distinct_total - rows.len()` exactly. `declarations` cannot
    /// say it: it counts declarations, and two that share a file and an
    /// identity are one target after the dedup. Zero when the lookup was
    /// skipped.
    distinct_total: usize,
}
type CandidateKey = (LangFamily, String, String);

#[derive(Default)]
struct GlobalCandidateCache {
    sets: BTreeMap<CandidateKey, Arc<GlobalCandidates>>,
    visits: u64,
    retained_bytes: u64,
    /// Escaped-JSON upper bound of every distinct ambiguous list held, charged
    /// once per list however many sites share it.
    evidence_bytes: u64,
    /// `true` on the deterministic degrade pass: a budget that would have
    /// refused the resolution degrades the set instead.
    degrade: bool,
}

fn charge(
    value: &mut u64,
    additional: u64,
    limit: u64,
    resource: &'static str,
) -> Result<(), ResolutionLimitError> {
    let attempted = value.saturating_add(additional);
    if attempted > limit {
        return Err(ResolutionLimitError {
            resource,
            limit,
            attempted,
        });
    }
    *value = attempted;
    Ok(())
}

/// The conservative JSON/Debug upper bound of one candidate list.
fn evidence_bytes_of(candidates: &[(String, String)]) -> u64 {
    candidates.iter().fold(64u64, |total, (file, symbol)| {
        total.saturating_add(16 + escaped_evidence_bytes(file) + escaped_evidence_bytes(symbol))
    })
}

/// Where the name a resolution rung failed on was written.
///
/// The tiers in [`UnresolvedClass`] are stated over evidence, and the evidence
/// available for a name differs by position: a *value* is answered by the
/// scope's bindings, the language's builtins and the file's imports, while a
/// *type* additionally has the qualifier the author wrote beside it and the
/// language's prelude. Passing the position explicitly is what lets
/// [`Resolver::classify_unresolved`] consult only the rungs whose evidence
/// actually exists, instead of a caller pre-deciding which class to file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UsePosition<'a> {
    /// A call or expression-position identifier, with its exact receiver
    /// binding and optional AST receiver metadata. Graph caller scopes cannot
    /// distinguish anonymous callbacks.
    Value {
        receiver_binding: Option<&'a LocalBinding>,
        receiver_kind: Option<devmap_extract::model::ReceiverKind>,
        receiver_dom_type: Option<devmap_extract::model::DomType>,
    },
    /// A type annotation. `types` names the value this annotation types — `t`
    /// for `t *testing.T` — when the extractor recorded one, because that is
    /// the key the `TypeQualifier` sibling was indexed under.
    Type {
        types: Option<&'a str>,
        /// The annotation's own enclosing symbol, `None` when unscoped. Not the
        /// substituted source path, which names no `declared_types` scope.
        scope: Option<&'a str>,
    },
}

impl<'a> UsePosition<'a> {
    fn value_at(extraction: &'a Extraction, start_byte: usize, receiver: Option<&str>) -> Self {
        Self::Value {
            receiver_binding: receiver.and_then(|receiver| {
                extraction
                    .local_binding_at(start_byte, Resolver::path_root(receiver))
                    .or_else(|| extraction.local_binding_at(start_byte, receiver))
            }),
            receiver_kind: None,
            receiver_dom_type: None,
        }
    }

    fn call_at(extraction: &'a Extraction, call: &'a devmap_extract::model::ExtractedCall) -> Self {
        let receiver = call.receiver_expr.as_deref();
        Self::Value {
            receiver_binding: receiver.and_then(|receiver| {
                extraction
                    .local_binding_at(call.span.start_byte, Resolver::path_root(receiver))
                    .or_else(|| extraction.local_binding_at(call.span.start_byte, receiver))
            }),
            receiver_kind: call.receiver_kind,
            receiver_dom_type: call.receiver_dom_type,
        }
    }
}

/// Member index keyed by `(LangFamily, type_name, member_name)` -> `(file, qualified_name)`.
type TypeMemberIndex = TrackedMap<(LangFamily, String, String), Vec<(String, String)>>;

/// Whether a file's stylesheet applies to the whole document.
///
/// True for a standalone stylesheet and for a plain page; false for every
/// template language, because Svelte, Vue and Astro each scope a component's
/// `<style>` to that component's own elements. Keyed on the language rather than
/// the extension so the one place that decides it is the same place
/// `detect_language` already answered.
///
/// `:global(.x)` in a component is deliberately **not** detected. It is the one
/// way a component legitimately declares a document-wide class, and honouring it
/// would need the extractor to mark the declaration — a field on the payload. So
/// a `:global` class answers its own file and nothing else: a missing edge, which
/// a reader can see, rather than a wrong one, which they cannot.
fn is_global_stylesheet(language: &str) -> bool {
    matches!(language, "css" | "html")
}

/// One file's declaration of a markup or stylesheet identity.
///
/// The flag is what makes cross-file resolution decidable. A component's
/// `<style>` is **scoped**: Svelte, Vue and Astro each compile it to rules that
/// match only that component's own elements, so a `.selected` declared in
/// `TaskBoard.svelte` cannot style `BranchList.svelte`'s markup, and an edge
/// saying otherwise is false however unique the name is. A standalone
/// stylesheet, and a `<style>` in a plain page, are global and can.
///
/// Measured on GitPulse before this flag existed: 672 cross-file selector edges,
/// 668 of them into the global `src/app.css` and correct, and three of the
/// remaining four into another component's scoped stylesheet and wrong.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SelectorDeclaration {
    file: String,
    /// Whether the declaring file's stylesheet is document-wide: a `.css`,
    /// `.scss` or `.less` file, or an `.html` page.
    in_global_sheet: bool,
}

/// One Python file's `sys.path`, as far as its own source fixes it.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct PySearchPath {
    /// Module-level inserts: the byte offset of each, and its repo-relative
    /// directory. An import after the offset resolves through it.
    entries: Vec<(usize, String)>,
    /// Directories inserted inside a function or class body. Such an insert
    /// may run before any import in the file, so it only vetoes: a module it
    /// could supply is not linked through `entries` unless both name the
    /// same file.
    vetoes: Vec<String>,
    /// An insert this file makes somewhere the source does not fix — an
    /// unreadable in-function directory, or one above the repository root —
    /// could supply any module, so no `sys.path`-derived link is made.
    veto_all: bool,
}

/// `(file, scope)` → local name → the `(file, declared name)` that import binds, or none.
type ScopedImportBindings =
    TrackedMap<(String, String), BTreeMap<String, Option<(String, String)>>>;

/// `(file, parent scope, bare name)` → what that scope declares by that name.
type ScopeChildren = TrackedMap<(String, String, String), Vec<(SymbolKind, Arc<str>)>>;

impl Fingerprint for SelectorDeclaration {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        self.file.fingerprint(h);
        self.in_global_sheet.fingerprint(h);
    }
}

impl Fingerprint for PySearchPath {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        self.entries.fingerprint(h);
        self.vetoes.fingerprint(h);
        self.veto_all.fingerprint(h);
    }
}

impl Fingerprint for devmap_extract::model::PyReturnFact {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for devmap_extract::model::SwiftTypeAlias {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for devmap_extract::model::KotlinFnFact {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for devmap_extract::model::KotlinCallTypeArg {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for devmap_extract::model::CppTemplateFnFact {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for devmap_extract::model::CppCallTypeArg {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for PythonImportBind {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for jsobjects::FileObjects {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for rust_site_scope::RustRestrictedHop {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for rust_site_scope::RustRestrictedGlobTarget {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for rust_site_scope::CrateMacros {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

impl Fingerprint for rust_site_scope::RustImplRecord {
    fn fingerprint(&self, h: &mut deps::DetHasher) {
        deps::fingerprint_debug(self, h);
    }
}

type RustLocalSummary = (Option<String>, Option<String>, Option<String>);

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Resolver {
    symbol_index: TrackedMap<String, Vec<IndexedSymbol>>,
    file_symbols: TrackedMap<String, Vec<String>>, // file_path -> symbol_names
    /// Markup and stylesheet declarations, by their selector-form name:
    /// `[data-add-repo]`, `.nav-heading`, `#repo-heading`, `--gap-x` -> the
    /// files that declare them, deduplicated and sorted.
    ///
    /// **A second namespace, on purpose.** These names do not live in the same
    /// space as identifiers, and `symbol_index` is keyed by qualified name for
    /// rungs that reason about imports, receivers and packages — none of which a
    /// CSS class has. Putting them in one index would let the code ladder's
    /// unique-global rung answer a class with a function: a class called `menu`
    /// is not `fn menu`, and an edge between them is a fabrication, not a
    /// coarser answer. Kept apart, the only thing that can answer a selector is
    /// a markup or stylesheet declaration.
    selector_symbols: TrackedMap<String, Vec<SelectorDeclaration>>,
    /// Entry points a runtime dispatches by name — Metal `kernel`, `vertex` and
    /// `fragment` functions, plain or stamped by a macro — by bare name, to the
    /// files that declare them, deduplicated and sorted.
    ///
    /// The only thing that can answer a [`ReferenceKind::EntryName`], and kept
    /// out of `symbol_index` for the reason `selector_symbols` is: a string
    /// naming `"reduce"` is not a reference to every `fn reduce`, and only a
    /// declaration the runtime itself looks up by name is a target a string can
    /// mean.
    entry_names: TrackedMap<String, Vec<String>>,
    /// Every indexed file, grouped by its parent directory, each group sorted.
    ///
    /// Three call sites answered "which files sit directly in this directory"
    /// by scanning *every* key of `file_symbols` and calling `parent_dir` on
    /// each: `go_files_in_dir`, the package-suffix fallback in
    /// `resolve_go_import`, and `files_in_dir_with_extensions`. Go import
    /// resolution calls the first up to four times per import, so the cost was
    /// O(imports x files in the repository) — and `parent_dir` allocates twice
    /// per call, through `Path::parent` and `to_string_lossy().replace()`.
    ///
    /// Measured on scholarlm (1,942 Go files) with `sample`: 500 of the 825
    /// samples inside `index_extractions` were this scan, 267 of them in
    /// `parent_dir` alone.
    ///
    /// Grouping once costs one `parent_dir` per file per build and turns each
    /// of those scans into a lookup. Built from `file_symbols` rather than from
    /// the extractions so it holds exactly the population the scans walked —
    /// `file_symbols` takes an entry per extraction unconditionally, including
    /// files that declare no symbol.
    files_by_dir: TrackedMap<String, Vec<String>>,
    /// Indexed `.py` files grouped by file name, for the suffix rung of a
    /// Python path load (see [`Self::resolve_path_load`]). Built once, so a
    /// file of thousands of loads costs one lookup each rather than a scan of
    /// the corpus each.
    py_files_by_name: TrackedMap<String, Vec<String>>,
    /// Per-file `(scope, local)` → the file a path-loaded Python module
    /// handle names (`module = module_from_spec(spec)` and friends).
    ///
    /// Deliberately not `import_bindings`, which is per file with **no scope
    /// test**: a handle bound inside one function would bind the same name in
    /// every other function of the file. `scope` is the binding's
    /// `LocalBinding::scope` identity, `None` for a module global.
    path_module_bindings: TrackedMap<String, BTreeMap<(Option<String>, String), String>>,
    /// Per-file `sys.path` entries of a Python file, resolved to
    /// repo-relative directories. Read only for that file — see
    /// [`Self::resolve_via_search_dirs`].
    py_search_dirs: TrackedMap<String, PySearchPath>,
    /// Rust crate name, spelled as a `use` spells it, -> that crate's `src`
    /// root. `None` where two indexed crates claim the same name.
    ///
    /// `use devmap_store::CURRENT_SCHEMA_VERSION;` is how one crate names
    /// another, and nothing mapped that name to a file. The crate-relative rung
    /// derives its root from the *importer's* path — the innermost `src` above
    /// it — which is right for `crate::` and answers nothing here: an
    /// integration test lives in `tests/`, has no `src` ancestor at all, and
    /// fell back to a literal `src` that matches no workspace member.
    ///
    /// Built from indexed roots rather than from manifests, so the entry exists
    /// only where the crate's own `lib.rs` is in the corpus. Cargo's name
    /// normalisation is the one assumption: a directory `devmap-store` is the
    /// crate `devmap_store`, which is the convention every crate in this
    /// workspace follows and the only bridge between the two spellings.
    /// Ambiguity abstains rather than picking, the same rule
    /// [`Self::unique_basename`] follows.
    rust_crate_roots: TrackedMap<String, Option<String>>,
    /// Per-crate dependency root maps keyed by owning manifest directory
    /// (`RustCrateManifest::dir`), mapping each Cargo dependency's local code
    /// spelling (`RustDependency::name`) to its target crate's source root
    /// (`Some(src_root)`), or `None` when the dependency is external,
    /// unresolved-inherited, or ambiguous. Checked before global
    /// `rust_crate_roots` so `package = "..."` renames and `path = "..."`
    /// targets resolve accurately without poisoning duplicate names.
    rust_crate_dep_roots: TrackedMap<String, BTreeMap<String, Option<String>>>,
    /// The `Cargo.toml` packages the manifest pass read, so a crate is also
    /// known by the names its manifest gives it — `[package] name` and `[lib]
    /// name` — and not only by its directory. Set by
    /// [`Self::index_project_manifests`], which a caller runs before
    /// [`Self::index_extractions`]; that one builds `rust_crate_roots` from it.
    #[serde(skip, default = "snapshot::default_rust_manifest_crates")]
    rust_manifest_crates: TrackedVec<devmap_extract::RustCrateManifest>,
    /// Indexed crate root files a manifest places by hand (`[lib] path`,
    /// `[[bin]] path`), keyed by the directory each keeps its modules in.
    /// The path convention (`src/lib.rs`, `src/main.rs`) cannot see them: a
    /// library at `lib/core.rs` has no `src` ancestor to be relative to and a
    /// stem that reads as a leaf module. Built with `rust_crate_roots`.
    rust_declared_roots: TrackedMap<String, BTreeSet<String>>,
    /// The library root file a manifest's `[lib] path` names, by the directory
    /// `rust_crate_roots` records for that crate — what a bare crate name is.
    rust_declared_libs: TrackedMap<String, String>,
    /// The Python source roots each manifest declares, deepest directory
    /// first. Set by [`Self::index_project_manifests`]; read by
    /// [`Self::python_root_candidates`].
    #[serde(skip, default = "snapshot::default_python_manifest_roots")]
    python_manifest_roots: TrackedVec<devmap_extract::pyproject::PythonSourceRoots>,
    /// Top-level Python package name → the directories that hold a package of
    /// that name (`<dir>/<name>/__init__.py` indexed, `<dir>/__init__.py`
    /// not). The no-manifest fallback: a name held by exactly one directory
    /// is importable from it.
    py_package_parents: TrackedMap<String, BTreeSet<String>>,
    /// The Swift targets the manifests declare; see [`Self::swift_modules_of`].
    #[serde(skip, default = "snapshot::default_swift_targets")]
    swift_targets: TrackedVec<devmap_extract::SwiftTarget>,
    /// `(file, qualified name)` → the header a Rust function was declared
    /// with. Read by the rungs that type a binding from a return type or a
    /// closure parameter; see `devmap_extract::rustsig`.
    rust_signatures: TrackedMap<(String, String), String>,
    /// `(file, qualified name)` of every declaration the language hides from
    /// other files: a Swift `private`/`fileprivate`, a non-exported binding of
    /// a TS/JS module, a non-`pub` Rust item. Read by the bare-name rung so
    /// it never binds a name its caller cannot see (S2).
    unexported_symbols: TrackedSet<(String, String)>,
    /// `<file>::<exported name>` -> the file that declares it, for
    /// `export { x } from './m'`. See `compute_reexport_chains`.
    reexport_chains: TrackedMap<String, String>,
    /// TypeScript / JavaScript module export graph: per-file outgoing named,
    /// namespace (`export * as ns`), and wildcard (`export *`) re-export edges.
    ts_export_graph: TrackedMap<String, ts_export_graph::TsModuleExportNode>,
    /// Set when the glob expansion behind `reexport_chains` or restricted
    /// Rust glob expansion stopped at `REEXPORT_GLOB_MAX_HOPS`, so the chains
    /// are a partial map. See [`Self::reexport_glob_cutoff`].
    reexport_glob_cutoff: TrackedValue<Option<ReexportGlobCutoff>>,
    /// Rust: `<file>::<local>` -> restricted re-export hop (`pub(crate)`,
    /// `pub(super)`, `pub(in path)`), plus demoted `pub use` hops over
    /// crate-/module-restricted declarations.
    rust_restricted_reexports: TrackedMap<String, rust_site_scope::RustRestrictedHop>,
    /// Rust: `<file>` -> module files glob-imported with restricted visibility.
    rust_restricted_module_globs:
        TrackedMap<String, Vec<rust_site_scope::RustRestrictedGlobTarget>>,
    /// Rust: `<file>::<local>` keys where a restricted explicit `use` and a
    /// glob in the same file collide (or two globs publish different targets).
    rust_glob_collisions: TrackedSet<String>,
    /// Rust: `<file>::<local>` claimed by any restricted explicit `use`.
    rust_restricted_claims: TrackedSet<String>,
    /// Rust: demoted public-glob hops over restricted declarations.
    rust_demoted_chains: TrackedMap<String, rust_site_scope::RustRestrictedHop>,
    /// Rust: `<file>` -> the module files its `pub use m::*;` globs name. A
    /// module path segment that is no child of a file may be a module one of
    /// these publishes (see `rust_module_through_globs`).
    rust_module_globs: TrackedMap<String, Vec<String>>,
    /// Rust files whose set of published names the index cannot be sure it
    /// holds whole: an item-position macro invocation, a partial parse, or a
    /// `pub use m::*;` whose source is not indexed.
    rust_opaque_publishers: TrackedSet<String>,
    /// What could rebind a macro name, per crate (see `rust_site_scope::NO_MANIFEST`
    /// and `rust_site_scope::rust_crate_key_in` for what a crate is).
    rust_crate_macros: TrackedMap<String, rust_site_scope::CrateMacros>,
    /// The crate key of every indexed Rust file, so a call site's crate is one
    /// lookup rather than a scan of the manifests.
    rust_crate_of_file: TrackedMap<String, String>,
    /// For a glob import written in a block of a file's own module, keyed by
    /// `(file, import start byte)`: every name the glob might provide, with the
    /// one declaration it comes from (`None` when that is not one declaration).
    /// Present only when the index can prove the set whole.
    rust_glob_names: TrackedMap<(String, usize), rust_site_scope::GlobNames>,
    /// Root-down Rust crate-instance and module-parent graph (replaces `rust_path_modules`
    /// and `rust_crate_src_root`).
    rust_module_graph: rust_site_scope::RustModuleGraph,
    /// Rust: `<file>` -> the module files its `use m::*;` globs name, private
    /// ones included. A child module sees what its parent's private globs
    /// brought in, which `rust_module_globs` (the `pub use` surface) does not say.
    rust_scope_globs: TrackedMap<String, Vec<String>>,
    /// Rust: `<file>` -> `(name, file, name)` for each unaliased name its `use`
    /// lines import by name. The same child-module visibility as the globs above.
    rust_scope_named: TrackedMap<String, Vec<(String, String)>>,
    /// `<file>` -> the local binding its `export default` publishes. What an
    /// importer's `import X from` and a barrel's `export { default } from` ask
    /// for by the name `default`; see `default_binding`.
    default_exports: TrackedMap<String, String>,
    receiver_types: TrackedMap<String, String>, // (file_path:var_name) -> ClassType
    /// (file_path:enclosing_symbol:var_name) -> ClassType.
    ///
    /// A receiver variable belongs to one method, not to a whole file. Keying
    /// only by file let `func (s *A)` and `func (s *B)` in one file collide
    /// (SC9). Both maps refuse to answer once a key is claimed by two types.
    scoped_receiver_types: TrackedMap<String, String>,
    /// Keys claimed by more than one type, in either map. Never resolved:
    /// abstaining is correct, answering with the winner of a race is not.
    poisoned_receiver_keys: TrackedSet<String>,
    type_methods: TypeMemberIndex,
    type_fields: TypeMemberIndex,
    /// `(family, type name)` -> the type names it declares as supertypes.
    ///
    /// X42. Built from the `Heritage` / `HeritageInterface` references the
    /// extractor already emits — the same rows that produce `Extends` and
    /// `Implements` edges — so nothing new is parsed and no naming convention
    /// is consulted. It exists because `self.m()` where `m` is declared by a
    /// base class is a *receiver-type* fact, and until this map there was no
    /// way to state it: the ladder fell through to the global rung and bound
    /// the call by bare name, at HIGH, to whichever declaration happened to be
    /// unique.
    ///
    /// Flat by bare type name, exactly as `type_methods` is, so it adds no
    /// namespace imprecision that map does not already carry — and the walk
    /// that reads it refuses to continue through a type name two files declare,
    /// where the chain stops being identifiable.
    supertypes: TrackedMap<(LangFamily, String), BTreeSet<String>>,
    /// `(file, subtype)` -> the bases that file's `class` statement writes, in
    /// source order, for Python only. A dotted base (`pkg.Base`) is one entry
    /// spelled with its dots, because it names a module's member and the last
    /// segment alone names no class.
    ///
    /// [`Self::supertypes`] is flat by bare name, so two classes of one name in
    /// two files share one entry. A Python class is identified by the file that
    /// declares it, and its bases by the file's own imports, so this table is
    /// the per-declaration half the `pytypes` walk reads before it falls back
    /// to the flat one.
    python_bases: TrackedMap<(String, String), Vec<String>>,
    /// `file` -> local name -> everything the file's Python imports bind that
    /// name to. A name bound to more than one thing is not a name the file
    /// can be read as meaning one module at a class statement.
    python_import_binds: TrackedMap<String, BTreeMap<String, BTreeSet<PythonImportBind>>>,
    /// `(file, callable qualified name)` for every Python function or method a
    /// decorator may wrap. See [`pytypes::python_decorated_callables`].
    python_decorated: TrackedSet<(String, String)>,
    /// `(file, class name)` -> what each class of that name is written inside:
    /// `(enclosing identity, whether it is a callable)`. Read from the symbols'
    /// spans, because a class in a function and a class in a same-named class
    /// share one identity.
    python_class_enclosers: TrackedMap<(String, String), Vec<(String, bool)>>,
    /// The Python files whose `__all__` is not the literal list the extractor
    /// reads names from, so `from m import *` may take any name they bind. See
    /// [`pytypes::python_all_is_dynamic`].
    python_dynamic_all: TrackedSet<String>,
    /// Which names of which file an import or a re-export anywhere in the corpus
    /// asks for, as `published::import_key`s. No rung reads it: it tells
    /// [`Self::update_extractions_delta`] whether an edit moves a name another
    /// file's index entries were built from. A file-scoped update adds to it and
    /// takes nothing out, which can cost a full index and never an answer.
    imported_names: BTreeSet<u64>,
    /// `(file, function or class qualified name)` -> what each import written
    /// in that scope binds its local name to; `None` when it resolved to no
    /// file or the scope imports the name from two places. The flat
    /// `import_bindings` keeps only module-scope imports for a name the module
    /// binds; this is where the function's own live.
    python_scoped_import_bindings: ScopedImportBindings,
    /// `(file, name)` that several functions import differently and the module
    /// does not import: the flat table holds one of them, so a read that no
    /// function's own scope answers has no binding.
    python_ambiguous_scoped_imports: TrackedSet<(String, String)>,
    /// Files for which uncapped `Extraction::py_facts` (schema v113+) was indexed.
    py_facts_extracted: TrackedSet<String>,
    /// `(file, scope, name)` for non-import local bindings inside a Python callable.
    py_local_rebindings: TrackedSet<(String, String, String)>,
    /// `(file, scope, name)` for locals with >1 binding site in a Python callable.
    py_multi_bound_locals: TrackedSet<(String, String, String)>,
    /// `(file, scope, name)` for parameter names declared on each Python callable.
    py_callable_params: TrackedSet<(String, String, String)>,
    /// `(file, scope, target)` -> `[(receiver, attribute)]` for `target = receiver.attribute`.
    py_attr_assigns: TrackedMap<(String, String, String), Vec<(String, String)>>,
    /// `(file, scope, target)` -> `[(callee, index, arity)]` for `a, b = callee(...)`.
    #[allow(clippy::type_complexity)]
    py_tuple_unpacks: TrackedMap<(String, String, String), Vec<(String, usize, usize)>>,
    /// `(file, function_qname)` -> direct `return`/`yield` shapes.
    py_return_shapes: TrackedMap<(String, String), Vec<devmap_extract::model::PyReturnFact>>,
    /// `(file, fixture_name)` -> `[function_qname]` for `@pytest.fixture` definitions.
    py_fixtures: TrackedMap<(String, String), Vec<String>>,
    /// `(file, function_qname)` for callables decorated with `@pytest.fixture`.
    py_fixture_functions: TrackedSet<(String, String)>,
    /// `(file, target_qname)` -> `(param_names, opaque)` for `@pytest.mark.parametrize`.
    py_parametrized_params: TrackedMap<(String, String), (BTreeSet<String>, bool)>,
    /// Reverse of [`Self::supertypes`]: `(family, type name)` → indexed subtypes.
    ///
    /// Built from the same heritage rows. X42's virtual-`self` guard walks this
    /// to see whether an indexed subtype overrides a method the enclosing type
    /// (or a base) uniquely declares — if so, a `ReceiverType` edge would claim
    /// a runtime target the subtype can steal.
    subtypes: TrackedMap<(LangFamily, String), BTreeSet<String>>,
    /// Ruby module inclusion edges (`include M` / `prepend M` from `heritage.rs`):
    /// `module name` → indexed classes/modules that include or prepend it.
    ruby_mixin_includers: TrackedMap<String, BTreeSet<String>>,
    /// Per-file local import name → (target file, exported symbol) for import-scoped calls (G6).
    import_bindings: TrackedMap<String, BTreeMap<String, (String, String)>>,
    /// Indexed files each C-family file directly `#include`s / `#import`s.
    /// Unlike named-import languages, `#include "s.hpp"` imports every
    /// declaration in `s.hpp` rather than binding each type name in
    /// `import_bindings`, so `type_method_target` checks this set to
    /// corroborate `Type::static_method()` calls.
    cstyle_included_files: TrackedMap<String, BTreeSet<String>>,
    /// `(importing file, local name)` → the `(file, name)` that **declares** the
    /// value a named import binds, for the subset of `import_bindings` that
    /// name a declared value rather than a module.
    ///
    /// `import { svc } from './service'` and `from pkg import obj` bind a
    /// *value*; `import * as service`, `import pkg` and a Python submodule
    /// bound by `from pkg import cmd` bind a *module*. Both land in
    /// `import_bindings` with the same shape, and the module-member rung (2b)
    /// read every one of them as a module: `svc.zzhelper()` bound to a free
    /// function `zzhelper` that merely shares the module, at DETERMINISTIC.
    /// Recorded at the one place the binding is made, because only there is it
    /// known which branch chose the target — inferring it afterwards from
    /// `file_symbols` cannot tell `service.py` declaring `service` from the
    /// module `service` itself.
    value_imports: TrackedMap<(String, String), (String, String)>,
    /// `(file, name)` → the one indexed class a **module-scope** value is an
    /// instance of: `export const svc = new SvcClass()`, Python
    /// `service = Service()`.
    ///
    /// Kept apart from `receiver_types`, whose `file:var` key is written by
    /// every assignment in the file whatever its scope — so a function-local
    /// `const svc = new Other()` would lend the exported `svc` its type. This
    /// map is written only from the declaration's own initializer, and
    /// withdrawn when anything else in the file assigns the name. It is what a
    /// value import is typed by in another file, which is the whole shape of a
    /// singleton service: declared once, called everywhere else.
    module_value_types: TrackedMap<(String, String), String>,
    /// Qualified names of the JS/TS module-scope values the extractor read as a
    /// literal — `export const LIMIT = 3`, `const SCOPE = 'project'`,
    /// `const TABLE = { a: 1 }`. Nothing a call could run: a `LIMIT()` is not a
    /// call to it. See `index_inert_values`.
    inert_values: TrackedSet<String>,
    /// The JS/TS files that state an `export * from …`. `export *` forwards every
    /// name but `default` (ES 15.2.3.5); a file in this set is where a default
    /// import that found nothing is told why.
    star_export_files: TrackedSet<String>,
    /// `(file, name)` → the names a module-scope value's **own declaration**
    /// carries: the shorthand properties of `export const api = { get, post }`
    /// and the methods written inside `export const log = { info() {…} }`.
    ///
    /// The evidence that makes `api.get()` a call to the module's `get`. A
    /// named value import is not a module, so its members are not the
    /// module's free functions in general — `svc.helper()` on a service
    /// instance is never a sibling `function helper` — but an object literal
    /// built from those functions is exactly that. Only a name the literal
    /// itself spells is admitted, so the coincidence stays refused.
    module_value_members: TrackedMap<(String, String), BTreeSet<String>>,
    /// `file` → how each of its module-scope JS/TS const objects is built, in
    /// source order. Read only through [`Self::object_member_target`].
    js_objects: TrackedMap<String, jsobjects::FileObjects>,
    /// Structural object shapes inferred for JS/TS/TSX/Svelte factory functions
    /// and structural `type` aliases via bounded fixed-point propagation.
    structural_types: TrackedMap<structural::StructuralKey, structural::StructuralShape>,
    /// Structural `type` alias name → defining file paths (sorted, deduplicated),
    /// for cross-file lookup when a file refers to a structural type alias.
    structural_aliases_by_name: TrackedMap<String, Vec<String>>,
    /// `(file, scope, name)` → unwrapped nominal payload type `T` for a Svelte
    /// store binding (`Readable<T>`/`Writable<T>`/`writable<T>`/`readable<T>`/
    /// `derived`), or `None` when poisoned by conflicting payload types.
    svelte_store_bindings: TrackedMap<(String, Option<String>, String), Option<String>>,
    /// `(file, type_name)` → unwrapped nominal payload type `T` for an interface
    /// or type alias extending/aliasing `Readable<T>`/`Writable<T>`.
    svelte_store_types: TrackedMap<(String, String), Option<String>>,
    /// `type_name` → unwrapped nominal payload type `T` when every JS/TS file
    /// defining `type_name` as a Svelte store type agrees on `T`.
    svelte_store_types_by_name: TrackedMap<String, Option<String>>,
    /// `(file, factory_name)` → unwrapped nominal payload type `T` for a custom
    /// Svelte store factory function returning `subscribe`.
    svelte_store_factories: TrackedMap<(String, String), Option<String>>,
    /// `(file, qualified name)` → the return type a callable's declaration
    /// writes, as the extractor recorded it. What types a factory-built value;
    /// read only through [`Self::factory_return_type`].
    return_types: TrackedMap<(String, String), String>,
    /// `(file, name)` → the initializer shape of a module-scope value built by
    /// a call that is not a class: `var r = NewRegistry()`, `export const s =
    /// createService()`. Resolved lazily, because the factory may be declared
    /// in a file indexed after this one.
    module_value_factories: TrackedMap<(String, String), (LangFamily, String)>,
    /// `file:scope:var` and `file:var` → the *declared* type name of a value,
    /// whether or not that type is indexed (SC25).
    ///
    /// Distinct from `receiver_types`, which only records a binding when the
    /// type resolves to exactly one indexed `Class`/`Struct` — it exists to
    /// dispatch a method onto a known symbol, so an unindexed type is correctly
    /// no use to it. This map answers the opposite question: *what did the
    /// author write*, so a receiver typed by an external package can be
    /// recognised even though nothing about it is indexable.
    declared_types: TrackedMap<String, String>,
    /// Per-file local import name → module specifier, for imports whose module
    /// resolved to **no indexed file** (SC18).
    ///
    /// This is the evidence that separates "comes from outside the corpus" from
    /// "we failed to resolve it". `strings.TrimSpace` and `useState` are not
    /// resolution defects — the `strings` and `react` imports prove the corpus
    /// never contained them. Populated alongside `import_bindings` from the same
    /// walk, so a specifier lands in exactly one of the two maps.
    external_imports: TrackedMap<String, BTreeMap<String, String>>,
    /// Per-file local import name → module specifier, for imports whose
    /// specifier is **relative** and whose target is not indexed.
    ///
    /// Deliberately not `external_imports`. `.helpers`, `./util`, `super::x`
    /// and `crate::y` are intra-repository by construction: the specifier is
    /// resolved against this file's own directory, so it cannot name anything
    /// outside the corpus. Failing to resolve one means the target was not
    /// indexed — gitignored, over the size cap, generated — which is an index
    /// gap, not evidence that the name comes from outside. Filing it under
    /// `External` launders a gap into the tier printed as not-worth-acting-on.
    ///
    /// Kept as its own map rather than dropped, so the specifier survives as
    /// evidence in the ledger's reason string.
    unindexed_local_imports: TrackedMap<String, BTreeMap<String, String>>,
    /// Per-file set of **module-path roots** this file's imports name, split
    /// into the two halves `external_imports` and `unindexed_local_imports`
    /// already draw: outside the corpus, and repo-relative-but-unindexed.
    ///
    /// X43. A Rust path is addressable without a `use` of its root —
    /// `use serde_json::Value;` makes `Value` a binding but leaves
    /// `serde_json::from_str(...)` written as a path, whose *root* is a key
    /// neither existing map has. These are those roots, derived from the same
    /// walk so the three maps cannot disagree about what a specifier meant.
    ///
    /// Consulted only for a receiver that is syntactically a path (it contains
    /// `::`), which is what keeps a local variable sharing a crate's name out
    /// of reach — a binding cannot contain `::`.
    external_module_roots: TrackedMap<String, BTreeSet<String>>,
    /// Per-file external crate roots seeded from the owning Cargo manifest's
    /// declared external dependencies (excluding reserved stdlib roots `std`,
    /// `core`, and `alloc`, workspace members, own library names, and
    /// `unresolved_inherited` entries).
    rust_cargo_external_roots: TrackedMap<String, BTreeSet<String>>,
    /// Every Rust method name declared in `type_methods` across the corpus,
    /// used to guard chained external-crate classification against masking
    /// repo-local extension traits or impl methods.
    rust_declared_method_names: TrackedSet<String>,
    /// The repo-relative half of the above. A path rooted here is an index gap,
    /// never `External`.
    local_module_roots: TrackedMap<String, BTreeSet<String>>,
    /// (file, bare symbol name) → qualified name. Edge endpoints are graph
    /// identities, not bare words: emitting `open` instead of `app.py::open`
    /// makes an edge unjoinable to the node it names.
    qualified_names: TrackedMap<(String, String), Option<Arc<str>>>,
    /// `(file, qualified name)` identities that more than one callable of one
    /// container declares in that file: Kotlin, Swift, Java, C# and Scala
    /// overloads (`add(Int)` / `add(String)`), whose ids the extractor mints
    /// from the name alone. A call from inside one declaration of such an
    /// identity to the same identity cannot be told from a call to its sibling
    /// overload without the call's arity.
    shared_identities: TrackedSet<(String, String)>,
    /// `(file, qualified name)` → the symbol that declares it, with the file
    /// path standing for "declared at file level".
    ///
    /// A bare `run()` can only reach what is in scope at the call site.
    /// `file_symbols` lists every symbol in the file, instance methods
    /// included, so matching a bare callee against it bound
    /// `def invoke(): run()` to `class C: def run(self)` — code that raises
    /// `NameError` — at DETERMINISTIC, and handed `C.run` a fabricated caller
    /// that shields it from the dead-code pass. Answering "what declares this"
    /// is what makes the scope test possible.
    symbol_parents: TrackedMap<(String, String), String>,
    /// `(file, parent scope, bare name)` → what that scope declares by that name.
    ///
    /// The inverse of `symbol_parents`, keyed so the lexical walk asks one
    /// question per scope. Scanning every same-named symbol of the corpus per
    /// scope made a bare read cost O(types sharing the name): 2,000 types each
    /// declaring `id` retired 10.8x the instructions of 2,000 distinct names.
    scope_children: ScopeChildren,
    #[serde(skip, default = "snapshot::default_go_modules")]
    go_modules: TrackedVec<GoModule>,
    /// Synthetic root `GoModule` prefix inferred from persisted extraction
    /// imports when `go_modules` was empty during `index_extractions`.
    /// Persisted in resolver snapshots so `read_snapshot` restores the exact
    /// same synthetic root module on incremental delta builds.
    synthetic_go_module_prefix: Option<String>,
    /// Whether `go_modules` was supplied for the snapshot currently indexed.
    ///
    /// `index_go_modules` and `index_extractions` are two calls that together
    /// describe one snapshot, and nothing forced them to stay in step: a
    /// `Resolver` reused for a second `index_extractions` kept the first
    /// snapshot's module prefixes and `replace` directives and resolved Go
    /// imports against them — at DETERMINISTIC. Clearing the modules inside
    /// `index_extractions` is not the fix: `devmap-cli` supplies them *first*
    /// (main.rs:1264-1265) and the in-crate Go fixture supplies them second, so
    /// an unconditional clear would break one order or the other.
    ///
    /// This flag makes the reset order-independent instead. Modules survive
    /// exactly one indexing pass; a second pass that was not given a fresh set
    /// resolves without module prefixes, which under-resolves Go imports rather
    /// than resolving them confidently against a stale map.
    #[serde(skip)]
    go_modules_fresh: bool,
    /// TypeScript / JavaScript project configs, deepest directory first: the
    /// `paths` / `baseUrl` mapping a non-relative specifier resolves through.
    #[serde(skip, default = "snapshot::default_ts_projects")]
    ts_projects: TrackedVec<TsProject>,
    /// The `go_modules_fresh` contract, for `ts_projects` and `ts_workspaces`.
    #[serde(skip)]
    ts_projects_fresh: bool,
    /// Workspace packages by the name an importer spells them, sorted by name.
    #[serde(skip, default = "snapshot::default_ts_workspaces")]
    ts_workspaces: TrackedVec<devmap_extract::workspaces::WorkspacePackage>,
    /// C# `.csproj` project manifests, deepest directory first.
    #[serde(skip, default = "snapshot::default_csharp_projects")]
    csharp_projects: TrackedVec<devmap_extract::CSharpProjectManifest>,
    /// The `go_modules_fresh` contract, for `csharp_projects`.
    #[serde(skip)]
    csharp_projects_fresh: bool,
    /// file_path → Go package identifier (`pkg` in `package pkg`).
    go_package_by_file: TrackedMap<String, String>,
    /// X45. `(directory, package clause, bare name)` → the **package-level**
    /// declarations of that name, as `(file, qualified name, kind)`.
    ///
    /// The index behind [`Resolver::same_package_target`]. Keyed on the
    /// directory *and* the package clause because a directory is not a package:
    /// `search/` holds `package search` and its external test package
    /// `package search_test`, and the second is outside the first's package
    /// block. Holds only declarations whose parent is the file — a method is
    /// declared on its type, not in the package block, so a bare name cannot
    /// reach it.
    go_package_symbols: TrackedMap<(String, String, String), Vec<PackageDecl>>,
    /// The unexported-selector rung's index: `(directory, package clause,
    /// method name)` → every concrete method of that **unexported** name the
    /// package declares, as `(file, qualified name)`. See
    /// [`Resolver::unexported_selector_target`].
    go_package_methods: TrackedMap<(String, String, String), Vec<(String, String)>>,
    /// `(directory, package clause, name)` for every unexported struct field or
    /// interface method the package declares. A name here vetoes the rung: the
    /// selector may be the field or the interface method, not the concrete one.
    go_package_member_vetoes: TrackedSet<(String, String, String)>,
    /// Directories holding a `.go` file whose extraction cannot vouch for the
    /// package's complete declaration set — not a clean parse, or no
    /// `go_member_names` (a payload cached before they were collected). A
    /// package here gets no unexported-selector answers at all: one unseen file
    /// could declare the second method or the vetoing field.
    go_package_dirs_unvouched: TrackedSet<String>,
    /// Those of `go_package_dirs_unvouched` the builder read off the disk. No
    /// extraction says so, and no edit to one changes it, so an update in place
    /// is right only while the disk still says the same.
    go_dirs_incomplete_on_disk: BTreeSet<String>,
    /// Where a declaration may have been lost to the parse
    /// ([`ParseOutcome::may_have_lost_declarations`]): the path of every such
    /// file, and for a `.go` file also `go:<directory>`, since a Go package's
    /// declarations are visible from every file in its directory. Read by
    /// [`Resolver::bare_name_miss`]: "nothing declares this name" is evidence
    /// only where every declaration that could be in scope was read.
    ///
    /// [`ParseOutcome::may_have_lost_declarations`]: devmap_extract::model::ParseOutcome::may_have_lost_declarations
    declaration_loss_scopes: TrackedSet<String>,
    /// Go files carrying a build constraint (`//go:build`, `// +build` or a
    /// `_GOOS`/`_GOARCH` suffix), from [`Extraction::go_build_constrained`].
    /// Read by [`Resolver::go_build_variants`].
    go_constrained_files: TrackedSet<String>,
    /// The Go type model: declarations, signatures and imports by package.
    go_model: GoModel,
    /// file_path → Swift module name derived from the path.
    ///
    /// A Swift target is one unqualified namespace. Computed from the path
    /// (`Sources/<Name>/`, `app/MarkDevKit/…`) rather than from a build graph
    /// this kernel does not read. See `devmap_extract::languages::swift_module_of`.
    swift_module_by_file: TrackedMap<String, Vec<String>>,
    /// Kotlin/Java `package` header per file: every file of one package shares
    /// an unqualified namespace, test source sets included.
    jvm_package_by_file: TrackedMap<String, String>,
    /// Every `typealias` declared in Swift files, keyed by alias name; see
    /// [`Extraction::swift_type_aliases`].
    swift_type_aliases: TrackedMap<String, Vec<devmap_extract::model::SwiftTypeAlias>>,
    /// `(file, symbol qualified name)` -> Kotlin callee type-parameter,
    /// `Class<T>`, and lambda-parameter facts (`Extraction::kotlin_fn_facts`).
    kotlin_fn_facts: TrackedMap<(String, String), devmap_extract::model::KotlinFnFact>,
    /// `(file, scope, local_or_field_name)` -> explicit call type arguments and
    /// `Class<T>` arguments recorded on the Kotlin call initializing that binding.
    kotlin_binding_type_args:
        TrackedMap<(String, String, String), devmap_extract::model::KotlinCallTypeArg>,
    /// `(file, symbol qualified name)` -> C++ template function type-parameter
    /// list (`Extraction::cpp_template_fn_facts`).
    cpp_template_fn_facts: TrackedMap<(String, String), devmap_extract::model::CppTemplateFnFact>,
    /// `(file, scope, local_or_field_name)` -> explicit C++ template type
    /// arguments recorded on the call initializing that binding (`None` when
    /// conflicting type argument lists bind the same name in one scope).
    cpp_binding_type_args:
        TrackedMap<(String, String, String), Option<devmap_extract::model::CppCallTypeArg>>,
    /// `(file, enclosing symbol, bare type name)` to how many `Type`
    /// references with no assigned name a Swift declaration makes of it. A
    /// callable that writes `-> Inner` makes one; a generic clause adds another.
    swift_unassigned_type_mentions: TrackedMap<(String, String, String), u32>,
    /// `(bare owner type, bare type name)` for every unassigned `Type`
    /// reference a Swift type declaration makes outside its members: where a
    /// generic parameter of the type (`Box<Element>`) is declared.
    swift_type_header_mentions: TrackedSet<(String, String)>,
    /// `(package, declared name)` to the files of that package declaring it:
    /// what a Kotlin/Java `import a.b.name` is read against, because a
    /// top-level function or an extension is not in a file named for it.
    jvm_package_symbols: TrackedMap<(String, String), BTreeSet<String>>,
    /// `package.Container.Chain.name` to every JVM declaration of that name;
    /// see [`jvm_tables`].
    jvm_decl_by_fqn: jvm_tables::FxMap<String, jvm_tables::RowList>,
    /// The rows both JVM tables index into; see [`jvm_tables`].
    jvm_decl_rows: Vec<JvmDecl>,
    /// Declaration identity to its row.
    jvm_decl_index: std::collections::HashMap<Arc<str>, jvm_tables::FxMap<Arc<str>, usize>>,
    /// Packages with a file that was not cleanly parsed.
    jvm_unsure_packages: TrackedSet<String>,
    /// Type rows per file, outermost first: the lexical chain a site sits in.
    jvm_file_types: std::collections::HashMap<Arc<str>, Vec<usize>>,
    /// Every package a JVM file declares.
    jvm_known_packages: std::collections::HashSet<String>,
    /// Functions and classes local to a callable, per file; see [`jvm_tables`].
    jvm_local_decls: std::collections::HashMap<Arc<str>, Vec<jvm_tables::LocalDecl>>,
    /// A type row to the supertypes it names: `(spelling, byte offset)`.
    jvm_heritage: std::collections::HashMap<usize, Vec<(String, usize)>>,
    /// The Java types a file wrote with a qualifier, by file; see
    /// [`jvm_tables::qualified_types`].
    jvm_qualified_types: std::collections::HashMap<Arc<str>, Vec<jvm_tables::QualifiedType>>,
    /// Explicit and star imports per JVM file; see [`jvm_imports`].
    jvm_imports: std::collections::HashMap<Arc<str>, jvm_imports::FileImports>,
    /// Scoped Java type parameters per file; see [`Extraction::java_facts`].
    jvm_type_params: std::collections::HashMap<Arc<str>, Vec<devmap_extract::model::JavaTypeParam>>,
    /// Constructed type spans per Java file (`new T(..)` strictly before `(`).
    jvm_ctor_type_spans:
        std::collections::HashMap<Arc<str>, Vec<devmap_extract::model::JavaCtorTypeSpan>>,
    /// Java files extracted without `TypeQualifier` / `JavaFacts` (fail closed).
    jvm_pre_qualifier_files: std::collections::HashSet<Arc<str>>,
    /// Byte-adjacent plain `Type` leaves in pre-`TypeQualifier` Java payloads.
    jvm_pre_qualifier_adjacent: std::collections::HashMap<Arc<str>, Vec<(usize, usize)>>,
    /// Java files carrying fresh `JavaFacts` (capability marker).
    jvm_files_with_java_facts: std::collections::HashSet<Arc<str>>,
    /// Start byte offsets of bare Java identifiers used as `field_access` /
    /// `method_invocation` receivers (`Tag.SelfClose`, `Tag.of(...)`).
    jvm_static_receiver_sites: std::collections::HashMap<Arc<str>, Vec<usize>>,
    /// `resolve_name` verdicts by `(file, scope, name, namespace, ...)`.
    #[serde(skip)]
    name_memo: std::sync::Mutex<std::collections::HashMap<names::MemoKey, names::MemoEntry>>,
    /// `(owning declaration, member name)` to the members of that name; see
    /// [`jvm_tables`].
    jvm_members: jvm_tables::FxMap<(usize, String), jvm_tables::RowList>,
    /// `{file}:{type}:{field}` to the call shape that initializes a Kotlin
    /// property (`val clock = Clock.create()`), for a field no type annotation
    /// types: its type is what the factory declares it returns.
    field_initializers: TrackedMap<String, String>,
    /// Gradle module directories named by `settings.gradle(.kts)` `include`
    /// statements, repo-relative: each holds `src/<set>/{java,kotlin}` roots.
    #[serde(skip, default = "snapshot::default_gradle_module_dirs")]
    gradle_module_dirs: TrackedVec<String>,
    /// Composer manifests (`composer.json`), deepest directory first, carrying
    /// PSR-4 and PSR-0 namespace-prefix-to-directory mappings.
    #[serde(skip, default = "snapshot::default_composer_manifests")]
    composer_manifests: TrackedVec<devmap_extract::composer::ComposerManifest>,
    /// Checked-in protocol and schema contract artifacts collected by
    /// `devmap-extract` (`ProjectManifests::contracts`), materialized as
    /// synthetic `contract:<repo-relative-path>` boundary nodes.
    #[serde(skip, default = "snapshot::default_contracts")]
    contracts: TrackedVec<devmap_extract::ContractArtifact>,
    /// module name → every indexed file that constitutes it.
    swift_module_files: TrackedMap<String, BTreeSet<String>>,
    /// `(module, bare name)` → the **file-level** declarations of that name.
    ///
    /// The index behind [`Resolver::same_swift_module_target`]. Keyed on the
    /// module rather than the directory because a Swift module is the target,
    /// not a folder: `app/MarkDevKit/Editor/Foo.swift` and
    /// `app/MarkDevKit/Core/Foo.swift` share one namespace.
    swift_module_symbols: TrackedMap<(String, String), Vec<PackageDecl>>,
    /// `(file, scope, name)` for every value a callable binds itself.
    ///
    /// `declared_types` can only answer for a binding that carries a *written
    /// type* — a Rust or Go signature — so the `LocalBinding` tier saw four
    /// calls on a repository that has roughly fifty. An untyped Python `cls`,
    /// a `let handler = |…|` invoked below its own definition, a locally bound
    /// helper: all genuinely local, all landing in the tier that means "possible
    /// defect". The extractor already computes the set per scope; this is the
    /// same fact, indexed for lookup.
    ///
    /// A set rather than a map, because the question is membership: this scope
    /// binds this name. Nothing here claims to know the value's *type*, so it
    /// can never feed dispatch, and no confidently-wrong edge can come out of it.
    scope_locals: TrackedSet<(String, String, String)>,
    /// Per Rust file, the names of the inline `mod name { … }` blocks it
    /// declares. See `Extraction::rust_inline_modules`.
    rust_inline_modules: TrackedMap<String, BTreeSet<String>>,
    /// Per Rust file, what its modules, declarations and imports let a call
    /// site see. See `rust_site_scope`.
    rust_site_scope: TrackedMap<String, rust_site_scope::RustFileScope>,
    /// `(file, import start byte, local name)` -> the `(file, declared name)` that
    /// one Rust `use` binds. The file-wide bindings keep one answer per name; a
    /// `use` inside a block binds the same name to something else for that block.
    rust_import_targets: TrackedMap<(String, usize, String), (String, String)>,
    /// `(file, qualified name)` of the Rust bodies that sit under `#[cfg]`.
    rust_cfg_bodies: TrackedSet<(String, String)>,
    /// Rust files whose payload predates the scope facts, and the reason each
    /// abstains (§13 Q1 ruling).
    #[serde(skip, default = "snapshot::default_rust_interim_files")]
    rust_interim_files: TrackedMap<String, &'static str>,
    /// Rungs switched off for this run by `DEVMAP_DISABLE_RUNG`, read once at
    /// construction. See [`RUNG_DISABLE_ENV`].
    #[serde(skip, default = "snapshot::default_disabled_rungs")]
    disabled_rungs: BTreeSet<String>,
    /// `(file, owner's last path segment, method)` -> every impl or trait block
    /// that declares it (`R-inherent`).
    rust_method_impls: TrackedMap<(String, String, String), Vec<rust_site_scope::RustImplRecord>>,
    /// Rust files whose payload carries at least one `method_impls` row.
    rust_impl_row_files: TrackedSet<String>,
    /// Local names introduced by renamed Rust imports (`use a::Store as Db;`),
    /// used to guard `type_methods.contains_key` fast paths without missing aliases.
    rust_aliased_names: TrackedSet<String>,
    /// `(file, local)` for any variable/parameter name starting with ASCII
    /// uppercase so `Type::assoc_fn` skips triple-`format!` local checks when absent.
    uppercase_local_names: TrackedSet<(String, String)>,
    /// Rust type name → the type it `Deref`s to; `None` when two indexed
    /// `impl Deref` blocks disagree about a type of that name.
    rust_deref_targets: TrackedMap<String, Option<String>>,
    /// Method name → every Rust method a blanket impl declares under that name
    /// (`T.describe` for `impl<T: Display> Describe for T`), as `(file,
    /// identity)`. See `Extraction::rust_blanket_impl_params`.
    rust_blanket_methods: TrackedMap<String, Vec<(String, String)>>,
    /// Slash-separated components in the deepest path this resolver indexed.
    ///
    /// The module ladders in [`Self::resolve_import_path`] walk a specifier
    /// from its full length down to one segment, probing a candidate file path
    /// at every rung. Nothing bounded how many rungs there were: a specifier is
    /// limited only by the extractor's `MAX_SOURCE_BYTES`, and each rung
    /// allocates a fresh path, so one `use crate::a::a::…;` line cost time
    /// quadratic in its own length. Measured before the bound: a 40,000-segment
    /// specifier took **124 s** in one file, and the source-size limit permits
    /// roughly eight times that.
    ///
    /// This is the honest ceiling. A rung can only match a file that was
    /// indexed, so a rung with more components than the deepest indexed path
    /// cannot match anything — skipping it removes no answer. Derived from the
    /// corpus rather than picked, so it cannot become a cap on what a real
    /// repository is allowed to contain.
    max_indexed_path_depth: TrackedValue<usize>,
    /// Distinct Rust slice/array impl keys (e.g. `[u8]`, `[T]`, `&[u8]`,
    /// `[u8; 4]`) recorded in `type_methods` or `supertypes`, so extension
    /// guards on canonical `[T]` / `Vec` receivers find concrete slice impls.
    rust_slice_impl_types: TrackedValue<BTreeSet<String>>,
    /// Per-(file, scope, name) byte-ordered, run-length-compressed timeline of
    /// Rust `LocalBinding` facts `(start_byte, (declared_type, initializer,
    /// element_of))` used to evaluate the base identifier of a Rust `element_of`
    /// chain (e.g. `ext` in `for call in &ext.calls`) at the site's byte offset.
    /// Keeping byte positions avoids poisoning an earlier typed binding when a
    /// later loop or block in the same function rebinds the same name (such as
    /// `for (ext, per) in extractions.iter().zip(...)` in `Resolver::resolve_pass`).
    rust_local_bindings: TrackedMap<(String, String, String), Vec<(usize, RustLocalSummary)>>,
    /// File basename -> the one indexed file with that basename, or `None`
    /// when two or more share it.
    ///
    /// The last rung of `resolve_import_path` needs "is there exactly one file
    /// called `util.h`". Answering that by scanning `file_symbols` would be one
    /// pass over every file per import — quadratic in a repository's size, on
    /// the hot path of every build. The map is built once, in the same walk
    /// that establishes the file universe, and stores the *answer* rather than
    /// the candidates: `None` is the ambiguous case, so an ambiguous basename
    /// costs one entry rather than a growing list.
    unique_basename: TrackedMap<String, Option<String>>,
    /// Corpus-wide C++ namespace and symbol index for M2/M3 `using` and
    /// namespace lookup (`cpp_using.rs`).
    cpp_index: cpp_using::CppIndex,
    /// Corpus-wide C# namespace, type, and member index for `using` / `using static`
    /// / `using Alias = ...` / enclosing-namespace lookup (`csharp_using.rs`).
    csharp_index: csharp_using::CSharpIndex,
    /// Corpus-wide PHP namespace, type, function, and member index
    /// (`php_namespace.rs`).
    php_index: php_namespace::PhpNamespaceIndex,
    /// Deterministic fingerprints for every populated index bucket, built at
    /// the end of [`Self::index_extractions`] and updated on post-index hooks.
    bucket_fingerprints: deps::BucketMap,
    /// Whether `bucket_fingerprints` has been built for the current snapshot.
    fingerprints_built: bool,
    /// Workspace executable binaries collected from `Cargo.toml` and Go `cmd/`
    /// entry packages, used by the post-resolution seam pass (`seams.rs`).
    #[serde(skip)]
    workspace_binaries: Vec<devmap_extract::WorkspaceBinary>,
    /// Deterministic asset-bundle output -> source-entry mappings collected
    /// from workspace build manifests, used by the post-resolution seam pass.
    #[serde(skip)]
    asset_bundles: Vec<devmap_extract::AssetBundleMapping>,
    /// Deterministic fingerprint of the manifests indexed via
    /// [`Self::index_project_manifests`], verified on snapshot load.
    manifests_fingerprint: u64,
    /// Lightweight per-file pre-flight validation digests for file-scoped delta updates.
    file_surface_digests: BTreeMap<String, snapshot::FileSurfaceDigest>,
}

impl Default for Resolver {
    fn default() -> Self {
        Self::new()
    }
}

/// The environment variable that switches resolution rungs off, for measuring
/// one rung's cost inside a single binary (a lane-alone perf gate): a comma-
/// separated list of rung names, read once when a [`Resolver`] is built.
///
/// A run with it set is **not a real run**. Whoever builds a store with it
/// must call [`Resolver::degraded_reason`] and mark the result `Partial` with
/// that reason, so a measurement store can never pass as a real one.
pub const RUNG_DISABLE_ENV: &str = "DEVMAP_DISABLE_RUNG";

/// The rungs that honour [`RUNG_DISABLE_ENV`].
pub const KNOWN_RUNGS: &[&str] = &["rust_type_path"];

/// The rung name of the Rust name-scope / type-path rung.
const RUST_TYPE_PATH_RUNG: &str = "rust_type_path";

impl Resolver {
    pub(super) fn rungs_disabled_by_env() -> BTreeSet<String> {
        std::env::var(RUNG_DISABLE_ENV)
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Switch a rung off for this resolver, as [`RUNG_DISABLE_ENV`] does.
    pub fn disable_rung(&mut self, name: &str) {
        self.disabled_rungs.insert(name.to_string());
    }

    pub(super) fn rung_enabled(&self, name: &str) -> bool {
        !self.disabled_rungs.contains(name)
    }

    /// Why a store built by this resolver is not a real one, or `None` when no
    /// rung was switched off: one clause per rung, in name order.
    pub fn disabled_rungs_reason(&self) -> Option<String> {
        if self.disabled_rungs.is_empty() {
            return None;
        }
        let clauses: Vec<String> = self
            .disabled_rungs
            .iter()
            .map(|name| {
                let unknown = if KNOWN_RUNGS.contains(&name.as_str()) {
                    ""
                } else {
                    " (no such rung: nothing was disabled)"
                };
                format!("rung `{name}` disabled by `{RUNG_DISABLE_ENV}`{unknown}")
            })
            .collect();
        Some(clauses.join("; "))
    }

    /// Why a store built by this resolver is not a complete one, or `None`:
    /// a rung switched off ([`Self::disabled_rungs_reason`]), and Rust files
    /// whose payload predates the scope facts, which abstain on every type path
    /// until `devmap build --full` re-extracts them.
    pub fn degraded_reason(&self) -> Option<String> {
        let disabled = self.disabled_rungs_reason();
        if !self.rung_enabled(RUST_TYPE_PATH_RUNG) {
            return disabled;
        }
        let interim = (!self.rust_interim_files.is_empty()).then(|| {
            format!(
                "{} Rust file(s) carry payloads from before the Rust scope facts, so their \
                 `Type::f()` calls abstain until `devmap build --full` re-extracts them",
                self.rust_interim_files.len()
            )
        });
        match (disabled, interim) {
            (Some(rungs), Some(interim)) => Some(format!("{rungs}; {interim}")),
            (rungs, interim) => rungs.or(interim),
        }
    }

    pub fn new() -> Self {
        Self {
            symbol_index: TrackedMap::new(TableId::SymbolIndex),
            file_symbols: TrackedMap::new(TableId::FileSymbols),
            selector_symbols: TrackedMap::new(TableId::SelectorSymbols),
            entry_names: TrackedMap::new(TableId::EntryNames),
            files_by_dir: TrackedMap::new(TableId::FilesByDir),
            py_files_by_name: TrackedMap::new(TableId::PyFilesByName),
            path_module_bindings: TrackedMap::new(TableId::PathModuleBindings),
            py_search_dirs: TrackedMap::new(TableId::PySearchDirs),
            rust_crate_roots: TrackedMap::new(TableId::RustCrateRoots),
            rust_crate_dep_roots: TrackedMap::new(TableId::RustCrateDepRoots),
            rust_manifest_crates: TrackedVec::new(TableId::RustManifestCrates),
            rust_declared_roots: TrackedMap::new(TableId::RustDeclaredRoots),
            rust_declared_libs: TrackedMap::new(TableId::RustDeclaredLibs),
            python_manifest_roots: TrackedVec::new(TableId::PythonManifestRoots),
            py_package_parents: TrackedMap::new(TableId::PyPackageParents),
            swift_targets: TrackedVec::new(TableId::SwiftTargets),
            rust_signatures: TrackedMap::new(TableId::RustSignatures),
            unexported_symbols: TrackedSet::new(TableId::UnexportedSymbols),
            reexport_chains: TrackedMap::new(TableId::ReexportChains),
            ts_export_graph: TrackedMap::new(TableId::TsExportGraph),
            reexport_glob_cutoff: TrackedValue::new(TableId::ReexportGlobCutoff, None),
            rust_restricted_reexports: TrackedMap::new(TableId::RustRestrictedReexports),
            rust_restricted_module_globs: TrackedMap::new(TableId::RustRestrictedModuleGlobs),
            rust_glob_collisions: TrackedSet::new(TableId::RustGlobCollisions),
            rust_restricted_claims: TrackedSet::new(TableId::RustRestrictedClaims),
            rust_demoted_chains: TrackedMap::new(TableId::RustDemotedChains),
            rust_module_globs: TrackedMap::new(TableId::RustModuleGlobs),
            rust_opaque_publishers: TrackedSet::new(TableId::RustOpaquePublishers),
            rust_crate_macros: TrackedMap::new(TableId::RustCrateMacros),
            rust_crate_of_file: TrackedMap::new(TableId::RustCrateOfFile),
            rust_glob_names: TrackedMap::new(TableId::RustGlobNames),
            rust_module_graph: rust_site_scope::RustModuleGraph::default(),
            rust_scope_globs: TrackedMap::new(TableId::RustScopeGlobs),
            rust_scope_named: TrackedMap::new(TableId::RustScopeNamed),
            default_exports: TrackedMap::new(TableId::DefaultExports),
            receiver_types: TrackedMap::new(TableId::ReceiverTypes),
            scoped_receiver_types: TrackedMap::new(TableId::ScopedReceiverTypes),
            poisoned_receiver_keys: TrackedSet::new(TableId::PoisonedReceiverKeys),
            type_methods: TrackedMap::new(TableId::TypeMethods),
            type_fields: TrackedMap::new(TableId::TypeFields),
            supertypes: TrackedMap::new(TableId::Supertypes),
            python_bases: TrackedMap::new(TableId::PythonBases),
            python_import_binds: TrackedMap::new(TableId::PythonImportBinds),
            python_decorated: TrackedSet::new(TableId::PythonDecorated),
            python_class_enclosers: TrackedMap::new(TableId::PythonClassEnclosers),
            python_dynamic_all: TrackedSet::new(TableId::PythonDynamicAll),
            imported_names: BTreeSet::new(),
            python_scoped_import_bindings: TrackedMap::new(TableId::PythonScopedImportBindings),
            python_ambiguous_scoped_imports: TrackedSet::new(TableId::PythonAmbiguousScopedImports),
            py_facts_extracted: TrackedSet::new(TableId::PyFactsExtracted),
            py_local_rebindings: TrackedSet::new(TableId::PyLocalRebindings),
            py_multi_bound_locals: TrackedSet::new(TableId::PyMultiBoundLocals),
            py_callable_params: TrackedSet::new(TableId::PyCallableParams),
            py_attr_assigns: TrackedMap::new(TableId::PyAttrAssigns),
            py_tuple_unpacks: TrackedMap::new(TableId::PyTupleUnpacks),
            py_return_shapes: TrackedMap::new(TableId::PyReturnShapes),
            py_fixtures: TrackedMap::new(TableId::PyFixtures),
            py_fixture_functions: TrackedSet::new(TableId::PyFixtureFunctions),
            py_parametrized_params: TrackedMap::new(TableId::PyParametrizedParams),
            subtypes: TrackedMap::new(TableId::Subtypes),
            ruby_mixin_includers: TrackedMap::new(TableId::RubyMixinIncluders),
            import_bindings: TrackedMap::new(TableId::ImportBindings),
            cstyle_included_files: TrackedMap::new(TableId::CstyleIncludedFiles),
            value_imports: TrackedMap::new(TableId::ValueImports),
            module_value_types: TrackedMap::new(TableId::ModuleValueTypes),
            inert_values: TrackedSet::new(TableId::InertValues),
            star_export_files: TrackedSet::new(TableId::StarExportFiles),
            module_value_members: TrackedMap::new(TableId::ModuleValueMembers),
            js_objects: TrackedMap::new(TableId::JsObjects),
            svelte_store_bindings: TrackedMap::new(TableId::SvelteStoreBindings),
            svelte_store_types: TrackedMap::new(TableId::SvelteStoreTypes),
            svelte_store_types_by_name: TrackedMap::new(TableId::SvelteStoreTypesByName),
            svelte_store_factories: TrackedMap::new(TableId::SvelteStoreFactories),
            return_types: TrackedMap::new(TableId::ReturnTypes),
            module_value_factories: TrackedMap::new(TableId::ModuleValueFactories),
            declared_types: TrackedMap::new(TableId::DeclaredTypes),
            external_imports: TrackedMap::new(TableId::ExternalImports),
            unindexed_local_imports: TrackedMap::new(TableId::UnindexedLocalImports),
            external_module_roots: TrackedMap::new(TableId::ExternalModuleRoots),
            rust_cargo_external_roots: TrackedMap::new(TableId::RustCargoExternalRoots),
            rust_declared_method_names: TrackedSet::new(TableId::RustDeclaredMethodNames),
            local_module_roots: TrackedMap::new(TableId::LocalModuleRoots),
            qualified_names: TrackedMap::new(TableId::QualifiedNames),
            shared_identities: TrackedSet::new(TableId::SharedIdentities),
            symbol_parents: TrackedMap::new(TableId::SymbolParents),
            scope_children: TrackedMap::new(TableId::ScopeChildren),
            go_modules: TrackedVec::new(TableId::GoModules),
            synthetic_go_module_prefix: None,
            go_modules_fresh: false,
            ts_projects: TrackedVec::new(TableId::TsProjects),
            ts_projects_fresh: false,
            ts_workspaces: TrackedVec::new(TableId::TsWorkspaces),
            csharp_projects: TrackedVec::new(TableId::CSharpProjects),
            csharp_projects_fresh: false,
            go_package_by_file: TrackedMap::new(TableId::GoPackageByFile),
            go_package_symbols: TrackedMap::new(TableId::GoPackageSymbols),
            go_package_methods: TrackedMap::new(TableId::GoPackageMethods),
            go_package_member_vetoes: TrackedSet::new(TableId::GoPackageMemberVetoes),
            go_package_dirs_unvouched: TrackedSet::new(TableId::GoPackageDirsUnvouched),
            go_dirs_incomplete_on_disk: BTreeSet::new(),
            declaration_loss_scopes: TrackedSet::new(TableId::DeclarationLossScopes),
            go_constrained_files: TrackedSet::new(TableId::GoConstrainedFiles),
            go_model: GoModel::default(),
            swift_module_by_file: TrackedMap::new(TableId::SwiftModuleByFile),
            jvm_package_by_file: TrackedMap::new(TableId::JvmPackageByFile),
            swift_type_aliases: TrackedMap::new(TableId::SwiftTypeAliases),
            kotlin_fn_facts: TrackedMap::new(TableId::KotlinFnFacts),
            kotlin_binding_type_args: TrackedMap::new(TableId::KotlinBindingTypeArgs),
            cpp_template_fn_facts: TrackedMap::new(TableId::CppTemplateFnFacts),
            cpp_binding_type_args: TrackedMap::new(TableId::CppBindingTypeArgs),
            swift_unassigned_type_mentions: TrackedMap::new(TableId::SwiftUnassignedTypeMentions),
            swift_type_header_mentions: TrackedSet::new(TableId::SwiftTypeHeaderMentions),
            jvm_package_symbols: TrackedMap::new(TableId::JvmPackageSymbols),
            jvm_decl_by_fqn: Default::default(),
            jvm_decl_rows: Vec::new(),
            jvm_decl_index: std::collections::HashMap::new(),
            jvm_unsure_packages: TrackedSet::new(TableId::JvmUnsurePackages),
            jvm_file_types: std::collections::HashMap::new(),
            jvm_known_packages: std::collections::HashSet::new(),
            jvm_local_decls: std::collections::HashMap::new(),
            jvm_heritage: std::collections::HashMap::new(),
            jvm_imports: std::collections::HashMap::new(),
            jvm_qualified_types: std::collections::HashMap::new(),
            jvm_type_params: std::collections::HashMap::new(),
            jvm_ctor_type_spans: std::collections::HashMap::new(),
            jvm_pre_qualifier_files: std::collections::HashSet::new(),
            jvm_pre_qualifier_adjacent: std::collections::HashMap::new(),
            jvm_files_with_java_facts: std::collections::HashSet::new(),
            jvm_static_receiver_sites: std::collections::HashMap::new(),
            name_memo: std::sync::Mutex::new(std::collections::HashMap::new()),
            jvm_members: Default::default(),
            field_initializers: TrackedMap::new(TableId::FieldInitializers),
            gradle_module_dirs: TrackedVec::new(TableId::GradleModuleDirs),
            composer_manifests: TrackedVec::new(TableId::ComposerManifests),
            contracts: TrackedVec::new(TableId::Contracts),
            swift_module_files: TrackedMap::new(TableId::SwiftModuleFiles),
            swift_module_symbols: TrackedMap::new(TableId::SwiftModuleSymbols),
            scope_locals: TrackedSet::new(TableId::ScopeLocals),
            rust_inline_modules: TrackedMap::new(TableId::RustInlineModules),
            rust_site_scope: TrackedMap::new(TableId::RustSiteScope),
            rust_import_targets: TrackedMap::new(TableId::RustImportTargets),
            rust_cfg_bodies: TrackedSet::new(TableId::RustCfgBodies),
            rust_interim_files: TrackedMap::new(TableId::RustInterimFiles),
            disabled_rungs: Self::rungs_disabled_by_env(),
            rust_method_impls: TrackedMap::new(TableId::RustMethodImpls),
            rust_impl_row_files: TrackedSet::new(TableId::RustImplRowFiles),
            rust_aliased_names: TrackedSet::new(TableId::RustAliasedNames),
            uppercase_local_names: TrackedSet::new(TableId::UppercaseLocalNames),
            rust_deref_targets: TrackedMap::new(TableId::RustDerefTargets),
            rust_blanket_methods: TrackedMap::new(TableId::RustBlanketMethods),
            max_indexed_path_depth: TrackedValue::new(TableId::MaxIndexedPathDepth, 0),
            rust_slice_impl_types: TrackedValue::new(TableId::RustSliceImplTypes, BTreeSet::new()),
            rust_local_bindings: TrackedMap::new(TableId::RustLocalBindings),
            unique_basename: TrackedMap::new(TableId::UniqueBasename),
            structural_types: TrackedMap::new(TableId::StructuralTypes),
            structural_aliases_by_name: TrackedMap::new(TableId::StructuralAliasesByName),
            cpp_index: cpp_using::CppIndex::default(),
            csharp_index: csharp_using::CSharpIndex::default(),
            php_index: php_namespace::PhpNamespaceIndex::default(),
            bucket_fingerprints: deps::BucketMap::default(),
            fingerprints_built: false,
            workspace_binaries: Vec::new(),
            asset_bundles: Vec::new(),
            manifests_fingerprint: 0,
            file_surface_digests: BTreeMap::new(),
        }
    }

    /// Returns `true` iff every recorded `(bucket_id, fingerprint)` pair in
    /// `deps` matches this resolver's current index snapshot.
    pub fn dependencies_match(&self, deps: &[(u64, u64)]) -> bool {
        deps.iter()
            .all(|&(bucket_id, expected)| self.bucket_fingerprint(bucket_id) == expected)
    }

    #[inline]
    pub(super) fn bucket_fingerprint(&self, bucket_id: u64) -> u64 {
        self.bucket_fingerprints
            .get(&bucket_id)
            .copied()
            .unwrap_or(deps::ABSENT_FINGERPRINT)
    }

    /// Computes deterministic per-bucket and whole-table fingerprints for every
    /// index table in this resolver.
    pub(super) fn refresh_bucket_fingerprints(&mut self) {
        let mut out = deps::BucketMap::default();
        self.symbol_index.write_fingerprints(&mut out);
        self.file_symbols.write_fingerprints(&mut out);
        self.selector_symbols.write_fingerprints(&mut out);
        self.entry_names.write_fingerprints(&mut out);
        self.files_by_dir.write_fingerprints(&mut out);
        self.py_files_by_name.write_fingerprints(&mut out);
        self.path_module_bindings.write_fingerprints(&mut out);
        self.py_search_dirs.write_fingerprints(&mut out);
        self.rust_crate_roots.write_fingerprints(&mut out);
        self.rust_crate_dep_roots.write_fingerprints(&mut out);
        self.rust_manifest_crates.write_debug_fingerprint(&mut out);
        self.rust_declared_roots.write_fingerprints(&mut out);
        self.rust_declared_libs.write_fingerprints(&mut out);
        self.python_manifest_roots.write_debug_fingerprint(&mut out);
        self.py_package_parents.write_fingerprints(&mut out);
        self.swift_targets.write_debug_fingerprint(&mut out);
        self.rust_signatures.write_fingerprints(&mut out);
        self.unexported_symbols.write_fingerprints(&mut out);
        self.reexport_chains.write_fingerprints(&mut out);
        self.ts_export_graph.write_fingerprints(&mut out);
        self.reexport_glob_cutoff.write_debug_fingerprint(&mut out);
        self.rust_restricted_reexports.write_fingerprints(&mut out);
        self.rust_restricted_module_globs
            .write_fingerprints(&mut out);
        self.rust_glob_collisions.write_fingerprints(&mut out);
        self.rust_restricted_claims.write_fingerprints(&mut out);
        self.rust_demoted_chains.write_fingerprints(&mut out);
        self.rust_module_globs.write_fingerprints(&mut out);
        self.rust_opaque_publishers.write_fingerprints(&mut out);
        self.rust_crate_macros.write_fingerprints(&mut out);
        self.rust_crate_of_file.write_fingerprints(&mut out);
        self.rust_glob_names.write_fingerprints(&mut out);
        self.rust_module_graph.write_fingerprints(&mut out);
        self.rust_scope_globs.write_fingerprints(&mut out);
        self.rust_scope_named.write_fingerprints(&mut out);
        self.default_exports.write_fingerprints(&mut out);
        self.receiver_types.write_fingerprints(&mut out);
        self.scoped_receiver_types.write_fingerprints(&mut out);
        self.poisoned_receiver_keys.write_fingerprints(&mut out);
        self.type_methods.write_fingerprints(&mut out);
        self.type_fields.write_fingerprints(&mut out);
        self.supertypes.write_fingerprints(&mut out);
        self.python_bases.write_fingerprints(&mut out);
        self.python_import_binds.write_fingerprints(&mut out);
        self.python_decorated.write_fingerprints(&mut out);
        self.python_class_enclosers.write_fingerprints(&mut out);
        self.python_dynamic_all.write_fingerprints(&mut out);
        self.python_scoped_import_bindings
            .write_fingerprints(&mut out);
        self.python_ambiguous_scoped_imports
            .write_fingerprints(&mut out);
        self.py_facts_extracted.write_fingerprints(&mut out);
        self.py_local_rebindings.write_fingerprints(&mut out);
        self.py_multi_bound_locals.write_fingerprints(&mut out);
        self.py_callable_params.write_fingerprints(&mut out);
        self.py_attr_assigns.write_fingerprints(&mut out);
        self.py_tuple_unpacks.write_fingerprints(&mut out);
        self.py_return_shapes.write_fingerprints(&mut out);
        self.py_fixtures.write_fingerprints(&mut out);
        self.py_fixture_functions.write_fingerprints(&mut out);
        self.py_parametrized_params.write_fingerprints(&mut out);
        self.subtypes.write_fingerprints(&mut out);
        self.ruby_mixin_includers.write_fingerprints(&mut out);
        self.import_bindings.write_fingerprints(&mut out);
        self.cstyle_included_files.write_fingerprints(&mut out);
        self.value_imports.write_fingerprints(&mut out);
        self.module_value_types.write_fingerprints(&mut out);
        self.inert_values.write_fingerprints(&mut out);
        self.star_export_files.write_fingerprints(&mut out);
        self.module_value_members.write_fingerprints(&mut out);
        self.js_objects.write_fingerprints(&mut out);
        self.svelte_store_bindings.write_fingerprints(&mut out);
        self.svelte_store_types.write_fingerprints(&mut out);
        self.svelte_store_types_by_name.write_fingerprints(&mut out);
        self.svelte_store_factories.write_fingerprints(&mut out);
        self.return_types.write_fingerprints(&mut out);
        self.module_value_factories.write_fingerprints(&mut out);
        self.declared_types.write_fingerprints(&mut out);
        self.external_imports.write_fingerprints(&mut out);
        self.unindexed_local_imports.write_fingerprints(&mut out);
        self.external_module_roots.write_fingerprints(&mut out);
        self.rust_cargo_external_roots.write_fingerprints(&mut out);
        self.rust_declared_method_names.write_fingerprints(&mut out);
        self.local_module_roots.write_fingerprints(&mut out);
        self.qualified_names.write_fingerprints(&mut out);
        self.shared_identities.write_fingerprints(&mut out);
        self.symbol_parents.write_fingerprints(&mut out);
        self.scope_children.write_fingerprints(&mut out);
        self.go_modules.write_debug_fingerprint(&mut out);
        self.ts_projects.write_debug_fingerprint(&mut out);
        self.ts_workspaces.write_debug_fingerprint(&mut out);
        self.csharp_projects.write_debug_fingerprint(&mut out);
        self.go_package_by_file.write_fingerprints(&mut out);
        self.go_package_symbols.write_fingerprints(&mut out);
        self.go_package_methods.write_fingerprints(&mut out);
        self.go_package_member_vetoes.write_fingerprints(&mut out);
        self.go_package_dirs_unvouched.write_fingerprints(&mut out);
        self.declaration_loss_scopes.write_fingerprints(&mut out);
        self.go_constrained_files.write_fingerprints(&mut out);
        self.go_model.write_fingerprints(&mut out);
        self.swift_module_by_file.write_fingerprints(&mut out);
        self.jvm_package_by_file.write_fingerprints(&mut out);
        self.swift_type_aliases.write_fingerprints(&mut out);
        self.kotlin_fn_facts.write_fingerprints(&mut out);
        self.kotlin_binding_type_args.write_fingerprints(&mut out);
        self.cpp_template_fn_facts.write_fingerprints(&mut out);
        self.cpp_binding_type_args.write_fingerprints(&mut out);
        self.swift_unassigned_type_mentions
            .write_fingerprints(&mut out);
        self.swift_type_header_mentions.write_fingerprints(&mut out);
        self.jvm_package_symbols.write_fingerprints(&mut out);
        self.jvm_unsure_packages.write_fingerprints(&mut out);
        self.write_jvm_tables_fingerprint(&mut out);
        self.field_initializers.write_fingerprints(&mut out);
        self.gradle_module_dirs.write_debug_fingerprint(&mut out);
        self.composer_manifests.write_debug_fingerprint(&mut out);
        self.contracts.write_debug_fingerprint(&mut out);
        self.swift_module_files.write_fingerprints(&mut out);
        self.swift_module_symbols.write_fingerprints(&mut out);
        self.scope_locals.write_fingerprints(&mut out);
        self.rust_inline_modules.write_fingerprints(&mut out);
        self.rust_site_scope.write_fingerprints(&mut out);
        self.rust_import_targets.write_fingerprints(&mut out);
        self.rust_cfg_bodies.write_fingerprints(&mut out);
        self.rust_interim_files.write_fingerprints(&mut out);
        self.rust_method_impls.write_fingerprints(&mut out);
        self.rust_impl_row_files.write_fingerprints(&mut out);
        self.rust_aliased_names.write_fingerprints(&mut out);
        self.uppercase_local_names.write_fingerprints(&mut out);
        self.rust_deref_targets.write_fingerprints(&mut out);
        self.rust_blanket_methods.write_fingerprints(&mut out);
        self.max_indexed_path_depth
            .write_debug_fingerprint(&mut out);
        self.rust_slice_impl_types.write_debug_fingerprint(&mut out);
        self.rust_local_bindings.write_fingerprints(&mut out);
        self.unique_basename.write_fingerprints(&mut out);
        self.structural_types.write_fingerprints(&mut out);
        self.structural_aliases_by_name.write_fingerprints(&mut out);
        self.cpp_index.write_fingerprints(&mut out);
        self.csharp_index.write_fingerprints(&mut out);
        self.php_index.write_fingerprints(&mut out);
        self.bucket_fingerprints = out;
        self.fingerprints_built = true;
    }

    fn write_jvm_tables_fingerprint(&self, out: &mut deps::BucketMap) {
        use std::hash::Hash as _;
        let mut h = deps::DetHasher::new();
        self.jvm_decl_rows.len().hash(&mut h);
        for row in &self.jvm_decl_rows {
            deps::fingerprint_debug(row, &mut h);
        }
        let mut known_pkgs: Vec<&String> = self.jvm_known_packages.iter().collect();
        known_pkgs.sort();
        known_pkgs.len().hash(&mut h);
        for pkg in known_pkgs {
            pkg.fingerprint(&mut h);
        }
        let mut heritage_keys: Vec<usize> = self.jvm_heritage.keys().copied().collect();
        heritage_keys.sort_unstable();
        heritage_keys.len().hash(&mut h);
        for k in heritage_keys {
            k.hash(&mut h);
            if let Some(v) = self.jvm_heritage.get(&k) {
                v.fingerprint(&mut h);
            }
        }
        let mut import_files: Vec<&Arc<str>> = self.jvm_imports.keys().collect();
        import_files.sort();
        import_files.len().hash(&mut h);
        for f in import_files {
            f.fingerprint(&mut h);
            if let Some(v) = self.jvm_imports.get(f) {
                deps::fingerprint_debug(v, &mut h);
            }
        }
        let mut local_files: Vec<&Arc<str>> = self.jvm_local_decls.keys().collect();
        local_files.sort();
        local_files.len().hash(&mut h);
        for f in local_files {
            f.fingerprint(&mut h);
            if let Some(v) = self.jvm_local_decls.get(f) {
                deps::fingerprint_debug(v, &mut h);
            }
        }
        let mut qual_files: Vec<&Arc<str>> = self.jvm_qualified_types.keys().collect();
        qual_files.sort();
        qual_files.len().hash(&mut h);
        for f in qual_files {
            f.fingerprint(&mut h);
            if let Some(v) = self.jvm_qualified_types.get(f) {
                deps::fingerprint_debug(v, &mut h);
            }
        }
        let mut tp_files: Vec<&Arc<str>> = self.jvm_type_params.keys().collect();
        tp_files.sort();
        tp_files.len().hash(&mut h);
        for f in tp_files {
            f.fingerprint(&mut h);
            if let Some(v) = self.jvm_type_params.get(f) {
                deps::fingerprint_debug(v, &mut h);
            }
        }
        let mut ctor_files: Vec<&Arc<str>> = self.jvm_ctor_type_spans.keys().collect();
        ctor_files.sort();
        ctor_files.len().hash(&mut h);
        for f in ctor_files {
            f.fingerprint(&mut h);
            if let Some(v) = self.jvm_ctor_type_spans.get(f) {
                deps::fingerprint_debug(v, &mut h);
            }
        }
        let mut pre_q: Vec<&Arc<str>> = self.jvm_pre_qualifier_files.iter().collect();
        pre_q.sort();
        pre_q.len().hash(&mut h);
        for f in pre_q {
            f.fingerprint(&mut h);
        }
        let mut pre_adj: Vec<&Arc<str>> = self.jvm_pre_qualifier_adjacent.keys().collect();
        pre_adj.sort();
        pre_adj.len().hash(&mut h);
        for f in pre_adj {
            f.fingerprint(&mut h);
            if let Some(v) = self.jvm_pre_qualifier_adjacent.get(f) {
                v.fingerprint(&mut h);
            }
        }
        let mut java_facts: Vec<&Arc<str>> = self.jvm_files_with_java_facts.iter().collect();
        java_facts.sort();
        java_facts.len().hash(&mut h);
        for f in java_facts {
            f.fingerprint(&mut h);
        }
        let mut static_recv: Vec<&Arc<str>> = self.jvm_static_receiver_sites.keys().collect();
        static_recv.sort();
        static_recv.len().hash(&mut h);
        for f in static_recv {
            f.fingerprint(&mut h);
            if let Some(v) = self.jvm_static_receiver_sites.get(f) {
                v.fingerprint(&mut h);
            }
        }
        deps::put_fingerprint(
            out,
            deps::whole_bucket_id(TableId::JvmTables),
            h.finish_non_zero(),
        );
    }
}

/// The package a Go file declares: its extracted `package` clause, and `None`
/// when the extractor read none.
pub fn go_package_name_of(ext: &Extraction) -> Option<String> {
    ext.go_package.clone().filter(|pkg| !pkg.is_empty())
}

/// Whether `bindings` imports the member a symbol names (`Type.member` or a
/// bare `member`) from `target_file`.
fn hits_import_binding(
    bindings: Option<&BTreeMap<String, (String, String)>>,
    symbol: &str,
    target_file: &str,
) -> bool {
    let member = symbol.rsplit('.').next().unwrap_or(symbol);
    bindings
        .and_then(|bindings| bindings.get(member))
        .is_some_and(|(file, _)| file == target_file)
}

mod contracts;
pub use contracts::{contract_node_edges, contract_node_id, CONTRACT_NODE_PREFIX};

mod value_types;

mod ts_chain_types;
mod ts_export_graph;
mod ts_mapping;

mod receiver_types;

mod unresolved;

mod index;

mod resolve_all;
pub use resolve_all::{
    resolution_reuse_dir_name, sort_file_unresolved, ChunkFileOutput, DeltaResolutionPatch,
    ResolutionBudgetUsage, ResolutionChunkSink, ResolutionEdgesSnapshot, ResolutionMetaSnapshot,
    ResolutionStateSnapshot, ResolveReuse, ReuseBudgetReceipt, ReusedFileResolution,
    StreamedResolutionError, StreamedResolutionSummary, DEFAULT_RESOLUTION_CHUNK_SIZE,
    RESOLUTION_REUSE_EPOCH, RESOLUTION_REUSE_FORMAT,
};

mod candidates;

mod cpp_using;
mod csharp_using;
mod php_namespace;

mod rust_modules;
mod rust_type_route;

mod rust_site_scope;
use rust_site_scope::{RustOrigin, Site};

mod scope;

mod implicit_receiver;

mod dispatch;
mod go_variants;

mod imports;
pub use imports::{go_import, GoImport};

mod references;

mod seams;
pub use seams::SeamIndexState;

mod import_path;
use import_path::{ImportMatchKind, ResolvedImportTarget};

mod java_routes;
mod jvm_imports;
mod jvm_tables;
pub use jvm_tables::{DeclId, Doubt, JvmDecl, Owner, Package, Placement, Receiver};

mod names;
pub use names::{NameSite, NameVerdict, Namespace};

#[cfg(all(test, feature = "parse"))]
mod jvm_tables_tests;

#[cfg(all(test, feature = "parse"))]
mod jvm_names_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod import_resolution_tests;

#[cfg(test)]
mod ladder_tests;

#[cfg(test)]
mod parallel_sort_tests;

#[cfg(test)]
mod reference_resolution_tests;

#[cfg(all(test, feature = "parse"))]
mod published_tests;
