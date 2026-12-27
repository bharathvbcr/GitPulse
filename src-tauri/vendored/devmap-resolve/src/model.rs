use devmap_extract::agent_text::is_agent_unsafe;
use devmap_extract::model::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum LangFamily {
    Python,
    JsTs,
    Go,
    Rust,
    /// The C-like group: C, C++, Objective-C and CUDA (Metal rides the `cpp`
    /// grammar key). The identifier is kept from when Java and C# shared it,
    /// so ledger text (`family CStyle`) and serialized rows for this group are
    /// unchanged; only Java and C# rows moved, to [`Self::Java`] and
    /// [`Self::CSharp`].
    CStyle,
    /// Java. Not link-compatible with the C-like group or with C#, so a bare
    /// call here never binds a declaration there. Kotlin reaches Java through
    /// the JVM bridge (`jvm_qualified_member`), which is not family equality.
    Java,
    /// C#. See [`Self::Java`].
    CSharp,
    /// Swift and Kotlin are primary languages for this repository and each gets
    /// its own bucket rather than sharing `Generic`.
    ///
    /// Candidates are filtered by `*candidate_family == family`
    /// (`resolver.rs:507`), so `Generic` is not a neutral default — it is one
    /// shared namespace spanning Swift, Kotlin, Ruby, PHP, Lua, R, COBOL and
    /// Solidity. A bare `run()` in Swift could resolve to a Ruby `run()` at
    /// full confidence and the graph would carry a cross-language edge that
    /// cannot exist. Harmless only while neither language extracted calls;
    /// separating them before that lands is why this is here now.
    Swift,
    Kotlin,
    Ruby,
    Php,
    Scala,
    Lua,
    R,
    Dart,
    Erlang,
    Nix,
    Pascal,
    /// `sh`, `bash` and `zsh` all answer `detect_language` with `"shell"`, so
    /// one variant covers the family the grammar already merges.
    Shell,
    Solidity,
    Sql,
    Hcl,
    Protobuf,
    Powershell,
    /// Languages that extract **no calls**.
    ///
    /// Sharing one bucket was justified on the grounds that a language with no
    /// call sites contributes no edges to mis-resolve. That reasoning is sound
    /// and the premise kept going stale: embedded `<script>` extraction gave
    /// `.svelte`, `.vue`, `.astro` and `.liquid` files real calls while they
    /// still sat here, and a Svelte function bound to a Solidity contract
    /// method at 0.9 confidence — measured, not hypothesised.
    ///
    /// So `Generic` is now **inert** rather than merely unpopulated:
    /// [`LangFamily::admits`] refuses every cross-file resolution into or out of
    /// it. A language that lands here by mistake now produces a *missing* edge
    /// and an honest `generation_unresolved` row instead of a confident wrong
    /// one, which is the direction SC9 settled on — abstaining is correct,
    /// answering with the winner of a race is not.
    Generic,
}

impl LangFamily {
    pub fn from_lang(lang: &str) -> Self {
        match lang {
            "python" => LangFamily::Python,
            "javascript" | "typescript" | "tsx" | "jsx" => LangFamily::JsTs,
            "go" => LangFamily::Go,
            "rust" => LangFamily::Rust,
            // `cuda` was absent until SC31 gave the C family a call graph, at
            // which point its omission became observable: CUDA fell to
            // `Generic`, cross-family resolution never fired, and every
            // `cuda_forward` call sat in `generation_unresolved` while an
            // otherwise identical C->C cross-file call resolved. Metal needs no
            // entry here — it rides the `cpp` grammar key.
            "c" | "cpp" | "objc" | "cuda" => LangFamily::CStyle,
            "java" => LangFamily::Java,
            "csharp" => LangFamily::CSharp,
            // Template languages whose code lives in an embedded `<script>`.
            //
            // `crates/devmap-extract/src/embedded.rs` routes those regions back
            // through the TypeScript or JavaScript grammar under the outer
            // file's own path, so the symbols and calls recorded against a
            // `.svelte` file *are* JS/TS ones and legitimately resolve against
            // `.ts` and `.js` siblings. `LanguageSpec::embedded` names exactly
            // `typescript`/`tsx`/`javascript` (plus `css`/`html`, which no
            // linked grammar reads) for all four, and
            // `an_embedded_script_host_shares_its_script_family` asserts that
            // rather than trusting this comment.
            //
            // Before this arm they were `Generic`, which cost both directions:
            // `Widget.svelte::renderWidget` resolved to
            // `Vault.sol::Vault.helperOnlyInSolidity` at 0.9, and the same
            // file's call to a real `helpers.ts` export produced no edge at all.
            "svelte" | "vue" | "astro" | "liquid" | "html" => LangFamily::JsTs,
            "erlang" => LangFamily::Erlang,
            "nix" => LangFamily::Nix,
            "pascal" => LangFamily::Pascal,
            "shell" => LangFamily::Shell,
            "solidity" => LangFamily::Solidity,
            "sql" => LangFamily::Sql,
            "hcl" => LangFamily::Hcl,
            "protobuf" => LangFamily::Protobuf,
            "powershell" => LangFamily::Powershell,
            "swift" => LangFamily::Swift,
            "kotlin" => LangFamily::Kotlin,
            "ruby" => LangFamily::Ruby,
            "php" => LangFamily::Php,
            "scala" => LangFamily::Scala,
            // Luau shares Lua's bucket deliberately: it is a Lua superset and a
            // call genuinely can cross between them.
            "lua" | "luau" => LangFamily::Lua,
            "r" => LangFamily::R,
            "dart" => LangFamily::Dart,
            _ => LangFamily::Generic,
        }
    }

    /// Whether a call in `self` may resolve to a declaration in `other`.
    ///
    /// The single owner of the cross-family rule, because it was previously
    /// spelled `*candidate_family == family` in four places and each one had to
    /// be correct independently.
    ///
    /// Two clauses, and the second is the one that is new. Equality keeps a
    /// Python call from binding a Go function. `self != Generic` keeps a
    /// language that was *misfiled* into the catch-all from binding another
    /// language that was misfiled into the same catch-all — which is not a
    /// hypothetical: `svelte` and `solidity` shared `Generic` and produced
    /// `Widget.svelte::renderWidget -> Vault.sol::Vault.helperOnlyInSolidity`
    /// at 0.9.
    ///
    /// Stated over the *bucket* rather than over the languages in it, because
    /// the list of languages in it is exactly the thing that keeps going stale.
    /// `Generic` means "no evidence that a call here can resolve anywhere", and
    /// the honest response to no evidence is to abstain: the call is still
    /// recorded in `generation_unresolved`, so nothing goes missing silently.
    pub fn admits(self, other: Self) -> bool {
        self == other && self != LangFamily::Generic
    }

    /// Deterministic lowercase scope identifier used as `scope_id` for
    /// `scope_kind = 'lang'` rows in `generation_scoped_attribution_buckets`.
    pub fn scope_id(self) -> &'static str {
        match self {
            LangFamily::Python => "python",
            LangFamily::JsTs => "js_ts",
            LangFamily::Go => "go",
            LangFamily::Rust => "rust",
            LangFamily::CStyle => "c_style",
            LangFamily::Java => "java",
            LangFamily::CSharp => "csharp",
            LangFamily::Swift => "swift",
            LangFamily::Kotlin => "kotlin",
            LangFamily::Ruby => "ruby",
            LangFamily::Php => "php",
            LangFamily::Scala => "scala",
            LangFamily::Lua => "lua",
            LangFamily::R => "r",
            LangFamily::Dart => "dart",
            LangFamily::Erlang => "erlang",
            LangFamily::Nix => "nix",
            LangFamily::Pascal => "pascal",
            LangFamily::Shell => "shell",
            LangFamily::Solidity => "solidity",
            LangFamily::Sql => "sql",
            LangFamily::Hcl => "hcl",
            LangFamily::Protobuf => "protobuf",
            LangFamily::Powershell => "powershell",
            LangFamily::Generic => "generic",
        }
    }

    /// Every [`LangFamily`] variant in deterministic order.
    pub const ALL: &'static [LangFamily] = &[
        LangFamily::Python,
        LangFamily::JsTs,
        LangFamily::Go,
        LangFamily::Rust,
        LangFamily::CStyle,
        LangFamily::Java,
        LangFamily::CSharp,
        LangFamily::Swift,
        LangFamily::Kotlin,
        LangFamily::Ruby,
        LangFamily::Php,
        LangFamily::Scala,
        LangFamily::Lua,
        LangFamily::R,
        LangFamily::Dart,
        LangFamily::Erlang,
        LangFamily::Nix,
        LangFamily::Pascal,
        LangFamily::Shell,
        LangFamily::Solidity,
        LangFamily::Sql,
        LangFamily::Hcl,
        LangFamily::Protobuf,
        LangFamily::Powershell,
        LangFamily::Generic,
    ];
}

/// The evidence tier of a [`Resolution`], without its payload.
///
/// This is what the honesty invariants are stated over — [`Self::confidence`]
/// is a function of the kind alone — and it is the kind, not the payload, that
/// the store persists per edge (`generation_edges.resolution`) and that the
/// artifacts label each edge with. One enum, one spelling, one confidence
/// table: a variant added to [`Resolution`] stops compiling in
/// [`Resolution::kind`] until someone decides how it is persisted and what it
/// entitles, and no second hand-written table in another crate can drift from
/// this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResolutionKind {
    SameFile,
    SamePackage,
    ImportScoped,
    ReceiverType,
    /// One target a language server named for an opt-in compiler pass.
    ///
    /// Confidence is [`Confidence::HIGH`], strictly below the deterministic
    /// parse rungs (`ReceiverType` and above), so a compiler claim never
    /// outranks evidence the resolver itself produced from the syntax.
    LanguageServer,
    UniqueGlobal,
    AmbiguousGlobal,
    /// An interface or virtual candidate set a language server returned.
    ///
    /// Confidence is [`Confidence::SPECULATIVE`], excluded from default walks
    /// the same way [`Self::AmbiguousGlobal`] is.
    LanguageServerDispatch,
    /// A call through an interface (or protocol, or trait) bound to every
    /// in-repo type that implements the method it names.
    ///
    /// Each candidate is a possible runtime target — evidence from the type
    /// system, unlike a name collision — so it earns an edge where an
    /// [`Self::AmbiguousGlobal`] candidate does, at [`Confidence::LOW`]: inside
    /// the default walk, below `min_rung: high`. The edge carries the interface
    /// method as `via`. The number of candidates bounds its precision, not its
    /// correctness: with one implementer it is a call in fact.
    Dispatch,
    Unresolved,
    Structural,
}

impl ResolutionKind {
    /// Every kind, in declaration order. What [`Self::from_label`] searches and
    /// what a table generated from the enum (the store's SQL check) iterates.
    pub const ALL: [ResolutionKind; 11] = [
        ResolutionKind::SameFile,
        ResolutionKind::SamePackage,
        ResolutionKind::ImportScoped,
        ResolutionKind::ReceiverType,
        ResolutionKind::LanguageServer,
        ResolutionKind::UniqueGlobal,
        ResolutionKind::AmbiguousGlobal,
        ResolutionKind::LanguageServerDispatch,
        ResolutionKind::Dispatch,
        ResolutionKind::Unresolved,
        ResolutionKind::Structural,
    ];

    /// The confidence a rung entitles an edge to.
    ///
    /// - `SameFile`, `SamePackage`, `ImportScoped`, `ReceiverType` —
    ///   deterministic: the declaration is in this file, or in this file's
    ///   package block, or the import or the receiver's type names it outright.
    /// - `LanguageServer` — one target a language server named
    ///   ([`Confidence::HIGH`], below every deterministic parse rung).
    /// - `UniqueGlobal` — exactly one declaration of that name in the family.
    /// - `AmbiguousGlobal` — several matches and no way to choose (G5). Carried
    ///   only by a ledger row, never by an edge (S2).
    /// - `LanguageServerDispatch` — a language-server candidate set, scored
    ///   like `AmbiguousGlobal` so default walks exclude it.
    /// - `Unresolved` — no edge is ever built from this variant. It scores at
    ///   the floor so that an edge built from it by mistake sorts below every
    ///   honest one rather than above them.
    /// - `Structural` — not a resolved reference at all: a relation the graph
    ///   asserts about its own shape, whose certainty comes from a declaration
    ///   the file carries outright (a Go package clause).
    pub fn confidence(self) -> Confidence {
        match self {
            ResolutionKind::SameFile
            | ResolutionKind::SamePackage
            | ResolutionKind::ImportScoped
            | ResolutionKind::ReceiverType
            | ResolutionKind::Structural => Confidence::DETERMINISTIC,
            ResolutionKind::LanguageServer | ResolutionKind::UniqueGlobal => Confidence::HIGH,
            ResolutionKind::Dispatch => Confidence::LOW,
            ResolutionKind::AmbiguousGlobal
            | ResolutionKind::LanguageServerDispatch
            | ResolutionKind::Unresolved => Confidence::SPECULATIVE,
        }
    }

    /// The stored spelling. The one owner of it: `save_generation` writes this
    /// and [`Self::from_label`] reads it back, so the two cannot disagree.
    pub fn label(self) -> &'static str {
        match self {
            ResolutionKind::SameFile => "SameFile",
            ResolutionKind::SamePackage => "SamePackage",
            ResolutionKind::ImportScoped => "ImportScoped",
            ResolutionKind::ReceiverType => "ReceiverType",
            ResolutionKind::LanguageServer => "LanguageServer",
            ResolutionKind::UniqueGlobal => "UniqueGlobal",
            ResolutionKind::AmbiguousGlobal => "AmbiguousGlobal",
            ResolutionKind::LanguageServerDispatch => "LanguageServerDispatch",
            ResolutionKind::Dispatch => "Dispatch",
            ResolutionKind::Unresolved => "Unresolved",
            ResolutionKind::Structural => "Structural",
        }
    }

    /// Decode a stored spelling. `None` for one this binary does not know —
    /// which the caller must treat as an error, never as some neighbouring
    /// tier: it means the store was written by a binary that knows a rung this
    /// one does not, and rounding it would put a confidence claim on an edge
    /// whose evidence this binary cannot read.
    pub fn from_label(label: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|kind| kind.label() == label)
    }
}

/// Where an edge's evidence tier came from.
///
/// The distinction is the point of persisting the kind. An edge the resolver
/// just built carries its own evidence; one re-read from a generation written
/// after the column existed carries what the resolver recorded; one re-read
/// from an older generation carries a guess made from the row's file layout.
/// A guess that presents itself as a reading is the shape this codebase treats
/// as the expensive failure, so the three are never spelled the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResolutionSource {
    /// The resolver built this edge in this process; the payload is in
    /// [`ResolvedEdge::resolution`].
    Resolver,
    /// Read from `generation_edges.resolution`, as the resolver recorded it.
    Stored,
    /// Inferred from the row, because the generation predates the column.
    Reconstructed,
}

impl ResolutionSource {
    pub fn label(self) -> &'static str {
        match self {
            ResolutionSource::Resolver => "resolver",
            ResolutionSource::Stored => "stored",
            ResolutionSource::Reconstructed => "reconstructed",
        }
    }
}

/// An edge's evidence tier, and whether it was resolved, read or guessed.
///
/// What travels with an edge across the store round trip. The full
/// [`Resolution`] payload does not — an `ImportScoped` row does not carry
/// `imported_from` — so this is the type a re-read edge answers "what was this
/// resolved by" with, and [`ResolvedEdge::resolution`] stays `None` on that
/// path rather than holding a payload invented to fill the variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Evidence {
    pub kind: ResolutionKind,
    pub source: ResolutionSource,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Resolution {
    SameFile {
        target_symbol: String,
        target_file: String,
    },
    /// X45. The declaration is in another file of **this file's package**.
    ///
    /// Go puts every package-level identifier in the package block, so a bare
    /// name written in `search/rank.go` reaches `search/provider.go` with no
    /// import and no ambiguity — the language resolves it, not a name count.
    /// None of the other rungs can say that: the declaration is not in this
    /// file, no import names it, no receiver was typed, and the two global
    /// tiers are defined by how many matches the *family* holds, which is a
    /// different question with a different answer.
    ///
    /// `package_name` is carried because a directory is not a package: a
    /// directory holds `package foo` and its external test package `foo_test`,
    /// and the two do not share a scope.
    SamePackage {
        target_symbol: String,
        target_file: String,
        package_name: String,
    },
    ImportScoped {
        target_symbol: String,
        target_file: String,
        imported_from: String,
    },
    ReceiverType {
        target_symbol: String,
        target_file: String,
        receiver_type: String,
    },
    /// One target a language server named under `devmap build --lsp`.
    ///
    /// `server` / `server_version` travel on the edge payload (`details` and
    /// this variant) so a later reader can see which binary claimed the edge.
    /// Never produced by a bare-name fallback: unresolved sites stay in the
    /// ledger unless a server actually names a target inside the repository.
    LanguageServer {
        target_symbol: String,
        target_file: String,
        server: String,
        server_version: String,
    },
    UniqueGlobal {
        target_symbol: String,
        target_file: String,
        family: LangFamily,
    },
    /// Several in-repo namesakes of a bare name and no evidence that picks one.
    /// Recorded on the site's ledger row with the complete candidate list; no
    /// edge is ever built from it (S2).
    AmbiguousGlobal {
        candidates: Arc<[(String, String)]>, // shared immutable (file_path, symbol_name)
        family: LangFamily,
    },
    /// An [`Self::AmbiguousGlobal`] site whose candidate list a resolution
    /// budget cut short — or whose lookup a budget skipped outright.
    ///
    /// Carried only by the site's ledger row, like the variant it stands in
    /// for, and never by an edge. `candidates` is the **retained prefix** of
    /// the sorted list (empty when the lookup was skipped), `total` the number
    /// of distinct targets the name really has (`None` when the lookup never
    /// ran, so the count is unknown, not zero), and `limit` names the budget
    /// that was exceeded. A reader that needs the *complete* candidate set must
    /// treat a row of this kind as "the name may name more than is listed":
    /// liveness reads it that way.
    ///
    /// Its own variant, not a field on `AmbiguousGlobal`, so the stored text of
    /// every complete ambiguity row — the overwhelming majority — is unchanged.
    CappedGlobal {
        candidates: Arc<[(String, String)]>, // retained prefix, shared like AmbiguousGlobal's
        total: Option<usize>,
        limit: Arc<str>,
        family: LangFamily,
    },
    /// An interface or virtual candidate set a language server returned.
    ///
    /// Speculative, like [`Self::AmbiguousGlobal`]: default walks exclude it.
    LanguageServerDispatch {
        candidates: Arc<[(String, String)]>, // shared immutable (file_path, symbol_name)
        server: String,
        server_version: String,
    },
    /// See [`ResolutionKind::Dispatch`]. `via_*` name the interface method the
    /// call was written against; `candidates` are the implementing methods, one
    /// edge each.
    Dispatch {
        candidates: Arc<[(String, String)]>, // shared immutable (file_path, symbol_name)
        via_file: String,
        via_symbol: String,
    },
    Unresolved {
        reason: String,
    },
    /// A relation the graph asserts about its own shape rather than a reference
    /// one symbol makes to another: the synthetic Go package node that every
    /// file of a package is a member of.
    ///
    /// A separate variant because `SameFile` was doing this job and saying
    /// something untrue while it did. That rung means "the declaration is in
    /// this very file", and the package star edge runs from `geo/measure.go` to
    /// `package:geo/geo` — two different names — so an edge whose evidence
    /// claimed they were one file was the only shape in the emitted graph where
    /// `resolution` and the edge disagreed about where the target lives. The
    /// tier is unchanged and deserved: a Go package clause is written at the top
    /// of the file, which is as deterministic as evidence gets.
    Structural {
        target_symbol: String,
        target_file: String,
    },
    /// Exactly one declaration in a namespace kept apart from the code ladder
    /// answers this name, and it is not in the file that names it. Two such
    /// namespaces exist: markup and stylesheet identities (a global
    /// stylesheet's `.btn`, reached from a component that writes
    /// `class="btn"`), and entry points a runtime dispatches by name (a Metal
    /// kernel, reached from a Rust `pipeline("…")` string).
    ///
    /// The same rung as [`Self::UniqueGlobal`] and rated identically — one
    /// declaration of that name, so there is nothing to choose between — but a
    /// separate variant because `UniqueGlobal` carries a [`LangFamily`] and this
    /// rung has none to carry. A `.btn` in `app.css` is named by a Svelte
    /// component, a Vue one and a plain `.html` page alike, and a kernel is
    /// named from Rust, Swift or Objective-C; the namespace searched spans every
    /// language. Filling that
    /// field in would have meant either naming a family the rung never consulted
    /// or writing `Generic`, which
    /// [`LangFamily::admits`](crate::model::LangFamily::admits) defines as inert
    /// — an edge whose own evidence says cross-file resolution was refused.
    UniqueNamespaced {
        target_symbol: String,
        target_file: String,
    },
    // Stored blobs name a variant by its position: add new ones at the end.
    /// One target an offline SCIP index named under `DEVMAP_EXP_HYBRID_ENRICH=1`.
    ///
    /// `indexer` / `indexer_version` travel on the edge payload (`details` and
    /// this variant) so syntax edges, LSP edges, and SCIP edges remain
    /// auditable and separable. Persisted under [`ResolutionKind::LanguageServer`]
    /// (`Confidence::HIGH`, strictly below deterministic syntax rungs) so the
    /// store schema version stays backward-compatible.
    Scip {
        target_symbol: String,
        target_file: String,
        indexer: String,
        indexer_version: String,
    },
    /// Multiple in-repo targets an offline SCIP index named for one site.
    ///
    /// Speculative, like [`Self::LanguageServerDispatch`]: default walks
    /// exclude it, and it never falls through to [`Self::UniqueGlobal`].
    ScipDispatch {
        candidates: Arc<[(String, String)]>,
        indexer: String,
        indexer_version: String,
    },
}

impl Resolution {
    /// The evidence tier, without the payload. See [`ResolutionKind`].
    ///
    /// Exhaustive on purpose: a new variant must say here which rung it is
    /// before anything can persist or score it.
    pub fn kind(&self) -> ResolutionKind {
        match self {
            Resolution::SameFile { .. } => ResolutionKind::SameFile,
            Resolution::SamePackage { .. } => ResolutionKind::SamePackage,
            Resolution::ImportScoped { .. } => ResolutionKind::ImportScoped,
            Resolution::ReceiverType { .. } => ResolutionKind::ReceiverType,
            Resolution::LanguageServer { .. } | Resolution::Scip { .. } => {
                ResolutionKind::LanguageServer
            }
            Resolution::UniqueGlobal { .. } => ResolutionKind::UniqueGlobal,
            // A capped row is the same rung with less evidence kept; persisted
            // under the same label, so no stored generation changes meaning.
            Resolution::AmbiguousGlobal { .. } | Resolution::CappedGlobal { .. } => {
                ResolutionKind::AmbiguousGlobal
            }
            Resolution::LanguageServerDispatch { .. } | Resolution::ScipDispatch { .. } => {
                ResolutionKind::LanguageServerDispatch
            }
            Resolution::Dispatch { .. } => ResolutionKind::Dispatch,
            Resolution::Unresolved { .. } => ResolutionKind::Unresolved,
            Resolution::Structural { .. } => ResolutionKind::Structural,
            // The same rung as UniqueGlobal: one declaration of the name in the
            // repository. Persisted under the same label, so no stored
            // generation and no schema check changes meaning.
            Resolution::UniqueNamespaced { .. } => ResolutionKind::UniqueGlobal,
        }
    }

    /// The confidence this evidence entitles an edge to — a function of the
    /// kind alone, so the table lives on [`ResolutionKind::confidence`] where
    /// the store's read-side check can apply it to a kind it decoded without
    /// the payload.
    pub fn confidence(&self) -> Confidence {
        self.kind().confidence()
    }

    /// Whether this resolution is one candidate of several rather than a
    /// binding: an ambiguous name match, a language server's candidate set, or
    /// an interface call with more than one implementer.
    ///
    /// The one owner of the question liveness and cluster passes ask before
    /// letting an edge count as *reaching* its target. A dispatch with exactly
    /// one implementer is a call in fact, so it is not in this set.
    pub fn is_unproven_candidate_set(&self) -> bool {
        match self {
            Resolution::AmbiguousGlobal { .. }
            | Resolution::CappedGlobal { .. }
            | Resolution::LanguageServerDispatch { .. }
            | Resolution::ScipDispatch { .. } => true,
            Resolution::Dispatch { candidates, .. } => candidates.len() > 1,
            _ => false,
        }
    }

    /// The single `(file, symbol)` this resolution names, or `None` for the two
    /// variants that name no single target.
    ///
    /// The resolution *is* the record of what was found. The call ladder used
    /// to carry a second copy of these two strings beside it and emit edges
    /// from that copy, which is the same shape as the `confidence`/`resolution`
    /// drift above: two fields obliged to agree, with nothing obliging them.
    pub fn target(&self) -> Option<(&str, &str)> {
        match self {
            Resolution::SameFile {
                target_symbol,
                target_file,
            }
            | Resolution::SamePackage {
                target_symbol,
                target_file,
                ..
            }
            | Resolution::ImportScoped {
                target_symbol,
                target_file,
                ..
            }
            | Resolution::ReceiverType {
                target_symbol,
                target_file,
                ..
            }
            | Resolution::LanguageServer {
                target_symbol,
                target_file,
                ..
            }
            | Resolution::Scip {
                target_symbol,
                target_file,
                ..
            }
            | Resolution::UniqueGlobal {
                target_symbol,
                target_file,
                ..
            }
            | Resolution::Structural {
                target_symbol,
                target_file,
            }
            | Resolution::UniqueNamespaced {
                target_symbol,
                target_file,
            } => Some((target_file.as_str(), target_symbol.as_str())),
            // Several targets, or none: neither can answer "which one".
            Resolution::AmbiguousGlobal { .. }
            | Resolution::CappedGlobal { .. }
            | Resolution::LanguageServerDispatch { .. }
            | Resolution::ScipDispatch { .. }
            | Resolution::Dispatch { .. }
            | Resolution::Unresolved { .. } => None,
        }
    }
}

/// Symbol access semantics recorded on an `EdgeKind::References` edge.
///
/// `Unrecorded` is kept strictly distinct from `Read` so a site whose access
/// mode was not classified is never silently folded into read provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessMode {
    Read,
    Write,
    ReadWrite,
    Unrecorded,
}

impl AccessMode {
    /// Every access mode, in deterministic wire order.
    pub const ALL: &'static [AccessMode] = &[
        AccessMode::Read,
        AccessMode::Write,
        AccessMode::ReadWrite,
        AccessMode::Unrecorded,
    ];

    /// The canonical wire label (`read`, `write`, `read_write`, `unrecorded`).
    pub const fn label(self) -> &'static str {
        match self {
            AccessMode::Read => "read",
            AccessMode::Write => "write",
            AccessMode::ReadWrite => "read_write",
            AccessMode::Unrecorded => "unrecorded",
        }
    }

    /// Parse a caller-supplied wire name. Unknown names return `None` so
    /// callers refuse typos rather than defaulting.
    pub fn parse(name: &str) -> Option<AccessMode> {
        AccessMode::ALL
            .iter()
            .copied()
            .find(|mode| mode.label() == name)
    }
}

impl std::fmt::Display for AccessMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedEdge {
    pub source_file: String,
    pub target_file: String,
    pub source_symbol: String,
    pub target_symbol: String,
    pub edge_kind: EdgeKind,
    pub confidence: Confidence,
    /// Shared, never cloned per edge.
    ///
    /// One ambiguous call with N candidates fans out into N edges. Giving each
    /// edge its own copy of the N-element candidate list makes a single call
    /// site cost N² owned strings: on a Go-heavy repository that measured
    /// 72.6M pairs and 8.5 GiB of the 10.45 GiB peak, held across the whole
    /// sort. `Arc` shares one allocation across the fan-out.
    ///
    /// `Arc<T>` delegates `Debug`, `PartialEq` and (via serde's `rc` feature)
    /// `Serialize` to `T`, so the sort comparator, the dedup predicate and any
    /// serialized form are byte-for-byte what they were before.
    pub resolution: Option<Arc<Resolution>>,
    /// The evidence tier and where it came from — the part of `resolution`
    /// that survives the store round trip. `Some(.., Resolver)` from
    /// [`Self::resolved`]; `Some(.., Stored | Reconstructed)` on an edge
    /// re-read from a generation; `None` only on an edge built by hand.
    #[serde(default)]
    pub evidence: Option<Evidence>,
    pub details: Option<String>,
    /// Optional read/write/read_write/unrecorded access metadata on
    /// `EdgeKind::References` edges. Omitted from the wire form when `None` so
    /// existing consumers see byte-compatible responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<AccessMode>,
}

impl ResolvedEdge {
    /// Build an edge from its evidence. **The only constructor this crate
    /// uses**, so `confidence` cannot disagree with `resolution`.
    ///
    /// The fields stay public because `devmap-query`'s `stored_edge_to_resolved`
    /// rebuilds an edge from a database row, and that read path lives in
    /// another crate. The row carries the evidence *kind*
    /// (`generation_edges.resolution`) and not the payload, so a re-read edge
    /// fills `evidence` and leaves `resolution` `None`; the invariant is held
    /// by routing every *write* through here, by the store's read-side check
    /// that a stored confidence matches its stored kind, and by
    /// `every_edge_confidence_matches_the_evidence_it_names`, which re-checks
    /// it over the whole emitted graph rather than trusting it.
    pub fn resolved(
        source_file: String,
        target_file: String,
        source_symbol: String,
        target_symbol: String,
        edge_kind: EdgeKind,
        resolution: Arc<Resolution>,
        details: Option<String>,
    ) -> Self {
        ResolvedEdge {
            source_file,
            target_file,
            source_symbol,
            target_symbol,
            edge_kind,
            confidence: resolution.confidence(),
            evidence: Some(Evidence {
                kind: resolution.kind(),
                source: ResolutionSource::Resolver,
            }),
            resolution: Some(resolution),
            details,
            access_mode: None,
        }
    }
}

/// Why a call produced no edge.
///
/// SC18. Every call that failed the ladder used to be recorded identically, so
/// 380k rows of `len`, `append`, `Fatalf` and `useState` — none of which *can*
/// resolve, because no indexed file declares them — sat alongside the genuine
/// failures that indicate a defect. That made the ledger unusable as a signal:
/// SC17's two extraction bugs were only found by hand-reading the top-N.
///
/// The distinction is drawn from evidence, never from a guess about what a name
/// looks like. Anything without evidence stays `Unresolved`, so the tier that
/// means "we failed" can only ever over-report, never hide a real defect.
///
/// Deliberately **not** a `Resolution` variant. `Resolution` describes how an
/// edge resolved and is carried on every `ResolvedEdge`, where it feeds the sort
/// comparator, the dedup predicate and the determinism digest. This describes
/// why there is no edge, which is a different question with a different owner.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnresolvedClass {
    /// Declared by the language itself, per its specification — `len` and
    /// `append` in Go, `print` in Python. A closed set, so membership is a fact
    /// rather than a heuristic. No indexed file can ever declare these.
    Builtin,
    /// Supplied by the *runtime* that hosts the program, not by the language:
    /// `setTimeout`, `fetch`, `structuredClone`, `require`.
    ///
    /// Separate from `Builtin` because the authority behind the claim is
    /// different, and the authority is what makes the classification worth
    /// anything. No edition of ECMA-262 declares `setTimeout`; WHATWG HTML and
    /// the Node.js global-objects documentation do. Folding these into
    /// `Builtin` would say "the language declares this" about something the
    /// language says nothing about — a claim not in evidence, which is the one
    /// thing this enum must never do.
    ///
    /// `environment` names the runtime that is the authority for this entry:
    /// `"web"`, `"node"` or `"web+node"`. It is the counterpart of `External`'s
    /// module — the cited source, carried so the tier can be audited instead of
    /// trusted.
    HostGlobal { environment: String },
    /// A bare call to a name the *enclosing symbol itself* declares: a
    /// parameter, a method receiver, or a value it constructed.
    ///
    /// `handler("…")` inside `fn t() { let handler = |s| …; }`, or `fn(x)`
    /// where `fn` is that function's own parameter. The callee is a value in
    /// scope, invoked as a callback; there is no cross-file symbol to find, so
    /// the ladder failing is the correct outcome rather than a defect.
    ///
    /// The evidence is the enclosing scope's own binding table and nothing
    /// else. Deliberately **not** the file-wide one: a binding belongs to one
    /// scope, and reusing a file-wide fallback here is exactly the SC9/SC25
    /// shape that once declared a local type's method external at full
    /// confidence. See the lookup in `classify_unresolved`.
    LocalBinding,
    /// Bound by an import whose module specifier did not resolve to any indexed
    /// file. The import statement is the evidence: the name demonstrably comes
    /// from outside the corpus, so failing to resolve it is correct behaviour.
    ///
    /// Covers two shapes, both import-proven: a bare call to an imported name
    /// (`useState()`), and a method on a receiver that is either an imported
    /// module handle (`strings.TrimSpace()`) or a value whose *declared type*
    /// comes from an import (`t.Fatalf()` where `t` is a `*testing.T`).
    External { module: String },
    /// A method call whose receiver exists but could not be typed, on a member
    /// that some symbol of the caller's language family does declare.
    ///
    /// `expect(...).toBe(...)`, `value.unwrap()`, `items.append(x)` — the
    /// receiver is an expression or an untyped local, so naming its owner needs
    /// real type inference, which a syntax-directed extractor does not do.
    ///
    /// Split out because it is a *known structural limitation*, not a defect.
    /// Leaving it merged with `Unresolved` is what made that tier unreadable:
    /// it drowned the bare-name failures that actually indicate an extraction
    /// or resolution bug. A member no symbol of the family declares is
    /// [`NoNamesake`] instead: there is no owner for inference to find.
    UninferredReceiver,
    /// A method call whose receiver **was** typed — an indexed type, with every
    /// package it embeds from read in full — and that type declares, embeds and
    /// is promoted no member of that name.
    ///
    /// Not [`UninferredReceiver`]: that class says the receiver's type is the
    /// unknown, which sends a reader after type inference. Here the type is
    /// known, so the miss is about the *member* — generated code, a method added
    /// by a build-tagged file the index did not hold, or a call the program
    /// does not compile. Unexplained, like the three classes that may hide an
    /// edge.
    UnresolvedMember,
    /// A call or reference that failed every ladder rung, and **no indexed
    /// symbol that could be its target carries that name**: for a bare name,
    /// no symbol anywhere; for a member on a receiver, no symbol of the
    /// caller's language family.
    ///
    /// Distinct from [`Unresolved`] and [`UninferredReceiver`]: when the corpus
    /// has no namesake, the miss cannot be an extraction gap or an untyped
    /// receiver pointing at a declaration we failed to bind — there is nothing
    /// to bind. Kept in the ledger for completeness; excluded from gap
    /// numerators that treat [`Unresolved`] as a defect count.
    NoNamesake,
    /// A receiver that is a **module path** into this crate (`crate::`,
    /// `super::`, `self::`, or a path rooted at a module this file's own `mod`
    /// / `use` tree names) rather than a value whose type went uninferred.
    ///
    /// The path shape is affirmative evidence — the same argument
    /// [`External`] makes for `std::fs` — so these rows are not bare defects.
    /// A miss still means the named item was not indexed; it does not mean the
    /// classifier guessed.
    ModulePath,
    /// A bare-name call, in a corpus that indexes every file, that its
    /// enclosing scope does not declare and that matched no language builtin,
    /// no host global and no import — **and** at least one indexed symbol
    /// shares that bare name (so the miss may be a real bind failure).
    ///
    /// Also the tier for a use bound by an import whose specifier is
    /// **repo-relative** (`.helpers`, `./util`, `super::x`, `crate::y`) and
    /// whose target is not indexed. Such a specifier resolves against the
    /// importing file's own directory, so it cannot name anything outside the
    /// corpus: failing to resolve it is an index gap — gitignored, over the
    /// size cap, generated — and an index gap is worth acting on. Calling it
    /// `External` would file it under "expected".
    ///
    /// **This is the primary tier that indicates a defect** among bare names —
    /// every other outcome is explained by evidence. It is the tier to read
    /// when hunting bugs. See also [`NoNamesake`] and [`ModulePath`].
    Unresolved,
}

impl UnresolvedClass {
    /// Stable name for persistence and reporting.
    pub fn label(&self) -> &'static str {
        match self {
            UnresolvedClass::Builtin => "builtin",
            UnresolvedClass::HostGlobal { .. } => "host_global",
            UnresolvedClass::LocalBinding => "local_binding",
            UnresolvedClass::External { .. } => "external",
            UnresolvedClass::UninferredReceiver => "uninferred_receiver",
            UnresolvedClass::UnresolvedMember => "unresolved_member",
            UnresolvedClass::NoNamesake => "no_namesake",
            UnresolvedClass::ModulePath => "module_path",
            UnresolvedClass::Unresolved => "unresolved",
        }
    }

    /// Whether this miss has affirmative evidence that no edge was ever
    /// findable — a builtin, a host global, an external import, a name nothing
    /// declares, a module path. The other three classes are sites where a
    /// repository symbol may be the target the resolver could not bind.
    ///
    /// The one owner of the split: `resolution_rate` counts `explained_sites`
    /// with it, and the ledger reads filter stored labels through
    /// [`UNATTRIBUTED_LABELS`], which a test pins to this.
    pub fn is_explained(&self) -> bool {
        matches!(
            self,
            UnresolvedClass::Builtin
                | UnresolvedClass::HostGlobal { .. }
                | UnresolvedClass::External { .. }
                | UnresolvedClass::NoNamesake
                | UnresolvedClass::ModulePath
        )
    }
}

/// The persisted [`UnresolvedClass::label`]s of the classes that are not
/// [`UnresolvedClass::is_explained`] — the sites that may hide an edge.
pub const UNATTRIBUTED_LABELS: &[&str] = &[
    "local_binding",
    "uninferred_receiver",
    "unresolved_member",
    "unresolved",
];

#[cfg(test)]
mod unattributed_label_tests {
    use super::{UnresolvedClass, UNATTRIBUTED_LABELS};

    #[test]
    fn the_unattributed_labels_are_exactly_the_unexplained_classes() {
        let every = [
            UnresolvedClass::Builtin,
            UnresolvedClass::HostGlobal {
                environment: "web".into(),
            },
            UnresolvedClass::LocalBinding,
            UnresolvedClass::External {
                module: "react".into(),
            },
            UnresolvedClass::UninferredReceiver,
            UnresolvedClass::UnresolvedMember,
            UnresolvedClass::NoNamesake,
            UnresolvedClass::ModulePath,
            UnresolvedClass::Unresolved,
        ];
        for class in &every {
            // Exhaustive on purpose: a new class fails to compile here until
            // it is added to `every` above.
            match class {
                UnresolvedClass::Builtin
                | UnresolvedClass::HostGlobal { .. }
                | UnresolvedClass::LocalBinding
                | UnresolvedClass::External { .. }
                | UnresolvedClass::UninferredReceiver
                | UnresolvedClass::UnresolvedMember
                | UnresolvedClass::NoNamesake
                | UnresolvedClass::ModulePath
                | UnresolvedClass::Unresolved => {}
            }
            assert_eq!(
                UNATTRIBUTED_LABELS.contains(&class.label()),
                !class.is_explained(),
                "{class:?}"
            );
        }
        assert_eq!(
            every.iter().filter(|class| !class.is_explained()).count(),
            UNATTRIBUTED_LABELS.len()
        );
    }
}

/// Which edge family a ledger row failed to produce.
///
/// The ledger used to cover calls only, while an unresolvable *reference* and
/// an unbindable *route handler* were dropped without trace — so the completeness
/// ledger `devmap build` prints was a partial denominator presented as a total.
/// Recording all three in one vector needs a discriminator, or the tiers stop
/// meaning anything: "uninferred receiver" is a statement about a call, and a
/// route that failed to bind is not a call at all.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnresolvedKind {
    /// An invocation the resolution ladder could not attribute.
    Call,
    /// A non-call use — a type annotation, a qualifier, a member access — that
    /// the resolution rungs ran on and could not attribute.
    ///
    /// **Scope, stated because the number is read as coverage:** this covers
    /// every reference rung that *runs*. It excludes the one the resolver
    /// declines — a bare `Name` in value position, which
    /// `resolve_name_reference` stops before the global lookup for, so that
    /// `except Exception as e` cannot bind to an unrelated `def e`. A `Name`
    /// carrying a receiver *is* covered, because the member rungs run for it.
    ///
    /// The declined rung is not recorded because there is no tier that means
    /// "not attempted": filing it under `UnresolvedClass::Unresolved` would
    /// claim a check ran and failed when it never ran, and would put ~33k
    /// local-variable mentions per 150 files into the tier that holds 9 real
    /// defects. Closing that gap needs a new `UnresolvedClass` variant, which
    /// is matched exhaustively outside this crate.
    Reference,
    /// A route whose handler name did not bind to any symbol. Distinct because
    /// `HandlesRoute` is what tells liveness a handler is reached from outside
    /// the call graph: a route that failed to bind leaves its handler looking
    /// dead, and that must not read the same as a route with no named handler.
    Route,
    /// A **repo-relative** import specifier that named no indexed file, so no
    /// `Imports` edge exists for it.
    ///
    /// Only relative specifiers are recorded. `import "strings"` naming no
    /// indexed file is the expected case and carries no information; `from
    /// .helpers import thing` naming no indexed file is an index gap, and the
    /// edge that should exist is missing.
    Import,
}

impl UnresolvedKind {
    /// Stable name for persistence and reporting.
    pub fn label(&self) -> &'static str {
        match self {
            UnresolvedKind::Call => "call",
            UnresolvedKind::Reference => "reference",
            UnresolvedKind::Route => "route",
            UnresolvedKind::Import => "import",
        }
    }
}

/// Something the resolution ladder could not attribute to any target.
///
/// R5 forbids silence: dropping these makes "we could not resolve this"
/// indistinguishable from "nothing was here", which silently understates both
/// the graph and every liveness conclusion drawn from it. Kept out of `edges`
/// deliberately — an unresolved use has no target node to point at, so
/// materialising one would invent graph structure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UnresolvedReference {
    pub source_file: String,
    pub source_symbol: String,
    pub callee_name: String,
    /// Which edge family this row is about. See `UnresolvedKind`.
    pub kind: UnresolvedKind,
    /// Shared via `Arc`, like [`ResolvedEdge::resolution`].
    ///
    /// `Resolution` carries large candidate-list variants; storing it behind an
    /// `Arc` shrinks every `UnresolvedReference` row in memory and lets
    /// `AmbiguousGlobal` / `CappedGlobal` / `Dispatch` ledger rows share the
    /// `Arc<Resolution>` already built by the call ladder without deep-cloning.
    /// Serde's `rc` feature serializes `Arc<T>` transparently as `T`, so the
    /// on-disk JSON format is byte-identical.
    pub resolution: Arc<Resolution>,
    /// Why this call has no edge. See `UnresolvedClass`.
    pub class: UnresolvedClass,
    /// The expression the call was made on, or `None` for a bare call.
    ///
    /// Carried so the classification can be audited rather than trusted: it is
    /// what makes "is the `unresolved` tier really only bare names" a query
    /// instead of an instrumented rebuild.
    pub receiver: Option<String>,
    /// Where in `source_file` the use was written, for a call or reference
    /// the resolver read from an extraction; `None` for a route, an import, or
    /// a row built by hand.
    ///
    /// The opt-in language-server pass asks a server about *this* site. It
    /// used to find the site again by `(source_symbol, callee_name)` and take
    /// the first match, so in `a.run(); b.run();` both rows were asked about
    /// `a.run` and `b`'s row was given `a`'s target. Not persisted and not
    /// serialised: a locator for the build that produced the row, not part of
    /// the ledger's identity on disk.
    #[serde(skip)]
    pub site: Option<SiteBytes>,
}

/// A byte range in a source file: the in-memory locator an
/// [`UnresolvedReference`] carries back to the site it records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SiteBytes {
    pub start: usize,
    pub end: usize,
}

impl SiteBytes {
    pub fn of(span: &Span) -> Self {
        Self {
            start: span.start_byte,
            end: span.end_byte,
        }
    }
}

/// The glob re-export expansion stopped at its hop cap, so
/// [`ResolutionResult::reexport_chains`] is a partial map.
///
/// A chain the expansion never built is absent, not wrong — the answer the map
/// gave before globs were expanded at all — but absent from a *complete* walk
/// and absent from a *truncated* one are different statements, and the caller
/// must be able to tell them apart. Read with `Resolver::reexport_glob_cutoff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReexportGlobCutoff {
    /// The most hops the expansion may hold.
    pub limit: usize,
    /// Hops the round that hit the cap proposed and could not insert. A lower
    /// bound: the rounds after it never ran, so what they would have added is
    /// not counted.
    pub dropped_at_least: usize,
}

/// What resolution does when a [`ResolutionLimits`] budget is exceeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LimitPolicy {
    /// Finish the graph and say what was cut: the affected sites keep their
    /// ledger rows as [`Resolution::CappedGlobal`] and the build records a
    /// coverage gap naming the budget and how much it cost. The default — an
    /// index of a large tree that is capped and says so beats no index.
    #[default]
    Degrade,
    /// Refuse the whole resolution with a [`ResolutionLimitError`]; no partial
    /// graph is produced. For a caller that would rather have nothing than a
    /// capped answer.
    Refuse,
}

/// Aggregate limits for global-candidate lookup and repeated ambiguity evidence.
///
/// The ambiguity budget charges each *distinct* candidate list once, because
/// that is what is held in memory (one shared `Arc` per list) and what the
/// store persists (one interned text per distinct list); a hundred thousand
/// sites naming the same ten candidates cost one list, not a hundred thousand.
/// What happens on excess is [`Self::on_exceed`].
#[derive(Debug, Clone, Copy)]
pub struct ResolutionLimits {
    pub candidate_visits: u64,
    pub retained_candidate_bytes: u64,
    pub ambiguity_evidence_bytes: u64,
    pub on_exceed: LimitPolicy,
    /// Candidates a capped list keeps when [`LimitPolicy::Degrade`] has to cut
    /// an ambiguous list short.
    pub degraded_candidates: usize,
}

impl Default for ResolutionLimits {
    fn default() -> Self {
        Self {
            candidate_visits: 4_000_000,
            // Sized to the Linux kernel (74,042 files), which retains more than
            // the 32 MiB this was first set to: at 32 MiB it skipped the lookup
            // of 6,374 names. Still a bound — a hostile tree cannot grow it.
            retained_candidate_bytes: 256 * 1024 * 1024,
            ambiguity_evidence_bytes: 128 * 1024 * 1024,
            on_exceed: LimitPolicy::Degrade,
            degraded_candidates: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionLimitError {
    pub resource: &'static str,
    pub limit: u64,
    /// A lower bound on what the resolution needs, not its total. The first
    /// pass charges the budget from many threads, and the error reports the
    /// counter as the charging thread saw it: every other thread's pending
    /// charge is missing and which ones had landed varies run to run. It is
    /// always above [`Self::limit`], which is all the refusal needs to be true.
    pub attempted: u64,
}

impl std::fmt::Display for ResolutionLimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "resolution refused: {} requires at least {} units, exceeding the {} limit; narrow the indexed scope; no partial graph was produced", self.resource, self.attempted, self.limit)
    }
}

impl std::error::Error for ResolutionLimitError {}

/// What one exceeded [`ResolutionLimits`] budget cost, read back off the ledger.
///
/// Derived from the [`Resolution::CappedGlobal`] rows themselves rather than
/// carried beside them, so it cannot disagree with the ledger it describes and
/// every writer of a `ResolutionResult` reports it identically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionBudgetGap {
    /// The budget, by [`ResolutionLimitError::resource`].
    pub limit: String,
    /// Distinct names whose candidate list was cut to a prefix.
    pub names_truncated: usize,
    /// Distinct candidates the cut lists lost, summed over every list of every
    /// name: a name with a list per language family (or per Go package
    /// directory) loses candidates in each, and each loss is counted.
    pub candidates_dropped: usize,
    /// Distinct names whose lookup was skipped, so nothing is known of them.
    pub names_skipped: usize,
    /// Ledger rows carrying a capped list or a skipped lookup.
    pub sites: usize,
    /// A sample of the affected names, sorted and bounded: at most
    /// [`Self::SAMPLE`] names, each at most [`Self::NAME_BYTES`] bytes (a
    /// longer one is cut on a character boundary and ends in `…`), and
    /// [`Self::SAMPLE_BYTES`] bytes in all. [`Self::names_truncated`] and
    /// [`Self::names_skipped`] are the totals; this is never the set.
    pub sample_names: Vec<String>,
    /// Every distinct affected name, so a reader of a bounded sample sees how
    /// many it left out (`names_total - sample_names.len()`).
    pub names_total: usize,
}

impl ResolutionBudgetGap {
    /// How many names [`Self::sample_names`] carries at most.
    pub const SAMPLE: usize = 10;
    /// The most bytes one quoted name keeps. A name is whatever the tree
    /// declares and nothing else bounds it: a 100,000-character identifier
    /// would make every surface that quotes the gap (the stored row, the build
    /// JSON, both exported maps, every query's `walk_incomplete`) 100 KB.
    pub const NAME_BYTES: usize = 128;
    /// The most bytes the whole sample keeps.
    pub const SAMPLE_BYTES: usize = 1024;

    /// The first [`Self::SAMPLE`] of `names`, in order, each cut on a character
    /// boundary with `…` marking the cut, stopping before the sample would pass
    /// [`Self::SAMPLE_BYTES`]. Both caps are charged against the *escaped* length
    /// ([`Self::quote_name`]), the form [`Self::describe`] writes: a name made of
    /// control characters or `;` grows up to six times when escaped, and a cap
    /// on the raw text would let the sentence outgrow it. Fewer names than that
    /// is reported as such by [`Self::describe`]'s "sample of N", so a sample cut
    /// short says so.
    pub(crate) fn bounded_sample<'a>(names: impl IntoIterator<Item = &'a String>) -> Vec<String> {
        let mut sample = Vec::new();
        let mut bytes = 0usize;
        for name in names.into_iter().take(Self::SAMPLE) {
            let mut kept = String::new();
            let mut escaped_len = 0usize;
            let mut cut = false;
            for ch in name.chars() {
                let width = Self::escaped(ch).len();
                if escaped_len + width > Self::NAME_BYTES {
                    cut = true;
                    break;
                }
                escaped_len += width;
                kept.push(ch);
            }
            if cut {
                kept.push('…');
            }
            // The quotes, and the `…` (three bytes) when the name was cut.
            let charged = escaped_len + 2 + if cut { '…'.len_utf8() } else { 0 };
            if bytes + charged > Self::SAMPLE_BYTES {
                break;
            }
            bytes += charged;
            sample.push(kept);
        }
        sample
    }

    /// One character of a quoted name: `"`, `\`, `;` and every character
    /// [`devmap_extract::agent_text::is_agent_unsafe`] escapes are written as
    /// `\u{..}`-style escapes; letters, combining marks and the rest pass
    /// unchanged.
    fn escaped(ch: char) -> String {
        if ch == ';' {
            "\\u{3b}".to_string()
        } else if matches!(ch, '"' | '\\') || is_agent_unsafe(ch) {
            ch.escape_default().to_string()
        } else {
            ch.to_string()
        }
    }

    /// `name` as one double-quoted token for [`Self::describe`].
    ///
    /// A name is whatever the tree declares, and the sentence it lands in is
    /// joined to the next note by `"; "`, the next note opening with a count
    /// (`<N> call site(s)`). The guarantee is narrow: **no clause boundary
    /// (`"; "`) and so no clause start can occur inside a name**, because `;` is
    /// always escaped, and the quote and backslash are escaped so the token's
    /// end cannot be forged. Digits and the words `call site(s)` can still
    /// appear inside the quotes; a consumer must split on `"; "` (or skip quoted
    /// tokens) before it looks for a count. The set of escaped characters
    /// beyond those three is the workspace's one agent-visible set,
    /// [`devmap_extract::agent_text::is_agent_unsafe`].
    fn quote_name(name: &str) -> String {
        let mut quoted = String::with_capacity(name.len() + 2);
        quoted.push('"');
        for ch in name.chars() {
            quoted.push_str(&Self::escaped(ch));
        }
        quoted.push('"');
        quoted
    }

    /// One sentence that says what was capped and by how much.
    pub fn describe(&self) -> String {
        // Two of the three states a budget can leave a name in are gaps, and
        // each says which it is. The third (a cut that drops nothing) is no
        // gap at all: the list stays a complete `AmbiguousGlobal`, so there is
        // nothing to say and the status is not Partial.
        let mut parts = Vec::new();
        if self.names_truncated > 0 {
            // Capped: candidates were dropped, and the count is known.
            parts.push(format!(
                "{} name(s) capped, {} candidate(s) dropped",
                self.names_truncated, self.candidates_dropped
            ));
        }
        if self.names_skipped > 0 {
            // Skipped: the lookup never ran, so what it would have resolved is
            // unknown, which is not the same as nothing.
            let under = match Self::flag(&self.limit) {
                Some(flag) => format!(" under `{flag}`"),
                None => format!(" under the {} budget", self.limit),
            };
            parts.push(format!(
                "{} name lookup(s) skipped{under}; what they would have resolved is unknown",
                self.names_skipped
            ));
        }
        let more = self.names_total.saturating_sub(self.sample_names.len());
        let tail = if more > 0 {
            format!(", +{more} more")
        } else {
            String::new()
        };
        format!(
            "{} budget exceeded: {}; {} ledger row(s) affected, no edge asserted for any; \
             names (sample of {}, each cut to {} bytes): {}{}",
            self.limit,
            parts.join("; "),
            self.sites,
            self.sample_names.len(),
            Self::NAME_BYTES,
            self.sample_names
                .iter()
                .map(|name| Self::quote_name(name))
                .collect::<Vec<_>>()
                .join(", "),
            tail
        )
    }

    /// The build flag that sets `limit`, for the budgets a lookup can be
    /// skipped under.
    fn flag(limit: &str) -> Option<&'static str> {
        match limit {
            "candidate visits" => Some("--resolve-candidate-visits"),
            "retained candidate bytes" => Some("--resolve-retained-candidate-bytes"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolutionResult {
    pub edges: Vec<ResolvedEdge>,
    pub receiver_types: BTreeMap<String, String>, // var_name -> type_name (deterministic R4)
    /// `<file>::<exported name>` -> the file that declares it, for every
    /// `export { x } from './m'`, followed through nested barrels to the
    /// terminal declaration.
    ///
    /// **Empty is a real answer here, and a narrow one.** A chain is recorded
    /// where a file publishes a name it does not declare: a JS/TS export that
    /// names its own source module, a Rust `pub use`, and a Python
    /// *module-scope* `from m import name` — which binds `name` as a module
    /// attribute, so `from barrel import name` elsewhere reaches it. An import
    /// inside a function or class body binds a local and publishes nothing, so
    /// it yields no chain. `reexport_chains_are_scoped_to_what_the_language_
    /// publishes` pins that boundary.
    ///
    /// A cycle yields no entry at all: there is no terminal file, and naming
    /// either endpoint would invent one. Depth is bounded by
    /// `REEXPORT_CHAIN_MAX_DEPTH`.
    pub reexport_chains: BTreeMap<String, String>, // "<file>::<name>" -> "<file>::<name>"
    /// Calls, references and route handlers seen but not attributed.
    /// Deterministically ordered (R4).
    pub unresolved: Vec<UnresolvedReference>,
}

impl ResolutionResult {
    /// One gap per exceeded budget, sorted by budget name; empty when nothing
    /// was capped. See [`ResolutionBudgetGap`].
    pub fn budget_gaps(&self) -> Vec<ResolutionBudgetGap> {
        let mut acc = UnresolvedBudgetGapAccumulator::default();
        for row in &self.unresolved {
            acc.record(row);
        }
        acc.finish()
    }
}

/// Counts of unresolved references across the 9 classification tiers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnresolvedTierCounts {
    pub builtin: usize,
    pub host_global: usize,
    pub local_binding: usize,
    pub external: usize,
    pub uninferred_receiver: usize,
    pub unresolved_member: usize,
    pub no_namesake: usize,
    pub module_path: usize,
    pub unattributed: usize,
}

impl UnresolvedTierCounts {
    pub fn record(&mut self, class: &UnresolvedClass) {
        match class {
            UnresolvedClass::Builtin => self.builtin += 1,
            UnresolvedClass::HostGlobal { .. } => self.host_global += 1,
            UnresolvedClass::LocalBinding => self.local_binding += 1,
            UnresolvedClass::External { .. } => self.external += 1,
            UnresolvedClass::UninferredReceiver => self.uninferred_receiver += 1,
            UnresolvedClass::UnresolvedMember => self.unresolved_member += 1,
            UnresolvedClass::NoNamesake => self.no_namesake += 1,
            UnresolvedClass::ModulePath => self.module_path += 1,
            UnresolvedClass::Unresolved => self.unattributed += 1,
        }
    }

    pub fn from_unresolved(rows: &[UnresolvedReference]) -> Self {
        let mut counts = Self::default();
        for row in rows {
            counts.record(&row.class);
        }
        counts
    }
}

/// Streaming accumulator for [`ResolutionResult::budget_gaps`].
#[derive(Debug, Default)]
pub struct UnresolvedBudgetGapAccumulator {
    by_limit: std::collections::BTreeMap<String, BudgetGapLimitAcc>,
}

#[derive(Debug, Default)]
struct BudgetGapLimitAcc {
    truncated: std::collections::BTreeMap<String, std::collections::BTreeMap<u64, usize>>,
    skipped: std::collections::BTreeSet<String>,
    sites: usize,
}

impl UnresolvedBudgetGapAccumulator {
    pub fn record(&mut self, row: &UnresolvedReference) {
        use std::hash::{Hash, Hasher};
        let Resolution::CappedGlobal {
            candidates,
            total,
            limit,
            ..
        } = row.resolution.as_ref()
        else {
            return;
        };
        let acc = self.by_limit.entry(limit.to_string()).or_default();
        acc.sites += 1;
        match total {
            Some(total) => {
                let lost = total.saturating_sub(candidates.len());
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                total.hash(&mut hasher);
                candidates.hash(&mut hasher);
                acc.truncated
                    .entry(row.callee_name.clone())
                    .or_default()
                    .insert(hasher.finish(), lost);
            }
            None => {
                acc.skipped.insert(row.callee_name.clone());
            }
        }
    }

    pub fn finish(self) -> Vec<ResolutionBudgetGap> {
        self.by_limit
            .into_iter()
            .map(|(limit, acc)| {
                let names: std::collections::BTreeSet<&String> =
                    acc.truncated.keys().chain(acc.skipped.iter()).collect();
                ResolutionBudgetGap {
                    limit,
                    names_truncated: acc.truncated.len(),
                    candidates_dropped: acc
                        .truncated
                        .values()
                        .map(|lists| lists.values().sum::<usize>())
                        .sum(),
                    names_skipped: acc.skipped.len(),
                    sites: acc.sites,
                    names_total: names.len(),
                    sample_names: ResolutionBudgetGap::bounded_sample(names),
                }
            })
            .collect()
    }
}

/// Compact record of an ambiguous/capped global call site needed by Stage 3 liveness.
#[derive(Debug, Clone)]
pub struct AmbiguousCallSite {
    pub source_file: String,
    pub source_symbol: String,
    pub resolution: Arc<Resolution>,
}

/// Per-file unresolved counts needed by Stage 3 `resolution_rate`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileUnresolvedRateCounts {
    pub total: usize,
    pub explained: usize,
    pub tiers: UnresolvedTierCounts,
}

/// Compact summary of all Stage 2 `UnresolvedReference` rows needed by Stage 3
/// (`analyze_with_packages`) and Stage 4 (`unresolved_texts` deterministic
/// interning + post-persist tier counts) without keeping all 1M+
/// `UnresolvedReference` structs on heap.
#[derive(Debug, Clone, Default)]
pub struct UnresolvedAnalysisSummary {
    pub total_unresolved: usize,
    pub tier_counts: UnresolvedTierCounts,
    pub budget_gaps: Vec<ResolutionBudgetGap>,
    /// Per `source_file` unresolved totals, explained counts, and taxonomy tiers.
    pub per_file_rates: std::collections::BTreeMap<String, FileUnresolvedRateCounts>,
    /// Per namesake-veto `callee_name`: `(site_count, smallest (source_file, source_symbol))`.
    pub namesake_veto_sites: std::collections::HashMap<String, (usize, (String, String))>,
    /// `UnresolvedKind::Call` rows carrying `AmbiguousGlobal` or `CappedGlobal`.
    pub ambiguous_call_sites: Vec<AmbiguousCallSite>,
    /// `UnresolvedKind::Call` rows with reason
    /// `"implicit receiver method is overridden by an indexed subtype"`:
    /// `(source_file, source_symbol, callee_name)`.
    pub implicit_override_sites: Vec<(String, String, String)>,
    /// Distinct formatted `unresolved_texts` strings (`reason` debug format and
    /// `class.label()`) observed across all streamed unresolved rows, for
    /// deterministic sorted interning into `unresolved_texts` during Stage 4.
    pub distinct_ledger_texts: std::collections::BTreeSet<String>,
}

/// The canonical namesake-veto predicate shared between streaming Stage 2
/// accumulation and Stage 3 liveness analysis.
pub fn is_namesake_veto_unresolved(row: &UnresolvedReference) -> bool {
    matches!(
        row.kind,
        UnresolvedKind::Call | UnresolvedKind::Reference | UnresolvedKind::Route
    ) && matches!(
        row.class,
        UnresolvedClass::UninferredReceiver
            | UnresolvedClass::UnresolvedMember
            | UnresolvedClass::Unresolved
            | UnresolvedClass::LocalBinding
    ) && match row.resolution.as_ref() {
        Resolution::Unresolved { reason } => {
            reason != "implicit receiver method is overridden by an indexed subtype"
                && !(row.class == UnresolvedClass::LocalBinding
                    && reason.starts_with("no resolution rung matched Type reference "))
        }
        _ => true,
    }
}

/// Streaming accumulator that builds [`UnresolvedAnalysisSummary`] chunk-by-chunk
/// during Stage 2 resolution.
#[derive(Debug, Default)]
pub struct UnresolvedAnalysisAccumulator {
    total_unresolved: usize,
    tier_counts: UnresolvedTierCounts,
    budget_gaps: UnresolvedBudgetGapAccumulator,
    per_file_rates: std::collections::BTreeMap<String, FileUnresolvedRateCounts>,
    namesake_veto_sites: std::collections::HashMap<String, (usize, (String, String))>,
    ambiguous_call_sites: Vec<AmbiguousCallSite>,
    implicit_override_sites: Vec<(String, String, String)>,
    distinct_ledger_texts: std::collections::BTreeSet<String>,
    seen_reasons: std::collections::HashSet<String>,
    scratch: String,
}

impl UnresolvedAnalysisAccumulator {
    pub fn record(&mut self, row: &UnresolvedReference) {
        use std::fmt::Write as _;
        self.total_unresolved += 1;
        self.tier_counts.record(&row.class);
        self.budget_gaps.record(row);

        let explained = row.class.is_explained();
        let file_entry = self
            .per_file_rates
            .entry(row.source_file.clone())
            .or_default();
        file_entry.total += 1;
        if explained {
            file_entry.explained += 1;
        }
        file_entry.tiers.record(&row.class);

        if is_namesake_veto_unresolved(row) && !row.callee_name.is_empty() {
            match self.namesake_veto_sites.get_mut(row.callee_name.as_str()) {
                Some((count, smallest)) => {
                    *count += 1;
                    let cmp = (row.source_file.as_str(), row.source_symbol.as_str())
                        .cmp(&(smallest.0.as_str(), smallest.1.as_str()));
                    if cmp == std::cmp::Ordering::Less {
                        smallest.0.clear();
                        smallest.0.push_str(&row.source_file);
                        smallest.1.clear();
                        smallest.1.push_str(&row.source_symbol);
                    }
                }
                None => {
                    self.namesake_veto_sites.insert(
                        row.callee_name.clone(),
                        (1, (row.source_file.clone(), row.source_symbol.clone())),
                    );
                }
            }
        }

        if row.kind == UnresolvedKind::Call {
            match row.resolution.as_ref() {
                Resolution::AmbiguousGlobal { .. } | Resolution::CappedGlobal { .. } => {
                    self.ambiguous_call_sites.push(AmbiguousCallSite {
                        source_file: row.source_file.clone(),
                        source_symbol: row.source_symbol.clone(),
                        resolution: Arc::clone(&row.resolution),
                    });
                }
                Resolution::Unresolved { reason }
                    if reason == "implicit receiver method is overridden by an indexed subtype" =>
                {
                    self.implicit_override_sites.push((
                        row.source_file.clone(),
                        row.source_symbol.clone(),
                        row.callee_name.clone(),
                    ));
                }
                _ => {}
            }
        }

        // Track distinct `unresolved_texts` strings for deterministic Stage 4 interning.
        match row.resolution.as_ref() {
            Resolution::Unresolved { reason } => {
                if !self.seen_reasons.contains(reason.as_str()) {
                    self.seen_reasons.insert(reason.clone());
                    self.scratch.clear();
                    let _ = write!(self.scratch, "Unresolved {{ reason: {reason:?} }}");
                    self.distinct_ledger_texts.insert(self.scratch.clone());
                }
            }
            other => {
                self.scratch.clear();
                let _ = write!(self.scratch, "{other:?}");
                if !self.distinct_ledger_texts.contains(self.scratch.as_str()) {
                    self.distinct_ledger_texts.insert(self.scratch.clone());
                }
            }
        }
        let label = row.class.label();
        if !self.distinct_ledger_texts.contains(label) {
            self.distinct_ledger_texts.insert(label.to_string());
        }
    }

    pub fn clear(&mut self) {
        self.total_unresolved = 0;
        self.tier_counts = UnresolvedTierCounts::default();
        self.budget_gaps = UnresolvedBudgetGapAccumulator::default();
        self.per_file_rates.clear();
        self.namesake_veto_sites.clear();
        self.ambiguous_call_sites.clear();
        self.implicit_override_sites.clear();
        self.distinct_ledger_texts.clear();
        self.seen_reasons.clear();
    }

    pub fn finish(self) -> UnresolvedAnalysisSummary {
        UnresolvedAnalysisSummary {
            total_unresolved: self.total_unresolved,
            tier_counts: self.tier_counts,
            budget_gaps: self.budget_gaps.finish(),
            per_file_rates: self.per_file_rates,
            namesake_veto_sites: self.namesake_veto_sites,
            ambiguous_call_sites: self.ambiguous_call_sites,
            implicit_override_sites: self.implicit_override_sites,
            distinct_ledger_texts: self.distinct_ledger_texts,
        }
    }
}

impl UnresolvedAnalysisSummary {
    pub fn from_unresolved(rows: &[UnresolvedReference]) -> Self {
        let mut acc = UnresolvedAnalysisAccumulator::default();
        for row in rows {
            acc.record(row);
        }
        acc.finish()
    }
}

#[cfg(test)]
mod budget_gap_quote_tests {
    use super::ResolutionBudgetGap;
    use devmap_extract::agent_text::RTL_LETTER_FIXTURES;

    fn gap(names: Vec<String>) -> ResolutionBudgetGap {
        ResolutionBudgetGap {
            limit: "ambiguity evidence bytes".to_string(),
            names_truncated: names.len(),
            candidates_dropped: 1,
            names_skipped: 0,
            sites: 1,
            names_total: names.len(),
            sample_names: names,
        }
    }

    #[test]
    fn letters_and_combining_marks_pass_through_quote_name_unchanged() {
        let mut names: Vec<&str> = RTL_LETTER_FIXTURES.to_vec();
        names.push("नमस्ते");
        for name in names {
            assert_eq!(
                ResolutionBudgetGap::quote_name(name),
                format!("\"{name}\""),
                "{name}"
            );
        }
    }

    #[test]
    fn only_quote_backslash_semicolon_and_agent_unsafe_characters_are_escaped() {
        assert_eq!(
            ResolutionBudgetGap::quote_name("a;b\"c\\d\u{1b}\u{202e}"),
            "\"a\\u{3b}b\\\"c\\\\d\\u{1b}\\u{202e}\""
        );
    }

    /// Names of controls and `;` grow six-fold when escaped; the caps are
    /// charged against the escaped text, so the sentence still obeys them.
    #[test]
    fn the_caps_are_charged_against_the_escaped_length() {
        for filler in ['\u{1}', ';', '\u{202e}'] {
            let names: Vec<String> = (0..12)
                .map(|i| format!("n{i:02}{}", filler.to_string().repeat(300)))
                .collect();
            let sample = ResolutionBudgetGap::bounded_sample(names.iter());
            assert!(!sample.is_empty());
            let mut total = 0;
            for name in &sample {
                let escaped = ResolutionBudgetGap::quote_name(name.trim_end_matches('…'));
                assert!(
                    escaped.len() - 2 <= ResolutionBudgetGap::NAME_BYTES,
                    "{} escaped bytes",
                    escaped.len() - 2
                );
                total += ResolutionBudgetGap::quote_name(name).len();
            }
            assert!(
                total <= ResolutionBudgetGap::SAMPLE_BYTES + 3 * sample.len(),
                "{total} escaped bytes"
            );
            let described = gap(sample).describe();
            assert!(described.len() < 4096, "{} bytes", described.len());
        }
    }
}
