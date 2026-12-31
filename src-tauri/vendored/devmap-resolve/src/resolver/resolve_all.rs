use serde::{Deserialize, Serialize};

use super::ts_chain_types::TsChainMember;
use super::*;

/// Identity of the resolver rules that produced a resolution.
///
/// It does two things. It names the per-file reuse directory
/// (`resolution-reuse-<epoch>`, in the repository state directory, not in
/// sqlite), so blobs written under another epoch are never read. And the store
/// stamps it into every generation it writes (`$.resolver_epoch` in
/// `generations.analysis_json`), so a stored generation from another epoch, or
/// from before the stamp, is not current: the no-change shortcut, `--affected`
/// and the daemon drain re-resolve it instead of trusting its edges. It never
/// looks at the rules themselves. It is moved by hand, and a resolver change
/// that alters any file's edges without moving it is reused as if current.
/// Moving it costs each store one full resolve (no re-parse) on its next build.
///
/// 3: the binding changes of commit 7767f7cf (bare-name candidates, receiver
/// types, the sibling-field fallbacks) altered edges while this stayed at 2.
/// 4: a bare call in a plain `.c` file no longer binds a method namesake, so a
/// stored `UniqueGlobal` edge to a C++/ObjC/CUDA method is stale; and a Java
/// bare call reaches an inherited in-repo member before the global rung
/// (ft-0e6cc90f).
/// 5: JS/TS factory-returned object calls and member references (singletons,
/// local factory bindings, aliases, chained calls, and composed local-factory
/// spreads) resolve against `"<factory>()"` object facts while deferring when a
/// factory declares an explicit nominal class/interface return type.
/// 6: plain-C `.h` callers are gated by effective grammar (`code_language_of`),
/// C/C++ TU-private `static` free functions are hidden across files, Objective-C
/// bare C calls inside `@implementation` exclude ObjC methods, and C++
/// namespaced types normalize their bare type key in `type_methods`/`supertypes`.
/// 7: 6's rules merged onto main's (ft-915ee323 track A). Two branches stamped
/// 6 over different rules (track A and lrust/integrate), so the merge takes a
/// number neither stamped.
/// 8: lrust/integrate's rules (on its branch also called 6): Rust
/// `Type::assoc_fn()` / `Self::assoc_fn()` / `self.m()` type-path rung
/// (`R-use-scope`, `R-inline`, `R-cfg`, `R-inherent`), `dyn Trait` dispatch
/// filtering via `method_impls`, and path-qualified tuple-struct constructors,
/// merged onto 7.
/// 9: the ojas/tessl audit's Rust rules (2026-12-01): a receiver bound by an
/// unwrapped `Weak<T>::upgrade()` (`?`, `unwrap`, `expect`, through
/// `ok_or`/`ok_or_else`) is a `T`, and a field chain reads the field's type
/// from the owner's struct when it is declared in another file; a receiver
/// held through `Arc`/`Rc`/`Box` no longer binds the operand's method for a
/// call the wrapper answers itself (`Arc::clone`), and a local bound by a
/// clone has the type of what it cloned.
/// 10: function-scoped Python imports resolve member calls and attribute reads
/// when unshadowed, while `python_scope_lookup` checks local bindings and
/// nested declarations before `python_scoped_import_bindings` so any local
/// rebinding in the same scope still abstains.
/// 11: gate Rust `receiver_type_method` lookup by crate visibility
/// (`rust_member_hit_is_visible_from`) and external type scope (`@mod`
/// qualifiers, qualified bindings, and `external_imports`) before the sole-hit
/// return, with `one_cfg_identity` handling for same-file `#[cfg]` copies.
/// (Its branch also stamped 10 over different rules, so the merge takes 11.)
/// 12: virtual dispatch fan-out (`overriding_methods` -> `dispatch_through_interface`)
/// and cross-file field typing (`field_type_through`) extended to Java, C#,
/// C++ (`CStyle`), PHP, and Ruby. (Its branch stamped 10; the merge takes 12.)
/// 13: project-scoped C# compilation model: `.csproj` `<Using>` / `<ImplicitUsings>`
/// parsing and project-partitioned `global using` resolution (replacing the
/// repo-wide fail-closed flag), plus C# `Task<T>` / `ValueTask<T>` awaitable
/// return-type unwrapping and typed-local factory receiver resolution.
/// (Its branch stamped 10; the merge takes 13.)
/// 14: interface-only dispatch (`protocol_dispatch`) for Java, C#, CStyle, and
/// PHP, dedicated Ruby mixin dispatch (`ruby_mixin_dispatch`) over module
/// inclusion edges with test-only implementer filtering, structured Java/C#
/// receiver chains (`ValueChain` vs `TypeQualifier`), and cross-file
/// `field_type_through` admitting interface/trait/mixin owners and field
/// types. It replaces 12's base-class `overriding_methods` fan-out for those
/// five families, which stays Kotlin-only. (Its branch stamped 10; the merge
/// takes 14.)
/// 15: Composer `composer.json` PSR-4 / PSR-0 autoload manifests rewrite PHP
/// namespace imports to candidate files (nearest manifest, longest prefix
/// first) ahead of the static PHP roots, and PHP `$this->prop->m()` /
/// `$param->m()` receivers type through `$`-sigil property and parameter
/// fields. (Its branch did not bump; the merge takes 15.)
/// 16: corpus-wide `PhpNamespaceIndex` (tracked tables `Php*`): PHP `use`
/// imports resolve to the one file declaring the FQN before Composer and the
/// static roots (abstaining on duplicate FQNs), and PHP type references,
/// typed-receiver methods (interfaces and traits stay with
/// `protocol_dispatch`), static calls, constructors and namespaced function
/// calls bind through `use` aliases and the enclosing namespace. (Its branch
/// did not bump; the merge takes 16.)
/// 17: post-resolution cross-language seam pass emits deterministic
/// `EdgeKind::WiredTo` edges (`Resolution::UniqueNamespaced`) for process
/// invocations, embedded asset bundles, and static HTTP client-to-route links.
/// (Its branch stamped 10; the merge takes 17.)
/// 18: a direct Rust prelude value receiver whose declared type is a prelude
/// type (`v: Vec<T>`, `s: String`, `opt: Option<T>`) classifies its
/// unresolved method call as `Builtin` instead of `UninferredReceiver`, so a
/// reused file's stored unresolved classes are stale. (Its branch did not
/// bump; the merge takes 18.)
/// 19: a bare JS/TS destructured call receiver (`useControlPlane()`) types
/// through the factory's nominal return type unless a local binding, parameter
/// or nested declaration shadows the callee; a `()`-suffixed dotted member
/// (`renderer.getConfig()`) types through the method's return type rather than
/// a same-named field; and `path_root` drops a trailing `()` so a destructured
/// external helper (`writable()`) classifies `External` unless a local shadows
/// it. Stored JS/TS edges and unresolved classes are stale. (Pull request #569
/// did not bump; the wave 7 merge takes 19.)
/// 20: Rust call-result receivers type through the callee's written return
/// type, peeling one `Result`/`Option` layer for `.unwrap()`, `.expect()`,
/// `.unwrap_or*()` and `?` (extraction v130's `?` markers), and an unresolved
/// call on a repo-local call result or chain whose inferred outer type is a
/// Rust prelude type classifies `Builtin` unless a repo type shadows it, so
/// stored Rust edges and unresolved classes are stale. (Pull request #571 did
/// not bump; the wave 7 merge takes 20.)
/// 21: Rust `Name` references on an intermediate path segment inside a wider
/// `Call`, `Type`, `HeritageInterface` or `Name` site's `::`-delimited
/// path prefix are skipped instead of logged as `module_path` / `external`
/// misses (the pre-v131 guard beside extraction v131's `TypeQualifier`
/// segments), so stored Rust unresolved rows are stale. (Pull request #572 did
/// not bump; the wave 7 merge takes 21.)
/// 22: a bare call that `local_binding_at` aborts on classifies
/// `LocalBinding` even when `scope_declares_local` misses an outer-function or
/// closure-local binding, so it no longer pairs a `builtin` / `no_namesake`
/// class with the local-binding reason; stored unresolved classes in every
/// family are stale. (Pull request #575 did not bump; the wave 7 merge takes
/// 22.)
/// 23: Go `Name` member references (field accesses and method values) resolve
/// through extraction v133's `GoFacts::member_sites` and `GoModel` instead of
/// bare-name receiver matching, `error`-typed receivers answer `.Error()` in
/// `go_member`, and a call or member on an external package
/// (`exec.Command(..).Dir`) types `External`, so stored Go edges and
/// unresolved classes are stale. (Pull request #582 did not bump; the wave 9
/// merge takes 23.)
/// 24: a Svelte `$store` receiver in a `.svelte` file (direct or chained)
/// resolves through extraction v134's `svelte_store_payloads` to the store's
/// payload type, and a Svelte 5 rune member call (`$derived.by`,
/// `$state.raw`, `$props.id`, ...) classifies `HostGlobal` (`svelte`)
/// instead of `uninferred_receiver` / `no_namesake`, so stored JS/TS and
/// Svelte edges and unresolved classes are stale. (Pull request #586 did not
/// bump; the wave 11 merge takes 24.)
/// 25: a JS/TS member call on a builtin value receiver (a binding declared or
/// initialized as `T[]`, a container generic, a primitive, a `new` builtin
/// constructor, a `this.<field>` class field, or a `[]` / string / regex
/// literal; extraction v135) classifies `Builtin` instead of
/// `uninferred_receiver` unless a corpus declaration of that type name vetoes
/// it, and JS/TS function-scoped declared types no longer write the file-wide
/// `@type` fallback, so stored JS/TS edges and unresolved classes are stale.
/// (Pull request #587 did not bump; the wave 12 merge takes 25.)
/// 26 is wave 15's resolution epoch, taken once for pull requests #603 and #608.
/// Pull request #603: bare Kotlin `ReferenceKind::Name` references resolve to top-level
/// declarations in the same package via `Resolution::SamePackage`, restoring
/// `References` edges (such as `object` receivers and top-level `val`/`const val`
/// reads), so stored Kotlin edges are stale.
/// Pull request #608: `LocalBinding.element_of` resolution extends from `LangFamily::Swift`
/// to `LangFamily::JsTs`, resolving JS/TS/Svelte `for..of`, array/set
/// callback, and indexed collection element receivers against
/// `JS_ELEMENT_SLOT` (`@elem`) facts from extraction v136 to unique visible
/// nominal classes, interfaces, or structs, so stored JS/TS and Svelte edges
/// and unresolved classes are stale.
/// 27: direct Rust value receivers typed as primitives/slices (`[T]`, `str`,
/// numeric/bool/char), `vec!`/`format!`/string literals, or established stdlib
/// constructors (extraction v137) classify `Builtin` or `External` (including
/// reserved `std::`/`core::`/`alloc::` `@mod` roots without external `use`
/// imports) when not guarded by a repo-local method or extension trait
/// (including concrete slice impls like `[u8]`), and Rust prelude shadowing
/// ignores non-type symbols (e.g. `Method` named `Drop`) with Rust
/// `HeritageInterface` classified in type position, so stored Rust edges and
/// unresolved classes are stale.
/// (Pull request #609 stamped 26 on its branch; the wave 17 merge takes 27.)
/// 28: per-package external Cargo dependency crate roots from the owning
/// `Cargo.toml` now seed `Resolver::external_module_roots` for Rust files
/// (excluding workspace members, own library names, `file_local_roots`, and
/// `unresolved_inherited` entries), so direct Rust 2018+ external crate calls
/// and qualified type references without file-level `use` statements classify
/// as `External` and stored Rust unresolved classes are stale.
/// 29: standalone HTML joins `LangFamily::JsTs` and resolves root-relative
/// `/...` `<script src>` specifiers alongside embedded JS/TS/TSX script calls
/// and imports (extraction v139), so stored HTML edges and unresolved rows are
/// stale.
/// 30: unwraps transparent Svelte 5 rune wrappers (`$state`, `$state.raw`,
/// `$derived`, `untrack`) when indexing module-scope factory initializers and
/// extends `jsts_collection_element_type` to resolve dotted member collection
/// expressions (e.g. `tabState.tabs`, `$repoStore.recentRepos`) against
/// extraction v141's `property_signature` `JS_ELEMENT_SLOT` facts, so stored
/// JS/TS and Svelte edges and unresolved classes are stale. (Pull request #667
/// stamped 28 on its branch; its merge after #663 and #664 takes 30.)
/// 31: Rust `T::default()` locals type through a visible indexed `#[derive(Default)]`
/// `Struct`/`Enum`, a literal `Self` binding type substitutes the enclosing
/// `impl`'s declaring type, and Rust `LocalBinding.element_of` (extraction
/// v142's loop, iterator-closure and Rayon `par_iter*` element links) resolves
/// through `rust_collection_element_type`, so stored Rust edges and unresolved
/// classes are stale. (Pull request #672 did not bump; its merge takes 31.)
/// 32: JS/TS/TSX/Svelte structural object-type table (`structural_types`,
/// extraction v143) resolves multi-hop factory return shapes, destructured
/// factory locals, and single-provider structural `type` aliases (including
/// React `createContext<T>` + `<Context.Provider value={...}>`), so stored
/// JS/TS/TSX/Svelte edges and unresolved classes are stale.
/// 33 is wave 25's resolution epoch, taken once for the resolution changes it
/// merges. Pull request #777: a Go selector or call on a value of an external
/// type keeps its external provenance (`Ty::External`) instead of becoming
/// unknown. Pull request #783: an implementer declared in a `*_test.go` file is
/// a dispatch candidate only for test callers in its own package directory.
/// Stored Go edges and unresolved classes are stale. (Neither pull request
/// bumped; their merges take 33.)
/// 34: persisted resolver index snapshot and file-scoped delta resolution
/// sidecars (`resolution-delta-<epoch>-zst1`) with reuse-blob fingerprint
/// binding, so pre-34 reuse directories cleanly rebuild with delta sidecars.
/// 35: unifies `UniqueGlobal` scope guards across calls, references, and route
/// bindings (`unique_global_is_out_of_scope`, closing cross-module/out-of-scope
/// Swift reference leaks and cross-file Python route bindings) and resolves
/// Python `Extraction::dynamic_dispatch` (`getattr`) facts from extraction v144
/// into `Resolution::Dispatch` edges (or explicit `dynamic_dispatch:` unresolved
/// rows), so stored Swift and Python edges and unresolved rows are stale.
/// 36: JS/TS value-position string-literal receivers (`"..."`, `'...'`,
/// `` `...` ``) classify as `UnresolvedClass::Builtin` strictly by receiver
/// literal syntax, so stored JS/TS unresolved classes are stale.
/// 37: Unified TypeScript module export graph (`ts_export_graph`), multi-hop
/// namespace path-walking, multi-step TypeScript fluent expression evaluator
/// (`evaluate_ts_fluent_chain`), and callable `$constructor(...)` factory
/// bindings (extraction v145), so stored JS/TS edges and unresolved classes
/// are stale.
/// 38: with no `go.mod` supplied, the resolver infers a synthetic root
/// `GoModule` from shared intra-repository import prefixes (using only
/// persisted extraction data, never `source_code`), so Go imports of local
/// packages bind to them identically on cold, warm, and snapshot-delta builds
/// and stored Go edges and unresolved classes are stale.
/// 39: Rust numeric tuple-struct field projections (`self.0`, `x.1`, against
/// extraction v146), crate-scoped split-file `impl` lookup in `type_elsewhere`
/// (parent module then same-crate before corpus-wide uniqueness, abstaining on
/// intra-crate ambiguity), `UnresolvedClass::Builtin` classification for Rust
/// string and numeric literal receivers, and `unresolved_member` noise
/// exclusion for derived `Clone::clone`/`clone_from` and external crate types
/// inherited via `use super::*` or Cargo external roots; stored Rust edges and
/// unresolved classes are stale.
/// 40: Rust `UniqueGlobal` scope guards: `rust_blanket_method` requires the
/// target crate to be the caller's crate or a declared Cargo dependency and the
/// blanket trait to be in scope; `rust_call_unique_rung_declines` declines
/// `RustOrigin::Absent` on bare calls (except unowned `include!` fragments);
/// and `rust_unique_rung_declines` / `rust_type_unique_rung_declines` /
/// `rust_call_unique_rung_declines` decline `RustOrigin::Glob` when no in-repo
/// glob import in scope resolves to `target_file`. Stored Rust edges and
/// unresolved rows are stale.
/// 41: a Swift name is vetoed as an SDK or prelude name only by a declaration
/// its file can name, so stored Swift unresolved classes are stale.
/// 42 (recovered-ports line): a Rust field or return type that several crates declare names the one
/// its own crate declares (`rust_names_same_type_in_crate`), and a member filed
/// under the bare name by another crate's type is not this crate's
/// (`rust_member_is_a_namesakes`), so stored Rust edges and unresolved rows are
/// stale. The persisted resolver snapshot also changed for Go: neither the
/// per-file surface digest nor the Go model's function signatures hold byte
/// spans, so digests and models stored by an earlier epoch are not comparable.
/// 42 (main line): members a `pnpm-workspace.yaml` lists, and workspace members whose
/// `package.json` an ignore rule hides, link their package name to a directory,
/// so imports of them bind; stored JS/TS edges and unresolved classes are stale.
/// A TypeScript chain looks a method up on the file that declares its type, a
/// Swift array reaches the tree's array extensions and `Type.member` its type,
/// and an annotated Python `self.field` types its receiver.
/// 43: manifest discovery no longer enters the directories source discovery
/// excludes (`testdata/`, `vendor/`, …), so contracts, modules, workspace
/// binaries and asset bundles declared there stop feeding resolution. Nothing
/// else in a stored generation changes with them, so stored contract nodes,
/// their edges and Go package bindings are stale.
/// 44: builds after an edit no longer store what a clean build would not. One
/// that reassembled the graph lost every contract node, a dead verdict or an
/// unreachable file that another file decides was carried over, and nothing
/// else in a stored generation says so: an unchanged repository would keep
/// them.
/// 45: Enforces Go package boundaries (requiring same-package or dot-import)
/// and JS/TS ES-module boundaries (declining cross-module bare UniqueGlobal
/// call leaks unless target is an ambient `.d.ts` or HTML script) in
/// `bare_call_module_boundary_out_of_scope`. Stored Go and JS/TS edges and
/// unresolved rows are stale.
/// 46: Rust `resolve_member_reference` resolves `struct_pattern` and
/// `Enum::Variant` type-path field references against `type_fields` (against
/// extraction v149), so stored Rust edges and unresolved rows are stale.
/// 47: a Rust type name belongs to the crate that wrote it, so bindings that
/// crossed crates to a namesake are gone, and a Go file's surface digest no
/// longer covers byte positions, so digests and models saved before it differ.
/// 48: a Java static import with a comment in it binds in every file, and the
/// language-server answers saved before extraction v156 name receivers as that
/// version no longer writes them. Their folder was not keyed by it until now.
///
/// 49: a Go package that names several workspace binaries gets a low-confidence
/// `WiredTo` edge to each, two names for one binary count once, and a C# or PHP
/// `new T()` binds the type its namespace names in stored extractions too, so
/// stored seam edges and C# and PHP edges are stale.
///
/// 50: v49 together with a change made beside it. A Rust macro that cannot declare a name no longer hides the names beside
/// it, a glob is read through a file whose only item macro is `thread_local!`,
/// two inline modules may declare one name, and a value read out of a standard
/// container has its type (all against extraction v159). `from m import *` takes
/// what a literal `__all__` lists. A file mounted by a test-only file is a test
/// file. An update of the edited files alone is refused when it moves a name
/// another file's index entries were built from, so edges kept to where a
/// Python package used to lift a name from, to the first of two classes of one
/// name, or past a private Rust item a child module globs are gone. The surface
/// digest covers what each of these is read from, and how bucket fingerprints
/// are summed changed. Stored Rust, Python and JS/TS edges, unresolved rows,
/// dead verdicts and digests are stale.
///
/// 51: v50 together with a change made beside it, which was numbered 49 there. A
/// Go import that no `replace`, module path or `vendor/` directory maps is
/// outside the repository when a `go.mod` covers the importing file. It no
/// longer binds to a directory its path ends with (`github.com/pkg/errors` to
/// the module's own `pkg/errors`), so stored Go edges and unresolved classes
/// are stale.
pub const RESOLUTION_REUSE_EPOCH: &str = "51";

/// How the reuse cache's per-file blobs are encoded on disk.
///
/// Part of the directory name beside the epoch, and moved with any change of
/// encoding. Two encodings must never share a directory: they would share its
/// one `generation.json` binding, and a binary that writes one encoding prunes
/// only its own files. A build by an older binary would then rebind the
/// directory while leaving the newer binary's blobs, from an earlier
/// generation, behind for that newer binary to trust. A separate directory per
/// encoding means each binary removes the other's as an old one.
///
/// Unlike the epoch, this does not mark stored generations stale: the
/// resolution rules did not change, only how a cached answer is written.
///
/// `zst`: each blob is the JSON of a [`ReusedFileResolution`] in a checksummed
/// zstd frame (`<sha256 of the path>.json.zst`). Before it, the blobs were
/// plain JSON in `resolution-reuse-<epoch>`, 168 MB for this repository's
/// 1,297 files.
/// `zst2`: adds `index_deps` (`Vec<(u64, u64)>` of recorded resolver index
/// bucket IDs and their fingerprints) to [`ReusedFileResolution`] so cached
/// files are validated against cross-file index changes instead of a manual
/// affected-file closure.
pub const RESOLUTION_REUSE_FORMAT: &str = "zst2";

/// The reuse cache's directory name under the repository state directory.
pub fn resolution_reuse_dir_name() -> String {
    format!("resolution-reuse-{RESOLUTION_REUSE_EPOCH}-{RESOLUTION_REUSE_FORMAT}")
}

/// One file's resolution before the whole-tree post-pass.
///
/// Package `MemberOf` edges and the inert-value rewrite read every file
/// together, so a reused file is stored as this tuple and the pass runs again
/// on the union. `UnresolvedReference::site` is not serialized; a
/// language-server enrich must not read these blobs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReusedFileResolution {
    pub content_hash: u64,
    pub edges: Vec<ResolvedEdge>,
    pub unresolved: Vec<UnresolvedReference>,
    pub package_groups: BTreeMap<String, BTreeSet<String>>,
    /// Sorted `(bucket_id, fingerprint)` pairs for every cross-file resolver
    /// index bucket queried while resolving this file (including misses).
    pub index_deps: Vec<(u64, u64)>,
}

/// What the global candidate cache charged during one pass.
///
/// A reuse pass does not charge files it returned from the cache. The caller
/// adds this to the last full resolve's usage and resolves every file when the
/// sum can exceed the budget a cold resolve would have charged.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolutionBudgetUsage {
    pub visits: u64,
    pub retained_bytes: u64,
    pub evidence_bytes: u64,
}

/// Limits and charges of the last full resolve, stored beside the per-file blobs.
///
/// A reuse pass does not charge the files it skipped. The next build adds this
/// receipt's charges to the files it does resolve and, when the sum can exceed
/// a limit, resolves every file instead.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReuseBudgetReceipt {
    pub candidate_visits: u64,
    pub retained_candidate_bytes: u64,
    pub ambiguity_evidence_bytes: u64,
    pub degraded_candidates: usize,
    pub refuse: bool,
    pub usage: ResolutionBudgetUsage,
}

/// A resolution plus the per-file tuples this pass computed itself.
///
/// `produced` omits files taken from `reused`, so the caller persists only the
/// work it just did.
pub struct ResolveReuse {
    pub result: ResolutionResult,
    pub produced: BTreeMap<String, ReusedFileResolution>,
    /// Per-file sorted resolver index bucket IDs for every resolved file
    /// (both reused and freshly resolved), used to build [`ResolutionStateSnapshot`].
    pub file_index_deps: BTreeMap<String, Vec<u64>>,
    pub budget: ResolutionBudgetUsage,
}

const RESOLUTION_STATE_MAGIC: &[u8; 8] = b"DMRSLT01";

/// Compact, generation-bound snapshot of the post-resolution graph and per-file
/// dependency index. Persisted as `resolution-state.bin.zst` inside the reuse
/// cache directory so delta builds never need to read thousands of per-file
/// `.json.zst` blobs or re-sort unchanged edges.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolutionStateSnapshot {
    pub edges: Vec<ResolvedEdge>,
    pub unresolved: Vec<UnresolvedReference>,
    /// Per-file sorted resolver index bucket IDs queried while resolving that file.
    pub file_index_deps: BTreeMap<String, Vec<u64>>,
    /// Compact per-file seam facts for incremental cross-language seam resolution.
    pub seam_state: super::seams::SeamIndexState,
    /// Budget usage recorded by the last full resolve.
    pub usage: ResolutionBudgetUsage,
}

const RESOLUTION_META_MAGIC: &[u8; 8] = b"DMRMET01";
const RESOLUTION_EDGES_MAGIC: &[u8; 8] = b"DMREDG01";

/// Lightweight resolution metadata sidecar (`file_index_deps`, `seam_state`,
/// `usage`). Loaded while [`Resolver`] is resident in memory so the delta pass
/// can determine invalidated files, resolve only changed/invalidated files, and
/// drop [`Resolver`] BEFORE loading the full edge/unresolved arrays.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolutionMetaSnapshot {
    pub file_index_deps: BTreeMap<String, Vec<u64>>,
    pub seam_state: super::seams::SeamIndexState,
    pub usage: ResolutionBudgetUsage,
}

impl ResolutionMetaSnapshot {
    pub fn write_borrowed<W: std::io::Write>(
        mut writer: W,
        extractions: &[Extraction],
        file_index_deps: &BTreeMap<String, Vec<u64>>,
        usage: ResolutionBudgetUsage,
    ) -> Result<(), String> {
        #[derive(Serialize)]
        struct Borrowed<'a> {
            file_index_deps: &'a BTreeMap<String, Vec<u64>>,
            seam_state: super::seams::SeamIndexState,
            usage: ResolutionBudgetUsage,
        }
        let borrowed = Borrowed {
            file_index_deps,
            seam_state: super::seams::SeamIndexState::from_extractions(extractions),
            usage,
        };
        super::bincodec::write_sidecar_header(&mut writer, RESOLUTION_META_MAGIC)?;
        super::bincodec::to_writer(writer, &borrowed).map_err(|e| e.to_string())
    }

    pub fn write_to<W: std::io::Write>(&self, mut writer: W) -> Result<(), String> {
        super::bincodec::write_sidecar_header(&mut writer, RESOLUTION_META_MAGIC)?;
        super::bincodec::to_writer(writer, self).map_err(|e| e.to_string())
    }

    pub fn read_from<R: std::io::Read>(mut reader: R) -> Result<Self, String> {
        super::bincodec::verify_sidecar_header(&mut reader, RESOLUTION_META_MAGIC)?;
        super::bincodec::from_reader(reader)
            .map_err(|e| format!("resolution meta snapshot decode failed: {e}"))
    }

    pub fn invalidated_files(
        &self,
        mutated_buckets: &BTreeSet<u64>,
        changed_or_deleted: &BTreeSet<String>,
    ) -> Vec<String> {
        if mutated_buckets.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (file, deps) in &self.file_index_deps {
            if changed_or_deleted.contains(file) {
                continue;
            }
            if deps.iter().any(|b| mutated_buckets.contains(b)) {
                out.push(file.clone());
            }
        }
        out
    }

    /// Replay a delta journal frame's metadata updates (`file_index_deps` and
    /// `seam_state`) in place on top of the base snapshot.
    pub fn apply_journal_delta(
        &mut self,
        changed_extractions: &[Extraction],
        deleted_paths: &[String],
        updated_file_index_deps: &BTreeMap<String, Vec<u64>>,
    ) {
        for path in deleted_paths {
            self.file_index_deps.remove(path);
        }
        for (path, deps) in updated_file_index_deps {
            self.file_index_deps.insert(path.clone(), deps.clone());
        }
        self.seam_state
            .apply_delta(changed_extractions, deleted_paths);
    }
}

/// Compact delta resolution patch computed while [`Resolver`] is alive, then
/// applied to [`ResolutionEdgesSnapshot`] AFTER [`Resolver`] has been dropped.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeltaResolutionPatch {
    pub removed_or_target: BTreeSet<String>,
    pub new_edges: Vec<ResolvedEdge>,
    pub new_unresolved: Vec<UnresolvedReference>,
    pub receiver_types: BTreeMap<String, String>,
    pub reexport_chains: BTreeMap<String, String>,
    pub usage: ResolutionBudgetUsage,
}

impl DeltaResolutionPatch {
    /// Return a compact copy suitable for appending to the delta sidecar journal.
    ///
    /// Historical journal frames only need `removed_or_target`, `new_edges`,
    /// `new_unresolved`, and `usage` when replayed onto [`ResolutionEdgesSnapshot`];
    /// whole-corpus `receiver_types` and `reexport_chains` are recomputed fresh
    /// from the live [`Resolver`] on the active build.
    pub fn for_journal(&self) -> Self {
        Self {
            removed_or_target: self.removed_or_target.clone(),
            new_edges: self.new_edges.clone(),
            new_unresolved: self.new_unresolved.clone(),
            receiver_types: BTreeMap::new(),
            reexport_chains: BTreeMap::new(),
            usage: self.usage,
        }
    }
}

/// Heavy resolution arrays sidecar (`edges` and `unresolved`), streamed to/from
/// disk AFTER [`Resolver`] has been dropped to minimize peak RSS.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolutionEdgesSnapshot {
    pub edges: Vec<ResolvedEdge>,
    pub unresolved: Vec<UnresolvedReference>,
}

impl ResolutionEdgesSnapshot {
    pub fn write_borrowed<W: std::io::Write>(
        mut writer: W,
        edges: &[ResolvedEdge],
        unresolved: &[UnresolvedReference],
    ) -> Result<(), String> {
        #[derive(Serialize)]
        struct Borrowed<'a> {
            edges: &'a [ResolvedEdge],
            unresolved: &'a [UnresolvedReference],
        }
        super::bincodec::write_sidecar_header(&mut writer, RESOLUTION_EDGES_MAGIC)?;
        super::bincodec::to_writer(writer, &Borrowed { edges, unresolved })
            .map_err(|e| e.to_string())
    }

    pub fn write_to<W: std::io::Write>(&self, mut writer: W) -> Result<(), String> {
        super::bincodec::write_sidecar_header(&mut writer, RESOLUTION_EDGES_MAGIC)?;
        super::bincodec::to_writer(writer, self).map_err(|e| e.to_string())
    }

    pub fn read_from<R: std::io::Read>(mut reader: R) -> Result<Self, String> {
        super::bincodec::verify_sidecar_header(&mut reader, RESOLUTION_EDGES_MAGIC)?;
        super::bincodec::from_reader(reader)
            .map_err(|e| format!("resolution edges snapshot decode failed: {e}"))
    }

    /// Apply `patch` in O(N + M) linear time without cloning unchanged rows.
    pub fn apply_delta(&mut self, patch: DeltaResolutionPatch) -> ResolutionResult {
        let old_edges = std::mem::take(&mut self.edges);
        let retained_edges = old_edges.into_iter().filter(|e| {
            !patch.removed_or_target.contains(e.source_file.as_str())
                && e.edge_kind != EdgeKind::WiredTo
        });
        self.edges = merge_sorted_edges(retained_edges, patch.new_edges.into_iter());

        let old_unresolved = std::mem::take(&mut self.unresolved);
        let retained_unresolved = old_unresolved
            .into_iter()
            .filter(|u| !patch.removed_or_target.contains(u.source_file.as_str()));
        self.unresolved =
            merge_sorted_unresolved(retained_unresolved, patch.new_unresolved.into_iter());

        ResolutionResult {
            edges: Vec::new(),
            receiver_types: patch.receiver_types,
            reexport_chains: patch.reexport_chains,
            unresolved: Vec::new(),
        }
    }

    /// Put back the boundary node of every contract in `contracts`.
    ///
    /// A snapshot reassembled from per-file state holds the edges whose
    /// source is a file and no others. A contract node is its own source, so
    /// it is in no file's share, and a build that wrote such a snapshot back
    /// as the whole graph closed every contract node the cold build had
    /// written. An edge already present is not added twice.
    pub fn restore_contract_nodes(&mut self, contracts: &[devmap_extract::ContractArtifact]) {
        if contracts.is_empty() {
            return;
        }
        let mut nodes = super::contracts::contract_node_edges(contracts);
        nodes.sort_by(edge_order);
        let held = std::mem::take(&mut self.edges);
        self.edges = merge_sorted_edges(held.into_iter(), nodes.into_iter());
    }

    /// Move `edges` and `unresolved` into `result` after persisting `self`.
    pub fn finish_into(self, mut result: ResolutionResult) -> ResolutionResult {
        result.edges = self.edges;
        result.unresolved = self.unresolved;
        result
    }
}

impl ResolutionStateSnapshot {
    /// Construct a snapshot from a completed full/reuse resolution.
    pub fn from_full_resolve(
        extractions: &[Extraction],
        edges: Vec<ResolvedEdge>,
        unresolved: Vec<UnresolvedReference>,
        file_index_deps: BTreeMap<String, Vec<u64>>,
        usage: ResolutionBudgetUsage,
    ) -> Self {
        Self {
            edges,
            unresolved,
            file_index_deps,
            seam_state: super::seams::SeamIndexState::from_extractions(extractions),
            usage,
        }
    }

    /// Serialize a snapshot from borrowed slices without cloning `edges` or `unresolved`.
    pub fn encode_borrowed(
        extractions: &[Extraction],
        edges: &[ResolvedEdge],
        unresolved: &[UnresolvedReference],
        file_index_deps: &BTreeMap<String, Vec<u64>>,
        usage: ResolutionBudgetUsage,
    ) -> Result<Vec<u8>, String> {
        #[derive(Serialize)]
        struct Borrowed<'a> {
            edges: &'a [ResolvedEdge],
            unresolved: &'a [UnresolvedReference],
            file_index_deps: &'a BTreeMap<String, Vec<u64>>,
            seam_state: super::seams::SeamIndexState,
            usage: ResolutionBudgetUsage,
        }
        let borrowed = Borrowed {
            edges,
            unresolved,
            file_index_deps,
            seam_state: super::seams::SeamIndexState::from_extractions(extractions),
            usage,
        };
        let mut out = Vec::new();
        super::bincodec::write_sidecar_header(&mut out, RESOLUTION_STATE_MAGIC)?;
        super::bincodec::to_writer(&mut out, &borrowed).map_err(|e| e.to_string())?;
        Ok(out)
    }

    /// Serialize this snapshot into a compact binary byte buffer (uncompressed;
    /// caller applies zstd).
    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        super::bincodec::write_sidecar_header(&mut out, RESOLUTION_STATE_MAGIC)?;
        super::bincodec::to_writer(&mut out, self).map_err(|e| e.to_string())?;
        Ok(out)
    }

    /// Deserialize a [`ResolutionStateSnapshot`] from bytes produced by [`Self::to_bytes`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = bytes;
        super::bincodec::verify_sidecar_header(&mut cursor, RESOLUTION_STATE_MAGIC)?;
        super::bincodec::from_reader(cursor)
            .map_err(|e| format!("resolution state snapshot decode failed: {e}"))
    }

    /// Return the sorted list of unchanged files whose recorded index bucket
    /// dependencies intersect `mutated_buckets`.
    pub fn invalidated_files(
        &self,
        mutated_buckets: &BTreeSet<u64>,
        changed_or_deleted: &BTreeSet<String>,
    ) -> Vec<String> {
        if mutated_buckets.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (file, deps) in &self.file_index_deps {
            if changed_or_deleted.contains(file) {
                continue;
            }
            if deps.iter().any(|b| mutated_buckets.contains(b)) {
                out.push(file.clone());
            }
        }
        out
    }

    /// Move `edges` and `unresolved` out of this snapshot into a [`ResolutionResult`]
    /// without cloning. Call after persisting the snapshot to disk.
    pub fn into_resolution_result(self, resolver: &Resolver) -> ResolutionResult {
        ResolutionResult {
            edges: self.edges,
            receiver_types: resolver.receiver_types.as_untracked().clone(),
            reexport_chains: resolver.reexport_chains.as_untracked().clone(),
            unresolved: self.unresolved,
        }
    }
}

/// Default number of files resolved per bounded chunk during Stage 2
/// resolution. Keeps per-chunk memory overhead tiny (~2-3% of a 5,000-file
/// corpus) while preserving full Rayon parallelism across cores.
pub const DEFAULT_RESOLUTION_CHUNK_SIZE: usize = 128;

/// One file's pre-post-pass resolution output emitted by a bounded Stage 2
/// chunk.
pub struct ChunkFileOutput<'a> {
    pub file_path: &'a str,
    pub content_hash: u64,
    /// `true` when this file was satisfied from the caller's `reused` cache
    /// rather than freshly resolved in this pass.
    pub reused: bool,
    pub edges: Vec<ResolvedEdge>,
    pub unresolved: Vec<UnresolvedReference>,
    pub package_groups: BTreeMap<String, BTreeSet<String>>,
    /// Sorted `(bucket_id, fingerprint)` pairs queried while resolving this
    /// file.
    pub index_deps: Vec<(u64, u64)>,
}

/// Streaming sink that receives deterministic bounded chunks of resolved files
/// during Stage 2 resolution.
///
/// Implementations stream `edges`, `unresolved`, and `file_index_deps` to
/// temporary zstd sidecars on disk (or in-memory buffers for callers/tests
/// that want a [`ResolveReuse`]) and drop each chunk immediately before the
/// next chunk is resolved.
///
/// When [`LimitPolicy::Degrade`] triggers a deterministic serial retry,
/// [`Self::reset_for_retry`] is invoked before the serial pass starts so
/// temporary sidecar files are truncated and rewritten cleanly.
pub trait ResolutionChunkSink {
    fn reset_for_retry(&mut self) -> Result<(), String>;
    fn accept_chunk(&mut self, chunk: Vec<ChunkFileOutput<'_>>) -> Result<(), String>;
}

/// Error returned by [`Resolver::resolve_all_streaming_with_limits_reusing`].
#[derive(Debug)]
pub enum StreamedResolutionError {
    Limit(ResolutionLimitError),
    Sink(String),
}

impl std::fmt::Display for StreamedResolutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Limit(err) => std::fmt::Display::fmt(err, f),
            Self::Sink(err) => write!(f, "resolution stream sink error: {err}"),
        }
    }
}

impl std::error::Error for StreamedResolutionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Limit(err) => Some(err),
            Self::Sink(_) => None,
        }
    }
}

impl From<ResolutionLimitError> for StreamedResolutionError {
    fn from(err: ResolutionLimitError) -> Self {
        Self::Limit(err)
    }
}

/// Lightweight post-pass state returned by
/// [`Resolver::resolve_all_streaming_with_limits_reusing`].
///
/// Contains NO full per-file `edges`, `unresolved`, or `file_index_deps`
/// collections — only the small post-pass artifacts needed to materialize
/// [`ResolutionResult`] via [`Self::finalize`] AFTER [`Resolver`] has been
/// persisted and dropped.
pub struct StreamedResolutionSummary {
    /// Count of files freshly resolved (not satisfied from `reused`).
    pub files_resolved: usize,
    /// Number of bounded chunks processed in the winning pass.
    pub chunks_processed: usize,
    /// Maximum number of files resolved in any single chunk.
    pub max_chunk_files: usize,
    /// Total per-file edges streamed to the sink (for exact pre-allocation).
    pub total_edges_streamed: usize,
    /// Total per-file unresolved references streamed to the sink.
    pub total_unresolved_streamed: usize,
    /// `true` if any streamed unresolved reference was capped by a resolution
    /// budget (equivalent to `!ResolutionResult::budget_gaps().is_empty()`).
    pub has_budget_gaps: bool,
    pub budget: ResolutionBudgetUsage,
    /// Synthetic post-pass edges (Go/Swift package star topology, contract
    /// boundary nodes + `DependsOn` edges, and cross-language `WiredTo` seams),
    /// emitted in deterministic order.
    pub post_pass_edges: Vec<ResolvedEdge>,
    /// Inert value symbols from [`Resolver`] used to rewrite `Calls` ->
    /// `References` when reading back streamed edges after [`Resolver`] is
    /// dropped.
    pub inert_values: BTreeSet<String>,
    pub receiver_types: BTreeMap<String, String>,
    pub reexport_chains: BTreeMap<String, String>,
}

impl StreamedResolutionSummary {
    /// Materialize the final [`ResolutionResult`] from streamed pre-post-pass
    /// `edges` and `unresolved` AFTER [`Resolver`] has been dropped.
    ///
    /// Applies synthetic post-pass edges, the `inert_values` rewrite (`Calls`
    /// -> `References`), deterministic `sort_edges` + dedup, and
    /// `sort_unresolved`, producing bit-for-bit identical output to
    /// [`Resolver::resolve_all_with_limits_reusing`].
    pub fn finalize(
        self,
        mut edges: Vec<ResolvedEdge>,
        mut unresolved: Vec<UnresolvedReference>,
    ) -> ResolutionResult {
        edges.extend(self.post_pass_edges);

        // A call written at a value nothing can run is not a call of it: a
        // template's `maxlength={MAX_QUERY_LENGTH}` and a `LIMIT()` both *use*
        // the constant, so the edge stays, as the reference it is, and the
        // constant keeps its users.
        if !self.inert_values.is_empty() {
            for edge in edges.iter_mut() {
                if edge.edge_kind == EdgeKind::Calls
                    && self.inert_values.contains(edge.target_symbol.as_str())
                {
                    edge.edge_kind = EdgeKind::References;
                }
            }
        }

        // R4: emission order must not depend on input iteration order. See
        // `edge_order` for the comparator and why the sort must stay stable.
        sort_edges(&mut edges);
        edges.dedup_by(|left, right| edges_equal(left, right));

        // R4: emission order must not depend on input iteration order.
        sort_unresolved(&mut unresolved);

        ResolutionResult {
            edges,
            receiver_types: self.receiver_types,
            reexport_chains: self.reexport_chains,
            unresolved,
        }
    }
}

/// In-memory [`ResolutionChunkSink`] used by
/// [`Resolver::resolve_all_with_limits_reusing`] so both the in-memory and
/// disk-streaming paths share the exact same bounded chunked engine.
struct InMemoryChunkSink {
    edges: Vec<ResolvedEdge>,
    unresolved: Vec<UnresolvedReference>,
    produced: BTreeMap<String, ReusedFileResolution>,
    file_index_deps: BTreeMap<String, Vec<u64>>,
}

impl InMemoryChunkSink {
    fn new() -> Self {
        Self {
            edges: Vec::new(),
            unresolved: Vec::new(),
            produced: BTreeMap::new(),
            file_index_deps: BTreeMap::new(),
        }
    }
}

impl ResolutionChunkSink for InMemoryChunkSink {
    fn reset_for_retry(&mut self) -> Result<(), String> {
        self.edges.clear();
        self.unresolved.clear();
        self.produced.clear();
        self.file_index_deps.clear();
        Ok(())
    }

    fn accept_chunk(&mut self, chunk: Vec<ChunkFileOutput<'_>>) -> Result<(), String> {
        let extra_edges: usize = chunk.iter().map(|f| f.edges.len()).sum();
        let extra_unresolved: usize = chunk.iter().map(|f| f.unresolved.len()).sum();
        self.edges.reserve(extra_edges);
        self.unresolved.reserve(extra_unresolved);
        for file in chunk {
            self.file_index_deps.insert(
                file.file_path.to_string(),
                file.index_deps.iter().map(|(b, _)| *b).collect(),
            );
            if !file.reused {
                self.produced.insert(
                    file.file_path.to_string(),
                    ReusedFileResolution {
                        content_hash: file.content_hash,
                        edges: file.edges.clone(),
                        unresolved: file.unresolved.clone(),
                        package_groups: file.package_groups,
                        index_deps: file.index_deps,
                    },
                );
            }
            self.edges.extend(file.edges);
            self.unresolved.extend(file.unresolved);
        }
        Ok(())
    }
}

type FileResolution = (
    Vec<ResolvedEdge>,
    Vec<UnresolvedReference>,
    BTreeMap<String, BTreeSet<String>>,
    Vec<(u64, u64)>,
);

struct StreamPassConfig {
    limits: ResolutionLimits,
    degrade: bool,
    chunk_size: usize,
}

impl Resolver {
    pub fn resolve_all(
        &self,
        extractions: &[Extraction],
    ) -> Result<ResolutionResult, ResolutionLimitError> {
        self.resolve_all_with_limits(extractions, ResolutionLimits::default())
    }

    /// Resolve every file under `limits`.
    ///
    /// A budget that is exceeded does not abort the build under
    /// [`LimitPolicy::Degrade`] (the default). The first pass runs in parallel
    /// and treats a budget as an error, which costs nothing on every tree that
    /// stays inside its budgets; if one trips, the whole resolution runs again
    /// on a single thread, with the budgets degrading the offending candidate
    /// sets instead — one thread because *which* sets a shared budget cuts is
    /// decided by the order they are charged in, and a degraded graph must be
    /// the same graph on every run. Under [`LimitPolicy::Refuse`] the first
    /// pass's error is returned as it always was.
    pub fn resolve_all_with_limits(
        &self,
        extractions: &[Extraction],
        limits: ResolutionLimits,
    ) -> Result<ResolutionResult, ResolutionLimitError> {
        self.resolve_all_with_limits_reusing(extractions, limits, BTreeMap::new())
            .map(|reuse| reuse.result)
    }

    /// Resolve `extractions` in deterministic bounded chunks, streaming each
    /// chunk's per-file `edges`, `unresolved`, and `index_deps` into `sink` and
    /// immediately dropping the chunk before starting the next chunk.
    ///
    /// Returns a lightweight [`StreamedResolutionSummary`] so the caller can
    /// persist `resolver-index.bin.zst` and drop `self` BEFORE reading back the
    /// streamed edges and calling [`StreamedResolutionSummary::finalize`].
    ///
    /// Under [`LimitPolicy::Degrade`], if any chunk trips a resolution budget,
    /// `sink.reset_for_retry()` is invoked and the entire pass is re-executed
    /// serially on a 1-thread Rayon pool in deterministic file order.
    pub fn resolve_all_streaming_with_limits_reusing(
        &self,
        extractions: &[Extraction],
        limits: ResolutionLimits,
        reused: &BTreeMap<String, ReusedFileResolution>,
        chunk_size: usize,
        sink: &mut dyn ResolutionChunkSink,
    ) -> Result<StreamedResolutionSummary, StreamedResolutionError> {
        let bounded_chunk = chunk_size.max(1);
        match self.resolve_streaming_pass(
            extractions,
            StreamPassConfig {
                limits,
                degrade: false,
                chunk_size: bounded_chunk,
            },
            reused,
            None::<&mut dyn FnMut(std::ops::Range<usize>) -> Result<Vec<Extraction>, String>>,
            sink,
        ) {
            Err(StreamedResolutionError::Limit(_)) if limits.on_exceed == LimitPolicy::Degrade => {
                sink.reset_for_retry()
                    .map_err(StreamedResolutionError::Sink)?;
                self.resolve_streaming_pass(
                    extractions,
                    StreamPassConfig {
                        limits,
                        degrade: true,
                        chunk_size: bounded_chunk,
                    },
                    reused,
                    None::<
                        &mut dyn FnMut(std::ops::Range<usize>) -> Result<Vec<Extraction>, String>,
                    >,
                    sink,
                )
            }
            outcome => outcome,
        }
    }

    /// Resolve `total_files` extractions loaded in bounded chunks via
    /// `load_chunk(start_index, chunk_size)` without requiring the full corpus
    /// of [`Extraction`] structs to be held in memory at once.
    ///
    /// Uses pre-collected [`SeamIndexState`] for cross-language seam edges and
    /// emits per-file contract edges while each chunk is resident.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_all_streaming_from_chunks_with_limits_reusing<F>(
        &self,
        total_files: usize,
        seam_state: &SeamIndexState,
        limits: ResolutionLimits,
        reused: &BTreeMap<String, ReusedFileResolution>,
        chunk_size: usize,
        mut load_chunk: F,
        sink: &mut dyn ResolutionChunkSink,
    ) -> Result<StreamedResolutionSummary, StreamedResolutionError>
    where
        F: FnMut(usize, usize) -> Result<Vec<Extraction>, String>,
    {
        let bounded_chunk = chunk_size.max(1);
        match self.resolve_streaming_pass_from_chunks(
            total_files,
            seam_state,
            limits,
            false,
            reused,
            bounded_chunk,
            &mut load_chunk,
            sink,
        ) {
            Err(StreamedResolutionError::Limit(_)) if limits.on_exceed == LimitPolicy::Degrade => {
                sink.reset_for_retry()
                    .map_err(StreamedResolutionError::Sink)?;
                self.resolve_streaming_pass_from_chunks(
                    total_files,
                    seam_state,
                    limits,
                    true,
                    reused,
                    bounded_chunk,
                    &mut load_chunk,
                    sink,
                )
            }
            outcome => outcome,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_streaming_pass_from_chunks<F>(
        &self,
        total_files: usize,
        seam_state: &SeamIndexState,
        limits: ResolutionLimits,
        degrade: bool,
        reused: &BTreeMap<String, ReusedFileResolution>,
        chunk_size: usize,
        load_chunk: &mut F,
        sink: &mut dyn ResolutionChunkSink,
    ) -> Result<StreamedResolutionSummary, StreamedResolutionError>
    where
        F: FnMut(usize, usize) -> Result<Vec<Extraction>, String>,
    {
        let global_candidates = Mutex::new(GlobalCandidateCache {
            degrade,
            ..Default::default()
        });

        let mut package_groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut files_resolved = 0usize;
        let mut chunks_processed = 0usize;
        let mut max_chunk_files = 0usize;
        let mut total_edges_streamed = 0usize;
        let mut total_unresolved_streamed = 0usize;
        let mut has_budget_gaps = false;
        let mut contract_edges: Vec<ResolvedEdge> = Vec::new();
        self.emit_contract_edges(&[], &mut contract_edges);

        let mut offset = 0usize;
        while offset < total_files {
            let count = (total_files - offset).min(chunk_size);
            let chunk_exts = load_chunk(offset, count).map_err(StreamedResolutionError::Sink)?;
            if chunk_exts.is_empty() {
                break;
            }
            offset += chunk_exts.len();

            self.emit_contract_edges_for_files(&chunk_exts, &mut contract_edges);

            let resolve_one =
                |ext: &Extraction| -> Result<Option<FileResolution>, ResolutionLimitError> {
                    if let Some(cached) = reused.get(&ext.file_path) {
                        if cached.content_hash == ext.content_hash
                            && self.dependencies_match(&cached.index_deps)
                        {
                            return Ok(None);
                        }
                    }
                    self.resolve_single_file(ext, limits, &global_candidates)
                        .map(Some)
                };
            let chunk_res: Vec<Option<FileResolution>> = if degrade {
                chunk_exts
                    .iter()
                    .map(resolve_one)
                    .collect::<Result<Vec<_>, _>>()?
            } else {
                chunk_exts
                    .par_iter()
                    .map(resolve_one)
                    .collect::<Result<Vec<_>, _>>()?
            };

            chunks_processed += 1;
            max_chunk_files = max_chunk_files.max(chunk_exts.len());

            let mut chunk_outputs: Vec<ChunkFileOutput<'_>> = Vec::with_capacity(chunk_exts.len());
            for (ext, per) in chunk_exts.iter().zip(chunk_res) {
                match per {
                    None => {
                        if let Some(cached) = reused.get(&ext.file_path) {
                            if !has_budget_gaps
                                && cached.unresolved.iter().any(|u| {
                                    matches!(u.resolution.as_ref(), Resolution::CappedGlobal { .. })
                                })
                            {
                                has_budget_gaps = true;
                            }
                            for (package, files) in &cached.package_groups {
                                package_groups
                                    .entry(package.clone())
                                    .or_default()
                                    .extend(files.iter().cloned());
                            }
                            total_edges_streamed += cached.edges.len();
                            total_unresolved_streamed += cached.unresolved.len();
                            chunk_outputs.push(ChunkFileOutput {
                                file_path: ext.file_path.as_str(),
                                content_hash: ext.content_hash,
                                reused: true,
                                edges: cached.edges.clone(),
                                unresolved: cached.unresolved.clone(),
                                package_groups: cached.package_groups.clone(),
                                index_deps: cached.index_deps.clone(),
                            });
                        }
                    }
                    Some((file_edges, file_unresolved, file_packages, index_deps)) => {
                        debug_assert!(
                            self.dangling_swift_targets(&file_edges).is_empty(),
                            "an edge targets a spelling that is no indexed symbol: {:?}",
                            self.dangling_swift_targets(&file_edges)
                        );
                        files_resolved += 1;
                        if !has_budget_gaps
                            && file_unresolved.iter().any(|u| {
                                matches!(u.resolution.as_ref(), Resolution::CappedGlobal { .. })
                            })
                        {
                            has_budget_gaps = true;
                        }
                        for (package, files) in &file_packages {
                            package_groups
                                .entry(package.clone())
                                .or_default()
                                .extend(files.iter().cloned());
                        }
                        total_edges_streamed += file_edges.len();
                        total_unresolved_streamed += file_unresolved.len();
                        chunk_outputs.push(ChunkFileOutput {
                            file_path: ext.file_path.as_str(),
                            content_hash: ext.content_hash,
                            reused: false,
                            edges: file_edges,
                            unresolved: file_unresolved,
                            package_groups: file_packages,
                            index_deps,
                        });
                    }
                }
            }

            sink.accept_chunk(chunk_outputs)
                .map_err(StreamedResolutionError::Sink)?;
            // In parallel: a chunk's extractions are many small allocations, and
            // the next chunk waits for them to be freed.
            chunk_exts.into_par_iter().for_each(drop);
        }

        let budget = {
            let cache = global_candidates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ResolutionBudgetUsage {
                visits: cache.visits,
                retained_bytes: cache.retained_bytes,
                evidence_bytes: cache.evidence_bytes,
            }
        };

        let mut post_pass_edges: Vec<ResolvedEdge> = Vec::new();
        for (pkg_node, files) in package_groups {
            let reason = if pkg_node.starts_with("module:") {
                "Swift module star topology"
            } else {
                "Go package star topology"
            };
            for file in files {
                post_pass_edges.push(ResolvedEdge::resolved(
                    file.clone(),
                    pkg_node.clone(),
                    file,
                    pkg_node.clone(),
                    EdgeKind::MemberOf,
                    Arc::new(Resolution::Structural {
                        target_symbol: pkg_node.clone(),
                        target_file: pkg_node.clone(),
                    }),
                    Some(reason.to_string()),
                ));
            }
        }
        post_pass_edges.extend(contract_edges);
        post_pass_edges.extend(self.resolve_cross_language_seams_from_state(seam_state));

        debug_assert!(
            self.dangling_swift_targets(&post_pass_edges).is_empty(),
            "a post-pass edge targets a spelling that is no indexed symbol: {:?}",
            self.dangling_swift_targets(&post_pass_edges)
        );

        Ok(StreamedResolutionSummary {
            files_resolved,
            chunks_processed,
            max_chunk_files,
            total_edges_streamed,
            total_unresolved_streamed,
            has_budget_gaps,
            budget,
            post_pass_edges,
            inert_values: self.inert_values.as_untracked().clone(),
            receiver_types: self.receiver_types.as_untracked().clone(),
            reexport_chains: self.reexport_chains.as_untracked().clone(),
        })
    }

    /// Resolve `extractions`, returning a cached file unchanged when `reused`
    /// holds that path and the same content hash.
    ///
    /// An empty `reused` is [`Self::resolve_all_with_limits`]. A hash mismatch
    /// is a miss and the file is resolved. The post-pass still runs over every
    /// file, reused or not, so analysis receives the full edge set.
    ///
    /// Resolves `extractions` in deterministic bounded chunks so the full
    /// `per_file` batch never coexists in memory alongside the merged output.
    pub fn resolve_all_with_limits_reusing(
        &self,
        extractions: &[Extraction],
        limits: ResolutionLimits,
        reused: BTreeMap<String, ReusedFileResolution>,
    ) -> Result<ResolveReuse, ResolutionLimitError> {
        let mut sink = InMemoryChunkSink::new();
        let summary = match self.resolve_all_streaming_with_limits_reusing(
            extractions,
            limits,
            &reused,
            DEFAULT_RESOLUTION_CHUNK_SIZE,
            &mut sink,
        ) {
            Ok(summary) => summary,
            Err(StreamedResolutionError::Limit(err)) => return Err(err),
            Err(StreamedResolutionError::Sink(msg)) => {
                unreachable!("InMemoryChunkSink never returns an error: {msg}");
            }
        };
        drop(reused);
        let budget = summary.budget;
        let result = summary.finalize(sink.edges, sink.unresolved);
        Ok(ResolveReuse {
            result,
            produced: sink.produced,
            file_index_deps: sink.file_index_deps,
            budget,
        })
    }

    fn resolve_streaming_pass<F>(
        &self,
        extractions: &[Extraction],
        config: StreamPassConfig,
        reused: &BTreeMap<String, ReusedFileResolution>,
        mut load_chunk: Option<&mut F>,
        sink: &mut dyn ResolutionChunkSink,
    ) -> Result<StreamedResolutionSummary, StreamedResolutionError>
    where
        F: FnMut(std::ops::Range<usize>) -> Result<Vec<Extraction>, String> + ?Sized,
    {
        let StreamPassConfig {
            limits,
            degrade,
            chunk_size,
        } = config;
        let global_candidates = Mutex::new(GlobalCandidateCache {
            degrade,
            ..Default::default()
        });

        let mut package_groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut files_resolved = 0usize;
        let mut chunks_processed = 0usize;
        let mut max_chunk_files = 0usize;
        let mut total_edges_streamed = 0usize;
        let mut total_unresolved_streamed = 0usize;
        let mut has_budget_gaps = false;
        let contract_matcher = if load_chunk.is_some() {
            Some(self.contract_matcher())
        } else {
            None
        };
        let mut streamed_contract_edges: Vec<ResolvedEdge> = Vec::new();
        if let Some(ref matcher) = contract_matcher {
            if !matcher.is_empty() {
                matcher.emit_synthetic_nodes(&mut streamed_contract_edges);
            }
        }

        // Per-file resolution runs in parallel within each bounded chunk.
        //
        // Sound because `resolve_single_file` reads only `self` — the symbol
        // and type indexes, both immutable and fully built before this point —
        // and writes only its own file's output. `par_iter().map().collect()`
        // into a chunk `Vec` preserves input order, and iterating
        // `extractions.chunks(chunk_size)` in order preserves exact corpus
        // ordering across chunks. Under `LimitPolicy::Degrade` serial retry,
        // the caller installs a 1-thread Rayon pool so `global_candidates` is
        // charged in exact deterministic file order regardless of `chunk_size`.
        for start in (0..extractions.len()).step_by(chunk_size) {
            let end = (start + chunk_size).min(extractions.len());
            let loaded_chunk: Option<Vec<Extraction>> = match load_chunk.as_deref_mut() {
                Some(loader) => Some(loader(start..end).map_err(StreamedResolutionError::Sink)?),
                None => None,
            };
            let chunk_exts: &[Extraction] =
                loaded_chunk.as_deref().unwrap_or(&extractions[start..end]);
            if let Some(ref matcher) = contract_matcher {
                if !matcher.is_empty() {
                    for ext in chunk_exts {
                        matcher.emit_for_file(ext, &mut streamed_contract_edges);
                    }
                }
            }
            let resolve_one =
                |ext: &Extraction| -> Result<Option<FileResolution>, ResolutionLimitError> {
                    if let Some(cached) = reused.get(&ext.file_path) {
                        if cached.content_hash == ext.content_hash
                            && self.dependencies_match(&cached.index_deps)
                        {
                            return Ok(None);
                        }
                    }
                    self.resolve_single_file(ext, limits, &global_candidates)
                        .map(Some)
                };
            let chunk_res: Vec<Option<FileResolution>> = if degrade {
                chunk_exts
                    .iter()
                    .map(resolve_one)
                    .collect::<Result<Vec<_>, _>>()?
            } else {
                chunk_exts
                    .par_iter()
                    .map(resolve_one)
                    .collect::<Result<Vec<_>, _>>()?
            };

            chunks_processed += 1;
            max_chunk_files = max_chunk_files.max(chunk_exts.len());

            let mut chunk_outputs: Vec<ChunkFileOutput<'_>> = Vec::with_capacity(chunk_exts.len());
            for (ext, per) in chunk_exts.iter().zip(chunk_res) {
                match per {
                    None => {
                        if let Some(cached) = reused.get(&ext.file_path) {
                            if !has_budget_gaps
                                && cached.unresolved.iter().any(|u| {
                                    matches!(u.resolution.as_ref(), Resolution::CappedGlobal { .. })
                                })
                            {
                                has_budget_gaps = true;
                            }
                            for (package, files) in &cached.package_groups {
                                package_groups
                                    .entry(package.clone())
                                    .or_default()
                                    .extend(files.iter().cloned());
                            }
                            total_edges_streamed += cached.edges.len();
                            total_unresolved_streamed += cached.unresolved.len();
                            chunk_outputs.push(ChunkFileOutput {
                                file_path: ext.file_path.as_str(),
                                content_hash: ext.content_hash,
                                reused: true,
                                edges: cached.edges.clone(),
                                unresolved: cached.unresolved.clone(),
                                package_groups: cached.package_groups.clone(),
                                index_deps: cached.index_deps.clone(),
                            });
                        }
                    }
                    Some((file_edges, file_unresolved, file_packages, index_deps)) => {
                        debug_assert!(
                            self.dangling_swift_targets(&file_edges).is_empty(),
                            "an edge targets a spelling that is no indexed symbol: {:?}",
                            self.dangling_swift_targets(&file_edges)
                        );
                        files_resolved += 1;
                        if !has_budget_gaps
                            && file_unresolved.iter().any(|u| {
                                matches!(u.resolution.as_ref(), Resolution::CappedGlobal { .. })
                            })
                        {
                            has_budget_gaps = true;
                        }
                        for (package, files) in &file_packages {
                            package_groups
                                .entry(package.clone())
                                .or_default()
                                .extend(files.iter().cloned());
                        }
                        total_edges_streamed += file_edges.len();
                        total_unresolved_streamed += file_unresolved.len();
                        chunk_outputs.push(ChunkFileOutput {
                            file_path: ext.file_path.as_str(),
                            content_hash: ext.content_hash,
                            reused: false,
                            edges: file_edges,
                            unresolved: file_unresolved,
                            package_groups: file_packages,
                            index_deps,
                        });
                    }
                }
            }

            sink.accept_chunk(chunk_outputs)
                .map_err(StreamedResolutionError::Sink)?;
        }

        let budget = {
            let cache = global_candidates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ResolutionBudgetUsage {
                visits: cache.visits,
                retained_bytes: cache.retained_bytes,
                evidence_bytes: cache.evidence_bytes,
            }
        };

        // Build lightweight post-pass edges while `self` is still alive so the
        // caller can persist and drop `Resolver` before reading back the
        // streamed per-file edges.
        let mut post_pass_edges: Vec<ResolvedEdge> = Vec::new();

        // G20: synthetic package / module star edges
        for (pkg_node, files) in package_groups {
            let reason = if pkg_node.starts_with("module:") {
                "Swift module star topology"
            } else {
                "Go package star topology"
            };
            for file in files {
                post_pass_edges.push(ResolvedEdge::resolved(
                    file.clone(),
                    pkg_node.clone(),
                    file,
                    pkg_node.clone(),
                    EdgeKind::MemberOf,
                    Arc::new(Resolution::Structural {
                        target_symbol: pkg_node.clone(),
                        target_file: pkg_node.clone(),
                    }),
                    Some(reason.to_string()),
                ));
            }
        }

        // Synthetic shared protocol/schema contract boundary nodes and
        // deterministic source/test `DependsOn` edges.
        if contract_matcher.is_some() {
            post_pass_edges.extend(streamed_contract_edges);
        } else {
            self.emit_contract_edges(extractions, &mut post_pass_edges);
        }

        // Post-resolution cross-language seam pass (process spawns, embedded
        // asset bundles, and static HTTP client-to-route links).
        post_pass_edges.extend(self.resolve_cross_language_seams(extractions));

        debug_assert!(
            self.dangling_swift_targets(&post_pass_edges).is_empty(),
            "a post-pass edge targets a spelling that is no indexed symbol: {:?}",
            self.dangling_swift_targets(&post_pass_edges)
        );

        Ok(StreamedResolutionSummary {
            files_resolved,
            chunks_processed,
            max_chunk_files,
            total_edges_streamed,
            total_unresolved_streamed,
            has_budget_gaps,
            budget,
            post_pass_edges,
            inert_values: self.inert_values.as_untracked().clone(),
            receiver_types: self.receiver_types.as_untracked().clone(),
            reexport_chains: self.reexport_chains.as_untracked().clone(),
        })
    }

    /// Resolve ONLY `changed_extractions` + `invalidated_extractions`, update
    /// `meta` in place, and return a compact [`DeltaResolutionPatch`] so the
    /// caller can persist and drop `self` BEFORE loading [`ResolutionEdgesSnapshot`].
    pub fn compute_delta_resolution_patch(
        &self,
        changed_extractions: &[Extraction],
        invalidated_extractions: &[Extraction],
        deleted_paths: &[String],
        meta: &mut ResolutionMetaSnapshot,
        limits: ResolutionLimits,
    ) -> Result<DeltaResolutionPatch, ResolutionLimitError> {
        let global_candidates = Mutex::new(GlobalCandidateCache {
            degrade: false,
            ..Default::default()
        });
        let targets: Vec<&Extraction> = changed_extractions
            .iter()
            .chain(invalidated_extractions.iter())
            .collect();
        let per_file: Vec<FileResolution> = targets
            .par_iter()
            .map(|ext| self.resolve_single_file(ext, limits, &global_candidates))
            .collect::<Result<Vec<_>, _>>()?;

        let delta_budget = {
            let cache = global_candidates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ResolutionBudgetUsage {
                visits: cache.visits,
                retained_bytes: cache.retained_bytes,
                evidence_bytes: cache.evidence_bytes,
            }
        };

        let total_visits = meta.usage.visits.saturating_add(delta_budget.visits);
        if total_visits > limits.candidate_visits {
            return Err(ResolutionLimitError {
                resource: "candidate_visits",
                limit: limits.candidate_visits,
                attempted: total_visits,
            });
        }
        let total_retained = meta
            .usage
            .retained_bytes
            .saturating_add(delta_budget.retained_bytes);
        if total_retained > limits.retained_candidate_bytes {
            return Err(ResolutionLimitError {
                resource: "retained_candidate_bytes",
                limit: limits.retained_candidate_bytes,
                attempted: total_retained,
            });
        }
        let total_evidence = meta
            .usage
            .evidence_bytes
            .saturating_add(delta_budget.evidence_bytes);
        if total_evidence > limits.ambiguity_evidence_bytes {
            return Err(ResolutionLimitError {
                resource: "ambiguity_evidence_bytes",
                limit: limits.ambiguity_evidence_bytes,
                attempted: total_evidence,
            });
        }

        let mut removed_or_target: BTreeSet<String> = BTreeSet::new();
        for path in deleted_paths {
            removed_or_target.insert(path.clone());
            meta.file_index_deps.remove(path);
        }
        for ext in &targets {
            removed_or_target.insert(ext.file_path.clone());
        }

        let mut new_edges: Vec<ResolvedEdge> = Vec::new();
        let mut new_unresolved: Vec<UnresolvedReference> = Vec::new();
        let mut package_groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (ext, (file_edges, file_unresolved, file_packages, index_deps)) in
            targets.iter().zip(per_file)
        {
            meta.file_index_deps.insert(
                ext.file_path.clone(),
                index_deps.into_iter().map(|(b, _)| b).collect(),
            );
            new_edges.extend(file_edges);
            new_unresolved.extend(file_unresolved);
            for (package, files) in file_packages {
                package_groups.entry(package).or_default().extend(files);
            }
        }

        for (pkg_node, files) in package_groups {
            let reason = if pkg_node.starts_with("module:") {
                "Swift module star topology"
            } else {
                "Go package star topology"
            };
            for file in files {
                new_edges.push(ResolvedEdge::resolved(
                    file.clone(),
                    pkg_node.clone(),
                    file,
                    pkg_node.clone(),
                    EdgeKind::MemberOf,
                    Arc::new(Resolution::Structural {
                        target_symbol: pkg_node.clone(),
                        target_file: pkg_node.clone(),
                    }),
                    Some(reason.to_string()),
                ));
            }
        }

        self.emit_contract_edges_for_files(changed_extractions, &mut new_edges);
        self.emit_contract_edges_for_files(invalidated_extractions, &mut new_edges);

        if !self.inert_values.is_empty() {
            for edge in new_edges.iter_mut() {
                if edge.edge_kind == EdgeKind::Calls
                    && self.inert_values.contains(edge.target_symbol.as_str())
                {
                    edge.edge_kind = EdgeKind::References;
                }
            }
        }

        meta.seam_state
            .apply_delta(changed_extractions, deleted_paths);
        new_edges.extend(self.resolve_cross_language_seams_from_state(&meta.seam_state));

        sort_edges(&mut new_edges);
        new_edges.dedup_by(|left, right| edges_equal(left, right));
        sort_unresolved(&mut new_unresolved);

        Ok(DeltaResolutionPatch {
            removed_or_target,
            new_edges,
            new_unresolved,
            receiver_types: self.receiver_types.as_untracked().clone(),
            reexport_chains: self.reexport_chains.as_untracked().clone(),
            usage: delta_budget,
        })
    }

    /// Incrementally resolve only `changed_extractions` and `invalidated_extractions`,
    /// apply all post-passes incrementally, and linear-merge into `prior_state` in place.
    ///
    /// Returns `Err` if resolution budgets could be exceeded so the caller falls
    /// back cleanly to a full `resolve_all_with_limits` pass.
    pub fn resolve_delta_with_limits(
        &self,
        changed_extractions: &[Extraction],
        invalidated_extractions: &[Extraction],
        deleted_paths: &[String],
        prior_state: &mut ResolutionStateSnapshot,
        limits: ResolutionLimits,
    ) -> Result<ResolutionBudgetUsage, ResolutionLimitError> {
        let global_candidates = Mutex::new(GlobalCandidateCache {
            degrade: false,
            ..Default::default()
        });
        let targets: Vec<&Extraction> = changed_extractions
            .iter()
            .chain(invalidated_extractions.iter())
            .collect();
        let per_file: Vec<FileResolution> = targets
            .par_iter()
            .map(|ext| self.resolve_single_file(ext, limits, &global_candidates))
            .collect::<Result<Vec<_>, _>>()?;

        let delta_budget = {
            let cache = global_candidates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ResolutionBudgetUsage {
                visits: cache.visits,
                retained_bytes: cache.retained_bytes,
                evidence_bytes: cache.evidence_bytes,
            }
        };

        // Conservative budget check matching `ReuseBudgetReceipt`: if prior +
        // delta usage could exceed any limit, signal fallback to full resolve.
        let total_visits = prior_state.usage.visits.saturating_add(delta_budget.visits);
        if total_visits > limits.candidate_visits {
            return Err(ResolutionLimitError {
                resource: "candidate_visits",
                limit: limits.candidate_visits,
                attempted: total_visits,
            });
        }
        let total_retained = prior_state
            .usage
            .retained_bytes
            .saturating_add(delta_budget.retained_bytes);
        if total_retained > limits.retained_candidate_bytes {
            return Err(ResolutionLimitError {
                resource: "retained_candidate_bytes",
                limit: limits.retained_candidate_bytes,
                attempted: total_retained,
            });
        }
        let total_evidence = prior_state
            .usage
            .evidence_bytes
            .saturating_add(delta_budget.evidence_bytes);
        if total_evidence > limits.ambiguity_evidence_bytes {
            return Err(ResolutionLimitError {
                resource: "ambiguity_evidence_bytes",
                limit: limits.ambiguity_evidence_bytes,
                attempted: total_evidence,
            });
        }

        let mut removed_or_target: BTreeSet<&str> = BTreeSet::new();
        for path in deleted_paths {
            removed_or_target.insert(path.as_str());
            prior_state.file_index_deps.remove(path);
        }
        for ext in &targets {
            removed_or_target.insert(ext.file_path.as_str());
        }

        let mut new_edges: Vec<ResolvedEdge> = Vec::new();
        let mut new_unresolved: Vec<UnresolvedReference> = Vec::new();
        let mut package_groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (ext, (file_edges, file_unresolved, file_packages, index_deps)) in
            targets.iter().zip(per_file)
        {
            prior_state.file_index_deps.insert(
                ext.file_path.clone(),
                index_deps.into_iter().map(|(b, _)| b).collect(),
            );
            new_edges.extend(file_edges);
            new_unresolved.extend(file_unresolved);
            for (package, files) in file_packages {
                package_groups.entry(package).or_default().extend(files);
            }
        }

        // G20: synthetic package / module star edges for re-resolved files.
        for (pkg_node, files) in package_groups {
            let reason = if pkg_node.starts_with("module:") {
                "Swift module star topology"
            } else {
                "Go package star topology"
            };
            for file in files {
                new_edges.push(ResolvedEdge::resolved(
                    file.clone(),
                    pkg_node.clone(),
                    file,
                    pkg_node.clone(),
                    EdgeKind::MemberOf,
                    Arc::new(Resolution::Structural {
                        target_symbol: pkg_node.clone(),
                        target_file: pkg_node.clone(),
                    }),
                    Some(reason.to_string()),
                ));
            }
        }

        // Per-file contract `DependsOn` edges (synthetic `contract:` self-nodes
        // are already present in `prior_state.edges` because manifests did not change).
        self.emit_contract_edges_for_files(changed_extractions, &mut new_edges);
        self.emit_contract_edges_for_files(invalidated_extractions, &mut new_edges);

        // Inert-value rewrite for newly produced edges (any unchanged file whose
        // target flipped inert <-> callable was invalidated via `InertValues` bucket).
        if !self.inert_values.is_empty() {
            for edge in new_edges.iter_mut() {
                if edge.edge_kind == EdgeKind::Calls
                    && self.inert_values.contains(edge.target_symbol.as_str())
                {
                    edge.edge_kind = EdgeKind::References;
                }
            }
        }

        // Update compact seam state and recompute all `EdgeKind::WiredTo` seam edges.
        prior_state
            .seam_state
            .apply_delta(changed_extractions, deleted_paths);
        new_edges.extend(self.resolve_cross_language_seams_from_state(&prior_state.seam_state));

        // Sort & dedup only the newly produced rows, then O(N + M) linear-merge
        // with the already-sorted retained rows from `prior_state`.
        sort_edges(&mut new_edges);
        new_edges.dedup_by(|left, right| edges_equal(left, right));

        sort_unresolved(&mut new_unresolved);

        let old_edges = std::mem::take(&mut prior_state.edges);
        let retained_edges = old_edges.into_iter().filter(|e| {
            !removed_or_target.contains(e.source_file.as_str()) && e.edge_kind != EdgeKind::WiredTo
        });
        prior_state.edges = merge_sorted_edges(retained_edges, new_edges.into_iter());

        let old_unresolved = std::mem::take(&mut prior_state.unresolved);
        let retained_unresolved = old_unresolved
            .into_iter()
            .filter(|u| !removed_or_target.contains(u.source_file.as_str()));
        prior_state.unresolved =
            merge_sorted_unresolved(retained_unresolved, new_unresolved.into_iter());

        debug_assert!(
            self.dangling_swift_targets(&prior_state.edges).is_empty(),
            "an edge targets a spelling that is no indexed symbol: {:?}",
            self.dangling_swift_targets(&prior_state.edges)
        );
        Ok(delta_budget)
    }

    fn resolve_single_file(
        &self,
        ext: &Extraction,
        limits: ResolutionLimits,
        global_candidates: &Mutex<GlobalCandidateCache>,
    ) -> Result<FileResolution, ResolutionLimitError> {
        let dep_guard = deps::DepRecordGuard::push();
        let _glob_memo = super::glob_memo::GlobMemoGuard::open();
        let mut local_candidates: BTreeMap<(&str, bool), Arc<GlobalCandidates>> = BTreeMap::new();
        let mut rust_cache = super::rust_site_scope::RustPathCache::default();
        let mut edges: Vec<ResolvedEdge> = Vec::new();
        let mut unresolved: Vec<UnresolvedReference> = Vec::new();
        let mut package_groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let family = LangFamily::from_lang(&ext.language);
        // The scope a Python statement is read in. A call in a function
        // names it; one in a class body is recorded with no caller, and
        // its span says which class body it is written in; one outside
        // every function and class is read at module scope.
        let py_call_scopes =
            (family == LangFamily::Python).then(|| pytypes::python_scope_containers(ext));
        let read_scope = |caller: Option<&'_ str>, span: &Span| -> Option<String> {
            caller.map(str::to_string).or_else(|| {
                py_call_scopes.as_ref().and_then(|scopes| {
                    pytypes::python_innermost_container(scopes, span)
                        .map(|(_, scope)| scope.to_string())
                })
            })
        };

        // Lexical containment. The file owns every symbol declared in it —
        // including nested methods — and a type additionally owns its own
        // methods, which is exactly the frozen baseline's `contains` shape.
        for sym in &ext.symbols {
            if sym.kind == SymbolKind::File {
                continue;
            }
            edges.push(ResolvedEdge::resolved(
                ext.file_path.clone(),
                ext.file_path.clone(),
                ext.file_path.clone(),
                sym.qualified_name.clone(),
                EdgeKind::Contains,
                Arc::new(Resolution::SameFile {
                    target_symbol: sym.qualified_name.clone(),
                    target_file: ext.file_path.clone(),
                }),
                None,
            ));
            // A method is contained twice: once by the file, once by the
            // type that declares it. Only emit the second when the parent
            // is a real type rather than the file itself.
            if let Some(parent) = sym
                .parent_symbol
                .as_deref()
                .filter(|parent| *parent != ext.file_path)
            {
                edges.push(ResolvedEdge::resolved(
                    ext.file_path.clone(),
                    ext.file_path.clone(),
                    parent.to_string(),
                    sym.qualified_name.clone(),
                    EdgeKind::Contains,
                    Arc::new(Resolution::SameFile {
                        target_symbol: sym.qualified_name.clone(),
                        target_file: ext.file_path.clone(),
                    }),
                    None,
                ));
            }
        }

        // G20: Group Go package / Swift module members for star topology
        if family == LangFamily::Go {
            if let Some(pkg_name) = go_package_name_of(ext) {
                if pkg_name != "main" {
                    let dir = Self::parent_dir(&ext.file_path);
                    let key = format!("package:{dir}/{pkg_name}");
                    package_groups
                        .entry(key)
                        .or_default()
                        .insert(ext.file_path.clone());
                }
            }
        }
        if family == LangFamily::Swift {
            for module in self
                .swift_module_by_file
                .get(&ext.file_path)
                .into_iter()
                .flatten()
            {
                let key = format!("module:{module}");
                package_groups
                    .entry(key)
                    .or_default()
                    .insert(ext.file_path.clone());
            }
        }

        // Resolve imports
        //
        // One path-loaded file is often named by several imports in the
        // same loader — the handle, and the loader function that
        // returns it — but it is one dependency, so one edge.
        let mut path_loaded: BTreeSet<String> = BTreeSet::new();
        for imp in &ext.imports {
            let targets: Vec<ResolvedImportTarget> = match &imp.path_load {
                // A `sys.path` entry is not an import of anything.
                Some(load) if load.kind == PathLoadKind::SearchDirectory => continue,
                Some(load) => match self.resolve_loaded_module(ext, imp, load) {
                    // Already linked: neither a second edge nor a
                    // spurious "resolved to nothing" row.
                    Some(target) if !path_loaded.insert(target.clone()) => continue,
                    resolved => resolved
                        .into_iter()
                        .map(ResolvedImportTarget::exact)
                        .collect(),
                },
                None => self.resolve_import_targets_or_search_dirs(ext, imp),
            };
            // R5. A relative specifier that named no indexed file is an
            // index gap: the `Imports` edge that should exist is
            // missing, and emitting only on success made that
            // indistinguishable from "this file imports nothing".
            // Absolute specifiers are not recorded — `import "strings"`
            // resolving to nothing is the expected case and carries no
            // information.
            if targets.is_empty()
                && (Self::specifier_is_repo_relative(&imp.module_specifier)
                    || self.specifier_is_ts_mapped(
                        &ext.file_path,
                        &ext.language,
                        &imp.module_specifier,
                    ))
            {
                unresolved.push(UnresolvedReference {
                    source_file: ext.file_path.clone(),
                    source_symbol: ext.file_path.clone(),
                    callee_name: imp.module_specifier.clone(),
                    kind: UnresolvedKind::Import,
                    resolution: Arc::new(Resolution::Unresolved {
                        reason: format!(
                            "relative import {:?} in {} resolved to no indexed file",
                            imp.module_specifier, ext.file_path
                        ),
                    }),
                    class: UnresolvedClass::Unresolved,
                    receiver: None,
                    site: None,
                });
            }
            let edge_targets: Vec<ResolvedImportTarget> = if ext.language == "go" {
                let paths: Vec<String> = targets
                    .into_iter()
                    .map(ResolvedImportTarget::into_path)
                    .collect();
                self.go_import_edge_targets(&paths)
                    .into_iter()
                    .map(ResolvedImportTarget::exact)
                    .collect()
            } else if ext.language == "swift" {
                self.swift_import_edge_targets(&imp.module_specifier)
                    .into_iter()
                    .map(ResolvedImportTarget::exact)
                    .collect()
            } else {
                targets
            };
            for target in edge_targets {
                let target_f = target.path;
                // X41. An import that names the file it is written in
                // is a real statement about the module tree — `mod
                // tests { use super::*; }` — and not a dependency
                // between files. `langimports/rust.rs` already declines
                // to emit one for the `mod` half of the same fact, for
                // the same reason: "emitting an import for it would be
                // an edge from a file to itself". The import is still
                // *resolved*, so it stops being recorded as an
                // unresolved relative import; only the self-loop is
                // withheld.
                if target_f == ext.file_path {
                    continue;
                }
                let resolution = match target.kind {
                    ImportMatchKind::Exact => Arc::new(Resolution::ImportScoped {
                        target_symbol: target_f.clone(),
                        target_file: target_f.clone(),
                        imported_from: imp.module_specifier.clone(),
                    }),
                    ImportMatchKind::BasenameFallback => Arc::new(Resolution::UniqueGlobal {
                        target_symbol: target_f.clone(),
                        target_file: target_f.clone(),
                        family,
                    }),
                };
                edges.push(ResolvedEdge::resolved(
                    ext.file_path.clone(),
                    target_f.clone(),
                    ext.file_path.clone(),
                    target_f,
                    EdgeKind::Imports,
                    resolution,
                    Some(imp.raw_import.clone()),
                ));
            }
        }

        // Python calls by start offset: the one way to tell `f(x).m()`
        // from `f.m()`, whose extracted receivers are both `f`, is the
        // inner call `f(x)` that begins where the outer call begins.
        let (py_calls_at, py_field_reads) = if family == LangFamily::Python {
            (
                pytypes::python_calls_by_start(ext),
                pytypes::python_field_reads(ext),
            )
        } else {
            Default::default()
        };

        // The Go type evaluator's per-file tables; `None` for a file
        // with no extracted Go facts, which leaves its calls to the
        // name-based ladder below.
        let go_index = if family == LangFamily::Go {
            GoFileIndex::new(ext)
        } else {
            None
        };

        // Resolve calls using Resolution Ladder (SameFile -> ImportScoped -> UniqueGlobal -> AmbiguousGlobal)
        let explicit_calls = ext.calls.len();
        // A language with no call extractor still records the sites it
        // recognized. They must not enter the ladder: a unique global
        // named `file` would become a Calls edge. The row says the
        // language extracts no calls, and the walk stops.
        let extracts_calls = ext
            .capabilities()
            .contains(devmap_extract::languages::Capability::Calls);
        for (call_index, call) in ext.calls.iter().chain(&ext.rust_implicit_calls).enumerate() {
            // An implicit call is a candidate: when no rung binds it
            // it is dropped, not recorded (see
            // `Extraction::rust_implicit_calls`).
            let implicit_candidate = call_index >= explicit_calls;
            if !extracts_calls {
                if !implicit_candidate {
                    unresolved.push(UnresolvedReference {
                        source_file: ext.file_path.clone(),
                        source_symbol: call
                            .caller_symbol
                            .clone()
                            .unwrap_or_else(|| ext.file_path.clone()),
                        callee_name: call.callee_name.clone(),
                        kind: UnresolvedKind::Call,
                        resolution: Arc::new(Resolution::Unresolved {
                            reason: format!("`{}` extracts no calls", ext.language),
                        }),
                        class: UnresolvedClass::Unresolved,
                        receiver: call.receiver_expr.clone(),
                        site: Some(SiteBytes::of(&call.span)),
                    });
                }
                continue;
            }
            // The resolution is the *only* record of what was found:
            // it names the target file and symbol, and
            // `Resolution::confidence` scores it. A parallel
            // `resolved_target` used to hold the same two strings a
            // second time, which is the same shape as the confidence
            // drift this crate was audited for — two fields that must
            // agree, with nothing making them.
            let mut resolution: Option<Arc<Resolution>> = None;

            // RA1: local binding evidence must be consulted before a
            // same-file/import/global rung can invent a target for it.
            // A nested `const walk = () => { … }; walk()` is the one
            // local whose value *is* known: this file extracted that
            // arrow as a symbol whose parent is the caller. That join
            // is tried first and does not depend on `local_bindings`
            // covering nested const arrows (they are function
            // symbols, not site bindings).
            // Kotlin `op(2)` where `op` is a typed value: the call is
            // `op.invoke(2)`. Asked first because a local is otherwise
            // refused below as "a local binding whose value is not
            // known" — here its *type* is known and names the target.
            if family == LangFamily::Kotlin && call.receiver_expr.is_none() {
                let binding = ext.local_binding_at(call.span.start_byte, &call.callee_name);
                if let Some(class_type) = self.receiver_type_for(
                    &ext.file_path,
                    call.caller_symbol.as_deref(),
                    &call.callee_name,
                    binding,
                ) {
                    let key = (family, class_type.clone(), "invoke".to_string());
                    if let Some((target_f, target_symbol)) =
                        self.type_methods.get(&key).and_then(|hits| {
                            self.type_method_target(
                                &ext.file_path,
                                &class_type,
                                hits,
                                Site::of(call.span.start_byte),
                            )
                        })
                    {
                        resolution = Some(Arc::new(Resolution::ReceiverType {
                            target_symbol: target_symbol.to_string(),
                            target_file: target_f.to_string(),
                            receiver_type: class_type,
                        }));
                    }
                }
            }
            // A bare call inside `x.apply { .. }` / `with(x) { .. }` is
            // first a member of `x`'s type (Kotlin tries the implicit
            // receiver before any function in scope). A member of an
            // indexed type is that type's; a type the corpus does not
            // declare may declare it, so a project namesake is not
            // evidence about this call and binding it would be a guess.
            if family == LangFamily::Kotlin
                && call.receiver_expr.is_none()
                && resolution.is_none()
                && ext
                    .local_binding_at(call.span.start_byte, &call.callee_name)
                    .is_none()
            {
                if let Some(receiver) = ext.scope_receiver_at(call.span.start_byte) {
                    let root = Self::path_root(receiver);
                    let binding = ext.local_binding_at(call.span.start_byte, root);
                    if let Some(class_type) = self.receiver_type_for(
                        &ext.file_path,
                        call.caller_symbol.as_deref(),
                        receiver,
                        binding,
                    ) {
                        let key = (family, class_type.clone(), call.callee_name.clone());
                        if let Some((target_f, target_symbol)) =
                            self.type_methods.get(&key).and_then(|hits| {
                                self.type_method_target(
                                    &ext.file_path,
                                    &class_type,
                                    hits,
                                    Site::of(call.span.start_byte),
                                )
                            })
                        {
                            resolution = Some(Arc::new(Resolution::ReceiverType {
                                target_symbol: target_symbol.to_string(),
                                target_file: target_f.to_string(),
                                receiver_type: class_type,
                            }));
                        } else if !self.declares_type(family, &class_type) {
                            resolution = Some(Arc::new(Resolution::Unresolved {
                                        reason: format!(
                                            "the implicit receiver is a {class_type}, which the index does not declare, so a member of it may be meant"
                                        ),
                                    }));
                        }
                    }
                }
            }
            // Set when `local_binding_at` aborts a bare call so the
            // unresolved emission block below classifies it as
            // `LocalBinding` even when `scope_declares_local` misses an
            // outer-function or closure-local binding.
            let mut local_binding_miss = false;
            if call.receiver_expr.is_none() && resolution.is_none() {
                if let Some(target_symbol) = self.local_extracted_callee(
                    &ext.file_path,
                    family,
                    &ext.language,
                    call.caller_symbol.as_deref(),
                    &call.callee_name,
                ) {
                    resolution = Some(Arc::new(Resolution::SameFile {
                        target_symbol,
                        target_file: ext.file_path.clone(),
                    }));
                } else if let Some((class_file, identity)) = (family == LangFamily::Python
                    && call.callee_name == "cls")
                    .then_some(call.caller_symbol.as_deref())
                    .flatten()
                    .and_then(|caller| self.python_cls_target(&ext.file_path, caller))
                {
                    // `cls(...)` inside a method constructs the class
                    // the method is written in. `cls` is a parameter,
                    // so the local-binding arm below would otherwise
                    // claim it.
                    resolution = Some(Arc::new(Resolution::ReceiverType {
                        receiver_type: identity
                            .rsplit("::")
                            .next()
                            .unwrap_or(&identity)
                            .to_string(),
                        target_symbol: identity,
                        target_file: class_file,
                    }));
                } else if let Some(binding) =
                    ext.local_binding_at(call.span.start_byte, &call.callee_name)
                {
                    // Java has separate variable and method namespaces
                    // (JLS 6.4.1 / probe J10): a local variable or
                    // parameter never shadows a bare method call
                    // `name(..)` regardless of whether its type is known.
                    // A Kotlin value of a declared, non-function type is
                    // not what `name(..)` calls unless the type declares
                    // `invoke` (asked above): `privacyMode: PrivacyMode =
                    // privacyMode()` and `text(context, text)` both call
                    // the *function* beside a parameter of that name.
                    // Only a Kotlin value of unknown or function type shadows.
                    let typed_non_invokable = family == LangFamily::Java
                        || (family == LangFamily::Kotlin && binding.declared_type.is_some());
                    if !typed_non_invokable {
                        local_binding_miss = true;
                        resolution = Some(Arc::new(Resolution::Unresolved {
                            reason: "the callee is a local binding whose value is not known"
                                .to_string(),
                        }));
                    }
                }
            }

            // 0. A Go receiver whose type the evaluator can state: the
            // type is identified (package and name, not a bare name), so
            // the method is the one Go's selector rules pick — and a
            // type that lives outside the index binds nothing in it.
            // What it cannot tell falls through to the rungs below.
            let mut go_class: Option<UnresolvedClass> = None;
            let mut cpp_class: Option<UnresolvedClass> = None;
            let mut csharp_class: Option<UnresolvedClass> = None;
            let mut php_class: Option<UnresolvedClass> = None;
            // A Rust receiver typed to an indexed struct or enum that
            // declares, derefs to, inherits and is blanket-supplied no
            // member of this name (set by the typed-receiver rung).
            let mut rust_member_miss = false;
            let mut rust_derived_clone = false;
            let mut typed_member_absent = false;
            // A Rust call the receiver's wrapper answers itself
            // (`Arc::clone`): the module declaring that wrapper.
            let mut wrapper_answers: Option<&'static str> = None;
            if resolution.is_none() {
                if let Some(index) = &go_index {
                    match self.go_call(ext, index, call) {
                        GoCall::Concrete {
                            file,
                            symbol,
                            receiver_type,
                        } => {
                            resolution = Some(Arc::new(Resolution::ReceiverType {
                                target_symbol: symbol,
                                target_file: file,
                                receiver_type,
                            }));
                        }
                        GoCall::External(module) => {
                            resolution = Some(Arc::new(Resolution::Unresolved {
                                        reason: format!(
                                            "the receiver's type is declared in {module}, outside the index"
                                        ),
                                    }));
                            go_class = Some(UnresolvedClass::External { module });
                        }
                        GoCall::Absent { receiver_type } => {
                            resolution = Some(Arc::new(Resolution::Unresolved {
                                        reason: format!(
                                            "the receiver is a {receiver_type}, which declares no member {:?}",
                                            call.callee_name
                                        ),
                                    }));
                            go_class = Some(UnresolvedClass::UnresolvedMember);
                        }
                        GoCall::Interface {
                            iface,
                            iface_file,
                            iface_symbol,
                            targets,
                        } => {
                            resolution = Some(self.dispatch_through_interface(
                                ext,
                                call,
                                &mut edges,
                                iface.name(),
                                (iface_file, iface_symbol),
                                targets.unwrap_or_default(),
                            ));
                        }
                        GoCall::Pass => {}
                    }
                }
            }

            // 0b. A Rust receiver held through `Arc`/`Rc`/`Box` whose wrapper
            // answers the method itself: `rt.clone()` on an `Arc<T>` is
            // `Arc::clone`, and `T::clone` does not run. Every receiver
            // rung below sees through the wrapper (correctly, for every
            // other method), so this stops the ladder before them.
            if family == LangFamily::Rust && resolution.is_none() {
                if let Some(recv) = call.receiver_expr.as_deref() {
                    let binding = ext
                        .local_binding_at(call.span.start_byte, Self::path_root(recv))
                        .or_else(|| ext.local_binding_at(call.span.start_byte, recv));
                    if let Some((wrapper, module)) = self
                        .rust_held_by(
                            &ext.file_path,
                            call.caller_symbol.as_deref(),
                            recv,
                            binding,
                            0,
                        )
                        .and_then(|held_by| {
                            devmap_extract::deref::rust_wrapper_answers(&held_by, &call.callee_name)
                        })
                    {
                        resolution = Some(Arc::new(Resolution::Unresolved {
                                    reason: format!(
                                        "the receiver is held through {module}::{wrapper}, whose own {:?} answers this call",
                                        call.callee_name
                                    ),
                                }));
                        wrapper_answers = Some(module);
                    }
                }
            }

            // 1. Receiver-based resolution (SameFile / Constructor tracking N6)
            //
            // Not after rung 0: a receiver the Go evaluator typed — as an
            // external type, or an indexed one with no such member — has
            // its answer, and a bare-name rung overwriting it is the
            // false edge rung 0 exists to prevent.
            if let Some(recv) = call.receiver_expr.as_ref().filter(|_| resolution.is_none()) {
                // Prefer the binding scoped to the calling symbol; fall back
                // to the file-wide map only when it is unambiguous. Poisoned
                // keys are absent from both maps, so a collision falls
                // through the ladder instead of resolving to a guess (SC9).
                // `admits` gates this rung as well as the global one.
                // `type_methods` is keyed by `(family, type, method)`,
                // so two languages sharing `Generic` could dispatch a
                // method onto each other's type at DETERMINISTIC
                // confidence — a worse version of the same defect the
                // global rung had.
                //
                // For `w.Priority.valid()` the site binding is on `w`
                // (the root), not on the full receiver path.
                let root = Self::path_root(recv);
                let site_binding = ext
                    .local_binding_at(call.span.start_byte, root)
                    .or_else(|| ext.local_binding_at(call.span.start_byte, recv))
                    .or_else(|| {
                        let (root, field) = Self::one_hop_field(recv)?;
                        (family == LangFamily::Python)
                            .then(|| {
                                pytypes::python_field_root_binding(
                                    ext,
                                    &py_field_reads,
                                    call,
                                    root,
                                    field,
                                )
                            })
                            .flatten()
                    });
                // `f(x).m()`: the receiver is the call's result, typed by
                // `f`'s written return type — never by a value named
                // `f`, which the extracted receiver text cannot tell
                // from the call's result.
                let call_result = py_calls_at.get(&call.span.start_byte).and_then(|inner| {
                    self.python_call_result_type(
                        &ext.file_path,
                        call.caller_symbol.as_deref(),
                        call,
                        recv,
                        inner,
                    )
                });
                if let Some((file, symbol)) = (family == LangFamily::Swift)
                    .then(|| {
                        self.swift_array_extension_method(
                            &ext.file_path,
                            recv,
                            site_binding,
                            &call.callee_name,
                        )
                    })
                    .flatten()
                {
                    resolution = Some(Arc::new(Resolution::ReceiverType {
                        receiver_type: self
                            .declaring_type_of(&file, &symbol)
                            .unwrap_or("Array")
                            .to_string(),
                        target_symbol: symbol,
                        target_file: file,
                    }));
                }
                // A type name two files declare says which only with its file.
                let ts_member = if family == LangFamily::JsTs {
                    self.ts_chain_member(
                        &ext.file_path,
                        call.caller_symbol.as_deref(),
                        recv,
                        site_binding,
                        &call.callee_name,
                        false,
                    )
                } else {
                    TsChainMember::NotDecided
                };
                if let TsChainMember::Found { file, symbol } = &ts_member {
                    resolution = Some(Arc::new(Resolution::ReceiverType {
                        receiver_type: self
                            .declaring_type_of(file, symbol)
                            .unwrap_or(recv)
                            .to_string(),
                        target_symbol: symbol.clone(),
                        target_file: file.clone(),
                    }));
                }
                let receiver_chain = call.receiver_chain.as_ref();
                let is_type_qualifier_chain = receiver_chain.is_some_and(|chain| {
                    chain.kind == devmap_extract::model::ReceiverChainKind::TypeQualifier
                });
                let is_go_import = go_index
                    .as_ref()
                    .is_some_and(|index| self.go_receiver_is_import(&ext.file_path, index, call));
                if let Some(class_type) = if is_type_qualifier_chain
                    || is_go_import
                    || ts_member != TsChainMember::NotDecided
                    || resolution.is_some()
                {
                    None
                } else if let Some(chain) = receiver_chain {
                    self.resolve_structured_receiver_chain(
                        &ext.file_path,
                        call.caller_symbol.as_deref(),
                        chain,
                        site_binding,
                    )
                } else {
                    match call_result {
                        Some(result_type) => result_type,
                        None => self.receiver_type_for(
                            &ext.file_path,
                            call.caller_symbol.as_deref(),
                            recv,
                            site_binding,
                        ),
                    }
                }
                .filter(|_| family.admits(family))
                .and_then(|ty| {
                    self.rust_generic_receiver_type(
                        &ext.file_path,
                        family,
                        call.caller_symbol.as_deref(),
                        ty,
                    )
                }) {
                    // Python names its class: the file's own `class`
                    // statement, else the import that bound it. A flat
                    // `type_methods` hit in another file's namesake is
                    // not that class, and an alias is not its key.
                    let python_class = (family == LangFamily::Python)
                        .then(|| {
                            self.python_method_on(
                                &ext.file_path,
                                read_scope(call.caller_symbol.as_deref(), &call.span).as_deref(),
                                &class_type,
                                &call.callee_name,
                            )
                        })
                        .and_then(Result::ok);
                    let mut class_is_known = python_class.is_some();
                    if let Some(Some(found)) = python_class {
                        resolution = Some(Arc::new(Resolution::ReceiverType {
                            target_symbol: found.symbol,
                            target_file: found.file,
                            receiver_type: found.declaring_type,
                        }));
                    }
                    if family == LangFamily::Php && resolution.is_none() {
                        match self.resolve_php_method_on_type(
                            ext,
                            call.span.start_byte,
                            &class_type,
                            &call.callee_name,
                        ) {
                            php_namespace::PhpVerdict::Bind(found) => {
                                resolution = Some(Arc::new(found));
                                class_is_known = true;
                            }
                            php_namespace::PhpVerdict::Ambiguous { reason } => {
                                resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                                php_class = Some(UnresolvedClass::Unresolved);
                                class_is_known = true;
                            }
                            php_namespace::PhpVerdict::PassThrough => {}
                        }
                    }
                    let key = (family, class_type.clone(), call.callee_name.clone());
                    let own = self
                        .receiver_method_through_deref(
                            ext,
                            family,
                            call.caller_symbol.as_deref(),
                            recv,
                            site_binding,
                            &class_type,
                            &call.callee_name,
                            call.span.start_byte,
                        )
                        .filter(|_| !class_is_known);
                    // Swift: a method the type does not write is the one
                    // a protocol extension or base class supplies.
                    // Rust: a method the impl does not write is the
                    // default body of a trait the type implements.
                    let inherited = (own.is_none()
                        && matches!(
                            family,
                            LangFamily::Swift | LangFamily::Rust | LangFamily::JsTs
                        )
                        && !self.type_methods.contains_key(&key))
                    .then(|| {
                        self.inherited_method(family, &class_type, &call.callee_name)
                            .map(|(file, symbol, _)| (file, symbol))
                    })
                    .flatten()
                    .filter(|(file, _)| {
                        family != LangFamily::Rust
                            || !self.rust_refuses_a_namesakes_member(
                                ext,
                                call.caller_symbol.as_deref(),
                                recv,
                                site_binding,
                                &class_type,
                                file,
                                call.span.start_byte,
                            )
                    });
                    // Failing that, the one a Rust blanket impl
                    // supplies — see `rust_blanket_method` for its tier.
                    let blanket = (family == LangFamily::Rust
                        && own.is_none()
                        && inherited.is_none()
                        && !self.type_methods.contains_key(&key))
                    .then(|| {
                        self.rust_blanket_method(
                            &ext.file_path,
                            Some(call.span.start_byte),
                            call.caller_symbol.as_deref(),
                            &call.callee_name,
                        )
                    })
                    .flatten();
                    // The type is known and declares nothing by that
                    // name: a miss about the member, not the receiver.
                    let receiver_mod_qualifier = (family == LangFamily::Rust && recv == root)
                        .then(|| {
                            let enclosing = call.caller_symbol.as_deref().unwrap_or(&ext.file_path);
                            self.declared_receiver_slot(
                                &ext.file_path,
                                enclosing,
                                root,
                                site_binding,
                                "@mod",
                            )
                        })
                        .flatten();
                    if family == LangFamily::Rust
                        && own.is_none()
                        && inherited.is_none()
                        && blanket.is_none()
                        && !self.type_methods.contains_key(&key)
                        && self.declares_type(family, &class_type)
                        && !self.rust_type_is_external_in_caller(
                            &ext.file_path,
                            &class_type,
                            receiver_mod_qualifier,
                        )
                    {
                        if matches!(call.callee_name.as_str(), "clone" | "clone_from") {
                            rust_derived_clone = true;
                            resolution = Some(Arc::new(Resolution::Unresolved {
                                reason: format!(
                                    "the receiver is a {class_type}, whose Clone::{} has no explicit indexed impl",
                                    call.callee_name
                                ),
                            }));
                        } else {
                            rust_member_miss = true;
                        }
                    }
                    if let Some((target_f, target_symbol)) = blanket {
                        resolution = Some(Arc::new(Resolution::UniqueGlobal {
                            target_symbol: target_symbol.clone(),
                            target_file: target_f.clone(),
                            family,
                        }));
                    }
                    if let Some(((target_f, target_symbol), receiver_type)) = own
                        .map(|(target, receiver_type)| (target.clone(), receiver_type))
                        .or_else(|| {
                            inherited.map(|(file, symbol)| ((file, symbol), class_type.clone()))
                        })
                    {
                        resolution = Some(
                            match family {
                                // A receiver typed by a protocol (Swift), a
                                // trait (Rust: `dyn T`, `impl T`, a `T`
                                // bound) or an interface (TypeScript) is a
                                // call through it: see `protocol_dispatch`.
                                // A class of the same name stays
                                // `ReceiverType`, because `protocol_dispatch`
                                // returns `None` unless every indexed hit is
                                // an interface or a trait.
                                // A Swift receiver typed by a call chain
                                // (`a.padding().badge()`) is a protocol named
                                // by one return type's text. Conformers are
                                // joined to a protocol by its bare name, so
                                // fanning out from that text would reach a
                                // namesake protocol's conformer (SwiftUI's
                                // `View`): the chain gets the direct edge only.
                                LangFamily::Swift
                                | LangFamily::Rust
                                | LangFamily::JsTs
                                | LangFamily::Java
                                | LangFamily::CSharp
                                | LangFamily::CStyle
                                | LangFamily::Php => (!(family == LangFamily::Swift
                                    && Self::swift_call_chain_split(recv).is_some()))
                                .then(|| {
                                    self.protocol_dispatch(
                                        family,
                                        &ext.file_path,
                                        &class_type,
                                        &call.callee_name,
                                    )
                                })
                                .flatten()
                                .map(|(direct, targets)| {
                                    self.dispatch_through_interface(
                                        ext,
                                        call,
                                        &mut edges,
                                        &class_type,
                                        direct,
                                        targets,
                                    )
                                }),
                                LangFamily::Ruby => self
                                    .ruby_mixin_dispatch(
                                        &ext.file_path,
                                        &class_type,
                                        &call.callee_name,
                                    )
                                    .map(|(direct, targets)| {
                                        self.dispatch_through_interface(
                                            ext,
                                            call,
                                            &mut edges,
                                            &class_type,
                                            direct,
                                            targets,
                                        )
                                    }),
                                // A Kotlin receiver typed by an interface, an
                                // abstract or an open class may run any indexed
                                // subtype's override: the declaration is a symbol
                                // and each override is a possible runtime target.
                                LangFamily::Kotlin => {
                                    let overriders = self.overriding_methods(
                                        family,
                                        &class_type,
                                        &call.callee_name,
                                        &ext.file_path,
                                    );
                                    (!overriders.is_empty()).then(|| {
                                        self.dispatch_through_interface(
                                            ext,
                                            call,
                                            &mut edges,
                                            &class_type,
                                            (target_f.clone(), target_symbol.clone()),
                                            overriders,
                                        )
                                    })
                                }
                                _ => None,
                            }
                            .unwrap_or_else(|| {
                                Arc::new(Resolution::ReceiverType {
                                    target_symbol: target_symbol.clone(),
                                    target_file: target_f.clone(),
                                    receiver_type: receiver_type.clone(),
                                })
                            }),
                        );
                    }
                    // The method is not on this type, on a supertype, or
                    // (Rust) on a type it derefs to. A later bare-name
                    // rung would bind a namesake the type does not have.
                    // Go has its own answer (`GoCall::Absent`), including
                    // embeddings the flat tables do not see.
                    if resolution.is_none()
                        && family != LangFamily::Go
                        && (family != LangFamily::Python || class_is_known)
                        && self.indexed_type_lacks_member(
                            family,
                            &ext.file_path,
                            &class_type,
                            receiver_mod_qualifier,
                            &call.callee_name,
                        )
                    {
                        resolution = Some(Arc::new(Resolution::Unresolved {
                            reason: format!(
                                "the receiver is a {class_type}, which declares no member {:?}",
                                call.callee_name
                            ),
                        }));
                        typed_member_absent = true;
                    }
                }
            }

            // 1a. A Rust path through a generic parameter: `T::create()`
            // inside `fn f<T: Factory>()` names `Factory::create`, the
            // one declaration the bound states. Which impl runs is the
            // caller's choice of `T`, so each one is a dispatch candidate.
            if resolution.is_none() && family == LangFamily::Rust {
                if let Some(bound) = call
                    .receiver_expr
                    .as_deref()
                    .filter(|recv| Self::is_plain_ident(recv))
                    .and_then(|recv| {
                        self.rust_generic_receiver_type(
                            &ext.file_path,
                            family,
                            call.caller_symbol.as_deref(),
                            recv.to_string(),
                        )
                        .filter(|bound| bound != recv)
                    })
                {
                    if let Some((direct, targets)) =
                        self.protocol_dispatch(family, &ext.file_path, &bound, &call.callee_name)
                    {
                        resolution = Some(self.dispatch_through_interface(
                            ext, call, &mut edges, &bound, direct, targets,
                        ));
                    }
                }
            }

            // 1a. A Rust literal receiver: `"abc".ext()`, `5u8.double()`.
            // The literal states its type, so the method is the one an
            // extension trait implements for that primitive — and only
            // when exactly one declaration answers across every type the
            // literal can be.
            if resolution.is_none() && family == LangFamily::Rust {
                if let Some(recv) = call.receiver_expr.as_deref() {
                    let mut answers: Vec<(&(String, String), &str)> = Vec::new();
                    for candidate in Self::rust_literal_types(recv) {
                        let key = (family, candidate.to_string(), call.callee_name.clone());
                        for hit in self.type_methods.get(&key).into_iter().flatten() {
                            answers.push((hit, candidate));
                        }
                    }
                    answers.sort();
                    answers.dedup_by(|a, b| a.0 == b.0);
                    if let [((target_f, target_symbol), receiver_type)] = answers.as_slice() {
                        resolution = Some(Arc::new(Resolution::ReceiverType {
                            target_symbol: target_symbol.clone(),
                            target_file: target_f.clone(),
                            receiver_type: receiver_type.to_string(),
                        }));
                    } else if answers.is_empty() && !Self::rust_literal_types(recv).is_empty() {
                        // No impl for the primitive itself: a blanket
                        // impl (`impl<T: Display> Describe for T`) is
                        // the one that can supply it.
                        if let Some((target_f, target_symbol)) = self.rust_blanket_method(
                            &ext.file_path,
                            Some(call.span.start_byte),
                            call.caller_symbol.as_deref(),
                            &call.callee_name,
                        ) {
                            resolution = Some(Arc::new(Resolution::UniqueGlobal {
                                target_symbol: target_symbol.clone(),
                                target_file: target_f.clone(),
                                family,
                            }));
                        }
                    }
                }
            }

            // Whether the receiver is the enclosing object itself.
            // Several rungs below turn on it, and it was previously
            // recomputed at each of them.
            let implicit_receiver = call.receiver_expr.as_deref().is_some_and(|receiver| {
                Self::receiver_is_self(receiver) && !Self::rust_module_self_path(receiver)
            });

            // `self::helper()` names this module's free function, including
            // when `helper` is also a method of the enclosing type. The
            // value-self rung below would bind that method at
            // deterministic confidence. A miss stays unresolved: the
            // path does not fall through to the method.
            if resolution.is_none()
                && family == LangFamily::Rust
                && call
                    .receiver_expr
                    .as_deref()
                    .is_some_and(Self::rust_module_self_path)
            {
                if let Some(target_symbol) =
                    self.rust_file_level_function(&ext.file_path, &call.callee_name)
                {
                    if let super::rust_site_scope::RustVisResult::Hidden { reason } = self
                        .rust_item_visible_at(
                            family,
                            &ext.file_path,
                            Site::of(call.span.start_byte),
                            &ext.file_path,
                            &target_symbol,
                        )
                    {
                        resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                    } else {
                        resolution = Some(Arc::new(Resolution::SameFile {
                            target_symbol,
                            target_file: ext.file_path.clone(),
                        }));
                    }
                } else if let Some(found) = self.rust_qualified_call(
                    &ext.file_path,
                    "self",
                    &call.callee_name,
                    true,
                    Site::of(call.span.start_byte),
                    false,
                ) {
                    resolution = Some(Arc::new(found));
                } else {
                    resolution = Some(Arc::new(Resolution::Unresolved {
                        reason:
                            "self:: names a free item of this module, and this module declares none"
                                .to_string(),
                    }));
                }
            }

            // 1b. X42. An implicit receiver dispatches on the type the
            // call is written inside, and on that type's supertypes.
            //
            // Runs after rung 1 on purpose: a scope that writes
            // `self = Other()` has stated what `self` is, and written
            // evidence in this very scope outranks the enclosing type's
            // default. It runs *before* the import rungs for the
            // opposite reason — `self.run()` cannot mean an imported
            // free function, in any language here, so an import binding
            // of that bare name is not evidence about this call.
            if resolution.is_none() && implicit_receiver {
                if let Some(caller) = call.caller_symbol.as_deref() {
                    match self.implicit_receiver_target(
                        &ext.file_path,
                        family,
                        caller,
                        &call.callee_name,
                        call.span.start_byte,
                    ) {
                        Some(ImplicitReceiverAnswer::Unique {
                            target_file,
                            target_symbol,
                            receiver_type,
                        }) => {
                            resolution = Some(Arc::new(Resolution::ReceiverType {
                                target_symbol,
                                target_file,
                                receiver_type,
                            }));
                        }
                        Some(ImplicitReceiverAnswer::VirtualOverride) => {
                            // Inside a protocol extension `self` is any
                            // conformer: `greet()` written in `extension
                            // Greeter` is a call through the protocol.
                            // A Rust trait's default body is the same:
                            // `self.hook()` there is any implementor's.
                            let through_protocol =
                                matches!(family, LangFamily::Swift | LangFamily::Rust)
                                    .then(|| self.self_type_at(&ext.file_path, family, caller))
                                    .flatten()
                                    .and_then(|own| {
                                        self.protocol_dispatch(
                                            family,
                                            &ext.file_path,
                                            &own,
                                            &call.callee_name,
                                        )
                                        .map(|found| (own, found))
                                    });
                            resolution = Some(match through_protocol {
                                        Some((own, (direct, targets))) => self
                                            .dispatch_through_interface(
                                                ext, call, &mut edges, &own, direct, targets,
                                            ),
                                        None => Arc::new(Resolution::Unresolved {
                                            reason: "implicit receiver method is overridden by an indexed subtype".to_string(),
                                        }),
                                    });
                        }
                        Some(ImplicitReceiverAnswer::HeritageCap(reason)) => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                        }
                        None => {}
                    }
                }
            }

            // 1c. `super.m()` names the nearest supertype that declares
            // `m` — static dispatch, so an override in a subtype is not a
            // candidate. Kotlin uses `super_method_target`; Java uses its
            // package-aware `jvm_heritage` route (`java_super_call_resolution`),
            // leaving abstentions to the fail-closed super guard below.
            if resolution.is_none()
                && family == LangFamily::Kotlin
                && call.receiver_expr.as_deref() == Some("super")
            {
                if let Some(caller) = call.caller_symbol.as_deref() {
                    if let Some((target_file, target_symbol, receiver_type)) =
                        self.super_method_target(&ext.file_path, family, caller, &call.callee_name)
                    {
                        resolution = Some(Arc::new(Resolution::ReceiverType {
                            target_symbol,
                            target_file,
                            receiver_type,
                        }));
                    }
                }
            }
            if resolution.is_none()
                && ext.language == "java"
                && call.receiver_expr.as_deref() == Some("super")
            {
                if let Some(found) = self.java_super_call_resolution(ext, call) {
                    resolution = Some(Arc::new(found));
                }
            }

            // 2a. Import-scoped named binding (G6 — no silent global widen)
            //
            // Refused for an implicit receiver. This rung reads
            // `import_bindings` by the **bare callee name** and never
            // looked at the receiver, so `self.run()` in a file carrying
            // `from helpers import run` bound to `helpers.run` at
            // DETERMINISTIC — a confident edge to a function the code
            // demonstrably does not call, and one that also hands the
            // real method one fewer caller than it has.
            if resolution.is_none()
                && call.receiver_expr.is_none()
                && ext.language != "java"
                && !self.rust_import_rung_declines(
                    family,
                    &ext.file_path,
                    &call.callee_name,
                    Site::of(call.span.start_byte),
                )
            {
                if let Some((target_f, target_sym)) = self.import_binding_for_site(
                    family,
                    &ext.file_path,
                    read_scope(call.caller_symbol.as_deref(), &call.span).as_deref(),
                    &call.callee_name,
                    Site::of(call.span.start_byte),
                ) {
                    // A whole-module handle called as a function is the
                    // module's own value, which is what its default
                    // export names: `const run = require('./util');
                    // run()` against `module.exports = main`. A
                    // namespace object is not callable, so the call can
                    // only mean that value.
                    let target_sym = if target_sym == "*" && family == LangFamily::JsTs {
                        self.default_exports.get(target_f).unwrap_or(target_sym)
                    } else {
                        target_sym
                    };
                    if let Some((resolved_file, resolved_sym)) = self
                        .lookup_in_package(target_f, target_sym)
                        .filter(|(resolved_file, resolved_sym)| {
                            family != LangFamily::CStyle
                                || self.candidate_is_visible_from(
                                    family,
                                    &ext.file_path,
                                    resolved_file,
                                    resolved_sym,
                                )
                        })
                    {
                        resolution = Some(Arc::new(Resolution::ImportScoped {
                            target_symbol: resolved_sym,
                            target_file: resolved_file,
                            imported_from: call.callee_name.clone(),
                        }));
                    } else {
                        resolution = Some(Arc::new(Resolution::Unresolved {
                            reason: self
                                .abstention_reason(
                                    family,
                                    &ext.file_path,
                                    read_scope(call.caller_symbol.as_deref(), &call.span)
                                        .as_deref(),
                                    None,
                                    &call.callee_name,
                                    ext.imports.iter().any(|imp| {
                                        imp.imported_names.is_empty()
                                            && imp.alias.as_deref()
                                                == Some(call.callee_name.as_str())
                                    }),
                                )
                                .unwrap_or_else(|| {
                                    "the named import has no unambiguous declaration in its module"
                                        .to_string()
                                }),
                        }));
                    }
                }
            }

            // 2a'. Kotlin and Java name each other's members through an
            // imported or fully-qualified type: `LegacyMath.twice(2)` from
            // Kotlin, `com.fx.app.Registry.INSTANCE.register(..)` from
            // Java. The two languages sit in different families, so the
            // typed-receiver map cannot join them; the package headers
            // and the member's own declaration can.
            if resolution.is_none()
                && (family == LangFamily::Kotlin || ext.language == "java")
                && call.receiver_expr.as_deref() != Some("super")
            {
                let qualified_recv = call
                    .receiver_chain
                    .as_ref()
                    .filter(|chain| {
                        chain.kind == devmap_extract::model::ReceiverChainKind::TypeQualifier
                    })
                    .map(|chain| chain.segments.join("."));
                if let Some(recv) = qualified_recv.as_deref().or(call.receiver_expr.as_deref()) {
                    if let Some((target_file, target_symbol)) =
                        self.jvm_qualified_member(&ext.file_path, recv, &call.callee_name)
                    {
                        resolution = Some(Arc::new(Resolution::ImportScoped {
                            target_symbol,
                            target_file,
                            imported_from: recv.to_string(),
                        }));
                    }
                }
            }

            // 2a''. A member of a module-scope JS/TS const object built
            // by spread, `Object.assign`, an alias or a forwarding
            // property (`debugLogger.warn()` for `{ ...core }`), OR a
            // member of an object literal returned by a JS/TS factory
            // function (`interfaceStore.applyPreset()`, `counts.report()`):
            // resolved by JavaScript's last-write-wins order. A receiver
            // the call's scope rebinds shadows module-scope objects,
            // while a local initialized from a factory resolves through
            // its own initializer.
            if resolution.is_none() && family == LangFamily::JsTs {
                if let Some(recv) = call.receiver_expr.as_deref() {
                    let called = Self::called_receiver(recv);
                    let recv = called.unwrap_or(recv);
                    let first = recv.split('.').next().unwrap_or(recv);
                    let first_binding = ext.local_binding_at(call.span.start_byte, first);
                    let exact_binding = if first == recv {
                        first_binding
                    } else {
                        ext.local_binding_at(call.span.start_byte, recv)
                    };
                    let shadowed = first_binding.is_some()
                        || exact_binding.is_some()
                        || call.caller_symbol.as_deref().is_some_and(|scope| {
                            self.scope_declares_local(&ext.file_path, scope, first)
                        });
                    let chained_call = called.is_some()
                        || Self::is_chained_factory_receiver(ext, &call.span, recv);
                    let answer = if !shadowed {
                        let use_at = call.caller_symbol.is_none().then_some(call.span.start_byte);
                        match self.object_member_target(
                            &ext.file_path,
                            recv,
                            &call.callee_name,
                            use_at,
                        ) {
                            jsobjects::ObjectMember::Absent => {
                                match self.structural_member_target(
                                    &ext.file_path,
                                    call.caller_symbol.as_deref(),
                                    recv,
                                    None,
                                    None,
                                    chained_call,
                                    &call.callee_name,
                                    false,
                                ) {
                                    jsobjects::ObjectMember::Absent => self.factory_member_target(
                                        &ext.file_path,
                                        call.caller_symbol.as_deref(),
                                        recv,
                                        None,
                                        chained_call,
                                        &call.callee_name,
                                    ),
                                    decided => decided,
                                }
                            }
                            decided => decided,
                        }
                    } else if exact_binding.is_some() {
                        match self.structural_member_target(
                            &ext.file_path,
                            call.caller_symbol.as_deref(),
                            recv,
                            first_binding,
                            exact_binding,
                            false,
                            &call.callee_name,
                            false,
                        ) {
                            jsobjects::ObjectMember::Absent => self.factory_member_target(
                                &ext.file_path,
                                call.caller_symbol.as_deref(),
                                recv,
                                exact_binding,
                                false,
                                &call.callee_name,
                            ),
                            decided => decided,
                        }
                    } else if first_binding.is_some() {
                        self.structural_member_target(
                            &ext.file_path,
                            call.caller_symbol.as_deref(),
                            recv,
                            first_binding,
                            None,
                            false,
                            &call.callee_name,
                            false,
                        )
                    } else {
                        jsobjects::ObjectMember::Absent
                    };
                    match answer {
                        jsobjects::ObjectMember::Bound(target_file, target_symbol) => {
                            resolution = Some(Arc::new(if target_file == ext.file_path {
                                Resolution::SameFile {
                                    target_symbol,
                                    target_file,
                                }
                            } else {
                                Resolution::ImportScoped {
                                    target_symbol,
                                    target_file,
                                    imported_from: recv.to_string(),
                                }
                            }));
                        }
                        // The object is known and some step that
                        // may define this member is not readable:
                        // a later rung would answer with a
                        // namesake the object does not have.
                        jsobjects::ObjectMember::Abstain => {
                            resolution = Some(Arc::new(Resolution::Unresolved {
                                        reason: format!(
                                            "the receiver is an object whose member {:?} is written by a step that cannot be read",
                                            call.callee_name
                                        ),
                                    }));
                        }
                        jsobjects::ObjectMember::Absent => {}
                    }
                }
            }

            // 2b. Import-scoped module.method (G6 — no silent global widen)
            if resolution.is_none() {
                let (recv, method) = if let Some(r) = &call.receiver_expr {
                    (r.clone(), call.callee_name.clone())
                } else if let Some((r, m)) = call.callee_name.rsplit_once('.') {
                    (r.to_string(), m.to_string())
                } else {
                    (String::new(), String::new())
                };
                if !recv.is_empty()
                    && !method.is_empty()
                    && ext.local_binding_at(call.span.start_byte, &recv).is_none()
                    && !self.rust_import_rung_declines(
                        family,
                        &ext.file_path,
                        &recv,
                        Site::of(call.span.start_byte),
                    )
                {
                    {
                        let recv_scope = read_scope(call.caller_symbol.as_deref(), &call.span);
                        if let Some((target_f, imported)) = self.import_binding_for_site(
                            family,
                            &ext.file_path,
                            recv_scope.as_deref(),
                            &recv,
                            Site::of(call.span.start_byte),
                        ) {
                            // A module member: a member of a module
                            // handle, of an imported type, or of an
                            // object literal that spells it — never
                            // an arbitrary value's method that shares
                            // a name with a free function beside it.
                            if self.module_member_admitted(&ext.file_path, &recv, &method) {
                                // Go: the imported package declares the
                                // name once per build variant. Asked
                                // first, because `lookup_in_package`
                                // abstains on the pair, or binds the one
                                // that happens to sit in `target_f`.
                                if family == LangFamily::Go {
                                    resolution = self.go_build_variants(
                                        &Self::parent_dir(target_f),
                                        self.go_package_by_file.get(target_f),
                                        &method,
                                        false,
                                    );
                                }
                                // A module handle's member may be one the module
                                // only re-exports; a type's may not (an enum's
                                // variant `Query` is not the `Query` struct a
                                // re-export beside the enum happens to publish).
                                // The import names the type, wherever the path
                                // to it ran through.
                                // Go keeps the declared-here lookup it had (the
                                // variant set above, then its own package
                                // siblings): a Go package has no re-exports, so
                                // the chain fallback has nothing to add and a
                                // chain entry must never outrank a sibling file.
                                //
                                // Rust takes the split: `pub use` publishes module
                                // members as a JS barrel does. A Rust module-handle
                                // member (`m::run()` after `use crate::m;`) now
                                // reaches `lookup_module_member`: `lookup_in_package`
                                // first (a declaration in `m` wins), then, on a miss,
                                // the re-export chain `m` states for the name
                                // (`reexport_chains`, which follows an explicit
                                // `pub use a::run;` and a `pub use a::*;` the corpus
                                // expansion resolved to one terminal; an ambiguous
                                // glob yields no chain). Residual risk: an explicit
                                // `pub use` whose terminal is a namesake of the item
                                // the caller's own `use` tree denotes (`m` re-exports
                                // `a::run` while the caller meant `b::run`). Watched
                                // by the corpus-diff bucket "Rust ImportScoped
                                // module-handle Calls edges new vs dbd0193a".
                                let member = resolution
                                    .is_none()
                                    .then(|| {
                                        if family == LangFamily::Go
                                            || self.imports_a_type(&ext.file_path, &recv)
                                            || self.declares_type_at(None, imported)
                                        {
                                            self.lookup_in_package(target_f, &method)
                                        } else {
                                            self.lookup_module_member_from(
                                                family,
                                                &ext.file_path,
                                                super::rust_site_scope::Site::of(
                                                    call.span.start_byte,
                                                ),
                                                target_f,
                                                &method,
                                            )
                                        }
                                    })
                                    .flatten()
                                    .filter(|(resolved_file, resolved_sym)| {
                                        family != LangFamily::CStyle
                                            || self.candidate_is_visible_from(
                                                family,
                                                &ext.file_path,
                                                resolved_file,
                                                resolved_sym,
                                            )
                                    });
                                if let Some((resolved_file, resolved_sym)) = member {
                                    resolution = Some(Arc::new(Resolution::ImportScoped {
                                        target_symbol: resolved_sym,
                                        target_file: resolved_file,
                                        imported_from: recv.clone(),
                                    }));
                                }
                            }
                            if resolution.is_none()
                                && self.is_value_import(&ext.file_path, &recv)
                                && !self.imports_a_type(&ext.file_path, &recv)
                                && !self.imported_declaration_owns(
                                    family,
                                    &ext.file_path,
                                    &recv,
                                    &method,
                                )
                            {
                                // Stop here. The import is this file's
                                // evidence about `recv`, so a later
                                // rung matching a same-spelled type
                                // elsewhere would be a coincidence
                                // outranking it (R-2).
                                resolution = Some(Arc::new(Resolution::Unresolved {
                                    reason:
                                        "the receiver is an imported value whose type is not known"
                                            .to_string(),
                                }));
                            }
                        }
                        if resolution.is_none() && family == LangFamily::JsTs && recv.contains('.')
                        {
                            let root = Self::path_root(&recv);
                            if ext.local_binding_at(call.span.start_byte, root).is_none() {
                                if let Some((resolved_file, resolved_sym)) = self
                                    .ts_export_graph_resolve_receiver_member(
                                        &ext.file_path,
                                        recv_scope.as_deref(),
                                        &recv,
                                        &method,
                                    )
                                {
                                    resolution = Some(Arc::new(Resolution::ImportScoped {
                                        target_symbol: resolved_sym,
                                        target_file: resolved_file,
                                        imported_from: recv.clone(),
                                    }));
                                }
                            }
                        }
                    }
                }
            }

            // 2b'. A Python module handle loaded by file path —
            // `module = module_from_spec(spec)`. Scoped: the handle
            // is read through the use site's own binding, so a
            // same-named local in another function never matches.
            if resolution.is_none() {
                if let Some(recv) = call.receiver_expr.as_deref() {
                    if let Some(target_f) = self.path_module_for(ext, call.span.start_byte, recv) {
                        if let Some((resolved_file, resolved_sym)) =
                            self.lookup_in_package(target_f, &call.callee_name)
                        {
                            resolution = Some(Arc::new(Resolution::ImportScoped {
                                target_symbol: resolved_sym,
                                target_file: resolved_file,
                                imported_from: recv.to_string(),
                            }));
                        }
                    }
                }
            }

            // 2b''. A Python dotted module path: `import a.b.c` then
            // `a.b.c.f()`. The flat import table files the module under
            // its leaf, so the whole path is no key there; the import
            // statement and the module resolution are the evidence, and
            // a root the call's own scope rebinds is not the package.
            if resolution.is_none()
                && family == LangFamily::Python
                && ext
                    .local_binding_at(
                        call.span.start_byte,
                        call.receiver_expr
                            .as_deref()
                            .and_then(|r| r.split('.').next())
                            .unwrap_or_default(),
                    )
                    .is_none()
            {
                if let Some(recv) = call.receiver_expr.as_deref().filter(|r| r.contains('.')) {
                    let scope = read_scope(call.caller_symbol.as_deref(), &call.span);
                    if let Some((resolved_file, resolved_sym)) = self.python_module_path_member(
                        ext,
                        py_call_scopes.as_ref(),
                        scope.as_deref(),
                        recv,
                        &call.callee_name,
                    ) {
                        resolution = Some(Arc::new(Resolution::ImportScoped {
                            target_symbol: resolved_sym,
                            target_file: resolved_file,
                            imported_from: recv.to_string(),
                        }));
                    }
                }
            }

            // 2b'''. C++ `using` declarations/directives and enclosing-namespace
            // lookup (M2 + M3, `cpp_using.rs`). Runs before `SameFile` so
            // block-scoped `using ext::f;` shadows an outer same-file global `f`
            // (C7) and enclosing namespace `n::f` hides global `f` (C5), while
            // class members still hide outer `using` (C8). Returns `Unmodelled`
            // when no `using`/namespace evidence applies so ADL (`C9`) and
            // transitive includes (`C11`) keep the existing global ladder.
            if resolution.is_none()
                && family == LangFamily::CStyle
                && call.receiver_expr.is_none()
                && cpp_using::is_cpp_extraction(ext)
            {
                match self.resolve_cpp_bare_call(ext, call) {
                    cpp_using::CppBareVerdict::Bind(found) => {
                        resolution = Some(Arc::new(found));
                    }
                    cpp_using::CppBareVerdict::External { module, reason } => {
                        resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                        cpp_class = Some(UnresolvedClass::External { module });
                    }
                    cpp_using::CppBareVerdict::Ambiguous { class, reason } => {
                        resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                        cpp_class = Some(class);
                    }
                    cpp_using::CppBareVerdict::PreM2Unmodelled { reason } => {
                        resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                        cpp_class = Some(self.bare_name_miss(&ext.file_path, &call.callee_name));
                    }
                    cpp_using::CppBareVerdict::Unmodelled => {}
                }
            }

            // 2c. Same-file symbol resolution.
            //
            // Runs *after* the import rungs and only for a call this file
            // could actually be the target of. A call with a receiver names
            // something that receiver owns, so matching the bare callee
            // against this file's own symbols is a guess — and a wrong one
            // wherever a module handle shares a name with a local
            // declaration. `ast_lsp_handlers.reset_caches()` inside a file
            // that itself declares `reset_caches` resolved to *itself*,
            // fabricating a self-call edge and leaving the real target with
            // no caller and a confident dead-code finding. The same shape
            // put `a.cfg.capabilityFor(model)` on `Adapter.capabilityFor`
            // and reported `Config.capabilityFor` dead at 0.9.
            //
            // A self-reference is the exception, because there the receiver
            // *is* this scope: `self.helper()` and `this.helper()` name a
            // sibling declaration, which is exactly what this rung finds.
            //
            // A *bare* callee is additionally restricted to what is in
            // scope at file level. `file_symbols` lists every symbol the
            // file declares, instance methods included, so matching a
            // bare name against it bound `def invoke(): run()` to
            // `class C: def run(self)` — code that raises `NameError` —
            // at DETERMINISTIC. `C.run` gained a caller that does not
            // exist and was thereby shielded from the dead-code pass.
            // The existing duplicate-method guard could not catch it:
            // with one class the name occurs once, so the count test
            // passes. A `self.`/`this.` receiver keeps reaching methods,
            // because there the receiver *is* the declaring type.
            if resolution.is_none()
                && call
                    .receiver_expr
                    .as_deref()
                    .is_none_or(Self::receiver_is_self)
            {
                if call.receiver_expr.is_none() {
                    if ext.language != "java" {
                        if let Some(target_symbol) = self
                            .lexical_call_target(
                                &ext.file_path,
                                family,
                                &ext.language,
                                call.caller_symbol.as_deref(),
                                &call.callee_name,
                            )
                            .or_else(|| {
                                // Two declarations of the name in this file,
                                // in different modules: the scope walk names
                                // the one in scope at the call.
                                (family == LangFamily::Rust)
                                    .then(|| {
                                        self.rust_own_identity_at(
                                            &ext.file_path,
                                            &call.callee_name,
                                            Site::of(call.span.start_byte),
                                        )
                                    })
                                    .flatten()
                            })
                            .filter(|_| {
                                !self.rust_same_file_rung_declines(
                                    family,
                                    &ext.file_path,
                                    &call.callee_name,
                                    Site::of(call.span.start_byte),
                                )
                            })
                            .filter(|identity| {
                                !self.file_declares_as(&ext.file_path, identity, |kind| {
                                    Self::never_a_call_target(family, kind)
                                })
                            })
                        {
                            resolution = Some(Arc::new(Resolution::SameFile {
                                target_symbol,
                                target_file: ext.file_path.clone(),
                            }));
                        }
                    }
                } else if self.bare_name_is_in_scope(
                    &ext.file_path,
                    family,
                    call.caller_symbol.as_deref(),
                    &call.callee_name,
                ) && self.symbol_kind_in(&ext.file_path, &call.callee_name)
                    == Some(SymbolKind::Method)
                {
                    resolution = Some(Arc::new(Resolution::SameFile {
                        target_symbol: self.qualified_for(&ext.file_path, &call.callee_name),
                        target_file: ext.file_path.clone(),
                    }));
                } else if family == LangFamily::Rust
                    && self.symbol_kind_in(&ext.file_path, &call.callee_name)
                        == Some(SymbolKind::Function)
                    && !self.rust_self_is_a_value(
                        &ext.file_path,
                        call.caller_symbol.as_deref(),
                        call.receiver_expr.as_deref(),
                    )
                {
                    // A value `self.helper()` whose caller is not inside a
                    // type. An absorbed `super::helper()` and a written
                    // `self::helper()` are stored as `self::` and bound
                    // by the module-path rung above, including inside a
                    // method. This arm keeps the field spelling.
                    resolution = Some(Arc::new(Resolution::SameFile {
                        target_symbol: self.qualified_for(&ext.file_path, &call.callee_name),
                        target_file: ext.file_path.clone(),
                    }));
                }
            }

            // 2c'. Swift: a bare call that bound to a method of a protocol is
            // a call through it — `greet()` written in `extension Greeter`
            // runs whichever conformer `self` is.
            if family == LangFamily::Swift && call.receiver_expr.is_none() {
                // An overload calling its sibling cannot say whether the
                // protocol's own declaration is the target, so that one
                // edge is withheld — but the conformers it fans out to
                // are still reached, and are kept.
                let caller_identity = call.caller_symbol.as_deref().unwrap_or(&ext.file_path);
                let withhold_self = self.is_overload_self_call(
                    &ext.file_path,
                    caller_identity,
                    resolution.as_deref(),
                );
                let through_protocol = match resolution.as_deref() {
                    Some(Resolution::SameFile {
                        target_symbol,
                        target_file,
                    }) => self
                        .declaring_type_of(target_file, target_symbol)
                        .and_then(|own| {
                            self.protocol_dispatch(family, &ext.file_path, own, &call.callee_name)
                                .map(|found| (own.to_string(), found))
                        })
                        .filter(|(_, (_, targets))| !targets.is_empty()),
                    _ => None,
                };
                if let Some((own, (direct, mut targets))) = through_protocol {
                    if withhold_self {
                        targets.retain(|(file, symbol)| {
                            !(*file == ext.file_path && symbol == caller_identity)
                        });
                    }
                    if !(withhold_self && targets.is_empty()) {
                        // The dispatch pushes the direct edge into the
                        // vector it is given; the withheld self-edge goes
                        // to a scratch one instead.
                        let mut scratch = Vec::new();
                        let sink = if withhold_self {
                            &mut scratch
                        } else {
                            &mut edges
                        };
                        resolution = Some(
                            self.dispatch_through_interface(ext, call, sink, &own, direct, targets),
                        );
                    }
                }
            }

            // 2c''. C++ qualified call routing (`ns::f()`, `a::b::f()`,
            // `alias::f()`, `::f()`, `a::S::m()`). Runs before Rung 2d so
            // namespace-qualified calls and namespace aliases bind to their
            // exact namespace rather than falling through to bare type lookup.
            if resolution.is_none()
                && family == LangFamily::CStyle
                && cpp_using::is_cpp_extraction(ext)
            {
                if let Some(recv) = call.receiver_expr.as_deref() {
                    match self.resolve_cpp_qualified_call(ext, call, recv) {
                        cpp_using::CppQualifiedVerdict::Bind(found) => {
                            resolution = Some(Arc::new(found));
                        }
                        cpp_using::CppQualifiedVerdict::External { module, reason } => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            cpp_class = Some(UnresolvedClass::External { module });
                        }
                        cpp_using::CppQualifiedVerdict::Ambiguous { reason } => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            cpp_class = Some(UnresolvedClass::Unresolved);
                        }
                        cpp_using::CppQualifiedVerdict::Unresolved { reason } => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            cpp_class =
                                Some(self.bare_name_miss(&ext.file_path, &call.callee_name));
                        }
                        cpp_using::CppQualifiedVerdict::Unmatched => {}
                    }
                }
            }

            // 2c''-smartptr. C++ stdlib smart-pointer factories
            // (`std::make_unique<Service>(...)`, `std::make_shared<Service>(...)`):
            // emit a constructor `Calls -> Service` edge when the explicit
            // template type argument resolves unambiguously to an in-repo
            // nominal type and no in-repo function of that name bound.
            if family == LangFamily::CStyle
                && cpp_using::is_cpp_extraction(ext)
                && resolution
                    .as_deref()
                    .is_none_or(|r| matches!(r, Resolution::Unresolved { .. }))
            {
                if let Some(found) = self.resolve_cpp_stdlib_smart_ptr_ctor(ext, call) {
                    resolution = Some(Arc::new(found));
                    cpp_class = None;
                }
            }

            // 2c'''. C# `using static` / `using Alias = ...` / `using Ns;` /
            // enclosing-namespace lookup (`csharp_using.rs`, strictly
            // `LangFamily::CSharp`). Bare calls run after `SameFile` +
            // `ImplicitReceiver` (enclosing/inherited class members hide
            // `using static` in C#) and before `UniqueGlobal`; qualified calls
            // run before Rung 2d so aliases and namespace-qualified receivers
            // bind cleanly instead of falling through to bare type lookup.
            if resolution.is_none() && family == LangFamily::CSharp {
                let qualified_recv = call
                    .receiver_chain
                    .as_ref()
                    .filter(|chain| {
                        chain.kind == devmap_extract::model::ReceiverChainKind::TypeQualifier
                    })
                    .map(|chain| chain.segments.join("."));
                if let Some(recv) = qualified_recv.as_deref().or(call.receiver_expr.as_deref()) {
                    match self.resolve_csharp_qualified_call(ext, call, recv) {
                        csharp_using::CSharpQualifiedVerdict::Bind(found) => {
                            resolution = Some(Arc::new(found));
                        }
                        csharp_using::CSharpQualifiedVerdict::External { module, reason } => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            csharp_class = Some(UnresolvedClass::External { module });
                        }
                        csharp_using::CSharpQualifiedVerdict::Ambiguous { reason } => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            csharp_class = Some(UnresolvedClass::Unresolved);
                        }
                        csharp_using::CSharpQualifiedVerdict::Unresolved { reason } => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            csharp_class =
                                Some(self.bare_name_miss(&ext.file_path, &call.callee_name));
                        }
                        csharp_using::CSharpQualifiedVerdict::Unmodelled { reason } => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            csharp_class =
                                Some(self.bare_name_miss(&ext.file_path, &call.callee_name));
                        }
                        csharp_using::CSharpQualifiedVerdict::Unmatched => {}
                    }
                } else {
                    match self.resolve_csharp_bare_call(ext, call) {
                        csharp_using::CSharpBareVerdict::Bind(found) => {
                            resolution = Some(Arc::new(found));
                        }
                        csharp_using::CSharpBareVerdict::External { module, reason } => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            csharp_class = Some(UnresolvedClass::External { module });
                        }
                        csharp_using::CSharpBareVerdict::Ambiguous { class, reason } => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            csharp_class = Some(class);
                        }
                        csharp_using::CSharpBareVerdict::Unmodelled { reason } => {
                            resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            csharp_class =
                                Some(self.bare_name_miss(&ext.file_path, &call.callee_name));
                        }
                        csharp_using::CSharpBareVerdict::PassThrough => {}
                    }
                }
            }

            // 2c''''. PHP namespace / `use` alias / same-namespace call lookup
            // (`php_namespace.rs`, strictly `LangFamily::Php`).
            if resolution.is_none() && family == LangFamily::Php {
                let verdict = if let Some(recv) = call.receiver_expr.as_deref() {
                    self.resolve_php_qualified_call(ext, call, recv)
                } else {
                    self.resolve_php_bare_call(ext, call)
                };
                match verdict {
                    php_namespace::PhpVerdict::Bind(found) => {
                        resolution = Some(Arc::new(found));
                    }
                    php_namespace::PhpVerdict::Ambiguous { reason } => {
                        resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                        php_class = Some(UnresolvedClass::Unresolved);
                    }
                    php_namespace::PhpVerdict::PassThrough => {}
                }
            }

            // 2d0. Rust: `Type::assoc_fn()` / `Self::assoc_fn()`, asked
            // before 2d. Scope names the declaration (`R-use-scope`),
            // and the method is picked by `R-inherent` (inherent >
            // trait decl > trait impl in scope).
            if resolution.is_none() && family == LangFamily::Rust && !implicit_candidate {
                if let Some(recv) = call.receiver_expr.as_deref() {
                    if let Some(found) = self.rust_type_path_call(ext, call, recv, &mut rust_cache)
                    {
                        resolution = Some(Arc::new(found));
                    }
                }
            }

            // 2d. A receiver that *is* a type names it directly:
            // `PdgBuilder::new()`, `Config.default()`. There is no
            // binding to look up because nothing was bound — the type is
            // written at the call site — so without this an associated
            // function falls to the global tier, where any other type
            // declaring `new` makes it ambiguous.
            //
            // It sat in rung 1, *ahead* of the import rungs, where a
            // spelling coincidence outranked explicit import evidence:
            // `from real import parser; parser.parse()` bound to an
            // unrelated `class parser` in some other file, at
            // DETERMINISTIC. Go and lowercase-class Python make that
            // collision ordinary — a package handle and a struct share a
            // lowercase namespace.
            //
            // Two things fix it. It runs after 2a/2b, so an import in
            // *this* file always wins. And the type must be corroborated
            // by this file: declared here, or bound by an import here.
            // A type of that name existing somewhere in the repository is
            // not evidence about what `recv` means at this call site.
            if resolution.is_none() {
                if let Some(recv) = &call.receiver_expr {
                    let bare_rust_type_path = family == LangFamily::Rust
                        && !implicit_candidate
                        && self.rung_enabled(super::RUST_TYPE_PATH_RUNG)
                        && !self.rust_interim_files.contains_key(&ext.file_path)
                        && Self::is_plain_ident(recv)
                        && recv.starts_with(|ch: char| ch.is_ascii_uppercase())
                        && !self.rust_site_scope.get(&ext.file_path).is_some_and(|s| {
                            s.has_only_cfg_module_globs(s.scope_at(call.span.start_byte))
                        });
                    if !bare_rust_type_path {
                        // `Renderer.shared.isScalable()` writes the type at
                        // the call site and then a member; the receiver
                        // text is `Renderer.shared`, which is not itself a
                        // type. The leading capitalised segment is, when
                        // this file (or an import here) corroborates it.
                        let type_spellings = std::iter::once(recv.as_str()).chain(
                            recv.split(['.', ':']).next().filter(|head| {
                                *head != recv.as_str()
                                    && head.chars().next().is_some_and(|ch| ch.is_uppercase())
                            }),
                        );
                        let rust_site_scope_id = (family == LangFamily::Rust
                            && self.rung_enabled(super::RUST_TYPE_PATH_RUNG))
                        .then(|| {
                            self.rust_site_scope
                                .get(&ext.file_path)
                                .map(|s| s.scope_at(call.span.start_byte))
                        })
                        .flatten();
                        for type_name in type_spellings {
                            if let Some(scope_id) = rust_site_scope_id {
                                if self.rust_bound_only_in_other_scopes(
                                    &ext.file_path,
                                    scope_id,
                                    type_name,
                                ) {
                                    continue;
                                }
                            }
                            let key = (family, type_name.to_string(), call.callee_name.clone());
                            if let Some(hits) = self.type_methods.get(&key) {
                                if let Some((target_f, target_symbol)) = self.type_method_target(
                                    &ext.file_path,
                                    type_name,
                                    hits,
                                    Site::of(call.span.start_byte),
                                ) {
                                    if let super::rust_site_scope::RustVisResult::Hidden {
                                        reason,
                                    } = self.rust_type_and_member_visible_at(
                                        family,
                                        &ext.file_path,
                                        Site::of(call.span.start_byte),
                                        target_f,
                                        type_name,
                                        target_symbol,
                                    ) {
                                        resolution =
                                            Some(Arc::new(Resolution::Unresolved { reason }));
                                    } else {
                                        resolution = Some(Arc::new(Resolution::ReceiverType {
                                            target_symbol: target_symbol.to_string(),
                                            target_file: target_f.to_string(),
                                            receiver_type: type_name.to_string(),
                                        }));
                                    }
                                    break;
                                }
                                // A Swift file compiled into several targets
                                // reaches each target's own type: one edge
                                // per target, none of them a guess.
                                let per_target = if family == LangFamily::Swift {
                                    self.type_method_targets_per_module(&ext.file_path, hits)
                                } else {
                                    Vec::new()
                                };
                                if let Some(((first_file, first_symbol), rest)) =
                                    per_target.split_first().filter(|_| per_target.len() > 1)
                                {
                                    let caller = call
                                        .caller_symbol
                                        .clone()
                                        .unwrap_or_else(|| ext.file_path.clone());
                                    for (target_f, target_symbol) in rest {
                                        edges.push(ResolvedEdge::resolved(
                                            ext.file_path.clone(),
                                            target_f.to_string(),
                                            caller.clone(),
                                            self.qualified_for(target_f, target_symbol),
                                            EdgeKind::Calls,
                                            Arc::new(Resolution::ReceiverType {
                                                target_symbol: target_symbol.to_string(),
                                                target_file: target_f.to_string(),
                                                receiver_type: type_name.to_string(),
                                            }),
                                            None,
                                        ));
                                    }
                                    resolution = Some(Arc::new(Resolution::ReceiverType {
                                        target_symbol: first_symbol.to_string(),
                                        target_file: first_file.to_string(),
                                        receiver_type: type_name.to_string(),
                                    }));
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            // 2d''. Python: a class written at the call — `Engine(1).quack()`,
            // `E2.create()` — through the alias or inheritance 2d cannot
            // see — and `super().m()`, which names the enclosing class's
            // bases. A local of the same name shadows the class.
            if resolution.is_none() && family == LangFamily::Python {
                let found = match call.receiver_expr.as_deref() {
                    Some("super" | "super()") => call.caller_symbol.as_deref().and_then(|caller| {
                        self.python_super_method(ext, call, caller, &call.callee_name)
                    }),
                    Some(recv)
                        if Self::is_plain_ident(recv)
                            && ext.local_binding_at(call.span.start_byte, recv).is_none()
                            && !call.caller_symbol.as_deref().is_some_and(|scope| {
                                self.scope_declares_local(&ext.file_path, scope, recv)
                            }) =>
                    {
                        self.python_method_on(
                            &ext.file_path,
                            read_scope(call.caller_symbol.as_deref(), &call.span).as_deref(),
                            recv,
                            &call.callee_name,
                        )
                        .ok()
                        .flatten()
                    }
                    _ => None,
                };
                if let Some(found) = found {
                    resolution = Some(Arc::new(Resolution::ReceiverType {
                        target_symbol: found.symbol,
                        target_file: found.file,
                        receiver_type: found.declaring_type,
                    }));
                }
            }

            // 2d''. `Outer.Inner(..)`: a nested Kotlin class named through
            // its enclosing type is a constructor call on it. Like 2d, the
            // type must be corroborated by this file — declared here,
            // imported here, or in this file's package.
            if resolution.is_none() && family == LangFamily::Kotlin {
                if let Some(recv) = call.receiver_expr.as_deref() {
                    if let Some((target_file, target_symbol)) =
                        self.nested_type_target(&ext.file_path, recv, &call.callee_name)
                    {
                        resolution = Some(Arc::new(Resolution::ReceiverType {
                            target_symbol,
                            target_file,
                            receiver_type: recv.to_string(),
                        }));
                    }
                }
            }

            // 2d'. A Rust path written at the call.
            //
            // `crate::resolver::Resolver::resolve_all()` does not name
            // an import and it does not name a bare type, so every
            // rung above leaves it for `ModulePath`. The path is the
            // evidence: it places one module, and either a free
            // function in that file or a method of a type that file
            // declares. After 2d so an import in this file still wins,
            // and only for Rust — `work::helper()` in C++ is not this
            // module system.
            //
            // A bare root — `dc_glob::matches()` reduces to the
            // receiver `dc_glob` — is a crate only when nothing in
            // this scope binds that name and no `use` here does: a
            // local or an import alias shadows the extern crate.
            if resolution.is_none() && family == LangFamily::Rust {
                if let Some(recv) = call.receiver_expr.as_deref() {
                    let site = Site::of(call.span.start_byte);
                    let bare_root_is_free = Self::is_plain_ident(recv)
                        && !self.root_is_a_value(
                            &ext.file_path,
                            call.caller_symbol.as_deref().unwrap_or(&ext.file_path),
                            recv,
                            ext.local_binding_at(call.span.start_byte, recv),
                        )
                        && !self.rust_import_rung_declines(family, &ext.file_path, recv, site)
                        && self
                            .import_binding_for_site(
                                family,
                                &ext.file_path,
                                read_scope(call.caller_symbol.as_deref(), &call.span).as_deref(),
                                recv,
                                site,
                            )
                            .is_none();
                    if !self.rust_self_is_a_value(
                        &ext.file_path,
                        call.caller_symbol.as_deref(),
                        Some(recv),
                    ) && !Self::rust_module_self_path(recv)
                    {
                        if let Some(found) = self.rust_qualified_call(
                            &ext.file_path,
                            recv,
                            &call.callee_name,
                            bare_root_is_free,
                            site,
                            false,
                        ) {
                            resolution = Some(Arc::new(found));
                        }
                    }
                }
            }

            // 2e. X45. The package block. A bare `Trim(raw)` in
            // `search/rank.go` names `search/provider.go`'s `Trim`
            // because Go's package-level scope spans the package's
            // files — no import says so and none needs to.
            //
            // Placed last of the pre-global rungs, so it takes only
            // what the global tier was answering and no rung above it
            // loses a call. A *bare* callee only: `x.Trim()` names
            // something `x` owns, and a package-level function is not
            // one, which is the same rule rung 2c applies within a file.
            if resolution.is_none() && family == LangFamily::Go && call.receiver_expr.is_none() {
                if let Some((target_file, target_symbol, package_name)) =
                    self.same_package_target(&ext.file_path, &call.callee_name, |kind| {
                        kind != SymbolKind::Method
                    })
                {
                    resolution = Some(Arc::new(Resolution::SamePackage {
                        target_symbol,
                        target_file,
                        package_name,
                    }));
                } else if let Some(variants) = self.go_build_variants(
                    &Self::parent_dir(&ext.file_path),
                    self.go_package_by_file.get(&ext.file_path),
                    &call.callee_name,
                    ext.file_path.ends_with("_test.go"),
                ) {
                    // The name is declared once per build variant.
                    resolution = Some(variants);
                }
            }
            // 2f. An unexported Go selector on a receiver no rung above
            // could type. `SamePackage` because the evidence is the
            // package block again — this time Go's rule that an
            // unexported selector cannot leave it. See
            // `unexported_selector_target` for every abstention.
            if resolution.is_none() && family == LangFamily::Go {
                if let Some(recv) = call.receiver_expr.as_deref() {
                    if let Some((target_file, target_symbol, package_name)) =
                        self.unexported_selector_target(&ext.file_path, recv, &call.callee_name)
                    {
                        resolution = Some(Arc::new(Resolution::SamePackage {
                            target_symbol,
                            target_file,
                            package_name,
                        }));
                    }
                }
            }
            // Swift: a bare call inside a type is first a member of that
            // type — `self.name(...)` — and a member this file cannot see
            // is still one: the type's own, declared in an extension in
            // another file, or a supertype's. Asked before the module's
            // free functions, because a member shadows a function of the
            // same name.
            //
            // Java reads the same way: a bare call inside a class is
            // first a member of that class or of a supertype
            // (ft-0e6cc90f). It must be asked before the global rung,
            // whose guard abstains for any class whose chain reaches a
            // base the index does not declare (`extends Service`), so
            // an in-repo member inherited through such a chain would
            // otherwise have no edge at all.
            //
            // Kotlin bare member lookup is enabled outside lambda
            // literals (`!ext.in_kotlin_lambda`): inside a lambda with
            // receiver (`build { helper() }`) the bare call may name
            // the lambda's receiver, so lambda bodies abstain while
            // ordinary method bodies resolve inherited members (`kg.H1`)
            // via the JVM inheritance resolver (`resolve_name`), which
            // enforces private-member, multi-level overload, and
            // external-class-vs-interface soundness rules.
            if resolution.is_none()
                && family == LangFamily::Swift
                && call.receiver_expr.is_none()
                && ext
                    .local_binding_at(call.span.start_byte, &call.callee_name)
                    .is_none()
            {
                if let Some(caller) = call.caller_symbol.as_deref().filter(|caller| {
                    !self.scope_declares_local(&ext.file_path, caller, &call.callee_name)
                }) {
                    if let Some(ImplicitReceiverAnswer::Unique {
                        target_file,
                        target_symbol,
                        receiver_type,
                    }) = self.implicit_receiver_target(
                        &ext.file_path,
                        family,
                        caller,
                        &call.callee_name,
                        call.span.start_byte,
                    ) {
                        resolution = Some(Arc::new(Resolution::ReceiverType {
                            target_symbol,
                            target_file,
                            receiver_type,
                        }));
                    }
                }
            }
            if resolution.is_none()
                && family == LangFamily::Kotlin
                && !ext.in_kotlin_lambda(call.span.start_byte)
                && call.receiver_expr.is_none()
                && ext
                    .local_binding_at(call.span.start_byte, &call.callee_name)
                    .is_none()
            {
                if let Some(caller) = call.caller_symbol.as_deref().filter(|caller| {
                    !self.scope_declares_local(&ext.file_path, caller, &call.callee_name)
                }) {
                    if self
                        .self_type_at(&ext.file_path, LangFamily::Kotlin, caller)
                        .is_some()
                    {
                        let site = names::NameSite {
                            file: ext.file_path.as_str(),
                            language: "kotlin",
                            enclosing: Some(caller),
                            byte_offset: call.span.start_byte,
                            call: true,
                        };
                        if let names::NameVerdict::Decl(id) =
                            self.resolve_name(&site, &call.callee_name, names::Namespace::Method)
                        {
                            if let Some(row_idx) = self.jvm_row_of(&id) {
                                let row = &self.jvm_decl_rows[row_idx];
                                if !row.container.is_empty() {
                                    resolution = Some(Arc::new(Resolution::ReceiverType {
                                        target_symbol: row.symbol.clone(),
                                        target_file: id.file.to_string(),
                                        receiver_type: row.container.to_string(),
                                    }));
                                }
                            }
                        }
                    }
                }
            }
            // A Swift module is the same scope rule as a Go package:
            // every file-level name is unqualified throughout the
            // target. Reuses `SamePackage` rather than a second kind —
            // the evidence is the same, and the `package_name` slot
            // carries the module.
            if resolution.is_none() && family == LangFamily::Swift && call.receiver_expr.is_none() {
                if let Some((target_file, target_symbol, package_name)) = self
                    .same_swift_module_target(&ext.file_path, &call.callee_name, |kind| {
                        kind != SymbolKind::Method
                    })
                {
                    resolution = Some(Arc::new(Resolution::SamePackage {
                        target_symbol,
                        target_file,
                        package_name,
                    }));
                }
            }

            // A superclass receiver excludes the overriding declaration.
            // Without a proven base target, bare-name widening fabricates
            // a self-call. Preserve the unresolved site instead.
            //
            // Not in Rust, where `super` is not superclass dispatch at
            // all — the language has no inheritance and `super::f()` is
            // a *module path* naming the parent module. Claiming
            // "superclass dispatch requires a proven base declaration"
            // for it stated a reason that cannot apply, and did so on
            // every file-level `super::` call in the corpus. Letting
            // Rust fall through leaves the site to `classify_unresolved`,
            // which has a tier for exactly this shape — `ModulePath`,
            // whose own documentation names `super::` — so the row still
            // records that nothing was bound, under a reason that is
            // true. The inline-module spelling never arrives here: the
            // extractor has already rewritten it to `self`, and rung 2c
            // above binds it.
            if resolution.is_none()
                && family != LangFamily::Rust
                && call
                    .receiver_expr
                    .as_deref()
                    .is_some_and(|r| matches!(r, "super" | "super()" | "base"))
            {
                resolution = Some(Arc::new(Resolution::Unresolved {
                    reason: "superclass dispatch requires a proven base declaration".to_string(),
                }));
            }

            // A Ruby bare send is an implicit-`self` send: first a method
            // of the class it is written in or of an ancestor (a superclass
            // or an `include`d module), and only then a function in scope.
            // Asked before the global tier, which would otherwise bind an
            // inherited attribute to whichever class elsewhere declares the
            // same name.
            if resolution.is_none() && family == LangFamily::Ruby && call.receiver_expr.is_none() {
                if let Some(caller) = call.caller_symbol.as_deref() {
                    if let Some(ImplicitReceiverAnswer::Unique {
                        target_file,
                        target_symbol,
                        receiver_type,
                    }) = self.implicit_receiver_target(
                        &ext.file_path,
                        family,
                        caller,
                        &call.callee_name,
                        call.span.start_byte,
                    ) {
                        resolution = Some(Arc::new(Resolution::ReceiverType {
                            target_symbol,
                            target_file,
                            receiver_type,
                        }));
                    }
                }
            }

            // Bare global names share one immutable set per visibility
            // scope. Receiver and earlier proven rungs stay unchanged.
            //
            // S2. This rung answers only when nothing else is known
            // about the name: an import, a builtin or a host global
            // already says what it is, and a name that is merely the
            // same *spelling* as a repository declaration is not
            // evidence of that declaration. Declining leaves the site
            // to `classify_unresolved`, which names the evidence.
            //
            // Java asks the route verdict instead: a bare Java call reaches a method
            // through the enclosing-type chain or a static import, and a type through
            // an import or its package, never through a namesake elsewhere
            // (`cstyle-import-using-lookup-rules.md`, J-R1..J-R5). It always answers, a
            // binding or an abstention that names its shape, so the rung below is
            // never reached for Java.
            let java_bare =
                resolution.is_none() && call.receiver_expr.is_none() && ext.language == "java";
            if java_bare {
                resolution = Some(Arc::new(self.java_bare_call_resolution(ext, call)));
            }
            if resolution.is_none()
                && call.receiver_expr.is_none()
                && !self.bare_name_has_other_evidence(
                    &ext.file_path,
                    family,
                    &call.callee_name,
                    call.caller_symbol.as_deref(),
                )
            {
                let in_type = self.call_is_inside_a_type(
                    &ext.file_path,
                    family,
                    call.caller_symbol.as_deref(),
                );
                let candidates = match local_candidates.get(&(call.callee_name.as_str(), in_type)) {
                    Some(candidates) => Arc::clone(candidates),
                    None => {
                        let candidates = self.global_candidates(
                            global_candidates,
                            &ext.file_path,
                            family,
                            &call.callee_name,
                            in_type,
                            limits,
                        )?;
                        local_candidates
                            .insert((&call.callee_name, in_type), Arc::clone(&candidates));
                        candidates
                    }
                };
                if let Some(cap) = candidates.cap.as_ref().filter(|cap| !cap.looked_up) {
                    // The lookup itself was skipped: no claim either
                    // way, and the row says why.
                    resolution = Some(Arc::new(Resolution::CappedGlobal {
                        candidates: Arc::clone(&candidates.rows),
                        total: None,
                        limit: Arc::clone(&cap.limit),
                        family,
                    }));
                } else if candidates.declarations == 1 {
                    let (target_f, target_identity) = &candidates.rows[0];
                    if !self.unique_global_is_out_of_scope(
                        ext,
                        family,
                        call.caller_symbol.as_deref(),
                        target_f,
                        target_identity,
                        true,
                    ) && !self.bare_call_module_boundary_out_of_scope(ext, family, target_f)
                        && !self.plain_c_caller_declines_method(
                            family,
                            devmap_extract::model::code_language_of(&ext.language, &ext.engine),
                            &call.callee_name,
                            target_f,
                            target_identity,
                        )
                        && !self.rust_call_unique_rung_declines(
                            family,
                            &ext.file_path,
                            &call.callee_name,
                            target_f,
                            Site::of(call.span.start_byte),
                        )
                    {
                        match self.rust_item_visible_at(
                            family,
                            &ext.file_path,
                            Site::of(call.span.start_byte),
                            target_f,
                            target_identity,
                        ) {
                            super::rust_site_scope::RustVisResult::Hidden { reason } => {
                                resolution = Some(Arc::new(Resolution::Unresolved { reason }));
                            }
                            super::rust_site_scope::RustVisResult::Visible => {
                                resolution = Some(Arc::new(Resolution::UniqueGlobal {
                                    target_symbol: target_identity.clone(),
                                    target_file: target_f.clone(),
                                    family,
                                }));
                            }
                        }
                    }
                } else if candidates.declarations > 1 {
                    resolution = Some(Arc::new(match &candidates.cap {
                        None => Resolution::AmbiguousGlobal {
                            candidates: Arc::clone(&candidates.rows),
                            family,
                        },
                        // The list was cut by a budget: say so on the
                        // row, with the true count.
                        Some(cap) => Resolution::CappedGlobal {
                            candidates: Arc::clone(&candidates.rows),
                            total: Some(cap.distinct_total),
                            limit: Arc::clone(&cap.limit),
                            family,
                        },
                    }));
                }
            }

            let caller_sym = call
                .caller_symbol
                .clone()
                .unwrap_or_else(|| ext.file_path.clone());
            // Overloads share one id, so a call out of one overload to
            // its sibling (`fun add(a: String) = add(a.length)`) binds
            // to the caller's own identity. Real recursion binds there
            // too, and nothing recorded about the call (no arity)
            // separates the two: abstain, with the reason, rather than
            // assert a self-edge a sibling call would make false.
            if self.is_overload_self_call(&ext.file_path, &caller_sym, resolution.as_deref()) {
                resolution = Some(Arc::new(Resolution::Unresolved {
                            reason: format!(
                                "{caller_sym} is declared more than once in {} (overloads share one id), so a call to {:?} from inside it cannot be told apart from a call to a sibling overload",
                                ext.file_path, call.callee_name
                            ),
                        }));
            }
            // Emission is driven entirely by the resolution, and
            // anything that emits no edge falls through to the ledger —
            // so a rung that ever produced evidence naming no target
            // would be *reported*, not silently dropped and not a panic.
            let mut emitted = false;
            if let Some(resolution) = &resolution {
                match resolution.as_ref() {
                    Resolution::AmbiguousGlobal { .. } | Resolution::CappedGlobal { .. } => {
                        // S2. A bare name with several in-repo namesakes
                        // and no other evidence is **not** a call to any
                        // of them: measured 0/8 (TS), 1/26 (Swift), 4/12
                        // (Kotlin) correct, so a fan-out was three wrong
                        // callers in four standing beside edges that
                        // were checked. The site keeps one ledger row
                        // carrying the complete candidate list, classed
                        // `Unresolved` — it is by definition a bare name
                        // with namesakes — and liveness reads the
                        // ambiguity from that row, not from edges.
                        unresolved.push(UnresolvedReference {
                            source_file: ext.file_path.clone(),
                            source_symbol: caller_sym.clone(),
                            callee_name: call.callee_name.clone(),
                            kind: UnresolvedKind::Call,
                            resolution: Arc::clone(resolution),
                            class: UnresolvedClass::Unresolved,
                            receiver: call.receiver_expr.clone(),
                            site: Some(SiteBytes::of(&call.span)),
                        });
                        emitted = true;
                    }
                    Resolution::Dispatch {
                        candidates,
                        via_file,
                        via_symbol,
                    } => {
                        // One edge per implementing method, each carrying
                        // the interface method it was reached through. Past
                        // the cap: partition Go `*_test.go` stubs behind
                        // production implementers so mock-heavy test suites
                        // do not drop production dispatch edges. When
                        // production candidates alone exceed the cap, keep
                        // the zero-edge ledger row; otherwise emit all
                        // production edges plus remaining-budget stubs and
                        // record an explicit ledger row for omitted stubs.
                        let via = via_symbol.rsplit("::").next().unwrap_or(via_symbol);
                        if candidates.len() > DISPATCH_FANOUT_CAP {
                            let (prod, test_stubs): (Vec<_>, Vec<_>) = candidates
                                .iter()
                                .partition(|(target_f, _)| !target_f.ends_with("_test.go"));
                            if prod.len() > DISPATCH_FANOUT_CAP {
                                unresolved.push(UnresolvedReference {
                                    source_file: ext.file_path.clone(),
                                    source_symbol: caller_sym.clone(),
                                    callee_name: call.callee_name.clone(),
                                    kind: UnresolvedKind::Call,
                                    resolution: Arc::clone(resolution),
                                    class: UnresolvedClass::Unresolved,
                                    receiver: call.receiver_expr.clone(),
                                    site: Some(SiteBytes::of(&call.span)),
                                });
                            } else {
                                let remaining = DISPATCH_FANOUT_CAP - prod.len();
                                let (kept_stubs, omitted_stubs) =
                                    test_stubs.split_at(remaining.min(test_stubs.len()));
                                for (target_f, target_sym) in
                                    prod.into_iter().chain(kept_stubs.iter().copied())
                                {
                                    edges.push(ResolvedEdge::resolved(
                                        ext.file_path.clone(),
                                        target_f.clone(),
                                        caller_sym.clone(),
                                        self.qualified_for(target_f, target_sym),
                                        EdgeKind::Calls,
                                        Arc::clone(resolution),
                                        Some(format!("via {via}")),
                                    ));
                                }
                                if !omitted_stubs.is_empty() {
                                    let omitted: Arc<[(String, String)]> = omitted_stubs
                                        .iter()
                                        .map(|(f, s)| (f.clone(), s.clone()))
                                        .collect();
                                    unresolved.push(UnresolvedReference {
                                        source_file: ext.file_path.clone(),
                                        source_symbol: caller_sym.clone(),
                                        callee_name: call.callee_name.clone(),
                                        kind: UnresolvedKind::Call,
                                        resolution: Arc::new(Resolution::Dispatch {
                                            candidates: omitted,
                                            via_file: via_file.clone(),
                                            via_symbol: via_symbol.clone(),
                                        }),
                                        class: UnresolvedClass::Unresolved,
                                        receiver: call.receiver_expr.clone(),
                                        site: Some(SiteBytes::of(&call.span)),
                                    });
                                }
                            }
                        } else {
                            for (target_f, target_sym) in candidates.iter() {
                                edges.push(ResolvedEdge::resolved(
                                    ext.file_path.clone(),
                                    target_f.clone(),
                                    caller_sym.clone(),
                                    self.qualified_for(target_f, target_sym),
                                    EdgeKind::Calls,
                                    Arc::clone(resolution),
                                    Some(format!("via {via}")),
                                ));
                            }
                        }
                        emitted = true;
                    }
                    named => {
                        if let Some((target_file, target_symbol)) = named.target() {
                            // A composite literal or conversion names a
                            // type, which nothing runs: a use, not a call.
                            let (edge_kind, details) =
                                self.call_site_edge_kind(family, target_file, target_symbol);
                            edges.push(ResolvedEdge::resolved(
                                ext.file_path.clone(),
                                target_file.to_string(),
                                caller_sym.clone(),
                                self.qualified_for(target_file, target_symbol),
                                edge_kind,
                                Arc::clone(resolution),
                                details,
                            ));
                            emitted = true;
                        }
                    }
                }
            }
            if !emitted && !implicit_candidate {
                // D17 / R5: a call the ladder could not resolve is recorded,
                // never dropped. Silence here is indistinguishable from
                // "there was no call", which is the failure R5 forbids.
                let class = if let Some(module) = wrapper_answers {
                    UnresolvedClass::External {
                        module: module.to_string(),
                    }
                } else if rust_derived_clone {
                    UnresolvedClass::Builtin
                } else if typed_member_absent {
                    UnresolvedClass::UnresolvedMember
                } else if local_binding_miss {
                    UnresolvedClass::LocalBinding
                } else {
                    cpp_class
                        .or(csharp_class)
                        .or(php_class)
                        .or(go_class)
                        .unwrap_or_else(|| {
                            match self.classify_unresolved(
                                &ext.file_path,
                                family,
                                &call.callee_name,
                                call.receiver_expr.as_deref(),
                                &caller_sym,
                                UsePosition::call_at(ext, call),
                            ) {
                                // The receiver was typed; only the member was
                                // not found. A class that explains the miss
                                // (no namesake anywhere, an external) stands.
                                UnresolvedClass::UninferredReceiver if rust_member_miss => {
                                    UnresolvedClass::UnresolvedMember
                                }
                                class => class,
                            }
                        })
                };
                unresolved.push(UnresolvedReference {
                    source_file: ext.file_path.clone(),
                    source_symbol: caller_sym,
                    callee_name: call.callee_name.clone(),
                    kind: UnresolvedKind::Call,
                    resolution: match resolution {
                        Some(r) => r,
                        None => Arc::new(Resolution::Unresolved {
                            // A JS/TS import that names something the module
                            // withholds says so, instead of the bare ladder text.
                            reason: self
                                .abstention_reason(
                                    family,
                                    &ext.file_path,
                                    read_scope(call.caller_symbol.as_deref(), &call.span)
                                        .as_deref(),
                                    call.receiver_expr.as_deref(),
                                    &call.callee_name,
                                    false,
                                )
                                .or_else(|| {
                                    self.rust_multi_impl_reason(
                                        family,
                                        &ext.file_path,
                                        call.receiver_expr.as_deref(),
                                        &call.callee_name,
                                    )
                                })
                                .unwrap_or_else(|| {
                                    format!(
                                        "no resolution ladder rung matched {:?} in {} family {:?}",
                                        call.callee_name, ext.file_path, family
                                    )
                                }),
                        }),
                    },
                    class,
                    receiver: call.receiver_expr.clone(),
                    site: Some(SiteBytes::of(&call.span)),
                });
            }
        }

        // `?` into a function's `Result<_, E>`: a possible call to the
        // `From::from` impl `E` declares, at the dispatch tier — the
        // operand's error type is not known, and when it is already `E`
        // the identity conversion runs instead (see
        // `Extraction::rust_try_conversions`). A candidate that names no
        // indexed impl is dropped, like an operator candidate.
        for conversion in &ext.rust_try_conversions {
            let Some(error_type) = conversion.receiver_expr.as_deref() else {
                continue;
            };
            let key = (
                family,
                error_type.to_string(),
                conversion.callee_name.clone(),
            );
            let Some((target_f, target_sym)) = self.type_methods.get(&key).and_then(|hits| {
                self.type_method_target(
                    &ext.file_path,
                    error_type,
                    hits,
                    Site::of(conversion.span.start_byte),
                )
            }) else {
                continue;
            };
            let caller_sym = conversion
                .caller_symbol
                .clone()
                .unwrap_or_else(|| ext.file_path.clone());
            let target_qualified = self.qualified_for(target_f, target_sym);
            if (ext.file_path.as_str(), caller_sym.as_str())
                == (target_f, target_qualified.as_str())
            {
                continue;
            }
            let resolution = Arc::new(Resolution::Dispatch {
                candidates: vec![(target_f.to_string(), target_sym.to_string())].into(),
                via_file: target_f.to_string(),
                via_symbol: "core::convert::From.from".to_string(),
            });
            edges.push(ResolvedEdge::resolved(
                ext.file_path.clone(),
                target_f.to_string(),
                caller_sym,
                target_qualified,
                EdgeKind::Calls,
                resolution,
                Some("via From.from (`?`)".to_string()),
            ));
        }

        // Java field/param/local declarations emit both a declaration-span
        // `Type` reference carrying `assigned_to` (for `declared_types`
        // receiver inference) and a leaf `Type` reference (`assigned_to: None`)
        // on the written `type_identifier` inside that span. When the type is
        // unresolved, only the written leaf owns the ledger row so one written
        // type (`Map.Entry<String, String> e;`) produces one `Entry` row.
        let mut java_type_leaf_spans: std::collections::HashMap<&str, Vec<(usize, usize)>> =
            std::collections::HashMap::new();
        if ext.language == "java" {
            for reference in &ext.references {
                if reference.kind == ReferenceKind::Type && reference.assigned_to.is_none() {
                    java_type_leaf_spans
                        .entry(reference.name.as_str())
                        .or_default()
                        .push((reference.span.start_byte, reference.span.end_byte));
                }
            }
        }

        // Pre-upgrade cached Rust extractions and hand-built fixtures
        // may still emit `ReferenceKind::Name` for intermediate segments
        // of a `scoped_identifier` or `scoped_type_identifier`. Collect
        // the path-prefix byte ranges and `receiver_expr` strings of
        // wider Rust `Call`, `Type`, `HeritageInterface`, and `Name`
        // sites in this file so those intermediate prefix misses are
        // suppressed without ever suppressing call arguments such as
        // `foo(bar::baz)`.
        struct RustPathPrefixTarget<'a> {
            prefix_start: usize,
            prefix_end: usize,
            leaf_span: (usize, usize),
            receiver: &'a str,
            enclosing_symbol: Option<&'a str>,
        }
        let mut rust_path_prefix_targets: Vec<RustPathPrefixTarget<'_>> = Vec::new();
        if family == LangFamily::Rust {
            for call in &ext.calls {
                let Some(recv) = call.receiver_expr.as_deref() else {
                    continue;
                };
                if recv.is_empty() {
                    continue;
                }
                // Tighten the call's prefix end to the callee's own
                // `ReferenceKind::Call` span when present so argument
                // expressions inside `(...)` (e.g. `a::b::foo(a::b)`)
                // stay outside the prefix span.
                let call_fn_end = ext
                    .references
                    .iter()
                    .find(|r| {
                        r.kind == ReferenceKind::Call
                            && r.name == call.callee_name
                            && r.span.start_byte == call.span.start_byte
                            && r.span.end_byte <= call.span.end_byte
                    })
                    .map_or(call.span.end_byte, |r| r.span.end_byte);
                rust_path_prefix_targets.push(RustPathPrefixTarget {
                    prefix_start: call.span.start_byte,
                    prefix_end: call_fn_end,
                    leaf_span: (call.span.start_byte, call_fn_end),
                    receiver: recv,
                    enclosing_symbol: call.caller_symbol.as_deref(),
                });
            }
            for r in &ext.references {
                if !matches!(
                    r.kind,
                    ReferenceKind::Type | ReferenceKind::HeritageInterface | ReferenceKind::Name
                ) {
                    continue;
                }
                let Some(recv) = r.receiver_expr.as_deref() else {
                    continue;
                };
                if recv.is_empty() {
                    continue;
                }
                let recv_clean = recv.trim_end_matches("::");
                // Leaf `Type`/`Name` references span only the terminal
                // identifier, so their path prefix sits immediately
                // before `r.span.start_byte`; `HeritageInterface` (and
                // full-path fixtures) span the whole path.
                let prefix_start = r.span.start_byte.saturating_sub(recv_clean.len() + 4);
                rust_path_prefix_targets.push(RustPathPrefixTarget {
                    prefix_start,
                    prefix_end: r.span.end_byte,
                    leaf_span: (r.span.start_byte, r.span.end_byte),
                    receiver: recv,
                    enclosing_symbol: r.enclosing_symbol.as_deref(),
                });
            }
        }

        for reference in &ext.references {
            // A Rust field's wrapper slot (`model::RUST_HELD_BY`) or
            // `Weak` upgrade slot (`model::RUST_UPGRADE_SLOT`) is a fact
            // `index_extractions` already filed for receiver typing, not
            // a use of a type: the field's own reference names the type
            // it holds. Read here it ledgered `Arc` and `Box` and drew a
            // second edge from the same span.
            if devmap_extract::model::is_receiver_slot(reference) {
                continue;
            }
            if matches!(
                reference.kind,
                ReferenceKind::Call | ReferenceKind::Constructor | ReferenceKind::JsxTag
            ) {
                // These kinds duplicate `calls` wherever a grammar
                // extracted one, and the ladder already recorded that
                // edge. A pattern-recovered file has no such edge: the
                // markup reader left the site on this reference so a
                // Fallback file can name it without publishing a call
                // edge. The row is the same one a parsed call-blind
                // file gets from `calls`, and the walk stops.
                if !extracts_calls
                    && ext.calls.is_empty()
                    && matches!(
                        ext.engine,
                        devmap_extract::ExtractionEngine::RegexFallback { .. }
                    )
                    && reference.kind == ReferenceKind::Call
                    && !reference.name.is_empty()
                {
                    unresolved.push(UnresolvedReference {
                        source_file: ext.file_path.clone(),
                        source_symbol: reference
                            .enclosing_symbol
                            .clone()
                            .unwrap_or_else(|| ext.file_path.clone()),
                        callee_name: reference.name.clone(),
                        kind: UnresolvedKind::Call,
                        resolution: Arc::new(Resolution::Unresolved {
                            reason: format!("`{}` extracts no calls", ext.language),
                        }),
                        class: UnresolvedClass::Unresolved,
                        receiver: reference.receiver_expr.clone(),
                        site: Some(SiteBytes::of(&reference.span)),
                    });
                }
                continue;
            }
            // A Python base no name denotes is a fact about the MRO,
            // not a reference to attribute: it is neither an edge nor
            // a failed attribution.
            if reference.kind == ReferenceKind::Heritage && reference.name == OPAQUE_BASE {
                continue;
            }
            // A DOM or stylesheet identity, answered by its own two-rung
            // ladder and by nothing else. It never reaches the code
            // rungs below, and a name they cannot find is not recorded
            // as an unresolved *code* reference: a class this index never
            // saw declared is the ordinary case — it lives in a global
            // stylesheet outside the tree, in a framework, or behind a
            // CDN — and filing 40,000 of those as failed attributions
            // would bury the tier whose whole purpose is to name
            // defects. The limit is stated in `markup`'s documentation
            // instead of implied by an empty ledger.
            if reference.kind == ReferenceKind::Selector {
                if let Some(edge) = self.resolve_selector_reference(ext, reference) {
                    edges.push(edge);
                }
                continue;
            }
            // A string naming a runtime entry point, answered from
            // `entry_names` and by nothing else — and silent when that
            // finds nothing, because an identifier-shaped string is
            // almost always a key, a label or a message. Recording each
            // as a failed code attribution would bury the defect tier
            // under literals no declaration was ever meant to answer.
            if reference.kind == ReferenceKind::EntryName {
                edges.extend(self.resolve_entry_name_reference(ext, reference));
                continue;
            }
            let mut go_ref_unresolved: Option<(UnresolvedClass, String)> = None;
            if let Some(edge) = self.resolve_name_reference(
                ext,
                family,
                reference,
                go_index.as_ref(),
                &mut go_ref_unresolved,
            ) {
                edges.push(edge);
                continue;
            }
            // A Java package-prefix segment of a written type (`p` of `p.Repo`,
            // `java`/`util` of `java.util.Map`) names no declaration, so
            // declining it is no failed attribution; an unbound class qualifier
            // (`Map` of `Map.Entry` under `import java.util.Map;`) keeps its
            // ledger row (§10.2 rule 2, BLOCK #3).
            if ext.language == "java"
                && reference.kind == ReferenceKind::TypeQualifier
                && self.java_type_qualifier_is_package_segment(ext, reference)
            {
                continue;
            }
            // A Rust `TypeQualifier` reference records the module path
            // prefix (`std::sync::mpsc`, `crate::foo`) for provenance
            // and qualified-type lookup; it names no type declaration
            // of its own and is not a failed attribution.
            if family == LangFamily::Rust && reference.kind == ReferenceKind::TypeQualifier {
                continue;
            }
            // Defensive pre-upgrade guard: if a cached pre-v131 Rust
            // extraction or hand-built fixture emitted `ReferenceKind::Name`
            // on an intermediate path segment (`handlers` / `alpha` in
            // `crate::handlers::alpha::cmd()`), skip it when its span
            // falls strictly inside the path-prefix range of a wider
            // Rust `Call`, `Type`, `HeritageInterface`, or `Name` site
            // in the same file AND `receiver::name` is a `::`-delimited
            // prefix of that wider site's `receiver_expr`.
            if family == LangFamily::Rust && reference.kind == ReferenceKind::Name {
                if let Some(recv) = reference.receiver_expr.as_deref() {
                    let recv_clean = recv.trim_end_matches("::");
                    let full_prefix = format!("{recv_clean}::{}", reference.name);
                    let ref_span = (reference.span.start_byte, reference.span.end_byte);
                    let is_contained_prefix = rust_path_prefix_targets.iter().any(|target| {
                        if ref_span == target.leaf_span {
                            return false;
                        }
                        if target.enclosing_symbol.is_some()
                            && reference.enclosing_symbol.is_some()
                            && target.enclosing_symbol != reference.enclosing_symbol.as_deref()
                        {
                            return false;
                        }
                        let within_prefix_span = reference.span.start_byte >= target.prefix_start
                            && reference.span.end_byte < target.prefix_end;
                        if !within_prefix_span {
                            return false;
                        }
                        let wider = target.receiver.trim_end_matches("::");
                        wider == full_prefix
                            || wider
                                .strip_prefix(full_prefix.as_str())
                                .is_some_and(|rest| rest.starts_with("::"))
                    });
                    if is_contained_prefix {
                        continue;
                    }
                }
            }
            // A Java declaration-level `assigned_to` `Type` reference (`langfields`)
            // duplicates the leaf `type_identifier` reference inside its span; let
            // the leaf own the single unresolved ledger row so one written type is
            // counted once (pre-existing NIT-3).
            if ext.language == "java"
                && reference.kind == ReferenceKind::Type
                && reference.assigned_to.is_some()
                && java_type_leaf_spans
                    .get(reference.name.as_str())
                    .is_some_and(|spans| {
                        spans.iter().any(|&(start, end)| {
                            start >= reference.span.start_byte && end <= reference.span.end_byte
                        })
                    })
            {
                continue;
            }
            // R5, the same rule the call ladder above obeys. A reference
            // the ladder *ran* and could not attribute used to be
            // dropped, so the ledger `devmap build` prints covered one
            // edge family and was read as covering both — a partial
            // denominator presented as a total.
            //
            // A reference whose name is empty is not a failed
            // attribution: there is nothing to attribute.
            let name = reference.name.rsplit('.').next().unwrap_or(&reference.name);
            if name.is_empty() {
                continue;
            }
            // A **bare** `Name` is the one rung the resolver declines
            // rather than fails: `resolve_name_reference` deliberately
            // stops before the global lookup, because `except Exception
            // as e` must not bind to some unrelated `def e`. Recording a
            // declined check as a failed one is the same Class A error
            // in the other direction, and it is not a small one —
            // measured over 148 files of this repository it puts 33,243
            // local-variable mentions into the tier documented as "the
            // only tier that indicates a defect", which today holds 9
            // rows. Saying "not attempted" needs an `UnresolvedClass`
            // variant, and that enum is matched exhaustively in
            // `devmap-cli`; until it has one, the honest ledger is of
            // the rungs that ran.
            //
            // A `Name` *with a receiver* is not declined: the member
            // rungs run for it in full, so its failure is recorded.
            if reference.kind == ReferenceKind::Name && reference.receiver_expr.is_none() {
                continue;
            }
            let source_symbol = reference
                .enclosing_symbol
                .clone()
                .unwrap_or_else(|| ext.file_path.clone());
            // A `Type` or `TypeQualifier` reference is a type
            // annotation; every other surviving kind — `Name`,
            // `Heritage`, `HeritageInterface`, `Decorator` — names a
            // value or a supertype and is answered by the value rungs.
            // Heritage is deliberately *not* a type position here: a
            // base class is a real declaration the corpus is expected
            // to contain, and exempting an unfound one as "the language
            // declares it" would hide a missing supertype.
            let position = if matches!(
                reference.kind,
                ReferenceKind::Type | ReferenceKind::TypeQualifier
            ) || (family == LangFamily::Rust
                && reference.kind == ReferenceKind::HeritageInterface)
            {
                UsePosition::Type {
                    types: reference.assigned_to.as_deref(),
                    scope: reference.enclosing_symbol.as_deref(),
                }
            } else {
                UsePosition::value_at(
                    ext,
                    reference.span.start_byte,
                    reference.receiver_expr.as_deref(),
                )
            };
            let class = if ext.language == "java"
                && matches!(
                    reference.kind,
                    ReferenceKind::Type | ReferenceKind::TypeQualifier
                )
                && self.java_in_scope_type_parameter(
                    &ext.file_path,
                    reference.span.start_byte,
                    name,
                ) {
                UnresolvedClass::LocalBinding
            } else {
                self.classify_unresolved(
                    &ext.file_path,
                    family,
                    name,
                    reference.receiver_expr.as_deref(),
                    &source_symbol,
                    position,
                )
            };
            // A `java.lang` spelling this file may bind as a type
            // parameter (on a pre-`JavaFacts` extraction) is left
            // unexplained, and says so.
            let type_parameter_doubt = matches!(class, UnresolvedClass::Unresolved)
                && matches!(
                    reference.kind,
                    ReferenceKind::Type | ReferenceKind::TypeQualifier
                )
                && !self.file_has_java_facts(&ext.file_path)
                && self.is_possibly_a_type_parameter(&ext.file_path, name);
            // A Java type, heritage, or class-qualifier reference the route
            // verdict declined says why (an external class, external supertype,
            // in-scope type parameter, two sources, pre-TypeQualifier payload,
            // or no route): the ledger carries that exact reason.
            let java_reason = (ext.language == "java")
                .then(|| self.java_type_reference_resolution(ext, reference))
                .flatten()
                .and_then(|resolution| match resolution {
                    Resolution::Unresolved { reason } => Some(reason),
                    _ => None,
                });
            let (csharp_ref_class, csharp_ref_reason) = if family == LangFamily::CSharp
                && matches!(
                    reference.kind,
                    ReferenceKind::Type
                        | ReferenceKind::Heritage
                        | ReferenceKind::HeritageInterface
                        | ReferenceKind::Constructor
                ) {
                match self.resolve_csharp_type_reference(ext, reference) {
                    csharp_using::CSharpTypeRefVerdict::External { module, reason } => {
                        (Some(UnresolvedClass::External { module }), Some(reason))
                    }
                    csharp_using::CSharpTypeRefVerdict::Ambiguous { reason } => {
                        (Some(UnresolvedClass::Unresolved), Some(reason))
                    }
                    csharp_using::CSharpTypeRefVerdict::Unmodelled { reason } => (
                        Some(self.bare_name_miss(&ext.file_path, name)),
                        Some(reason),
                    ),
                    csharp_using::CSharpTypeRefVerdict::Bind(_)
                    | csharp_using::CSharpTypeRefVerdict::PassThrough => (None, None),
                }
            } else if family == LangFamily::Php
                && matches!(
                    reference.kind,
                    ReferenceKind::Type
                        | ReferenceKind::Heritage
                        | ReferenceKind::HeritageInterface
                        | ReferenceKind::Constructor
                )
            {
                match self.resolve_php_type_reference(ext, reference) {
                    php_namespace::PhpVerdict::Ambiguous { reason } => {
                        (Some(UnresolvedClass::Unresolved), Some(reason))
                    }
                    php_namespace::PhpVerdict::Bind(_) | php_namespace::PhpVerdict::PassThrough => {
                        (None, None)
                    }
                }
            } else {
                (None, None)
            };
            let (go_ref_class, go_ref_reason) = match go_ref_unresolved {
                Some((class, reason)) => (Some(class), Some(reason)),
                None => (None, None),
            };
            unresolved.push(UnresolvedReference {
                        source_file: ext.file_path.clone(),
                        source_symbol,
                        callee_name: name.to_string(),
                        kind: UnresolvedKind::Reference,
                        resolution: Arc::new(Resolution::Unresolved {
                            reason: go_ref_reason
                                .or(java_reason)
                                .or(csharp_ref_reason)
                                .unwrap_or_else(|| {
                                    format!(
                                        "no resolution rung matched {:?} reference {:?} in {} family {:?}{}",
                                        reference.kind,
                                        name,
                                        ext.file_path,
                                        family,
                                        if type_parameter_doubt {
                                            ": possibly a type parameter"
                                        } else {
                                            ""
                                        }
                                    )
                                }),
                        }),
                        class: go_ref_class.or(csharp_ref_class).unwrap_or(class),
                        receiver: reference.receiver_expr.clone(),
                        site: Some(SiteBytes::of(&reference.span)),
                    });
        }

        // Resolve routes
        for route in &ext.routes {
            // The route's node identity, not a bare "VERB /path"
            // label. `ExtractedRoute::node_id` owns the shape so the
            // graph export can emit a node under the same id; an edge
            // whose source names no node leaves every route consumer
            // reading an empty graph.
            let route_source = route.node_id(&ext.file_path);

            // Middleware first in the loop body only because the
            // handler arm ends in `continue`s; neither depends on the
            // other. Each named entry binds through the handler's
            // ladder to a `Registers` edge, or is recorded as not
            // binding — the same Class A rule: an unbound middleware
            // must not look like a route that registers none.
            for entry in route.middleware.iter().flatten() {
                // An anonymous entry — an arrow function, a `func`
                // literal — names nothing. The route node lists it by
                // expression; there is no symbol to bind or miss.
                if entry.name.is_empty() {
                    continue;
                }
                // A package's middleware — `cors()`, chi's
                // `middleware.Logger`, `express.json()` — is outside
                // the repository, and the file's own import says so.
                // Classified `External`, which the dead-code namesake
                // veto ignores, rather than left to a global name
                // lookup that would bind it to whatever repository
                // symbol shares its name.
                let binding = entry.qualifier.as_deref().unwrap_or(&entry.name);
                if let Some(module) = self
                    .external_imports
                    .get(&ext.file_path)
                    .and_then(|imports| imports.get(binding))
                {
                    unresolved.push(UnresolvedReference {
                        source_file: ext.file_path.clone(),
                        source_symbol: route_source.clone(),
                        callee_name: entry.name.clone(),
                        kind: UnresolvedKind::Route,
                        resolution: Arc::new(Resolution::Unresolved {
                            reason: format!(
                                "route middleware {:?} in {} comes from external \
                                         module {module:?}",
                                entry.expression, ext.file_path
                            ),
                        }),
                        class: UnresolvedClass::External {
                            module: module.clone(),
                        },
                        receiver: entry.qualifier.clone(),
                        site: None,
                    });
                    continue;
                }
                match self.bind_route_reference(
                    ext,
                    family,
                    &entry.name,
                    entry.qualifier.as_deref(),
                ) {
                    Ok((target_f, resolution)) => {
                        let target_symbol = self.qualified_for(&target_f, &entry.name);
                        edges.push(ResolvedEdge::resolved(
                            ext.file_path.clone(),
                            target_f,
                            route_source.clone(),
                            target_symbol,
                            EdgeKind::Registers,
                            Arc::new(resolution),
                            Some(format!("{}:{}", route.framework, entry.scope.label())),
                        ));
                    }
                    Err(candidate_count) => unresolved.push(UnresolvedReference {
                        source_file: ext.file_path.clone(),
                        source_symbol: route_source.clone(),
                        callee_name: entry.name.clone(),
                        kind: UnresolvedKind::Route,
                        resolution: Arc::new(Resolution::Unresolved {
                            reason: format!(
                                "route middleware {:?} in {} bound to none of {} \
                                         same-family candidates",
                                entry.expression, ext.file_path, candidate_count
                            ),
                        }),
                        class: UnresolvedClass::Unresolved,
                        receiver: entry.qualifier.clone(),
                        site: None,
                    }),
                }
            }

            // A function literal written at the registration (Go's
            // `mux.HandleFunc("/x", func(w, r) {…})`) has no symbol of
            // its own: its body is the enclosing function's code, the
            // same folding every call inside it already gets, so that
            // function handles the route. Innermost, so a method is
            // named rather than the file. One registered outside every
            // function has no such owner and binds nothing.
            if route.handler_name.is_empty() && route.handler_inline {
                let enclosing = ext
                    .symbols
                    .iter()
                    .filter(|s| {
                        matches!(s.kind, SymbolKind::Function | SymbolKind::Method)
                            && s.span.start_byte <= route.span.start_byte
                            && route.span.end_byte <= s.span.end_byte
                    })
                    .min_by_key(|s| s.span.end_byte - s.span.start_byte);
                if let Some(enclosing) = enclosing {
                    edges.push(ResolvedEdge::resolved(
                        ext.file_path.clone(),
                        ext.file_path.clone(),
                        route_source,
                        enclosing.qualified_name.clone(),
                        EdgeKind::HandlesRoute,
                        Arc::new(Resolution::SameFile {
                            target_symbol: enclosing.name.clone(),
                            target_file: ext.file_path.clone(),
                        }),
                        Some(route.framework.clone()),
                    ));
                }
                continue;
            }
            // Any other anonymous handler — an Express arrow function —
            // has no name to resolve, so there is nothing to bind and
            // nothing to report. Every other route names a handler, and
            // either binds it or fails to.
            if route.handler_name.is_empty() {
                continue;
            }
            let handler_qualifier = if family == LangFamily::Python {
                let next_route_start = ext
                    .routes
                    .iter()
                    .filter(|other| other.span.start_byte > route.span.start_byte)
                    .map(|other| other.span.start_byte)
                    .min();
                let route_enclosing = ext
                    .symbols
                    .iter()
                    .filter(|s| {
                        matches!(s.kind, SymbolKind::Function | SymbolKind::Method)
                            && s.span.start_byte <= route.span.start_byte
                            && route.span.end_byte <= s.span.end_byte
                    })
                    .min_by_key(|s| s.span.end_byte - s.span.start_byte)
                    .map(|s| s.qualified_name.as_str());
                ext.references
                    .iter()
                    .filter(|r| {
                        r.name == route.handler_name
                            && r.span.start_byte >= route.span.start_byte
                            && next_route_start.is_none_or(|next| r.span.start_byte < next)
                            && r.enclosing_symbol.as_deref() == route_enclosing
                    })
                    .min_by_key(|r| r.span.start_byte)
                    .and_then(|r| r.receiver_expr.as_deref())
                    .filter(|recv| !recv.is_empty())
            } else {
                None
            };
            let route_target =
                self.bind_route_reference(ext, family, &route.handler_name, handler_qualifier);
            let (target_f, resolution) = match route_target {
                Ok(bound) => bound,
                Err(candidate_count) => {
                    // Class A. A route whose handler did not bind used to
                    // produce no edge and no record, byte-identical to a
                    // route with no named handler at all. `HandlesRoute` is
                    // what tells liveness a handler is reached from outside
                    // the call graph, so both candidates of an ambiguous
                    // bind were then reported dead with nothing saying the
                    // route had been checked and had failed.
                    //
                    // The candidate count is carried so ambiguity is
                    // distinguishable from absence: 0 means no file declares
                    // the name, 2 means the resolver refused to guess.
                    unresolved.push(UnresolvedReference {
                        source_file: ext.file_path.clone(),
                        source_symbol: route_source,
                        callee_name: route.handler_name.clone(),
                        kind: UnresolvedKind::Route,
                        resolution: Arc::new(Resolution::Unresolved {
                            reason: format!(
                                "route handler {:?} in {} bound to none of {} \
                                     same-family candidates",
                                route.handler_name, ext.file_path, candidate_count
                            ),
                        }),
                        class: UnresolvedClass::Unresolved,
                        receiver: handler_qualifier.map(str::to_string),
                        site: None,
                    });
                    continue;
                }
            };
            // The handler by its graph identity, the way every
            // other edge kind names its target. `route.handler_name`
            // is the bare name the source wrote, which matches no node
            // and left this edge dangling at both ends.
            //
            // Liveness is unaffected, and that is checked rather than
            // assumed: `called_symbols` inserts both the full target
            // and its `rsplit("::")` tail, so a routed handler stays
            // reached under either spelling.
            let target_symbol = resolution
                .target()
                .map(|(_, sym)| self.qualified_for(&target_f, sym))
                .unwrap_or_else(|| self.qualified_for(&target_f, &route.handler_name));
            edges.push(ResolvedEdge::resolved(
                ext.file_path.clone(),
                target_f,
                route_source,
                target_symbol,
                EdgeKind::HandlesRoute,
                Arc::new(resolution),
                Some(route.framework.clone()),
            ));
        }
        if !ext.dynamic_dispatch.is_empty() {
            self.resolve_dynamic_dispatches(ext, &mut edges, &mut unresolved);
        }
        // Record inert-value post-pass dependencies for every `Calls`
        // edge so a target flipping inert <-> callable invalidates this
        // file's cached resolution.
        for edge in &edges {
            if edge.edge_kind == EdgeKind::Calls {
                let _ = self.inert_values.contains(edge.target_symbol.as_str());
            }
        }
        let index_deps: Vec<(u64, u64)> = dep_guard
            .finish_sorted()
            .into_iter()
            .map(|bucket_id| (bucket_id, self.bucket_fingerprint(bucket_id)))
            .collect();
        Ok((edges, unresolved, package_groups, index_deps))
    }
}

fn edges_equal(left: &ResolvedEdge, right: &ResolvedEdge) -> bool {
    left.source_file == right.source_file
        && left.source_symbol == right.source_symbol
        && left.target_file == right.target_file
        && left.target_symbol == right.target_symbol
        && left.edge_kind == right.edge_kind
        && left.confidence == right.confidence
        && left.resolution == right.resolution
        && left.details == right.details
}

fn merge_sorted_edges(
    mut left: impl Iterator<Item = ResolvedEdge>,
    mut right: impl Iterator<Item = ResolvedEdge>,
) -> Vec<ResolvedEdge> {
    let (l_hint, _) = left.size_hint();
    let (r_hint, _) = right.size_hint();
    let mut out = Vec::with_capacity(l_hint.saturating_add(r_hint));
    let mut l_next = left.next();
    let mut r_next = right.next();
    let mut push_dedup = |edge: ResolvedEdge| {
        if out.last().is_some_and(|prev| edges_equal(prev, &edge)) {
            return;
        }
        out.push(edge);
    };
    while let (Some(l), Some(r)) = (&l_next, &r_next) {
        if edge_order(l, r) != std::cmp::Ordering::Greater {
            let item = l_next.take().unwrap();
            l_next = left.next();
            push_dedup(item);
        } else {
            let item = r_next.take().unwrap();
            r_next = right.next();
            push_dedup(item);
        }
    }
    if let Some(item) = l_next {
        push_dedup(item);
        for item in left {
            push_dedup(item);
        }
    }
    if let Some(item) = r_next {
        push_dedup(item);
        for item in right {
            push_dedup(item);
        }
    }
    out
}

fn merge_sorted_unresolved(
    mut left: impl Iterator<Item = UnresolvedReference>,
    mut right: impl Iterator<Item = UnresolvedReference>,
) -> Vec<UnresolvedReference> {
    let (l_hint, _) = left.size_hint();
    let (r_hint, _) = right.size_hint();
    let mut out = Vec::with_capacity(l_hint.saturating_add(r_hint));
    let mut l_next = left.next();
    let mut r_next = right.next();
    while let (Some(l), Some(r)) = (&l_next, &r_next) {
        if unresolved_order(l, r) != std::cmp::Ordering::Greater {
            out.push(l_next.take().unwrap());
            l_next = left.next();
        } else {
            out.push(r_next.take().unwrap());
            r_next = right.next();
        }
    }
    if let Some(item) = l_next {
        out.push(item);
        out.extend(left);
    }
    if let Some(item) = r_next {
        out.push(item);
        out.extend(right);
    }
    out
}

/// Sorts `resolve_pass`'s edges into emission order. The one call production
/// makes, so the tests in `parallel_sort_tests` exercise it rather than a copy:
/// a switch to an unstable sort here is what they catch.
pub(super) fn sort_edges(edges: &mut [ResolvedEdge]) {
    edges.par_sort_by(edge_order);
}

/// Sorts `resolve_pass`'s unresolved ledger into emission order; see
/// [`sort_edges`].
pub fn sort_unresolved(unresolved: &mut [UnresolvedReference]) {
    unresolved.par_sort_by(unresolved_order);
}

/// Stably sorts a single file's unresolved references into canonical emission order.
pub fn sort_file_unresolved(unresolved: &mut [UnresolvedReference]) {
    unresolved.sort_by(unresolved_order);
}

/// The emission order of `resolve_pass`'s edges (R4).
///
/// Named so the tie-order pin in `parallel_sort_tests` sorts with the very function
/// production does. The caller uses `par_sort_by`, which is a *stable* merge
/// sort, so rows this comparator calls equal keep their input order exactly as
/// `sort_by` kept them; never switch the caller to an unstable sort.
///
/// Same total order as the tuple form this replaces, evaluated lazily.
/// Building a tuple constructs every element up front, so all four `format!`
/// calls ran on *every* comparison even though tuple comparison short-circuits
/// at the first difference — and the two costly keys are 5th and 7th, reached
/// only when the four string keys ahead of them tie. Formatting a `Resolution`
/// also serializes its whole candidate list. Measured: this sort was 113.5 s of
/// a 130 s build over ~1.06 M pre-dedup edges. `then_with` defers each key
/// until the preceding ones compare equal, which keeps the ordering identical
/// — verified by an edge-ordinal digest over a 4,742-file corpus before and
/// after.
pub(super) fn edge_order(left: &ResolvedEdge, right: &ResolvedEdge) -> std::cmp::Ordering {
    left.source_file
        .cmp(&right.source_file)
        .then_with(|| left.source_symbol.cmp(&right.source_symbol))
        .then_with(|| left.target_file.cmp(&right.target_file))
        .then_with(|| left.target_symbol.cmp(&right.target_symbol))
        .then_with(|| format!("{:?}", left.edge_kind).cmp(&format!("{:?}", right.edge_kind)))
        .then_with(|| {
            left.confidence
                .0
                .to_bits()
                .cmp(&right.confidence.0.to_bits())
        })
        .then_with(|| format!("{:?}", left.resolution).cmp(&format!("{:?}", right.resolution)))
        .then_with(|| left.details.cmp(&right.details))
}

/// The emission order of `resolve_pass`'s unresolved ledger (R4).
///
/// Deliberately not total: rows equal on `(source_file, source_symbol,
/// callee_name)` but differing in kind, receiver or reason tie, and their
/// relative order is output. That is why the caller must stay on a stable sort.
pub(super) fn unresolved_order(
    left: &UnresolvedReference,
    right: &UnresolvedReference,
) -> std::cmp::Ordering {
    (&left.source_file, &left.source_symbol, &left.callee_name).cmp(&(
        &right.source_file,
        &right.source_symbol,
        &right.callee_name,
    ))
}
