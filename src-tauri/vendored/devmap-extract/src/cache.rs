#[cfg(feature = "parse")]
use crate::model::Extraction;
use crate::model::ParseOutcome;

/// Analyzer version baked into cache keys (S14 / X7 admission contract).
pub const ANALYZER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Bump whenever serialized extraction semantics change independently of the
/// package version. This prevents older, valid JSON from silently omitting
/// newly authoritative fields.
/// v7: Go methods are `file::Type.name`, Name/Type references are extracted,
/// and Go import aliases are recorded. A v6 payload would omit those uses and
/// resurrect false-dead methods.
/// v8: `wiring` carries symbol-scoped `RuntimeEntryPoint`/`StructuralExempt`
/// annotations, and JS/TS class methods report `is_exported` from their
/// enclosing class. A v7 payload has neither, so reusing one would resurrect
/// every runtime/framework/harness entry point as confidently dead.
/// v9: Go extractions carry `go_interface_methods` and `go_method_params` so a
/// method implementing an interface declared in another file of the same package
/// can be exempted. A v8 payload has neither, so reusing one would resurrect
/// every cross-file Go interface implementation as confidently dead.
/// v10: Go callables report their receiver type, so `caller_symbol` and a
/// receiver binding's `enclosing_symbol` are `file::Type.method` rather than the
/// bare `file::method`, and the receiver binding is scoped to its own method. A
/// v9 payload cannot distinguish two types' same-named methods, which is what
/// let their receiver bindings collide and resolve `s.method()` to the wrong
/// type at full confidence (SC9).
/// v11: Rust method calls record the method as `callee_name` with the receiver
/// in `receiver_expr` instead of the whole dotted chain, and Rust/Go parameters
/// contribute `name -> declared type` bindings. A v10 payload has neither, so
/// reusing one leaves every Rust method call unresolvable and every
/// typed-parameter receiver unbound (SC12).
/// v12: Rust `impl Trait for Type` methods are qualified by the TYPE, and a
/// trait's bare method signatures are extracted as symbols in their own right.
/// A v11 payload gives every implementor of a trait the same qualified name and
/// omits the trait's declared surface entirely, so reusing one restores a broken
/// graph join key (SC11/SC6b).
/// v13: calls hidden inside Rust macro bodies are recovered, and definitions
/// nested inside a function body are qualified by that function rather than by
/// the file. A v12 payload omits every macro-borne call and collapses N
/// same-named local definitions into one identity (SC13/SC14).
/// v16: JSX intrinsic host elements (`<div/>`) no longer emit call edges, and a
/// Go composite literal's type is unwrapped to the named type it constructs
/// (`[]*Foo{}` references `Foo`, `[]string{}` references nothing). A v15 payload
/// carries both classes of phantom call, which no symbol can ever match (SC17).
/// v17: a parameter whose declared type is written with a module qualifier
/// (`*testing.T`, `&reqwest::Client`) emits a `TypeQualifier` reference naming
/// that module. A v16 payload has none, so every method on an externally-typed
/// receiver is misreported as an unexplained failure instead of external (SC25).
/// v18: a Rust path call (`MyType::create()`, `std::fs::write()`) splits into
/// callee + path receiver instead of recording the whole path as the callee; a
/// call wrapped in `await`/parens unwraps to its real callee; and a JSX member
/// tag (`<motion.div/>`) splits into receiver + property. A v17 payload records
/// all three as single unjoinable names, which is 11,847 phantom callees (SC26).
/// v19: turbofish type arguments are stripped from a callee (`row.get::<_, T>`
/// becomes `get` on `row`), and an immediately-invoked function literal emits no
/// call at all instead of its own source text. A v18 payload carries both as
/// callee names nothing can ever match (SC26b).
/// v20: a Metal file whose only parse errors are its own declaration qualifiers
/// (`kernel`, `vertex`, `fragment`, `device`, `constant`, `threadgroup`, …),
/// an address-space cast, or an atomic in an address space reports `Clean`
/// instead of `Partial`; and a `kernel`/`vertex`/`fragment` entry point carries
/// a `RuntimeEntryPoint` wiring annotation naming the host dispatch that
/// reaches it. Measured on 55 real `.metal` files: 54 of 55 `Partial` with
/// 2,584 error ranges becomes 0 and 0, with the declaration count unchanged at
/// 287, and 240 entry points annotated where there were none. A v19 payload
/// marks every Metal file permanently degraded — which arms
/// `overlaps_parse_error` to exempt every shader from dead-code analysis and
/// makes a real grammar regression invisible against that background — and
/// records no evidence at all distinguishing an entry point from a private
/// helper (SC19).
/// v21: a C-family declaration no longer emits a `Name` reference to the name it
/// declares. C, C++, Objective-C, CUDA and Metal name a declaration through a
/// `declarator` chain rather than a `name` field, so `is_defining_name` treated
/// every function's own identifier as a use; the resulting
/// `file -> file::symbol` `References` edge is not one of the structural kinds
/// `analyze_liveness` skips, so it counted as a call and no C-family symbol
/// could ever be `!is_called`. Measured on 47 `.c`, 36 `.h` and 16 `.metal`
/// files (46,988 lines): self-referencing `References` edges **716 -> 104**, all
/// 104 survivors genuine (static functions installed into extension vtables),
/// non-self `References` unchanged at 4, symbol count unchanged at 1,095, and
/// uncalled-symbol rows 228 -> 808. A v20 payload carries the self-references
/// that silently disable dead-code detection for the whole C family.
/// v22: two independent changes to extraction semantics land together.
/// (a) SC31 gives the C family a call graph — `call_expression`,
/// `new_expression` and ObjC `message_expression` are extracted where the
/// generic arm previously emitted declarations only (0 -> 1,828 `Calls` on 183
/// first-party files; 0 -> 154,107 on 9,082 LibTorch headers), C-family
/// identity gets a single canonical owner so an out-of-line `int S::m()` and
/// its in-class declaration agree, and export defaults to header evidence
/// rather than a leading-underscore guess (1,393/1,464 symbols reported
/// exported -> 270/1,362).
/// (b) SC32 removes the last text fallbacks from callee naming and emits Python
/// re-export aliases as symbols (non-identifier callee names 216 -> 0; nodes
/// +289, edges +514, `scope_locals` added to the serialized payload).
/// A v21 payload predates both: it would resurrect a C family with no calls and
/// a callee named by its own source text, and it carries no `scope_locals`, so
/// every `LocalBinding` classification would silently revert to `Unresolved`.
/// v23: function-like macros (`preproc_function_def`) are emitted as C-family
/// `Function` symbols. SC31 made the gap observable rather than creating it —
/// once C-family calls are extracted, `ACTIONS(1)` is a recorded call whose
/// `#define` target was never emitted, and on this repository that asymmetry
/// alone put 13,630 rows into the defect tier (7,372 `ACTIONS` in one generated
/// `parser.c` table). Object-like `preproc_def` stays out: it is a constant,
/// never a callee. A v22 payload carries calls to macro targets that do not
/// exist, which is the SC18/SC30 signal being drowned by its own new coverage.
/// v24: eleven languages gain call extraction (SC34) — Ruby, PHP, Swift, Scala,
/// Lua, Luau, R, Java, C#, Kotlin and Dart. Five of those (Ruby, Swift, PHP,
/// Scala, Lua) were measured recovering calls under the Python implementation
/// this port replaces and so were migration regressions; the rest are new
/// capability neither engine had. Measured on real code: Kotlin 0 -> 91,149
/// calls over 1,361 first-party files, Java 0 -> 3,622, Ruby 0 -> 97, PHP
/// 0 -> 65, all at 0 orphaned call edges. A v23 payload carries an empty
/// `calls`/`references` list for every file in those languages, so a cached
/// build would resurrect the blackout with no signal that it had.
/// v25: the declaration path becomes per-language (`langdecl`), the way call
/// extraction already was. Swift and Kotlin visibility is read from the
/// declaration's own modifier list instead of from a substring scan of its whole
/// subtree, so `is_exported` stops being a guess and dead-code analysis becomes
/// answerable for both; Swift `extension Person` stops emitting a second
/// `Person` node; Swift and Kotlin enums and Kotlin interfaces get their real
/// `SymbolKind`; a Kotlin `fun Person.extra()` keeps its receiver; Dart emits
/// function, method and named-constructor symbols for the first time; and an R
/// function is named after the variable it is bound to rather than after the
/// `function` keyword. Entry-point and structural exemptions are emitted
/// alongside, because reading visibility is what first made a symbol capable of
/// being reported dead. A v24 payload carries the old identities: duplicate
/// Swift type nodes, bare Kotlin extension names, no Dart callables, three R
/// functions sharing the name `function`, and an `is_exported` that says nothing
/// — every one of which is a join key or a dead-code verdict, so reusing it
/// would silently restore the defects this version fixes.
/// v26 adds tier-2 declaration recovery: a file whose language has no linked
/// grammar now contributes pattern-matched symbols instead of nothing, and is
/// marked `ExtractionEngine::RegexFallback` / `ParseOutcome::Fallback` so a
/// consumer can tell a matched symbol from a parsed one. A v25 payload for such
/// a file carries an empty symbol list under a real content hash, so reusing it
/// would leave every `.proto`, `.ps1` and `.vb` in the tree permanently
/// invisible while looking freshly indexed.
/// v27 adds `body_signature`: a Type-1 and Type-2 hash of each symbol body,
/// computed from the parse tree. A v26 payload has the field absent, which
/// `serde(default)` reads back as `None` — and `None` means "no signature was
/// computed", which is exactly what a clone report would then conclude about
/// every cached file. Without the bump the first incremental build after this
/// change would report clones found only among the handful of files that
/// happened to be edited, and report it as a whole-repository answer.
/// v28 splits `ExtractionEngine::NotApplicable` out of `Unavailable` (K5): a
/// prose or data format has no grammar *by design*, and a `.proto` this build
/// cannot parse is a gap in coverage. Both were `Unavailable` before, so a v27
/// payload cannot say which it is — and `Extraction::is_parse_failure` asks
/// exactly that. Reusing v27 rows would keep reporting every Markdown file in
/// the repository as a parse failure while the classifier that stops doing so
/// sits right beside them.
/// v29 moves the fallback scan's truncation count out of `diagnostics` and into
/// the `ParseOutcome::Fallback` reason. `for_durable_store` clears
/// `diagnostics` before the payload reaches `generation_files.extraction_json`
/// and this cache, and nothing in the workspace reads that field in production,
/// so a v28 row for a 2,500-declaration file says "2000 declaration(s)
/// recovered by pattern" with no trace of the 500 that were dropped. Reusing
/// those rows would keep serving a prefix under a reason that reads as a set.
/// v31 moves the notebook cell cap and the unlocatable-symbol count out of
/// `diagnostics` and into the `ParseOutcome::Fallback` reason, for exactly the
/// reason v29 did it for the pattern scanner: `for_durable_store` clears
/// `diagnostics`, so a v29 row for a 6,000-cell notebook says `Clean` with no
/// trace of the 1,000 cells never read. It also adds the pattern scanner's
/// `skipped_long_lines` to that reason — a v29 row for a file with an
/// over-long declaration line reports only what it kept. Reusing either would
/// keep serving a prefix under an outcome that reads as a set.
/// v31 also reads the `<script>` blocks of Svelte, Vue, Astro and Liquid files
/// (`crate::embedded`). A v29 payload for any of those four is the outer
/// grammar's answer alone: one `File` node, no imports, no calls, no exports,
/// under `ParseOutcome::Clean` — a complete-looking result over a file whose
/// entire code half was never read. Reusing those rows would leave every
/// component in the tree permanently symbol-less while looking freshly indexed,
/// and would keep reporting `Clean` for a block that fails to parse.
/// Both landed independently as "v30"; the merged tree carries both
/// behaviours, so it is v31. A single bump covering two changes is
/// correct — the version answers "may a stored row be reused?", and
/// either change on its own already answers no.
/// v32 adds two things to the payload that a v31 row cannot contain, and by
/// the same rule either one on its own already answers no:
///
/// * **Heritage references (W1.2).** `heritage.rs` pushes
///   `ReferenceKind::Heritage` and `HeritageInterface` for `extends` /
///   `implements` / `impl … for` across fifteen languages, which the resolver
///   turns into `Extends` and `Implements` edges. A v31 row has none of them,
///   so every subtype relation in a cached file is simply absent — and a
///   polymorphic override reached only through its base type then reads as
///   uncalled, which is a delete-this verdict built on an edge that was never
///   extracted.
/// * **Wiring annotations (W3.3).** `WiringKind::AllowUnwired` records the
///   author's explicit `devcouncil: allow-unwired` declaration and
///   `WiringKind::DynamicImport` records the file forms an `importlib`,
///   `import('./x')` or worker-URL reference names. A v31 row carries neither,
///   so a cached file that declares itself intentionally unwired is reported
///   unwired anyway, and a lazily imported module stays invisible to the
///   liveness join.
///
/// Both are additive to the payload, which is exactly why the bump is
/// necessary: nothing about a v31 row *looks* stale, so without it a warm cache
/// serves a complete-looking extraction with the new evidence silently missing.
/// v33 adds `imports` for nineteen grammar keys that had none (W0.3 move 2):
/// the whole C family, the JVM family, Dart, PHP, Ruby, Lua, Luau, R, Nix,
/// Pascal, Solidity, Erlang, CFML and HCL. Before it the extractor had five
/// `imports.push` sites in total and no `#include` handler anywhere, so a v32
/// row for any file in those languages carries an **empty** import list — not a
/// partial one, and not one marked incomplete.
///
/// That is the worst shape a stale row can have here, because the consumer is
/// `unwired_candidates`, whose whole question is whether an inbound `Imports`
/// edge exists. A reused v32 row answers "nothing imports this file" with the
/// full confidence of a fresh extraction, for every header, every Java class
/// and every Terraform module in a warm cache — a delete-this verdict resting
/// on evidence that was never collected. The capability bit moved in the same
/// change, so the coverage machinery would no longer even charge the file as
/// import-blind: it would look examined and be blind.
///
/// v33 also adds `WiringKind::TargetRoot` for Cargo target roots — crate roots,
/// build scripts, `bin/`, `examples/` and `benches/` — which a v32 row cannot
/// carry either, and which decides whether a file is an entry root. One bump
/// covers both for the reason the v31 note records: the version answers "may a
/// stored row be reused?", and either change on its own already answers no.
///
/// v33 stops parsing minified bundles (`wiring::is_minified_bundle`) and
/// reports them `ParseOutcome::Skipped`. Every v32 row for such a file is one
/// of the three answers the coin flip produced — `Clean` with several hundred
/// mangled symbols, `Partial`, or `Failed` with a budget reason — and each is a
/// claim this build no longer makes. The `Clean` rows are the reason the bump
/// is not optional: they are cache-admitted, they look freshly indexed, and
/// they would keep publishing a minifier's `t`, `e` and `n` as declarations of
/// the repository long after the extractor stopped producing them.
///
/// v34 (X40) changes the payload in two ways, both of which a v33 row gets
/// wrong rather than merely misses. `scope_locals` now carries a callable's
/// **type parameters**, so a v33 row asserts that `read<T>` binds no `T` — the
/// classifier reads that set as complete and files the generic in the tier
/// reserved for probable defects. And `references` no longer carries the
/// inferred-type placeholder `_`, so a v33 row still holds one reference per
/// turbofish argument, each of which resolves to nothing by construction.
/// Reusing either would leave a warm cache reporting the old classification
/// with no sign that it is the old one.
///
/// v35 (X41) changes what a Rust `use` statement contributes. A v34 row for a
/// `.rs` file carries one import per statement whose `module_specifier` is the
/// statement's own source text (`"tree_sitter::{Language, Node, Parser}"`) and
/// whose `imported_names` is empty — a specifier that matches no file and binds
/// no name. The rows are not merely thinner: they are the shape that made every
/// `.rs` file in a warm cache report zero `Imports` edges and zero `External`
/// classifications while looking completely indexed.
///
/// v36 (X44) changes what `receiver_expr` means, on calls and on references
/// alike. A v35 row carries `get_node_text` of the receiver node, whole: the
/// entire left-hand expression of a chained call, newlines included — 13,387
/// such rows on this repository, 4,973 of them multi-line, the longest 38,644
/// characters. A v36 row carries the receiver's *identity* — the callee name of
/// an inner call, a bounded dotted path otherwise. That is a different string
/// for the same source, so mixing generations would put two spellings of one
/// receiver in one ledger and split every grouping over it without saying so.
///
/// v37 (K) changes which wiring annotations a file carries, and a v36 row
/// carries the old answers with nothing about it looking stale — the shape the
/// v31 note calls the reason a bump is not optional. A wiring annotation is an
/// *exemption*: reusing a stale one either hides a real finding or publishes a
/// delete-this verdict about code a framework reaches.
///
/// * `is_test_path` no longer returns early on the `/src/test/` and
///   `/src/androidTest/` layouts, so a dotfile there is no longer annotated
///   `TestFile` — a v36 row exempts every one of them from liveness.
/// * `is_wiring_decorator` matches a dotted hint as a prefix and a bare hint as
///   a whole segment instead of as a substring, so a v36 row can carry a
///   `FrameworkDecorator` for `@multitask` or `@preregister` — and that
///   annotation exempts every symbol in its file.
/// * `is_generated_path` gains `*_pb2_grpc.pyi` and requires `.go` after
///   `zz_generated`, so a v36 row is wrong in both directions: missing a
///   `GeneratedFile` on a gRPC type stub, and carrying one on a `.txt`.
/// * `WiringKind::ConfigEntryPoint` is new. A v36 `pyproject.toml` row carries
///   only the file-scoped `ScriptEntry`, so every console-script entry
///   function stays a dead-symbol candidate at the `extracted` tier —
///   a confident proposal to delete a program's entry point.
///
/// Each on its own already answers "no" to "may a stored row be reused?", by
/// the rule the v31 note records. All four are the sharpest shape of stale:
/// they change an *exemption*, so a reused row either hides a real finding or
/// publishes a delete-this verdict about code a framework reaches, and nothing
/// about the row looks old.
///
/// v39 adds Swift `import` (including `@testable` and kinded
/// `import struct Foundation.Date`) and shell `source` / `.` whose specifier
/// is a word that names a file. v33 covered nineteen grammar keys and did not
/// include either language, so a v38 row for a `.swift` file still carries an
/// **empty** import list — the same worst shape v33 named. The capability bit
/// moved in the same change, so `unwired_candidates` no longer charges the
/// file import-blind: it looks examined and is blind. `classify_unresolved`
/// cannot mark Foundation / XCTest names External without the import, so
/// `devmap dead` sets `walk_incomplete` over tens of thousands of SDK sites
/// that mean "the file imported Foundation", not "the graph is incomplete".
/// Measured on MarkDev against a warm v38 cache: 288 files reused, status
/// still reported `swift has no import extractor` for 219 files, and 28,207
/// of 39,870 unresolved sites stayed unexplained.
///
/// v39 also refuses `defer { }` as a callee. A v38 Swift row records those as
/// unresolved sites named `defer`, which is "the file uses defer", not a
/// missing function.
///
/// v40 changes two Swift identities a v39 row asserts as complete. A nested
/// enum's qualified name is now the full owner path
/// (`Workspace.ActiveSaveRequest.CancellationDisposition`), not the shallow
/// parent (`ActiveSaveRequest.CancellationDisposition`) — a v39 row cannot
/// join a Type reference attributed to the nested class, so a live field type
/// is confident-dead. And a Swift parameter's Type reference now carries
/// `assigned_to` for the parameter name (`reader: Reader` binds `reader`). A
/// v39 row leaves that empty, so `reader.read()` cannot dispatch on `Reader`
/// and falls to AmbiguousGlobal the moment a second type also declares `read`
/// — the MarkDev save/highlight shape, reported as examined and empty.
/// v41 records Svelte/Vue/HTML dynamic wiring the v40 row never saw:
/// `import('./CloneModal.svelte')` as an Import, HTML `src=` / `from` as
/// DynamicImport forms, `package.json` script CLIs, JS/TS TargetRoot for
/// `src/main.ts` / Vite configs / `scripts/`, and template `{handler}` as a
/// Call. A warm v40 cache keeps those files unwired and those handlers
/// confident-dead.
///
/// v42 parses non-identifier template expressions as the embedded script
/// language, so `onclick={() => copyText(name)}` is a Call to `copyText`
/// rather than opaque text. A v41 row still reports those handlers dead.
///
/// v43 publishes methods on objects an exported factory returns, treats
/// Vite/Rollup plugin methods as RuntimeEntryPoints, and vendors
/// `src-tauri/framework/`. A v42 row still reports `createPacedQueue.has` dead
/// and Tauri's copied tao/wry sources as unwired first-party files.
///
/// v44 carries the file-liveness annotations: `ScriptEntry` from a shebang,
/// `PackageMarker`, `ToolConfig`, `AmbientDeclaration` and `Fixture`, and it
/// moves `*.d.ts` and `*.config.*` off `TargetRoot`. A warm v43 row has none of
/// them, so every `__init__.py`, every shebang script, every `testdata/**` file
/// and every tool config in it stays an unwired candidate — which is exactly
/// the finding this version exists to withdraw.
///
/// v45 records `Foo<T>` as a Type use of `Foo`. A v44 row still reports a
/// type alias used only as a generic constructor confidently dead.
///
/// v46 records the enclosing callable as `parent_symbol` of a nested
/// `const walk = () => {}`. A v45 row parents those arrows on the file, so
/// `walk()` inside `collapseAll` cannot join to `collapseAll.walk`.
/// v47 refuses malformed notebook code cells instead of silently discarding
/// their contents and keeps the cell-cap verdict when the parsed prefix has
/// only prose. All notebook source spans now map decoded code to the original
/// JSON, and lexical bindings, exports and symbol wiring survive projection.
/// A v46 row can claim Clean for a notebook it did not read, point into prose
/// copies or metadata, drop Unicode-escaped declarations and omit bindings.
/// Notebook cells now parse independently under one shared budget; a v46 row
/// can invent a function that spans execution units. Python empty required
/// suites also report Partial instead of inheriting the grammar's Clean bit.
///
/// v48 extends every `LocalBinding` with optional `declared_type` and
/// `initializer`, and fills those fields from facts the extractor already
/// collected (typed parameters / `let x: T`, simple construction shapes such
/// as `T::new` / `factory()`, Go/Rust field types). It also emits Go
/// `field_declaration` Type references with `assigned_to` (the gap that left
/// `w.Priority.valid()` untyped), strengthens Python `isinstance` / annotation
/// Type uses, and records Svelte `$state` / `$derived` / `$effect` as Call
/// sites so resolve's HostGlobal table can classify them. A v47 row has none
/// of the new binding fields and no Go field Type edges, so a warm cache would
/// keep serving receiver-dispatch failures that look freshly examined.
///
/// v49 records `dsl.Matcher` Go parameters as `RuntimeEntryPoint` wiring so
/// ruleguard rules are not confident-dead. A v48 row has no such annotation.
///
/// v50 invalidates generations whose attribution classification preceded the
/// import/local-binding precedence and Rust `self` receiver fixes. This key
/// also gates the unchanged-source shortcut before resolution: a resolver
/// semantics change must invalidate it even when extraction bytes are stable.
///
/// v51 invalidates classifications that omitted exact receiver-binding facts
/// for captured values. An unchanged v50 generation may still explain a local
/// parameter named `Math` as a runtime global, even after the resolver is fixed.
///
/// v52 drops the second `Name` reference a call's own callee already accounts
/// for — see `treesitter::drop_duplicate_callee_names`. Eleven of the twenty
/// languages with a call extractor were measured emitting one, and a v51 row
/// still carries it, so a warm cache would keep reporting a Rust method call as two
/// attribution sites and filing the second as a failure even where the first
/// resolved. It also invalidates the classification of a **prelude-type
/// receiver**: `Vec::new()` is a language type, not a value whose type went
/// uninferred, and an unchanged v51 generation keeps the older tier even
/// though no extraction byte moved — the same reason v50 gates the
/// unchanged-source shortcut ahead of resolution.
///
/// v53 reduces a receiver past a leading `&`, `*` or `!` when what follows is a
/// plain path — see `treesitter::strip_prefix_operators`. A v52 row records
/// `*path` and `!Self`, whose leftmost *segment* is an operator, so the binding
/// that would have typed the receiver is invisible to both the classifier and
/// the receiver-type rung.
///
/// v54 reads a declared field's type in every grammar that declares one, not
/// just Rust and Go — see `langfields`. A v53 generation holds no `Type`
/// reference for a Swift, Kotlin, TypeScript, Java, C#, Python, PHP, Scala,
/// Dart, Objective-C, C, C++, Solidity or Pascal field, so every receiver typed
/// only by one stays `UninferredReceiver` until the file is re-extracted.
///
/// v55 resolves a Rust call receiver of exactly `super` against the inline
/// module it is written inside — see `treesitter::rust_absorb_inline_super`. A
/// v54 row records `super` for both `mod tests { super::f() }` and a file-level
/// `super::f()`, which are different modules, so the resolver could only refuse
/// both. Every `super::`-qualified call to a file-level function therefore had
/// no target, and the function it named could be reported dead at the confident
/// tier with its call sites in plain view.
///
/// v56 records a Rust `pub use` as an **export** and not only as an import —
/// see `treesitter::rust_use_imports`. A v55 row carries no export record for a
/// `use_declaration` of any visibility, so `compute_reexport_chains` had no
/// Rust input whatsoever and a crate root's republished surface was invisible:
/// the import bound to `lib.rs`, `lib.rs` declares none of those names, and the
/// ladder fell through to the bare-name global lookup that the chain map exists
/// to replace. That is the layout of every `lib.rs` in this workspace.
///
/// v57 exempts a method declared in an object literal that is handed to a call
/// — see `treesitter::js_object_literal_argument_callee`. A v56 row carries no
/// wiring for it, so every callback interface whose name is not in the two
/// bundler/lifecycle allowlists stays confidently dead: measured on GitPulse,
/// `registerLinkProvider({ provideLinks() {…} })` was reported at 0.9, the tier
/// whose contract is "safe to act on", with coverage recording it executed.
/// v58 — two wiring surfaces the extractor did not record, and one reference it
/// should never have recorded.
///
/// A shell `source` / `.` now carries the resolver's glob marker (`alias = "."`)
/// instead of a bare file import, because sourcing a script puts every name it
/// defines in scope; a Cargo `build.rs` now emits a dynamic-reference form for
/// each `cargo:rerun-if-changed=` path it declares, which is the one place a
/// crate states that a file no `use` can reach is part of its build; and a Go
/// **struct** literal's field key is no longer emitted as a name reference at
/// all — `Command{run: nil}` names a field of `Command`, not a package-level
/// `func run`. A map literal's key is untouched, because there it really is an
/// expression.
///
/// All three change what an extraction *contains*, so a cached one is not
/// merely older. Without the bump, `rust/tools/peak_rss.sh` and GitPulse's
/// `src-tauri/swift/AppleIntelligence.swift` would keep being reported as files
/// nothing depends on, and a cached Go field key would keep producing a
/// fabricated `SamePackage` edge — from a cache, with no degraded marker to say
/// why.
///
/// v59 records a Python module loaded **by file path** —
/// `importlib.util.spec_from_file_location`, `runpy.run_path`,
/// `SourceFileLoader(...)`, `imp.load_source` — as an import carrying
/// `path_load`, with the local handle it is bound to and that handle's scope;
/// see `pyload`. A v58 row has no such import, so the loaded file has no edge
/// from its loader and every `module.fn()` through the handle stays an
/// `uninferred_receiver` — `impact fn` answers "no callers" for functions whose
/// only callers are those scripts and tests. Served from a v58 cache the gap
/// would persist with nothing to say why.
///
/// v60 records a Go file's unexported field and interface-method names
/// (`Extraction::go_member_names`), the veto the resolver's
/// unexported-selector rung needs before it may bind `job.recordReplayEvent()`
/// to the package's one `recordReplayEvent` method. A v59 row carries `None`
/// there, and the rung abstains for any package holding one — so without the
/// bump a warm cache would silently keep the rung off, not make it unsound.
///
/// v61 reads two more Python path-load shapes — see `pyload`: a module-level
/// path constant (`BUILDER = ROOT / "scripts/x.py"` then
/// `spec_from_file_location(name, BUILDER)`), and a parameterised loader
/// function (`def load(name, relative): ... ROOT / relative ...`) bound at each
/// call site to its `.py` literal. A v60 row has neither import, so those loads
/// keep abstaining from a warm cache with nothing to say why.
///
/// v62 records every directory a Python file puts on `sys.path` at module
/// level, anchored on `__file__`, as a `SearchDirectory` path load — the
/// evidence the resolver needs to place `import analyse_wave20` after
/// `sys.path.insert(0, str(ROOT / "scripts" / "aws"))`. A v61 row has none, so
/// those imports would stay unresolved from a warm cache.
///
/// v63 also records `sys.path` inserts made inside a function or class body,
/// scoped to where they run, as vetoes: such an insert may run before any
/// import in the file, so a module its directory also holds is not linked. A
/// v62 row has no vetoes and would link those imports confidently.
///
/// v64 stops filing a C++ template callee (`f<T>(…)`) or template type use
/// (`Tiles<4>::BR`) as a local binding of the enclosing function, and records
/// a Python function decorated with a parameter of its enclosing callable as
/// a `RuntimeEntryPoint`. A v63 row carries the spurious local binding — so
/// the resolver classifies every such call `local_binding` and the helper is
/// published confidently dead — and lacks the annotation.
///
/// v65 records the scope of `Plain::K` as a Type reference, and records the
/// calls written inside a function-like `#define` body with the macro as
/// their caller. A v64 row has neither, so a struct reached only as
/// `T::member` and a helper called only from a macro body would stay
/// confidently dead from a warm cache with nothing to say why.
///
/// v66 emits every Python module-scope binding as a `Variable` (`__all__` now
/// decides only `is_exported`), including bindings under a module-level
/// `try`/`if`/`with`/`for` and every name an unpacking target binds; emits
/// type aliases in Python, Rust and Go, every name of a multi-name Go spec, and
/// each name a TS/JS destructuring pattern binds instead of one symbol named by
/// the pattern's text; keeps a TS/JS binding published by `export { … }` or
/// `export default`; reads Python and TS/JS import names off the tree, so a
/// comment or an inline `type` is no longer bound as a name and the name after
/// it is no longer lost; splits `import a, b` into one import per module; and
/// stops filing an emitted module binding as a module-scope local, which
/// dropped every module-level read of it. A v65 row lacks all of this — most
/// sharply, a constant `__all__` omitted has no node and its importers no
/// target — so it must not be served to this build.
///
/// v68 stops filing the `name` of a JSX element, a C# member access, an
/// annotation, an attribute or a preprocessor test as a local binding of the
/// enclosing callable, and binds `const f = useCallback(() => …)` (and
/// `memo`/`forwardRef`/`debounce`/`vi.fn` wrappers) as a `Function` that owns
/// its body's calls. A v66 row carries `HomePage` as a local of every
/// component that renders `<HomePage/>` — so the tag's call is classified
/// `local_binding` and the component reads as callerless — and has no symbol
/// for a wrapped callback, so none of this may be served warm. (v67 is taken
/// by unmerged sibling branches; skipping it keeps two different payloads from
/// sharing one identity.)
///
/// v69 records each callable's written return type (`ExtractedSymbol::
/// return_type`) and binds a single-name Go `var`/`const` spec's initializer
/// to its name (`assigned_to`). A row without it leaves a factory-built
/// receiver — `w := NewWorker()`, `var r = NewRegistry()`,
/// `const s = createService()` — untyped.
///
/// v70 is the merge of the lanes that claimed 67, 68 and 69 on separate
/// branches. Each of those numbers was stamped on payloads that carry only
/// that lane's half, so the combined payload takes a number none of them used:
/// a v69 row from the return-type branch lacks v68's bindings, and a v68 row
/// lacks return types.
///
/// v71 adds the resolver-precision lane's v67 payload: a Rust function's
/// header as its `signature`; a Rust local typed from its own binder (a
/// `MutexGuard` from `Ok(g)` or an unwrapped `.lock()`, a loop variable over a
/// `Vec<T>`/`[T]`/set); the value shape of `T::f(..)?` and of a closure
/// argument handed to the resolver; and a Go `var w T` bound to `w`. Without
/// them every method reached only through such a local stays an uninferred
/// receiver from a warm cache.
///
/// v72 adds the MCP-parity lane's v67: route middleware —
/// `ExtractedRoute::middleware` for Express (`use` registrations and the
/// arguments between path and handler) and for Go routers — and Go routes at
/// all: chi, gin, echo, gorilla/mux and net/http. A row without it has
/// `middleware: None` on every route and no Go routes, which reads as "no
/// producer ran"; served warm, it would keep every `Registers` edge and every
/// Go `HandlesRoute` edge out of the graph with nothing to say the producer
/// exists.
///
/// v73 emits a `Type` reference for the type a Rust struct literal constructs
/// — `Name { .. }`, `Self { .. }` — which the `name` field of
/// `struct_expression` had hidden as a declaration. (`a::Name { .. }` already
/// referenced `Name` through its path segment.) Served warm, a v72 row keeps
/// every type built only by literal (serde records, config structs) dead.
///
/// v74 binds the names a CommonJS `require` declares: `const x = require(m)`
/// as a namespace handle, `const { a, b: c } = require(m)` as named imports.
/// A row without them has a `require` that binds nothing, so every call
/// through it is unattributed.
///
/// v75 records string literals and, for a Rust module-level const, the uses
/// of that const. A cached row without them answers "no writer" for a
/// string-keyed protocol. The extraction-recall lane stamped `"75"` on a
/// payload that did not yet include v73. The metal-kernels lane stamped the
/// same number on the kernel payload below. Neither row is this payload.
///
/// v76 is v73, v74 and the literal half of v75 together, without the kernel
/// producers. A row stamped 76 lacks those producers.
///
/// v77 adds them: a C-family function stamped by one of its file's own
/// function-like macros (`ROWS_KERNEL(flash_attn_rows_h256_r16_g32, 256, 16,
/// 32)`) is a `Function` symbol at the invocation, with the shader-entry
/// annotation its expansion earns and a call to the macro; and every
/// identifier-shaped string literal in a Metal host language (Rust, Swift,
/// Objective-C, C, C++, CUDA, Python) is an `EntryName` reference, bound to
/// the top-level constant it initializes when it is outside a function, which
/// the resolver joins to a Metal entry point of that name. Served warm, a row
/// without them leaves every macro-stamped kernel unsearchable and every
/// `pipeline("…")` host unlinked.
///
/// v78 was stamped by two lanes on different payloads. The read-tools lane's
/// v78 withholds what a secret file (`policy.SecretPathPatterns`) writes: its
/// literal values become `secret::WITHHELD_LITERAL_VALUE`, its docstrings are
/// dropped and its string-made references removed. A row without that for
/// such a file holds the credentials themselves, and since a row is reused for
/// as long as the file is unchanged, it would keep serving them — and keep
/// them in a store that is copied between worktrees — until someone edited
/// the file.
///
/// The dead-policy lane's v78 is the dead-policy card's extractor half: cgo
/// `//export` and `//go:linkname` functions and `#[tauri::command]` functions
/// are runtime entry points; every symbol inside a TypeScript `declare module`
/// / `declare global` block or a `.d.ts` file is structurally exempt; a
/// destructuring default (`{ sleep = defaultSleep }`) is a use, not a
/// parameter binding; a Swift custom-operator use is a call and a
/// standard-operator overload is exempt; and a Swift `Type.member` value
/// carries its receiver. A row without them keeps every one of those symbols
/// looking uncalled.
///
/// v79 is both v78 payloads together, under a number neither lane stamped: a
/// row stamped 78 by either lane lacks the other's half.
///
/// v80 records `ParseOutcome::Partial::nameless_ranges`, the error regions
/// that hold no identifier character. A v79 row reads back with that list
/// empty, which charges every such region against the dead-code ceiling —
/// a lone `}` would keep a whole language out of the confident tier until
/// the file was edited.
///
/// v81 records the Rust facts the receiver and path rules read (inline modules,
/// `Deref` targets, implicit operator/drop/from candidates, `generate_handler!`
/// lists, `macro_rules!` expansions). v82 records a Go file's declarations,
/// local scopes and call receivers as structured facts (`go_facts`), the input
/// of the resolver's Go type evaluator. Two lanes each stamped 81 on these
/// different payloads; the later one is 82, so no two extractions share a
/// version.
///
/// v83 records the TypeScript lane's extraction: the workspace-package map
/// (`workspaces.rs`), member-qualified ids for class-field and object-literal
/// members (`store.ts::paperService.fetchOne`, not `store.ts::fetchOne`), and
/// `export default` as an export named `default`. That lane changed what a
/// TypeScript file extracts to without stamping a version, so a v82 row would
/// keep serving the old ids.
///
/// v84 binds a Swift or Kotlin callable's parameters and a closure's parameters
/// (and the implicit `it` / `$0`) as local bindings of that scope. A v83 row has
/// none, so a bare call to a function-typed parameter, or a receiver typed by
/// another function's same-named parameter, would still be bound to a project
/// namesake from a warm cache. The resolver lane stamped 81 on this payload; it
/// landed after the Rust, Go and TypeScript lanes, so it is 84.
///
/// v85 records the implicit `__enter__` call of a Python `with Class(...)`
/// statement. A v84 row has no such call, so the context manager's `__enter__`
/// would keep looking uncalled until the file was edited. The Python lane
/// stamped 82 on this payload; it landed after the others, so it is 85.
///
/// v86 records the Swift lane's extraction: protocol requirements as symbols
/// (`Interface` members, so a call through a protocol-typed value has a direct
/// edge), and scope-aware Swift locals (`swiftscope`). A v85 row lacks them, so
/// the requirement would keep looking undeclared and the call unattributed from
/// a warm cache. The Swift lane carried no stamp of its own, so it is 86.
///
/// v87 is the Kotlin accuracy payload: a Kotlin parameter, typed local and
/// primary-constructor `val` carry a `Type` reference (so a receiver written
/// through them is typed), a Kotlin/Java file records its `package` header, a
/// Kotlin file records its scope-function lambdas, a callable reference, a
/// `super.m()` and an explicit-type-argument call are calls, a Kotlin function
/// carries its written return type and an extension property is a symbol; an
/// `AndroidManifest.xml` is an indexed config whose components are entry
/// points; a Ruby `attr_*` / `define_method` is a method symbol and an
/// `include` / `prepend` is heritage. A v86 row has none of these, which
/// leaves every receiver through a constructor property or a parameter
/// untyped, and every manifest-only class a dead-code candidate, until the
/// file is edited. The Kotlin lane stamped 82 on this payload; it landed after
/// the others, so it is 87.
///
/// v88 is the dead-policy lane's payload, stamped 81 and 82 there: a Rust
/// method of a type declared inside a function is keyed under that function
/// (`with_guard.Guard.drop`, not `Guard.drop`); a Kotlin callable reference
/// (`template::m`, `Type::m`) carries its receiver on the name reference; a
/// Rust `fn main` outside every `src/` tree is an entry point; a Rust
/// `pub(crate)`/`pub(super)`/`pub(in …)` item carries a `ModulePrivateScope`
/// annotation; `project.pbxproj` is indexed; a `Package.swift` carries a
/// `ModulePrivateScope` per executable target; and a qualified JS/TS base
/// (`extends React.Component`) is one `Heritage` reference per segment,
/// innermost first, as Python's dotted bases already were. A v87 row keeps the
/// old Rust keys and lacks every one of those facts. It landed after the
/// Kotlin lane, so it is 88.
///
/// v89 types a Rust parameter, local or field written `dyn Trait` / `impl
/// Trait` (bare, behind a reference, or in a `Box`/`Rc`/`Arc`) by its one named
/// trait, so a method call on it reaches the trait's declaration. A v88 row
/// leaves such a binding untyped, so the call would stay an unattributed miss
/// from a warm cache until the file was edited. It also records a Python
/// `importlib.import_module("pkg.mod")` with a literal name as a scoped module
/// handle (`PathLoadKind::ModuleName`), which a v88 row lacks, so `mod.f()`
/// through it would stay unresolved. The resolver-accuracy lane stamped 88
/// on this payload; it landed after the dead-policy lane, so it is 89.
///
/// v90 (rust lane) is the second L-Rust payload: a `macro_rules!` definition is a `Macro`
/// symbol its same-file invocations reference; a Rust file records the type
/// parameter of each blanket impl (`rust_blanket_impl_params`) and the
/// `From::from` candidate of each `?` in a function returning `Result<_, E>`
/// (`rust_try_conversions`); and a bare call of a same-file `const`/`static`
/// function pointer also calls the function its initializer names. A v89 row
/// has no macro symbol and none of those facts, so the blanket-impl method, the
/// `?` conversion and the pointer's target would stay without a caller from a
/// warm cache until the file was edited.
///
/// v90 (ts/go lane) records a TypeScript `method_signature` inside an `interface_declaration`
/// as a `Method` symbol, and a Go struct or interface embedding (a field or
/// type element with no name) as a `Heritage` reference. A v89 row has neither,
/// so a call through an interface stays unbound and a Go embedding stays
/// invisible until the file is edited.
///
/// v90 (main's Swift recall lane) is the Swift receiver-typing payload: a
/// receiver or constructor named through a same-file `typealias` is the aliased
/// type, `(x as? T)?.m()` is a call on `T`, a tuple parameter's member is a
/// receiver of its written type, a bare call of a type's own parameterless
/// method types the local it initialises, a SwiftData `fetch(FetchDescriptor<T>)`
/// is `[T]`, a Swift name is not a local inside its own initializer, a member
/// chain after a sum (`a + b.c.run()`) has the receiver `b.c`, and the file's
/// own scoping (a generic parameter, a local typealias, an associatedtype, a
/// rebinding) makes the extractor abstain.
///
/// v92 integrates the Rust, TypeScript/Go and Swift lanes (the Swift lane adds
/// `swift_type_aliases` to the extractor output without a bump).
///
/// v93 integrates main into that branch. Main stamped 90 on the Swift
/// receiver-typing payload above while this branch's lanes stamped 90 (Rust,
/// TypeScript/Go) and 92 on other payloads, so 93 is a number no binary has
/// cached under a different meaning.
///
/// v94 marks a Python `from m import *` with the alias `*` (as a Go dot-import
/// is marked by `.`), so the resolver can tell a star import from `import m`,
/// and records a JS/TS
/// module-scope `const`/`let`/`var` name in `scope_locals` under the file's own
/// name, so a private module-scope binding is no longer invisible. A v93 row has
/// neither.
///
/// v95 stamps a Python call reference that is the whole right-hand side of
/// `self.name = callee(..)` with `assigned_to = "self.name"`, so the resolver
/// can type the field from its initializer. A v94 row carries `None` there.
///
/// v95 also changed which Python bases heritage records: only the positional
/// entries of a class's argument list are bases (`metaclass=M` and `**kw` are
/// not), and a subscripted base (`Base[int]`) is its value. A v94 row recorded
/// keyword arguments as bases.
///
/// v96 changes Python heritage again: parentheses around
/// a base are stripped; any other positional entry that is not a name, an
/// attribute or a subscript of one (`*mixins`, `make_base()`, `A if c else B`)
/// is recorded in position as the opaque marker [`crate::model::OPAQUE_BASE`],
/// so the resolver sees an unknown class ahead of the ones after it instead of
/// a hierarchy with the entry missing; and a dotted base's segments keep their
/// emission order (member first, then the qualifier from the root down) instead
/// of being sorted by name. A v95 row dropped those entries and ordered the
/// segments alphabetically.
///
/// v96 also adds `Extraction::js_objects` (JS/TS, including `<script>` blocks
/// of Vue/Svelte/Astro): how each module-scope `const` object is built — literal
/// members, spreads, `Object.assign` sources and plain aliases, in source order
/// — and every later write that can change its members: `Object.assign(name,
/// …)`, `name.k = …`, `delete name.k`, `Object.defineProperty`/`Reflect.set`
/// and friends, plus any place the object escapes (passed to a call, returned,
/// stored in another value). Each carries whether it runs conditionally or
/// inside a callable. The field is additive, but a v95 row has none of it, and
/// the resolver cannot tell "no objects" from "not collected": served as
/// current it would leave every unchanged JS/TS file without the spread,
/// alias and member-write answers. The bump is what keeps such a row from
/// being served at all.
///
/// v97 records a Swift member property as a symbol. A stored or computed
/// `let`/`var` written directly in a `class`, `struct`, `enum`, `actor`,
/// `extension` or `protocol` body — `static`, `class`, `lazy`, property-wrapped
/// and observer-bearing ones included — is a [`crate::model::SymbolKind::Field`]
/// named by its bound identifier and owned by its type's bare name, as a method
/// is (`App.swift::Person.count`); a protocol property requirement is one too.
/// A `let`/`var` inside a function, closure or accessor body, and one at file
/// level, is not. Calls and references inside a property's initializer or
/// getter keep the enclosing *type* as their caller, as before. The symbol
/// carries a wiring exemption where a framework or the compiler is the reader
/// (an attribute, `override`, a protocol requirement, a stored property of a
/// type with supertypes). v97 also stops a Swift argument label (`f(count: 1)`)
/// and a leading-dot member (`.count`) being recorded as a `Name` reference,
/// which would now bind to a property; a leading-dot member written against a
/// stated type (`-> Shape { .circle(1) }`, `var v: Shape = .circle(1)`) is
/// recorded with that type as its receiver instead. A Swift property carries
/// the `signature` `stored property`, `computed property` or `property
/// requirement`, which is what tells it from an enum case; a key path
/// (`\S.secret`) records its root type as the receiver; the right operand of an
/// infix operator keeps its own receiver (`p.a + q.b` reads `q.b`, not `p.a +
/// q`); a body written in an extension's computed property is attributed to
/// that property; and an enum case's own name is no file-scope local. A v96 row
/// has no property symbol and still records the old spellings, so serving it
/// would leave every unchanged Swift file with no property for a read to bind
/// to.
///
/// v97 also changes Python extractor output (Python heritage, scope-local and
/// decorator work), which the same bump covers:
/// (1) heritage rows read a dotted base's segments from the attribute nodes (a
/// comment, line continuation or parenthesis between segments no longer makes
/// the base opaque: `(a).b.C`); the self-reference skip drops only a base that
/// is exactly the class's own bare name, so `class Model(models.Model)` records
/// `Model`, `models` and `class b(a.b.C)` records `C`, `a`, `b`; a subscript
/// with ONE index that is a numeric literal, slice or arithmetic (`bases[0]`)
/// is the opaque marker, not a base named `bases`, while a parameter list
/// (`Array[float, 3]`) is the base named by its value. (2) `scope_locals` gains,
/// under the file's own name, each Python module-scope name bound by a
/// `for`/`with`/`except`/`except*` target, a walrus, a `del` (parenthesised,
/// tuple or list targets too), a `match` capture pattern, or a function's
/// `global` declaration PLUS a binding of that name in the same function (a
/// bare `global A` binds nothing); and, under `{file}::__all__`, the names a
/// literal `__all__` lists. (3) A `@staticmethod`/`@classmethod` decorator is
/// the builtin only when the bare name is not bound textually before the
/// decorator at module scope (a `from builtins import staticmethod [as sm]` is
/// the builtin and is no rebinding), or its attribute's object is the
/// `builtins` module (literal, a module-scope `import builtins as X` neither
/// rebound before the decorator, or `__import__('builtins')`); a function-scope
/// import or binding is another scope. A `self.x = A()` field in a method the
/// old classifier called static is now recorded. (4) The `torch.autograd.
/// Function` / `nn.Module` dispatch exemption reads the base through the
/// module-scope imports (`from torch import nn as N`, `from torch.autograd
/// import Function` are now matched) and applies only when each import of the
/// root names `torch`; a root no import binds is read as written. A v96 row has
/// none of these.
///
/// v98 is the extractor-output bundle (`docs/devmap/design/extract-v98.md`) and
/// adds six side tables to `Extraction`, each `serde(default)` and omitted when
/// empty: `jvm_decls` (Kotlin/Java declaration facts: kind, modifiers,
/// type-parameter names, header and body spans, a type alias's target, a
/// companion's name), `package_scopes` (Scala and C# package or namespace
/// regions), `local_extents` (the block or lambda extent of a Kotlin/Java local
/// binding), `decl_gaps` (byte ranges where a Kotlin/Java/Scala declaration may
/// be missing from `symbols`), `recovered_decl_ranges` (Kotlin statements the
/// grammar read as an expression and the extractor repaired) and
/// `dynamic_dispatch` (a Python `getattr(..)(..)` site). Each later extractor change in the bundle fills them and so changes
/// what a cached payload means: an empty table cannot say "not collected", so a
/// v97 row, which has none of them, must not be served to a v98 key.
/// The commit that bumps the number only adds the fields, the empty emitters
/// (`jvmfacts::collect`, `pyfacts::collect`) and the `langdecl::java` seam, and
/// leaves every symbol, call, reference and edge as v97 wrote them.
///
/// v99 closes the bundle. A v98 row may have been written by any build from
/// the scaffold on, so it can predate any change made after it. Those changes
/// include the following:
/// - The bundle's lanes filling the side tables.
/// - Svelte templates are read whole, in document order, with a scope. A name
///   an `{#each}`, snippet parameter, `{@const}`, `{#await}` or `let:` binds
///   makes no call outside its block. A second same-named snippet is
///   `name#2`. Store reads come from the tree. Binding-pattern defaults are
///   expressions.
/// - A lone identifier in markup is a Name reference, not a Call, and a lone
///   literal keyword records nothing, in Svelte and in Vue.
/// - Kotlin properties and type aliases are symbols, and the accessor and
///   one-line-body repairs were extended.
/// - Java records, record components, compact constructors and enum
///   constants are symbols.
/// - Swift wrapper properties and parameter receivers are typed. Tuple
///   destructures, metatypes, bare-cast members and doubly-declared names
///   abstain.
/// - SQL tables and views the grammar swallowed are recovered.
/// - A Rust `self::` path binds the module function, and each cfg copy keeps
///   its calls on its own span.
/// - Fallback call sites stay off the call graph.
/// - Lean 4 files are read.
///
/// A store whose latest generation carries a v98 identity is therefore not
/// current. The build's affected closure asks
/// `latest_generation_payload_is_current` before any content hash, so the
/// first v99 build re-extracts and re-resolves every file and reads no
/// resolution-reuse blob. That also retires edges written under the resolver
/// rules that changed after `RESOLUTION_REUSE_EPOCH` 2, so the epoch does not
/// move with this bump.
///
/// v100 keeps a Python file's readable module-level `sys.path` entries when a
/// module-level insert's directory cannot be read, and adds one
/// `SearchDirectory` row with an empty specifier, no `anchor_up` and no scope
/// at the first such insert: the resolver's `veto_all`. v99 withdrew every
/// entry and emitted no row for that insert, so an ordinary import that
/// a known entry shadowed bound the sibling file confidently; a warm cache
/// would keep serving that edge. A `sys.path` write the pass cannot follow
/// (`remove`, reassignment, `del`) still withdraws every entry. The veto is an
/// extractor change and moves no resolver rule by itself. The same landing
/// moves `RESOLUTION_REUSE_EPOCH` from 2 to 3 for a different reason: commit
/// 7767f7cf changed what the resolver binds (bare-name candidates, receiver
/// types, sibling-field fallbacks) and left the epoch at 2, so a store built
/// before it would have kept serving the old edges.
///
/// v100 also folds the byte length into the source identity
/// (`source_identity`, stored as `content_hash`): a v99 row holds plain
/// FNV-1a 64, so it never matches, and two inputs with one FNV-1a 64 and
/// different lengths no longer read as the same file. `ipc_identity_for` and
/// the artifact fingerprint stay on plain FNV (`fnv1a64`). The value moves
/// with no DDL, so the store schema constants do not move.
///
/// v101 extracts a C function written between `@implementation` and `@end` as
/// a free function (`file::name`, `Function`) instead of a method of the class
/// (`file::T.name`, `Method`). A v100 row holds the method spelling, so a warm
/// cache would keep serving it.
///
/// v102 fixes Svelte 5 template parsing and embedded expressions (`{@attach}`,
/// attribute spread `{...props}`, and `{#each (xs as T[]) as item}`), adds
/// error-localized same-width syntax repairs for TypeScript (`import("...").T`,
/// `typeof import(...)`, predefined-type tuple labels, `< unique.`), Rust 2024
/// (`unsafe extern`, `&raw`, `#[cfg(...)]` in struct patterns), and Shell
/// (`${var:+ (...)}` inside double quotes), strips leading horizontal/vertical
/// whitespace after Rust string line-continuation backslashes, extracts
/// function-valued properties inside JS/TS factory-returned object literals and
/// `export default { ... }` as `Method` symbols with matching call attribution,
/// and records module-level JS/TS factory return shapes (`"<factory>()"`)
/// including unmodified local factory spreads. A v101 cache row would keep
/// stale `Partial` outcomes, missing factory methods, and unstripped Rust
/// line-continuation literals.
///
/// v103 is the L-Go lane's extraction changes: a same-width repair for Go 1.26
/// `new(expr)` (tree-sitter-go 0.23 put the enclosing declaration in an ERROR
/// region), a package-qualified Go embedding carrying its package as
/// `receiver_expr`, a function-local `var t pkg.T` recorded as a `Type`
/// reference with a `TypeQualifier` sibling, a route registered with
/// `http.HandlerFunc(fn)` naming `fn`, and `ExtractedRoute::handler_inline` for
/// a function-literal handler (a handler named `funcX` is no longer read as a
/// literal). A v102 row would keep the swallowed Go declarations, bind an
/// embedded `io.Reader` to an in-repo `Reader`, and miss those references and
/// route handlers.
///
/// The PathPolicy lane's v103 reflects `PathPolicy` discovery changes (tracked directory names such
/// as `src/build/x.rs` and arbitrary tracked root dot-directories like
/// `.github/scripts/` are now admitted while untracked policy-excluded trees
/// are skipped as `ExcludedByPolicy`, plus Owner Decision A2 relative `gitdir:`
/// `info/exclude` honouring in the shared walk). A v102 generation/cache
/// predates the policy/ignore corpus boundary and must be rebuilt.
///
/// v104 is both lanes' v103 payloads together, under a number neither stamped
/// (as v79 was): main's L-Go v103 and the PathPolicy lane's v103 each wrote
/// rows stamped "103" that lack the other's changes, so neither may be read as
/// current.
///
/// v105 is the TypeScript scope changes the TS checker oracle found on
/// scholarlm. A module-level read of an import (`export const svc = { f }`,
/// `register(f)`) is now a reference, where it was dropped as a read of a
/// shadowing local, and so is one of a name the file also re-exports
/// (`export { f } from`): an export specifier no longer counts as a local. A call or value use of a `const` destructured from a call
/// (`const { goBack } = useNav()`) now carries the receiver `useNav()`, unless
/// a parameter (an untyped JS one included) or another binding shadows it. A
/// destructured parameter's names (`{ run = spawnSync }`, `{ poll: pollFn }`)
/// are now parameters. A v104 row would keep the dropped references, the
/// receiverless hook calls, and parameter calls bound to a project namesake.
///
/// v106 is the C-family lane (ft-915ee323 track A) on top of v105: conditional C→C++ `.h` header re-parsing (with `tree-sitter-cpp`
/// composed into `"c"` and `"objc"` payload grammar identities), `.C` C++
/// extension routing, C/C++/ObjC `typedef` and C++ `using` alias `Struct`
/// symbols, the `tu_private_statics` side table for non-header `static` free
/// functions, C-family type-vs-callable and `#if` copy ID disambiguation,
/// C++ namespace-qualified IDs, Objective-C `-`/`+` selector & category IDs,
/// and Objective-C++ `.mm` C++ member recovery inside `@implementation`.
/// That lane stamped its rows "103", a number main had already used for other
/// payloads, so they land under a number no branch stamped. A v105 cache row
/// would serve C-parsed C++ headers, miss typedef/using symbols, omit
/// `tu_private_statics`, and keep colliding C-family IDs.
///
/// v107 is the Rust lane (lrust/integrate) on top of v106: Rust `impl` / `trait` method
/// metadata (`RustScopeFacts.method_impls`) for `R-inherent` ranking and `dyn`
/// trait filtering, and `#[cfg_attr(...)]` byte spans (`cfg_attr_spans`) kept
/// apart from `#[cfg(...)]` gating spans (`cfg_spans`).
/// That lane also stamped its rows "103", so they land under a number no
/// branch stamped. A v106 row lacks `method_impls` and reads `cfg_attr`
/// spans as `cfg` gates.
///
/// v108 is the ojas/tessl audit's extraction fixes (2026-12-01). A Metal
/// `kernel`/`vertex`/`fragment` function whose qualifier the grammar left
/// outside the declaration (after a line that ends without `;`, such as a
/// macro use) is now a runtime entry point. A Rust field typed `Arc<T>`,
/// `Rc<T>` or `Box<T>` records `T` as its type. A Rust `Weak<T>` field or
/// parameter also records `T` under `<name>.upgrade`, and a local bound to an
/// unwrapped `.upgrade()` of one carries the binder hint the resolver types it
/// by. A field, parameter or local held through `Arc`/`Rc`/`Box` records the
/// wrapper (`<field>.<held_by>`, `LocalBinding::held_by`), so the resolver
/// leaves the wrapper's own `clone`/`as_ref` off the operand, and a local
/// bound by `x.clone()` or `Arc::clone(&x)` carries `x.clone()` as its hint.
/// A v107 row types such a field as the wrapper and misses those kernels.
///
/// v109 is tree-sitter-rust 0.24.2 (from 0.23.3; ABI 14 to 15). A variable
/// named `raw` borrowed as `&raw` and a Rust 2024 `unsafe extern { .. }`
/// block parse natively, so the same-width repairs `parse_repair` made for
/// them are removed. The grammar identity in the cache key already moves
/// with the crate; the number moves too because the repair pass a v108 row
/// went through no longer exists.
///
/// v110 adds dedicated buildfile declaration scanners (`buildfiles.rs`) for
/// `Makefile*`/`.mk`/`.mak` targets and `.github/workflows/*.y(a)ml` jobs.
/// Unchanged workflow YAML files cached at v109 carry zero symbols and would
/// stay unscanned without bumping the extraction schema version.
///
/// v111 excludes Python `import_statement` and `import_from_statement`
/// identifiers from `collect_non_symbol_locals` while keeping Python
/// `delete_statement`, `match` `case_pattern`, and import+`global` rebindings
/// as locals. Function-scoped Python imports no longer emit `LocalBinding`
/// entries that mask member calls and attribute reads, while every local
/// rebinding form still abstains. A v110 row carries `LocalBinding` entries
/// for unshadowed function-scoped Python imports.
///
/// v112 preserves full Rust path qualifiers on `impl path::Trait for Type`
/// heritage references (`receiver_expr`) and emits consistent full-path
/// `TypeQualifier` records across Rust parameter, field, return, and local
/// type positions, bumping `RUST_MACRO_FACTS_VERSION` to 3. A v111 row
/// stripped heritage qualifiers (so `impl std::fmt::Display` arrived as bare
/// `Display`) and omitted field/return/local `TypeQualifier` records.
///
/// v113 populates `Extraction::py_facts` (`pyfacts::collect`) with sorted,
/// deduplicated Python side-table facts: local alias rebinding / multi-bound
/// locals, attribute-read `assigned_to` links, pytest fixtures with
/// `@pytest.mark.parametrize` overrides, and tuple-unpack / return shapes.
/// A v112 row carries an empty `py_facts`.
///
/// v114 adds structured mobile extractor facts for Swift and Kotlin:
/// `swift_type_aliases` carries structured `(name, owner, target)` records
/// instead of bare names, Swift property-read references carry `assigned_to`,
/// Swift closure bindings carry `element_of` for cross-file `[T]` return types,
/// Kotlin records general `kotlin_lambda_spans`, `kotlin_fn_facts` (type
/// parameters, `Class<T>` parameters, and function-type parameter types),
/// `kotlin_call_type_args` (explicit type arguments and `T::class.java`
/// arguments), `LocalBinding::lambda_param_of`, and expression-body return
/// types for Kotlin constructor-returning functions.
///
/// v115 is the project-scoped C# compilation model: dedicated `langdecl/csharp`
/// (`record` / `record struct` declarations and exact `enclosing_emitted_symbol`
/// scope keys for struct/record/interface methods), C# binding extraction for
/// parameters, typed locals, `foreach`, and `declaration_pattern` (with
/// `generic_name` and `qualified_name` in `nominal_type_name`), C# method
/// `returns` extraction, and the additive `Extraction::csharp_project_root`
/// metadata field for `.csproj`-scoped resolution. A v114 row lacks C# local
/// parameter/pattern types, method `return_type`, and record scope keys.
/// (Its branch stamped 110; the merge takes 115.)
///
/// v116 adds optional structured receiver chain metadata (`ReceiverChain`) on
/// `ExtractedCall` so Java `field_access` and C# `member_access_expression`
/// record nested value/field chains separately from package or namespace
/// qualifiers, and captures Ruby instance-variable constructor assignments
/// (`@field = Type.new`) for cross-file field resolution. A v115 row carries no
/// `receiver_chain` and no Ruby `@ivar` constructor types.
/// (Its branch stamped 110; the merge takes 116.)
///
/// v117 is the PHP extraction repair that rides with Composer PSR-4/PSR-0
/// manifest discovery: `require`/`include` of `__DIR__ . '/x.php'` and
/// `dirname(__FILE__) . '/x.php'` emit `./`-relative specifiers, grouped `use`
/// clauses keep their parent namespace prefix and record aliases, and PHP
/// `simple_parameter` / promoted `property_promotion_parameter` declarations
/// (with `qualified_name` / `\`-namespaced types) emit field Type refs. A v116
/// row carries the leading-slash require specifiers, prefix-less grouped
/// `use` names and no PHP parameter types. (Its branch did not bump; the merge
/// takes 117.)
///
/// v118 adds the PHP namespace facts the resolver's `PhpNamespaceIndex` reads:
/// `Extraction::php_uses` (every `use` / `use function` / `use const` directive
/// with its alias and lexical scope), `Extraction::php_namespace_scopes`
/// (statement and bracketed `namespace` spans) and `ExtractedSymbol::php_namespace`
/// (the declaring namespace), plus `dirname(__DIR__) . '/x.php'` requires as
/// `../`-relative specifiers and a callable-scoped Type ref for a promoted
/// constructor parameter beside its class-scoped field ref. A v117 row carries
/// none of the namespace facts, so the index would treat every PHP class as
/// global. (Its branch did not bump; the merge takes 118.)
///
/// v119 enables tree-sitter call extraction for Terraform (`hcl`), Protobuf
/// (`protobuf`), and PowerShell (`powershell`), linking `tree-sitter-proto` and
/// `tree-sitter-powershell` under the `parse` feature and extracting `module`
/// invocations in HCL, `rpc` message references/calls in Protobuf, and command
/// and method invocations in PowerShell. A v118 row for any of those three
/// languages lacks those calls (and for `.proto`/`.ps1` came from regex
/// fallback rather than tree-sitter). (Its branch stamped 110; the merge takes
/// 119.)
///
/// v120 isolates declaration bodies when computing `body_signature`, switches
/// to delimited structure-preserving AST hashing with compact shingle MinHash
/// sketches, and extracts compound sub-function `clone_blocks`. A v119 payload
/// hashed full declaration nodes (leaking symbol names into `exact`) and
/// carries neither shingle sketches nor sub-function clone blocks. (Its branch
/// stamped 110; the merge takes 120.)
///
/// v121 adds dedicated per-language `SymbolKind::Field` extraction for Rust,
/// Go, TypeScript/TSX, and Python (independent of `langfields` type-annotation
/// filtering), retains private module-level `SymbolKind::Variable` bindings in
/// Rust, Go, and JS/TS/TSX without file-scope local shadowing, and tags
/// structural field metadata (`RUST_DERIVED_FIELD`, `GO_TAGGED_FIELD`,
/// `GO_EMBEDDED_FIELD`, `PYTHON_DATACLASS_FIELD`) for liveness exemptions. A
/// v120 row has no Rust/Go/TS/Python `Field` symbols and omits private module
/// globals and their `Name` references. (Its branch stamped 110; the merge
/// takes 121.)
///
/// v122 adds durable cross-language seam facts on `Extraction`:
/// `process_invocations`, `go_binary_hints`, `embedded_assets`, and
/// `http_client_calls`. A v121 payload carries none of these, so a cached build
/// would omit cross-language `WiredTo` seam edges. (Its branch stamped 119;
/// the merge takes 122.)
///
/// v123 extends manifest-based `ModulePrivateScope` wiring annotations to
/// Python (`pyproject.toml` application manifests without library/build-backend
/// packaging), C/C++ (`CMakeLists.txt` with `add_executable` and no
/// `add_library`), and C# (`.csproj` with `OutputType` `Exe`/`WinExe` and
/// `IsPackable != true`), and recognizes `CMakeLists.txt` and `*.csproj` as
/// config manifests. A v122 row for those manifests lacks `ModulePrivateScope`
/// wiring annotations. (Its branch stamped 119; the merge takes 123.)
///
/// v124 adds optional C++ template metadata (`cpp_template_fn_facts`,
/// `cpp_call_type_args`) for propagating call-site template type arguments into
/// factory resolution, and emits `ReferenceKind::Constructor` and `ExtractedCall`
/// for C++ `compound_literal_expression` (`Service{1}`) and stack direct/brace
/// initializers (`Service s(1)`, `Service s{1}`). A v123 row carries empty C++
/// template facts and no RAII/brace constructor edges. (Its branch stamped
/// 119; the merge takes 124.)
///
/// v125 extends `ReceiverChain` with typed `steps` (`Root`, `Field`,
/// `MethodCall`, `Constructor`) and populates structured receiver chains for
/// chained field, method, and constructor receivers across Java, C#, Kotlin,
/// Dart, PHP, and Ruby. A v124 row carries no typed `steps` and no structured
/// receiver chains for method calls, constructors, Kotlin, Dart, PHP, or Ruby.
/// (Its branch stamped 119; the merge takes 125.)
///
/// v126 extracts Java 8+ `method_reference` expressions (`Type::m`,
/// `obj::m`, `this::m`, `super::m`, non-array `Type::new`) as calls and
/// constructor references and keeps `super.m()` / `Interface.super.m()` calls
/// with a `super` receiver. A v125 Java row has none of those calls. (Its
/// branch did not bump; the merge takes 126.)
///
/// v127 skips framework route extraction for test files (`is_test_path`),
/// excludes comments, string/raw-string literals, and Rust `#[cfg(test)]` /
/// `#[test]` items via the syntax tree, and adds deterministic `hyper` route
/// extraction for Rust handlers. A v126 cached payload retains test-fixture
/// routes and lacks `hyper` endpoints.
/// (Its branch stamped 124; the merge takes 127.)
///
/// v128 makes bare assignment targets language-aware so explicit-declaration
/// languages (Go, Rust, TypeScript, etc.) and Python `global`/`nonlocal`
/// scopes emit write, read-write, and subsequent read references for mutated
/// module variables instead of treating them as shadowing locals, and fixes
/// `classify_access_mode` for Swift `target` writes and Go/C-family compound
/// assignment operators (`+=`, `-=`, etc.). A v127 payload omits those
/// references and misclassifies Swift writes and Go compound assignments.
/// (Its branch stamped 124; the merge takes 128.)
///
/// v129 adds AST-level `ExtractedSymbol::is_test_scoped` tagging for symbols
/// inside test files (`WiringKind::TestFile`), Rust `#[cfg(test)]` modules and
/// items (excluding `#[cfg(not(test))]`), and test-harness entry points
/// (`is_test_harness_reason`). A v128 payload lacks `is_test_scoped` on inline
/// test helpers and test-scoped symbols.
/// (Its branch stamped 124; the merge takes 129.)
///
/// v130 normalizes a Rust postfix `try_expression` receiver in
/// `receiver_identity` to its inner expression plus a `?` marker
/// (`open_for_read(cli)?.require_plain()` has receiver `open_for_read?`,
/// multi-step chains `a?.b?`), leaving Swift prefix `try` alone. A v129 Rust
/// row carries the raw `try_expression` text as the receiver, which the
/// resolver's call-result and `?` peeling rungs cannot read. (Pull request
/// #571 did not bump; the wave 7 merge takes 130.)
///
/// v131 records the intermediate lowercase module segments of a Rust
/// `scoped_identifier` / `scoped_type_identifier` path (`handlers` and
/// `alpha` of `crate::handlers::alpha::cmd()`, `sync` and `mpsc` of
/// `std::sync::mpsc::Receiver`) as `TypeQualifier` with `assigned_to: None`
/// instead of `Name`, keeping bare path heads and `UpperCamelCase` type
/// segments as `Name`. A v130 Rust row still emits those segments as `Name`
/// rows that land in `module_path` / `external`. (Pull request #572 stamped
/// 127 on its branch; the wave 7 merge takes 131.)
///
/// v132 stops a Rust pattern constructor on a binding wrapper's `type` field
/// (`Some(x)`, `Ok(v)`, `Err(e)`, `Reverse(n)`, user tuple-struct and
/// struct patterns) from being a defining name, so it is no longer recorded in
/// `local_bindings` / `scope_locals`; the pattern's inner bindings still are.
/// A v131 Rust row records those constructors as locals, which block later
/// constructor calls in the same function. (Pull request #575 did not bump; the
/// wave 7 merge takes 132.)
///
/// v133 adds `GoFacts::member_sites` (`Vec<GoMemberSite>`) recording non-call
/// Go `selector_expression` sites (field accesses and method values) with their
/// structured receiver expression and `field` identifier byte span, capped by
/// `MAX_MEMBER_SITES`. A v132 Go row lacks `member_sites`, so Go field
/// references would bypass `GoModel` and fall back to bare-name receiver
/// matching.
///
/// v134 adds `Extraction::svelte_store_payloads` (`SvelteStorePayload` rows):
/// the unwrapped nominal payload type of a Svelte store binding
/// (`Readable<T>` / `Writable<T>` annotations, `writable<T>` / `readable<T>` /
/// typed `derived` initializers), of an interface or alias extending
/// `Readable<T>` / `Writable<T>`, and of a custom store factory returning
/// `subscribe`, merged from `<script>` blocks into the parent `.svelte` row.
/// A v133 JS/TS or Svelte row lacks those payloads (the field defaults to
/// empty), so `$store.member` reads would stay unresolved. (Pull request #586
/// did not bump; the wave 11 merge takes 134.)
///
/// v135 extends JavaScript and TypeScript extraction to emit `assigned_to`
/// bindings for `array_type` (`T[]`, `readonly T[]` as `Array`), container
/// generics (`Array<T>`, `ReadonlyArray<T>`, `Map<K, V>`, `ReadonlyMap<K, V>`,
/// `Set<T>`, `ReadonlySet<T>`, `Record<K, V>`, `WeakMap<K, V>`, `WeakSet<T>`),
/// `predefined_type` primitives (`string`, `number`, `boolean`, `bigint`,
/// `symbol`), class field type annotations and initializers (`this.<field>`),
/// and JS/TS literal initializers (`[]` as `Array`, string literals as
/// `string`, regex literals as `RegExp`). A v134 JS/TS payload omits those
/// bindings, leaving builtin value receivers in `uninferred_receiver`.
/// (Pull request #587 stamped 134 on its branch; the wave 12 merge takes 135.)
///
/// v136 is wave 15's extraction payload, taken once for pull requests #604, #607 and #608:
/// pull request #604 guards `name_is_shadowed_by_local` in `maybe_push_name_reference_inner`
/// on `receiver_expr.is_none()` so qualified member reads and writes (such as
/// `val state by vm.state.collectAsState()` or `self.count = count`) are no
/// longer dropped when an enclosing-scope local or parameter shares the member
/// name. A v135 payload omits those qualified `Name` references.
/// Pull request #608 extends JavaScript, TypeScript, and Svelte extraction to emit
/// `JS_ELEMENT_SLOT` (`".<js_element>"`) bindings for explicit collection
/// element types (`T[]`, `readonly T[]`, `Array<T>`, `ReadonlyArray<T>`,
/// `Set<T>`, `ReadonlySet<T>`, nullable single-type forms, and `new Set<T>()` /
/// `new Array<T>()`) and populates `LocalBinding.element_of` for `for..of`
/// loops, standard array/set iteration callbacks (`.map`, `.filter`,
/// `.forEach`, `.find`, `.some`, `.every`, `.flatMap`, `.sort`), and simple
/// indexed bindings (`coll[i]`, `coll.at(i)`). A v135 payload omits those
/// element facts, leaving iterated and indexed receivers in
/// `uninferred_receiver`.
/// Pull request #607 makes `name_is_shadowed_by_local` receiver-aware so qualified member
/// accesses (`obj.field`, `this.count`, `this->count`, `self.count`, `vm.state`)
/// are not dropped when a same-named local or parameter is in scope, extends
/// `member_access_receiver` and write classification (`lift_member_access_expr`)
/// to Java `field_access`, C/C++ `field_expression` (`argument`/`field`), and
/// C# `member_access_expression` (gated on a non-empty receiver so bare member
/// `Name` references are never emitted), and tracks Python `typed_parameter`
/// bindings in `is_defining_name` / `scope_locals`. A v135 payload drops
/// shadowed member references, omits receiver expressions on Java/C/C++/C#
/// field accesses, and emits stray bare `Name` refs for Python typed parameters.
/// v137 extends Rust binder typing to primitives (`str`, `bool`, `char`,
/// `i8`..`i128`, `isize`, `u8`..`u128`, `usize`, `f32`, `f64`), slices/arrays
/// (`[T]`), direct `vec!`/`format!` (when not shadowed) and string literal
/// initializers, and preserves explicit `std::`/`core::`/`alloc::` prefixes on
/// Rust associated-call initializer hints (while keeping Rust struct fields on
/// primitive/slice types untyped). A v136 Rust payload omits those local and
/// parameter types and stdlib constructor prefixes.
/// (Pull request #609 stamped 136 on its branch; the wave 17 merge takes 137.)
/// v138 skips bare in-scope Rust generic type parameters (`function_item`,
/// `function_signature_item`, `impl_item`, `struct_item`, `enum_item`,
/// `union_item`, `trait_item`, `type_item`) in `maybe_push_name_reference_inner`
/// and `function_item` `param_type_bindings`, and stops inserting Rust type
/// parameter names into value-level `scope_locals`. A v137 Rust payload still
/// carries those generic `ReferenceKind::Type` entries and type-parameter
/// `scope_locals` rows, which would remain in warm caches as `LocalBinding`
/// noise without a bump.
/// v139 routes standalone HTML `<script>` blocks through `embedded::merge_embedded_scripts_from_text`
/// (JS/TS/TSX grammars) and synthesizes `ExtractedImport` records for static
/// repository-local `<script src="...">` attributes (filtering external URLs,
/// data URIs, virtual paths, and template interpolations). A v138 HTML payload
/// omits all embedded script symbols, calls, and `src` imports.
/// v140 extracts Svelte 5 rune generic type arguments (`$state<T>`,
/// `$state.raw<T>`, `$derived<T>`) when no explicit `: Type` annotation is
/// present, unwraps transparent Svelte 5 rune calls (`$state(...)`,
/// `$state.raw(...)`, `$derived(...)`, `untrack(...)`) so `assigned_to` and
/// `binding_initializers` record the inner initializer call, extracts general
/// property types from typed `$props()` object destructuring (`Props` and
/// inline object types), and populates `LocalBinding.element_of` for Svelte
/// template `{#each}` item bindings (leaving index and destructured bindings
/// with `element_of: None`). A v139 Svelte payload omits those rune types,
/// unwrapped initializers, general `$props()` types, and `{#each}` element
/// links.
/// v141 records TypeScript `property_signature` members of an `object_type`
/// directly inside a `type_alias_declaration` (`type Foo = { svc: Service }`)
/// like interface members: `Field` symbols owned by the alias, `FieldType`
/// entries and `JS_ELEMENT_SLOT` collection element bindings. A v140 payload
/// omits those alias fields. (Pull request #667 stamped 139 on its branch; its
/// Svelte 5 rune, `$props()` and `{#each}` half landed first as v140.)
/// v142 populates `LocalBinding.element_of` for Rust loops and iterator
/// closures over struct fields or chains when `declared_type` is absent, and
/// extends Rust iterator/closure extraction to Rayon `par_iter`,
/// `par_iter_mut`, and `into_par_iter`. A v141 Rust payload omits `element_of`
/// and Rayon closure element types, leaving iterated field receivers in
/// `uninferred_receiver`.
/// (Pull request #672 stamped 138 on its branch; main took 138-141, so the
/// merged payload takes 142.)
/// v143 adds `Extraction::structural_shapes` (JS/TS/TSX/Svelte factory return shapes,
/// local initializers, TypeScript structural object type aliases, `createContext<T>`,
/// and JSX `<Context.Provider value={...}>`) and populates `LocalBinding::initializer`
/// for JS/TS destructured call locals (`makeStore().store`).
/// v144 populates `Extraction::dynamic_dispatch` in `pyfacts.rs` for Python
/// `getattr(receiver, name)(...)` sites (string literals, `"prefix" + expr`,
/// `f"prefix{expr}"`, and unbounded dynamic names). A v143 Python payload
/// leaves `dynamic_dispatch` empty.
/// v145 classifies JS/TS `$constructor(...)` / `*.$constructor(...)` factory
/// bindings as callable `SymbolKind::Function` declarations rather than unknown
/// local variable bindings. A v144 payload emits them as `Variable` / local
/// bindings, causing same-file calls to hit `local_binding_miss`.
/// v146 extracts Rust tuple-struct positional fields (`"0"`, `"1"`, ...) from
/// `ordered_field_declaration_list` on `struct_item` nodes (skipping `enum_variant`
/// tuple fields) into `FieldType` references, `RUST_ELEMENT_SLOT`, `TypeQualifier`,
/// `RUST_HELD_BY`, and `RUST_UPGRADE_SLOT`. A v145 Rust payload omits tuple-struct
/// positional field types, leaving `self.0.method()` and `x.0.method()` unresolved.
/// v147 adds AST-derived `ExtractedCall::receiver_kind` (`StringLiteral`,
/// `RegexLiteral`, `ArrayLiteral`, `PropertyPath`, `CallResult`) and lightweight
/// DOM type provenance (`ExtractedCall::receiver_dom_type`, `LocalBinding::dom_type`)
/// for JS, TS, TSX, Svelte, and HTML so the resolver can distinguish pure
/// host-global property paths from call results, classify regex/array literals,
/// and resolve DOM-typed local bindings and property chains without matching by
/// `callee_name` alone. A v146 payload omits those optional fields.
/// v148 (recovered-ports line; main stamped the same number on a different
/// payload, see 152 below) visits Rust `union_item` nodes, so a `union` emits a
/// `Struct` symbol and its `Field` symbols have a parent that exists. A v147
/// Rust payload holds the fields alone.
/// v149 classifies destructuring targets and loop targets that name an existing
/// variable as writes and Rust `&mut` borrows as read-writes, and emits the
/// targets that had no reference: `({ a } = obj)`, `for (x of xs)`,
/// `for i = range xs`. A v148 payload records the first group as reads and lacks
/// the second.
/// v150 and v152 recorded inline suppression directives, which were withdrawn
/// before release: an older reader could not decode them.
/// v151 leaves a C# local declared with two types in sibling blocks without a
/// declared type, and withholds or redacts `HttpClientCallSite::url` as
/// literals already are. An earlier payload types the second block's uses by the
/// first declaration, and may hold a credential written in a request URL.
///
/// 148 (main line): a Swift type written inside `[..]`, a tuple or a function
/// type no longer types its parameter (`cs: [Command.Type]` was a `Command`, `m: [String: T]` a
/// `String`), an array of an unnamed element is recorded as `[_]`, and a Python
/// `self.field: T` files the field's written type as a receiver slot. Expo Router,
/// Next.js, SvelteKit and Nuxt manifests and configs also emit their route roots
/// (`ConfigEntryPoint` with a `framework-route-root:` target) and local config
/// plugins (`DynamicImport`); a v147 payload has neither, so route files stay
/// listed as unwired.
///
/// 153 is both lines together, under a number neither stamped: main's 148 above
/// and the recovered-ports line's changes (union items, access modes of
/// destructuring and loop targets, the C# two-type local withdrawal and withheld
/// HTTP client URLs). A payload stamped 148 by either line lacks the other's
/// changes, one stamped 149 to 151 lacks main's 148, and one stamped 150 to 152
/// may hold a directive this reader does not know, so none may be reused.
///
/// 149 (main line) extracts Rust macro field reads, `struct_pattern` field references,
/// implicit format-string identifier captures, `#[repr(C)]`/`#[serde(...)]`
/// field markers (`RUST_REPR_C_FIELD`, `RUST_SERDE_FIELD`), `#[cfg(test)] mod`
/// raw-import annotations, `#[cfg_attr(not(test), allow/expect(dead_code))]`
/// test-scope tagging, `let Some/Ok(x) = ... else` local bindings, and C
/// `preproc_def` macro-body calls / bare identifier call arguments. A v148
/// payload omits those references, markers, and bindings.
///
/// 154 is 153 and main's 149 together. The recovered-ports line had stamped 149
/// to 153 before main stamped 149, so no payload under those numbers says which
/// of the two it holds, and none may be reused.
///
/// 155 withholds more string values from the text it keeps, and a TypeScript
/// string literal return type keeps its quotes. A v154 payload has neither.
///
/// 156 withholds by one list that names every text of an extraction, reads past
/// comments, and leaves texts that a second pass does not change. A v155
/// payload was written before any of that.
///
/// 157 withholds more in secret files, among it what a route or a client call
/// names, and lists a link to such a file as not read. States before it were
/// built under 156 as well, so no payload under that number says which it holds.
///
/// 158 keeps the Constructor references of C# and PHP in the stored payload. An
/// earlier payload cannot say whether a call is `new T()` or `T()`.
///
/// 159 is v158 together with a change made beside it: it records which `macro_rules!` definitions and invocations cannot declare a
/// name (`RustMacroFacts::inert`, `RustMacroCall::plain_arguments`), what a Rust
/// container field, parameter or local holds, and the element type of a JS/TS
/// collection field read through a typed name; and `*` under a Python file's
/// `{file}::__all__` when the list is not only the literals written in it. An
/// earlier payload has none of them.
pub const EXTRACTION_SCHEMA_VERSION: &str = "159";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub content_hash: u64,
    pub language: String,
    pub grammar_version: String,
    pub analyzer_version: String,
}

/// Building a key means asking "may a payload extracted by *this* build be
/// reused", which only the extraction cache asks, and the extraction cache is
/// build-path code that a build without grammars does not link. That is the
/// whole reason for the gate: [`current_payload_identity`] answers in both
/// configurations, so a query-only build could compute the key, it just has
/// nothing to look up with it. The struct itself stays available with `parse`
/// off, because a query-only consumer reads `grammar_version` /
/// `analyzer_version` off stored rows.
#[cfg(feature = "parse")]
impl CacheKey {
    pub fn for_source(language: &str, source: &str) -> Self {
        Self::for_content_hash(language, crate::source_identity(source))
    }

    pub fn for_content_hash(language: &str, content_hash: u64) -> Self {
        let (grammar_version, analyzer_version) = current_payload_identity(language);
        Self {
            content_hash,
            language: language.to_string(),
            grammar_version,
            analyzer_version,
        }
    }

    pub fn for_extraction(ext: &Extraction) -> Self {
        Self::for_content_hash(&ext.language, ext.content_hash)
    }
}

/// The `(grammar_version, analyzer_version)` this build stamps on a payload for
/// `language`.
///
/// One owner, because two of them drifted. The extraction cache keys on this
/// identity and correctly re-extracts after a bump, but a stored *generation*
/// carried its rows forward on content hash alone — so `extract-v23` file,
/// symbol and edge rows survived two schema bumps untouched while the analysis
/// beside them was computed from fresh `extract-v25` extractions. Measured on
/// DevCouncil: generation 412 held 1,152 v23 file rows under a v25 binary, and
/// the next changed build was refused outright by the edge/analysis equality in
/// `save_generation_with_metadata` — 65,615 stored against 65,798 analysed.
/// Anything that decides whether a stored payload may be reused must ask this
/// function rather than assemble the string itself.
///
/// Answers in both configurations. With `parse` on, the grammar half is
/// computed from the linked grammar. Without it, the answer comes from
/// [`crate::languages::PAYLOAD_GRAMMAR_IDENTITIES`], which a test pins to that
/// computation for every declared language, so a query-only build can still
/// tell a current store from a stale one.
pub fn current_payload_identity(language: &str) -> (String, String) {
    (
        stamped_grammar_identity(language),
        format!("{ANALYZER_VERSION}:extract-v{EXTRACTION_SCHEMA_VERSION}"),
    )
}

#[cfg(feature = "parse")]
fn stamped_grammar_identity(language: &str) -> String {
    grammar_version_for(language)
}

#[cfg(not(feature = "parse"))]
fn stamped_grammar_identity(language: &str) -> String {
    crate::languages::payload_grammar_identity(language)
}

/// Real compiled grammar semver — never a constant placeholder (closes S14).
///
/// For a template language this also names the grammars that parse its embedded
/// `<script>` blocks, because the payload depends on them: a `.svelte` file's
/// symbols, calls and imports now come out of `tree-sitter-typescript`, and
/// keying only on `tree-sitter-svelte-ng` would serve a cached extraction back
/// unchanged across a TypeScript grammar bump that changes every one of them.
/// The embedded list is read from [`crate::languages::LanguageSpec::embedded`]
/// through [`crate::embedded::permitted_embedded_languages`] rather than
/// restated here, so the identity can never name a different set from the one
/// extraction routes to.
#[cfg(feature = "parse")]
pub fn grammar_version_for(language: &str) -> String {
    let base = base_grammar_identity(language);
    let mut embedded = crate::embedded::permitted_embedded_languages(language);
    // Kernel selection lives in notebook metadata, which is covered by the
    // content hash. Every grammar that selection can reach must also be in
    // the key so upgrading a linked kernel grammar invalidates warm payloads.
    if language == "notebook" {
        embedded.extend(crate::notebook::kernel_grammars());
    }
    // `.h` headers detected as `"c"` conditionally re-parse with `cpp`, and
    // `.mm` Objective-C++ files sub-parse C++ fragments inside
    // `@implementation` with `cpp`. Composing `cpp` into both keys ensures a
    // `tree-sitter-cpp` bump invalidates warm payloads for `.h` and `.mm`.
    if matches!(language, "c" | "objc") {
        embedded.push("cpp");
    }
    if embedded.is_empty() {
        return base;
    }
    let embedded: Vec<String> = embedded
        .into_iter()
        .map(base_grammar_identity)
        .collect::<Vec<_>>();
    format!("{base}+embedded[{}]", embedded.join(","))
}

/// The identity of `language`'s own compiled grammar, with no embedded
/// component.
///
/// Split out from [`grammar_version_for`] so the embedded suffix is built from
/// a function that cannot itself consult the embedded list: one level, and a
/// registry entry that named its own language could not send this into
/// unbounded recursion.
#[cfg(feature = "parse")]
pub(crate) fn base_grammar_identity(language: &str) -> String {
    let (package, package_version, variant, grammar): (&str, &str, &str, tree_sitter::Language) =
        match language {
            "python" => (
                "tree-sitter-python",
                env!("DEVMAP_GRAMMAR_PYTHON_VERSION"),
                "python",
                tree_sitter_python::LANGUAGE.into(),
            ),
            "javascript" => (
                "tree-sitter-javascript",
                env!("DEVMAP_GRAMMAR_JAVASCRIPT_VERSION"),
                "javascript",
                tree_sitter_javascript::LANGUAGE.into(),
            ),
            "typescript" => (
                "tree-sitter-typescript",
                env!("DEVMAP_GRAMMAR_TYPESCRIPT_VERSION"),
                "typescript",
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            ),
            "tsx" => (
                "tree-sitter-typescript",
                env!("DEVMAP_GRAMMAR_TYPESCRIPT_VERSION"),
                "tsx",
                tree_sitter_typescript::LANGUAGE_TSX.into(),
            ),
            "rust" => (
                "tree-sitter-rust",
                env!("DEVMAP_GRAMMAR_RUST_VERSION"),
                "rust",
                tree_sitter_rust::LANGUAGE.into(),
            ),
            "go" => (
                "tree-sitter-go",
                env!("DEVMAP_GRAMMAR_GO_VERSION"),
                "go",
                tree_sitter_go::LANGUAGE.into(),
            ),
            "hcl" => (
                "tree-sitter-hcl",
                env!("DEVMAP_GRAMMAR_HCL_VERSION"),
                "hcl",
                tree_sitter_hcl::LANGUAGE.into(),
            ),
            "java" => (
                "tree-sitter-java",
                env!("DEVMAP_GRAMMAR_JAVA_VERSION"),
                "java",
                tree_sitter_java::LANGUAGE.into(),
            ),
            "csharp" => (
                "tree-sitter-c-sharp",
                env!("DEVMAP_GRAMMAR_CSHARP_VERSION"),
                "csharp",
                tree_sitter_c_sharp::LANGUAGE.into(),
            ),
            "php" => (
                "tree-sitter-php",
                env!("DEVMAP_GRAMMAR_PHP_VERSION"),
                "php",
                tree_sitter_php::LANGUAGE_PHP.into(),
            ),
            "ruby" => (
                "tree-sitter-ruby",
                env!("DEVMAP_GRAMMAR_RUBY_VERSION"),
                "ruby",
                tree_sitter_ruby::LANGUAGE.into(),
            ),
            "c" => (
                "tree-sitter-c",
                env!("DEVMAP_GRAMMAR_C_VERSION"),
                "c",
                tree_sitter_c::LANGUAGE.into(),
            ),
            "cpp" => (
                "tree-sitter-cpp",
                env!("DEVMAP_GRAMMAR_CPP_VERSION"),
                "cpp",
                tree_sitter_cpp::LANGUAGE.into(),
            ),
            "objc" => (
                "tree-sitter-objc",
                env!("DEVMAP_GRAMMAR_OBJC_VERSION"),
                "objc",
                tree_sitter_objc::LANGUAGE.into(),
            ),
            "cuda" => (
                "tree-sitter-cuda",
                env!("DEVMAP_GRAMMAR_CUDA_VERSION"),
                "cuda",
                tree_sitter_cuda::LANGUAGE.into(),
            ),
            "swift" => (
                "tree-sitter-swift",
                env!("DEVMAP_GRAMMAR_SWIFT_VERSION"),
                "swift",
                tree_sitter_swift::LANGUAGE.into(),
            ),
            "scala" => (
                "tree-sitter-scala",
                env!("DEVMAP_GRAMMAR_SCALA_VERSION"),
                "scala",
                tree_sitter_scala::LANGUAGE.into(),
            ),
            "dart" => (
                "tree-sitter-dart",
                env!("DEVMAP_GRAMMAR_DART_VERSION"),
                "dart",
                tree_sitter_dart::LANGUAGE.into(),
            ),
            "pascal" => (
                "tree-sitter-pascal",
                env!("DEVMAP_GRAMMAR_PASCAL_VERSION"),
                "pascal",
                tree_sitter_pascal::LANGUAGE.into(),
            ),
            "lua" => (
                "tree-sitter-lua",
                env!("DEVMAP_GRAMMAR_LUA_VERSION"),
                "lua",
                tree_sitter_lua::LANGUAGE.into(),
            ),
            "luau" => (
                "tree-sitter-luau",
                env!("DEVMAP_GRAMMAR_LUAU_VERSION"),
                "luau",
                tree_sitter_luau::LANGUAGE.into(),
            ),
            "r" => (
                "tree-sitter-r",
                env!("DEVMAP_GRAMMAR_R_VERSION"),
                "r",
                tree_sitter_r::LANGUAGE.into(),
            ),
            "cfml" => (
                "tree-sitter-cfml",
                env!("DEVMAP_GRAMMAR_CFML_VERSION"),
                "cfml",
                tree_sitter_cfml::LANGUAGE_CFML.into(),
            ),
            "erlang" => (
                "tree-sitter-erlang",
                env!("DEVMAP_GRAMMAR_ERLANG_VERSION"),
                "erlang",
                tree_sitter_erlang::LANGUAGE.into(),
            ),
            "solidity" => (
                "tree-sitter-solidity",
                env!("DEVMAP_GRAMMAR_SOLIDITY_VERSION"),
                "solidity",
                tree_sitter_solidity::LANGUAGE.into(),
            ),
            "nix" => (
                "tree-sitter-nix",
                env!("DEVMAP_GRAMMAR_NIX_VERSION"),
                "nix",
                tree_sitter_nix::LANGUAGE.into(),
            ),
            "shell" => (
                "tree-sitter-bash",
                env!("DEVMAP_GRAMMAR_BASH_VERSION"),
                "shell",
                tree_sitter_bash::LANGUAGE.into(),
            ),
            "sql" => (
                "tree-sitter-sequel",
                env!("DEVMAP_GRAMMAR_SQL_VERSION"),
                "sql",
                tree_sitter_sequel::LANGUAGE.into(),
            ),
            "protobuf" => (
                "tree-sitter-proto",
                env!("DEVMAP_GRAMMAR_PROTO_VERSION"),
                "protobuf",
                tree_sitter_proto::LANGUAGE.into(),
            ),
            "powershell" => (
                "tree-sitter-powershell",
                env!("DEVMAP_GRAMMAR_POWERSHELL_VERSION"),
                "powershell",
                tree_sitter_powershell::LANGUAGE.into(),
            ),
            "kotlin" => (
                "tree-sitter-kotlin-ng",
                env!("DEVMAP_GRAMMAR_KOTLIN_VERSION"),
                "kotlin",
                tree_sitter_kotlin_ng::LANGUAGE.into(),
            ),
            "svelte" => (
                "tree-sitter-svelte-ng",
                env!("DEVMAP_GRAMMAR_SVELTE_VERSION"),
                "svelte",
                tree_sitter_svelte_ng::LANGUAGE.into(),
            ),
            #[cfg(devmap_has_vendored_grammars)]
            "vue" => (
                "vendored/tree-sitter-vue",
                "ce8011a",
                "vue",
                crate::treesitter::vendored::vue(),
            ),
            "astro" => (
                "tree-sitter-astro-next",
                env!("DEVMAP_GRAMMAR_ASTRO_VERSION"),
                "astro",
                tree_sitter_astro_next::LANGUAGE.into(),
            ),
            // Deliberately unlinked (UNSAFE_GRAMMARS / MSVC VLAs). Fingerprint
            // must not call into a grammar that is not in the binary.
            "cobol" => return "unavailable:cobol".to_string(),
            #[cfg(devmap_has_vendored_grammars)]
            "liquid" => (
                "vendored/tree-sitter-liquid",
                "depth1",
                "liquid",
                crate::treesitter::vendored::liquid(),
            ),
            _ => return format!("unavailable:{language}"),
        };
    format!(
        "{package}@{package_version}:{variant}:abi{}",
        grammar.abi_version()
    )
}

/// Failed parses must never be admitted under a real content hash (closes X7).
pub fn cache_admits(outcome: &ParseOutcome) -> bool {
    !matches!(outcome, ParseOutcome::Failed { .. })
}

#[cfg(test)]
mod tests {
    use super::*;
    // Grammar-dependent. `cache_admits` is not, and its test below runs in both
    // configurations on purpose: gating a whole test module because part of it
    // needs a grammar is coverage removed from the shape an embedder ships.
    #[cfg(feature = "parse")]
    use crate::extract_file;

    #[test]
    fn test_x7_failed_extraction_not_cached() {
        let outcome = ParseOutcome::Failed {
            reason: "fatal".to_string(),
        };
        assert!(!cache_admits(&outcome));
    }

    /// Every linked grammar reports a distinct identity.
    ///
    /// Mutation testing deleted the `rust` and `go` match arms without a
    /// failure — those languages then fall to the `unavailable:` fallback,
    /// which changes the cache key for every file in them. A key that no longer
    /// matches means silent full re-extraction; a key that *collides* across
    /// languages means one language's payload can be served for another's file.
    /// The existing test only compared Python against JavaScript.
    /// The committed table a query-only build answers from is the one a
    /// parsing build computes, for every language `detect_language` can return.
    ///
    /// On a mismatch the message is the whole replacement table, so a grammar
    /// bump costs a paste rather than an investigation.
    #[test]
    #[cfg(feature = "parse")]
    fn the_committed_grammar_identities_are_the_compiled_ones() {
        let mut languages = crate::languages::declared_language_ids();
        // Detected by extension and declared through the fallback table, but
        // named here as well: its identity is the one composed from kernel
        // grammars, and a declaration change must not silently drop it.
        if !languages.contains(&"notebook") {
            languages.push("notebook");
        }
        let mut expected = Vec::new();
        let mut mismatched = Vec::new();
        for language in &languages {
            if !cfg!(devmap_has_vendored_grammars) && matches!(*language, "vue" | "liquid") {
                continue;
            }
            let compiled = grammar_version_for(language);
            if compiled != format!("unavailable:{language}") {
                expected.push(format!("    ({language:?}, {compiled:?}),"));
            }
            let committed = crate::languages::payload_grammar_identity(language);
            if committed != compiled {
                mismatched.push(format!(
                    "{language}: committed {committed:?}, compiled {compiled:?}"
                ));
            }
        }
        // A table row for a language this build does not declare is a row
        // nothing can ever look up — and a sign the registry renamed one.
        for (name, _) in crate::languages::PAYLOAD_GRAMMAR_IDENTITIES {
            if !languages.contains(name) {
                mismatched.push(format!("{name}: in the table but not a declared language"));
            }
        }
        assert!(
            mismatched.is_empty(),
            "PAYLOAD_GRAMMAR_IDENTITIES disagrees with the compiled grammars:\n  {}\n\n\
             Replace the table in languages.rs with:\n\
             pub const PAYLOAD_GRAMMAR_IDENTITIES: &[(&str, &str)] = &[\n{}\n];",
            mismatched.join("\n  "),
            expected.join("\n")
        );
        assert!(
            !crate::languages::PAYLOAD_GRAMMAR_IDENTITIES.is_empty(),
            "an empty table would agree with a build that linked no grammar"
        );
    }

    #[test]
    #[cfg(feature = "parse")]
    fn every_linked_grammar_has_a_distinct_real_identity() {
        let linked = [
            "python",
            "javascript",
            "typescript",
            "tsx",
            "rust",
            "go",
            "hcl",
            "java",
            "csharp",
            "php",
            "ruby",
            "c",
            "cpp",
            "objc",
            "cuda",
            "swift",
            "scala",
            "dart",
            "pascal",
            "lua",
            "luau",
            "r",
            "cfml",
            "erlang",
            "solidity",
            "nix",
            "kotlin",
            "svelte",
            "astro",
            "vue",
            "liquid",
            "protobuf",
            "powershell",
        ];
        let mut seen = std::collections::BTreeSet::new();
        for language in linked {
            if !cfg!(devmap_has_vendored_grammars) && matches!(language, "vue" | "liquid") {
                continue;
            }
            let identity = grammar_version_for(language);
            assert!(
                !identity.starts_with("unavailable:"),
                "{language} is a linked grammar and must report a real identity, got {identity}"
            );
            assert!(
                identity.contains("tree-sitter-"),
                "{language} identity must name its grammar package: {identity}"
            );
            assert!(
                seen.insert(identity.clone()),
                "{language} shares a cache identity with another language: {identity}"
            );
        }

        // An unlinked language is explicitly unavailable rather than silently
        // sharing someone else's identity.
        // VB.NET never had a grammar. COBOL's sources remain under vendor/ but
        // are deliberately not compiled (non-terminating scanner; MSVC VLAs).
        assert!(grammar_version_for("vb").starts_with("unavailable:"));
        assert_eq!(grammar_version_for("cobol"), "unavailable:cobol");
    }

    #[test]
    #[cfg(feature = "parse")]
    fn test_s14_grammar_version_is_language_specific() {
        let py = grammar_version_for("python");
        let js = grammar_version_for("javascript");
        assert!(py.starts_with("tree-sitter-python@"));
        assert!(js.starts_with("tree-sitter-javascript@"));
        assert_ne!(py, js);
        assert!(py.contains(":python:abi"));
    }

    #[test]
    #[cfg(feature = "parse")]
    fn test_s14_cache_key_uses_compiled_grammar_package_and_variant() {
        let ts = grammar_version_for("typescript");
        let tsx = grammar_version_for("tsx");
        assert!(ts.starts_with("tree-sitter-typescript@"));
        assert!(tsx.starts_with("tree-sitter-typescript@"));
        assert!(ts.contains(":typescript:abi"));
        assert!(tsx.contains(":tsx:abi"));
        assert_ne!(ts, tsx, "TS and TSX must not share a grammar identity");
    }

    #[test]
    #[cfg(feature = "parse")]
    fn test_cache_key_changes_with_content_hash() {
        let a = extract_file("a.py", "def a(): pass\n");
        let b = extract_file("b.py", "def b(): pass\n");
        assert_ne!(CacheKey::for_extraction(&a), CacheKey::for_extraction(&b));
    }

    #[test]
    #[cfg(feature = "parse")]
    fn extraction_schema_version_is_part_of_cache_identity() {
        let ext = extract_file("worker.py", "worker = Worker()\n");
        let key = CacheKey::for_extraction(&ext);
        assert!(key
            .analyzer_version
            .ends_with(&format!(":extract-v{EXTRACTION_SCHEMA_VERSION}")));
    }
}
