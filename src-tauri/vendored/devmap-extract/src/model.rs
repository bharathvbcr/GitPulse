use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FileId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SymbolKind {
    File,
    Module,
    Class,
    Struct,
    Enum,
    Interface,
    /// Distinct from `Interface`: the frozen Python baseline reports a Rust
    /// `trait_item` as `trait`, and collapsing it loses the distinction between
    /// a trait and a TS/Java-style interface.
    Trait,
    Function,
    Method,
    Field,
    Variable,
    Route,
    Endpoint,
    EventSubscriber,
    /// An identity declared in markup that a stylesheet, a script selector or
    /// another element can target: an `id`, or a `data-*` attribute used as a
    /// hook. Named in CSS-selector form — `#repo-heading`, `[data-add-repo]` —
    /// because that is the form every consumer of the identity writes, so it is
    /// the form a search for it uses.
    ///
    /// Produced by [`crate::markup`]. Not a code declaration: nothing *calls*
    /// it, so liveness exempts the kind rather than reporting every DOM hook as
    /// dead — see the exemption in `devmap-analyze`.
    MarkupAnchor,
    /// A name declared in a stylesheet region: one selector of a rule's
    /// selector list (`.nav-heading`, `#repo-heading`, `[data-add-repo]`), a
    /// `@keyframes` name, or a custom property (`--gap-x`).
    ///
    /// Produced by [`crate::markup`] by pattern, because no CSS grammar is
    /// linked in this workspace. Exempt from liveness for the same reason as
    /// [`Self::MarkupAnchor`], and additionally because a class can be applied
    /// by a runtime string this extractor cannot follow.
    StyleRule,
    /// A Rust `macro_rules!` definition. Its invocations (`name!(..)`) reference
    /// it; it is never the target of a call ladder, because `name()` is not how
    /// a macro is invoked and a macro must not become a namesake that turns a
    /// function call ambiguous.
    Macro,
    Dependency,
    Subsystem,
    Community,
}

impl SymbolKind {
    /// The canonical name of this kind, as persisted.
    ///
    /// The store has always written `format!("{:?}", kind)`, which makes the
    /// `Debug` derive an on-disk format: renaming a variant would silently
    /// change what every future generation records, and there is no inverse to
    /// read it back with. This pair states the mapping on purpose. The strings
    /// are exactly what `Debug` produced, so no existing database or query
    /// changes meaning — `debug_and_canonical_names_agree` holds them to that.
    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::File => "File",
            SymbolKind::Module => "Module",
            SymbolKind::Class => "Class",
            SymbolKind::Struct => "Struct",
            SymbolKind::Enum => "Enum",
            SymbolKind::Interface => "Interface",
            SymbolKind::Trait => "Trait",
            SymbolKind::Function => "Function",
            SymbolKind::Method => "Method",
            SymbolKind::Field => "Field",
            SymbolKind::Variable => "Variable",
            SymbolKind::Route => "Route",
            SymbolKind::Endpoint => "Endpoint",
            SymbolKind::EventSubscriber => "EventSubscriber",
            SymbolKind::MarkupAnchor => "MarkupAnchor",
            SymbolKind::StyleRule => "StyleRule",
            SymbolKind::Macro => "Macro",
            SymbolKind::Dependency => "Dependency",
            SymbolKind::Subsystem => "Subsystem",
            SymbolKind::Community => "Community",
        }
    }

    /// Every variant, so a round-trip test cannot silently miss a new one.
    pub const ALL: &'static [SymbolKind] = &[
        SymbolKind::File,
        SymbolKind::Module,
        SymbolKind::Class,
        SymbolKind::Struct,
        SymbolKind::Enum,
        SymbolKind::Interface,
        SymbolKind::Trait,
        SymbolKind::Function,
        SymbolKind::Method,
        SymbolKind::Field,
        SymbolKind::Variable,
        SymbolKind::Route,
        SymbolKind::Endpoint,
        SymbolKind::EventSubscriber,
        SymbolKind::MarkupAnchor,
        SymbolKind::StyleRule,
        SymbolKind::Macro,
        SymbolKind::Dependency,
        SymbolKind::Subsystem,
        SymbolKind::Community,
    ];

    /// Read a persisted kind back, or `None` for a name this build does not
    /// know. `None` rather than a `File` fallback: a row written by a newer
    /// binary carries a kind this one cannot interpret, and quietly relabelling
    /// it would put a fabricated kind into a report.
    pub fn from_persisted(name: &str) -> Option<SymbolKind> {
        SymbolKind::ALL
            .iter()
            .copied()
            .find(|kind| kind.as_str() == name)
    }
}

#[cfg(test)]
mod symbol_kind_name_tests {
    use super::SymbolKind;

    /// The store wrote `Debug` output for years. If `as_str` ever disagrees
    /// with it, this build starts writing names the previous one cannot read.
    #[test]
    fn debug_and_canonical_names_agree() {
        for kind in SymbolKind::ALL {
            assert_eq!(
                format!("{kind:?}"),
                kind.as_str(),
                "canonical name diverged from the persisted Debug form"
            );
        }
    }

    #[test]
    fn every_kind_round_trips() {
        for kind in SymbolKind::ALL {
            assert_eq!(
                SymbolKind::from_persisted(kind.as_str()),
                Some(*kind),
                "{kind:?} does not read back"
            );
        }
    }

    #[test]
    fn an_unknown_kind_is_not_guessed_at() {
        assert_eq!(SymbolKind::from_persisted("Coroutine"), None);
        assert_eq!(SymbolKind::from_persisted("function"), None);
        assert_eq!(SymbolKind::from_persisted(""), None);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EdgeKind {
    Imports,
    Calls,
    /// Lexical containment: a file contains every symbol declared in it, and a
    /// type additionally contains its own methods. The frozen Python baseline
    /// emits these as `contains` and they form the majority of every golden
    /// graph, so omitting them leaves the structural skeleton unrepresented.
    Contains,
    Defines,
    Instantiates,
    Extends,
    Implements,
    SubscribesTo,
    HandlesRoute,
    /// A route runs a piece of middleware before its handler: `app.use(auth)`
    /// ahead of `app.get('/x', h)`, `r.Use(mw)`, an inline `app.get('/x',
    /// auth, h)`. Source is the route node — the same identity `HandlesRoute`
    /// starts from — and target the middleware symbol, so a route's
    /// out-edges are everything it dispatches to and the middleware is
    /// reached from outside the call graph exactly as a handler is.
    Registers,
    WiredTo,
    MemberOf,
    DependsOn,
    TaintFlow,
    /// A non-call use: type annotation, JSX identifier, composite-literal type,
    /// receiver declaration, or other name occurrence. Distinct from `Calls` so
    /// liveness can see uses that are not invocations, without pretending they
    /// are.
    References,
}

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Confidence(pub f32);

impl Confidence {
    pub const DETERMINISTIC: Self = Confidence(1.0);
    pub const HIGH: Self = Confidence(0.9);
    pub const MEDIUM: Self = Confidence(0.7);
    pub const LOW: Self = Confidence(0.4);
    pub const SPECULATIVE: Self = Confidence(0.2);

    /// Integer milliconfidence in `[0, 1000]`. SQLite REAL cannot round-trip
    /// `f32` 0.9, so comparisons and persistence go through this discrete space.
    pub fn to_millis(self) -> i64 {
        confidence_millis(self.0)
    }

    /// Persist as an f64 that `ROUND(value * 1000)` recovers exactly.
    pub fn persist_real(self) -> f64 {
        self.to_millis() as f64 / 1000.0
    }
}

/// Discrete milliconfidence for any f32 confidence, including dead-symbol rows
/// that do not wrap `Confidence`.
pub fn confidence_millis(value: f32) -> i64 {
    if !value.is_finite() {
        return 0;
    }
    (f64::from(value) * 1000.0).round().clamp(0.0, 1000.0) as i64
}

/// Per-file SQLite size budget, never below a 60 MiB floor.
///
/// **Single owner of this policy.** `verify.sh` reads `DB_SIZE_GATE_PER_FILE`
/// from here rather than repeating the number, because the two drifted: this
/// function still said 80 KiB after the gate was recalibrated to 160 KiB on
/// measured evidence, and nothing noticed because no production code called it
/// (SC15). A gate constant that lives in two places will disagree eventually,
/// and the copy nobody runs is the one that goes stale.
///
/// **Schema 29 (zstd extraction documents) re-derived this from 176 to 112 KiB.**
/// Measured on this repository's `git archive` snapshot (1,896 files), release
/// build, one cold `build --full`: 166.8 MB, **85.9 KiB/file**, against 348.8 MB,
/// 179.6 KiB/file for the same corpus when the documents were JSON text. 112 KiB
/// is 1.30x the v29 measurement and sits below the text-era figure with room to
/// spare (a payload that went back to TEXT is 1.6x over it), so the gate fails
/// the regression it used to be too loose to see: at 176 KiB a store three
/// times its measured size passed. Steady state has its own constant below.
///
/// What follows is the history of the 176 KiB figure, kept because the
/// reasoning about what each term costs is still true:
///
/// 176 KiB is the measured worst case plus headroom after schema 49: cold-build
/// cost is ~167 KiB/file on DevCouncil (851 files → 139 MiB, 2026-09-11). The
/// prior 160 KiB budget was calibrated when AmbiguousGlobal fan-out lived as
/// edges; honesty now records those sites as unresolved ledger rows (and local
/// bindings expand extraction payloads), which is larger per site than a capped
/// edge fan-out. Earlier figures (~81 KiB/file DevCouncil, ~113 KiB/file on a
/// Go-heavy corpus) remain useful history; they no longer describe this store.
///
/// **This is a PER-GENERATION budget (SC27).** A store retains
/// `GENERATION_RETENTION` (2) generations, each carrying its own extraction
/// payloads, so the steady state is roughly double — measured on DevCouncil,
/// 73 MiB cold against **188 MiB at steady state, 173 KiB/file** under the old
/// schema. That exceeded the then-constant, and no gate noticed, because the
/// self-build gate built once into a fresh database and compared a *cold* size
/// against it.
///
/// Both states are now gated, each against the budget that describes it: the
/// self-build gate keeps comparing a cold build to this number, and the growth
/// gate compares its plateaued size to `db_size_gate_steady_bytes`. Loosening
/// this constant to cover the steady state would have blunted the cold-build
/// check instead of adding the missing one.
/// **Re-derived 2026-12-17 from 112 to 160 KiB.** Since schema 29 (1,896 files,
/// 85.9 KiB/file), the repository grew to 3,234 files with denser per-file
/// graphs (245,691 edges, 76.0 edges/file) and additional persisted tables
/// (`payload_literals` + index 92.6 MiB, `payload_clone_blocks` 27.1 MiB,
/// `generation_dead_symbols`, `ask_fts_*`). Measured release cold self-build:
/// 437.6 MB (417.3 MiB) over 3,234 files = **132.1 KiB/file**. 160 KiB gives
/// ~1.21x headroom over that measurement while staying strictly below the
/// text-era cold figure (179.6 KiB/file), so a regression back to uncompressed
/// JSON payloads still fails the gate.
pub const DB_SIZE_GATE_PER_FILE: u64 = 160 * 1024;
/// Per-file budget for a store at its retention ceiling.
///
/// A separate figure and no longer `PER_FILE x retained generations`: since the
/// payload (v17), edge (v18) and file-row (v28) relations stopped copying
/// themselves per generation, a store holding two generations is barely larger
/// than one holding one. Measured at schema 29 on the same 1,896 files, a cold
/// build and then six one-file edits (the growth gate's shape): 166.8 MB cold,
/// **175.3 MB plateaued, 90.3 KiB/file, two generations retained** (schema 28:
/// 357.3 MB, 184.1 KiB/file). Re-derived 2026-12-17 alongside
/// `DB_SIZE_GATE_PER_FILE` from 116 to 168 KiB (~1.21x headroom over steady
/// state, still strictly below the 184.0 KiB/file text-era plateau).
pub const DB_SIZE_GATE_STEADY_PER_FILE: u64 = 168 * 1024;
/// Generations a store retains. Mirrors `devmap_store::GENERATION_RETENTION`,
/// which this crate cannot depend on; `retention_matches_the_store_constant` in
/// devmap-store asserts the two agree so they cannot drift. It documents what
/// the steady-state figure was measured under; it is no longer a multiplier.
pub const DB_SIZE_GATE_RETAINED_GENERATIONS: u64 = 2;
pub const DB_SIZE_GATE_FLOOR: u64 = 60 * 1024 * 1024;

pub fn db_size_gate_bytes(file_count: u64) -> u64 {
    DB_SIZE_GATE_FLOOR.max(file_count.saturating_mul(DB_SIZE_GATE_PER_FILE))
}

/// Budget for a store that has reached its retention ceiling (SC27).
///
/// This is the size a running repository actually sits at. Nothing gated it
/// before, so a regression that only showed up on the second build — which is
/// every build after the first — had no check to fail.
pub fn db_size_gate_steady_bytes(file_count: u64) -> u64 {
    DB_SIZE_GATE_FLOOR.max(file_count.saturating_mul(DB_SIZE_GATE_STEADY_PER_FILE))
}

#[cfg(test)]
mod span_tests {
    use super::Span;

    /// Byte offsets map to one-based inclusive line numbers.
    ///
    /// `line_range` is the query boundary: every `file:line` a caller is shown
    /// comes through here. The whole body was replaceable with `(0, 1)`,
    /// `(1, 0)` and `(1, 1)` without a failure, and the newline comparison was
    /// invertible — each of which reports every symbol at the top of its file,
    /// which reads as a plausible answer rather than as an error.
    #[test]
    fn byte_offsets_map_to_one_based_inclusive_lines() {
        let source = "alpha\nbeta\ngamma\ndelta\n";

        // First line is 1, not 0.
        let first = Span {
            start_byte: 0,
            end_byte: 5,
        };
        assert_eq!(first.line_range(source), (1, 1));

        // A span opening on line 2 and closing on line 4.
        let start = source.find("beta").unwrap();
        let end = source.find("delta").unwrap() + "delta".len();
        assert_eq!(
            Span {
                start_byte: start,
                end_byte: end
            }
            .line_range(source),
            (2, 4)
        );

        // A newline byte itself still belongs to the line it terminates.
        let nl = source.find('\n').unwrap();
        assert_eq!(
            Span {
                start_byte: nl,
                end_byte: nl
            }
            .line_range(source),
            (1, 1)
        );
        assert_eq!(
            Span {
                start_byte: nl + 1,
                end_byte: nl + 1
            }
            .line_range(source),
            (2, 2),
            "the byte after a newline opens the next line"
        );

        // Offsets past the end clamp to the last line rather than panicking.
        let past = Span {
            start_byte: source.len() + 99,
            end_byte: source.len() + 999,
        };
        assert_eq!(past.line_range(source), (5, 5));

        // Multi-byte characters are counted by newline, not by char index.
        let unicode = "\u{e9}\u{e9}\u{e9}\nx";
        let x = unicode.find('x').unwrap();
        assert_eq!(
            Span {
                start_byte: x,
                end_byte: x
            }
            .line_range(unicode),
            (2, 2)
        );

        // An empty source has exactly one line.
        assert_eq!(
            Span {
                start_byte: 0,
                end_byte: 0
            }
            .line_range(""),
            (1, 1)
        );
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Span {
    pub start_byte: usize,
    pub end_byte: usize,
}

impl Span {
    /// Convert byte offsets to a one-based inclusive line range at the query
    /// boundary. Extraction and storage remain UTF-8-safe byte based.
    ///
    /// The single-span form of [`LineIndex::line_range`], which owns the
    /// arithmetic; a loop over every span in one file builds the index once.
    pub fn line_range(&self, source: &str) -> (u32, u32) {
        LineIndex::new(source).line_range(self)
    }
}

/// The newline offsets of one source text, built once so every span in the
/// file converts to lines by binary search instead of a scan from the top.
///
/// One owner for the arithmetic: a line is one plus the newlines before the
/// offset, and an offset past the end is on the last line. [`Span::line_range`]
/// delegates here for a single span. The artifact's node loop used to pay the
/// scan from the top of the file twice per symbol — `2k` passes over a file
/// with `k` symbols, 100 ms of every export on this repository — where one
/// pass and `2k` binary searches answer the same.
#[derive(Debug, Clone)]
pub struct LineIndex {
    len: usize,
    newlines: Vec<usize>,
}

impl LineIndex {
    pub fn new(source: &str) -> Self {
        let newlines = source
            .bytes()
            .enumerate()
            .filter(|&(_, byte)| byte == b'\n')
            .map(|(at, _)| at)
            .collect();
        Self {
            len: source.len(),
            newlines,
        }
    }

    /// Length in bytes of the text the table was built from — the clamp a
    /// caller applies to a span recorded against a longer version of it.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// One-based line holding `offset`; an offset past the end is the last line.
    pub fn line_at(&self, offset: usize) -> u32 {
        let offset = offset.min(self.len);
        self.newlines
            .partition_point(|&at| at < offset)
            .saturating_add(1)
            .min(u32::MAX as usize) as u32
    }

    pub fn line_range(&self, span: &Span) -> (u32, u32) {
        (self.line_at(span.start_byte), self.line_at(span.end_byte))
    }
}

#[cfg(test)]
mod line_index_tests {
    use super::{LineIndex, Span};

    /// The arithmetic `Span::line_range` has always stated: one plus the
    /// newlines in the prefix, offsets past the end clamped to the end.
    fn scanned(source: &str, offset: usize) -> u32 {
        source.as_bytes()[..offset.min(source.len())]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count() as u32
            + 1
    }

    #[test]
    fn a_line_index_answers_exactly_what_a_scan_of_the_prefix_does() {
        let sources = [
            "",
            "\n",
            "a",
            "a\n",
            "a\nb",
            "a\r\nb\r\n",
            "\n\n\n",
            "fn a() {}\n// \u{1F980} ferris r\u{e9}\nfn b() {}\n",
        ];
        for source in sources {
            let index = LineIndex::new(source);
            for start in 0..=source.len() + 3 {
                assert_eq!(
                    index.line_at(start),
                    scanned(source, start),
                    "{source:?} offset {start}"
                );
                for end in 0..=source.len() + 3 {
                    let span = Span {
                        start_byte: start,
                        end_byte: end,
                    };
                    assert_eq!(
                        index.line_range(&span),
                        span.line_range(source),
                        "{source:?} span {start}..{end}"
                    );
                    assert_eq!(
                        index.line_range(&span),
                        (scanned(source, start), scanned(source, end)),
                        "{source:?} span {start}..{end}"
                    );
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TextRange {
    pub start_byte: usize,
    pub end_byte: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiscoverySkipReason {
    NonSource,
    /// Excluded by index policy (`PathPolicy`), naming the active rule.
    ExcludedByPolicy {
        rule: String,
    },
    Oversized {
        bytes: u64,
        limit: u64,
    },
    NonUtf8Path,
    Unreadable {
        reason: String,
    },
    /// A symlink inside the tree whose target is not, or whose target could not
    /// be resolved to say either way. The bytes belong to somebody else's
    /// directory, and reading them puts a file the repository does not contain
    /// into a graph that claims to describe it.
    EscapesRoot {
        target: String,
    },
    /// A symlink to one of the repository's secret files, under a name that does
    /// not say so. What may be kept or shown is decided by the name, so nothing
    /// is read through it. The file has rows under its own name, unless that is
    /// ignored.
    LinksToSecret,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DiscoveryReport {
    pub yielded_paths: Vec<String>,
    pub skipped_paths: Vec<(String, DiscoverySkipReason)>,
}

/// One wording for one refusal.
///
/// The drain reports what it refused in prose an operator reads out of
/// `devmap status`; the cold walk reports the same facts as this enum. Spelling
/// them separately is how "resolves outside the repository" and "not a regular
/// file or directory" came to describe the same symlink.
impl std::fmt::Display for DiscoverySkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiscoverySkipReason::NonSource => write!(f, "not an indexable source path"),
            DiscoverySkipReason::ExcludedByPolicy { rule } => {
                write!(f, "excluded by policy ({rule})")
            }
            DiscoverySkipReason::Oversized { bytes, limit } => write!(
                f,
                "{bytes} bytes exceeds the {limit} byte source ceiling, so extraction \
                 can never succeed"
            ),
            DiscoverySkipReason::NonUtf8Path => {
                write!(f, "a path that is not representable as UTF-8")
            }
            DiscoverySkipReason::Unreadable { reason } => write!(f, "unreadable: {reason}"),
            DiscoverySkipReason::EscapesRoot { target } => write!(
                f,
                "a symlink the repository does not contain ({target}), which discovery refuses"
            ),
            DiscoverySkipReason::LinksToSecret => {
                write!(
                    f,
                    "a symlink to a secret file, which is not indexed under this name"
                )
            }
        }
    }
}

impl DiscoverySkipReason {
    /// Is this skip a hole in the graph, or the ordinary case?
    ///
    /// `NonSource` is a README beside the code, or a pruned build cache: the
    /// walker was *meant* to pass it over, and counting it as coverage loss
    /// would leave every repository permanently degraded — a marker that is
    /// always on tells a reader nothing. Every other variant is a file this
    /// indexer was meant to read and could not, so whatever it declared or
    /// called is absent from the graph and cannot be reasoned about.
    ///
    /// This predicate is the *only* place that distinction is drawn. It was
    /// previously an inline closure in the CLI's build path, which meant the
    /// daemon — the other consumer of a [`DiscoveryReport`] — had no way to
    /// agree with it except by copying it, and a copy that drifts turns one of
    /// the two paths back into a silent lie.
    ///
    /// Written as an exhaustive `match` rather than `!matches!(.., NonSource)`
    /// on purpose: a skip reason added later stops compiling here until someone
    /// decides which side of the line it falls on. The default a wildcard would
    /// pick — "not a refusal" — is the one that loses coverage silently.
    pub fn is_refusal(&self) -> bool {
        match self {
            // NonSource: README, build cache, default index excludes.
            // Oversized: past the 1 MiB ceiling. Charging every fixture /
            // vendored grammar as a *refusal* left repositories permanently
            // `partial`, so it is not one — but it is not silent either. It is
            // its own coverage category ([`Self::over_limit`]): always listed,
            // and charged to the dead-code pass only where the file could have
            // held calls. Folding it back into "an ordinary skip" is how a
            // 1.7 MB generated caller vanished with `status` reporting fresh.
            DiscoverySkipReason::NonSource
            | DiscoverySkipReason::ExcludedByPolicy { .. }
            | DiscoverySkipReason::Oversized { .. } => false,
            DiscoverySkipReason::NonUtf8Path | DiscoverySkipReason::Unreadable { .. } => true,
            // A refusal, not an ordinary pass-over: unlike a symlink to a file
            // inside the tree — which the walk reaches under its real name
            // anyway — nothing else in the graph accounts for these bytes. The
            // path was a source this indexer was pointed at and declined to
            // read, which is the definition on this side of the line.
            DiscoverySkipReason::EscapesRoot { .. } => true,
            // The file may be ignored under its own name, and then nothing says
            // what it calls.
            DiscoverySkipReason::LinksToSecret => true,
        }
    }

    /// The size verdict, when this skip is the source ceiling.
    ///
    /// The third class beside "ordinary skip" and "refusal": a file this
    /// indexer was pointed at and will not read *by policy*. Not a refusal —
    /// see [`Self::is_refusal`] — and never retried, because no retry shrinks a
    /// file; but every surface lists it, because the graph is missing whatever
    /// it declared or called.
    pub fn over_limit(&self) -> Option<(u64, u64)> {
        match self {
            DiscoverySkipReason::Oversized { bytes, limit } => Some((*bytes, *limit)),
            _ => None,
        }
    }

    /// The policy rule name when discovery skipped this path by policy.
    pub fn excluded_by_policy(&self) -> Option<&str> {
        match self {
            DiscoverySkipReason::ExcludedByPolicy { rule } => Some(rule.as_str()),
            _ => None,
        }
    }

    /// Read `(bytes, limit)` back out of an `Oversized` verdict's own
    /// [`Display`] wording.
    ///
    /// The store keeps a coverage row as `(path, reason)` text, and a status
    /// surface owes its reader the two numbers as numbers. This is the inverse
    /// of the `Display` arm above, kept beside it so the two cannot drift;
    /// `the_oversized_wording_round_trips` pins it. `None` for any other text,
    /// which a caller reports as "not stated" rather than as zero.
    ///
    /// [`Display`]: std::fmt::Display
    pub fn parse_over_limit(reason: &str) -> Option<(u64, u64)> {
        let (bytes, rest) = reason.split_once(" bytes exceeds the ")?;
        let (limit, _) = rest.split_once(" byte source ceiling")?;
        Some((bytes.parse().ok()?, limit.parse().ok()?))
    }

    /// Does this refusal say the path is not the repository's at all?
    ///
    /// The distinction decides what happens to rows a previous generation
    /// wrote for the path. `Unreadable` is about *this attempt*: the file may
    /// regain `+r`, and until it does its last good extraction is the best
    /// description of it the graph has, so the rows are kept. (`Oversized` is
    /// not a refusal at all: its rows are dropped, by the build and the drain
    /// alike, because a cold build of the same tree writes none — see
    /// [`Self::over_limit`].) `EscapesRoot` is about the path itself — the bytes belong
    /// to somebody else's directory — and a `devmap build` writes no rows for
    /// it, so a drain that kept them would leave the graph claiming symbols the
    /// build path had already stopped claiming, which is the disagreement
    /// between the two walks that this rule exists to end. `LinksToSecret` is
    /// about the path as well.
    pub fn is_containment_refusal(&self) -> bool {
        matches!(
            self,
            DiscoverySkipReason::EscapesRoot { .. } | DiscoverySkipReason::LinksToSecret
        )
    }
}

impl DiscoveryReport {
    /// The skipped paths that are genuine coverage loss, in discovery order.
    pub fn refusals(&self) -> impl Iterator<Item = &(String, DiscoverySkipReason)> {
        self.skipped_paths
            .iter()
            .filter(|(_, reason)| reason.is_refusal())
    }

    /// How many files discovery was meant to read and could not.
    pub fn refused_count(&self) -> usize {
        self.refusals().count()
    }

    /// Source files skipped for exceeding the size ceiling, with
    /// `(bytes, limit)`, in discovery order.
    ///
    /// Not among [`Self::refusals`] — see [`DiscoverySkipReason::over_limit`]
    /// for why it is a category of its own.
    pub fn over_limit(&self) -> impl Iterator<Item = (&String, u64, u64)> {
        self.skipped_paths.iter().filter_map(|(path, reason)| {
            reason
                .over_limit()
                .map(|(bytes, limit)| (path, bytes, limit))
        })
    }

    /// Paths skipped by index policy, with the active rule name, in discovery
    /// order.
    pub fn excluded_by_policy(&self) -> impl Iterator<Item = (&String, &str)> {
        self.skipped_paths
            .iter()
            .filter_map(|(path, reason)| reason.excluded_by_policy().map(|rule| (path, rule)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParseOutcome {
    Clean,
    Partial {
        error_ranges: Vec<TextRange>,
        /// The subset of `error_ranges` of nonzero width whose bytes hold no
        /// identifier character — a stray `}` or `>()`. Such a region cannot
        /// have consumed a declaration or a callee, since both need a name.
        /// A region this list does not name is treated as able to hide one,
        /// so a producer that cannot tell leaves it out.
        #[serde(default)]
        nameless_ranges: Vec<TextRange>,
    },
    Failed {
        reason: String,
    },
    /// The symbol list is **not a complete authoritative extraction** of this
    /// file. Two producers: no grammar was available and declarations were
    /// recovered by pattern (see [`crate::fallback`]), or the file was parsed
    /// properly but only a prefix of it was submitted to the parser (a notebook
    /// past [`crate::notebook`]'s cell cap).
    ///
    /// What both have in common is the only thing consumers act on: absence of
    /// a symbol here is not evidence the file does not declare it, so dead-code
    /// analysis must not treat this file's silence as a fact.
    ///
    /// Distinct from `Failed` because the two answer different questions and
    /// consumers act on them differently: `Failed` means the file contributed
    /// nothing and is retried on every build, while this means the file
    /// contributed named symbols that were matched rather than parsed. Folding
    /// it into `Partial` would be worse still — that variant means tree-sitter
    /// parsed the file and flagged error ranges, a much stronger claim than
    /// anything this tier can make.
    Fallback {
        reason: String,
    },
    /// No parse was attempted, by decision rather than by failure. `reason`
    /// names the decision.
    ///
    /// Distinct from `Failed`, which this used to be reported as, and the two
    /// differ in every way a consumer acts on:
    ///
    /// * **`Failed` is a symptom.** It says the extractor tried and could not,
    ///   so a `Failed` count is a number a maintainer is meant to investigate.
    ///   A vendored minified bundle inflating that count permanently is the
    ///   same defect [`ExtractionEngine::NotApplicable`] was added to fix —
    ///   294 of 1,310 files reported as parse failures, hiding the 16 real
    ///   ones — arriving by a different route.
    /// * **`Failed` is not cache-admitted** (`cache::cache_admits`), because a
    ///   failure may not recur and is worth retrying. A skip is a stable
    ///   verdict about the file's *name and shape*: retrying it every build
    ///   re-decides an unchanged fact and logs a retry for something that will
    ///   never succeed.
    /// * **`Failed`'s reason is written at the moment of failure**, so for a
    ///   budget overrun it records which phase the deadline landed in — a
    ///   detail that varies with machine load, which is how two extractions of
    ///   identical bytes came to disagree. A skip's reason is a function of the
    ///   path alone.
    ///
    /// Like `Failed`, no declarations are recovered and the `File` node is
    /// still emitted: the file is not parsed, which is not the same as the file
    /// not existing. Unlike `Fallback`, nothing here was matched by pattern
    /// either — the symbol list is empty rather than approximate, so a consumer
    /// must not read this file's silence as evidence about what it declares.
    Skipped {
        reason: String,
    },
}

impl ParseOutcome {
    /// Whether this file's symbol list may be missing a declaration the source
    /// makes: a `Partial` parse with an error region of nonzero width that
    /// holds a name (a region in `nameless_ranges` cannot, and a zero-width
    /// `MISSING` token consumed nothing), or an outcome whose symbols were not
    /// parsed at all (`Failed`, `Fallback`, `Skipped`).
    ///
    /// The question a resolver asks before it explains a miss by absence: "no
    /// symbol carries this name" is evidence only where every declaration was
    /// read.
    pub fn may_have_lost_declarations(&self) -> bool {
        match self {
            ParseOutcome::Clean => false,
            ParseOutcome::Partial {
                error_ranges,
                nameless_ranges,
            } => error_ranges
                .iter()
                .any(|range| range.end_byte > range.start_byte && !nameless_ranges.contains(range)),
            ParseOutcome::Failed { .. }
            | ParseOutcome::Fallback { .. }
            | ParseOutcome::Skipped { .. } => true,
        }
    }
}

#[cfg(test)]
mod parse_outcome_tests {
    use super::{ParseOutcome, TextRange};

    fn range(start_byte: usize, end_byte: usize) -> TextRange {
        TextRange {
            start_byte,
            end_byte,
        }
    }

    #[test]
    fn only_a_named_region_or_an_unparsed_file_may_have_lost_a_declaration() {
        let partial = |errors: Vec<TextRange>, nameless: Vec<TextRange>| ParseOutcome::Partial {
            error_ranges: errors,
            nameless_ranges: nameless,
        };
        assert!(!ParseOutcome::Clean.may_have_lost_declarations());
        assert!(
            !partial(vec![range(4, 4)], vec![]).may_have_lost_declarations(),
            "a zero-width MISSING token consumed nothing"
        );
        assert!(
            !partial(vec![range(4, 6)], vec![range(4, 6)]).may_have_lost_declarations(),
            "a region with no identifier character cannot hold a declaration"
        );
        assert!(partial(vec![range(4, 6)], vec![]).may_have_lost_declarations());
        assert!(
            partial(vec![range(1, 2), range(4, 9)], vec![range(1, 2)]).may_have_lost_declarations(),
            "one named region is enough"
        );
        for unparsed in [
            ParseOutcome::Failed { reason: "x".into() },
            ParseOutcome::Fallback { reason: "x".into() },
            ParseOutcome::Skipped { reason: "x".into() },
        ] {
            assert!(unparsed.may_have_lost_declarations(), "{unparsed:?}");
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtractionEngine {
    TreeSitter {
        grammar: String,
        grammar_version: u32,
    },
    ConfigScanner,
    /// Declarations recovered by line pattern because no grammar is linked for
    /// `requested_language`. Symbols carry names and spans but no calls,
    /// imports or nesting.
    RegexFallback {
        requested_language: String,
    },
    Unavailable {
        requested_language: String,
    },
    /// No grammar ran, and none was ever expected: `language` is a prose or
    /// data format that declares nothing.
    ///
    /// Distinct from [`Self::Unavailable`], which means a grammar was wanted
    /// and was not there — a `.proto` or `.ps1` this build cannot parse is a
    /// gap in coverage, and a `.md` is not. Without the distinction the two
    /// were indistinguishable, and `history.parse_failed` reported 294 of this
    /// repository's 1,310 files as parse failures when every one of them was
    /// Markdown, JSON, YAML, config or HTML. That count hid the 16 files a
    /// grammar *did* parse and flag errors in, which is the number a reader
    /// acts on.
    ///
    /// The file is still a `File` node and still a valid edge target. "We
    /// cannot parse declarations out of this" is not "this file does not
    /// exist".
    NotApplicable {
        language: String,
    },
    /// Code reconstructed from a Jupyter notebook's code cells and parsed with
    /// the kernel's grammar, then relocated back into the raw `.ipynb`.
    ///
    /// Distinct from `TreeSitter` because the parse ran over a buffer that does
    /// not exist on disk: symbols are real declarations, but the notebook is
    /// not a file the grammar could read directly, and a consumer comparing
    /// engines should be able to see that.
    Notebook {
        kernel_language: String,
    },
}

fn default_extraction_engine() -> ExtractionEngine {
    ExtractionEngine::Unavailable {
        requested_language: "legacy-cache".to_string(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedSymbol {
    pub name: String,
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub span: Span,
    pub is_exported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docstring: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_symbol: Option<String>,
    /// Body identity for clone detection, or `None` when none was computed.
    ///
    /// `None` is load-bearing and means exactly one thing: no signature exists
    /// for this symbol. That covers a body under the size floor, a symbol kind
    /// with no comparable body, and a file recovered by the regex fallback
    /// rather than a grammar. It never means "no duplicates" — a reader that
    /// treats absence as a negative finding is reading a fact that was never
    /// recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_signature: Option<BodySignature>,
    /// Hash of the declaration with its body excluded — the part of a symbol a
    /// caller depends on. `None` when the grammar gives the declaration no
    /// `body` field to exclude, so there is nothing to separate.
    ///
    /// Unlike [`Self::body_signature`] this is computed for *every* symbol, not
    /// only those above the size floor: a one-line accessor whose parameter
    /// list changes breaks its callers exactly as thoroughly as a large one.
    ///
    /// **In-memory only — never serialised.** The one consumer, `preview`,
    /// extracts both the buffer and the current file on disk in the same
    /// process, so it always has two freshly computed values. Persisting it
    /// would add a column, a schema version and a cache-invalidation bump to
    /// carry a number nothing reads back.
    #[serde(default, skip_serializing)]
    pub declaration_hash: Option<u64>,
    /// The return type a callable's declaration writes, verbatim and trimmed:
    /// `*Registry` for Go's `func NewRegistry() *Registry`, `Svc` for
    /// TypeScript's `function make(): Svc` and Python's `-> Svc`, `Self` for a
    /// Rust `fn new() -> Self`.
    ///
    /// The fact that types a factory-built value. `w := NewWorker()` and
    /// `const svc = createService()` are the idiomatic constructors in Go and
    /// in most service-style TypeScript, and without the callee's written
    /// return type the receiver `w` had no type and every method called on it
    /// had no caller. Recorded as written; the resolver decides what is a
    /// nominal type (it refuses generics, tuples and unions) so one owner
    /// holds that rule. `None` when nothing was written, and for a Go result
    /// list of more than one type: `(T, error)` names no single value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_type: Option<String>,
    /// Declared PHP namespace path enclosing this symbol (e.g. `"Acme\\Core"`),
    /// or `None` for non-PHP symbols and global-namespace PHP symbols.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php_namespace: Option<String>,
    /// Whether this symbol lives inside a test scope: a test file
    /// (`WiringKind::TestFile`), a Rust `#[cfg(test)]` (or `#[cfg(all(test, ...))]`)
    /// module or item, or a test-harness entry point (`is_test_harness_reason`).
    ///
    /// Symbols inside `#[cfg(not(test))]` blocks are explicitly NOT test-scoped.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_test_scoped: bool,
}

/// Later `#[cfg]` copy of `base`, spelled `base@<start_byte>`.
///
/// The suffix is the marker only when it is a non-empty run of ASCII digits.
/// Callers still require `base` to be another symbol's full qualified name in
/// the same file, so a path segment that contains `@` is not stripped.
pub fn cfg_copy_base(qualified_name: &str) -> Option<&str> {
    let (base, suffix) = qualified_name.rsplit_once('@')?;
    if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(base)
}

/// The name resolution and the dead-row list use for a cfg copy.
///
/// The earliest body keeps `base`. A later body is `base@<digits>`. When `base`
/// is also a symbol in this file, both are one function. A trailing `@` plus
/// digits whose base is not in the file is a real name and stays as written.
pub fn cfg_canonical<'a>(qualified_name: &'a str, names_in_file: &BTreeSet<&str>) -> &'a str {
    match cfg_copy_base(qualified_name) {
        Some(base) if names_in_file.contains(base) => base,
        _ => qualified_name,
    }
}

/// The `signature` a Swift member property carries: what separates it from the
/// other `Field` symbols (enum cases) and says whether it stores a value.
pub const SWIFT_STORED_PROPERTY: &str = "stored property";
/// See [`SWIFT_STORED_PROPERTY`].
pub const SWIFT_COMPUTED_PROPERTY: &str = "computed property";
/// See [`SWIFT_STORED_PROPERTY`].
pub const SWIFT_PROPERTY_REQUIREMENT: &str = "property requirement";

/// Structural field markers read by `devmap-analyze` liveness exemptions so
/// fields read by derived traits, reflection/tags, embedding, or dataclass
/// synthesis are not flagged as dead.
pub const RUST_DERIVED_FIELD: &str = "rust derived field";
/// See [`RUST_DERIVED_FIELD`].
pub const RUST_REPR_C_FIELD: &str = "rust repr(C) field";
/// See [`RUST_DERIVED_FIELD`].
pub const RUST_SERDE_FIELD: &str = "rust serde field";
/// See [`RUST_DERIVED_FIELD`].
pub const GO_TAGGED_FIELD: &str = "go tagged field";
/// See [`RUST_DERIVED_FIELD`].
pub const GO_EMBEDDED_FIELD: &str = "go embedded field";
/// See [`RUST_DERIVED_FIELD`].
pub const PYTHON_DATACLASS_FIELD: &str = "python dataclass field";

/// The `signature` of a JS/TS module-scope `Variable` whose initializer is a
/// literal and nothing else — a number, a string, a regular expression, or an
/// array or object of those. Nothing such a value holds can be called, so the
/// resolver refuses a `Calls` edge to it.
pub const JS_LITERAL_CONSTANT: &str = "literal constant";

impl ExtractedSymbol {
    /// Whether this is a Swift member property (stored, computed or a protocol
    /// requirement), as opposed to an enum case, which shares `Field`.
    pub fn is_member_property(&self) -> bool {
        self.kind == SymbolKind::Field
            && matches!(
                self.signature.as_deref(),
                Some(SWIFT_STORED_PROPERTY | SWIFT_COMPUTED_PROPERTY | SWIFT_PROPERTY_REQUIREMENT)
            )
    }
}

/// Number of MinHash values stored in a compact AST shingle sketch.
///
/// 32 `u32` values (128 bytes) partition into 8 LSH bands of 4 rows each,
/// giving >98% recall at Jaccard >= 0.80 with <0.1% false candidate rate for
/// unrelated bodies.
pub const SHINGLE_SKETCH_LEN: usize = 32;

/// Two hashes of one symbol body, from [`crate::clonesig`].
///
/// Kept in the model rather than beside the walk that computes it so the query
/// half of the workspace can read signatures back without the `parse` feature
/// and its thirty-odd grammars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BodySignature {
    /// Node kinds *and* leaf text: the same code (Type-1 clone).
    pub exact: u64,
    /// Node kinds only: the same shape under renaming (Type-2 clone).
    pub structural: u64,
    /// Non-comment nodes hashed. The weight behind a match — a 500-node
    /// collision is evidence, a 24-node one is a coincidence waiting to happen.
    pub nodes: u32,
    /// Compact AST shingle MinHash sketch for Type-3 near-clone LSH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sketch: Option<[u32; SHINGLE_SKETCH_LEN]>,
}

/// An eligible compound sub-function AST block (loop, conditional, match arm,
/// try/catch, or statement block) extracted from a `Function` or `Method` body
/// for sub-function clone detection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedCloneBlock {
    /// Bare name of the owning function or method.
    pub owner_name: String,
    /// Qualified name of the owning function or method.
    pub owner_qualified_name: String,
    /// Grammar node kind of the compound block (e.g. `for_statement`, `if_statement`).
    pub block_kind: String,
    /// Byte span of the block in the source file.
    pub span: Span,
    /// Delimited exact hash (Type-1).
    pub exact: u64,
    /// Delimited structural hash (Type-2).
    pub structural: u64,
    /// Non-comment AST node count.
    pub nodes: u32,
    /// Compact AST shingle MinHash sketch for Type-3 near-clone LSH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sketch: Option<[u32; SHINGLE_SKETCH_LEN]>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedImport {
    pub raw_import: String,
    pub module_specifier: String,
    pub imported_names: Vec<String>,
    /// Local bindings aligned with `imported_names`.
    ///
    /// A single `alias` cannot represent syntax such as
    /// `from mod import a as x, b as y` without assigning the wrong local
    /// name to one of the imported symbols.
    #[serde(default)]
    pub local_names: Vec<String>,
    pub alias: Option<String>,
    pub span: Span,
    /// Set when this import is a Python module loaded **by file path** —
    /// `importlib.util.spec_from_file_location`, `runpy.run_path`,
    /// `SourceFileLoader(...)`, `imp.load_source` — rather than by name.
    ///
    /// `module_specifier` is then the literal path tail as written
    /// (`scripts/build_supplement.py`), never a dotted module name, and `alias`
    /// is the local handle the loaded module is bound to (`None` when nothing
    /// is bound: `run_path` returns a globals dict, not a module).
    ///
    /// Resolution is the resolver's, not the extractor's: the extraction
    /// cache keys on `(path, source)` alone, so which indexed file a path names
    /// can only be decided where the whole corpus is in hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_load: Option<PathLoad>,
}

/// Where a path-loaded Python module's handle lives, and what its path is
/// relative to. See [`ExtractedImport::path_load`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathLoad {
    /// Graph identity of the callable the handle is a local of — the same
    /// string a call inside it records as `ExtractedCall::caller_symbol` and a
    /// use site records as `LocalBinding::scope`. `None` at module level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// `Some(n)`: the path is relative to the loading file's own directory
    /// climbed `n` levels, because its base was written in terms of `__file__`
    /// (`Path(__file__).parent`, `.parents[1]`, `os.path.dirname(__file__)`).
    /// `None`: the base is not known — an opaque variable, or a bare literal,
    /// which Python resolves against the process's working directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_up: Option<u32>,
    /// What the path names: a module file (the default), or a directory the
    /// file put on `sys.path`.
    #[serde(default, skip_serializing_if = "PathLoadKind::is_module")]
    pub kind: PathLoadKind,
}

/// See [`PathLoad::kind`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PathLoadKind {
    /// `module_specifier` is a `.py` file loaded by path.
    #[default]
    Module,
    /// `module_specifier` is a directory — possibly empty, meaning the anchor
    /// directory itself — inserted on `sys.path` by this file
    /// (`sys.path.insert(0, str(ROOT / "scripts"))`). Not an import of
    /// anything: it widens where this file's *later* imports may resolve, and
    /// `span` is where it happened, so an import before it is untouched. A
    /// readable entry carries an anchor (`anchor_up` is `Some`); `scope` is
    /// `None` for a module-level insert, names the function for a
    /// function-body insert, and carries the file's own symbol name for a
    /// class-body insert.
    ///
    /// An empty specifier with no `anchor_up` is a veto, not a directory: the
    /// insert's directory could not be read, so it may hold any module. With
    /// `scope: None` (a module-level insert) it vetoes every `sys.path`-derived
    /// link in the file; with a scope it is the in-function or class-body
    /// case. A file that removes, pops or reassigns `sys.path` emits no
    /// `SearchDirectory` row at all.
    SearchDirectory,
    /// `module_specifier` is an absolute dotted module **name**, not a path:
    /// `mod = importlib.import_module("pkg.util")` with a literal argument,
    /// which is `import pkg.util as mod` spelled as a call. It is resolved as
    /// that import would be, and binds the handle under the same scoped rules
    /// as a path-loaded one.
    ModuleName,
}

impl PathLoadKind {
    pub fn is_module(&self) -> bool {
        *self == PathLoadKind::Module
    }
}

impl ExtractedImport {
    /// Return `(local_name, imported_name)` pairs for resolver binding construction.
    pub fn binding_pairs(&self) -> Vec<(String, String)> {
        if !self.local_names.is_empty() && self.local_names.len() == self.imported_names.len() {
            return self
                .imported_names
                .iter()
                .zip(&self.local_names)
                .map(|(imported, local)| (local.clone(), imported.clone()))
                .collect();
        }
        if self.imported_names.len() == 1 {
            let imported = self.imported_names[0].clone();
            let local = self.alias.clone().unwrap_or_else(|| imported.clone());
            return vec![(local, imported)];
        }
        self.imported_names
            .iter()
            .map(|name| (name.clone(), name.clone()))
            .collect()
    }
}

/// A lambda body and the expression its implicit `this` is. See
/// [`Extraction::scope_receivers`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeReceiver {
    pub body_start: usize,
    pub body_end: usize,
    pub receiver: String,
}

/// A Swift `typealias` declaration with its optional owning type and target type.
///
/// Replaces flat alias names so the resolver can resolve cross-file extension
/// typealiases (`extension Depot { typealias Stock = Lot }`) inside their owning
/// type while abstaining on ambiguous or unresolvable aliases.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SwiftTypeAlias {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

fn deserialize_swift_type_aliases<'de, D>(deserializer: D) -> Result<Vec<SwiftTypeAlias>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    if !deserializer.is_human_readable() {
        return Vec::<SwiftTypeAlias>::deserialize(deserializer);
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Legacy(String),
        Structured(SwiftTypeAlias),
    }

    let entries = Vec::<Entry>::deserialize(deserializer)?;
    Ok(entries
        .into_iter()
        .map(|entry| match entry {
            Entry::Legacy(name) => SwiftTypeAlias {
                name,
                owner: None,
                target: None,
            },
            Entry::Structured(alias) => alias,
        })
        .collect())
}

/// Structured typing facts for a Kotlin function declaration: its type-parameter
/// list, any `Class<T>` parameter binding a type parameter, and parameter types
/// of its trailing function-type parameter.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct KotlinFnFact {
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub type_params: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub class_type_params: Vec<(usize, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lambda_param_types: Vec<Option<String>>,
}

/// Explicit type arguments (`fn<T>()`) and `T::class.java` / `T::class`
/// arguments recorded at a Kotlin call site, keyed by the call's `start_byte`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct KotlinCallTypeArg {
    pub start_byte: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub type_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub class_arg_types: Vec<(usize, String)>,
}

/// Structured template type-parameter list for a C++ template function or
/// method declaration (`template <typename T, class U> ...`), keyed by its
/// qualified symbol name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CppTemplateFnFact {
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub type_params: Vec<String>,
}

/// Explicit template type arguments (`fn<T>()`, `std::make_unique<Service>(1)`)
/// recorded at a C++ call site, keyed by the call expression's `start_byte`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CppCallTypeArg {
    pub start_byte: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub type_args: Vec<String>,
}

/// Whether a dotted receiver chain represents a value/field/call traversal
/// (`ctx.engine`, `new ServiceBuilder().client.getStore()`) or a
/// package/namespace type qualifier (`java.util.Collections`, `System.Console`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReceiverChainKind {
    ValueChain,
    TypeQualifier,
}

/// The syntactic kind of one step in a structured [`ReceiverChain`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReceiverChainStepKind {
    /// Root binding or self/this reference (`ctx`, `this`, `$this`, `@client`, `self`, `Type`).
    Root,
    /// Member or property access on the preceding step (`.engine`, `->client`).
    Field,
    /// Method or function invocation (`.getStore()`, `->query()`, `getStore()`).
    MethodCall,
    /// Constructor expression producing a nominal type directly (`new ServiceBuilder()`, `ServiceBuilder.new`).
    Constructor,
}

/// One typed hop of a [`ReceiverChain`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiverChainStep {
    pub kind: ReceiverChainStepKind,
    pub name: String,
}

/// Structured segments of a receiver expression, separating nested value
/// traversals (fields, method calls, constructors) from package or namespace
/// qualifiers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiverChain {
    pub kind: ReceiverChainKind,
    pub segments: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<ReceiverChainStep>,
}

impl ReceiverChain {
    /// Build a `ValueChain` from root-to-leaf typed steps, mirroring step names
    /// into `segments`.
    pub fn value_chain(steps: Vec<ReceiverChainStep>) -> Self {
        let segments = steps.iter().map(|step| step.name.clone()).collect();
        Self {
            kind: ReceiverChainKind::ValueChain,
            segments,
            steps,
        }
    }

    /// Build a `TypeQualifier` chain (package or namespace prefix ending in a type).
    pub fn type_qualifier(segments: Vec<String>) -> Self {
        Self {
            kind: ReceiverChainKind::TypeQualifier,
            segments,
            steps: Vec::new(),
        }
    }
}

/// Structural kind of a call's receiver expression, recorded directly from the
/// syntax tree before structural receiver reduction strips call parentheses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ReceiverKind {
    /// String or template literal (`"a"`, `'b'`, `` `c` ``).
    StringLiteral,
    /// Regular expression literal (`/foo/gi`).
    RegexLiteral,
    /// Array literal (`[1, 2]`, `[...items]`).
    ArrayLiteral,
    /// Pure identifier or dotted property-access path with no intermediate call
    /// (`process`, `process.env`, `process.env.PWD`, `window.location`).
    PropertyPath,
    /// Receiver rooted in or passing through a call or constructor expression
    /// (`document.querySelector(...)`, `JSON.stringify(x)`, `getEl().style`).
    CallResult,
}

/// Lightweight DOM type hint propagated from unshadowed `document` query or
/// creation APIs and DOM property/method chains in JS, TS, Svelte, and HTML.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DomType {
    Element,
    HTMLElement,
    NodeList,
    DOMTokenList,
    CSSStyleDeclaration,
    DOMStringMap,
    HTMLCollection,
    DocumentFragment,
    DOMRect,
    ShadowRoot,
}

impl DomType {
    /// Canonical Web IDL type name matching `JS_PRELUDE_VALUE_TYPES`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Element => "Element",
            Self::HTMLElement => "HTMLElement",
            Self::NodeList => "NodeList",
            Self::DOMTokenList => "DOMTokenList",
            Self::CSSStyleDeclaration => "CSSStyleDeclaration",
            Self::DOMStringMap => "DOMStringMap",
            Self::HTMLCollection => "HTMLCollection",
            Self::DocumentFragment => "DocumentFragment",
            Self::DOMRect => "DOMRect",
            Self::ShadowRoot => "ShadowRoot",
        }
    }

    /// Whether this DOM type supports element-level query/style/classList APIs.
    pub const fn is_element_like(self) -> bool {
        matches!(
            self,
            Self::Element | Self::HTMLElement | Self::DocumentFragment | Self::ShadowRoot
        )
    }

    /// Map an explicit TypeScript/DOM type name to a lightweight [`DomType`].
    pub fn from_type_name(name: &str) -> Option<Self> {
        match name {
            "Element" | "SVGElement" | "SVGSVGElement" => Some(Self::Element),
            "HTMLElement" => Some(Self::HTMLElement),
            s if s.starts_with("HTML") && s.ends_with("Element") => Some(Self::HTMLElement),
            "NodeList" | "NodeListOf" => Some(Self::NodeList),
            "DOMTokenList" => Some(Self::DOMTokenList),
            "CSSStyleDeclaration" => Some(Self::CSSStyleDeclaration),
            "DOMStringMap" => Some(Self::DOMStringMap),
            "HTMLCollection" => Some(Self::HTMLCollection),
            "DocumentFragment" => Some(Self::DocumentFragment),
            "DOMRect" => Some(Self::DOMRect),
            "ShadowRoot" => Some(Self::ShadowRoot),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedCall {
    pub caller_symbol: Option<String>,
    pub callee_name: String,
    pub receiver_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver_chain: Option<ReceiverChain>,
    /// Structural kind of `receiver_expr`, populated from the AST for JS/TS
    /// (including embedded Svelte and HTML scripts) so the resolver can
    /// distinguish literal receivers, pure property paths, and call-result
    /// chains without text-parsing reduced receiver strings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver_kind: Option<ReceiverKind>,
    /// Lightweight DOM type hint for direct DOM call or property-chain
    /// receivers (e.g. `document.querySelector(...).click()`, `el.classList.add(...)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver_dom_type: Option<DomType>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReferenceKind {
    Call,
    Constructor,
    Type,
    /// The module qualifying a declared type: `name` is the qualifier
    /// (`testing`, `reqwest`), `assigned_to` the value it types.
    ///
    /// Emitted alongside the `Type` reference rather than replacing it, because
    /// dispatch needs the bare type name and provenance needs the qualifier
    /// (SC25).
    TypeQualifier,
    /// A supertype named in a declaration: a base class, or any supertype in a
    /// language whose syntax does not separate the two. `enclosing_symbol`
    /// carries the *declaring* type, so the edge has both endpoints.
    Heritage,
    /// A supertype the declaration explicitly states it implements.
    ///
    /// Emitted only where the grammar says so — Java's `super_interfaces`,
    /// TypeScript's `implements_clause`, PHP's `class_interface_clause`,
    /// Dart's `interfaces`, Objective-C's protocol list, Rust's
    /// `impl Trait for Type`. C#, Swift, Kotlin, Python and Solidity use one
    /// syntax for both and yield [`Self::Heritage`], because inferring the
    /// distinction would mean guessing from a naming convention.
    HeritageInterface,
    Decorator,
    JsxTag,
    /// Identifier in expression/value position (JSX prop, object shorthand, …).
    Name,
    /// A DOM or stylesheet identity named as a *target*: a class listed in a
    /// `class` attribute, an id named by an IDREF attribute (`for`,
    /// `aria-controls`, …), a `var(--x)` use, or a selector string in a script.
    ///
    /// Deliberately **outside** the code resolution ladder. The names in this
    /// kind live in a different namespace from identifiers — a class called
    /// `menu` is not the function `menu` — so letting the ladder's
    /// unique-global rung answer it would fabricate an edge between two
    /// unrelated things. `devmap-resolve` answers it from markup and stylesheet
    /// symbols only, and a name it cannot find is not recorded as an
    /// unresolved *code* reference: the declaration may legitimately live in a
    /// global stylesheet, a framework, or a CDN this index never saw.
    Selector,
    /// A string literal whose whole text is an identifier, as a host program
    /// writes the name of something a runtime looks up by name: `rt.pipeline("
    /// flash_attn_rows_h256_r16_g32")`, a `("encoder_attn_rows_h256_r16_g32",
    /// 16, 32)` row in a dispatch table, Swift `makeFunction(name: "…")`.
    /// Outside any function, `assigned_to` names the top-level constant the
    /// literal initializes, so the resolver can find what reads it. Produced
    /// by `entry_names` for the languages a Metal host is written in.
    ///
    /// Outside the code ladder for the reason [`Self::Selector`] is: a string
    /// is not an identifier, and letting the unique-global rung answer
    /// `"reduce"` with some `fn reduce` would fabricate an edge. `devmap-resolve`
    /// answers it only from declarations a runtime dispatches by name — Metal
    /// shader entry points — and a literal naming none of them is not a failed
    /// attribution: almost every identifier-shaped string is a key, a label or a
    /// message, never a name anything declares.
    EntryName,
}

/// The `Heritage` reference name recorded, in position, for a Python
/// positional base that names no class: `*mixins`, `make_base()`,
/// `A if c else B`. It is no identifier, so it can never equal a declared
/// class; the resolver reads it as an unknown class that may define any
/// method and never resolves it as a reference.
pub const OPAQUE_BASE: &str = "<opaque>";

/// The suffix a Rust binding's name carries in the `Type` reference that
/// records what its `Weak<T>` upgrades to.
///
/// A `Weak<T>` field or parameter is recorded twice: once as itself (`Weak`,
/// the type whose methods it has — `upgrade`, `strong_count`), and once under
/// `{name}.upgrade` as the `T` that `upgrade()` hands out once unwrapped.
/// The second fact is a separate slot rather than the binding's type for the
/// reason `crate::deref` gives: a `Weak<T>` has no `T` methods, and typing it
/// as `T` would invent edges from every `Weak` method call. The resolver
/// reads the slot only for `x.upgrade()` followed by `?`, `.unwrap()`,
/// `.expect(..)` or `.ok_or(..)`/`.ok_or_else(..)` then `?`. A `.` cannot
/// occur in an identifier, so the key can never collide with a binding.
pub const RUST_WEAK_UPGRADE: &str = ".upgrade";

/// The slot naming the deref-transparent wrapper (`Arc`, `Rc`, `Box`) a Rust
/// field is held through: `rt: Arc<Runtime>` records `Runtime` as `rt`'s
/// type and `Arc` under `rt.<held_by>`. The type is what every method but
/// the wrapper's own reaches; the wrapper is what answers those
/// (`deref::RUST_WRAPPER_OWN_METHODS`). `<` cannot appear in a receiver path,
/// so the slot cannot collide with a real field chain.
pub const RUST_HELD_BY: &str = ".<held_by>";

/// The key a `Weak<T>` field or parameter files the `T` its upgrade yields
/// under, beside its own name: `runtime.<upgrade>`. Spelled so no binding can
/// collide with it (a field called `upgrade` is `self.upgrade`), where
/// [`RUST_WEAK_UPGRADE`] is the call's own spelling in an initializer shape.
pub const RUST_UPGRADE_SLOT: &str = ".<upgrade>";

/// The key a Rust collection field or parameter (`Vec<T>`, `VecDeque<T>`,
/// `HashSet<T>`, `BTreeSet<T>`, `&[T]`, `[T; N]`, through `Arc`/`Rc`/`Box`)
/// files its element type `T` under, beside its own name: `calls.<rust_element>`.
/// Skipped by [`is_receiver_slot`] so it never emits a phantom `Type` use.
pub const RUST_ELEMENT_SLOT: &str = ".<rust_element>";

/// The receiver-typing slot a JS/TS explicit primitive or array annotation
/// (`string`, `number`, `boolean`, `bigint`, `symbol`, `T[]`, `readonly T[]`)
/// files its builtin type under: `xs.<js_builtin>`. `<` cannot appear in a
/// receiver name, so the slot cannot collide with any real identifier,
/// [`is_receiver_slot`] skips it during reference resolution (preventing
/// synthetic unresolved `Type` rows), and `binding_declared_types` does not
/// stamp it as a user-type `LocalBinding.declared_type`.
pub const JS_BUILTIN_SLOT: &str = ".<js_builtin>";

/// The receiver-typing slot a JS/TS literal initializer (`[]`, `""`, `/re/`)
/// files its inferred builtin type under: `xs.<js_literal>`. Kept distinct
/// from [`JS_BUILTIN_SLOT`] so conflicting call assignments can invalidate
/// initializer-derived types without wiping explicit type annotations, and
/// skipped by [`is_receiver_slot`] and `binding_declared_types`.
pub const JS_LITERAL_SLOT: &str = ".<js_literal>";

/// The receiver-typing slot a JS/TS explicit collection annotation
/// (`T[]`, `readonly T[]`, `Array<T>`, `ReadonlyArray<T>`, `Set<T>`,
/// `ReadonlySet<T>`, and nullable single-type forms like `T[] | null`)
/// files its nominal element type `T` under: `xs.<js_element>`. Kept
/// distinct from [`JS_BUILTIN_SLOT`] so member calls on the collection
/// itself still classify as `Builtin` (`Array` / `Set`), while iterated
/// and indexed elements resolve to `T`.
pub const JS_ELEMENT_SLOT: &str = ".<js_element>";

/// The receiver-typing slot a Python `self.<field>: T` files its written type
/// under: `self.<field>.<py_field_type>`. The names inside `T` have references
/// of their own.
pub const PYTHON_FIELD_TYPE_SLOT: &str = ".<py_field_type>";

/// The slots a Rust field or parameter held in a standard container files what
/// the container holds under, one per container: `store: Mutex<Store>` files
/// `Store` as `store.<mutex>`. The binding's own type stays `Mutex`, whose
/// methods are not `Store`'s; only an access that reaches the value reads the
/// slot, and only the one its container answers (see [`rust_container_slots`]).
/// The text is the type as written (`Arc<Store>`), so a reader can tell a
/// wrapper's own methods from the value's.
pub const RUST_CONTAINER_SLOTS: &[(&str, &str)] = &[
    ("Mutex", ".<mutex>"),
    ("RwLock", ".<rwlock>"),
    ("RefCell", ".<refcell>"),
    ("Option", ".<option>"),
    ("HashMap", ".<map_value>"),
    ("BTreeMap", ".<map_value>"),
];

/// The slots `method` can read off a Rust container, and `None` for a method
/// that hands out no value. `method` is empty for the container itself
/// (`self.opt.unwrap()`, `if let Some(x) = &self.opt`) and `[]` for an index.
///
/// `unwrapped` says the call's `Option` or `Result` was opened. A `lock()` that
/// was not is a `LockResult`, and `borrow()` that was is another type's.
pub fn rust_container_slots(method: &str, unwrapped: bool) -> Option<&'static [&'static str]> {
    Some(match (method, unwrapped) {
        ("lock", true) => &[".<mutex>"],
        ("read" | "write", true) => &[".<rwlock>"],
        ("borrow" | "borrow_mut", false) => &[".<refcell>"],
        ("" | "as_ref" | "as_mut" | "take", true) => &[".<option>"],
        ("get" | "get_mut", true) => &[RUST_ELEMENT_SLOT, ".<map_value>"],
        ("remove", true) => &[".<map_value>"],
        (
            "first" | "first_mut" | "last" | "last_mut" | "front" | "front_mut" | "back"
            | "back_mut" | "pop" | "pop_front" | "pop_back",
            true,
        ) => &[RUST_ELEMENT_SLOT],
        ("[]", false) => &[RUST_ELEMENT_SLOT, ".<map_value>"],
        _ => return None,
    })
}

/// The containers a Rust receiver may read a value out of, as (container,
/// method, slots that say what it holds): `self.store.lock.unwrap` is
/// `(self.store, lock, mutex)`, `self.items[0]` is `(self.items, get,
/// element or map value)`. See [`rust_container_slots`].
///
/// `self.last.unwrap` reads two ways, `last()` of a collection and the
/// `Option` field `last`; the declarations tell which.
pub fn rust_container_accesses(
    receiver: &str,
) -> impl Iterator<Item = (&str, &str, &'static [&'static str])> {
    let is_plain_ident = |part: &str| {
        !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let is_chain = |chain: &str| !chain.is_empty() && chain.split('.').all(is_plain_ident);
    // The bracket opened first has to be the one closed last: in
    // `self.rows[i].cells[j]` and `self.m[i][j]` it is not, and what is read is
    // no element of the container before it.
    let is_one_index = |index: &str| {
        let mut depth = 0usize;
        index.chars().all(|c| match c {
            '[' => {
                depth += 1;
                true
            }
            ']' => {
                let open = depth > 0;
                depth = depth.saturating_sub(1);
                open
            }
            _ => true,
        })
    };
    // A range yields a slice, not an element.
    let indexed = receiver
        .strip_suffix(']')
        .and_then(|text| text.split_once('['))
        .filter(|(chain, index)| is_chain(chain) && !index.contains("..") && is_one_index(index))
        .and_then(|(chain, _)| Some((chain, "get", rust_container_slots("[]", false)?)));
    let opened = receiver
        .strip_suffix(".unwrap")
        .or_else(|| receiver.strip_suffix(".expect"))
        .or_else(|| receiver.strip_suffix('?'));
    let access = Some(opened.unwrap_or(receiver)).filter(|access| is_chain(access));
    let called = access
        .and_then(|access| access.rsplit_once('.'))
        .and_then(|(chain, method)| {
            Some((
                chain,
                method,
                rust_container_slots(method, opened.is_some())?,
            ))
        });
    let itself =
        access.and_then(|access| Some((access, "", rust_container_slots("", opened.is_some())?)));
    [indexed, called, itself].into_iter().flatten()
}

/// The binder hint for a Rust local bound to a value read out of a container:
/// `let s = self.store.lock().unwrap()` and `if let Some(s) = self.stores.get(k)`
/// hand the resolver `self.store.lock.unwrap.<value>`, the access as a receiver
/// spells it.
pub const RUST_VALUE_OF: &str = ".<value>";

/// Whether a reference is one of the receiver-typing slots filed for
/// receiver typing (`RUST_HELD_BY`, `RUST_UPGRADE_SLOT`, `JS_BUILTIN_SLOT`,
/// `JS_LITERAL_SLOT`, `JS_ELEMENT_SLOT`, `PYTHON_FIELD_TYPE_SLOT`,
/// `RUST_CONTAINER_SLOTS`) rather than a use of a type. Such a
/// reference is a fact the resolver indexes for typing receivers: a reader
/// counting uses must skip the slot.
pub fn is_receiver_slot(reference: &ExtractedReference) -> bool {
    reference.kind == ReferenceKind::Type
        && reference.assigned_to.as_deref().is_some_and(|slot| {
            slot.ends_with(RUST_HELD_BY)
                || slot.ends_with(RUST_UPGRADE_SLOT)
                || slot.ends_with(RUST_ELEMENT_SLOT)
                || slot.ends_with(JS_BUILTIN_SLOT)
                || slot.ends_with(JS_LITERAL_SLOT)
                || slot.ends_with(JS_ELEMENT_SLOT)
                || slot.ends_with(PYTHON_FIELD_TYPE_SLOT)
                || RUST_CONTAINER_SLOTS
                    .iter()
                    .any(|(_, container)| slot.ends_with(container))
        })
}

/// The binder hint for a Rust local bound to a clone of a plain path:
/// `let r = self.rt.clone()` and `let r = Arc::clone(&self.rt)` hand the
/// resolver `self.rt.clone()`. `Clone::clone` returns `Self`, so the local
/// has the path's type and is held through the path's wrapper.
pub const RUST_CLONE_OF: &str = ".clone()";

/// How a value-position reference accesses its target symbol.
///
/// Stored as an optional field on [`ExtractedReference`] inside
/// `file_payloads.extraction_json` and `delta_files.extraction_json`.
/// Absence (`None`) means the access mode was not recorded (for example,
/// in a pre-feature cached payload or a non-value reference) — never a
/// default of `Read`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessMode {
    Read,
    Write,
    ReadWrite,
}

impl AccessMode {
    /// Combine two observed access modes for the same `(source, target)` edge.
    /// A read and a write to the same target aggregate to [`AccessMode::ReadWrite`].
    pub const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Read, Self::Read) => Self::Read,
            (Self::Write, Self::Write) => Self::Write,
            _ => Self::ReadWrite,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::ReadWrite => "read_write",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedReference {
    pub name: String,
    pub kind: ReferenceKind,
    pub span: Span,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enclosing_symbol: Option<String>,
    /// Simple local binding receiving this expression's value, when the
    /// grammar proves an assignment such as `worker = Worker()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_to: Option<String>,
    /// The object half of a member access, when this reference *is* one:
    /// `cfg` for `cfg.enabled`, `cmd` for `cmd.baseline`.
    ///
    /// Without it the extractor flattens `obj.attr` into a bare `attr`, and the
    /// resolver — which refuses to resolve a bare name globally, so that
    /// `except Exception as e` cannot bind to some unrelated `def e` — has no
    /// way to tell a member name from a local variable and drops both. Every
    /// property read, every callback passed by attribute, and every decorator
    /// registration therefore left no edge, and the symbol behind it was
    /// reported dead.
    ///
    /// This is the same field `ExtractedCall` carries for the same reason. A
    /// non-call member use is a method call minus the invocation, so it
    /// resolves on the same rungs: a typed receiver, or a receiver bound by an
    /// import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver_expr: Option<String>,
    /// Optional read/write access semantics for value-position references.
    /// Omitted when `None` so pre-feature payloads and older v30 readers remain
    /// fully compatible without bumping `EXTRACTION_SCHEMA_VERSION`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<AccessMode>,
}

impl ExtractedReference {
    /// Whether liveness reads this use site: heritage in any language, and in
    /// a Go file the types it names and the bare names it reads.
    fn is_read_by_liveness(&self, is_go: bool) -> bool {
        matches!(
            self.kind,
            ReferenceKind::Heritage | ReferenceKind::HeritageInterface
        ) || (is_go
            && (matches!(
                self.kind,
                ReferenceKind::Type | ReferenceKind::TypeQualifier
            ) || (self.kind == ReferenceKind::Name && self.receiver_expr.is_none())))
    }

    /// The simple shape of the expression this reference starts, when it is an
    /// initializer: `T{..}` for a constructor, `T::new` for a Rust associated
    /// constructor, `recv.f` for a call through a receiver, and the bare callee
    /// otherwise. `None` for anything that is not a call or a constructor.
    ///
    /// One owner for the spelling, because two readers need it: the extractor
    /// stamps it on a local binding's `initializer`, and the resolver reads it
    /// for a module-scope value, whose declaration has no local binding.
    ///
    /// A call *reference* does not always carry `receiver_expr` — `Engine::new`
    /// is a `scoped_identifier` whose receiver lives on the mirrored
    /// `ExtractedCall` — so the call whose span contains this reference is
    /// consulted for it.
    pub fn initializer_shape(&self, calls: &CallIndex<'_>) -> Option<String> {
        match self.kind {
            ReferenceKind::Constructor => Some(format!("{}{{..}}", self.name)),
            ReferenceKind::Call => {
                let receiver = self
                    .receiver_expr
                    .as_deref()
                    .or_else(|| calls.receiver_of(self));
                Some(match receiver {
                    // The module keyword, stored with a trailing `::` so it is
                    // not the value `self`. `self::new` stays a path, not
                    // `Type::new`.
                    Some("self::") => format!("self::{}", self.name),
                    Some(receiver) if self.name == "new" => format!("{receiver}::new"),
                    Some(receiver) => format!("{receiver}.{}", self.name),
                    None => self.name.clone(),
                })
            }
            _ => None,
        }
    }
}

/// One file's calls, found by callee and position.
///
/// An initializer's reference is asked which call it begins. Looking through
/// the file's calls for each one costs the square of a long run of
/// `self.x = X()`, so they are sorted once, when the first is asked for.
pub struct CallIndex<'a> {
    calls: &'a [ExtractedCall],
    by_callee: std::cell::OnceCell<std::collections::HashMap<&'a str, Vec<CallSlot>>>,
}

/// One call among those of its callee, which are in order of their starts.
struct CallSlot {
    start: usize,
    end: usize,
    /// Its place in the file's calls.
    call: usize,
    /// The nearest slot before this one that ends after it.
    outer: Option<usize>,
}

impl<'a> CallIndex<'a> {
    pub fn new(calls: &'a [ExtractedCall]) -> Self {
        Self {
            calls,
            by_callee: std::cell::OnceCell::new(),
        }
    }

    fn slots(&self, callee: &str) -> &[CallSlot] {
        let by_callee = self.by_callee.get_or_init(|| {
            let mut found = std::collections::HashMap::<&str, Vec<CallSlot>>::new();
            for (at, call) in self.calls.iter().enumerate() {
                found.entry(&call.callee_name).or_default().push(CallSlot {
                    start: call.span.start_byte,
                    end: call.span.end_byte,
                    call: at,
                    outer: None,
                });
            }
            for slots in found.values_mut() {
                slots.sort_by_key(|slot| slot.start);
                for at in 1..slots.len() {
                    let mut outer = Some(at - 1);
                    while let Some(before) = outer.filter(|&o| slots[o].end <= slots[at].end) {
                        outer = slots[before].outer;
                    }
                    slots[at].outer = outer;
                }
            }
            found
        });
        by_callee.get(callee).map_or(&[], Vec::as_slice)
    }

    /// The calls to what `reference` names whose span holds it, in no order.
    fn around(&self, reference: &ExtractedReference) -> impl Iterator<Item = usize> + '_ {
        let slots = self.slots(&reference.name);
        let (start, end) = (reference.span.start_byte, reference.span.end_byte);
        let mut next = slots
            .partition_point(|slot| slot.start <= start)
            .checked_sub(1);
        std::iter::from_fn(move || loop {
            let at = next?;
            let slot = &slots[at];
            if slot.end >= end {
                next = at.checked_sub(1);
                return Some(slot.call);
            }
            // Nothing between the two ends later than this one does.
            next = slot.outer;
        })
    }

    /// The receiver written on the call `reference` names, from the first call
    /// in the file's order that has one.
    fn receiver_of(&self, reference: &ExtractedReference) -> Option<&'a str> {
        self.around(reference)
            .filter(|&at| self.calls[at].receiver_expr.is_some())
            .min()
            .and_then(|at| self.calls[at].receiver_expr.as_deref())
    }

    /// Where the innermost call `reference` names ends.
    pub fn end_of(&self, reference: &ExtractedReference) -> Option<usize> {
        self.around(reference)
            .map(|at| self.calls[at].span.end_byte)
            .min()
    }
}

#[cfg(test)]
mod call_index_tests {
    use super::*;

    /// The index answers what a look through every call does, for spans that
    /// nest, repeat, touch and cross.
    #[test]
    fn a_call_index_finds_what_a_look_through_every_call_finds() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut below = |limit: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % limit as u64) as usize
        };
        let mut answered = [0usize; 2];
        for round in 0..400 {
            let calls: Vec<ExtractedCall> = (0..below(30))
                .map(|at| {
                    let start_byte = below(40);
                    ExtractedCall {
                        caller_symbol: None,
                        callee_name: ["f", "g"][below(2)].to_string(),
                        receiver_expr: (below(3) > 0).then(|| format!("r{at}")),
                        receiver_chain: None,
                        receiver_kind: None,
                        receiver_dom_type: None,
                        span: Span {
                            start_byte,
                            end_byte: start_byte + below(25),
                        },
                    }
                })
                .collect();
            let index = CallIndex::new(&calls);
            for asked in 0..40 {
                let start_byte = below(45);
                let reference = ExtractedReference {
                    name: ["f", "g", "h"][below(3)].to_string(),
                    kind: ReferenceKind::Call,
                    span: Span {
                        start_byte,
                        end_byte: start_byte + below(6),
                    },
                    enclosing_symbol: None,
                    assigned_to: None,
                    receiver_expr: None,
                    access_mode: None,
                };
                let around = || {
                    calls.iter().filter(|call| {
                        call.callee_name == reference.name
                            && call.span.start_byte <= reference.span.start_byte
                            && call.span.end_byte >= reference.span.end_byte
                    })
                };
                let receiver = around().find_map(|call| call.receiver_expr.as_deref());
                let end = around().map(|call| call.span.end_byte).min();
                assert_eq!(
                    (index.receiver_of(&reference), index.end_of(&reference)),
                    (receiver, end),
                    "round {round}, question {asked}: {reference:?} in {calls:?}"
                );
                answered[usize::from(end.is_some())] += 1;
            }
        }
        assert!(answered.iter().all(|&count| count > 1_000), "{answered:?}");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedExport {
    pub exported_name: String,
    pub local_name: Option<String>,
    pub module_specifier: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedRoute {
    pub framework: String,
    pub http_method: String,
    pub path_pattern: String,
    pub handler_name: String,
    pub span: Span,
    /// The middleware that runs before this route's handler, in order.
    ///
    /// Three states, and the difference between the first two is the point:
    ///
    /// * `None` — no middleware producer ran for this route. Flask, FastAPI,
    ///   Django and Axum routes have none, and so does every route a binary
    ///   older than the field extracted. A consumer must report middleware as
    ///   *unknown* here, never as empty.
    /// * `Some([])` — a producer ran and this route has no middleware.
    /// * `Some([..])` — what the producer found, router-registered entries
    ///   first, then the route's own, which is the order the frameworks run
    ///   them.
    ///
    /// `serde(default)` reads a cached extraction written before the field as
    /// `None`, which is the truth about it.
    #[serde(default)]
    pub middleware: Option<Vec<ExtractedMiddleware>>,
    /// The handler is a function literal written at the registration — Go's
    /// `mux.HandleFunc("/x", func(w http.ResponseWriter, r *http.Request) {…})`
    /// — so `handler_name` is empty and there is no symbol of its own to name.
    /// Its body is the enclosing function's code, the same folding every call
    /// inside it already gets, so the resolver names that function as the
    /// handler. `false` for a named handler, for a wrapping call, and for every
    /// producer that does not set it (`serde(default)` reads an older
    /// extraction that way).
    #[serde(default)]
    pub handler_inline: bool,
}

/// One piece of middleware a route runs through.
///
/// Recorded as written, not as resolved: `name` is the symbol the expression
/// names and `qualifier` the binding it was reached through, and the resolver
/// decides whether that is a repository symbol (a `Registers` edge), an
/// external package, or neither. The extractor cannot tell `middleware.Logger`
/// from chi apart from a repository package called `middleware`; the resolver
/// holds the file's imports and can.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedMiddleware {
    /// The symbol the expression names: `auth` for `auth`,
    /// `requireRole` for `requireRole('admin')` (the factory is the symbol the
    /// repository declares), `Logger` for `middleware.Logger`. Empty when it
    /// names none — an arrow function, a `func` literal — so there is nothing
    /// to bind and the entry is reported by its expression alone.
    pub name: String,
    /// The root binding of a qualified expression — `middleware` in
    /// `middleware.Logger`, `express` in `express.json()` — or `None` for a
    /// bare name.
    #[serde(default)]
    pub qualifier: Option<String>,
    /// The argument's source text, trimmed and capped at
    /// [`MIDDLEWARE_EXPRESSION_CAP`] bytes, so an anonymous entry is still
    /// identifiable.
    pub expression: String,
    pub scope: MiddlewareScope,
    pub span: Span,
}

/// Longest middleware expression kept verbatim, in bytes. An inline arrow
/// function can be a whole handler body; the head of it identifies it.
pub const MIDDLEWARE_EXPRESSION_CAP: usize = 160;

/// Where a piece of middleware was attached to the route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MiddlewareScope {
    /// Registered on the router before the route was: `app.use(auth)`,
    /// `r.Use(auth)`, or inherited by a group derived from that router.
    Router,
    /// Passed in the route's own registration: `app.get('/x', auth, h)`,
    /// gin's `r.GET("/x", auth, h)`, echo's trailing middleware, chi's
    /// `r.With(auth).Get(...)`.
    Route,
}

impl MiddlewareScope {
    pub fn label(self) -> &'static str {
        match self {
            MiddlewareScope::Router => "router",
            MiddlewareScope::Route => "route",
        }
    }
}

impl ExtractedRoute {
    /// The route's identity in the graph.
    ///
    /// A route is a node like any other and needs an id in the same
    /// `file::name` shape the rest of them use: `devmap-resolve` names it as
    /// the source of the `HandlesRoute` edge, `devmap-query` names it on the
    /// node it emits, and `api_routes` reads the verb back off it. The three
    /// must agree, so the format lives here and nowhere else — a second
    /// `format!` in any of them is how they drift apart in silence.
    ///
    /// The file is part of the identity because the method and path are not
    /// unique without it: two blueprints each declaring `GET /health` are two
    /// routes, and collapsing them would drop a node and strand its edge.
    ///
    /// The verb never contains a space or a colon, so a reader can recover it
    /// from the id by taking the token before the first space and then
    /// everything after its last `::` — which is what `api_routes` does, and
    /// why a path containing `::` cannot confuse it.
    pub fn node_id(&self, file_path: &str) -> String {
        format!("{}::{} {}", file_path, self.http_method, self.path_pattern)
    }
}

/// Evidence that something outside the resolvable call graph reaches a symbol.
///
/// `target_symbol` carries the scope: a file-level annotation targets the file
/// path, a symbol-level annotation targets a symbol's `qualified_name`. The two
/// are not interchangeable — a file-level exemption clears every symbol in the
/// file, so a symbol-level signal must never be widened into one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WiringAnnotation {
    pub kind: WiringKind,
    pub target_symbol: String,
    pub details: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WiringKind {
    ScriptEntry,
    /// A file the toolchain compiles as a root — a Cargo crate root, build
    /// script, `bin/`, `examples/` or `benches/` target.
    ///
    /// A claim about the *file* and nothing inside it. Nothing in the source
    /// imports a target root and nothing should, so it is never an unwired
    /// candidate; but its symbols are ordinary code, and an unused helper in
    /// `src/bin/tool.rs` is exactly as dead as one anywhere else. That is why
    /// this is its own kind rather than a `ScriptEntry`, which exempts every
    /// symbol in the file it names.
    TargetRoot,
    Launcher,
    ReExportPackage,
    FrameworkDecorator,
    GeneratedFile,
    Vendored,
    TestFile,
    /// The language makes an explicit call site impossible to observe *and*
    /// forbids the symbol from being marked public — a Rust trait-impl method
    /// cannot carry `pub`, so `is_exported` is structurally always false and
    /// says nothing about whether the method is reachable.
    StructuralExempt,
    /// A runtime, framework, or test harness invokes the symbol without an
    /// explicit call anywhere in the corpus (`func init`, `#[test]`,
    /// `componentDidMount`, `pytest_*`, …).
    RuntimeEntryPoint,
    /// The author declared this file intentionally unwired, with the
    /// `devcouncil: allow-unwired` marker.
    ///
    /// The Python side has honoured this since it was introduced; the kernel
    /// did not, so `dev map dead` and `unwired_candidates` reported files whose
    /// author had already answered the question. An explicit human declaration
    /// outranks a static inference, and one implementation should decide what
    /// "wired" means.
    AllowUnwired,
    /// A dynamic reference to another file that no import edge records.
    ///
    /// `target_symbol` carries one normalized module form of the reference —
    /// `importlib.import_module("pkg.mod")`, `import('./App')`,
    /// `new Worker(new URL('./w.js', import.meta.url))`, `python -m pkg.mod`.
    /// The annotation lives on the file that *makes* the reference; the join
    /// that clears the file being referenced happens in `devmap-analyze`, where
    /// the whole corpus is in scope.
    ///
    /// This is the one thing the Python wiring module held that the kernel
    /// lacked, and it is real false-positive protection: a lazily imported
    /// plugin, a code-split route and a worker entry point are all reachable
    /// and all invisible to an import-edge walk.
    DynamicImport,
    /// A config file declares this *symbol* as a program entry point.
    ///
    /// `target_symbol` is a resolved symbol identity — `pkg/mod.py::func` for
    /// `[project.scripts] cli = "pkg.mod:func"` — not the manifest's own path.
    /// The annotation lives on the manifest that makes the declaration and the
    /// join that clears the symbol happens in `devmap-analyze`, where the whole
    /// corpus is in scope; that is the same shape [`WiringKind::DynamicImport`]
    /// uses, and for the same reason.
    ///
    /// Distinct from [`WiringKind::ScriptEntry`], which is a claim about the
    /// *file* and exempts every symbol in it. A manifest declares no symbols,
    /// so `ScriptEntry` on a `pyproject.toml` exempted nothing at all and the
    /// function a console script names stayed a dead-symbol candidate at the
    /// tier agents are told to act on.
    ConfigEntryPoint,
    /// A file whose presence is what makes a *package* importable, rather than
    /// something another file names: `__init__.py`, `package-info.java`, a
    /// re-export barrel `index.ts`.
    ///
    /// Every `import pkg.sub` goes through `pkg/__init__.py`, and no import
    /// statement anywhere names it. Measured on this repository: 35
    /// `__init__.py` files were unwired candidates, because
    /// `looks_like_reexport_init` clears only the re-export-*only* ones and an
    /// empty or docstring-only marker is the commoner shape.
    ///
    /// A claim about the *file*, like [`WiringKind::TargetRoot`] and for the
    /// same reason: the marker is reachable, and an unused helper somebody
    /// tucked into it is exactly as dead as one anywhere else.
    PackageMarker,
    /// A file a toolchain reads because of what it is *called*.
    ///
    /// `vite.config.ts`, `noxfile.py`, `build.gradle.kts`, `Package.swift`,
    /// `docs/conf.py`. Nothing in the repository imports one and nothing
    /// should; the tool finds it by convention. Treated as an entry root
    /// ([`crate::wiring::tool_config_reason`] names the tool for each), which
    /// is what it is: execution starts there.
    ToolConfig,
    /// A TypeScript ambient declaration (`*.d.ts`).
    ///
    /// It is consulted by the compiler and never imported by path, so an
    /// inbound-edge question about it has no answer. Distinct from
    /// [`Self::ToolConfig`] because it is *not* an entry root — nothing
    /// executes a declaration file — and reporting one as a place execution
    /// starts is a claim `subsystem_map.is_entry_root` passes on to a reader.
    AmbientDeclaration,
    /// Test data, golden output, or an example: a file under `testdata/`,
    /// `fixtures/`, `__snapshots__/`, `examples/` and their spellings.
    ///
    /// Treated as [`Self::TestFile`] is, for both the file and its symbols.
    /// `is_test_path` does not know these directories — it is pinned equal to
    /// the Python rule by a parity test — so 60 of this repository's 138
    /// unwired candidates were `rust/testdata/**`.
    Fixture,
    /// The language's unit of use is the *directory*, and nothing in this build
    /// resolves one.
    ///
    /// Derived from [`crate::languages::LivenessUnit`] rather than from a
    /// source scan, which is why no rule in [`crate::wiring`] emits it: it is a
    /// property of the language, and putting a second path-shaped rule beside
    /// the table is how the two come to disagree about `.tf`.
    DirectoryUnit,
    /// A manifest proving that the package or module rooted at its directory
    /// has no consumer outside the corpus.
    ///
    /// Emitted on the manifest itself — a `package.json` that publishes no
    /// entry point (no `exports`, `main`, `module`, `types`, `typings`,
    /// `browser` or `bin`), or a Gradle build script applying
    /// `com.android.application` — and read by liveness for every source file
    /// whose nearest manifest of that kind is this one. An export in such a
    /// package proves nothing about callers outside the corpus, so an uncalled
    /// one is an `exported_unreferenced` candidate at the unconfirmed tier.
    ///
    /// Also emitted on a Rust *symbol* whose visibility is `pub(crate)`,
    /// `pub(super)`, `pub(self)` or `pub(in path)` (target = its qualified
    /// name): the language, not a manifest, proves it crate-private.
    ///
    /// Not a liveness exemption of any kind, for the file or its symbols: it
    /// is a fact about who *can* call, which only ever widens what is
    /// examined.
    ModulePrivateScope,
}

/// Whether a file can be the subject of a liveness verdict at all, and if not,
/// why not.
///
/// The single owner. Before it, three surfaces decided separately —
/// `unwired_candidates` in `devmap-query`, `files_wholly_inside_clusters` in
/// `devmap-analyze`, and `analyze_liveness` beside it — and the first of them
/// decided by asking [`Extraction::grammar_read_this_file`], which answers
/// *which engine ran*. The two questions coincided only because no grammar is
/// linked for prose, and the code comment beside that gate admitted as much:
/// the exclusion "predates the reason given for it". Link a YAML grammar and
/// every `.yaml` in every repository becomes a delete-this suggestion again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileLiveness {
    /// Not code in the sense liveness means. It declares nothing that could be
    /// stranded, so it is not in the population — neither reported, nor
    /// charged against a coverage or capability gap.
    NotCode { reason: &'static str },
    /// Code, reached by something no import edge records.
    Exempt {
        kind: WiringKind,
        /// What the annotation said, or what the language table says for a
        /// [`WiringKind::DirectoryUnit`]. Carried so a reader can audit the
        /// exemption rather than take it on trust.
        reason: String,
    },
    /// A file whose absence from the import graph is a fact about the code.
    Candidate,
}

impl FileLiveness {
    /// The three-valued label the artifacts publish on a file node.
    ///
    /// `not_applicable` rather than `not_code`, because that is what the value
    /// means to a reader of the picture: the question does not apply. A lone
    /// config dot in the visualizer has to read as "data" and never as "dead".
    pub fn label(&self) -> &'static str {
        match self {
            FileLiveness::NotCode { .. } => "not_applicable",
            FileLiveness::Exempt { .. } => "exempt",
            FileLiveness::Candidate => "candidate",
        }
    }

    /// Whether a file-level finding may name this file.
    pub fn is_candidate(&self) -> bool {
        matches!(self, FileLiveness::Candidate)
    }
}

/// Wiring kinds that clear a file from every *file-level* liveness verdict,
/// **in precedence order**.
///
/// A strictly wider set than the symbol-level one in
/// `devmap_analyze::analyze_liveness`, and the difference is load-bearing:
/// [`WiringKind::TargetRoot`], [`WiringKind::ToolConfig`] and
/// [`WiringKind::PackageMarker`] say the *file* is reached, and say nothing
/// about an unused helper somebody left inside it.
///
/// The order is a decision, not the order the rules happen to run in. A file
/// routinely earns several — `manage.py` is a Django entry point *and* has a
/// `__main__` guard, a `__init__.py` full of re-exports is both a package
/// marker and a re-export package, a vendored bundle is also a minified one —
/// and exactly one of them is reported as the reason. Reading them in
/// `Extraction::wiring` order would make that reason depend on the sequence of
/// `push` calls in `extract_wiring_annotations`, so moving a rule up that
/// function would silently change what every artifact says about a file.
///
/// The order is: the author's own declaration first, then whose code it is,
/// then what it is for, then who runs it. Most specific wins within each
/// group, which is the same rule `analyze_liveness` applies to its exemption
/// reasons.
///
/// [`WiringKind::DynamicImport`] and [`WiringKind::ConfigEntryPoint`] are
/// absent by construction rather than by omission: their `target_symbol` names
/// something *else*, and the caller filters on `target_symbol == file_path`
/// before consulting this list.
const FILE_SCOPED_EXEMPT_KINDS: &[WiringKind] = &[
    // An explicit human declaration outranks every static inference.
    WiringKind::AllowUnwired,
    // Whose code it is.
    WiringKind::Vendored,
    WiringKind::GeneratedFile,
    // What it is for.
    WiringKind::TestFile,
    WiringKind::Fixture,
    WiringKind::ReExportPackage,
    WiringKind::PackageMarker,
    WiringKind::ToolConfig,
    WiringKind::AmbientDeclaration,
    // Who runs it.
    WiringKind::Launcher,
    WiringKind::ScriptEntry,
    WiringKind::TargetRoot,
    WiringKind::FrameworkDecorator,
];

/// One `m(...)` entry of a `type X interface { ... }` declaration.
///
/// Extraction is per file, but a Go interface is routinely declared in one file
/// of a package and satisfied by a type in another. The spec therefore travels
/// on the `Extraction` so `devmap-analyze`, which holds every file at once, can
/// join it against method declarations elsewhere in the same package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoInterfaceMethod {
    /// Name of the interface that declared this method spec, for the reason string.
    pub interface_name: String,
    /// Method name as written in the spec.
    pub method: String,
    /// Declared parameter count, counting each name in a grouped declaration
    /// (`m(x, y int)` is 2) and a variadic parameter as one.
    pub param_count: usize,
}

/// Declared parameter count of one `func (r T) m(...)` in this file.
///
/// Keyed by the method symbol's `qualified_name` so the join is unambiguous
/// when a file declares the same method name on two different receiver types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoMethodParams {
    pub qualified_name: String,
    pub param_count: usize,
}

/// Canonical wording for "this method is reached through an interface".
///
/// Shared by the extraction-time same-file annotation and the package-scoped
/// join in `devmap-analyze` so one match cannot report two different reasons.
pub fn go_interface_exemption_reason(interface_name: &str) -> String {
    format!("implements interface `{interface_name}`; calls reach it through the interface")
}

/// Method symbols that satisfy one of `specs`, paired with the interface name.
///
/// The match verifies method **name** and **parameter count** only. Go has no
/// `implements` keyword — satisfaction is structural — so without a type checker
/// this is the strongest available signal. It does NOT verify parameter or
/// result *types*, the receiver type, or that any value of the concrete type is
/// ever assigned to the interface. Callers must therefore keep `specs` scoped to
/// the Go package that declared them.
pub fn go_interface_method_matches<'a>(
    symbols: &'a [ExtractedSymbol],
    param_counts: &BTreeMap<&str, usize>,
    specs: impl IntoIterator<Item = &'a GoInterfaceMethod>,
) -> Vec<(&'a ExtractedSymbol, &'a str)> {
    let mut by_shape: BTreeMap<(&str, usize), &str> = BTreeMap::new();
    for spec in specs {
        by_shape
            .entry((spec.method.as_str(), spec.param_count))
            .or_insert(spec.interface_name.as_str());
    }
    if by_shape.is_empty() {
        return Vec::new();
    }
    symbols
        .iter()
        .filter(|symbol| symbol.kind == SymbolKind::Method)
        .filter_map(|symbol| {
            let params = *param_counts.get(symbol.qualified_name.as_str())?;
            let interface_name = *by_shape.get(&(symbol.name.as_str(), params))?;
            Some((symbol, interface_name))
        })
        .collect()
}

/// The name under which a Java file's own scope in [`Extraction::scope_locals`]
/// records that it declares at least one type-parameter list (`class Box<T>`,
/// `<U> void f()`), whatever the names in it.
///
/// A file-level fact and not a name: `\u{1}` is no character of a Java
/// identifier, so no use of a name can match it. It exists so a reader that
/// would claim a bare type name for `java.lang` can tell that the file may bind
/// that spelling as a type parameter, which the extractor does not record per
/// name.
pub const FILE_DECLARES_TYPE_PARAMETERS: &str = "\u{1}type_parameters";

/// The prefix under which a JS/TS file's own scope in [`Extraction::scope_locals`]
/// records a CommonJS export it withholds: `\u{1}cjs_withheld:` then the exported
/// name (`default` for `module.exports = …`).
///
/// A file publishes `exports.x` only when it assigns it once and never reassigns
/// `module.exports`; any other assignment is withheld, and this is how the
/// resolver tells an importer why the name was not found.
pub const CJS_WITHHELD_PREFIX: &str = "\u{1}cjs_withheld:";

/// The `signature` of a Java `record` class symbol, so a reader can tell a record
/// from a class (both are `SymbolKind::Class`, and no older reader needs a new kind).
pub const JAVA_RECORD_SIGNATURE: &str = "record";

/// The leading words of every `ParseOutcome::Failed` reason that records a
/// parse-budget overrun. See [`Extraction::is_budget_refusal`].
pub const BUDGET_REFUSAL_PREFIX: &str = "parse budget exceeded: ";

/// The leading words of the `ParseOutcome::Skipped` reason a prose or data file
/// (Markdown, JSON, YAML, config, HTML) reports: a format with no grammar and
/// no declarations to find. See [`Extraction::is_declarationless_format`].
///
/// A reason prefix for the reason [`BUDGET_REFUSAL_PREFIX`] is one:
/// `ParseOutcome` is a serialized shape and a new variant would be a schema
/// change, and these files share their `Skipped` + `NotApplicable` pair with a
/// deliberate decision not to parse a file (a minified bundle, an Android
/// manifest), which *is* an inventory entry.
pub const DECLARATIONLESS_FORMAT_PREFIX: &str =
    "a prose/data format with no declarations to parse: ";

/// Most call sites recorded for one file in a language that has no call
/// extractor. Past this the list is a prefix and the file says how many were
/// dropped, in [`CALLS_DROPPED_PREFIX`].
pub const MAX_CALL_BLIND_SITES: usize = 8_000;

/// Leading words of a diagnostic that names call sites the cap dropped.
///
/// `diagnostics` is cleared before the payload is stored. The coverage-gap
/// inventory still holds the extraction and copies this line into the durable
/// reason, so a capped file does not look complete.
pub const CALLS_DROPPED_PREFIX: &str = "call sites dropped at the scan cap: ";

/// One scope a Rust name can be declared or imported in below the file level:
/// an inline `mod name { .. }` body, or a block that directly holds an item or a
/// `use` (a function body, a nested block). Blocks that hold neither name nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RustScopeSpan {
    pub kind: RustScopeKind,
    /// The module's name; empty for a block.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RustScopeKind {
    Module,
    Block,
}

/// One macro invocation that stands where an item or a statement would: a
/// `mk!();` in a module body or a block. Such an invocation can declare items
/// and `use`s the index never sees, in the scope that holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RustMacroCall {
    /// The macro path as written (`mk`, `std::println`).
    pub name: String,
    pub start: usize,
    /// For `thread_local!`: the `static` names its invocation writes, which are
    /// all it declares. Empty for every other macro.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declares: Vec<String>,
    /// `Some` when the invocation's own tokens hold nothing that could declare
    /// a name whatever the macro does with them (see [`RustInertMacro`]); the
    /// list is the macros invoked among those tokens. `None` otherwise, and for
    /// a payload written before this was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain_arguments: Option<Vec<String>>,
}

/// A `macro_rules!` definition that cannot declare a name in the scope of its
/// invocation by itself: none of its tokens is a keyword that opens an item, a
/// `use`, an `extern crate` or a `let`, and every macro it invokes is written
/// as a bare name, listed in `invokes`. What such a macro expands to can still
/// declare a name through the tokens it is handed
/// ([`RustMacroCall::plain_arguments`]) or through a macro it invokes, so a
/// reader checks those too.
///
/// A name with two definitions in one file is listed only when both qualify,
/// with the union of what they invoke.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RustInertMacro {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invokes: Vec<String>,
}

/// An attribute macro (anything but a known inert built-in) written on an item
/// that can hold or bring in names. It can emit items and `use`s beside the item.
///
/// Recorded only where that matters to a reader today: on an item inside a
/// block, and on a `use`, `mod` or `extern crate` item at any depth. The
/// attributes inside a `cfg_attr(pred, ..)` count as written (the predicate is
/// not evaluated), and a `derive` is inert only when every path it names is a
/// std/core one.
///
/// Known limit, deliberately not closed: an attribute macro on a module-level
/// item (`#[pm::with_use(crate::db::Dup)] struct S;`) or on the function that
/// encloses the call (`#[pm::rewrite] fn run() { .. }`) can emit a `use` or
/// rewrite the body, and is not recorded, so the resolver does not take that
/// scope as unknown. Taking every such attribute (`#[test]`, `#[tokio::main]`,
/// `#[tauri::command]`, `#[instrument]`) as unknown would leave nearly every
/// function without an edge. The `rs.s46*` rows of the accuracy fixture state
/// the true expectation and are known-failing for this reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RustAttrMacro {
    /// The attribute path as written (`pm::with_use`).
    pub name: String,
    pub start: usize,
}

/// One `extern crate name [as alias];` item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RustExternCrate {
    /// The crate as written (`dep`, `self`).
    pub name: String,
    /// The name it binds when that is not its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// A `#[macro_use]` (or a `cfg_attr(.., macro_use)`) is on the item.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub macro_use: bool,
}

/// The macros a Rust file invokes in item or statement position and the ones it
/// defines with `macro_rules!`, plus what can rebind a macro's name.
///
/// `facts_version` says which reading of these fields wrote the payload. A
/// payload that predates it (or a field added later) reads as version 0, and
/// absence of `macro_use_mods`, `no_std`, `no_implicit_prelude` in it is "not
/// recorded", not "none": a reader must treat the file as unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RustMacroFacts {
    /// [`RUST_MACRO_FACTS_VERSION`] when the extractor wrote the payload.
    #[serde(default)]
    pub facts_version: u32,
    pub calls: Vec<RustMacroCall>,
    pub defined: Vec<String>,
    /// The definitions among `defined` that declare nothing by themselves.
    /// Absent from a payload written before it was recorded, which reads as
    /// "none known": the cautious direction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inert: Vec<RustInertMacro>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<RustAttrMacro>,
    /// A `#[macro_use]` sits on something this file cannot account for: not an
    /// inline module, an out-of-line module without a `#[path]` (those are in
    /// `macro_use_mods`), or an `extern crate` item (that is in
    /// [`RustExternCrate::macro_use`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub macro_use: bool,
    /// Every `extern crate` item of the file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extern_crates: Vec<RustExternCrate>,
    /// The names of the out-of-line modules (`mod name;`) a `#[macro_use]` is on.
    /// The macros such a module publishes are known only when its file is
    /// indexed, which the resolver checks. An inline module is read in place, and
    /// one with a `#[path]` is recorded in `macro_use` instead.
    ///
    /// A module nested in inline modules is written as the chain joined by `/`
    /// (`outer/m` for `mod outer { #[macro_use] mod m; }`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub macro_use_mods: Vec<String>,
    /// The file carries `#![no_std]` (or `#![cfg_attr(.., no_std)]`, which may be
    /// on): the std prelude's macros are not all in scope for the crate.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_std: bool,
    /// A `#![no_implicit_prelude]` or `#[no_implicit_prelude]` is written in the
    /// file. Taken as holding for the whole crate: the cautious direction.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_implicit_prelude: bool,
}

/// The reading of [`RustMacroFacts`] the extractor writes now. A resolver that
/// meets a lower number must not trust the absence of anything in them. The
/// comparison is `>=`, so a resolver that meets a *higher* number trusts the
/// facts as they are: a downgraded binary reads facts newer than it understands.
///
/// v2 adds [`RustScopeFacts::method_impls`], [`RustScopeFacts::cfg_attr_spans`],
/// and `cfg_spans` coverage for `struct_item` / `enum_item` / `trait_item` /
/// `type_item`.
///
/// v3 preserves full Rust path qualifiers on `impl path::Trait for Type`
/// heritage references (`receiver_expr`) and emits full-path `TypeQualifier`
/// records across parameter, field, return, and local type positions.
pub const RUST_MACRO_FACTS_VERSION: u32 = 3;

/// The module a Rust `mod` declaration names, read from the declaration's own
/// text (`ExtractedImport::raw_import`, which for a `mod_item` is the whole item
/// and starts at its visibility): `mod log;`, `pub mod log;`, `pub(crate) mod
/// log;`, `pub(in a::b) mod log;`. `None` for anything that is not a `mod`
/// declaration, a `use` above all. The one reading every resolver rule shares, so
/// a visibility prefix cannot turn a module into something else.
pub fn rust_mod_declaration_name(raw_import: &str) -> Option<&str> {
    let mut rest = raw_import.trim_start();
    if let Some(after_cfg) = rest.strip_prefix("#[cfg(test)]") {
        rest = after_cfg.trim_start();
    }
    if let Some(after_pub) = rest.strip_prefix("pub") {
        let after_pub_trimmed = after_pub.trim_start();
        rest = if after_pub_trimmed.starts_with('(') {
            let mut depth = 0usize;
            let mut end = None;
            for (at, ch) in after_pub_trimmed.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(at + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            &after_pub_trimmed[end?..]
        } else if after_pub.starts_with(char::is_whitespace) {
            after_pub_trimmed
        } else {
            return None;
        };
    }
    let rest = rest.trim_start().strip_prefix("mod")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let name = rest.trim_start();
    let end = name
        .find(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '#'))
        .unwrap_or(name.len());
    (end > 0).then(|| &name[..end])
}

#[cfg(test)]
mod rust_mod_declaration_name_tests {
    use super::rust_mod_declaration_name;

    #[test]
    fn every_visibility_form_names_the_module() {
        for (raw, name) in [
            ("mod log;", "log"),
            ("  mod log ;", "log"),
            ("pub mod log;", "log"),
            ("pub(crate) mod log;", "log"),
            ("pub(super) mod log;", "log"),
            ("pub(self) mod log;", "log"),
            ("pub(in crate::a) mod log;", "log"),
            ("pub (crate) mod log;", "log"),
            ("pub  mod  r#type;", "r#type"),
            ("mod\tlog;", "log"),
        ] {
            assert_eq!(rust_mod_declaration_name(raw), Some(name), "{raw:?}");
        }
    }

    #[test]
    fn what_is_not_a_mod_declaration_is_none() {
        for raw in [
            "use log;",
            "pub use log::mod_x;",
            "pub(crate) use a::b;",
            "module log;",
            "public mod log;",
            "pubmod log;",
            "pub(crate mod log;",
            "mod;",
            "",
        ] {
            assert_eq!(rust_mod_declaration_name(raw), None, "{raw:?}");
        }
    }
}

/// Which kind of block a Rust method is written in.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RustImplKind {
    /// `impl Type { fn f() }`.
    Inherent,
    /// `impl Trait for Type { fn f() }`.
    TraitImpl {
        /// The trait path as written (`Make`, `crate::m::Make`), generics stripped.
        trait_path: String,
    },
    /// `trait Trait { fn f(); }`, with or without a default body.
    TraitDecl,
}

/// One method of an `impl` or `trait` block, for telling inherent methods
/// apart from trait implementations and trait declarations (`R-inherent`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RustMethodImpl {
    /// The block's owner aligned with `enclosing_type_name`: the `impl`'s type
    /// (generics stripped, e.g. `Store` or `m::Store`), the trait's name for a
    /// `trait` block, or `fn_name.Type` for a function-local type.
    pub owner: String,
    pub method_name: String,
    pub kind: RustImplKind,
    /// The inline module path (`outer::inner`) holding the block; empty for
    /// the file module or a function-local block.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub module: String,
    /// True when an inherent `impl` carries generic type arguments on its self
    /// type (`impl Foo<u8>`), distinguishing separate specializations from
    /// plain repeated/cfg blocks (`impl Resolver`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub specialized: bool,
    pub span: TextRange,
}

/// Rust facts the symbol table cannot carry. See [`Extraction::rust_scope_facts`].
///
/// The extractor files an inline module's items, and the items of a function
/// body, under the enclosing namespace, so "this file declares `Dup`" says nothing
/// about which code can see that declaration. These facts say where each scope
/// sits, so a resolver can ask which declarations and imports a byte offset sees.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RustScopeFacts {
    /// Every module body and item-holding block, in source order.
    pub scopes: Vec<RustScopeSpan>,
    /// The macro name of every item-position macro invocation (`mk!();`), at any
    /// depth. Such an invocation can declare names the index never sees.
    pub item_macros: Vec<String>,
    /// `(item start byte, visibility text)` for every item whose visibility is
    /// restricted: `pub(crate)`, `pub(super)`, `pub(self)`, `pub(in path)`. A
    /// plain `pub` and a private item are told apart by `is_exported`.
    pub restricted_visibility: Vec<(usize, String)>,
    /// Spans of the functions, impl blocks and modules under a `#[cfg(..)]`
    /// attribute: two bodies of one method that both sit in such spans are
    /// alternatives, not two impls.
    pub cfg_spans: Vec<(usize, usize)>,
    /// Spans of the functions, impl blocks, modules and `use` items carrying
    /// `#[cfg_attr(..)]` directly above them, kept separate from `cfg_spans`
    /// so `#[cfg_attr]` does not gate `R-cfg` while macro-rebinding checks
    /// continue to observe it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cfg_attr_spans: Vec<(usize, usize)>,
    /// The macros invoked in item or statement position and the ones defined.
    /// `None` is "not recorded" (a payload written before they were), which a
    /// reader must treat as unknown, never as "no macros".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub macros: Option<RustMacroFacts>,
    /// Every method written in an `impl` or `trait` block, carrying whether it
    /// belongs to an inherent impl, a trait impl, or a trait declaration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub method_impls: Vec<RustMethodImpl>,
    /// `(call start byte, spent_supers)` for `super::..` call receivers inside
    /// inline modules whose leading `super`s were absorbed into `self::..`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absorbed_super_sites: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SvelteStorePayloadKind {
    /// A variable, parameter, or destructured prop binding whose value is a
    /// Svelte store carrying `payload_type`.
    Binding,
    /// An interface or type alias extending/aliasing `Readable<T>` or
    /// `Writable<T>` (e.g., `interface FeatureStore extends Readable<FeatureState>`).
    StoreType,
    /// A factory function returning a custom store with `subscribe` backed by
    /// `writable<T>` or `readable<T>` (e.g., `function createRepoStore()`).
    Factory,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SvelteStorePayload {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub kind: SvelteStorePayloadKind,
    pub payload_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Extraction {
    pub file_path: String,
    pub language: String,
    /// `source_identity` of the file bytes (FNV-1a 64 with the byte length
    /// folded in), under the name the payload JSON and SQL columns always had.
    pub content_hash: u64,
    #[serde(default = "default_extraction_engine")]
    pub engine: ExtractionEngine,
    pub parse_outcome: ParseOutcome,
    pub symbols: Vec<ExtractedSymbol>,
    pub imports: Vec<ExtractedImport>,
    pub calls: Vec<ExtractedCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exports: Vec<ExtractedExport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<ExtractedReference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<ExtractedRoute>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wiring: Vec<WiringAnnotation>,
    /// Go `package` clause. Required after durable persist strips `source_code`,
    /// so G20 stars and package-level import edges survive reload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_package: Option<String>,
    /// Kotlin/Java `package` header. Two files with the same clause share one
    /// unqualified namespace — across source sets too, which is why a test in
    /// `src/test` reaches a `src/main` class with no import. Kept on the
    /// extraction (not derived from the path) because a package need not match
    /// its directory, and a durable reload strips `source_code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jvm_package: Option<String>,
    /// Kotlin lambdas whose implicit `this` is a written expression:
    /// `editor.apply { .. }`, `x.run { .. }`, `with(x) { .. }`. A bare call
    /// inside one is first a member of that receiver, and only then a function
    /// in scope — which the call alone cannot say.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_receivers: Vec<ScopeReceiver>,
    /// Byte spans of every Kotlin `lambda_literal` in the file, sorted. Used to
    /// refuse bare enclosing-class member fallback inside unmodelled DSL lambdas.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kotlin_lambda_spans: Vec<TextRange>,
    /// Structured typing facts for Kotlin function declarations (type parameters,
    /// `Class<T>` parameter bindings, and function-type parameter lists).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kotlin_fn_facts: Vec<KotlinFnFact>,
    /// Explicit type arguments and `T::class.java` arguments at Kotlin call sites.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kotlin_call_type_args: Vec<KotlinCallTypeArg>,
    /// Structured template type-parameter lists for C++ template functions and methods.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cpp_template_fn_facts: Vec<CppTemplateFnFact>,
    /// Explicit template type arguments recorded at C++ call sites (`fn<T>()`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cpp_call_type_args: Vec<CppCallTypeArg>,
    /// Unwrapped nominal payload types for Svelte stores declared in this file
    /// (`Readable<T>`/`Writable<T>` annotations, interfaces extending them,
    /// `writable<T>`/`readable<T>`/`derived` initializers, and custom store
    /// factories returning `subscribe`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub svelte_store_payloads: Vec<SvelteStorePayload>,
    /// Structured `typealias` records a Swift file declares, sorted. A member
    /// alias (`extension Depot { typealias Stock = Lot }`) stores its owning
    /// type (`Depot`) and target (`Lot`) so the resolver resolves it inside
    /// `Depot` instead of abstaining, while still abstaining on ambiguous or
    /// unresolvable aliases.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_swift_type_aliases"
    )]
    pub swift_type_aliases: Vec<SwiftTypeAlias>,
    /// Whether a Go file carries a build constraint — a `//go:build` or
    /// `// +build` directive, or an implicit `_GOOS`/`_GOARCH` filename suffix.
    /// Always false for non-Go files.
    ///
    /// Go forbids two package-level declarations of one name, so a package that
    /// declares the same name in two files can only compile if those files are
    /// mutually exclusive — which is to say, build-constrained. Recording the
    /// constraint is what lets `analyze_liveness` tell a *spurious* ambiguity
    /// between platform variants of one identity from a genuine one between two
    /// unrelated symbols.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub go_build_constrained: bool,
    /// Interface method specs declared in this file. Empty for non-Go files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub go_interface_methods: Vec<GoInterfaceMethod>,
    /// Parameter counts of the Go method declarations in this file, so a
    /// cross-file interface join can compare arity and not just name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub go_method_params: Vec<GoMethodParams>,
    /// Every **unexported** name a Go selector could reach that is not a
    /// concrete method: struct field names (embedded fields by their type's
    /// name) and interface method names, from *every* struct and interface
    /// literal in the file — named types, generic constraints, anonymous
    /// structs alike. Sorted and deduplicated.
    ///
    /// The veto half of the resolver's unexported-selector rung. Inside
    /// package P, `x.m()` with a lowercase `m` can only name something P
    /// declares — Go refuses an unexported selector from another package even
    /// through embedding — so exactly one concrete method `m` in P is the
    /// callee *unless* a field or an interface method of P shares the name.
    /// Exported names are not recorded: the rung never answers for them,
    /// because an exported selector can name another package's method.
    ///
    /// `None` means "not collected" — a non-Go file, or an extraction cached
    /// before this field existed — and the rung abstains for the whole package
    /// rather than read absence as "no namesake". `Some(vec![])` is a real
    /// answer: this file declares no such name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_member_names: Option<Vec<String>>,
    /// Go declarations, local scopes and call receivers as structured facts, the
    /// input the resolver's Go type evaluator reads. `None` for a non-Go file or
    /// an extraction cached before it existed — the evaluator then abstains
    /// rather than read absence as "no declarations".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go_facts: Option<crate::gofacts::GoFacts>,
    /// `(qualified scope, local name)` for every value a callable binds itself:
    /// parameters, `let`/`:=`/`=` targets, loop variables, `with … as` handles.
    ///
    /// The resolver's `LocalBinding` tier answers "this bare call went to a
    /// value this scope declared, not to a symbol it failed to find". Without
    /// this it could only see typed parameters — Rust and Go signatures — so a
    /// Python `cls(...)` in a classmethod, a `let handler = |…|` invoked below
    /// it, or a locally bound helper all landed in the tier that means "possible
    /// defect".
    ///
    /// The scope string is the callee-side identity of the enclosing callable,
    /// which is exactly what `ExtractedCall::caller_symbol` records, so the two
    /// join without a second naming rule. Sorted and deduplicated at emission:
    /// it is derived from a `HashSet`, and the determinism gate digests this
    /// payload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_locals: Vec<(String, String)>,
    /// The name of every inline `mod name { … }` block a Rust file declares, at
    /// any nesting. Sorted and deduplicated; empty for every other language.
    ///
    /// The extractor files an inline module's items under the file's own
    /// namespace, so `fast_impl::gated()` written beside `mod fast_impl { pub fn
    /// gated() }` names a function this file declares — but nothing in the
    /// symbol table says `fast_impl` is a module of *this file* rather than a
    /// crate or a sibling file, and binding a path by its last segment alone
    /// would hand `tokio::spawn()` to any local `spawn`. This is the fact that
    /// tells the two apart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rust_inline_modules: Vec<String>,
    /// The scopes, item macros, restricted visibilities and `#[cfg]` items of a
    /// Rust file, or `None` when none were collected - every other language, and
    /// an extraction written before this field existed. `None` is not "empty":
    /// a reader must treat it as "scope unknown" and never read it as "this file
    /// declares nothing a call site could not see".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rust_scope_facts: Option<RustScopeFacts>,
    /// `(type, target)` for every `impl Deref for type { type Target = target; }`
    /// a Rust file declares, both reduced to their bare names. Sorted and
    /// deduplicated; empty for every other language.
    ///
    /// A method call the receiver's own type does not declare is looked up on
    /// the type it dereferences to — `guard.inner()` through `Deref<Target =
    /// Inner>` — and the symbol table has no record that `Guard` derefs at all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rust_deref_targets: Vec<(String, String)>,
    /// The type parameter each blanket impl in a Rust file implements its
    /// trait for — `T` for `impl<T: Display> Describe for T`. Sorted and
    /// deduplicated; empty for every other language.
    ///
    /// The impl's methods are filed under that parameter (`T.describe`), which
    /// names no type, so without this a receiver whose own type declares no
    /// such method could never reach the one impl that supplies it for every
    /// type.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rust_blanket_impl_params: Vec<String>,
    /// Calls Rust makes without writing one: `a + b` is `a.add(b)`, `t[i]` is
    /// `t.index(i)`, `let g = Guard::new();` runs `Guard::drop` at the end of
    /// the scope, `let m: Meters = x.into();` calls `Meters::from`. Empty for
    /// every other language.
    ///
    /// Kept apart from `calls` because they are candidates, not statements: an
    /// `a + b` on integers is the overwhelmingly common case and names no
    /// symbol, so a candidate that binds to nothing is dropped rather than
    /// recorded as an unresolved call. One that binds is a real edge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rust_implicit_calls: Vec<ExtractedCall>,
    /// The `From::from` a Rust `?` may call: one candidate per `?` in a
    /// function declared to return `Result<_, E>`, its receiver the bare `E`.
    /// Empty for every other language.
    ///
    /// Apart from [`Self::rust_implicit_calls`] because the evidence is weaker:
    /// the operand's own error type is not known, and `?` on a value whose
    /// error already is `E` runs the identity conversion, not `E`'s impl. So a
    /// candidate that binds is a possible call, scored below the HIGH tier, and
    /// one that binds nothing is dropped. `?` inside a closure or an async
    /// block (which return their own type), on an `Option`, or on a call to a
    /// function of this file whose declared error type is `E` itself yields no
    /// candidate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rust_try_conversions: Vec<ExtractedCall>,
    /// Locally bound names at exact call/reference start offsets. Unlike graph
    /// caller identities, these distinguish unnamed callbacks and captures.
    /// Sorted and deduplicated; persists after source text is stripped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_bindings: Vec<LocalBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_code: Option<String>,
    /// String literals in this file, each with the symbol that encloses it.
    ///
    /// Empty on an extraction cached before literals were indexed. A const
    /// whose value is a string also contributes a site at each use of that
    /// const, so the reader is a site even when the literal is written once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub literals: Vec<ExtractedLiteral>,
    /// How each module-scope JS/TS `const` object is built, and every
    /// `Object.assign(name, …)` that writes into one, in source order.
    ///
    /// `const w = { ...core, clear: clearLogs }`, `const w = Object.assign({},
    /// core)` and `const w = core` all give `w` members its own declaration
    /// never spells, and the resolver needs the *order* the properties are
    /// applied in (the last write wins) to say which source owns a key. Empty
    /// for every other language. An extraction cached before this field existed
    /// (schema v95 and older) is never served: the schema version moved to 96
    /// with it, because an empty list cannot say "not collected".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub js_objects: Vec<JsObjectFact>,
    /// Structural object-shape facts extracted from JS/TS/TSX/Svelte source:
    /// factory return shapes with local initializer bindings, TypeScript `type`
    /// object aliases, `createContext<T>` bindings, and JSX `<Context.Provider value={...}>`
    /// bindings. Empty for every other language.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub structural_shapes: Vec<StructuralShapeFact>,
    /// One fact per Kotlin/Java declaration that the `symbols` row cannot say:
    /// its kind, modifiers, type-parameter names, header and body spans, a
    /// type alias's target and a companion's name. Joined to a symbol by
    /// `(qualified_name, start_byte)`; a companion, which is deliberately not a
    /// symbol, is keyed by the host's `qualified_name` and its own start byte.
    /// Sorted and deduplicated at emission.
    ///
    /// A side table and not a field on `ExtractedSymbol`, so a new declaration
    /// fact never touches the ~35 sites that build a symbol by literal. Empty
    /// for every other language. An extraction cached before schema v98 is
    /// never served: an empty list cannot say "not collected".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jvm_decls: Vec<JvmDeclFact>,
    /// The package or namespace each region of a Scala or C# file belongs to:
    /// `package a.b`, chained `package a` / `package b` (which is `a.b`), block
    /// forms, `namespace N { }` and the file-scoped `namespace N;` (which runs
    /// to the end of the file). Sorted by start and deduplicated.
    ///
    /// One field for both languages, because the question is the same: which
    /// package does the type declared at this byte live in. Kotlin and Java
    /// keep their single header in [`Self::jvm_package`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub package_scopes: Vec<PackageScope>,
    /// The extent of the enclosing block or lambda of each local binding a
    /// Kotlin or Java callable declares, so a name is shadowed only where its
    /// binding is in scope. [`Self::scope_locals`] stays the flat
    /// `(scope, name)` list; this is its extent. Sorted and deduplicated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_extents: Vec<LocalExtent>,
    /// Byte ranges where declarations may be missing from `symbols`: where the
    /// Kotlin, Java or Scala grammar lost the construct after a parse error, or
    /// parsed it as an expression. A reader that sees a name resolve to nothing
    /// inside one of these ranges must abstain, not conclude the name is
    /// undeclared. Sorted and deduplicated.
    ///
    /// Absence is a claim: `parse_outcome` alone cannot say *where* the loss
    /// is, and a file that parsed clean can still have dropped a declaration.
    ///
    /// For Kotlin a range is listed here when the grammar read a declaration as
    /// an expression and the extractor could **not** repair it: the same range
    /// is in `parse_outcome`'s `error_ranges`, and nothing the grammar's
    /// expression reading produced inside it is published. A range that was
    /// repaired is in [`Self::recovered_decl_ranges`] instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decl_gaps: Vec<TextRange>,
    /// Byte ranges the grammar read as an expression and the extractor repaired:
    /// a Kotlin statement such as `@A @B private fun f() {}` that parses with no
    /// error and no declaration, re-parsed as the declaration it is, whose
    /// symbols, calls and references replaced what the expression reading
    /// produced there. Inside one of these ranges `symbols` is complete, so a
    /// reader need not abstain; the range exists so that a repair is visible
    /// rather than indistinguishable from a file the grammar read correctly.
    /// `parse_outcome` is `Clean` again unless something else is wrong with the
    /// file. Also the top-level statements of a Kotlin file in which a `;` was
    /// written over a space so that a one-line class body parses (see
    /// `kotlinsemi`); the text and every offset are the file's own.
    /// Sorted and deduplicated; empty for every language but Kotlin.
    ///
    /// Apart from [`Self::decl_gaps`] on purpose: that field means "a resolver
    /// must abstain inside", and a repaired range is the opposite claim.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovered_decl_ranges: Vec<TextRange>,
    /// Calls whose target is chosen at run time and that no `calls` row can
    /// name: Python's `getattr(o, 'cmd_' + n)()`. A side table and not an
    /// `ExtractedCall`, so a fake callee name never reaches the resolver.
    /// Sorted and deduplicated; empty for every other language.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dynamic_dispatch: Vec<DynamicDispatch>,
    /// Qualified names of C/C++/ObjC/CUDA file-private `static` free functions
    /// defined in non-header translation units (internal linkage).
    ///
    /// Kept separate from `ExtractedSymbol::is_exported` because C-family
    /// `is_exported` intentionally returns `false` for non-`static` definitions
    /// in implementation files so dead-code analysis can inspect them. Header
    /// `static` / `static inline` definitions are excluded because `#include`
    /// callers legitimately call them across files, and C++ `static` class
    /// methods (`owner.is_some()`) have external linkage. Sorted and
    /// deduplicated; empty for every other language.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tu_private_statics: Vec<String>,
    /// Extracted Java-only semantic facts used by the Java route verdict
    /// (`docs/devmap/design/cstyle-import-using-lookup-rules.md`, §10.2–§10.3).
    ///
    /// Presence of `Some(_)` is also the capability marker proving that
    /// `TypeQualifier` extraction, scoped type parameters, qualified type
    /// spellings, constructor type spans, anonymous-subclass heritage, and
    /// `private` member tracking ran for this Java file. Pre-Track-B payloads
    /// deserialize as `None` and fail closed on qualified types rather than
    /// falling through to `SamePackage 1.00`. Empty (`None`) for all other
    /// languages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub java_facts: Option<JavaFacts>,
    /// C++ `using` declarations, `using namespace` directives, and
    /// `namespace alias = ...` definitions extracted for this file (M2).
    ///
    /// Sorted and capped at [`MAX_CPP_USINGS_PER_FILE`]; empty for non-C++
    /// files and pre-M2 payloads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cpp_usings: Vec<CppUsingFact>,
    /// C++ `namespace` block spans and canonical paths in this file (M3).
    ///
    /// Sorted and capped at [`MAX_CPP_NAMESPACE_SCOPES_PER_FILE`]; empty for
    /// non-C++ files and pre-M2 payloads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cpp_namespace_scopes: Vec<CppNamespaceScope>,
    /// Capability marker set to `true` when the C++ `using`/namespace extractor
    /// completed for this file. Pre-M2 serialized payloads deserialize this as
    /// `false`, telling the resolver to fail closed (`Unmodelled`) rather than
    /// assume the file has zero `using` declarations or directives.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cpp_using_extracted: bool,
    /// C# `using`, `using static`, `using Alias = ...`, and `global using`
    /// directives extracted for this file (`ft-b9d21ab4` C# slice).
    ///
    /// Sorted and capped at [`MAX_CSHARP_USINGS_PER_FILE`]; empty for non-C#
    /// files and pre-extraction payloads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub csharp_usings: Vec<CSharpUsingFact>,
    /// C# `namespace` (`namespace_declaration` and
    /// `file_scoped_namespace_declaration`) spans and dotted paths in this file.
    ///
    /// Sorted and capped at [`MAX_CSHARP_NAMESPACE_SCOPES_PER_FILE`]; empty for
    /// non-C# files and pre-extraction payloads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub csharp_namespace_scopes: Vec<CSharpNamespaceScope>,
    /// Capability marker set to `true` when the C# `using`/namespace extractor
    /// completed for this file. Pre-extraction payloads deserialize this as
    /// `false`, telling the resolver to fail closed (`Unmodelled`) rather than
    /// assume the file has zero `using` directives.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub csharp_using_extracted: bool,
    /// Typed Python side-table facts collected by `pyfacts::collect` (schema v113+).
    ///
    /// Presence of `Some(facts)` with `!facts.capped` proves Python fact
    /// extraction ran to completion for this file; pre-v113 payloads
    /// deserialize as `None` and fail closed. Empty (`None`) for all other
    /// languages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub py_facts: Option<PythonFacts>,
    /// Nearest enclosing `.csproj` root directory for this C# file (e.g. `"Api"`
    /// for `Api/Api.csproj`, `""` for a repo-root `.csproj`, or `None` when no
    /// `.csproj` has been associated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csharp_project_root: Option<String>,
    /// PHP `use`, `use function`, and `use const` directives (including grouped
    /// clauses and `as` aliases) extracted for this file.
    ///
    /// Sorted and capped at [`MAX_PHP_USES_PER_FILE`]; empty for non-PHP files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub php_uses: Vec<PhpUseFact>,
    /// PHP `namespace` (`namespace_definition`, both statement and bracketed
    /// forms) lexical spans and backslash-separated paths in this file.
    ///
    /// Sorted and capped at [`MAX_PHP_NAMESPACE_SCOPES_PER_FILE`]; empty for
    /// non-PHP files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub php_namespace_scopes: Vec<PhpNamespaceScope>,
    /// Eligible compound sub-function AST blocks extracted from `Function` and
    /// `Method` bodies for sub-function clone detection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clone_blocks: Vec<ExtractedCloneBlock>,
    /// Static process-invocation sites (`exec.CommandContext`, `Command::new`,
    /// `execFileSync`, `subprocess.run`) extracted for deterministic
    /// cross-language seam resolution. Sorted and deduplicated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub process_invocations: Vec<ProcessInvocationSite>,
    /// Package-level Go binary identity constants and resolver literals
    /// (`const identity = "dc-verify"`, `ResolveComponent("devmap", ...)`) used
    /// to resolve indirect `exec.CommandContext(ctx, c.Binary, ...)` sites when
    /// unique within a Go package. Sorted and deduplicated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub go_binary_hints: Vec<GoBinaryHint>,
    /// Compile-time embedded asset directives (`include_str!`, `include_bytes!`,
    /// Go `//go:embed`) extracted for deterministic cross-language seam
    /// resolution. Sorted and deduplicated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub embedded_assets: Vec<EmbeddedAssetSite>,
    /// Static HTTP client call sites (`fetch`, `axios`, `requests`, `httpx`,
    /// HTTP client wrappers, Go `http.Get`/`NewRequest`) extracted for
    /// deterministic client-to-route seam resolution. Sorted and deduplicated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub http_client_calls: Vec<HttpClientCallSite>,
}

/// One static process-invocation call site extracted from source code.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProcessInvocationSite {
    /// Static binary name literal when written directly at the call site
    /// (`exec.Command("devmap", ...)`). `None` when the command argument is an
    /// expression such as `c.Binary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_literal: Option<String>,
    /// Non-literal command expression (e.g. `"c.Binary"` or `"binary"`), kept
    /// only so the resolver can tell an indirect configured binary apart from a
    /// direct literal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_expr: Option<String>,
    /// Enclosing callable's qualified name, if inside a function or method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enclosing_symbol: Option<String>,
    /// 1-based line number of the invocation.
    pub line: usize,
}

/// One package-level binary identity hint extracted from a Go file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct GoBinaryHint {
    /// The literal binary name (e.g. `"dc-verify"`, `"devmap"`).
    pub value: String,
    /// Where the hint came from (`"const"` or `"resolver_call"`).
    pub source_kind: String,
}

/// One compile-time embedded asset directive (`include_str!`, `include_bytes!`,
/// or Go `//go:embed`) with a static relative path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EmbeddedAssetSite {
    /// Path written in the directive (relative to the embedding file's dir).
    pub asset_path: String,
    /// Enclosing callable's qualified name, if inside a function or method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enclosing_symbol: Option<String>,
    /// 1-based line number of the directive.
    pub line: usize,
}

/// One static HTTP client call site extracted for build-time route matching.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct HttpClientCallSite {
    /// Static URL or path pattern as written (e.g. `"/api/users/${id}"`).
    pub url: String,
    /// Uppercase HTTP verb (`"GET"`, `"POST"`, ..., or `"ANY"`).
    pub verb: String,
    /// Enclosing callable's qualified name, if inside a function or method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enclosing_symbol: Option<String>,
    /// 1-based line number of the call site.
    pub line: usize,
}

/// Cap on each side-table vector in [`JavaFacts`], matching the per-file
/// boundedness of the other side tables on [`Extraction`].
pub const MAX_JAVA_FACTS_PER_FILE: usize = 4096;

/// One segment of a written Java qualified type (`scoped_type_identifier`),
/// recording the leaf segment's byte span and the normalized dotted spelling
/// up to and including that segment (stripping generic type arguments and
/// type-use annotations: `AAClass<String>.BBClass` -> `"AAClass.BBClass"`,
/// `Range.@Nullable Spans` -> `"Range.Spans"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct JavaQualifiedType {
    pub start_byte: usize,
    pub end_byte: usize,
    pub spelling: String,
}

/// A Java type parameter bound by an enclosing class, interface, record, enum,
/// constructor, or method declaration (`scope_start..scope_end`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct JavaTypeParam {
    pub scope_start: usize,
    pub scope_end: usize,
    pub name: String,
}

/// The byte span of the constructed `type` node (strictly before `(`) for a
/// Java `object_creation_expression`, keyed by the expression's own span.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct JavaCtorTypeSpan {
    pub call_start: usize,
    pub call_end: usize,
    pub type_start: usize,
    pub type_end: usize,
}

/// An anonymous subclass (`new Base() { ... }`), recording its `class_body`
/// span and the normalized dotted spelling of its supertype/superinterface.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct JavaAnonymousSubclass {
    pub body_start: usize,
    pub body_end: usize,
    pub supertype: String,
    pub type_start: usize,
}

/// Additive Java-only side tables collected during tree-sitter extraction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JavaFacts {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub qualified_types: Vec<JavaQualifiedType>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub type_parameters: Vec<JavaTypeParam>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constructor_type_spans: Vec<JavaCtorTypeSpan>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anonymous_subclasses: Vec<JavaAnonymousSubclass>,
    /// Qualified symbol names of `private` Java members (methods and nested
    /// types). Separate from `is_exported` (which is `false` for both `private`
    /// and `protected`), so subclasses inherit `protected` members while never
    /// inheriting `private` ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub private_members: Vec<String>,
    /// Qualified symbol names of `static` methods declared on a Java
    /// `interface`. Per JLS 8.4.8.2, interface `static` methods are never
    /// inherited by implementing classes or subinterfaces (unlike `default`
    /// methods and class `static` methods).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interface_static_methods: Vec<String>,
    /// Start byte offsets of bare Java `identifier`s appearing as the `object`
    /// receiver of a `field_access` or `method_invocation` (`Tag.SelfClose`,
    /// `Tag.of(...)`), so the resolver can bind static-receiver class names in
    /// the Type namespace without turning field accesses into ledger rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub static_receiver_sites: Vec<usize>,
}

/// Maximum number of C++ `using` / `namespace alias` facts retained per file.
pub const MAX_CPP_USINGS_PER_FILE: usize = 4_096;

/// Maximum number of C++ `namespace` block scopes retained per file.
pub const MAX_CPP_NAMESPACE_SCOPES_PER_FILE: usize = 4_096;

/// What kind of C++ `using` or namespace-alias statement a [`CppUsingFact`] records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CppUsingKind {
    /// `using ext::trimx;`, `using ::ext::trimx;`, `using ns::a::foo;`
    Declaration,
    /// `using namespace ext;`, `using namespace a::b;`
    Directive,
    /// `namespace alias = a::b;`, `namespace alias = ::a::b;`
    NamespaceAlias,
}

/// One C++ `using` declaration, `using namespace` directive, or
/// `namespace alias = ...` statement extracted from a C++ translation unit (M2).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CppUsingFact {
    pub kind: CppUsingKind,
    /// Byte offset of the statement itself; in non-class scopes lookup only
    /// sees facts whose `start_byte` precedes the use site.
    pub start_byte: usize,
    /// Enclosing lexical scope span (`translation_unit`, namespace body,
    /// `compound_statement` block, or class body) where this statement applies.
    pub scope_span: TextRange,
    /// Enclosing namespace path segments at the site of this statement
    /// (outermost first; empty at global scope).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enclosing_namespace: Vec<String>,
    /// Whether the target path starts with `::` (global-qualified).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub leading_global: bool,
    /// Qualified target path segments:
    /// - `Declaration` (`using a::b::foo;`): `["a", "b", "foo"]`
    /// - `Directive` (`using namespace a::b;`): `["a", "b"]`
    /// - `NamespaceAlias` (`namespace x = a::b;`): `["a", "b"]`
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_path: Vec<String>,
    /// Imported bare name for `Declaration` (`"foo"`), alias name for
    /// `NamespaceAlias` (`"x"`), or `None` for `Directive`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_name: Option<String>,
    /// True when this `using` sits directly inside a class/struct body
    /// (`field_declaration_list`, e.g. `using Base::f;`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_class_scope: bool,
}

/// One C++ `namespace` block's lexical body span and canonical path (M3).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CppNamespaceScope {
    /// Byte span of the `namespace_definition`'s body (`declaration_list`).
    pub span: TextRange,
    /// Full enclosing namespace path segments from outermost to this block
    /// (e.g. `["a", "b"]`; `"anon"` for an anonymous namespace segment).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<String>,
    /// True when this namespace block (or an ancestor) is anonymous
    /// (`namespace { ... }`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_anonymous: bool,
    /// True when this namespace block is declared `inline namespace ...`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_inline: bool,
}

/// Maximum number of C# `using` directives retained per file.
pub const MAX_CSHARP_USINGS_PER_FILE: usize = 4_096;

/// Maximum number of C# `namespace` scopes retained per file.
pub const MAX_CSHARP_NAMESPACE_SCOPES_PER_FILE: usize = 4_096;

/// What kind of C# `using_directive` a [`CSharpUsingFact`] records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CSharpUsingKind {
    /// `using Foo.Bar;`
    Namespace,
    /// `using Alias = Foo.Bar;` or `using Alias = Foo.Bar.Target;`
    Alias,
    /// `using static Foo.Bar.Util;`
    Static,
}

/// One C# `using` directive extracted from a C# compilation unit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CSharpUsingFact {
    pub kind: CSharpUsingKind,
    /// Enclosing lexical scope span (`compilation_unit` or
    /// `namespace_declaration` body) where this directive applies.
    pub scope_span: TextRange,
    /// Normalized dotted target path (e.g. `"MyNs.Util"`).
    pub target: String,
    /// Alias identifier for [`CSharpUsingKind::Alias`], or `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// True when written with the `global` modifier (`global using ...;`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_global: bool,
}

/// One C# `namespace` (`namespace_declaration` or
/// `file_scoped_namespace_declaration`) lexical span and dotted path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CSharpNamespaceScope {
    /// Byte span covered by this namespace declaration.
    pub span: TextRange,
    /// Full dotted namespace path from outermost to this block (e.g. `"A.B"`).
    pub path: String,
}

/// Maximum number of PHP `use` clauses retained per file.
pub const MAX_PHP_USES_PER_FILE: usize = 4_096;

/// Maximum number of PHP `namespace_definition` scopes retained per file.
pub const MAX_PHP_NAMESPACE_SCOPES_PER_FILE: usize = 4_096;

/// What kind of PHP `use` clause a [`PhpUseFact`] records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhpUseKind {
    /// `use Vendor\Domain\Order;` or `use Vendor\Domain\Order as DomainOrder;`
    Class,
    /// `use function Vendor\Domain\helper;`
    Function,
    /// `use const Vendor\Domain\VERSION;`
    Const,
}

/// One PHP `use` clause extracted from a PHP file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PhpUseFact {
    pub kind: PhpUseKind,
    /// Enclosing lexical scope span (bracketed `namespace_definition` body,
    /// statement-form namespace span, or file root) where this `use` applies.
    pub scope_span: TextRange,
    /// Normalized backslash-separated target FQN without leading `\`
    /// (e.g. `"Billing\\Client"`).
    pub target: String,
    /// Local binding name introduced in scope: explicit `as Alias` or the
    /// trailing segment of `target`.
    pub alias: String,
}

/// One PHP `namespace_definition` (statement or bracketed form) lexical span
/// and backslash-separated path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PhpNamespaceScope {
    /// Byte span covered by this namespace declaration.
    pub span: TextRange,
    /// Normalized backslash-separated namespace path (e.g. `"Acme\\Core"`),
    /// or `""` for a global bracketed `namespace { ... }`.
    pub path: String,
}

/// What a [`JvmDeclFact`] declares. Not the symbol kind: a companion is a fact
/// and never a symbol, and a type alias is a fact with no symbol row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JvmDeclKind {
    /// A class, interface, object, enum, record or annotation type.
    Type,
    /// A function, method or constructor.
    Callable,
    /// A Kotlin `companion object`, whose members belong to its host.
    Companion,
    /// A Kotlin `typealias`.
    TypeAlias,
}

/// The modifiers of a [`JvmDeclFact`], as a bitset.
///
/// A named type and not a bare `u16`, so a reader asks `contains(PRIVATE)` and
/// never masks a literal. The bit values are part of the stored payload: a
/// bit is only ever added, never renumbered, and a new bit is an extraction
/// schema bump.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct JvmModifiers(u16);

impl JvmModifiers {
    /// A Kotlin `inner` class: it holds a reference to an instance of its outer
    /// class.
    pub const INNER: Self = Self(1 << 0);
    /// A Java `static` nested type or member.
    pub const STATIC: Self = Self(1 << 1);
    /// A Kotlin `internal` declaration: visible within its module.
    pub const INTERNAL: Self = Self(1 << 2);
    /// `protected`.
    pub const PROTECTED: Self = Self(1 << 3);
    /// A Java declaration with no `public`, `protected` or `private`.
    pub const PACKAGE_PRIVATE: Self = Self(1 << 4);
    /// `private`.
    pub const PRIVATE: Self = Self(1 << 5);
    /// `abstract`.
    pub const ABSTRACT: Self = Self(1 << 6);
    /// A Kotlin `open` declaration: it may be overridden or subclassed.
    pub const OPEN: Self = Self(1 << 7);
    /// A Kotlin `data` class.
    pub const DATA: Self = Self(1 << 8);

    /// No modifier.
    pub const EMPTY: Self = Self(0);

    /// Whether no modifier is set.
    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }

    /// Whether every bit of `other` is set.
    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// This set with the bits of `other` added.
    #[must_use]
    pub fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// One Kotlin or Java declaration's facts. See [`Extraction::jvm_decls`].
///
/// Every span is a [`TextRange`] in the file's own byte coordinates. A fact
/// the extractor could not read is `None`, never an empty value: an empty
/// `type_params` means the declaration has none, and a walk that hit its cap
/// must say so in the extraction's diagnostics rather than return a short list.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct JvmDeclFact {
    /// The symbol this is a fact about, or for a companion the host's.
    pub qualified_name: String,
    /// Start byte of the declaration. With `qualified_name` this is the key:
    /// two overloads share a name and never a start.
    pub start_byte: usize,
    pub kind: JvmDeclKind,
    #[serde(default, skip_serializing_if = "JvmModifiers::is_empty")]
    pub modifiers: JvmModifiers,
    /// Type-parameter names in source order, names only (`T`, not `T : Any`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub type_params: Vec<String>,
    /// From the start of the declaration to the start of its body: supertype
    /// list, primary constructor, annotation arguments, `where` clause,
    /// type-parameter bounds, delegation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<TextRange>,
    /// The body block, when the declaration has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<TextRange>,
    /// A type alias's right-hand side, trimmed. Only for
    /// [`JvmDeclKind::TypeAlias`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias_target: Option<String>,
    /// A named companion's name. Only for [`JvmDeclKind::Companion`]; `None`
    /// is the default name, `Companion`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_name: Option<String>,
}

/// A region of a Scala or C# file and the package or namespace it declares. See
/// [`Extraction::package_scopes`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PackageScope {
    /// The dotted, fully chained name: `a.b` for `package a` then `package b`.
    pub name: String,
    pub span: TextRange,
}

/// The extent a local binding is in scope over. See
/// [`Extraction::local_extents`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LocalExtent {
    /// The enclosing callable's qualified name, the same string
    /// `ExtractedCall::caller_symbol` and `scope_locals` use.
    pub scope: String,
    pub name: String,
    /// From the binding to the end of its enclosing block or lambda.
    pub extent: TextRange,
}

/// How a [`DynamicDispatch`] picks its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DynamicDispatchKind {
    /// `getattr(receiver, name)(..)`: the callee is itself a call.
    Getattr,
}

/// One site that calls something chosen at run time. See
/// [`Extraction::dynamic_dispatch`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DynamicDispatch {
    /// The enclosing callable, as `ExtractedCall::caller_symbol` spells it;
    /// `None` at module level.
    pub caller_symbol: Option<String>,
    /// Start byte of the outer call.
    pub start_byte: usize,
    pub kind: DynamicDispatchKind,
    /// The dispatched-on expression, when written (`self`, `mod`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver: Option<String>,
    /// The literal prefix of the name argument: `cmd_` for `'cmd_' + n`, the
    /// whole string for a literal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_prefix: Option<String>,
    /// Whether the name argument is exactly one string literal, so the target
    /// is `name_prefix` and not a family.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub name_is_literal: bool,
}

/// Hard cap on each Python side-table vector per file to bound memory and time.
pub const MAX_PY_FACTS_PER_FILE: usize = 4096;

/// One local name bound inside a Python callable scope.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PyLocalRebind {
    pub scope: String,
    pub name: String,
}

/// One simple Python attribute-read assignment `target = receiver.attribute`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PyAttrAssign {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub target: String,
    pub receiver: String,
    pub attribute: String,
    pub start_byte: usize,
}

/// One `@pytest.fixture` declaration.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PyFixtureFact {
    pub function_qname: String,
    pub fixture_name: String,
    pub start_byte: usize,
}

/// One `@pytest.mark.parametrize` decorator on a test function or class.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PyParametrizeFact {
    pub target_qname: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub param_names: Vec<String>,
    /// `true` when the parameter names argument was not a static string or
    /// tuple/list of strings, so the resolver must abstain on every fixture
    /// parameter of `target_qname`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opaque: bool,
    pub start_byte: usize,
}

/// One Python tuple-unpack assignment `a, b = callee(...)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PyTupleUnpack {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub targets: Vec<String>,
    pub callee: String,
    pub start_byte: usize,
}

/// One element of a Python `return` or `yield` expression.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PyReturnExpr {
    /// A plain local variable name (`return table, other`).
    Local(String),
    /// A direct call expression (`return Engine(5)`, `return make_engine()`).
    Call(String),
    /// Anything else that cannot be statically typed.
    Opaque,
}

/// One direct `return` or `yield` statement of a Python callable.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PyReturnFact {
    pub function_qname: String,
    pub elements: Vec<PyReturnExpr>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_tuple: bool,
    pub start_byte: usize,
}

/// Typed Python side-table facts collected by `pyfacts::collect` (schema v113+).
///
/// Every list is sorted and deduplicated before emission.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PythonFacts {
    /// Non-import local bindings inside a Python callable scope: parameters,
    /// assignments, annotated/augmented assignments, `for` targets,
    /// `with ... as`, `except ... as`, walrus `:=`, `del`, nested `def`/`class`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_rebindings: Vec<PyLocalRebind>,
    /// Local names with more than one binding site in a callable scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub multi_bound_locals: Vec<PyLocalRebind>,
    /// Parameter names declared on each Python callable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub callable_params: Vec<PyLocalRebind>,
    /// Simple attribute-read assignments `target = receiver.attribute`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attr_assigns: Vec<PyAttrAssign>,
    /// `@pytest.fixture` declarations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pytest_fixtures: Vec<PyFixtureFact>,
    /// `@pytest.mark.parametrize` overrides on functions or classes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pytest_parametrize: Vec<PyParametrizeFact>,
    /// Tuple-unpack assignments `a, b = callee(...)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tuple_unpacks: Vec<PyTupleUnpack>,
    /// Direct `return` / `yield` expression shapes of Python callables.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub return_shapes: Vec<PyReturnFact>,
    /// `true` if extraction hit the per-file deadline or item cap.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub capped: bool,
}

/// One statement that decides what members a JS/TS module-scope object has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsObjectFact {
    /// The const the object is bound to, or the identifier an
    /// `Object.assign` writes into.
    pub name: String,
    pub start_byte: usize,
    /// `true` for the `const name = …` declaration; `false` for a later write
    /// to the object (`Object.assign(name, …)`, `name.k = …`, `delete name.k`,
    /// `Object.defineProperty(name, …)`) or a place it escapes to (passed to a
    /// call, returned, stored in another value), at `start_byte`.
    pub declaration: bool,
    /// A mutation written inside a callable: it may run any number of times,
    /// or never, so the resolver reads it as a source it cannot name.
    pub in_callable: bool,
    /// A module-level write under an `if`, `?:`, `&&`/`||`/`??`, a loop,
    /// `switch` or `try`: it may not run, so it can only make the keys it
    /// touches uncertain.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub conditional: bool,
    /// The identifier (or `ns.name`) whose object this declaration *is*, not a
    /// copy of: `const w = core` and `const w = Object.assign(core, …)`. A
    /// write through `w` is then a write to `core`'s members too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias_of: Option<String>,
    /// The properties it applies, in the order JavaScript applies them.
    pub parts: Vec<JsObjectPart>,
}

/// One step of building an object. Later steps overwrite earlier ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum JsObjectPart {
    /// `key() {}` or `key: () => {}`: a function written in place, which the
    /// extractor already files as the symbol `owner.key`.
    Inline(String),
    /// `key: value` or the shorthand `key` where the value is an identifier.
    Forward { key: String, value: String },
    /// A key whose value names nothing the extraction can follow
    /// (`key: make()`, `key: 5`).
    Opaque(String),
    /// `...source`, an `Object.assign` source, or the whole right-hand side of
    /// an alias: an identifier or a one-hop `ns.name`.
    Spread(String),
    /// A source or key the extraction cannot read (`...make()`, `[k]: v`,
    /// `...(a ? b : c)`): it may define any key.
    Unknown,
}

/// A structural object-shape fact extracted from JS/TS/TSX/Svelte source for
/// the resolver's structural object-type table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StructuralShapeFact {
    /// A module-level JS/TS factory function returning an object literal
    /// (directly or via a single unmodified `const` local object literal).
    Factory {
        /// Bare name of the factory (matches module-level symbol name).
        name: String,
        start_byte: usize,
        /// Explicit return type annotation if present (e.g. `Some("Auth")`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        return_type: Option<String>,
        /// Properties of the returned object literal in source order.
        properties: Vec<StructuralProperty>,
        /// Local initializer bindings inside the factory block.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        local_inits: Vec<FactoryLocalInit>,
    },
    /// A TypeScript structural object type alias (`type Auth = { ... }`).
    TypeAlias {
        name: String,
        start_byte: usize,
        /// Member names declared in the object type literal, sorted and deduplicated.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        members: Vec<String>,
    },
    /// A JSX `<Context.Provider value={...}>` binding.
    ContextProvider {
        context_name: String,
        start_byte: usize,
        value: StructuralValueExpr,
    },
    /// A `const Ctx = createContext<T>(...)` binding linking a context name to `T`.
    ContextType {
        context_name: String,
        start_byte: usize,
        type_name: String,
    },
}

impl StructuralShapeFact {
    pub fn start_byte(&self) -> usize {
        match self {
            Self::Factory { start_byte, .. }
            | Self::TypeAlias { start_byte, .. }
            | Self::ContextProvider { start_byte, .. }
            | Self::ContextType { start_byte, .. } => *start_byte,
        }
    }

    pub fn start_byte_mut(&mut self) -> &mut usize {
        match self {
            Self::Factory { start_byte, .. }
            | Self::TypeAlias { start_byte, .. }
            | Self::ContextProvider { start_byte, .. }
            | Self::ContextType { start_byte, .. } => start_byte,
        }
    }
}

/// One property or spread in a factory's returned object literal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StructuralProperty {
    /// Inline method or function value (`key() {}` or `key: () => {}`).
    Inline { key: String },
    /// Property initialized by a direct call expression (`key: callee(...)`).
    Call { key: String, callee: String },
    /// Property forwarding an identifier (`key` or `key: value`).
    Forward { key: String, value: String },
    /// Property initialized by a member access (`key: base.member`).
    Member {
        key: String,
        base: String,
        member: String,
    },
    /// Nested inline object literal (depth-bounded).
    Nested {
        key: String,
        properties: Vec<StructuralProperty>,
    },
    /// Spread of an identifier, dotted reference, or factory call (`...base`, `...make()`).
    Spread { expr: String },
    /// Opaque property whose value cannot be statically followed.
    Opaque { key: String },
    /// Unreadable spread or computed key that may overwrite earlier properties.
    Unknown,
}

/// A local variable initializer inside a factory block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactoryLocalInit {
    pub name: String,
    pub init: StructuralValueExpr,
}

/// A statically readable value expression for a factory local or JSX provider value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StructuralValueExpr {
    /// Direct call expression (`createRepoStore(...)`, `ns.make(...)`).
    Call(String),
    /// Plain identifier (`store`).
    Ident(String),
    /// Property destructured from a call (`const { store } = makeStore()`).
    DestructuredCall { callee: String, member: String },
    /// Member access (`graph.api`).
    Member { base: String, member: String },
    /// Inline object literal (`const state = { ... }`).
    Object(Vec<StructuralProperty>),
    /// Mutated, conditional, non-const, or unreadable value (sound abstention).
    Opaque,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One string literal and the symbol whose span contains it.
///
/// `enclosing_qualified_name` is empty when the literal sits outside every
/// symbol (a module-level private const has no graph symbol of its own).
/// `line` is 1-based. `value` is the decoded text, never the quoted source.
/// `in_cfg_test` is true when a Rust literal sits inside a `#[cfg(test)]`
/// item or module; `devmap literals` still surfaces it, while contract edge
/// resolution skips it so test-only fixtures do not emit production contract
/// dependencies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedLiteral {
    pub value: String,
    pub start_byte: usize,
    pub line: u32,
    pub enclosing_qualified_name: String,
    pub enclosing_name: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub in_cfg_test: bool,
}

/// A lexical binding at a specific use site. `scope` is absent for an
/// anonymous callable, whose variables cannot borrow its graph owner's types.
///
/// `declared_type` and `initializer` are optional facts the extractor already
/// has at emission time — a typed parameter / `let x: T`, or a simple
/// construction shape (`T::new`, `T{..}`, `new T()`, `factory`). Resolve reads
/// them through the same `LocalBinding` row rather than a parallel table.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LocalBinding {
    pub start_byte: usize,
    pub name: String,
    pub scope: Option<String>,
    /// Type annotation / declared type name when the grammar wrote one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared_type: Option<String>,
    /// Simple initializer shape when known (`T::new`, `T{..}`, `new T()`,
    /// factory call name). Absent when the RHS is not a recognisable shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initializer: Option<String>,
    /// Rust: the deref-transparent wrapper (`Arc`, `Rc`, `Box`) the binding
    /// holds its value through, when its binder says so — a written type
    /// (`rt: &Arc<T>`) or a construction (`Arc::new(..)`, `Arc::clone(&x)`).
    /// `declared_type` is then the operand, and this is what answers the
    /// wrapper's own methods (`deref::RUST_WRAPPER_OWN_METHODS`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    /// Swift: the collection initializer shape (`loadItems`) whose element this
    /// closure binding (`$0` or single explicit parameter) iterates over when
    /// the collection's type is not known in-file (`sw.O1c`).
    /// JS/TS/Svelte: the collection binding (`nodes`, `this.nodes`) whose
    /// declared element type (`JS_ELEMENT_SLOT`) types this `for..of` loop
    /// variable, array/set callback parameter, or indexed variable (`coll[i]` /
    /// `coll.at(i)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_of: Option<String>,
    /// Kotlin: `(callee_shape, param_index)` when this local is a lambda
    /// parameter typed by the callee's function-type parameter (`kg.Z2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lambda_param_of: Option<(String, usize)>,
    /// JS/TS/Svelte/HTML: lightweight DOM type propagated from an unshadowed
    /// `document` query/creation API or DOM property accessor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dom_type: Option<DomType>,
    /// Rust: the slot and the written type of what the standard container this
    /// very binding is declared as holds (`(".<option>", "Store")` for
    /// `o: Option<Store>`, `RUST_ELEMENT_SLOT` for a `Vec<Store>`). The binding
    /// carries it, so a loop variable, a closure parameter or a block's `let`
    /// that shadows a parameter is never read as the parameter's container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holds: Option<(String, String)>,
}

impl Extraction {
    /// Whether `byte` falls inside any Kotlin `lambda_literal` span in this file.
    pub fn in_kotlin_lambda(&self, byte: usize) -> bool {
        self.kotlin_lambda_spans
            .iter()
            .any(|range| range.start_byte <= byte && byte < range.end_byte)
    }
    /// The innermost C++ `namespace` block whose body contains `byte`, if any.
    pub fn cpp_namespace_at(&self, byte: usize) -> Option<&CppNamespaceScope> {
        self.cpp_namespace_scopes
            .iter()
            .filter(|scope| scope.span.start_byte <= byte && byte <= scope.span.end_byte)
            .min_by_key(|scope| scope.span.end_byte - scope.span.start_byte)
    }

    /// The innermost C# `namespace` scope containing `byte`, if any.
    pub fn csharp_namespace_at(&self, byte: usize) -> Option<&CSharpNamespaceScope> {
        self.csharp_namespace_scopes
            .iter()
            .filter(|scope| scope.span.start_byte <= byte && byte <= scope.span.end_byte)
            .min_by_key(|scope| scope.span.end_byte - scope.span.start_byte)
    }

    /// The innermost PHP `namespace` scope containing `byte`, if any.
    pub fn php_namespace_at(&self, byte: usize) -> Option<&PhpNamespaceScope> {
        self.php_namespace_scopes
            .iter()
            .filter(|scope| scope.span.start_byte <= byte && byte <= scope.span.end_byte)
            .min_by_key(|scope| scope.span.end_byte - scope.span.start_byte)
    }

    /// The implicit-`this` expression of the innermost scope-function lambda
    /// containing `byte`, if any.
    pub fn scope_receiver_at(&self, byte: usize) -> Option<&str> {
        self.scope_receivers
            .iter()
            .filter(|scope| scope.body_start <= byte && byte < scope.body_end)
            .min_by_key(|scope| scope.body_end - scope.body_start)
            .map(|scope| scope.receiver.as_str())
    }

    pub fn local_binding_at(&self, start_byte: usize, name: &str) -> Option<&LocalBinding> {
        self.local_bindings
            .binary_search_by(|binding| {
                (binding.start_byte, binding.name.as_str()).cmp(&(start_byte, name))
            })
            .ok()
            .map(|index| &self.local_bindings[index])
    }

    /// Whether this file is a genuine parse **failure** — one the extractor
    /// tried to read declarations out of and could not.
    ///
    /// The canonical answer, because it was previously spelled inline as
    /// `matches!(parse_outcome, ParseOutcome::Failed { .. })` and that is not
    /// the same question. A prose or data format reports `Failed` for want of a
    /// grammar that does not exist and never will; counting those made
    /// `history.parse_failed` read 294 on this repository, all of it Markdown,
    /// JSON, YAML, config and HTML, and buried the 16 files a grammar actually
    /// parsed and flagged errors in.
    ///
    /// Asked of the *engine*, not of the language. `"notebook"` is one of the
    /// non-declarative languages, but a malformed `.ipynb` is a real failure —
    /// its engine records `Unavailable`, meaning a grammar was wanted and did
    /// not get to run, while a `.md` records
    /// [`ExtractionEngine::NotApplicable`]. A language-keyed classifier would
    /// silently swallow the notebook case.
    ///
    /// `Partial` is deliberately not a failure here: it means tree-sitter
    /// parsed the file and reported error ranges, which is a weaker and much
    /// more common claim, tracked separately.
    pub fn is_parse_failure(&self) -> bool {
        matches!(self.parse_outcome, ParseOutcome::Failed { .. })
            && !matches!(self.engine, ExtractionEngine::NotApplicable { .. })
    }

    /// Whether this is a prose or data file that no grammar was ever expected
    /// to read — a file with no declarations to find, as opposed to a file
    /// whose declarations nobody looked for.
    ///
    /// Such a file once reported `Failed` and is excluded from
    /// [`Self::is_parse_failure`] by its `NotApplicable` engine. It now reports
    /// `Skipped`, so the extraction cache admits it, and this is what keeps it
    /// out of the coverage inventory's `not_parsed` entries, which a deliberate
    /// decision not to parse a source file still lands in.
    pub fn is_declarationless_format(&self) -> bool {
        matches!(self.engine, ExtractionEngine::NotApplicable { .. })
            && matches!(
                &self.parse_outcome,
                ParseOutcome::Skipped { reason }
                    if reason.starts_with(DECLARATIONLESS_FORMAT_PREFIX)
            )
    }

    /// Whether this file was refused because it ran out of parse budget, as
    /// opposed to failing for any other reason.
    ///
    /// The one question the budget retry pass asks: only a budget refusal can
    /// be cured by a larger budget, so a grammar fault or a depth refusal must
    /// never be retried or relabelled. Answered by the reason's
    /// [`BUDGET_REFUSAL_PREFIX`], which `treesitter` stamps on every budget
    /// refusal through one function, because `ParseOutcome` is a serialized
    /// shape and a new variant would be a schema change.
    pub fn is_budget_refusal(&self) -> bool {
        self.is_parse_failure()
            && matches!(
                &self.parse_outcome,
                ParseOutcome::Failed { reason } if reason.starts_with(BUDGET_REFUSAL_PREFIX)
            )
    }

    /// Whether a grammar actually read this file.
    ///
    /// The other half of the same line [`Self::is_parse_failure`] draws, and
    /// the one that decides whether a file is *in the population* a coverage
    /// question is asked about at all. Prose and data formats are not: no
    /// grammar read them, none ever will, and they declare nothing that could
    /// be called dead or stranded.
    ///
    /// The canonical owner, because two crates were answering it and one of
    /// them was not asking. `devmap-analyze` charges `ExtractionGap::ImportBlind`
    /// only for files this returns `true` for; `devmap-query`'s
    /// `unwired_candidates` charged everything that survived the parse-failure
    /// branch, which for prose is `false` by design. So the same fact — "this
    /// file's language has no import extractor" — was published as 71 by
    /// `devmap status` and as 355 by the manifest beside it, on this
    /// repository, for the same generation.
    ///
    /// `RegexFallback` and `Unavailable` are excluded: a grammar was *wanted*
    /// there and did not run, which is a failure and is charged as one.
    pub fn grammar_read_this_file(&self) -> bool {
        grammar_read(&self.engine, &self.parse_outcome)
    }

    /// The Metal shader entry points this file declares — `kernel`, `vertex`
    /// and `fragment` functions, plain or stamped by a macro — which a host
    /// looks up by name.
    ///
    /// Read from the file's own `RuntimeEntryPoint` annotations, which the
    /// extractor attaches only to a declaration whose leading qualifier names a
    /// shader stage, so a shader's private helper is never one. Empty for any
    /// file that is not Metal. The one answer both the resolver's entry-name
    /// index and the workspace's cross-repository links read.
    pub fn metal_entry_points(&self) -> impl Iterator<Item = &ExtractedSymbol> {
        let is_metal = crate::languages::detect_extractor_id(std::path::Path::new(&self.file_path))
            == Some(crate::languages::ExtractorId::Metal);
        self.wiring
            .iter()
            .filter(move |annotation| is_metal && annotation.kind == WiringKind::RuntimeEntryPoint)
            .filter_map(|annotation| {
                self.symbols
                    .iter()
                    .find(|symbol| symbol.qualified_name == annotation.target_symbol)
            })
    }

    /// Whether this file can be the subject of a liveness verdict, and if not,
    /// why not. See [`FileLiveness`].
    ///
    /// Three questions in a fixed order, and the order is the rule:
    ///
    /// 1. **Does the path say it is data**, whatever grammar read it? A
    ///    `.terraform.lock.hcl` parses as HCL and declares `provider` blocks;
    ///    asking the engine gets the wrong answer with full confidence.
    /// 2. **Does the language say it is data, or that the unit is a
    ///    directory?** Read from [`crate::languages::LivenessUnit`], not from
    ///    the engine — see that type for why the two are not the same question.
    /// 3. **Does a file-scoped wiring annotation clear it?**
    ///
    /// Only annotations targeting *this file* are consulted.
    /// [`WiringKind::DynamicImport`] records what this file reaches and
    /// [`WiringKind::ConfigEntryPoint`] names a symbol in another file
    /// entirely; reading either as a claim about the annotated file would
    /// exempt every module that lazily imports anything.
    pub fn file_liveness(&self) -> FileLiveness {
        file_liveness_of(&self.file_path, &self.language, &self.wiring)
    }

    /// What the extractor could observe **in this file**, as opposed to in a
    /// language named by a string.
    ///
    /// The canonical owner for every coverage charge. `capabilities_for_language`
    /// answers about a grammar key, and for one engine that key is not the
    /// grammar that ran: a `.ipynb` stores `language: "notebook"` while the
    /// parse ran under the kernel's grammar, so `extraction.imports` and
    /// `extraction.calls` are filled by `notebook.rs` and
    /// `grammar_read_this_file()` reports `true`.
    ///
    /// The registry's own row said so — `("notebook", Capabilities::NONE)` with
    /// the comment "its capabilities are that grammar's, resolved per file
    /// rather than declared here" — and nothing resolved it, because nothing
    /// could: every charge site had only the string. The consequence for every
    /// clean notebook was four wrong answers at once. It was charged both
    /// `CallBlind` and `ImportBlind` with the reason "`notebook` has no call
    /// extractor in this build"; dropped from `files_with_call_extraction`, so
    /// it left the denominator of the blind share while staying in its
    /// numerator; made `file_is_call_blind`, so every symbol in it took the
    /// call-blind ceiling; and counted into `unwired_candidates`'
    /// `excluded_import_blind`.
    ///
    /// Asking the *extraction* is the fix, and it is the fix for the class: any
    /// future engine that re-dispatches to another grammar answers here rather
    /// than at four call sites that would each have to remember.
    pub fn capabilities(&self) -> crate::languages::Capabilities {
        capabilities_of(&self.language, &self.engine)
    }

    /// The language this file's declarations and calls are written in. See
    /// [`code_language_of`].
    pub fn code_language(&self) -> &str {
        code_language_of(&self.language, &self.engine)
    }

    /// Whether a grammar read this file and no call extractor exists for its
    /// language — every symbol in it is uncalled and calls nothing *by
    /// construction*. See [`is_call_blind`].
    pub fn is_call_blind(&self) -> bool {
        is_call_blind(&self.language, &self.engine, &self.parse_outcome)
    }

    /// Method `qualified_name` to declared parameter count, for the Go
    /// interface-satisfaction join.
    pub fn go_method_param_counts(&self) -> BTreeMap<&str, usize> {
        self.go_method_params
            .iter()
            .map(|entry| (entry.qualified_name.as_str(), entry.param_count))
            .collect()
    }

    /// Slim projection of an [`Extraction`] for the persisted analysis cache
    /// (`analysis-extractions.bin.zst`). Retains every field consumed by
    /// `devmap-analyze` and generation-carry verification while stripping heavy
    /// resolver-only side tables (`source_code`, `literals`, `local_bindings`,
    /// language-specific fact blobs, seam sites, etc.).
    pub fn for_analysis_cache(&self) -> Self {
        Self {
            file_path: self.file_path.clone(),
            language: self.language.clone(),
            content_hash: self.content_hash,
            engine: self.engine.clone(),
            parse_outcome: self.parse_outcome.clone(),
            symbols: self.symbols.clone(),
            imports: self.imports.clone(),
            calls: self.calls.clone(),
            exports: self.exports.clone(),
            references: self.references.clone(),
            diagnostics: self.diagnostics.clone(),
            routes: self.routes.clone(),
            wiring: self.wiring.clone(),
            go_package: self.go_package.clone(),
            jvm_package: self.jvm_package.clone(),
            scope_receivers: Vec::new(),
            kotlin_lambda_spans: Vec::new(),
            kotlin_fn_facts: Vec::new(),
            kotlin_call_type_args: Vec::new(),
            cpp_template_fn_facts: Vec::new(),
            cpp_call_type_args: Vec::new(),
            svelte_store_payloads: Vec::new(),
            swift_type_aliases: Vec::new(),
            go_build_constrained: self.go_build_constrained,
            go_interface_methods: self.go_interface_methods.clone(),
            go_method_params: self.go_method_params.clone(),
            go_member_names: None,
            go_facts: None,
            scope_locals: Vec::new(),
            rust_inline_modules: Vec::new(),
            rust_scope_facts: None,
            rust_deref_targets: Vec::new(),
            rust_blanket_impl_params: Vec::new(),
            rust_implicit_calls: Vec::new(),
            rust_try_conversions: Vec::new(),
            local_bindings: Vec::new(),
            source_code: None,
            literals: Vec::new(),
            js_objects: Vec::new(),
            structural_shapes: Vec::new(),
            jvm_decls: Vec::new(),
            package_scopes: Vec::new(),
            local_extents: Vec::new(),
            decl_gaps: Vec::new(),
            recovered_decl_ranges: Vec::new(),
            dynamic_dispatch: Vec::new(),
            tu_private_statics: Vec::new(),
            java_facts: None,
            cpp_usings: Vec::new(),
            cpp_namespace_scopes: Vec::new(),
            cpp_using_extracted: false,
            csharp_usings: Vec::new(),
            csharp_namespace_scopes: Vec::new(),
            csharp_using_extracted: false,
            py_facts: None,
            csharp_project_root: None,
            php_uses: Vec::new(),
            php_namespace_scopes: Vec::new(),
            clone_blocks: self.clone_blocks.clone(),
            process_invocations: Vec::new(),
            go_binary_hints: Vec::new(),
            embedded_assets: Vec::new(),
            http_client_calls: Vec::new(),
        }
    }

    /// Payload stored in `generation_files.extraction_json` and the extract
    /// cache. Re-resolve needs symbols, imports, calls, and name/type
    /// references. It does not need source text, matcher diagnostics, or the
    /// call-kind references that duplicate `calls`.
    ///
    /// The resolver must read nothing this drops: a build over stored rows and
    /// one over fresh extractions give the same graph.
    pub fn for_durable_store(&self) -> Self {
        let mut durable = self.clone();
        durable.source_code = None;
        durable.diagnostics.clear();
        // A pattern-recovered file records a call-shaped site as a Call
        // reference and leaves `calls` empty, so the fabrication rule holds.
        // That reference is the only copy. Dropping it here would make a
        // cached re-resolve forget the ledger row. A language that does
        // extract calls, and a parsed call-blind file whose sites already
        // live in `calls`, still drop the duplicate.
        let call_site_is_the_reference = self.calls.is_empty()
            && matches!(self.engine, ExtractionEngine::RegexFallback { .. })
            && (!self
                .capabilities()
                .contains(crate::languages::Capability::Calls)
                || matches!(self.parse_outcome, ParseOutcome::Fallback { .. }));
        // C# and PHP read a constructed type by the namespace the call is written
        // in, and a method or function by other rules. `calls` holds `new T()`
        // and `T()` alike, so in these two the Constructor reference is the only
        // record of which one was written.
        let constructor_is_the_record = matches!(self.language.as_str(), "csharp" | "php");
        durable.references.retain(|reference| {
            // A call-kind reference duplicates an entry in `calls` and carries
            // no extra information — *unless* it records a receiver binding.
            // `worker = Worker()` is a Constructor reference whose
            // `assigned_to` is the only record that `worker` is a `Worker`;
            // `calls` has no field for it. Dropping those bindings made a
            // reloaded extraction resolve differently from a freshly extracted
            // one: receiver resolution lost its type and fell back to
            // speculative fan-out, so an incremental build emitted *more*
            // `Calls` edges than a cold build of the same tree and never
            // converged (SC16).
            reference.assigned_to.is_some()
                || (call_site_is_the_reference && reference.kind == ReferenceKind::Call)
                || (constructor_is_the_record && reference.kind == ReferenceKind::Constructor)
                || !matches!(
                    reference.kind,
                    ReferenceKind::Call | ReferenceKind::Constructor | ReferenceKind::JsxTag
                )
        });
        // Every durable copy — the extraction cache and the generation's
        // payload — passes through here, so a secret file's values are
        // withheld at rest even when this extraction came from a cache row
        // older than the rule.
        crate::secret::withhold_secret_values(&mut durable, None);
        durable
    }

    /// Project this extraction down to the compact subset of fields read by
    /// `devmap-analyze` liveness, dead-cluster, and unwired-file passes,
    /// releasing all heavy resolver/call/literal/AST-signature/language-fact
    /// allocations immediately.
    pub fn into_liveness_projection(self) -> Self {
        let is_go = self.language == "go";
        let is_rust = self.language == "rust";
        let is_c_family = matches!(self.language.as_str(), "c" | "cpp" | "objc" | "cuda");
        let symbols = self
            .symbols
            .into_iter()
            .map(|mut sym| {
                sym.docstring = None;
                sym.declaration_hash = None;
                sym.return_type = None;
                sym.php_namespace = None;
                sym
            })
            .collect();
        let imports = self
            .imports
            .into_iter()
            .map(|mut imp| {
                if !(is_rust
                    && (imp.raw_import.starts_with("#[cfg(test)] ")
                        || imp.raw_import.contains("mod ")))
                {
                    imp.raw_import = String::new();
                }
                imp.path_load = None;
                imp
            })
            .collect();
        let exports = if is_c_family || is_rust {
            self.exports
        } else {
            Vec::new()
        };
        let mut references = self.references;
        references.retain(|r| r.is_read_by_liveness(is_go));
        references.shrink_to_fit();

        Self {
            file_path: self.file_path,
            language: self.language,
            content_hash: self.content_hash,
            engine: self.engine,
            parse_outcome: self.parse_outcome,
            symbols,
            imports,
            calls: Vec::new(),
            exports,
            references,
            diagnostics: Vec::new(),
            routes: Vec::new(),
            wiring: self.wiring,
            go_package: self.go_package,
            jvm_package: self.jvm_package,
            scope_receivers: Vec::new(),
            kotlin_lambda_spans: Vec::new(),
            kotlin_fn_facts: Vec::new(),
            kotlin_call_type_args: Vec::new(),
            cpp_template_fn_facts: Vec::new(),
            cpp_call_type_args: Vec::new(),
            svelte_store_payloads: Vec::new(),
            swift_type_aliases: Vec::new(),
            go_build_constrained: self.go_build_constrained,
            go_interface_methods: self.go_interface_methods,
            go_method_params: self.go_method_params,
            go_member_names: None,
            go_facts: None,
            scope_locals: Vec::new(),
            rust_inline_modules: Vec::new(),
            rust_scope_facts: None,
            rust_deref_targets: Vec::new(),
            rust_blanket_impl_params: Vec::new(),
            rust_implicit_calls: Vec::new(),
            rust_try_conversions: Vec::new(),
            local_bindings: Vec::new(),
            source_code: None,
            literals: Vec::new(),
            js_objects: Vec::new(),
            structural_shapes: Vec::new(),
            jvm_decls: Vec::new(),
            package_scopes: Vec::new(),
            local_extents: Vec::new(),
            decl_gaps: Vec::new(),
            recovered_decl_ranges: Vec::new(),
            dynamic_dispatch: Vec::new(),
            tu_private_statics: Vec::new(),
            java_facts: None,
            cpp_usings: Vec::new(),
            cpp_namespace_scopes: Vec::new(),
            cpp_using_extracted: false,
            csharp_usings: Vec::new(),
            csharp_namespace_scopes: Vec::new(),
            csharp_using_extracted: false,
            py_facts: None,
            csharp_project_root: None,
            php_uses: Vec::new(),
            php_namespace_scopes: Vec::new(),
            clone_blocks: Vec::new(),
            process_invocations: Vec::new(),
            go_binary_hints: Vec::new(),
            embedded_assets: Vec::new(),
            http_client_calls: Vec::new(),
        }
    }

    /// Strip heavy payload fields not read by `Resolver::index_extractions`
    /// (`source_code`, `literals`, `diagnostics`, `routes`, `clone_blocks`,
    /// seam-only fields, and symbol docstrings/declaration hashes) after the
    /// full `Extraction` has been staged to SQLite and ingested into
    /// `SeamIndexState`. Body signatures stay: they are stored inline, so
    /// clearing them frees nothing, and the store reads symbol sizes from them.
    ///
    /// The string `"__all__"` is kept: in a Python file it says that code may
    /// read or set the export list by name, which the index has to know.
    ///
    /// In the languages whose index passes read a use site only as the
    /// initializer of a binding, the other use sites go too: they are most of
    /// what a file holds, and a cold build keeps every file's projection until
    /// the resolver has indexed the last one.
    pub fn into_index_projection(mut self) -> Self {
        if matches!(
            self.language.as_str(),
            "rust" | "go" | "javascript" | "typescript" | "tsx"
        ) {
            self.shed_unindexed_use_sites();
        }
        self.source_code = None;
        if self.language == "python" {
            self.literals.retain(|literal| literal.value == "__all__");
            self.literals.shrink_to_fit();
        } else {
            self.literals = Vec::new();
        }
        self.diagnostics = Vec::new();
        self.routes = Vec::new();
        self.clone_blocks = Vec::new();
        self.process_invocations = Vec::new();
        self.go_binary_hints = Vec::new();
        self.embedded_assets = Vec::new();
        self.http_client_calls = Vec::new();
        for sym in &mut self.symbols {
            sym.docstring = None;
            sym.declaration_hash = None;
        }
        self
    }

    /// Keep the use sites `Resolver::index_extractions` and
    /// [`Self::into_liveness_projection`] read: heritage, anything bound to a
    /// name, anything outside every symbol (a module-scope value's members),
    /// what a Go file's liveness reads, and the calls
    /// [`ExtractedReference::initializer_shape`] searches for a bound call's
    /// receiver.
    ///
    /// `index_projection_parity.rs` in `devmap-resolve` compares the index
    /// built from what this keeps with the one built from everything. An index
    /// pass that reads another use site has to add it here.
    fn shed_unindexed_use_sites(&mut self) {
        let is_go = self.language == "go";
        self.references.retain(|r| {
            r.is_read_by_liveness(is_go) || r.assigned_to.is_some() || r.enclosing_symbol.is_none()
        });
        let bound_calls: std::collections::HashSet<&str> = self
            .references
            .iter()
            .filter(|r| {
                r.kind == ReferenceKind::Call
                    && r.assigned_to.is_some()
                    && r.receiver_expr.is_none()
            })
            .map(|r| r.name.as_str())
            .collect();
        self.calls
            .retain(|call| bound_calls.contains(call.callee_name.as_str()));
        self.references.shrink_to_fit();
        self.calls.shrink_to_fit();
        self.rust_implicit_calls = Vec::new();
        self.rust_try_conversions = Vec::new();
        if self.language != "rust" {
            self.local_bindings = Vec::new();
        }
    }
}

/// The body of [`Extraction::file_liveness`], lifted out so a stored file
/// row gets the same answer without deserializing the full [`Extraction`].
pub fn file_liveness_of(
    file_path: &str,
    language: &str,
    wiring: &[WiringAnnotation],
) -> FileLiveness {
    if let Some(reason) = crate::languages::non_code_path_reason(file_path) {
        return FileLiveness::NotCode { reason };
    }
    match crate::languages::liveness_unit_for_language(language) {
        crate::languages::LivenessUnit::Data => {
            return FileLiveness::NotCode {
                // `expect` over a fallback string: `Data` is the one unit
                // that has a reason, and a silent default here would put a
                // blank cell in the published histogram.
                reason: crate::languages::LivenessUnit::Data
                    .not_code_reason()
                    .expect("the data unit declares a reason"),
            };
        }
        crate::languages::LivenessUnit::Directory => {
            return FileLiveness::Exempt {
                kind: WiringKind::DirectoryUnit,
                reason: format!(
                    "`{}` is the unit of use for {}, and no statement names one file in it",
                    file_path
                        .replace('\\', "/")
                        .rsplit_once('/')
                        .map(|(directory, _)| directory.to_string())
                        .unwrap_or_else(|| ".".to_string()),
                    language
                ),
            };
        }
        crate::languages::LivenessUnit::Module => {}
    }
    // By declared precedence, not by the order the rules happened to push.
    // See [`FILE_SCOPED_EXEMPT_KINDS`].
    for kind in FILE_SCOPED_EXEMPT_KINDS {
        if let Some(annotation) = wiring
            .iter()
            .find(|a| a.kind == *kind && a.target_symbol == file_path)
        {
            return FileLiveness::Exempt {
                kind: annotation.kind,
                reason: annotation.details.clone(),
            };
        }
    }
    FileLiveness::Candidate
}

/// What the extractor can observe in a file read by `engine` under
/// `language`. The body of [`Extraction::capabilities`], lifted out so a
/// *stored* file row — which keeps `language` and `engine` but not the
/// extraction — gets the same answer, notebook kernels included.
pub fn capabilities_of(
    language: &str,
    engine: &ExtractionEngine,
) -> crate::languages::Capabilities {
    crate::languages::capabilities_for_language(code_language_of(language, engine))
}

/// The language the code in a file read by `engine` under `language` is
/// written in: the kernel's for a notebook, `language` for everything else.
///
/// `language` names the container, and for an `.ipynb` the container is not
/// the code. The capability question was the first to learn that (R10); the
/// coverage join kept asking the container. It keyed its per-language hole and
/// coverage counts by `language`, so a Python-kernel notebook that failed to
/// parse was charged to `"notebook"`, and `language_can_reference("notebook",
/// "python")` is false — a notebook has no family and no call extractor of its
/// own. The hole it left could hide a caller of any Python symbol it called and
/// capped none of them. One owner for "which language is this code", so the
/// next site that needs the answer cannot read the container by mistake.
pub fn code_language_of<'a>(language: &'a str, engine: &'a ExtractionEngine) -> &'a str {
    match engine {
        ExtractionEngine::Notebook { kernel_language } => kernel_language,
        // A `.h` header keeps `language == "c"` so store/cache identity stays
        // aligned with `detect_language(path)`, while `engine` records `"cpp"`
        // when the conditional C→C++ re-parse won. Scoped strictly to `"c"` +
        // `"cpp"` so Metal (`"metal"`/`"cpp"`) and ArkTS (`"arkts"`/`"typescript"`)
        // keep their own `code_language`.
        ExtractionEngine::TreeSitter { grammar, .. } if language == "c" && grammar == "cpp" => {
            "cpp"
        }
        _ => language,
    }
}

/// The body of [`Extraction::grammar_read_this_file`], for the same reason as
/// [`capabilities_of`].
pub fn grammar_read(engine: &ExtractionEngine, parse_outcome: &ParseOutcome) -> bool {
    matches!(
        engine,
        ExtractionEngine::TreeSitter { .. } | ExtractionEngine::Notebook { .. }
    ) && matches!(
        parse_outcome,
        ParseOutcome::Clean | ParseOutcome::Partial { .. }
    )
}

/// Whether a grammar read this file cleanly in a language this build has no
/// call extractor for.
///
/// The one predicate `dead` prices a symbol's ceiling with and `impact` /
/// `trace` refuse an empty answer with (P2.7a). Two copies is how the two
/// came to disagree: `dead` charged a `.tf` symbol as call-blind while
/// `impact` on the same symbol answered `total: 0, Available` with no
/// qualification — a check that never ran, published as one that found
/// nothing.
///
/// Files a grammar did not read are not call-blind: they are charged as
/// parse failures or pattern recoveries instead, and charging them twice
/// would double-count one hole.
pub fn is_call_blind(
    language: &str,
    engine: &ExtractionEngine,
    parse_outcome: &ParseOutcome,
) -> bool {
    grammar_read(engine, parse_outcome)
        && !capabilities_of(language, engine).contains(crate::languages::Capability::Calls)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stored wording of an over-limit verdict yields its numbers back.
    ///
    /// `status` reports `bytes` and `limit` from a row that holds only the
    /// `Display` text, so a change to that text that the parser missed would
    /// turn every listed size into "not stated" without failing anything else.
    #[test]
    fn the_oversized_wording_round_trips() {
        let reason = DiscoverySkipReason::Oversized {
            bytes: 1_708_958,
            limit: 1_048_576,
        };
        assert_eq!(
            DiscoverySkipReason::parse_over_limit(&reason.to_string()),
            Some((1_708_958, 1_048_576))
        );
        assert_eq!(reason.over_limit(), Some((1_708_958, 1_048_576)));
        assert_eq!(
            DiscoverySkipReason::parse_over_limit(
                &DiscoverySkipReason::Unreadable {
                    reason: "1 bytes exceeds the 2 byte source ceiling".into()
                }
                .to_string()
            ),
            None,
            "only the verdict's own wording parses, not a reason that quotes it"
        );
        assert_eq!(DiscoverySkipReason::NonSource.over_limit(), None);
    }

    /// Confidence survives the SQLite round-trip exactly.
    ///
    /// This discrete milliconfidence space exists precisely because SQLite REAL
    /// cannot round-trip `f32` 0.9: persisting the raw float and reading it
    /// back yields a value that compares unequal to the constant it came from,
    /// so a `confidence >= 0.9` filter silently drops rows it should keep.
    /// `model.rs` had no tests at all, so nothing checked the conversion the
    /// whole scheme rests on.
    #[test]
    fn every_confidence_constant_round_trips_through_persistence() {
        for confidence in [
            Confidence::DETERMINISTIC,
            Confidence::HIGH,
            Confidence::MEDIUM,
            Confidence::LOW,
            Confidence::SPECULATIVE,
        ] {
            let persisted = confidence.persist_real();
            let recovered = (persisted * 1000.0).round() as i64;
            assert_eq!(
                recovered,
                confidence.to_millis(),
                "{confidence:?} must survive persist -> ROUND(value * 1000)"
            );
        }

        // The specific value that motivated the scheme.
        assert_eq!(Confidence::HIGH.to_millis(), 900);
        assert_eq!(Confidence::SPECULATIVE.to_millis(), 200);
        // And the tiers must stay ordered after conversion, or threshold
        // filters reorder silently.
        assert!(Confidence::DETERMINISTIC.to_millis() > Confidence::HIGH.to_millis());
        assert!(Confidence::HIGH.to_millis() > Confidence::MEDIUM.to_millis());
        assert!(Confidence::MEDIUM.to_millis() > Confidence::LOW.to_millis());
        assert!(Confidence::LOW.to_millis() > Confidence::SPECULATIVE.to_millis());
    }

    /// Non-finite and out-of-range confidences fail closed at zero or the cap.
    ///
    /// A NaN reaching the store as a confidence makes every comparison against
    /// it false, so the row is neither above nor below any threshold and
    /// disappears from every filtered query without an error.
    #[test]
    fn non_finite_and_out_of_range_confidences_are_clamped() {
        assert_eq!(confidence_millis(f32::NAN), 0, "NaN must fail closed at 0");
        assert_eq!(confidence_millis(f32::INFINITY), 0);
        assert_eq!(confidence_millis(f32::NEG_INFINITY), 0);

        assert_eq!(confidence_millis(2.0), 1000, "above 1.0 clamps to the cap");
        assert_eq!(confidence_millis(-1.0), 0, "below 0 clamps to zero");
        assert_eq!(confidence_millis(0.0), 0);
        assert_eq!(confidence_millis(1.0), 1000);
    }

    #[test]
    fn pre_m2_extraction_json_defaults_cpp_using_extracted_to_false() {
        let json = r#"{
            "file_path": "old.cpp",
            "language": "cpp",
            "content_hash": 123,
            "engine": {"TreeSitter": {"grammar": "cpp", "grammar_version": 14}},
            "parse_outcome": "Clean",
            "symbols": [],
            "imports": [],
            "calls": [],
            "exports": [],
            "references": [],
            "diagnostics": []
        }"#;
        let ext: Extraction = serde_json::from_str(json).expect("pre-M2 json must deserialize");
        assert!(!ext.cpp_using_extracted);
        assert!(ext.cpp_usings.is_empty());
        assert!(ext.cpp_namespace_scopes.is_empty());
    }
}

#[cfg(test)]
mod gate_and_binding_tests {
    use super::*;

    /// The size-gate constants are their declared magnitudes.
    ///
    /// The existing gate test in `devmap-cli` reads `DB_SIZE_GATE_FLOOR` and
    /// asserts only relations against itself, so `60 * 1024 * 1024` mutated to
    /// `60 + 1024 + 1024` (2 KiB) still passed every relation while making the
    /// gate fire on any non-empty repository. A budget constant needs one
    /// absolute assertion somewhere, or every check of it is self-referential.
    #[test]
    fn size_gate_constants_are_their_declared_magnitudes() {
        assert_eq!(DB_SIZE_GATE_PER_FILE, 163_840, "160 KiB per file");
        assert_eq!(
            DB_SIZE_GATE_STEADY_PER_FILE, 172_032,
            "168 KiB per file at the plateau"
        );
        // SC27: the steady-state budget is its own measured figure (the
        // plateau after the retention ceiling), and is what a running
        // repository is measured against.
        assert_eq!(DB_SIZE_GATE_RETAINED_GENERATIONS, 2, "2 generations kept");
        assert_eq!(
            db_size_gate_steady_bytes(10_000),
            1_720_320_000,
            "steady-state budget is the plateau figure, not a doubling"
        );
        assert_eq!(DB_SIZE_GATE_FLOOR, 62_914_560, "60 MiB floor");
        // The floor covers repositories up to 384 files at 160 KiB/file; past
        // that the per-file budget takes over (was 548 files at 112 KiB).
        assert_eq!(
            db_size_gate_bytes(100),
            DB_SIZE_GATE_FLOOR,
            "floor dominates small repos"
        );
        assert_eq!(
            db_size_gate_bytes(384),
            DB_SIZE_GATE_FLOOR,
            "the crossover stays on the floor"
        );
        assert_eq!(
            db_size_gate_bytes(385),
            63_078_400,
            "one file past the crossover scales"
        );
        assert_eq!(
            db_size_gate_bytes(10_000),
            1_638_400_000,
            "per-file dominates large repos"
        );
    }

    /// The gates are derived from the measured compressed store, and are tight
    /// enough that a store of the text era still fails them. The v29 and text
    /// figures are the 2026-10-29 measurements on the 1,896-file snapshot; the
    /// current cold figure is the 2026-12-17 measurement on the 3,234-file
    /// repository (see the doc on `DB_SIZE_GATE_PER_FILE`).
    #[test]
    fn size_gates_pass_the_compressed_store_and_fail_the_text_one() {
        const V29_FILES: u64 = 1_896;
        const V29_COLD: u64 = 166_772_736;
        const V29_STEADY: u64 = 175_292_416;
        const TEXT_COLD: u64 = 348_782_592;
        const TEXT_STEADY: u64 = 357_318_656;
        const CURRENT_FILES: u64 = 3_234;
        const CURRENT_COLD: u64 = 437_583_872;
        assert!(V29_COLD < db_size_gate_bytes(V29_FILES));
        assert!(V29_STEADY < db_size_gate_steady_bytes(V29_FILES));
        assert!(CURRENT_COLD < db_size_gate_bytes(CURRENT_FILES));
        assert!(
            TEXT_COLD >= db_size_gate_bytes(V29_FILES),
            "a store whose documents are JSON text again must fail the cold gate"
        );
        assert!(
            TEXT_STEADY >= db_size_gate_steady_bytes(V29_FILES),
            "and the steady-state gate: the old doubling let it through"
        );
        // Headroom stated, not implied: neither gate sits more than 1.4x above
        // what it was derived from.
        assert!(db_size_gate_bytes(CURRENT_FILES) * 10 <= CURRENT_COLD * 14);
        assert!(db_size_gate_steady_bytes(CURRENT_FILES) * 10 <= CURRENT_COLD * 14);
    }

    /// `binding_pairs` reverses each `(imported, local)` into `(local, imported)`
    /// and drops nothing.
    ///
    /// The whole body was replaceable with `vec![]` and with a single blank
    /// pair. Empty means the resolver builds no import bindings at all, so every
    /// cross-module reference falls to the unresolved ladder — which does not
    /// error, it just quietly downgrades confidence and inflates dead-symbol
    /// counts. The blank pair is worse: a binding keyed on the empty string.
    #[test]
    fn binding_pairs_reverse_each_binding_and_drop_none() {
        let blank = || ExtractedImport {
            raw_import: String::new(),
            module_specifier: "mod".into(),
            imported_names: Vec::new(),
            local_names: Vec::new(),
            alias: None,
            span: Span {
                start_byte: 0,
                end_byte: 0,
            },
            path_load: None,
        };

        let import = ExtractedImport {
            imported_names: vec!["first".into(), "second".into()],
            local_names: vec!["renamed".into(), "second".into()],
            ..blank()
        };
        assert_eq!(
            import.binding_pairs(),
            vec![
                ("renamed".to_string(), "first".to_string()),
                ("second".to_string(), "second".to_string()),
            ],
            "each pair is (local, imported), in order"
        );

        // No local names: each imported name binds to itself.
        let bare = ExtractedImport {
            imported_names: vec!["only".into()],
            ..blank()
        };
        let pairs = bare.binding_pairs();
        assert_eq!(
            pairs.len(),
            1,
            "an unaliased import still yields a binding: {pairs:?}"
        );
        assert!(
            pairs
                .iter()
                .all(|(local, imported)| !local.is_empty() && !imported.is_empty()),
            "no binding may be keyed on an empty name: {pairs:?}"
        );

        // Misaligned vectors fall back to identity bindings rather than
        // zipping. `!is_empty() && len == len` was mutable to `||`, and `zip`
        // silently truncates to the shorter side: with two imported names and
        // one local, the second import would vanish and the first would be
        // bound to the wrong local.
        let misaligned = ExtractedImport {
            imported_names: vec!["first".into(), "second".into()],
            local_names: vec!["only".into()],
            ..blank()
        };
        assert_eq!(
            misaligned.binding_pairs(),
            vec![
                ("first".to_string(), "first".to_string()),
                ("second".to_string(), "second".to_string()),
            ],
            "misaligned locals must not truncate the imported names"
        );

        // Nothing imported yields nothing bound.
        assert!(blank().binding_pairs().is_empty());
    }
}

#[cfg(test)]
mod go_interface_exemption_tests {
    use super::*;

    fn method(name: &str, qualified: &str) -> ExtractedSymbol {
        ExtractedSymbol {
            name: name.into(),
            qualified_name: qualified.into(),
            kind: SymbolKind::Method,
            span: Span {
                start_byte: 0,
                end_byte: 0,
            },
            is_exported: true,
            docstring: None,
            signature: None,
            parent_symbol: None,
            body_signature: None,
            declaration_hash: None,
            return_type: None,
            php_namespace: None,
            is_test_scoped: false,
        }
    }

    /// A real extraction to mutate, so the fixture cannot drift from the
    /// struct the pipeline actually produces.
    // Needs a real extraction, so it needs a grammar. Without `parse` the
    // crate has no `extract_file` at all, and an ungated test made the whole
    // lib-test target fail to compile — which is why the configuration
    // GitPulse actually embeds had never had its tests run.
    #[cfg(feature = "parse")]
    fn base_extraction() -> Extraction {
        crate::extract_file("fixture.go", "package main\n")
    }

    fn spec(interface: &str, method_name: &str, params: usize) -> GoInterfaceMethod {
        GoInterfaceMethod {
            interface_name: interface.into(),
            method: method_name.into(),
            param_count: params,
        }
    }

    /// The exemption reason names the interface it came from.
    ///
    /// This string is what a caller reads to decide whether a
    /// not-obviously-called method is safe to delete. Blanked or replaced with
    /// a constant, every Go interface exemption reports the same unattributable
    /// reason and the claim becomes unauditable — the reader cannot check which
    /// interface supposedly reaches the method.
    #[test]
    fn the_exemption_reason_names_its_interface() {
        let reason = go_interface_exemption_reason("io.Reader");
        assert!(
            reason.contains("io.Reader"),
            "the reason must name the interface: {reason}"
        );
        assert_ne!(
            reason,
            go_interface_exemption_reason("io.Writer"),
            "two interfaces must not produce the same reason"
        );
        assert!(!reason.is_empty());
    }

    /// Satisfaction matches on method name *and* parameter count, over methods
    /// only.
    ///
    /// The whole body was replaceable with `vec![]` — no method is ever
    /// exempted, which only inflates dead-symbol counts and so looks like a
    /// tuning problem rather than a bug. Inverting the `kind == Method` filter
    /// is the dangerous direction: plain functions get exempted on a name
    /// collision with an interface method, and a genuinely dead function is
    /// reported as live-through-an-interface.
    #[test]
    fn satisfaction_matches_on_name_arity_and_method_kind() {
        let mut symbols = vec![
            method("Read", "Buffer.Read"),
            method("Read", "Other.Read"),
            method("Close", "Buffer.Close"),
        ];
        // A plain function sharing an interface method's name and arity.
        let mut decoy = method("Read", "helperRead");
        decoy.kind = SymbolKind::Function;
        symbols.push(decoy);

        let param_counts: BTreeMap<&str, usize> = [
            ("Buffer.Read", 1),
            ("Other.Read", 2),
            ("Buffer.Close", 0),
            ("helperRead", 1),
        ]
        .into_iter()
        .collect();

        let specs = vec![spec("io.Reader", "Read", 1)];
        let matches = go_interface_method_matches(&symbols, &param_counts, &specs);

        assert_eq!(
            matches.len(),
            1,
            "exactly one method satisfies: {matches:?}"
        );
        assert_eq!(matches[0].0.qualified_name, "Buffer.Read");
        assert_eq!(matches[0].1, "io.Reader");

        // Arity is part of the shape: Other.Read takes 2 params, so it does not
        // satisfy a 1-param interface method.
        assert!(
            !matches
                .iter()
                .any(|(s, _)| s.qualified_name == "Other.Read"),
            "a same-named method with different arity must not satisfy"
        );
        // Kind is part of the shape: a function is never an interface method.
        assert!(
            !matches
                .iter()
                .any(|(s, _)| s.qualified_name == "helperRead"),
            "a plain function must never be exempted as an interface method"
        );

        // No specs means no exemptions — not "exempt everything".
        assert!(go_interface_method_matches(&symbols, &param_counts, &[]).is_empty());
    }

    /// The param-count map is keyed by qualified name and carries real counts.
    ///
    /// It was replaceable with an empty map (no method ever matches its arity,
    /// so no exemption is ever granted) and with single-entry maps keyed on
    /// `""` or `"xyzzy"`. The join above looks up `symbol.qualified_name`, so a
    /// wrong key silently drops every method out of the arity check.
    #[test]
    #[cfg(feature = "parse")]
    fn param_counts_are_keyed_by_qualified_name() {
        let mut extraction = base_extraction();
        extraction.go_method_params = vec![
            GoMethodParams {
                qualified_name: "Buffer.Read".into(),
                param_count: 1,
            },
            GoMethodParams {
                qualified_name: "Buffer.Close".into(),
                param_count: 0,
            },
        ];

        let counts = extraction.go_method_param_counts();
        assert_eq!(counts.len(), 2, "every entry is carried: {counts:?}");
        assert_eq!(counts.get("Buffer.Read"), Some(&1));
        assert_eq!(
            counts.get("Buffer.Close"),
            Some(&0),
            "a zero-parameter method is a real entry, not an absent one"
        );
        assert_eq!(counts.get("xyzzy"), None);
        assert_eq!(counts.get(""), None, "the map is not keyed on a blank name");
    }

    /// `for_durable_store` drops exactly the call-kind references and keeps the
    /// rest.
    ///
    /// Deleting the negation in the `retain` inverts it: every non-call
    /// reference is dropped and the calls are kept — the opposite of the
    /// deduplication it exists for. Both shapes still round-trip through the
    /// store, so nothing errors; the graph just loses every type annotation and
    /// name use while double-counting calls.
    #[test]
    #[cfg(feature = "parse")]
    fn durable_store_drops_call_kind_references_only() {
        let reference = |kind: ReferenceKind, name: &str| ExtractedReference {
            name: name.into(),
            kind,
            span: Span {
                start_byte: 0,
                end_byte: 0,
            },
            enclosing_symbol: None,
            assigned_to: None,
            receiver_expr: None,
            access_mode: None,
        };

        let mut extraction = base_extraction();
        extraction.source_code = Some("package main".into());
        extraction.diagnostics = vec!["a matcher diagnostic".into()];
        extraction.references = vec![
            reference(ReferenceKind::Call, "dropped_call"),
            reference(ReferenceKind::Constructor, "dropped_ctor"),
            reference(ReferenceKind::JsxTag, "dropped_jsx"),
            reference(ReferenceKind::Type, "kept_type"),
            reference(ReferenceKind::Name, "kept_name"),
        ];

        let durable = extraction.for_durable_store();
        let kept: Vec<&str> = durable.references.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            kept,
            ["kept_type", "kept_name"],
            "only call-kind references are dropped"
        );
        assert!(durable.source_code.is_none(), "source text is not durable");
        assert!(
            durable.diagnostics.is_empty(),
            "diagnostics are not durable"
        );
    }

    /// A call-kind reference that carries a receiver binding survives persist.
    ///
    /// Regression for SC16. `assigned_to` is the only record that `worker` is a
    /// `Worker` — `calls` has no field for it. Stripping those references made a
    /// reloaded extraction resolve differently from a freshly extracted one:
    /// the binding was lost, receiver resolution fell back to speculative
    /// fan-out, and an incremental build emitted *more* `Calls` edges than a
    /// cold build of the same tree — permanently, since no later rebuild
    /// recomputed it. Measured on a 1,610-file tree: 172,161 edges against a
    /// cold 172,046, stable across further rebuilds.
    #[test]
    #[cfg(feature = "parse")]
    fn a_receiver_binding_survives_durable_persist() {
        let extraction = crate::extract_file(
            "app.py",
            "def run():\n    worker = Worker()\n    worker.go()\n",
        );
        assert!(
            extraction
                .references
                .iter()
                .any(|reference| reference.assigned_to.is_some()),
            "fixture precondition: the constructor must carry a receiver binding"
        );

        let durable = extraction.for_durable_store();
        let bound: Vec<(&str, Option<&str>)> = durable
            .references
            .iter()
            .filter(|reference| reference.assigned_to.is_some())
            .map(|reference| (reference.name.as_str(), reference.assigned_to.as_deref()))
            .collect();
        assert_eq!(
            bound,
            [("Worker", Some("worker"))],
            "a receiver binding is not redundant with `calls` and must survive persist"
        );

        // The redundant ones are still dropped, so this cannot quietly become
        // "keep everything" and give back the payload size SC8 saved.
        assert!(
            !durable.references.iter().any(|reference| {
                reference.assigned_to.is_none()
                    && matches!(
                        reference.kind,
                        ReferenceKind::Call | ReferenceKind::Constructor | ReferenceKind::JsxTag
                    )
            }),
            "call-kind references without a binding are still dropped"
        );
    }

    #[test]
    #[cfg(feature = "parse")]
    fn into_liveness_projection_drops_heavy_payloads_and_preserves_liveness_fields() {
        let mut extraction = base_extraction();
        extraction.symbols.clear();
        extraction.references.clear();
        extraction.source_code = Some("package main\nfunc alpha() {}\n".to_string());
        extraction.diagnostics.push("diag".to_string());
        extraction.calls.push(ExtractedCall {
            caller_symbol: Some("main.go::alpha".to_string()),
            callee_name: "beta".to_string(),
            receiver_expr: None,
            receiver_chain: None,
            receiver_kind: None,
            receiver_dom_type: None,
            span: Span {
                start_byte: 0,
                end_byte: 4,
            },
        });
        extraction.symbols.push(ExtractedSymbol {
            name: "alpha".to_string(),
            qualified_name: "main.go::alpha".to_string(),
            kind: SymbolKind::Function,
            span: Span {
                start_byte: 0,
                end_byte: 10,
            },
            is_exported: true,
            docstring: Some("doc".to_string()),
            signature: Some("func alpha()".to_string()),
            parent_symbol: None,
            body_signature: Some(BodySignature {
                exact: 1,
                structural: 2,
                nodes: 10,
                sketch: None,
            }),
            declaration_hash: Some(42),
            return_type: Some("int".to_string()),
            php_namespace: None,
            is_test_scoped: false,
        });
        extraction.references.push(ExtractedReference {
            name: "Base".to_string(),
            kind: ReferenceKind::Heritage,
            span: Span {
                start_byte: 0,
                end_byte: 4,
            },
            enclosing_symbol: Some("main.go::Sub".to_string()),
            assigned_to: None,
            receiver_expr: None,
            access_mode: None,
        });
        extraction.references.push(ExtractedReference {
            name: "CallSite".to_string(),
            kind: ReferenceKind::Call,
            span: Span {
                start_byte: 5,
                end_byte: 10,
            },
            enclosing_symbol: Some("main.go::alpha".to_string()),
            assigned_to: None,
            receiver_expr: None,
            access_mode: None,
        });

        let projected = extraction.into_liveness_projection();
        assert!(projected.calls.is_empty());
        assert!(projected.diagnostics.is_empty());
        assert!(projected.source_code.is_none());
        assert!(projected.literals.is_empty());
        assert!(projected.clone_blocks.is_empty());
        assert_eq!(projected.symbols.len(), 1);
        assert_eq!(projected.symbols[0].qualified_name, "main.go::alpha");
        assert!(projected.symbols[0].docstring.is_none());
        // The store reads symbol sizes from the projection.
        assert!(projected.symbols[0].body_signature.is_some());
        assert!(projected.symbols[0].declaration_hash.is_none());
        assert!(projected.symbols[0].signature.is_some());
        assert_eq!(projected.references.len(), 1);
        assert_eq!(projected.references[0].kind, ReferenceKind::Heritage);
    }
}
