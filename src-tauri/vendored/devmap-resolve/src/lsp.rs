//! Opt-in language-server edges for `devmap build --lsp`.
//!
//! The syntax resolver remains the owner of every deterministic and
//! unique-global claim. This pass may only *add* [`Resolution::LanguageServer`]
//! or [`Resolution::LanguageServerDispatch`] edges for sites that are still in
//! the unresolved ledger, and only when a server on `PATH`, installed outside
//! the repository, actually names a target inside it. A missing, hung, oversized, or disagreeing
//! answer never falls through to a bare-name [`Resolution::UniqueGlobal`].

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use devmap_extract::model::{EdgeKind, ExtractedSymbol, Extraction, SymbolKind};
use devmap_extract::subprocess::{self, Session};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::model::{
    Resolution, ResolutionResult, ResolvedEdge, UnresolvedClass, UnresolvedKind,
    UnresolvedReference,
};

/// Hard ceiling on how many unresolved *files* this pass will open against a
/// language server in one build. Past this, remaining files are reported as
/// did-not-run rather than silently skipped into a "zero edges" answer.
pub const LSP_FILE_BUDGET: usize = 256;

/// Wall-clock budget for the whole opt-in pass. A hang killed at this bound
/// counts unfinished files as did-not-run.
pub const LSP_PASS_BUDGET: Duration = Duration::from_secs(90);

/// Wall-clock budget for a language server (such as `rust-analyzer`) to load
/// workspace metadata and reach quiescence before definition queries begin.
pub const LSP_LOAD_BUDGET: Duration = Duration::from_secs(45);

/// Per-request read deadline. A server that stops answering is killed and the
/// files it had not finished are did-not-run.
pub const LSP_REQUEST_BUDGET: Duration = Duration::from_secs(8);

/// Default resident-memory cap for a child language-server process (2 GiB).
pub const LSP_MEMORY_CAP_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Configurable budgets and options for the opt-in language-server enrichment pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspEnrichmentConfig {
    /// Wall-clock budget for the entire enrichment pass.
    pub pass_budget: Duration,
    /// Wall-clock budget for workspace loading (`experimental/serverStatus`
    /// quiescence) on servers like `rust-analyzer`.
    pub load_budget: Duration,
    /// Per-request reply deadline.
    pub request_budget: Duration,
    /// Maximum number of unresolved files to query per server.
    pub file_budget: usize,
    /// Optional resident-memory ceiling (RSS in bytes) for each child server.
    /// `None` disables memory monitoring.
    pub memory_cap_bytes: Option<u64>,
    /// Keep Cargo off the network (`CARGO_NET_OFFLINE=true`) when starting
    /// `rust-analyzer`, so offline repositories do not stall on registry access.
    pub rust_offline: bool,
    /// Allow Cargo build scripts and proc-macros when starting `rust-analyzer`,
    /// so generated items and attribute-macro imports resolve.
    pub rust_build_scripts: bool,
    /// Optional `PATH` override for server binary discovery; `None` reads the
    /// process `PATH`.
    pub path_override: Option<std::ffi::OsString>,
    /// When `true` (under `DEVMAP_EXP_HYBRID_ENRICH=1`), restrict queries to
    /// `uninferred_receiver` (priority 0) and `unresolved_member` (priority 1)
    /// sites across the four target languages (TypeScript, Python, Swift, Rust).
    pub selective_hybrid: bool,
}

impl Default for LspEnrichmentConfig {
    fn default() -> Self {
        Self {
            pass_budget: LSP_PASS_BUDGET,
            load_budget: LSP_LOAD_BUDGET,
            request_budget: LSP_REQUEST_BUDGET,
            file_budget: LSP_FILE_BUDGET,
            memory_cap_bytes: Some(LSP_MEMORY_CAP_BYTES),
            rust_offline: true,
            rust_build_scripts: true,
            path_override: None,
            selective_hybrid: false,
        }
    }
}

/// Maximum JSON-RPC frame this pass will accept. Larger responses are refused
/// rather than parsed into edges.
pub const LSP_PAYLOAD_CAP: usize = 256 * 1024;

/// Longest header line accepted. A server streaming bytes with no newline would
/// otherwise grow one `String` without bound.
const LSP_HEADER_LINE_CAP: u64 = 8 * 1024;

/// How long `shutdown` waits for a server to exit on its own before killing it.
const LSP_EXIT_GRACE: Duration = Duration::from_millis(500);

/// Lines of a server's stderr the build readout prints; the JSON report
/// carries the whole surfaced tail.
const LSP_STDERR_STATUS_LINES: usize = 12;

/// Longest status line a server's stderr is printed as.
const LSP_STDERR_LINE_CAP: usize = 300;

/// Servers this pass will start, in order, and only when the binary is on
/// `PATH` outside the repository (see `which_binary`). A missing or refused
/// binary is a status line that the pass did not run — never "zero new edges
/// from a run".
pub const LSP_SERVERS: &[LspServerSpec] = &[
    LspServerSpec {
        binary: "rust-analyzer",
        args: &[],
        extensions: &[".rs"],
    },
    LspServerSpec {
        binary: "gopls",
        args: &["serve"],
        extensions: &[".go"],
    },
    LspServerSpec {
        binary: "pyright",
        args: &["--stdio"],
        extensions: &[".py", ".pyi"],
    },
    LspServerSpec {
        binary: "typescript-language-server",
        args: &["--stdio"],
        extensions: &[".ts", ".tsx", ".js", ".jsx", ".mts", ".cts", ".mjs", ".cjs"],
    },
    LspServerSpec {
        binary: "clangd",
        args: &[],
        extensions: &[
            ".c", ".h", ".cc", ".cpp", ".cxx", ".hh", ".hpp", ".hxx", ".m", ".mm", ".metal", ".cu",
            ".cuh",
        ],
    },
    LspServerSpec {
        binary: "jdtls",
        args: &[],
        extensions: &[".java"],
    },
    LspServerSpec {
        binary: "kotlin-language-server",
        args: &[],
        extensions: &[".kt", ".kts"],
    },
    LspServerSpec {
        binary: "csharp-ls",
        args: &[],
        extensions: &[".cs"],
    },
    LspServerSpec {
        binary: "ruby-lsp",
        args: &[],
        extensions: &[".rb", ".rake"],
    },
    LspServerSpec {
        binary: "sourcekit-lsp",
        args: &[],
        extensions: &[".swift"],
    },
];

/// Four-language target server table used under `DEVMAP_EXP_HYBRID_ENRICH=1`,
/// matching the pinned offline servers (`typescript-language-server`,
/// `pyright-langserver`, `sourcekit-lsp`, `rust-analyzer`).
pub const HYBRID_LSP_SERVERS: &[LspServerSpec] = &[
    LspServerSpec {
        binary: "typescript-language-server",
        args: &["--stdio"],
        extensions: &[".ts", ".tsx", ".js", ".jsx", ".mts", ".cts", ".mjs", ".cjs"],
    },
    LspServerSpec {
        binary: "pyright-langserver",
        args: &["--stdio"],
        extensions: &[".py", ".pyi"],
    },
    LspServerSpec {
        binary: "sourcekit-lsp",
        args: &[],
        extensions: &[".swift"],
    },
    LspServerSpec {
        binary: "rust-analyzer",
        args: &[],
        extensions: &[".rs"],
    },
];

/// Fallback `(binary, args)` candidates consulted only when the primary server
/// binary is absent (`LspDidNotRun::MissingBinary`). A refused primary binary
/// (e.g. inside the repository) always fails closed without falling back.
pub fn fallback_servers_for(binary: &str) -> &'static [(&'static str, &'static [&'static str])] {
    match binary {
        "pyright" => &[("pyright-langserver", &["--stdio"])],
        "pyright-langserver" => &[("pyright", &["--stdio"])],
        "csharp-ls" => &[("omnisharp", &["-lsp"])],
        "ruby-lsp" => &[("solargraph", &["stdio"])],
        _ => &[],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspServerSpec {
    pub binary: &'static str,
    pub args: &'static [&'static str],
    pub extensions: &'static [&'static str],
}

impl LspServerSpec {
    pub fn covers_path(self, path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        self.extensions.iter().any(|ext| lower.ends_with(ext))
    }
}

/// Why a server did not produce edges for the files it was asked about.
///
/// `MissingBinary` is no candidate on PATH; `RefusedBinary` is a candidate
/// found and refused without being started — inside the repository, reached
/// through a link the repository carries, or through an empty or relative
/// PATH entry — carrying what was refused and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspDidNotRun {
    MissingBinary,
    RefusedBinary(String),
    /// The server closed its stdout. `stderr` is what it last wrote to stderr
    /// (see [`surface_stderr`]: bounded, redacted), the only statement of why
    /// a server that starts and exits gives. `stderr_complete` is false when
    /// the pipe had not closed by the time the wait for it ran out, so `stderr`
    /// is what had arrived and not everything the server said: "nothing
    /// captured" and "nothing said" are different statements, and the report
    /// makes the first one aloud. `stderr_not_shown` is how many bytes the
    /// server wrote that `stderr` does not carry (see [`surface_stderr_report`]):
    /// a server that wrote 20 KB on one line is not one that said nothing.
    NonZeroExit {
        code: Option<i32>,
        stderr: Option<String>,
        stderr_complete: bool,
        stderr_not_shown: u64,
    },
    TimedOut,
    OversizedPayload {
        bytes: usize,
    },
    MemoryLimitExceeded {
        limit_bytes: u64,
        observed_bytes: u64,
    },
    WorkspaceLoadFailed(String),
    Cancelled,
    Protocol(String),
}

impl LspDidNotRun {
    pub fn label(&self) -> &'static str {
        match self {
            LspDidNotRun::MissingBinary => "missing_binary",
            LspDidNotRun::RefusedBinary(_) => "refused_binary",
            LspDidNotRun::NonZeroExit { .. } => "non_zero_exit",
            LspDidNotRun::TimedOut => "timed_out",
            LspDidNotRun::OversizedPayload { .. } => "oversized_payload",
            LspDidNotRun::MemoryLimitExceeded { .. } => "memory_limit_exceeded",
            LspDidNotRun::WorkspaceLoadFailed(_) => "workspace_load_failed",
            LspDidNotRun::Cancelled => "cancelled",
            LspDidNotRun::Protocol(_) => "protocol",
        }
    }

    /// The redacted tail of the server's stderr, for a server that started and
    /// exited. See [`surface_stderr`].
    pub fn stderr_tail(&self) -> Option<&str> {
        match self {
            LspDidNotRun::NonZeroExit { stderr, .. } => stderr.as_deref(),
            _ => None,
        }
    }

    /// Bytes of the server's stderr that were read and are not in
    /// [`stderr_tail`](Self::stderr_tail). `None` for an outcome that carries
    /// no tail.
    pub fn stderr_not_shown(&self) -> Option<u64> {
        match self {
            LspDidNotRun::NonZeroExit {
                stderr_not_shown, ..
            } => Some(*stderr_not_shown),
            _ => None,
        }
    }

    /// Whether the stderr tail is everything the server wrote: `Some(false)`
    /// is "stderr tail incomplete". `None` for an outcome that carries no tail.
    pub fn stderr_complete(&self) -> Option<bool> {
        match self {
            LspDidNotRun::NonZeroExit {
                stderr_complete, ..
            } => Some(*stderr_complete),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LspServerStatus {
    pub binary: String,
    pub version: Option<String>,
    pub ran: bool,
    pub did_not_run: Option<LspDidNotRun>,
    pub files_considered: usize,
    pub files_finished: usize,
    pub edges_added: usize,
    /// Sites never asked about: the row carries no source position.
    pub sites_without_position: usize,
    /// Files never opened: no file URI inside the repository names them
    /// (`..`, an empty component, or a path the host cannot spell as a URI).
    pub files_unaddressable: usize,
    /// Locations the server named that were dropped because the URI does not
    /// decode to a path: a bad escape, a query or fragment, not `file:`.
    pub locations_undecodable: usize,
    /// Locations dropped because they decode to a path outside the repository.
    pub locations_outside_repo: usize,
}

impl LspServerStatus {
    /// Whether anything this server was asked, or answered, was dropped
    /// rather than turned into an edge or an abstention.
    fn dropped_any(&self) -> bool {
        self.sites_without_position
            + self.files_unaddressable
            + self.locations_undecodable
            + self.locations_outside_repo
            > 0
    }
}

/// Why a location a server named did not become a repository file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationDrop {
    /// The URI does not decode to a path on this host.
    Undecodable,
    /// It decodes, to a path outside the repository.
    OutsideRepo,
}

/// Per-answer tally of [`LocationDrop`]s.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LocationDrops {
    undecodable: usize,
    outside_repo: usize,
}

impl LocationDrops {
    fn count(&mut self, drop: LocationDrop) {
        match drop {
            LocationDrop::Undecodable => self.undecodable += 1,
            LocationDrop::OutsideRepo => self.outside_repo += 1,
        }
    }
}

/// A definition location a server named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspLocation {
    pub file: String,
    pub line: u32,
    pub character: u32,
}

/// Decision input for one unresolved site, after the client has asked a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspSiteAnswer {
    pub server: String,
    pub server_version: String,
    pub locations: Vec<LspLocation>,
}

/// What of a failed server's stderr tail may be shown: whole lines only,
/// redacted, control characters removed.
///
/// A server's stderr can carry anything it read — a path, an environment
/// variable, a token in a URL — and the readout and the JSON build report both
/// leave the machine in a pasted bug report. So the text goes through
/// `dc_redact::redact_secrets`, the table every secret gate in the harness
/// uses, which replaces vendor-shaped credentials with a prefix-preserving
/// marker. Limits, stated: it recognises credential *shapes*, not arbitrary
/// secrets (a bare password in prose passes), and the tail is bounded at
/// `dc_proc::SESSION_STDERR_TAIL_BYTES`. When bytes were dropped to stay inside
/// that bound the first line may be cut in the middle of a token, which no
/// shape would then match, so that line is discarded rather than shown.
/// `None` when nothing is left to show.
pub fn surface_stderr(tail: &subprocess::StderrTail) -> Option<String> {
    surface_stderr_report(tail).text
}

/// [`surface_stderr`]'s text, and how many bytes the server wrote that the
/// text does not carry: those dropped to stay inside the cap, and the cut
/// first line discarded for redaction's sake. A server that wrote 20 KB with no
/// newline has a tail that is all cut line; its text is `None`, and
/// `bytes_not_shown` is what keeps that from reading as a server that said
/// nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfacedStderr {
    pub text: Option<String>,
    pub bytes_not_shown: u64,
}

/// See [`surface_stderr`] and [`SurfacedStderr`].
pub fn surface_stderr_report(tail: &subprocess::StderrTail) -> SurfacedStderr {
    let text = tail.text();
    let (kept, cut) = if tail.dropped_bytes > 0 {
        match tail.bytes.iter().position(|byte| *byte == b'\n') {
            Some(newline) => (
                text.split_once('\n').map_or("", |(_, rest)| rest),
                newline as u64 + 1,
            ),
            None => ("", tail.bytes.len() as u64),
        }
    } else {
        (text.as_str(), 0)
    };
    let bytes_not_shown = tail.dropped_bytes + cut;
    let redacted = dc_redact::redact_secrets(kept);
    let clean: String = redacted
        .chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim();
    SurfacedStderr {
        text: (!clean.is_empty()).then(|| clean.to_string()),
        bytes_not_shown,
    }
}

/// Stable edge-payload spelling so a later reader can see who claimed the edge.
pub fn lsp_edge_details(server: &str, version: &str) -> String {
    format!("lsp:{server}@{version}")
}

/// Convert an LSP line/character into a byte offset using the target source.
pub fn location_byte_in_source(source: &str, line: u32, character: u32) -> usize {
    let mut current_line = 0u32;
    let mut at = 0usize;
    if line > 0 {
        for (offset, byte) in source.bytes().enumerate() {
            if byte == b'\n' {
                current_line += 1;
                at = offset + 1;
                if current_line == line {
                    break;
                }
            }
        }
        if current_line != line {
            return source.len();
        }
    }
    let line_text = source.get(at..).unwrap_or("");
    let mut utf16 = 0u32;
    for (byte_offset, ch) in line_text.char_indices() {
        if ch == '\n' {
            return at + byte_offset;
        }
        if utf16 >= character {
            return at + byte_offset;
        }
        utf16 += ch.len_utf16() as u32;
    }
    at + line_text.len()
}

/// Where each line of one source starts, built once per file.
///
/// Turning a site into an LSP position used to count newlines in everything
/// before it, once per site — quadratic in a file with many unresolved sites.
/// With the index it is a binary search plus the width of the one line.
pub struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    pub fn new(source: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(
            source
                .bytes()
                .enumerate()
                .filter(|&(_, byte)| byte == b'\n')
                .map(|(at, _)| at + 1),
        );
        Self { starts }
    }

    /// The zero-based line and UTF-16 column of `byte`, clamped to the source
    /// and moved back to the nearest character boundary.
    pub fn position(&self, source: &str, byte: usize) -> (u32, u32) {
        let mut byte = byte.min(source.len());
        while !source.is_char_boundary(byte) {
            byte -= 1;
        }
        let line = self.starts.partition_point(|&start| start <= byte) - 1;
        let start = self.starts[line];
        let character = source[start..byte].encode_utf16().count();
        (line as u32, character as u32)
    }
}

/// The byte a server is asked about for `site`, or `None` when the row
/// carries no position this source can answer.
///
/// That is the callee's own name inside the span the resolver recorded, so
/// `a.run()` is asked about `run` and not about `a`: the definition of `a` is
/// a local binding, which would bind the call to the function declaring it.
/// The receiver text is skipped first, so `run.run()` is asked about the
/// second `run`. When the name is not spelled inside the span — `with
/// Engine() as e` records `__enter__` — the span's start is asked instead.
pub(crate) fn query_byte(source: &str, site: &UnresolvedReference) -> Option<usize> {
    let bytes = site.site?;
    let text = source.get(bytes.start..bytes.end.min(source.len()))?;
    let name = site.callee_name.as_str();
    if name.is_empty() {
        return Some(bytes.start);
    }
    let mut from = site
        .receiver
        .as_deref()
        .filter(|receiver| text.starts_with(receiver))
        .map_or(0, str::len);
    let is_ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    while let Some(found) = text.get(from..).and_then(|rest| rest.find(name)) {
        let at = from + found;
        let end = at + name.len();
        let bounded_before = text[..at].chars().next_back().is_none_or(|c| !is_ident(c));
        let bounded_after = text[end..].chars().next().is_none_or(|c| !is_ident(c));
        if bounded_before && bounded_after {
            return Some(bytes.start + at);
        }
        from = at + text[at..].chars().next().map_or(1, char::len_utf8);
    }
    Some(bytes.start)
}

/// Whether the identifier starting at `byte` in `source` is exactly `name`.
pub(crate) fn names_symbol_at(source: &str, byte: usize, name: &str) -> bool {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    source.get(byte..).is_some_and(|rest| {
        rest.strip_prefix(name)
            .is_some_and(|after| after.chars().next().is_none_or(|c| !is_ident(c)))
    })
}

/// Turn a server's locations into a resolution, or abstain.
///
/// Rules, pinned by the adversarial tests:
/// - zero in-repo locations that land on the name of an indexed function or
///   method → abstain (a type, a local, an import or a whole file is not a
///   callee)
/// - one → `LanguageServer`, naming the target by its qualified name
/// - several → `LanguageServerDispatch`
/// - locations outside the repository are already dropped by the client
/// - never invent a `UniqueGlobal` from the callee's bare name
pub fn decide_language_server_resolution(
    answer: &LspSiteAnswer,
    symbols_by_file: &BTreeMap<&str, Vec<&ExtractedSymbol>>,
    sources: &BTreeMap<String, String>,
) -> Option<Resolution> {
    let mut targets: BTreeSet<(String, String)> = BTreeSet::new();
    for location in &answer.locations {
        let Some(symbols) = symbols_by_file.get(location.file.as_str()) else {
            continue;
        };
        let Some(source) = sources.get(location.file.as_str()) else {
            continue;
        };
        let start_byte = location_byte_in_source(source, location.line, location.character);
        // The innermost declaration holding the location: the first one held
        // it too when it was the file's own module symbol, or the type around
        // a method, and bound the call to that instead of the definition.
        let Some(symbol) = symbols
            .iter()
            .filter(|symbol| {
                symbol.span.start_byte <= start_byte && start_byte < symbol.span.end_byte
            })
            .min_by_key(|symbol| symbol.span.end_byte - symbol.span.start_byte)
        else {
            continue;
        };
        // A `Calls` edge names something that runs, declared where the server
        // pointed. Measured on this repository's Go snapshot, 88% of the pairs
        // this pass added (3,111 of 3,536) landed on a `File` or `Struct`: a
        // definition that is a local, a type or an import has the file or
        // the enclosing declaration as its innermost symbol, and the old code
        // bound the call to that. So the innermost symbol must itself be a
        // function or method, and the location must be on its name: a local
        // declared inside a function is also "inside" it, and is not it.
        if !matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method)
            || !names_symbol_at(source, start_byte, &symbol.name)
        {
            continue;
        }
        targets.insert((location.file.clone(), symbol.qualified_name.clone()));
    }
    match targets.len() {
        0 => None,
        1 => {
            let (file, symbol) = targets.into_iter().next().expect("len 1");
            Some(Resolution::LanguageServer {
                target_symbol: symbol,
                target_file: file,
                server: answer.server.clone(),
                server_version: answer.server_version.clone(),
            })
        }
        _ => Some(Resolution::LanguageServerDispatch {
            candidates: targets.into_iter().collect::<Vec<_>>().into(),
            server: answer.server.clone(),
            server_version: answer.server_version.clone(),
        }),
    }
}

/// When two servers name different targets for the same site, abstain.
/// Neither answer becomes a `UniqueGlobal`, and neither becomes a
/// `LanguageServer` edge — disagreement is not evidence of one winner.
pub fn reconcile_server_answers(answers: &[LspSiteAnswer]) -> Option<&LspSiteAnswer> {
    match answers {
        [] => None,
        [only] => Some(only),
        rest => {
            let first = &rest[0].locations;
            if rest.iter().all(|answer| answer.locations == *first) {
                Some(&rest[0])
            } else {
                None
            }
        }
    }
}

/// Unresolved sites belonging to a modeled language that has no configured
/// language server in `LSP_SERVERS`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LspSkippedLanguage {
    pub language: String,
    pub files: usize,
    pub sites: usize,
}

/// Stable identity of an unresolved site within its source file, independent
/// of `UnresolvedReference::site` (which is omitted from `ReusedFileResolution`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LspSiteKey {
    pub source_symbol: String,
    pub callee_name: String,
    pub kind: UnresolvedKind,
    pub class: UnresolvedClass,
    pub receiver: Option<String>,
    /// Zero-based occurrence index among identical `(source_symbol, callee_name,
    /// kind, class, receiver)` rows within the same source file.
    pub ordinal: usize,
}

/// Per-file outcome of a clean live LSP pass, suitable for persisting in the
/// incremental LSP reuse cache.
#[derive(Debug, Clone)]
pub struct LspFileEnrichment {
    pub server_binary: String,
    pub server_version: String,
    pub binary_path: PathBuf,
    pub edges: Vec<ResolvedEdge>,
    pub resolved_site_keys: Vec<LspSiteKey>,
}

/// Full output of a reuse-aware LSP pass: the report plus per-file enrichment
/// records for files that finished cleanly.
#[derive(Debug, Clone, Default)]
pub struct LspEnrichmentOutcome {
    pub report: LspPassReport,
    pub file_enrichments: BTreeMap<String, LspFileEnrichment>,
}

/// Compute per-file [`LspSiteKey`] identities for each entry in `unresolved`
/// in slice order.
pub fn compute_file_site_keys(unresolved: &[UnresolvedReference]) -> Vec<LspSiteKey> {
    type SiteCountKey<'a> = (
        &'a str,
        &'a str,
        &'a str,
        UnresolvedKind,
        &'a UnresolvedClass,
        Option<&'a str>,
    );
    let mut counts: BTreeMap<SiteCountKey<'_>, usize> = BTreeMap::new();
    let mut keys = Vec::with_capacity(unresolved.len());
    for site in unresolved {
        let count_key = (
            site.source_file.as_str(),
            site.source_symbol.as_str(),
            site.callee_name.as_str(),
            site.kind,
            &site.class,
            site.receiver.as_deref(),
        );
        let ordinal = {
            let entry = counts.entry(count_key).or_insert(0);
            let current = *entry;
            *entry += 1;
            current
        };
        keys.push(LspSiteKey {
            source_symbol: site.source_symbol.clone(),
            callee_name: site.callee_name.clone(),
            kind: site.kind,
            class: site.class.clone(),
            receiver: site.receiver.clone(),
            ordinal,
        });
    }
    keys
}

#[derive(Debug, Clone, Default)]
pub struct LspPassReport {
    pub servers: Vec<LspServerStatus>,
    pub skipped_languages: Vec<LspSkippedLanguage>,
    pub edges_added: usize,
    pub sites_resolved: usize,
    pub sites_left_unresolved: usize,
}

impl LspPassReport {
    /// Status lines for the build readout. A missing server is "did not run",
    /// never "zero edges from a run".
    pub fn status_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for server in &self.servers {
            if let Some(reason) = &server.did_not_run {
                lines.push(format!(
                    "lsp: {} did not run ({}) — {} file(s) considered, {} finished",
                    server.binary,
                    reason.label(),
                    server.files_considered,
                    server.files_finished
                ));
                // Which candidate was refused, and why, is what the operator
                // needs to act on; the label alone does not say where it was.
                if let LspDidNotRun::RefusedBinary(detail) = reason {
                    lines.push(format!("lsp: {} refused: {detail}", server.binary));
                }
                // Likewise which protocol failure ended a server that was
                // answering: a malformed frame, an unreadable body, a closed
                // pipe, or a root it could not be told about.
                if let LspDidNotRun::Protocol(detail) = reason {
                    lines.push(format!("lsp: {} protocol: {detail}", server.binary));
                }
                if let LspDidNotRun::WorkspaceLoadFailed(detail) = reason {
                    lines.push(format!(
                        "lsp: {} workspace load failed: {detail}",
                        server.binary
                    ));
                }
                if let LspDidNotRun::MemoryLimitExceeded {
                    limit_bytes,
                    observed_bytes,
                } = reason
                {
                    lines.push(format!(
                        "lsp: {} exceeded memory cap ({observed_bytes} bytes > {limit_bytes} bytes)",
                        server.binary
                    ));
                }
                // A server that started and exited said why on stderr.
                if let LspDidNotRun::NonZeroExit {
                    code,
                    stderr,
                    stderr_complete,
                    stderr_not_shown,
                } = reason
                {
                    let status = code.map_or(String::new(), |code| format!(" with status {code}"));
                    if let Some(stderr) = stderr {
                        lines.push(format!(
                            "lsp: {} exited{status} — last stderr (redacted):",
                            server.binary,
                        ));
                        let all: Vec<&str> = stderr.lines().collect();
                        for line in &all[all.len().saturating_sub(LSP_STDERR_STATUS_LINES)..] {
                            let shown: String = line.chars().take(LSP_STDERR_LINE_CAP).collect();
                            lines.push(format!("lsp:   {shown}"));
                        }
                    }
                    // A server that wrote more than the tail keeps, or wrote
                    // one line longer than it, is not one that said nothing.
                    if *stderr_not_shown > 0 {
                        lines.push(format!(
                            "lsp: {} exited{status} — {stderr_not_shown} byte(s) of its stderr \
                             are not shown (only whole lines of the last {} bytes are kept)",
                            server.binary,
                            subprocess::SESSION_STDERR_TAIL_BYTES,
                        ));
                    }
                    // An empty tail from a pipe that never closed is not "the
                    // server said nothing"; say which of the two this is.
                    if !stderr_complete {
                        lines.push(format!(
                            "lsp: {} exited{status} — stderr tail incomplete: the pipe had \
                             not closed after {} s, so more may have been written",
                            server.binary,
                            subprocess::SESSION_STDERR_EOF_DEADLINE.as_secs(),
                        ));
                    }
                }
            } else if server.ran {
                lines.push(format!(
                    "lsp: {} {} — {} edge(s) from {} file(s)",
                    server.binary,
                    server.version.as_deref().unwrap_or("unknown"),
                    server.edges_added,
                    server.files_finished
                ));
            }
            // A run that added no edge because every answer was dropped must
            // not read like a run whose answers named nothing.
            if server.dropped_any() {
                lines.push(format!(
                    "lsp: {} dropped {} location(s) as undecodable and {} as outside the \
                     repository; {} site(s) had no position and {} file(s) no in-repository URI",
                    server.binary,
                    server.locations_undecodable,
                    server.locations_outside_repo,
                    server.sites_without_position,
                    server.files_unaddressable
                ));
            }
        }
        for skipped in &self.skipped_languages {
            lines.push(format!(
                "lsp: {} skipped (no configured server) — {} file(s), {} unresolved site(s)",
                skipped.language, skipped.files, skipped.sites
            ));
        }
        if self.servers.is_empty() && self.skipped_languages.is_empty() {
            lines.push("lsp: pass requested but no covering server was asked".into());
        }
        lines.push(format!(
            "lsp: {} site(s) resolved, {} left in the unresolved ledger",
            self.sites_resolved, self.sites_left_unresolved
        ));
        lines
    }
}

/// Apply already-decided resolutions to the unresolved ledger.
///
/// Only sites that receive a `LanguageServer` or `LanguageServerDispatch`
/// resolution leave the ledger. Everything else stays.
pub fn apply_language_server_resolutions(
    resolution: &mut ResolutionResult,
    decisions: &[(usize, Resolution)],
) -> usize {
    if decisions.is_empty() {
        return 0;
    }
    let mut by_index: BTreeMap<usize, Resolution> = BTreeMap::new();
    for (index, decided) in decisions {
        by_index.insert(*index, decided.clone());
    }
    // Own the sites before mutating `resolution` through `emit_language_server_edges`.
    let pending: Vec<(usize, UnresolvedReference)> =
        resolution.unresolved.iter().cloned().enumerate().collect();
    let mut keep = Vec::with_capacity(pending.len());
    let mut added = 0usize;
    for (index, site) in pending {
        let Some(decided) = by_index.remove(&index) else {
            keep.push(site);
            continue;
        };
        added += emit_language_server_edges(resolution, &site, Arc::new(decided));
    }
    resolution.unresolved = keep;
    added
}

fn emit_language_server_edges(
    resolution: &mut ResolutionResult,
    site: &UnresolvedReference,
    decided: Arc<Resolution>,
) -> usize {
    let details = match decided.as_ref() {
        Resolution::LanguageServer {
            server,
            server_version,
            ..
        }
        | Resolution::LanguageServerDispatch {
            server,
            server_version,
            ..
        } => Some(lsp_edge_details(server, server_version)),
        _ => None,
    };
    match decided.as_ref() {
        Resolution::LanguageServer {
            target_symbol,
            target_file,
            ..
        } => {
            resolution.edges.push(ResolvedEdge::resolved(
                site.source_file.clone(),
                target_file.clone(),
                site.source_symbol.clone(),
                target_symbol.clone(),
                EdgeKind::Calls,
                Arc::clone(&decided),
                details,
            ));
            1
        }
        Resolution::LanguageServerDispatch { candidates, .. } => {
            let mut count = 0usize;
            for (target_file, target_symbol) in candidates.iter() {
                resolution.edges.push(ResolvedEdge::resolved(
                    site.source_file.clone(),
                    target_file.clone(),
                    site.source_symbol.clone(),
                    target_symbol.clone(),
                    EdgeKind::Calls,
                    Arc::clone(&decided),
                    details.clone(),
                ));
                count += 1;
            }
            count
        }
        _ => 0,
    }
}

/// Owned temporary directory removed on drop (used for rust-analyzer's
/// isolated `cargo.targetDir` so enrichment never pollutes the repository).
struct OwnedTempDir(PathBuf);

impl OwnedTempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "devmap-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::create_dir_all(&dir);
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for OwnedTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Discover `Cargo.toml` workspace roots under `repo_root`.
///
/// If `repo_root/Cargo.toml` exists, returns it directly (no `linkedProjects`
/// override is needed because `rootUri` is already the workspace root).
/// Otherwise searches up to depth 3 (skipping VCS, build, vendored, and test
/// fixture trees) so polyglot repositories with a nested Rust workspace (e.g.
/// `rust/Cargo.toml`) still load cleanly in `rust-analyzer`.
pub fn discover_cargo_workspaces(repo_root: &Path) -> Vec<PathBuf> {
    let root_manifest = repo_root.join("Cargo.toml");
    if root_manifest.is_file() {
        return vec![root_manifest];
    }
    let mut found = Vec::new();
    collect_nested_cargo_manifests(repo_root, 0, 3, &mut found);
    found.sort();
    found
}

fn collect_nested_cargo_manifests(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    out: &mut Vec<PathBuf>,
) {
    if depth >= max_depth {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.')
            || matches!(
                name,
                "target" | "node_modules" | "vendor" | "testdata" | "dist" | "build"
            )
        {
            continue;
        }
        let manifest = path.join("Cargo.toml");
        if manifest.is_file() {
            out.push(manifest);
            // Do not descend into workspace members once a Cargo root is found.
            continue;
        }
        subdirs.push(path);
    }
    subdirs.sort();
    for subdir in subdirs {
        collect_nested_cargo_manifests(&subdir, depth + 1, max_depth, out);
    }
}

fn rust_analyzer_init_options(
    config: &LspEnrichmentConfig,
    target_dir: &Path,
    repo_root: &Path,
) -> Value {
    let mut cargo = json!({
        "targetDir": target_dir,
        "buildScripts": { "enable": config.rust_build_scripts },
    });
    if config.rust_offline {
        cargo["extraEnv"] = json!({ "CARGO_NET_OFFLINE": "true" });
    }
    let mut opts = json!({
        "cargo": cargo,
        "procMacro": { "enable": true },
        "checkOnSave": false,
        "diagnostics": { "enable": false },
        "cachePriming": { "enable": false },
    });
    let canonical_root = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let workspaces = discover_cargo_workspaces(&canonical_root);
    let root_manifest = canonical_root.join("Cargo.toml");
    if !workspaces.is_empty() && !workspaces.iter().any(|p| p == &root_manifest) {
        let linked: Vec<String> = workspaces
            .into_iter()
            .filter_map(|p| p.to_str().map(str::to_string))
            .collect();
        if !linked.is_empty() {
            opts["linkedProjects"] = json!(linked);
        }
    }
    opts
}

/// Priority bucket for an unresolved site in the LSP enrichment pass.
///
/// Lower numbers are queried first so finite file and wall-clock budgets are
/// spent on `uninferred_receiver` sites ahead of `unresolved_member` and
/// lower-probability rows. When `selective_hybrid` is enabled, only
/// `uninferred_receiver` (priority 0) and `unresolved_member` (priority 1)
/// sites are queried.
fn site_priority_for(site: &UnresolvedReference, selective_hybrid: bool) -> Option<u8> {
    if selective_hybrid {
        return match &site.class {
            UnresolvedClass::UninferredReceiver => Some(0),
            UnresolvedClass::UnresolvedMember => Some(1),
            _ => None,
        };
    }
    match &site.class {
        // Affirmative evidence that the call cannot target an indexed repo symbol.
        UnresolvedClass::Builtin
        | UnresolvedClass::HostGlobal { .. }
        | UnresolvedClass::LocalBinding => None,
        // Primary semantic enrichment targets: untyped receivers, unresolved
        // members, and bare unresolved calls with corpus namesakes.
        UnresolvedClass::UninferredReceiver
        | UnresolvedClass::Unresolved
        | UnresolvedClass::UnresolvedMember => Some(0),
        // Module-path calls and type/heritage references keep priority 0 so
        // finite `file_budget` truncation queries real unattributed calls and
        // types ahead of terminal `Name` module paths.
        UnresolvedClass::ModulePath => match site.kind {
            UnresolvedKind::Call => Some(0),
            UnresolvedKind::Reference
                if matches!(
                    site.resolution.as_ref(),
                    Resolution::Unresolved { reason }
                        if reason.contains("Type reference")
                            || reason.contains("Heritage reference")
                            || reason.contains("HeritageInterface reference")
                ) =>
            {
                Some(0)
            }
            _ => Some(1),
        },
        // External imports may still be renamed workspace dependencies in Cargo.
        UnresolvedClass::External { .. } => Some(1),
        // Lowest priority: retained for small fixtures and macro-generated names.
        UnresolvedClass::NoNamesake => Some(2),
    }
}

fn site_priority(site: &UnresolvedReference) -> Option<u8> {
    site_priority_for(site, false)
}

/// Read the current resident set size (RSS) in bytes for `pid`, if supported.
#[cfg(target_os = "linux")]
fn process_rss_bytes(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return kb.checked_mul(1024);
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn process_rss_bytes(_pid: u32) -> Option<u64> {
    None
}

/// Run the opt-in pass with default budgets and the source text needed to
/// convert spans into LSP positions. Missing servers are recorded as
/// did-not-run; the unresolved ledger is never hidden.
pub fn enrich_with_language_servers_with_sources(
    repo_root: &Path,
    extractions: &[Extraction],
    sources: &BTreeMap<String, String>,
    resolution: &mut ResolutionResult,
    cancel: &AtomicBool,
) -> LspPassReport {
    enrich_with_language_servers_configured(
        repo_root,
        extractions,
        sources,
        resolution,
        &LspEnrichmentConfig::default(),
        cancel,
    )
}

/// Whether an unresolved site is eligible for LSP enrichment queries.
pub fn site_is_lsp_eligible(site: &UnresolvedReference) -> bool {
    matches!(site.kind, UnresolvedKind::Call | UnresolvedKind::Reference)
        && site_priority(site).is_some()
}

/// Result of resolving an [`LspServerSpec`] binary on `PATH` outside the
/// repository root, with fallback support on missing primary binaries.
pub type ResolvedServer =
    Result<(LspServerSpec, subprocess::Resolved), (&'static str, LspDidNotRun)>;

/// Resolve `spec.binary` on `path_var` outside `repo_root`, consulting
/// [`fallback_servers_for`] only when the primary binary is missing.
///
/// A refused candidate (inside the repository or through a relative PATH entry)
/// fails closed immediately without trying fallbacks.
pub fn resolve_server_binary(
    spec: LspServerSpec,
    path_var: Option<&std::ffi::OsStr>,
    repo_root: &Path,
) -> ResolvedServer {
    match which_binary(spec.binary, path_var, repo_root) {
        Ok(resolved) => Ok((spec, resolved)),
        Err(LspDidNotRun::MissingBinary) => {
            for &(fallback_binary, fallback_args) in fallback_servers_for(spec.binary) {
                match which_binary(fallback_binary, path_var, repo_root) {
                    Ok(resolved) => {
                        let effective = LspServerSpec {
                            binary: fallback_binary,
                            args: fallback_args,
                            extensions: spec.extensions,
                        };
                        return Ok((effective, resolved));
                    }
                    Err(LspDidNotRun::MissingBinary) => continue,
                    Err(reason) => return Err((fallback_binary, reason)),
                }
            }
            Err((spec.binary, LspDidNotRun::MissingBinary))
        }
        Err(reason) => Err((spec.binary, reason)),
    }
}

/// Resolve the covering server binary for `file_path` against `LSP_SERVERS`,
/// returning `None` if no server in `LSP_SERVERS` covers `file_path`.
pub fn resolve_server_for_path(
    file_path: &str,
    path_var: Option<&std::ffi::OsStr>,
    repo_root: &Path,
) -> Option<ResolvedServer> {
    let spec = LSP_SERVERS
        .iter()
        .copied()
        .find(|spec| spec.covers_path(file_path))?;
    Some(resolve_server_binary(spec, path_var, repo_root))
}

/// Run the opt-in language-server enrichment pass with explicit timeout,
/// file-budget, memory-cap, and Cargo configuration.
pub fn enrich_with_language_servers_configured(
    repo_root: &Path,
    extractions: &[Extraction],
    sources: &BTreeMap<String, String>,
    resolution: &mut ResolutionResult,
    config: &LspEnrichmentConfig,
    cancel: &AtomicBool,
) -> LspPassReport {
    enrich_with_language_servers_with_reuse(
        repo_root,
        extractions,
        sources,
        resolution,
        config,
        &BTreeSet::new(),
        cancel,
    )
    .report
}

/// Run the opt-in language-server enrichment pass, skipping files whose LSP
/// results were already satisfied from the incremental reuse cache, and
/// returning per-file enrichment records for files that finished cleanly.
pub fn enrich_with_language_servers_with_reuse(
    repo_root: &Path,
    extractions: &[Extraction],
    sources: &BTreeMap<String, String>,
    resolution: &mut ResolutionResult,
    config: &LspEnrichmentConfig,
    skip_files: &BTreeSet<String>,
    cancel: &AtomicBool,
) -> LspEnrichmentOutcome {
    // Read once: every server is resolved against the same PATH.
    let env_path = config
        .path_override
        .is_none()
        .then(|| std::env::var_os("PATH"))
        .flatten();
    let path_var = config.path_override.as_deref().or(env_path.as_deref());
    let servers = if config.selective_hybrid {
        HYBRID_LSP_SERVERS
    } else {
        LSP_SERVERS
    };
    enrich_with_servers_configured_with_reuse(
        servers,
        path_var,
        repo_root,
        extractions,
        sources,
        resolution,
        config,
        skip_files,
        cancel,
    )
}

/// The pass over an explicit server list and `PATH` value, which is what the
/// public entry point fixes to [`LSP_SERVERS`] and the process environment.
#[cfg(all(test, feature = "parse", unix))]
fn enrich_with_servers(
    servers: &[LspServerSpec],
    path_var: Option<&std::ffi::OsStr>,
    repo_root: &Path,
    extractions: &[Extraction],
    sources: &BTreeMap<String, String>,
    resolution: &mut ResolutionResult,
    cancel: &AtomicBool,
) -> LspPassReport {
    enrich_with_servers_configured(
        servers,
        path_var,
        repo_root,
        extractions,
        sources,
        resolution,
        &LspEnrichmentConfig::default(),
        cancel,
    )
}

#[cfg(all(test, feature = "parse", unix))]
#[allow(clippy::too_many_arguments)]
fn enrich_with_servers_configured(
    servers: &[LspServerSpec],
    path_var: Option<&std::ffi::OsStr>,
    repo_root: &Path,
    extractions: &[Extraction],
    sources: &BTreeMap<String, String>,
    resolution: &mut ResolutionResult,
    config: &LspEnrichmentConfig,
    cancel: &AtomicBool,
) -> LspPassReport {
    enrich_with_servers_configured_with_reuse(
        servers,
        path_var,
        repo_root,
        extractions,
        sources,
        resolution,
        config,
        &BTreeSet::new(),
        cancel,
    )
    .report
}

#[allow(clippy::too_many_arguments)]
fn enrich_with_servers_configured_with_reuse(
    servers: &[LspServerSpec],
    path_var: Option<&std::ffi::OsStr>,
    repo_root: &Path,
    extractions: &[Extraction],
    sources: &BTreeMap<String, String>,
    resolution: &mut ResolutionResult,
    config: &LspEnrichmentConfig,
    skip_files: &BTreeSet<String>,
    cancel: &AtomicBool,
) -> LspEnrichmentOutcome {
    let deadline = Instant::now() + config.pass_budget;
    let mut report = LspPassReport {
        sites_left_unresolved: resolution.unresolved.len(),
        ..LspPassReport::default()
    };

    let symbols_by_file: BTreeMap<&str, Vec<&ExtractedSymbol>> = extractions
        .iter()
        .map(|extraction| {
            (
                extraction.file_path.as_str(),
                extraction.symbols.iter().collect(),
            )
        })
        .collect();
    let lang_by_file: BTreeMap<&str, &str> = extractions
        .iter()
        .map(|extraction| (extraction.file_path.as_str(), extraction.language.as_str()))
        .collect();
    let site_keys = compute_file_site_keys(&resolution.unresolved);

    let mut by_server: BTreeMap<&'static str, Vec<(u8, usize, UnresolvedReference)>> =
        BTreeMap::new();
    let mut skipped_by_lang: BTreeMap<String, (BTreeSet<String>, usize)> = BTreeMap::new();
    for (index, site) in resolution.unresolved.iter().enumerate() {
        if skip_files.contains(&site.source_file) {
            continue;
        }
        if !matches!(site.kind, UnresolvedKind::Call | UnresolvedKind::Reference) {
            continue;
        }
        let Some(priority) = site_priority_for(site, config.selective_hybrid) else {
            continue;
        };
        let Some(spec) = servers
            .iter()
            .find(|spec| spec.covers_path(&site.source_file))
        else {
            let language = lang_by_file
                .get(site.source_file.as_str())
                .copied()
                .unwrap_or_else(|| devmap_extract::detect_language(Path::new(&site.source_file)));
            let entry = skipped_by_lang
                .entry(language.to_string())
                .or_insert_with(|| (BTreeSet::new(), 0));
            entry.0.insert(site.source_file.clone());
            entry.1 += 1;
            continue;
        };
        by_server
            .entry(spec.binary)
            .or_default()
            .push((priority, index, site.clone()));
    }
    report.skipped_languages = skipped_by_lang
        .into_iter()
        .map(|(language, (files, sites))| LspSkippedLanguage {
            language,
            files: files.len(),
            sites,
        })
        .collect();

    let mut decisions: Vec<(usize, Resolution)> = Vec::new();
    let mut file_enrichments: BTreeMap<String, LspFileEnrichment> = BTreeMap::new();
    // One per file, shared by every server: built on the first site asked
    // about in that file.
    let mut line_indexes: BTreeMap<&str, LineIndex> = BTreeMap::new();

    for spec in servers {
        let mut sites = by_server.remove(spec.binary).unwrap_or_default();
        if sites.is_empty() {
            continue;
        }

        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            report.servers.push(LspServerStatus {
                binary: spec.binary.to_string(),
                version: None,
                ran: false,
                did_not_run: Some(if cancel.load(Ordering::Relaxed) {
                    LspDidNotRun::Cancelled
                } else {
                    LspDidNotRun::TimedOut
                }),
                ..LspServerStatus::default()
            });
            continue;
        }

        // Order sites so unattributed receiver/module_path calls come first,
        // and select files up to `config.file_budget` by best site priority.
        sites.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.2.source_file.cmp(&b.2.source_file))
                .then_with(|| a.1.cmp(&b.1))
        });

        let mut file_best_priority: BTreeMap<String, u8> = BTreeMap::new();
        for (priority, _, site) in &sites {
            file_best_priority
                .entry(site.source_file.clone())
                .and_modify(|best| *best = (*best).min(*priority))
                .or_insert(*priority);
        }
        let mut ranked_files: Vec<(u8, String)> = file_best_priority
            .into_iter()
            .map(|(file, priority)| (priority, file))
            .collect();
        ranked_files.sort();
        let considered = ranked_files.len();
        if ranked_files.len() > config.file_budget {
            ranked_files.truncate(config.file_budget);
        }
        let allowed: BTreeSet<String> = ranked_files.into_iter().map(|(_, file)| file).collect();

        let (effective_spec, binary_path) = match resolve_server_binary(*spec, path_var, repo_root)
        {
            Ok(resolved) => resolved,
            Err((failed_binary, reason)) => {
                report.servers.push(LspServerStatus {
                    binary: failed_binary.to_string(),
                    did_not_run: Some(reason),
                    files_considered: considered,
                    ..LspServerStatus::default()
                });
                continue;
            }
        };

        let is_rust_analyzer = effective_spec.binary == "rust-analyzer";
        let _temp_target_dir = is_rust_analyzer.then(|| OwnedTempDir::new("ra-target"));
        let session_options = if let Some(target_dir) = &_temp_target_dir {
            LspSessionOptions {
                request_budget: config.request_budget,
                initialization_options: Some(rust_analyzer_init_options(
                    config,
                    target_dir.path(),
                    repo_root,
                )),
                server_status: true,
            }
        } else {
            LspSessionOptions {
                request_budget: config.request_budget,
                ..LspSessionOptions::default()
            }
        };

        let mut client = match LspClient::spawn_with(
            &effective_spec,
            &binary_path,
            repo_root,
            deadline,
            &session_options,
            Some(cancel),
        ) {
            Ok(client) => client,
            Err(reason) => {
                report.servers.push(LspServerStatus {
                    binary: effective_spec.binary.to_string(),
                    did_not_run: Some(reason),
                    files_considered: considered,
                    ..LspServerStatus::default()
                });
                continue;
            }
        };

        let version = client.server_version.clone();

        // Real rust-analyzer announces `serverInfo.name = "rust-analyzer"` and
        // loads Cargo metadata asynchronously. Wait for `experimental/serverStatus`
        // `quiescent: true` before issuing definition requests; fake test stubs
        // without rust-analyzer serverInfo skip this wait.
        if is_rust_analyzer
            && version
                .as_deref()
                .is_some_and(|v| v.starts_with("rust-analyzer"))
        {
            let load_deadline = (Instant::now() + config.load_budget).min(deadline);
            match client.wait_quiescent_checked(load_deadline, config.memory_cap_bytes) {
                Ok(health) if health.health == "error" => {
                    let detail = health
                        .message
                        .unwrap_or_else(|| "rust-analyzer reported error health".into());
                    let _ = client.shutdown();
                    report.servers.push(LspServerStatus {
                        binary: effective_spec.binary.to_string(),
                        version,
                        did_not_run: Some(LspDidNotRun::WorkspaceLoadFailed(detail)),
                        files_considered: considered,
                        ..LspServerStatus::default()
                    });
                    continue;
                }
                Ok(_) => {}
                Err(reason) => {
                    let _ = client.shutdown();
                    report.servers.push(LspServerStatus {
                        binary: effective_spec.binary.to_string(),
                        version,
                        did_not_run: Some(reason),
                        files_considered: considered,
                        ..LspServerStatus::default()
                    });
                    continue;
                }
            }
        }

        let mut finished_files = BTreeSet::new();
        // Files skipped for a stated reason rather than left unfinished: no
        // site in them had a position, or no in-repository URI names them.
        let mut skipped_files: BTreeSet<&str> = BTreeSet::new();
        let mut unaddressable_files: BTreeSet<&str> = BTreeSet::new();
        let mut status = LspServerStatus {
            binary: effective_spec.binary.to_string(),
            files_considered: considered,
            ..LspServerStatus::default()
        };
        let edges_before = decisions.len();
        let mut failed: Option<LspDidNotRun> = None;

        for (_, index, site) in &sites {
            if !allowed.contains(site.source_file.as_str()) {
                continue;
            }
            if cancel.load(Ordering::Relaxed) {
                failed = Some(LspDidNotRun::Cancelled);
                break;
            }
            if Instant::now() >= deadline {
                failed = Some(LspDidNotRun::TimedOut);
                break;
            }
            if let Err(reason) = client.check_memory_cap(config.memory_cap_bytes) {
                failed = Some(reason);
                break;
            }
            let file = site.source_file.as_str();
            let Some((key, source, byte)) =
                sources.get_key_value(file).and_then(|(key, source)| {
                    query_byte(source, site).map(|byte| (key.as_str(), source, byte))
                })
            else {
                status.sites_without_position += 1;
                skipped_files.insert(file);
                continue;
            };
            let Ok(uri) = uri_for_repo_file(&client.repo_root, file) else {
                if unaddressable_files.insert(file) {
                    status.files_unaddressable += 1;
                }
                skipped_files.insert(file);
                continue;
            };
            let (line, character) = line_indexes
                .entry(key)
                .or_insert_with(|| LineIndex::new(source))
                .position(source, byte);
            match client.definition_with_retry(file, &uri, source, line, character) {
                Ok(Some((locations, drops))) => {
                    status.locations_undecodable += drops.undecodable;
                    status.locations_outside_repo += drops.outside_repo;
                    finished_files.insert(site.source_file.clone());
                    let answer = LspSiteAnswer {
                        server: effective_spec.binary.to_string(),
                        server_version: version.clone().unwrap_or_else(|| "unknown".into()),
                        locations,
                    };
                    if let Some(decided) =
                        decide_language_server_resolution(&answer, &symbols_by_file, sources)
                    {
                        // Never write UniqueGlobal from this pass.
                        debug_assert!(!matches!(decided, Resolution::UniqueGlobal { .. }));
                        decisions.push((*index, decided));
                    }
                }
                Ok(None) => {
                    // Per-site JSON-RPC error (e.g. ContentModified) while the
                    // session remained healthy: abstain on this site and keep going.
                    finished_files.insert(site.source_file.clone());
                }
                Err(reason) => {
                    failed = Some(reason);
                    break;
                }
            }
        }

        let edges_for_server = decisions.len().saturating_sub(edges_before);
        let skipped = skipped_files
            .iter()
            .filter(|file| !finished_files.contains(**file))
            .count();
        let unfinished = considered.saturating_sub(finished_files.len() + skipped);
        let did_not_run = match failed {
            Some(reason) if unfinished > 0 => Some(reason),
            Some(reason @ LspDidNotRun::OversizedPayload { .. })
            | Some(reason @ LspDidNotRun::NonZeroExit { .. })
            | Some(reason @ LspDidNotRun::MissingBinary)
            | Some(reason @ LspDidNotRun::RefusedBinary(_))
            | Some(reason @ LspDidNotRun::MemoryLimitExceeded { .. })
            | Some(reason @ LspDidNotRun::WorkspaceLoadFailed(_))
            | Some(reason @ LspDidNotRun::Protocol(_))
            | Some(reason @ LspDidNotRun::TimedOut)
            | Some(reason @ LspDidNotRun::Cancelled) => Some(reason),
            None if unfinished > 0 => Some(LspDidNotRun::TimedOut),
            None => None,
        };
        if did_not_run.is_none() {
            let server_version = version.clone().unwrap_or_else(|| "unknown".into());
            for file in &finished_files {
                if skipped_files.contains(file.as_str()) {
                    continue;
                }
                file_enrichments
                    .entry(file.clone())
                    .or_insert_with(|| LspFileEnrichment {
                        server_binary: effective_spec.binary.to_string(),
                        server_version: server_version.clone(),
                        binary_path: binary_path.path().to_path_buf(),
                        edges: Vec::new(),
                        resolved_site_keys: Vec::new(),
                    });
            }
        }
        report.servers.push(LspServerStatus {
            version,
            ran: did_not_run.is_none(),
            did_not_run,
            files_finished: finished_files.len(),
            edges_added: edges_for_server,
            ..status
        });
        let _ = client.shutdown();
    }

    // Record per-file edges and resolved site keys before mutating `resolution`.
    for (index, decided) in &decisions {
        let Some(site) = resolution.unresolved.get(*index) else {
            continue;
        };
        let Some(entry) = file_enrichments.get_mut(&site.source_file) else {
            continue;
        };
        if let Some(site_key) = site_keys.get(*index) {
            entry.resolved_site_keys.push(site_key.clone());
        }
        let decided_arc = Arc::new(decided.clone());
        let details = match decided {
            Resolution::LanguageServer {
                server,
                server_version,
                ..
            }
            | Resolution::LanguageServerDispatch {
                server,
                server_version,
                ..
            } => Some(lsp_edge_details(server, server_version)),
            _ => None,
        };
        match decided {
            Resolution::LanguageServer {
                target_symbol,
                target_file,
                ..
            } => {
                entry.edges.push(ResolvedEdge::resolved(
                    site.source_file.clone(),
                    target_file.clone(),
                    site.source_symbol.clone(),
                    target_symbol.clone(),
                    EdgeKind::Calls,
                    decided_arc,
                    details,
                ));
            }
            Resolution::LanguageServerDispatch { candidates, .. } => {
                for (target_file, target_symbol) in candidates.iter() {
                    entry.edges.push(ResolvedEdge::resolved(
                        site.source_file.clone(),
                        target_file.clone(),
                        site.source_symbol.clone(),
                        target_symbol.clone(),
                        EdgeKind::Calls,
                        Arc::clone(&decided_arc),
                        details.clone(),
                    ));
                }
            }
            _ => {}
        }
    }

    let edges_added = apply_language_server_resolutions(resolution, &decisions);
    report.edges_added = edges_added;
    report.sites_resolved = decisions.len();
    report.sites_left_unresolved = resolution.unresolved.len();
    LspEnrichmentOutcome {
        report,
        file_enrichments,
    }
}

/// The language server `name` names on `path_var` (the `PATH` value), through
/// the one resolver every process boundary in the workspace uses,
/// `dc_proc::resolve_outside`.
///
/// The pass runs in the environment of whoever asked for `--lsp`, often an
/// agent's, where a PATH entry can name a directory inside the repository
/// being built. A server there is repository content, not a program to start,
/// so a candidate inside `repo_root`, a link chain through it, or one found
/// through an empty or relative entry (which names the directory the build
/// runs in) is refused. Not found is [`LspDidNotRun::MissingBinary`]; refused
/// is [`LspDidNotRun::RefusedBinary`], so a refusal never reads as an absent
/// install.
fn which_binary(
    name: &str,
    path_var: Option<&std::ffi::OsStr>,
    repo_root: &Path,
) -> Result<subprocess::Resolved, LspDidNotRun> {
    match subprocess::resolve_outside(std::ffi::OsStr::new(name), path_var, repo_root) {
        Ok(resolved) => Ok(resolved),
        Err(subprocess::Failure::Spawn { error, .. })
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            Err(LspDidNotRun::MissingBinary)
        }
        Err(failure) => Err(LspDidNotRun::RefusedBinary(failure.to_string())),
    }
}

/// What the reader thread hands back: a decoded frame, or why it stopped.
enum Incoming {
    Message(Value),
    Failed(LspDidNotRun),
    Eof,
}

/// A language server session.
///
/// Every wait here is bounded. Reads and writes happen on threads of their
/// own, and the caller only ever waits on a channel with `recv_timeout`: a
/// blocking `read_line` on the calling thread never returns from a server that
/// has gone quiet, which is how the per-request and per-pass budgets used to be
/// checked only between reads and never during one. On expiry the session is
/// killed, which closes the pipes and ends both threads.
struct LspClient<'cancel> {
    session: Session,
    incoming: Receiver<Incoming>,
    outgoing: Option<SyncSender<Vec<u8>>>,
    next_id: u64,
    server_version: Option<String>,
    deadline: Instant,
    /// How long one request waits for its reply before the session is killed.
    request_budget: Duration,
    open_files: BTreeSet<String>,
    repo_root: PathBuf,
    /// The pass's cancel flag, which ends the wait for a failed server's
    /// stderr. `None` for a session nobody cancels.
    cancel: Option<&'cancel AtomicBool>,
}

/// How a session differs from the build pass's. The default is the build
/// pass: [`LSP_REQUEST_BUDGET`], no server options, no status notifications.
#[derive(Debug, Clone)]
pub struct LspSessionOptions {
    /// Per-request reply deadline, also bounding `initialize`.
    pub request_budget: Duration,
    /// Sent as `initializationOptions`, for a server that reads its settings
    /// there (rust-analyzer's `cargo.targetDir`, for one).
    pub initialization_options: Option<Value>,
    /// Declare `experimental/serverStatus`, so [`LspSession::wait_quiescent`]
    /// can tell a finished load from one still running.
    pub server_status: bool,
}

impl Default for LspSessionOptions {
    fn default() -> Self {
        Self {
            request_budget: LSP_REQUEST_BUDGET,
            initialization_options: None,
            server_status: false,
        }
    }
}

/// The question put to a server about the symbol at a position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspQuery {
    Definition,
    Implementation,
    /// Where an item is declared, as opposed to defined: for a trait
    /// implementation's method, the trait's own method.
    Declaration,
}

impl LspQuery {
    fn method(self) -> &'static str {
        match self {
            LspQuery::Definition => "textDocument/definition",
            LspQuery::Implementation => "textDocument/implementation",
            LspQuery::Declaration => "textDocument/declaration",
        }
    }
}

/// A server's answer to one [`LspQuery`]: the in-repository locations, and how
/// many it named that were dropped. An empty answer with `outside_repo > 0` is
/// "defined elsewhere"; an empty answer with neither is "no answer".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LspAnswer {
    pub locations: Vec<LspLocation>,
    pub undecodable: usize,
    pub outside_repo: usize,
}

/// What a server's last `experimental/serverStatus` said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspServerHealth {
    pub health: String,
    pub message: Option<String>,
}

/// One language-server session for a tool that asks about positions itself
/// rather than about the resolver's unresolved ledger. It is the build pass's
/// own client (same framing, caps, process-group kill), so there is one owner
/// of the wire protocol.
pub struct LspSession {
    client: LspClient<'static>,
}

impl LspSession {
    /// Start `binary` for `spec` in `repo_root` and complete the handshake
    /// within `deadline`.
    pub fn start(
        spec: &LspServerSpec,
        binary: &subprocess::Resolved,
        repo_root: &Path,
        deadline: Instant,
        options: &LspSessionOptions,
    ) -> Result<Self, LspDidNotRun> {
        LspClient::spawn_with(spec, binary, repo_root, deadline, options, None)
            .map(|client| Self { client })
    }

    /// The server's own `name version`, or `unknown`.
    pub fn server_version(&self) -> Option<&str> {
        self.client.server_version.as_deref()
    }

    /// False once any bound ended the session: a timeout, an exit, an
    /// oversized or malformed frame, or [`LspSession::shutdown`]. A JSON-RPC
    /// error reply to one request leaves it usable.
    pub fn is_usable(&self) -> bool {
        self.client.outgoing.is_some()
    }

    /// Block until the server reports `quiescent: true`, or `deadline`.
    /// Needs [`LspSessionOptions::server_status`].
    pub fn wait_quiescent(&mut self, deadline: Instant) -> Result<LspServerHealth, LspDidNotRun> {
        let deadline = deadline.min(self.client.deadline);
        loop {
            let message = self.client.read_message(deadline)?;
            if message.get("method").and_then(Value::as_str) != Some("experimental/serverStatus") {
                continue;
            }
            let params = message.get("params");
            if params
                .and_then(|p| p.get("quiescent"))
                .and_then(Value::as_bool)
                != Some(true)
            {
                continue;
            }
            let text = |key: &str| {
                params
                    .and_then(|p| p.get(key))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            };
            return Ok(LspServerHealth {
                health: text("health").unwrap_or_else(|| "unknown".into()),
                message: text("message"),
            });
        }
    }

    /// Ask `query` at the zero-based `line` and UTF-16 `character` of
    /// `relative`, whose text is `source`.
    pub fn query(
        &mut self,
        query: LspQuery,
        relative: &str,
        source: &str,
        line: u32,
        character: u32,
    ) -> Result<LspAnswer, LspDidNotRun> {
        let uri =
            uri_for_repo_file(&self.client.repo_root, relative).map_err(LspDidNotRun::Protocol)?;
        let (locations, drops) = self
            .client
            .locate(query, relative, &uri, source, line, character)?;
        Ok(LspAnswer {
            locations,
            undecodable: drops.undecodable,
            outside_repo: drops.outside_repo,
        })
    }

    /// End the session: `shutdown`, `exit`, then the process group.
    pub fn shutdown(&mut self) {
        let _ = self.client.shutdown();
    }
}

/// Where `name` is on `path_var`, refused when it is inside `repo_root` (see
/// [`which_binary`]), for a caller that starts a server through
/// [`LspSession`].
pub fn find_server_binary(
    name: &str,
    path_var: Option<&std::ffi::OsStr>,
    repo_root: &Path,
) -> Result<subprocess::Resolved, LspDidNotRun> {
    which_binary(name, path_var, repo_root)
}

/// One frame from `reader`: headers, then a body of at most
/// [`LSP_PAYLOAD_CAP`] bytes.
fn read_frame(reader: &mut impl BufRead) -> Incoming {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = Vec::new();
        let read = match reader
            .by_ref()
            .take(LSP_HEADER_LINE_CAP)
            .read_until(b'\n', &mut line)
        {
            Ok(read) => read,
            Err(error) => {
                return Incoming::Failed(LspDidNotRun::Protocol(format!(
                    "read header failed: {error}"
                )))
            }
        };
        if read == 0 {
            return Incoming::Eof;
        }
        if !line.ends_with(b"\n") {
            return Incoming::Failed(LspDidNotRun::Protocol(format!(
                "header line longer than {LSP_HEADER_LINE_CAP} bytes"
            )));
        }
        let text = String::from_utf8_lossy(&line);
        let trimmed = text.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed.strip_prefix("Content-Length:") {
            content_length = value.trim().parse().ok();
        }
    }
    let Some(length) = content_length else {
        return Incoming::Failed(LspDidNotRun::Protocol("missing Content-Length".into()));
    };
    if length > LSP_PAYLOAD_CAP {
        return Incoming::Failed(LspDidNotRun::OversizedPayload { bytes: length });
    }
    let mut body = vec![0u8; length];
    if let Err(error) = reader.read_exact(&mut body) {
        return Incoming::Failed(LspDidNotRun::Protocol(format!("read body failed: {error}")));
    }
    match serde_json::from_slice(&body) {
        Ok(value) => Incoming::Message(value),
        Err(error) => Incoming::Failed(LspDidNotRun::Protocol(format!("json failed: {error}"))),
    }
}

impl<'cancel> LspClient<'cancel> {
    /// A client nobody cancels, for the tests that drive one directly.
    #[cfg(all(test, unix))]
    fn spawn(
        spec: &LspServerSpec,
        binary: &subprocess::Resolved,
        repo_root: &Path,
        deadline: Instant,
    ) -> Result<Self, LspDidNotRun> {
        Self::spawn_with(
            spec,
            binary,
            repo_root,
            deadline,
            &LspSessionOptions::default(),
            None,
        )
    }

    fn spawn_with(
        spec: &LspServerSpec,
        binary: &subprocess::Resolved,
        repo_root: &Path,
        deadline: Instant,
        options: &LspSessionOptions,
        cancel: Option<&'cancel AtomicBool>,
    ) -> Result<Self, LspDidNotRun> {
        // The server runs as the file the lookup reached, under the name it
        // was looked up by: a rustup proxy started as `rustup` is not a server.
        let mut command = binary.command();
        command.args(spec.args).current_dir(repo_root);
        let spawn_budget = deadline.saturating_duration_since(Instant::now());
        let mut session = subprocess::spawn_session(&mut command, spawn_budget)
            .map_err(|error| LspDidNotRun::Protocol(format!("spawn {}: {error}", spec.binary)))?;
        let stdout = session
            .take_stdout()
            .ok_or_else(|| LspDidNotRun::Protocol("missing stdout".into()))?;
        let mut stdin = session
            .take_stdin()
            .ok_or_else(|| LspDidNotRun::Protocol("missing stdin".into()))?;

        // Bounded to a few frames: a server that stops reading backs the
        // writer up, and the caller's recv_timeout on the reply is what ends it.
        let (incoming_tx, incoming) = mpsc::sync_channel(16);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let frame = read_frame(&mut reader);
                let last = !matches!(frame, Incoming::Message(_));
                if incoming_tx.send(frame).is_err() || last {
                    return;
                }
            }
        });
        let (outgoing, outgoing_rx) = mpsc::sync_channel::<Vec<u8>>(16);
        thread::spawn(move || {
            for frame in outgoing_rx {
                if stdin
                    .write_all(&frame)
                    .and_then(|()| stdin.flush())
                    .is_err()
                {
                    return;
                }
            }
        });

        // Absolute, and canonical where it exists, so every URI sent names the
        // same spelling of the root a server reports back.
        let repo_root = match repo_root.canonicalize() {
            Ok(root) => root,
            Err(_) => std::path::absolute(repo_root).map_err(|error| {
                LspDidNotRun::Protocol(format!("repository root {}: {error}", repo_root.display()))
            })?,
        };
        let root_uri = file_uri(&repo_root).map_err(LspDidNotRun::Protocol)?;
        let mut client = Self {
            session,
            incoming,
            outgoing: Some(outgoing),
            next_id: 1,
            server_version: None,
            deadline,
            request_budget: options.request_budget,
            open_files: BTreeSet::new(),
            repo_root,
            cancel,
        };
        let mut capabilities = json!({
            "textDocument": {
                "definition": { "linkSupport": false },
                "implementation": { "linkSupport": false },
                "declaration": { "linkSupport": false }
            }
        });
        if options.server_status {
            capabilities["experimental"] = json!({ "serverStatusNotification": true });
        }
        let mut params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "capabilities": capabilities,
        });
        if let Some(initialization_options) = &options.initialization_options {
            params["initializationOptions"] = initialization_options.clone();
        }
        let init = client.request("initialize", params)?;
        if let Some(server_info) = init.get("serverInfo") {
            let name = server_info
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(spec.binary);
            let version = server_info
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            client.server_version = Some(format!("{name} {version}"));
        } else {
            client.server_version = Some("unknown".into());
        }
        client.notify("initialized", json!({}))?;
        Ok(client)
    }

    /// Ask where the symbol at `line`/`character` of `relative` is defined,
    /// retrying up to twice on transient per-request JSON-RPC errors (such as
    /// rust-analyzer's `ContentModified`) while the session remains healthy.
    /// Returns `Ok(None)` if the site still returned a JSON-RPC error after
    /// retries, or `Err` on a fatal session error.
    fn definition_with_retry(
        &mut self,
        relative: &str,
        uri: &str,
        source: &str,
        line: u32,
        character: u32,
    ) -> Result<Option<(Vec<LspLocation>, LocationDrops)>, LspDidNotRun> {
        for attempt in 0..3 {
            if attempt > 0 {
                if self.cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                    return Err(LspDidNotRun::Cancelled);
                }
                if Instant::now() >= self.deadline {
                    return Err(LspDidNotRun::TimedOut);
                }
                thread::sleep(Duration::from_millis(100));
            }
            match self.locate(LspQuery::Definition, relative, uri, source, line, character) {
                Ok(answer) => return Ok(Some(answer)),
                Err(LspDidNotRun::Protocol(_)) if self.outgoing.is_some() => continue,
                Err(reason) => return Err(reason),
            }
        }
        Ok(None)
    }

    /// Block until the server reports `experimental/serverStatus` with
    /// `quiescent: true`, checking cancellation and `memory_cap_bytes` on each
    /// poll slice.
    fn wait_quiescent_checked(
        &mut self,
        deadline: Instant,
        memory_cap_bytes: Option<u64>,
    ) -> Result<LspServerHealth, LspDidNotRun> {
        let deadline = deadline.min(self.deadline);
        loop {
            if self.cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                self.kill();
                return Err(LspDidNotRun::Cancelled);
            }
            self.check_memory_cap(memory_cap_bytes)?;
            let now = Instant::now();
            if now >= deadline {
                self.kill();
                return Err(LspDidNotRun::TimedOut);
            }
            let slice_deadline = (now + Duration::from_millis(250)).min(deadline);
            let message = match self
                .incoming
                .recv_timeout(slice_deadline.saturating_duration_since(Instant::now()))
            {
                Ok(Incoming::Message(value)) => value,
                Ok(Incoming::Failed(reason)) => {
                    self.kill();
                    return Err(reason);
                }
                Ok(Incoming::Eof) | Err(RecvTimeoutError::Disconnected) => {
                    return self.handle_eof();
                }
                Err(RecvTimeoutError::Timeout) => continue,
            };
            if message.get("method").and_then(Value::as_str) != Some("experimental/serverStatus") {
                continue;
            }
            let params = message.get("params");
            if params
                .and_then(|p| p.get("quiescent"))
                .and_then(Value::as_bool)
                != Some(true)
            {
                continue;
            }
            let text = |key: &str| {
                params
                    .and_then(|p| p.get(key))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            };
            return Ok(LspServerHealth {
                health: text("health").unwrap_or_else(|| "unknown".into()),
                message: text("message"),
            });
        }
    }

    /// Enforce `memory_cap_bytes` against the child process RSS, killing the
    /// session if exceeded.
    fn check_memory_cap(&mut self, memory_cap_bytes: Option<u64>) -> Result<(), LspDidNotRun> {
        let Some(limit_bytes) = memory_cap_bytes else {
            return Ok(());
        };
        if let Some(observed_bytes) = process_rss_bytes(self.session.id()) {
            if observed_bytes > limit_bytes {
                self.kill();
                return Err(LspDidNotRun::MemoryLimitExceeded {
                    limit_bytes,
                    observed_bytes,
                });
            }
        }
        Ok(())
    }

    fn locate(
        &mut self,
        query: LspQuery,
        relative: &str,
        uri: &str,
        source: &str,
        line: u32,
        character: u32,
    ) -> Result<(Vec<LspLocation>, LocationDrops), LspDidNotRun> {
        if !self.open_files.contains(relative) {
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": language_id_for(relative),
                        "version": 1,
                        "text": source,
                    }
                }),
            )?;
            self.open_files.insert(relative.to_string());
        }
        let result = self.request(
            query.method(),
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character }
            }),
        )?;
        Ok(parse_locations(&result, &self.repo_root))
    }

    fn shutdown(&mut self) -> Result<(), LspDidNotRun> {
        let _ = self.request("shutdown", json!(null));
        let _ = self.notify("exit", json!(null));
        // A polite exit gets a grace period, never an unbounded wait: a server
        // that ignores `exit` is killed with the rest of its process group.
        let grace = Instant::now() + LSP_EXIT_GRACE;
        while self.session.try_status().is_none() && Instant::now() < grace {
            thread::sleep(Duration::from_millis(10));
        }
        self.kill();
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, LspDidNotRun> {
        if Instant::now() >= self.deadline {
            self.kill();
            return Err(LspDidNotRun::TimedOut);
        }
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.write_message(&payload)?;
        let request_deadline = Instant::now()
            .checked_add(self.request_budget)
            .unwrap_or(self.deadline)
            .min(self.deadline);
        loop {
            if Instant::now() >= request_deadline {
                self.kill();
                return Err(LspDidNotRun::TimedOut);
            }
            let message = self.read_message(request_deadline)?;
            let message_id = message
                .get("id")
                .and_then(|value| value.as_u64().or_else(|| value.as_i64().map(|v| v as u64)));
            if message_id == Some(id) {
                if let Some(error) = message.get("error") {
                    return Err(LspDidNotRun::Protocol(error.to_string()));
                }
                return Ok(message.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), LspDidNotRun> {
        self.write_message(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
    }

    fn write_message(&mut self, payload: &Value) -> Result<(), LspDidNotRun> {
        let body = serde_json::to_vec(payload)
            .map_err(|error| LspDidNotRun::Protocol(format!("serialize failed: {error}")))?;
        if body.len() > LSP_PAYLOAD_CAP {
            return Err(LspDidNotRun::OversizedPayload { bytes: body.len() });
        }
        let mut frame = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        frame.extend_from_slice(&body);
        let Some(outgoing) = &self.outgoing else {
            return Err(LspDidNotRun::Protocol("the session is closed".into()));
        };
        // try_send, not send: a writer backed up behind a server that stopped
        // reading must not block this thread past the deadline.
        match outgoing.try_send(frame) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => {
                self.kill();
                Err(LspDidNotRun::TimedOut)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                Err(LspDidNotRun::Protocol("write to server failed".into()))
            }
        }
    }

    fn read_message(&mut self, request_deadline: Instant) -> Result<Value, LspDidNotRun> {
        let wait = request_deadline.saturating_duration_since(Instant::now());
        match self.incoming.recv_timeout(wait) {
            Ok(Incoming::Message(value)) => Ok(value),
            Ok(Incoming::Failed(reason)) => {
                self.kill();
                Err(reason)
            }
            Ok(Incoming::Eof) | Err(RecvTimeoutError::Disconnected) => self.handle_eof(),
            Err(RecvTimeoutError::Timeout) => {
                self.kill();
                Err(LspDidNotRun::TimedOut)
            }
        }
    }

    fn handle_eof<T>(&mut self) -> Result<T, LspDidNotRun> {
        let code = self.session.try_status().and_then(|status| status.code());
        self.kill();
        // After the kill, so the group is dead and the child reaped:
        // nothing holds the pipe and EOF is certain, and the wait ends
        // at it. The ceiling is generous, not a settle: it bounds only
        // a descendant that left the group, and a short one is shorter
        // than a drain thread can wait to be scheduled on a loaded host.
        // But it is a ceiling inside the caller's own deadline, never
        // time added to it, and the pass's cancel flag ends it. The
        // tail is read once; the readout and the JSON report both come
        // from this one value.
        let wait_until =
            (Instant::now() + subprocess::SESSION_STDERR_EOF_DEADLINE).min(self.deadline);
        let cancel = self.cancel;
        let tail = self.session.stderr_tail_until(wait_until, || {
            cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
        });
        let surfaced = surface_stderr_report(&tail);
        Err(LspDidNotRun::NonZeroExit {
            code,
            stderr: surfaced.text,
            stderr_complete: tail.complete,
            stderr_not_shown: surfaced.bytes_not_shown,
        })
    }

    fn kill(&mut self) {
        // Dropping the sender ends the writer thread once it is unblocked; the
        // kill closes the pipes, which unblocks both threads.
        self.outgoing = None;
        self.session.kill();
    }
}

impl Drop for LspClient<'_> {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Standard LSP `languageId` string for a source path.
pub fn language_id_for(path: &str) -> &'static str {
    if path.ends_with(".C") {
        return "cpp";
    }
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".rs") {
        "rust"
    } else if lower.ends_with(".go") {
        "go"
    } else if lower.ends_with(".py") || lower.ends_with(".pyi") {
        "python"
    } else if lower.ends_with(".tsx") {
        "typescriptreact"
    } else if lower.ends_with(".jsx") {
        "javascriptreact"
    } else if lower.ends_with(".ts") || lower.ends_with(".mts") || lower.ends_with(".cts") {
        "typescript"
    } else if lower.ends_with(".c") || lower.ends_with(".h") {
        "c"
    } else if lower.ends_with(".cc")
        || lower.ends_with(".cpp")
        || lower.ends_with(".cxx")
        || lower.ends_with(".hh")
        || lower.ends_with(".hpp")
        || lower.ends_with(".hxx")
        || lower.ends_with(".metal")
    {
        "cpp"
    } else if lower.ends_with(".m") {
        "objective-c"
    } else if lower.ends_with(".mm") {
        "objective-cpp"
    } else if lower.ends_with(".cu") || lower.ends_with(".cuh") {
        "cuda-cpp"
    } else if lower.ends_with(".java") {
        "java"
    } else if lower.ends_with(".kt") || lower.ends_with(".kts") {
        "kotlin"
    } else if lower.ends_with(".cs") {
        "csharp"
    } else if lower.ends_with(".rb") || lower.ends_with(".rake") {
        "ruby"
    } else if lower.ends_with(".swift") {
        "swift"
    } else {
        "javascript"
    }
}

/// RFC 3986 percent-encoding of a path's bytes: every byte outside the
/// unreserved set and `/` becomes `%XX`. A space, `#`, `?` or `%` written raw
/// would end the path or start an escape in the server's parser, and a
/// non-ASCII name is not a valid URI character at all.
fn percent_encode_path(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

/// The inverse of [`percent_encode_path`], for any encoder's output: `%XX` in
/// either case becomes its byte and every other byte is kept. A `%` not
/// followed by two hex digits is `None`, never a guess.
fn percent_decode(text: &str) -> Option<Vec<u8>> {
    fn hex(digit: u8) -> Option<u8> {
        match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            b'A'..=b'F' => Some(digit - b'A' + 10),
            _ => None,
        }
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let high = hex(*bytes.get(at + 1)?)?;
            let low = hex(*bytes.get(at + 2)?)?;
            out.push(high << 4 | low);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    Some(out)
}

/// The `file:` URI of an absolute path. `Err` says why the path has none.
#[cfg(unix)]
fn file_uri(path: &Path) -> Result<String, String> {
    use std::os::unix::ffi::OsStrExt;
    if !path.is_absolute() {
        return Err(format!("{} is not absolute", path.display()));
    }
    Ok(format!(
        "file://{}",
        percent_encode_path(path.as_os_str().as_bytes())
    ))
}

/// The `file:` URI of an absolute drive path: `C:\a b\x.rs` is
/// `file:///C:/a%20b/x.rs`. A UNC or device path is refused rather than
/// spelled as something a server would read as another file.
#[cfg(windows)]
fn file_uri(path: &Path) -> Result<String, String> {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let mut out = String::from("file:///");
    match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                out.push(char::from(letter));
                out.push(':');
            }
            _ => return Err(format!("{} has no drive letter", path.display())),
        },
        _ => return Err(format!("{} is not an absolute drive path", path.display())),
    }
    let mut wrote_segment = false;
    for component in components {
        match component {
            Component::RootDir => {}
            Component::Normal(part) => {
                let part = part
                    .to_str()
                    .ok_or_else(|| format!("{} is not Unicode", path.display()))?;
                out.push('/');
                out.push_str(&percent_encode_path(part.as_bytes()));
                wrote_segment = true;
            }
            _ => return Err(format!("{} is not a plain absolute path", path.display())),
        }
    }
    if !wrote_segment {
        out.push('/');
    }
    Ok(out)
}

#[cfg(not(any(unix, windows)))]
fn file_uri(path: &Path) -> Result<String, String> {
    Err(format!(
        "{}: no file URI form is defined for this host",
        path.display()
    ))
}

/// The URI a server is told for the repository file `relative`.
///
/// `relative` must name a file *inside* `repo_root`: one or more `/`-separated
/// plain components. `..`, `.`, an empty component (which an absolute path
/// starts with), `\` and `:` (a drive or stream on Windows) are refused, so no
/// spelling of a repository-relative name opens a file outside the root.
fn uri_for_repo_file(repo_root: &Path, relative: &str) -> Result<String, String> {
    let plain =
        |part: &str| !part.is_empty() && part != "." && part != ".." && !part.contains(['\\', ':']);
    if !relative.split('/').all(plain) {
        return Err(format!(
            "{relative:?} is not a plain repository-relative path"
        ));
    }
    file_uri(&repo_root.join(relative))
}

/// The path a `file:` URI names, decoded. An authority other than empty or
/// `localhost` is another machine's file, so outside the repository; a query,
/// a fragment, a bad escape or a NUL is not a path at all.
fn path_from_file_uri(uri: &str) -> Result<PathBuf, LocationDrop> {
    const SCHEME: &str = "file://";
    let rest = match uri.get(..SCHEME.len()) {
        Some(scheme) if scheme.eq_ignore_ascii_case(SCHEME) => &uri[SCHEME.len()..],
        _ => return Err(LocationDrop::Undecodable),
    };
    let path_start = rest.find('/').ok_or(LocationDrop::Undecodable)?;
    let authority = &rest[..path_start];
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return Err(LocationDrop::OutsideRepo);
    }
    let encoded = &rest[path_start..];
    if encoded.contains(['?', '#']) {
        return Err(LocationDrop::Undecodable);
    }
    let bytes = percent_decode(encoded).ok_or(LocationDrop::Undecodable)?;
    if bytes.contains(&0) {
        return Err(LocationDrop::Undecodable);
    }
    native_path(bytes)
}

#[cfg(unix)]
fn native_path(bytes: Vec<u8>) -> Result<PathBuf, LocationDrop> {
    use std::os::unix::ffi::OsStringExt;
    Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// `/C:/a/b` is `C:\a\b`. A path with no drive letter names no file this
/// host can open by it.
#[cfg(windows)]
fn native_path(bytes: Vec<u8>) -> Result<PathBuf, LocationDrop> {
    let text = String::from_utf8(bytes).map_err(|_| LocationDrop::Undecodable)?;
    let drive = text.as_bytes();
    if drive.len() < 3 || drive[0] != b'/' || !drive[1].is_ascii_alphabetic() || drive[2] != b':' {
        return Err(LocationDrop::Undecodable);
    }
    Ok(PathBuf::from(text[1..].replace('/', "\\")))
}

#[cfg(not(any(unix, windows)))]
fn native_path(_bytes: Vec<u8>) -> Result<PathBuf, LocationDrop> {
    Err(LocationDrop::Undecodable)
}

/// `\\?\C:\a` and `C:\a` are one place, but `Path::strip_prefix` compares
/// their prefixes as different. A path without a verbatim drive prefix, and
/// every path off Windows, is returned unchanged.
fn without_verbatim_prefix(path: &Path) -> PathBuf {
    if cfg!(windows) {
        if let Some(rest) = path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
            let bytes = rest.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                return PathBuf::from(rest);
            }
        }
    }
    path.to_path_buf()
}

/// The repository-relative name of the file a server's URI names.
///
/// The URI is percent-decoded first: a server answers with an encoded URI, so
/// `file:///…/my%20code/a.rs` used to fail both the canonicalise and the
/// prefix strip, and every definition under a root with a space was dropped
/// while the pass reported it ran. A file that exists is compared by its
/// canonical path against the canonical root, so a link out of the repository
/// stays outside it; one that does not is compared lexically, and a `..` that
/// survives the strip is outside.
fn repo_relative_from_uri(repo_root: &Path, uri: &str) -> Result<String, LocationDrop> {
    let absolute = path_from_file_uri(uri)?;
    if !absolute.is_absolute() {
        return Err(LocationDrop::Undecodable);
    }
    let canonical_root = repo_root.canonicalize().ok();
    let relative = match absolute.canonicalize() {
        Ok(canonical) => {
            let root = canonical_root.as_deref().unwrap_or(repo_root);
            canonical.strip_prefix(root).ok().map(Path::to_path_buf)
        }
        Err(_) => {
            // The URI names the plain `C:\..` spelling while a canonical root
            // is `\\?\C:\..`; `strip_prefix` treats those prefixes as different.
            let absolute = without_verbatim_prefix(&absolute);
            [Some(repo_root), canonical_root.as_deref()]
                .into_iter()
                .flatten()
                .find_map(|root| {
                    absolute
                        .strip_prefix(without_verbatim_prefix(root))
                        .ok()
                        .map(Path::to_path_buf)
                })
        }
    }
    .ok_or(LocationDrop::OutsideRepo)?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(part) => {
                parts.push(part.to_str().ok_or(LocationDrop::Undecodable)?)
            }
            _ => return Err(LocationDrop::OutsideRepo),
        }
    }
    if parts.is_empty() {
        return Err(LocationDrop::OutsideRepo);
    }
    Ok(parts.join("/"))
}

/// The in-repository locations of a definition answer, and a count of every
/// location dropped and why.
fn parse_locations(value: &Value, repo_root: &Path) -> (Vec<LspLocation>, LocationDrops) {
    let items: &[Value] = match value {
        Value::Object(_) => std::slice::from_ref(value),
        Value::Array(items) => items,
        _ => &[],
    };
    let mut out = Vec::new();
    let mut drops = LocationDrops::default();
    for item in items {
        match location_from_value(item, repo_root) {
            Ok(location) => out.push(location),
            Err(drop) => drops.count(drop),
        }
    }
    (out, drops)
}

fn location_from_value(value: &Value, repo_root: &Path) -> Result<LspLocation, LocationDrop> {
    let uri = value
        .get("targetUri")
        .or_else(|| value.get("uri"))
        .and_then(Value::as_str)
        .ok_or(LocationDrop::Undecodable)?;
    // Targets outside the repository are dropped — never a UniqueGlobal.
    let file = repo_relative_from_uri(repo_root, uri)?;
    let start = value
        .get("targetSelectionRange")
        .or_else(|| value.get("targetRange"))
        .or_else(|| value.get("range"))
        .and_then(|range| range.get("start"))
        .ok_or(LocationDrop::Undecodable)?;
    let coordinate = |key: &str| {
        start
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(LocationDrop::Undecodable)
    };
    Ok(LspLocation {
        file,
        line: coordinate("line")?,
        character: coordinate("character")?,
    })
}

/// URI and position handling, on every host: none of these start a server.
#[cfg(test)]
mod uris_and_positions {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A fresh directory under the system temp dir, removed on drop.
    pub(super) struct Scratch(pub(super) PathBuf);

    impl Scratch {
        pub(super) fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "devmap-lsp-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn site(callee: &str, receiver: Option<&str>, start: usize, end: usize) -> UnresolvedReference {
        UnresolvedReference {
            source_file: "main.rs".into(),
            source_symbol: "main".into(),
            callee_name: callee.into(),
            kind: UnresolvedKind::Call,
            resolution: std::sync::Arc::new(Resolution::Unresolved {
                reason: String::new(),
            }),
            class: crate::model::UnresolvedClass::Unresolved,
            receiver: receiver.map(str::to_string),
            site: Some(crate::model::SiteBytes { start, end }),
        }
    }

    #[test]
    fn every_byte_survives_percent_encoding() {
        let all: Vec<u8> = (0..=255).collect();
        let encoded = percent_encode_path(&all);
        assert!(
            encoded.bytes().all(|byte| byte.is_ascii_graphic()),
            "{encoded}"
        );
        assert!(!encoded.contains([' ', '#', '?']), "{encoded}");
        assert_eq!(percent_decode(&encoded).as_deref(), Some(all.as_slice()));
        assert_eq!(percent_decode("a%2fb%2Fc").as_deref(), Some(&b"a/b/c"[..]));
    }

    #[test]
    fn a_broken_escape_is_refused_not_guessed() {
        for text in ["%", "a%2", "%zz", "%2g", "%%41"] {
            assert_eq!(percent_decode(text), None, "{text:?}");
        }
    }

    /// Acceptance: outbound URIs percent-encode the path and stay inside the
    /// repository. A space and a `#` are encoded; `..` and every other
    /// spelling that leaves the root is refused. No server is started.
    #[test]
    fn outbound_uris_encode_space_and_hash_and_refuse_dot_dot() {
        let scratch = Scratch::new("outbound");
        let root = scratch.0.join("my code #1");
        let root_uri = file_uri(&root).unwrap();
        let uri = uri_for_repo_file(&root, "src/a b#c.rs").unwrap();
        assert!(!uri.contains([' ', '#']), "unencoded: {uri}");
        assert!(uri.contains("my%20code%20%231/src/a%20b%23c.rs"), "{uri}");
        assert!(
            uri.starts_with(&format!("{root_uri}/")),
            "{uri} leaves {root_uri}"
        );
        for escaping in [
            "..",
            "../x.rs",
            "src/../../x.rs",
            "src/./x.rs",
            "/etc/passwd",
            "src//x.rs",
            "",
            "C:/x.rs",
            "src\\..\\x.rs",
        ] {
            assert!(
                uri_for_repo_file(&root, escaping).is_err(),
                "{escaping:?} was given a URI"
            );
        }
    }

    /// Acceptance: `repo_relative_from_uri(root, uri_for_repo_file(root,
    /// rel)) == rel` with a space, `#`, `%` and non-ASCII in both the root and
    /// the name, for files that exist (canonical comparison) and files that
    /// do not (lexical comparison).
    #[test]
    fn a_repository_file_round_trips_through_its_uri() {
        let scratch = Scratch::new("round-trip");
        let root = scratch.0.join("my code #1 100% café");
        let names = [
            "src/a b.rs",
            "src/hash#tag.rs",
            "src/50%.rs",
            "src/%41.rs",
            "src/naïve/日本.rs",
            "plain.rs",
        ];
        for name in names {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "fn x() {}\n").unwrap();
        }
        let canonical = root.canonicalize().unwrap();
        for name in names.iter().copied().chain(["src/not written.rs"]) {
            for root in [&root, &canonical] {
                let uri = uri_for_repo_file(root, name).unwrap();
                assert_eq!(
                    repo_relative_from_uri(root, &uri).as_deref(),
                    Ok(name),
                    "{uri}"
                );
            }
        }
    }

    /// Acceptance: a server's `%20` answer resolves inside a root with a
    /// space. Spelled the way a server would, lower-case escapes included,
    /// rather than through this module's own encoder.
    #[cfg(unix)]
    #[test]
    fn a_server_answer_with_percent_20_resolves_inside_a_root_with_a_space() {
        let scratch = Scratch::new("percent-20");
        let root = scratch.0.join("my code");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a b.rs"), "fn x() {}\n").unwrap();
        let spelled = format!("file://{}", root.join("src/a b.rs").display())
            .replace(' ', "%20")
            .replace("src", "%73rc");
        assert_eq!(
            repo_relative_from_uri(&root, &spelled).as_deref(),
            Ok("src/a b.rs")
        );
        let localhost = spelled.replacen("file://", "file://localhost", 1);
        assert_eq!(
            repo_relative_from_uri(&root, &localhost).as_deref(),
            Ok("src/a b.rs")
        );
    }

    /// The report must be able to tell an answer it could not read from one
    /// that pointed outside the repository.
    #[cfg(unix)]
    #[test]
    fn a_dropped_location_says_whether_it_was_undecodable_or_outside() {
        let scratch = Scratch::new("drops");
        let root = scratch.0.join("my code");
        std::fs::create_dir_all(&root).unwrap();
        let root_text = root.display().to_string().replace(' ', "%20");
        for (uri, expected) in [
            ("file:///etc/hosts".to_string(), LocationDrop::OutsideRepo),
            (
                "file://elsewhere/x.rs".to_string(),
                LocationDrop::OutsideRepo,
            ),
            (
                format!("file://{root_text}/../x.rs"),
                LocationDrop::OutsideRepo,
            ),
            (format!("file://{root_text}"), LocationDrop::OutsideRepo),
            (
                format!("file://{root_text}/a%zz.rs"),
                LocationDrop::Undecodable,
            ),
            (
                format!("file://{root_text}/a.rs#L3"),
                LocationDrop::Undecodable,
            ),
            (
                format!("file://{root_text}/a%00.rs"),
                LocationDrop::Undecodable,
            ),
            (
                "https://example.com/a.rs".to_string(),
                LocationDrop::Undecodable,
            ),
            ("file:relative.rs".to_string(), LocationDrop::Undecodable),
        ] {
            assert_eq!(repo_relative_from_uri(&root, &uri), Err(expected), "{uri}");
        }
        let answer = json!([
            { "uri": "file:///etc/hosts", "range": { "start": { "line": 0, "character": 0 } } },
            { "uri": "file:///a%zz", "range": { "start": { "line": 0, "character": 0 } } },
            { "uri": format!("file://{root_text}/b.rs") },
            { "uri": format!("file://{root_text}/b.rs"),
              "range": { "start": { "line": 2, "character": 4 } } },
        ]);
        let (locations, drops) = parse_locations(&answer, &root);
        assert_eq!(
            locations,
            vec![LspLocation {
                file: "b.rs".into(),
                line: 2,
                character: 4
            }]
        );
        assert_eq!(
            drops,
            LocationDrops {
                undecodable: 2,
                outside_repo: 1
            }
        );
        let status = LspServerStatus {
            binary: "x".into(),
            ran: true,
            locations_undecodable: drops.undecodable,
            locations_outside_repo: drops.outside_repo,
            ..LspServerStatus::default()
        };
        let lines = LspPassReport {
            servers: vec![status],
            ..LspPassReport::default()
        }
        .status_lines();
        assert!(
            lines
                .iter()
                .any(|line| line.contains("2 location(s) as undecodable and 1 as outside")),
            "{lines:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_path_is_a_three_slash_uri_and_back() {
        let path = Path::new(r"C:\my code\a#b.rs");
        assert_eq!(file_uri(path).unwrap(), "file:///C:/my%20code/a%23b.rs");
        assert_eq!(
            path_from_file_uri("file:///C:/my%20code/a%23b.rs").unwrap(),
            PathBuf::from(r"C:\my code\a#b.rs")
        );
        assert_eq!(
            path_from_file_uri("file:///c%3A/my%20code/x.rs").unwrap(),
            PathBuf::from(r"c:\my code\x.rs")
        );
        // The old spelling was not a URI; it is refused, not misread.
        assert!(path_from_file_uri(r"file://C:\my code\x.rs").is_err());
    }

    /// The index answers what counting every byte before the site answered,
    /// at every byte of a source with multi-byte and astral characters.
    #[test]
    fn the_line_index_matches_a_prefix_scan() {
        let source = "fn a() {}\n// é 日本 🎉 x\n\n  b.run();\nlast";
        let index = LineIndex::new(source);
        for byte in 0..=source.len() + 2 {
            let mut at = byte.min(source.len());
            while !source.is_char_boundary(at) {
                at -= 1;
            }
            let prefix = &source[..at];
            let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32;
            let start = prefix.rfind('\n').map_or(0, |found| found + 1);
            let character = source[start..at].encode_utf16().count() as u32;
            assert_eq!(
                index.position(source, byte),
                (line, character),
                "byte {byte}"
            );
        }
    }

    /// Acceptance (engine-02, pure half): two same-name calls with different
    /// receivers in one function are asked about at their own positions, and
    /// at the callee's name rather than at the receiver.
    #[test]
    fn same_name_calls_are_asked_about_at_their_own_callee() {
        let source = "fn main() { a.run(); b.run(); run.run(); }";
        let a = source.find("a.run()").unwrap();
        let b = source.find("b.run()").unwrap();
        let r = source.find("run.run()").unwrap();
        let byte_a = query_byte(source, &site("run", Some("a"), a, a + 7)).unwrap();
        let byte_b = query_byte(source, &site("run", Some("b"), b, b + 7)).unwrap();
        let byte_r = query_byte(source, &site("run", Some("run"), r, r + 9)).unwrap();
        assert_eq!(byte_a, a + 2);
        assert_eq!(byte_b, b + 2);
        assert_eq!(byte_r, r + 4);
        // Not spelled in the span: its start. No locator, or one past the
        // source: no position at all.
        let with = "with Engine() as e:";
        assert_eq!(
            query_byte(with, &site("__enter__", Some("Engine"), 5, 13)),
            Some(5)
        );
        let mut bare = site("run", None, 0, 3);
        bare.site = None;
        assert_eq!(query_byte(source, &bare), None);
        assert_eq!(query_byte(source, &site("run", None, 500, 510)), None);
    }
}

#[cfg(all(test, unix))]
mod session_bounds {
    use super::*;

    fn spec(script: String) -> LspServerSpec {
        LspServerSpec {
            binary: "sh",
            args: Box::leak(
                vec!["-c", Box::leak(script.into_boxed_str()) as &str].into_boxed_slice(),
            ),
            extensions: &[".rs"],
        }
    }

    fn alive(pid: i32) -> bool {
        let mut probe = subprocess::session_command("kill");
        probe.args(["-0", &pid.to_string()]);
        let bounds = subprocess::Bounds {
            deadline: Duration::from_secs(5),
            stdout_cap: 1024,
            stderr_cap: 1024,
        };
        subprocess::run_bounded(&mut probe, bounds).is_ok_and(|done| done.status.success())
    }

    /// A server that reads everything and never answers. The request budget
    /// used to be checked only between blocking reads, so this hung the pass
    /// forever; it must now end at the deadline, with the server's own child
    /// killed along with it.
    #[test]
    fn a_silent_server_times_out_at_the_deadline_and_takes_its_children_with_it() {
        let dir = std::env::temp_dir().join(format!("lsp-silent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("child.pid");
        let script = format!(
            "sleep 1000 & echo $! > {}; cat > /dev/null",
            pidfile.display()
        );
        let started = Instant::now();
        let deadline = started + Duration::from_secs(2);
        let result = LspClient::spawn(
            &spec(script),
            &subprocess::Resolved::as_given("sh"),
            &dir,
            deadline,
        );
        let elapsed = started.elapsed();
        assert!(
            matches!(result, Err(LspDidNotRun::TimedOut)),
            "a silent server must time out, got {:?}",
            result.err()
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "took {elapsed:?} against a 2s deadline"
        );
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let reaped_by = Instant::now() + Duration::from_secs(2);
        while alive(pid) && Instant::now() < reaped_by {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(pid), "the server's child {pid} outlived the kill");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Bytes with no newline used to grow one header String without bound.
    #[test]
    fn an_endless_header_line_is_refused_not_buffered() {
        let script = "while :; do printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'; done".to_string();
        let started = Instant::now();
        let result = LspClient::spawn(
            &spec(script),
            &subprocess::Resolved::as_given("sh"),
            &std::env::temp_dir(),
            started + Duration::from_secs(20),
        );
        match result {
            Err(LspDidNotRun::Protocol(reason)) => {
                assert!(reason.contains("header line longer"), "{reason}")
            }
            other => panic!("expected a header-cap refusal, got {:?}", other.err()),
        }
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A header promising a body, then one byte and silence. The read of the
    /// body must end at the deadline, not wait for the other 99 bytes.
    #[test]
    fn a_server_that_stalls_mid_body_times_out_at_the_deadline() {
        let script = "printf 'Content-Length: 100\\r\\n\\r\\n{'; cat > /dev/null".to_string();
        let started = Instant::now();
        let result = LspClient::spawn(
            &spec(script),
            &subprocess::Resolved::as_given("sh"),
            &std::env::temp_dir(),
            started + Duration::from_secs(1),
        );
        assert!(
            matches!(result, Err(LspDidNotRun::TimedOut)),
            "a stalled body must time out, got {:?}",
            result.err()
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?} against a 1s deadline",
            started.elapsed()
        );
    }

    /// Answers `initialize`, then ignores `shutdown` and `exit`, with a
    /// background child holding its pipes. Shutdown must still return, and
    /// the background child must die with the group.
    #[test]
    fn a_server_that_ignores_exit_is_killed_with_its_children() {
        let dir = std::env::temp_dir().join(format!("lsp-ignores-exit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("child.pid");
        let script = format!(
            "sleep 1000 & echo $! > {}; \
             printf 'Content-Length: 36\\r\\n\\r\\n{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}'; \
             cat > /dev/null",
            pidfile.display()
        );
        let mut client = LspClient::spawn(
            &spec(script),
            &subprocess::Resolved::as_given("sh"),
            &dir,
            Instant::now() + Duration::from_secs(2),
        )
        .unwrap_or_else(|e| panic!("initialize was answered: {e:?}"));
        let started = Instant::now();
        client.shutdown().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "shutdown took {:?}",
            started.elapsed()
        );
        drop(client);
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let reaped_by = Instant::now() + Duration::from_secs(2);
        while alive(pid) && Instant::now() < reaped_by {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !alive(pid),
            "the server's background child {pid} outlived it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// AUDIT X12: a server that stops reading while the client keeps writing
    /// cannot wedge the client. The Python held its write lock across a
    /// blocking pipe write, and the reader thread needed that lock to drain
    /// the server's replies, so a full pipe deadlocked both. Here a server
    /// answers `initialize` and then never reads stdin again; the client's
    /// writes must end in `TimedOut`, not block. The loop runs on its own
    /// thread so a regression fails after ten seconds instead of hanging the
    /// suite.
    #[test]
    fn x12_a_server_that_stops_reading_cannot_wedge_the_client_writes() {
        let dir = std::env::temp_dir().join(format!("lsp-x12-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("server.pid");
        // `exec` keeps the shell's pid for the sleeping server, so the pid file
        // names the process the client must have killed.
        let script = format!(
            "echo $$ > {}; printf 'Content-Length: 36\\r\\n\\r\\n{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{}}}}'; exec sleep 60",
            pidfile.display()
        );
        let (done, outcome) = mpsc::channel();
        let (release, hold) = mpsc::channel::<()>();
        thread::spawn(move || {
            let started = Instant::now();
            let mut client = LspClient::spawn(
                &spec(script),
                &subprocess::Resolved::as_given("sh"),
                &std::env::temp_dir(),
                started + Duration::from_secs(5),
            )
            .unwrap_or_else(|e| panic!("initialize was answered: {e:?}"));
            // 200 frames of 200 KB against a 64 KB pipe and a 16-frame queue.
            let filler = "A".repeat(200_000);
            let result = (0..200).try_for_each(|_| {
                client.notify("textDocument/didChange", json!({ "text": filler }))
            });
            let _ = done.send((result, started.elapsed()));
            // Held until the assertions below have looked at the server:
            // dropping the client reaps it too, which would hide a write path
            // that gave up without killing anything.
            let _ = hold.recv_timeout(Duration::from_secs(20));
            drop(client);
        });
        let (result, elapsed) = outcome
            .recv_timeout(Duration::from_secs(10))
            .expect("the client blocked writing to a server that stopped reading");
        assert!(
            matches!(result, Err(LspDidNotRun::TimedOut)),
            "a backed-up writer must end the session as TimedOut, got {result:?}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "took {elapsed:?} against a 5s deadline"
        );
        // Ending the session is the kill, not just the error: a server left
        // alive behind a refused write is a leaked process per wedged session.
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let reaped_by = Instant::now() + Duration::from_secs(2);
        while alive(pid) && Instant::now() < reaped_by {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !alive(pid),
            "the server {pid} that stopped reading outlived the session that gave up on it"
        );
        drop(release);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The payload cap is exact: a frame body of `LSP_PAYLOAD_CAP` bytes is
    /// sent, one byte more is refused with its size. Pinned beside X12 because
    /// the same `write_message` guard decides which writes ever reach the
    /// bounded queue.
    #[test]
    fn x12_the_payload_cap_admits_exactly_the_cap_and_refuses_one_byte_more() {
        let script = "printf 'Content-Length: 36\\r\\n\\r\\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}'; exec sleep 60"
            .to_string();
        let mut client = LspClient::spawn(
            &spec(script),
            &subprocess::Resolved::as_given("sh"),
            &std::env::temp_dir(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap_or_else(|e| panic!("initialize was answered: {e:?}"));
        let message =
            |text: &str| json!({ "jsonrpc": "2.0", "method": "m", "params": { "text": text } });
        let framing = serde_json::to_vec(&message("")).unwrap().len();
        let at_cap = "A".repeat(LSP_PAYLOAD_CAP - framing);
        assert!(
            client.write_message(&message(&at_cap)).is_ok(),
            "a body of exactly the cap must be sent"
        );
        let over_cap = "A".repeat(LSP_PAYLOAD_CAP - framing + 1);
        assert!(
            matches!(
                client.write_message(&message(&over_cap)),
                Err(LspDidNotRun::OversizedPayload { bytes }) if bytes == LSP_PAYLOAD_CAP + 1
            ),
            "one byte over the cap must be refused with its size"
        );
        client.kill();
    }

    /// A language server in `sh`: answers `initialize` and `shutdown` with
    /// `null`, appends `line:character` of every definition request to `$1`,
    /// and answers each with one location in the URI `$2`, at line 0
    /// character 3. Bodies are read with `dd bs=1`, which never reads past
    /// the frame the way a buffered `head -c` can.
    pub(super) const FAKE_SERVER: &str = r#"#!/bin/sh
log="$1"
answer="$2"
while :; do
  len=""
  while IFS= read -r line; do
    line=$(printf '%s' "$line" | tr -d '\r')
    [ -z "$line" ] && break
    case "$line" in
      Content-Length:*) len=$(printf '%s' "${line#Content-Length:}" | tr -d ' ') ;;
    esac
  done
  [ -z "$len" ] && exit 0
  body=$(dd bs=1 count="$len" 2>/dev/null)
  case "$body" in
    *'"method":"exit"'*) exit 0 ;;
  esac
  id=$(printf '%s' "$body" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$body" in
    *'"method":"textDocument/definition"'*)
      l=$(printf '%s' "$body" | sed -n 's/.*"line":\([0-9][0-9]*\).*/\1/p')
      c=$(printf '%s' "$body" | sed -n 's/.*"character":\([0-9][0-9]*\).*/\1/p')
      printf '%s:%s\n' "$l" "$c" >> "$log"
      result='[{"uri":"'"$answer"'","range":{"start":{"line":0,"character":3},"end":{"line":0,"character":9}}}]' ;;
    *'"method":"textDocument/implementation"'*)
      result='[{"uri":"'"$answer"'","range":{"start":{"line":5,"character":1},"end":{"line":5,"character":4}}},{"uri":"file:///nowhere/else.rs","range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}}]' ;;
    *) result='null' ;;
  esac
  resp='{"jsonrpc":"2.0","id":'"$id"',"result":'"$result"'}'
  printf 'Content-Length: %s\r\n\r\n%s' "$(printf '%s' "$resp" | wc -c | tr -d ' ')" "$resp"
done
"#;

    /// Run the whole pass against the executable `script` as the one server,
    /// with `cancel` as the caller's cancel flag.
    #[cfg(feature = "parse")]
    fn pass_against_a_server_script(
        name: &str,
        script: &str,
        cancel: &AtomicBool,
    ) -> LspPassReport {
        use std::os::unix::fs::PermissionsExt;

        let scratch = super::uris_and_positions::Scratch::new(name);
        let root = scratch.0.join("repo");
        let bin = scratch.0.join("bin");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let server = bin.join("dying-lsp");
        std::fs::write(&server, script).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();

        let source = "fn main() {\n    a.run();\n}\n";
        std::fs::write(root.join("main.rs"), source).unwrap();
        let extractions = [devmap_extract::extract_file("main.rs", source)];
        let mut resolver = crate::resolver::Resolver::new();
        resolver.index_extractions(&extractions);
        let mut resolution = resolver.resolve_all(&extractions).unwrap();
        let spec = LspServerSpec {
            binary: "dying-lsp",
            args: &[],
            extensions: &[".rs"],
        };
        let sources = BTreeMap::from([("main.rs".to_string(), source.to_string())]);
        enrich_with_servers(
            &[spec],
            Some(bin.as_os_str()),
            &root,
            &extractions,
            &sources,
            &mut resolution,
            cancel,
        )
    }

    /// Run the pass against a server that writes two lines to stderr, one
    /// carrying a credential, and exits 101 before answering anything: the
    /// report, and the credential the fixture planted in that stderr.
    #[cfg(feature = "parse")]
    fn report_for_a_server_that_dies_at_start_up(name: &str) -> (LspPassReport, String) {
        let token = format!("ghp_{}", "A1b2C3d4E5".repeat(4));
        assert!(
            dc_redact::contains_secret(&token),
            "the fixture token must be a shape the redactor knows"
        );
        let script = format!(
            "#!/bin/sh\n\
             echo 'error: failed to load workspace: toolchain missing' >&2\n\
             echo 'fetching https://x:{token}@example.com/repo.git' >&2\n\
             exit 101\n"
        );
        (
            pass_against_a_server_script(name, &script, &AtomicBool::new(false)),
            token,
        )
    }

    /// The caller's cancel flag ends the wait for a failed server's stderr. A
    /// descendant that left the server's process group (`perl` here, which
    /// ships with macOS and every CI image) holds the pipe for 8 s. The pass is
    /// cancelled once the server is running (it says so through a marker
    /// file), and the server exits only after that, so the cancel always lands
    /// while the pass is waiting on the server and never before it spawned
    /// (which would answer `Cancelled` instead). From the cancel, the pass
    /// must return about when the server exits, not when the descendant lets
    /// go of the pipe. Driven through the real `enrich_with_servers` path.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn cancelling_the_pass_ends_the_wait_for_a_descendants_stderr() {
        let signals = super::uris_and_positions::Scratch::new("cancel-wait-signals");
        let detached_marker = signals.0.join("detached");
        let started_marker = signals.0.join("started");
        let exit_marker = signals.0.join("exit");
        // The descendant writes `detached` once it has left the server's
        // process group, and the server reports itself started only then: a
        // server that exited first would have its group, the descendant still
        // in it, killed with it, and the pipe would close on its own. Each
        // wait is bounded (60 s) so a test that died part-way cannot leave the
        // server behind.
        let script = format!(
            "#!/bin/sh\n\
             perl -e 'use POSIX; POSIX::setsid(); open(my $f, \">\", $ARGV[0]) or die; close($f); \
             exec \"sleep\", \"8\"' '{detached}' >/dev/null &\n\
             i=0\n\
             while [ ! -e '{detached}' ] && [ \"$i\" -lt 1200 ]; do sleep 0.05; i=$((i + 1)); done\n\
             : > '{started}'\n\
             i=0\n\
             while [ ! -e '{exit}' ] && [ \"$i\" -lt 1200 ]; do sleep 0.05; i=$((i + 1)); done\n\
             exit 3\n",
            detached = detached_marker.display(),
            started = started_marker.display(),
            exit = exit_marker.display(),
        );
        let cancel = AtomicBool::new(false);
        let (report, cancelled_at) = std::thread::scope(|scope| {
            let canceller = scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(60);
                while !started_marker.exists() {
                    assert!(
                        Instant::now() < deadline,
                        "the server never started within 60 s"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                cancel.store(true, Ordering::Relaxed);
                let cancelled_at = Instant::now();
                std::fs::write(&exit_marker, b"").unwrap();
                cancelled_at
            });
            let report = pass_against_a_server_script("cancel-wait", &script, &cancel);
            (report, canceller.join().expect("the canceller"))
        });
        let elapsed = cancelled_at.elapsed();
        let reason = report.servers[0]
            .did_not_run
            .as_ref()
            .expect("the server exited");
        assert!(
            matches!(
                reason,
                LspDidNotRun::NonZeroExit {
                    stderr_complete: false,
                    ..
                }
            ),
            "{reason:?}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "a cancelled pass waited {elapsed:?} for a pipe it had been told to stop watching"
        );
    }

    /// A server that dies at start-up said why on stderr, and the pass used to
    /// throw that away (`rust-analyzer` failed with `non_zero_exit` and nothing
    /// else). The cause must reach the report, redacted and bounded.
    #[cfg(feature = "parse")]
    #[test]
    fn a_server_that_dies_at_start_up_reports_its_redacted_stderr() {
        let (report, token) = report_for_a_server_that_dies_at_start_up("stderr");
        let status = &report.servers[0];
        assert!(!status.ran, "{status:?}");
        let reason = status.did_not_run.as_ref().expect("the server died");
        assert_eq!(reason.label(), "non_zero_exit");
        let tail = reason.stderr_tail().expect("its stderr was kept");
        assert!(tail.contains("toolchain missing"), "{tail}");
        assert!(
            !tail.contains(&token),
            "a credential in the server's stderr must not be shown: {tail}"
        );
        assert_eq!(reason.stderr_complete(), Some(true), "{reason:?}");
        let lines = report.status_lines().join("\n");
        assert!(lines.contains("toolchain missing"), "{lines}");
        assert!(!lines.contains(&token), "{lines}");
        assert!(!lines.contains("stderr tail incomplete"), "{lines}");
    }

    /// The failure this guards was seen once in a loaded full-suite run: the
    /// server's stderr reached the JSON report and was missing from the
    /// readout of the next build, because the wait for the drain thread after
    /// the kill was 300 ms and a thread the host had not yet scheduled
    /// outlasted it. The delay here is that thread, made deterministic: it
    /// starts 1.5 s late, five times the old wait, and the report must still
    /// carry everything the server said.
    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn a_stderr_drain_thread_the_host_schedules_late_does_not_lose_the_servers_stderr() {
        let (report, token) = subprocess::test_hooks::with_stderr_drain_start_delay(
            Duration::from_millis(1500),
            || report_for_a_server_that_dies_at_start_up("stderr-late-drain"),
        );
        let reason = report.servers[0]
            .did_not_run
            .as_ref()
            .expect("the server died");
        assert_eq!(reason.label(), "non_zero_exit");
        let tail = reason
            .stderr_tail()
            .expect("the readout lost the stderr the child had already written");
        assert!(tail.contains("toolchain missing"), "{tail}");
        assert!(!tail.contains(&token), "{tail}");
        assert_eq!(reason.stderr_complete(), Some(true), "{reason:?}");
        let lines = report.status_lines().join("\n");
        assert!(lines.contains("toolchain missing"), "{lines}");
    }

    /// A server that stopped on a protocol error says which one, as a refused
    /// binary says where it was refused: the label `protocol` alone sent an
    /// operator to the source to learn whether a frame was malformed, a body
    /// unreadable or the pipe closed. (rust-analyzer on this repository ran
    /// 128 files, then `protocol`, and the readout could not say why.)
    #[test]
    fn a_protocol_failure_names_its_cause_in_the_readout() {
        let report = LspPassReport {
            servers: vec![LspServerStatus {
                binary: "rust-analyzer".into(),
                did_not_run: Some(LspDidNotRun::Protocol(
                    "json failed: EOF while parsing".into(),
                )),
                files_considered: 1007,
                files_finished: 128,
                ..LspServerStatus::default()
            }],
            ..LspPassReport::default()
        };
        let lines = report.status_lines().join("\n");
        assert!(lines.contains("did not run (protocol)"), "{lines}");
        assert!(
            lines.contains("lsp: rust-analyzer protocol: json failed: EOF while parsing"),
            "{lines}"
        );
    }

    /// A tail the wait gave up on says so, whether or not any text had arrived:
    /// an empty tail from a pipe that never closed is not "the server said
    /// nothing", and a complete empty tail is.
    #[test]
    fn an_incomplete_stderr_tail_is_named_in_the_readout() {
        let report_for = |stderr: Option<&str>, stderr_complete: bool| LspPassReport {
            servers: vec![LspServerStatus {
                binary: "dying-lsp".into(),
                did_not_run: Some(LspDidNotRun::NonZeroExit {
                    code: Some(101),
                    stderr: stderr.map(str::to_string),
                    stderr_complete,
                    stderr_not_shown: 0,
                }),
                ..LspServerStatus::default()
            }],
            ..LspPassReport::default()
        };

        let empty_and_cut_short = report_for(None, false).status_lines().join("\n");
        assert!(
            empty_and_cut_short.contains("stderr tail incomplete"),
            "{empty_and_cut_short}"
        );
        assert!(!empty_and_cut_short.contains("last stderr"));

        let some_and_cut_short = report_for(Some("half a thought"), false)
            .status_lines()
            .join("\n");
        assert!(
            some_and_cut_short.contains("half a thought"),
            "{some_and_cut_short}"
        );
        assert!(
            some_and_cut_short.contains("stderr tail incomplete"),
            "{some_and_cut_short}"
        );

        let said_nothing = report_for(None, true).status_lines().join("\n");
        assert!(!said_nothing.contains("incomplete"), "{said_nothing}");
        let said_it_all = report_for(Some("whole"), true).status_lines().join("\n");
        assert!(said_it_all.contains("whole"), "{said_it_all}");
        assert!(!said_it_all.contains("incomplete"), "{said_it_all}");
    }

    /// A tail that is all cut line has no text to show, and that must not read
    /// as a server that said nothing: the bytes it wrote that are not shown are
    /// counted, whether they were dropped to stay inside the cap or discarded
    /// as the cut first line. A silent server and a whole tail count none.
    #[test]
    fn what_a_tail_does_not_show_is_counted() {
        let long_line = subprocess::StderrTail {
            bytes: vec![b'x'; subprocess::SESSION_STDERR_TAIL_BYTES],
            dropped_bytes: 15_904,
            complete: true,
        };
        let surfaced = surface_stderr_report(&long_line);
        assert_eq!(surfaced.text, None);
        assert_eq!(surfaced.bytes_not_shown, 20_000);

        let cut_then_lines = subprocess::StderrTail {
            bytes: b"xxxx\nreal message\n".to_vec(),
            dropped_bytes: 100,
            complete: true,
        };
        let surfaced = surface_stderr_report(&cut_then_lines);
        assert_eq!(surfaced.text.as_deref(), Some("real message"));
        assert_eq!(surfaced.bytes_not_shown, 105);

        let silent = subprocess::StderrTail {
            bytes: Vec::new(),
            dropped_bytes: 0,
            complete: true,
        };
        assert_eq!(surface_stderr_report(&silent).bytes_not_shown, 0);
        let whole = subprocess::StderrTail {
            bytes: b"one\ntwo\n".to_vec(),
            dropped_bytes: 0,
            complete: true,
        };
        assert_eq!(surface_stderr_report(&whole).bytes_not_shown, 0);
    }

    /// The readout of a server whose stderr was not all shown says how much,
    /// with or without text, and a server that wrote nothing says nothing.
    #[test]
    fn the_readout_counts_the_stderr_bytes_it_does_not_show() {
        let report_for = |stderr: Option<&str>, stderr_not_shown: u64| LspPassReport {
            servers: vec![LspServerStatus {
                binary: "dying-lsp".into(),
                did_not_run: Some(LspDidNotRun::NonZeroExit {
                    code: Some(3),
                    stderr: stderr.map(str::to_string),
                    stderr_complete: true,
                    stderr_not_shown,
                }),
                ..LspServerStatus::default()
            }],
            ..LspPassReport::default()
        };
        let long_line = report_for(None, 20_000).status_lines().join("\n");
        assert!(
            long_line.contains("20000 byte(s) of its stderr"),
            "{long_line}"
        );
        let some_and_more = report_for(Some("tail"), 105).status_lines().join("\n");
        assert!(some_and_more.contains("tail"), "{some_and_more}");
        assert!(some_and_more.contains("105 byte(s)"), "{some_and_more}");
        let silent = report_for(None, 0).status_lines().join("\n");
        assert!(!silent.contains("byte(s)"), "{silent}");
    }

    /// The surfaced tail keeps whole lines only: bytes dropped to stay inside
    /// the cap can leave the first line cut mid-token, and a half token matches
    /// no credential shape.
    #[test]
    fn a_tail_that_dropped_bytes_loses_its_cut_first_line() {
        let cut = subprocess::StderrTail {
            bytes: b"A1b2C3d4E5A1b2C3d4E5\nreal message\n".to_vec(),
            dropped_bytes: 77,
            complete: true,
        };
        assert_eq!(surface_stderr(&cut).as_deref(), Some("real message"));
        let whole = subprocess::StderrTail {
            dropped_bytes: 0,
            ..cut.clone()
        };
        assert!(surface_stderr(&whole).unwrap().starts_with("A1b2C3d4E5"));
        let empty = subprocess::StderrTail {
            bytes: b"  \n".to_vec(),
            dropped_bytes: 0,
            complete: true,
        };
        assert_eq!(surface_stderr(&empty), None);
        // Invalid UTF-8 and one enormous line with no newline: neither panics,
        // and a cut-off single line leaves nothing to show.
        let binary = subprocess::StderrTail {
            bytes: b"ok \xff\xfe bad\n".to_vec(),
            dropped_bytes: 0,
            complete: true,
        };
        assert!(surface_stderr(&binary).unwrap().starts_with("ok "));
        let one_line = subprocess::StderrTail {
            bytes: vec![b'x'; subprocess::SESSION_STDERR_TAIL_BYTES],
            dropped_bytes: 1 << 20,
            complete: true,
        };
        assert_eq!(surface_stderr(&one_line), None);
        let controls = subprocess::StderrTail {
            bytes: b"bell\x07 and escape\x1b[31m red".to_vec(),
            dropped_bytes: 0,
            complete: true,
        };
        let shown = surface_stderr(&controls).unwrap();
        assert!(
            !shown.contains('\x07') && !shown.contains('\x1b'),
            "{shown:?}"
        );
    }

    /// Acceptance, end to end through the pass with a fake server: a
    /// repository in a directory named `my code`; two `run` calls on
    /// different receivers in one function are asked about at their own
    /// `run`, and the server's percent-encoded answer becomes an edge rather
    /// than a silent drop.
    #[cfg(feature = "parse")]
    #[test]
    fn a_fake_server_session_in_my_code_asks_each_site_and_reads_encoded_answers() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = super::uris_and_positions::Scratch::new("session");
        let root = scratch.0.join("my code");
        let bin = scratch.0.join("bin");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let server = bin.join("fake-lsp");
        std::fs::write(&server, FAKE_SERVER).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();

        let source = "fn target() {}\n\nfn main() {\n    a.run();\n    b.run();\n}\n";
        std::fs::write(root.join("main.rs"), source).unwrap();
        let log = scratch.0.join("positions.log");
        let answer = file_uri(&root.canonicalize().unwrap().join("main.rs")).unwrap();
        assert!(answer.contains("my%20code"), "{answer}");

        let extraction = devmap_extract::extract_file("main.rs", source);
        let extractions = [extraction];
        let mut resolver = crate::resolver::Resolver::new();
        resolver.index_extractions(&extractions);
        let mut resolution = resolver.resolve_all(&extractions).unwrap();
        let runs: Vec<&UnresolvedReference> = resolution
            .unresolved
            .iter()
            .filter(|row| row.callee_name == "run")
            .collect();
        assert_eq!(runs.len(), 2, "{:?}", resolution.unresolved);

        let args: &'static [&'static str] = Box::leak(
            vec![
                Box::leak(log.display().to_string().into_boxed_str()) as &str,
                Box::leak(answer.into_boxed_str()) as &str,
            ]
            .into_boxed_slice(),
        );
        let spec = LspServerSpec {
            binary: "fake-lsp",
            args,
            extensions: &[".rs"],
        };
        let sources = BTreeMap::from([("main.rs".to_string(), source.to_string())]);
        let report = enrich_with_servers(
            &[spec],
            Some(bin.as_os_str()),
            &root,
            &extractions,
            &sources,
            &mut resolution,
            &AtomicBool::new(false),
        );

        let status = &report.servers[0];
        assert!(status.ran, "{:?}", report.status_lines());
        assert_eq!(status.locations_undecodable, 0, "{status:?}");
        assert_eq!(status.locations_outside_repo, 0, "{status:?}");
        let asked: BTreeSet<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        // `a.run` is line 3, `b.run` line 4; `run` is at character 6 on both.
        for expected in ["3:6", "4:6"] {
            assert!(asked.contains(expected), "{expected} not asked: {asked:?}");
        }
        assert!(
            !resolution
                .unresolved
                .iter()
                .any(|row| row.callee_name == "run"),
            "both run sites should have left the ledger: {:?}",
            resolution.unresolved
        );
        let lsp_edges: Vec<&ResolvedEdge> = resolution
            .edges
            .iter()
            .filter(|edge| {
                edge.details
                    .as_deref()
                    .is_some_and(|details| details.starts_with("lsp:"))
            })
            .collect();
        assert!(
            lsp_edges.iter().any(
                |edge| edge.target_file == "main.rs" && edge.target_symbol == "main.rs::target"
            ),
            "{lsp_edges:?}"
        );
    }
}

/// The session API a dev-only labeller drives (`rust/tools/rustlabel`). Every
/// case here is a fake server in `sh`, so none needs a language server.
#[cfg(all(test, unix))]
mod labelling_session {
    use super::*;

    fn leak(text: String) -> &'static str {
        Box::leak(text.into_boxed_str())
    }

    fn sh_spec(script: &str) -> LspServerSpec {
        LspServerSpec {
            binary: "sh",
            args: Box::leak(vec!["-c", leak(script.to_string())].into_boxed_slice()),
            extensions: &[".rs"],
        }
    }

    /// Answers `initialize`, then reports the two `experimental/serverStatus`
    /// states a loading server goes through, then reads forever.
    fn status_script(final_state: Option<&str>) -> String {
        let last = final_state.map_or(String::new(), |state| {
            format!("\"$(printf '%s' '{state}')\"")
        });
        format!(
            r#"
init='{{"jsonrpc":"2.0","id":1,"result":{{"serverInfo":{{"name":"fake","version":"1"}}}}}}'
busy='{{"jsonrpc":"2.0","method":"experimental/serverStatus","params":{{"health":"ok","quiescent":false,"message":"loading"}}}}'
for body in "$init" "$busy" {last}; do
  printf 'Content-Length: %s\r\n\r\n%s' "${{#body}}" "$body"
done
cat > /dev/null
"#
        )
    }

    const QUIESCENT: &str = r#"{"jsonrpc":"2.0","method":"experimental/serverStatus","params":{"health":"warning","quiescent":true,"message":"proc macros off"}}"#;

    /// A server that reads everything and never answers: the session's own
    /// per-request budget, not the build pass's eight seconds, must end it.
    #[test]
    fn a_session_request_budget_shorter_than_the_default_ends_a_silent_server() {
        let options = LspSessionOptions {
            request_budget: Duration::from_millis(300),
            ..LspSessionOptions::default()
        };
        let started = Instant::now();
        let result = LspSession::start(
            &sh_spec("cat > /dev/null"),
            &subprocess::Resolved::as_given("sh"),
            &std::env::temp_dir(),
            started + Duration::from_secs(60),
            &options,
        );
        assert!(
            matches!(result, Err(LspDidNotRun::TimedOut)),
            "got {:?}",
            result.err()
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "took {:?} against a 300ms request budget",
            started.elapsed()
        );
    }

    /// `experimental/serverStatus` with `quiescent: true` is how rust-analyzer
    /// says it has finished loading; a definition asked before it is a guess.
    #[test]
    fn a_session_waits_for_the_server_to_report_quiescence() {
        let options = LspSessionOptions {
            server_status: true,
            ..LspSessionOptions::default()
        };
        let mut session = LspSession::start(
            &sh_spec(&status_script(Some(QUIESCENT))),
            &subprocess::Resolved::as_given("sh"),
            &std::env::temp_dir(),
            Instant::now() + Duration::from_secs(10),
            &options,
        )
        .unwrap_or_else(|e| panic!("initialize was answered: {e:?}"));
        assert_eq!(session.server_version(), Some("fake 1"));
        let status = session
            .wait_quiescent(Instant::now() + Duration::from_secs(5))
            .unwrap();
        assert_eq!(status.health, "warning");
        assert_eq!(status.message.as_deref(), Some("proc macros off"));
        session.shutdown();
        assert!(!session.is_usable());
    }

    /// A server that announces `quiescent: false` and never `true` is a load
    /// that did not finish; the wait must say so at its own deadline.
    #[test]
    fn waiting_for_quiescence_is_bounded() {
        let mut session = LspSession::start(
            &sh_spec(&status_script(None)),
            &subprocess::Resolved::as_given("sh"),
            &std::env::temp_dir(),
            Instant::now() + Duration::from_secs(10),
            &LspSessionOptions {
                server_status: true,
                ..LspSessionOptions::default()
            },
        )
        .unwrap();
        let started = Instant::now();
        let result = session.wait_quiescent(started + Duration::from_millis(400));
        assert!(
            matches!(result, Err(LspDidNotRun::TimedOut)),
            "got {result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(!session.is_usable(), "a timed-out session is killed");
    }

    /// Definition and implementation are separate questions with separate
    /// answers, and a location outside the repository is counted, not lost.
    #[test]
    fn a_session_asks_definition_and_implementation_and_counts_outside_locations() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = super::uris_and_positions::Scratch::new("labelling");
        let root = scratch.0.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let server = scratch.0.join("fake-lsp");
        std::fs::write(&server, super::session_bounds::FAKE_SERVER).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();
        let source = "fn a() {}\nfn b() { a(); }\n";
        std::fs::write(root.join("main.rs"), source).unwrap();
        let log = scratch.0.join("asked.log");
        let inside = file_uri(&root.canonicalize().unwrap().join("main.rs")).unwrap();
        let spec = LspServerSpec {
            binary: "fake-lsp",
            args: Box::leak(vec![leak(log.display().to_string()), leak(inside)].into_boxed_slice()),
            extensions: &[".rs"],
        };
        let mut session = LspSession::start(
            &spec,
            &subprocess::Resolved::as_given(&server),
            &root,
            Instant::now() + Duration::from_secs(20),
            &LspSessionOptions::default(),
        )
        .unwrap_or_else(|e| panic!("initialize was answered: {e:?}"));

        let definition = session
            .query(LspQuery::Definition, "main.rs", source, 1, 11)
            .unwrap();
        assert_eq!(
            definition.locations,
            vec![LspLocation {
                file: "main.rs".into(),
                line: 0,
                character: 3
            }]
        );
        assert_eq!((definition.undecodable, definition.outside_repo), (0, 0));

        let implementation = session
            .query(LspQuery::Implementation, "main.rs", source, 0, 3)
            .unwrap();
        assert_eq!(implementation.locations.len(), 1, "{implementation:?}");
        assert_eq!(implementation.outside_repo, 1, "{implementation:?}");

        // The fake server has nothing to say about declarations: the request
        // is sent and answered `null`, which is an empty answer, not an error.
        let declaration = session
            .query(LspQuery::Declaration, "main.rs", source, 0, 3)
            .unwrap();
        assert_eq!(declaration, LspAnswer::default());
        session.shutdown();
    }
}

#[cfg(test)]
mod rust_enrichment {
    use super::*;

    #[test]
    fn discover_cargo_workspaces_finds_root_or_nested_and_skips_ignored_dirs() {
        let scratch = super::uris_and_positions::Scratch::new("cargo-ws");
        let root = scratch.0.join("polyglot");
        std::fs::create_dir_all(root.join("rust/crate_a")).unwrap();
        std::fs::create_dir_all(root.join("vendor/third_party")).unwrap();
        std::fs::create_dir_all(root.join("testdata/fixture")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::write(root.join("rust/Cargo.toml"), "[workspace]\n").unwrap();
        std::fs::write(root.join("rust/crate_a/Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(root.join("vendor/third_party/Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(root.join("testdata/fixture/Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(root.join("target/debug/Cargo.toml"), "[package]\n").unwrap();

        let nested = discover_cargo_workspaces(&root);
        assert_eq!(nested, vec![root.join("rust/Cargo.toml")]);

        // Once a root Cargo.toml exists, it takes precedence.
        std::fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        let top = discover_cargo_workspaces(&root);
        assert_eq!(top, vec![root.join("Cargo.toml")]);
    }

    #[test]
    fn site_priority_ranks_unattributed_and_module_path_first_and_skips_builtins() {
        let make = |class: UnresolvedClass| UnresolvedReference {
            source_file: "src/lib.rs".into(),
            source_symbol: "src/lib.rs::f".into(),
            callee_name: "call".into(),
            kind: UnresolvedKind::Call,
            resolution: std::sync::Arc::new(Resolution::Unresolved {
                reason: String::new(),
            }),
            class,
            receiver: None,
            site: None,
        };
        assert_eq!(site_priority(&make(UnresolvedClass::Builtin)), None);
        assert_eq!(
            site_priority(&make(UnresolvedClass::HostGlobal {
                environment: "web".into()
            })),
            None
        );
        assert_eq!(site_priority(&make(UnresolvedClass::LocalBinding)), None);
        assert_eq!(
            site_priority(&make(UnresolvedClass::UninferredReceiver)),
            Some(0)
        );
        assert_eq!(site_priority(&make(UnresolvedClass::ModulePath)), Some(0));
        assert_eq!(site_priority(&make(UnresolvedClass::Unresolved)), Some(0));
        assert_eq!(
            site_priority(&make(UnresolvedClass::UnresolvedMember)),
            Some(0)
        );
        assert_eq!(
            site_priority(&make(UnresolvedClass::External {
                module: "dep".into()
            })),
            Some(1)
        );
        assert_eq!(site_priority(&make(UnresolvedClass::NoNamesake)), Some(2));
    }

    #[test]
    fn site_priority_ranks_module_path_call_and_type_above_name() {
        let make = |kind: UnresolvedKind, reason: &str| UnresolvedReference {
            source_file: "src/lib.rs".into(),
            source_symbol: "src/lib.rs::f".into(),
            callee_name: "target".into(),
            kind,
            resolution: std::sync::Arc::new(Resolution::Unresolved {
                reason: reason.into(),
            }),
            class: UnresolvedClass::ModulePath,
            receiver: Some("crate::mod_a".into()),
            site: None,
        };
        let call_prio = site_priority(&make(UnresolvedKind::Call, ""));
        let type_prio = site_priority(&make(
            UnresolvedKind::Reference,
            "no resolution rung matched Type reference \"Foo\" in src/lib.rs family Rust",
        ));
        let name_prio = site_priority(&make(
            UnresolvedKind::Reference,
            "no resolution rung matched Name reference \"BAR\" in src/lib.rs family Rust",
        ));
        assert_eq!(call_prio, Some(0));
        assert_eq!(type_prio, Some(0));
        assert!(
            name_prio > call_prio,
            "ModulePath Call ({call_prio:?}) must outrank ModulePath Name ({name_prio:?})"
        );
        assert!(
            name_prio > type_prio,
            "ModulePath Type ({type_prio:?}) must outrank ModulePath Name ({name_prio:?})"
        );
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn workspace_load_error_skips_enrichment_and_preserves_static_graph() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = super::uris_and_positions::Scratch::new("ra-load-err");
        let root = scratch.0.join("repo");
        let bin = scratch.0.join("bin");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&bin).unwrap();

        let script = r#"#!/bin/sh
init='{"jsonrpc":"2.0","id":1,"result":{"serverInfo":{"name":"rust-analyzer","version":"test-1"}}}'
err='{"jsonrpc":"2.0","method":"experimental/serverStatus","params":{"health":"error","quiescent":true,"message":"cargo metadata failed"}}'
for body in "$init" "$err"; do
  printf 'Content-Length: %s\r\n\r\n%s' "${#body}" "$body"
done
cat > /dev/null
"#;
        let server = bin.join("rust-analyzer");
        std::fs::write(&server, script).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();

        let source = "fn local_ok() {}\nfn main() { local_ok(); a.run(); }\n";
        std::fs::write(root.join("main.rs"), source).unwrap();
        let extractions = [devmap_extract::extract_file("main.rs", source)];
        let mut resolver = crate::resolver::Resolver::new();
        resolver.index_extractions(&extractions);
        let mut resolution = resolver.resolve_all(&extractions).unwrap();
        let static_edge_keys: Vec<(String, String)> = resolution
            .edges
            .iter()
            .map(|e| (e.source_symbol.clone(), e.target_symbol.clone()))
            .collect();
        let static_unresolved = resolution.unresolved.len();

        let sources = BTreeMap::from([("main.rs".to_string(), source.to_string())]);
        let report = enrich_with_servers_configured(
            &[LSP_SERVERS[0]],
            Some(bin.as_os_str()),
            &root,
            &extractions,
            &sources,
            &mut resolution,
            &LspEnrichmentConfig::default(),
            &AtomicBool::new(false),
        );

        assert_eq!(report.edges_added, 0);
        let after_edge_keys: Vec<(String, String)> = resolution
            .edges
            .iter()
            .map(|e| (e.source_symbol.clone(), e.target_symbol.clone()))
            .collect();
        assert_eq!(after_edge_keys, static_edge_keys);
        assert_eq!(resolution.unresolved.len(), static_unresolved);
        let status = &report.servers[0];
        assert!(!status.ran);
        assert!(
            matches!(
                &status.did_not_run,
                Some(LspDidNotRun::WorkspaceLoadFailed(msg)) if msg.contains("cargo metadata failed")
            ),
            "{status:?}"
        );
        let lines = report.status_lines().join("\n");
        assert!(lines.contains("workspace_load_failed"), "{lines}");
        assert!(lines.contains("cargo metadata failed"), "{lines}");
    }

    #[cfg(all(feature = "parse", target_os = "linux"))]
    #[test]
    fn memory_cap_kills_server_and_reports_memory_limit_exceeded() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = super::uris_and_positions::Scratch::new("ra-mem-cap");
        let root = scratch.0.join("repo");
        let bin = scratch.0.join("bin");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&bin).unwrap();

        let server = bin.join("fake-lsp");
        std::fs::write(&server, super::session_bounds::FAKE_SERVER).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();

        let source = "fn main() { a.run(); }\n";
        std::fs::write(root.join("main.rs"), source).unwrap();
        let extractions = [devmap_extract::extract_file("main.rs", source)];
        let mut resolver = crate::resolver::Resolver::new();
        resolver.index_extractions(&extractions);
        let mut resolution = resolver.resolve_all(&extractions).unwrap();

        let log = scratch.0.join("positions.log");
        let answer = file_uri(&root.canonicalize().unwrap().join("main.rs")).unwrap();
        let args: &'static [&'static str] = Box::leak(
            vec![
                Box::leak(log.display().to_string().into_boxed_str()) as &str,
                Box::leak(answer.into_boxed_str()) as &str,
            ]
            .into_boxed_slice(),
        );
        let spec = LspServerSpec {
            binary: "fake-lsp",
            args,
            extensions: &[".rs"],
        };
        let config = LspEnrichmentConfig {
            memory_cap_bytes: Some(1),
            ..LspEnrichmentConfig::default()
        };
        let sources = BTreeMap::from([("main.rs".to_string(), source.to_string())]);
        let report = enrich_with_servers_configured(
            &[spec],
            Some(bin.as_os_str()),
            &root,
            &extractions,
            &sources,
            &mut resolution,
            &config,
            &AtomicBool::new(false),
        );

        let status = &report.servers[0];
        assert!(!status.ran);
        assert!(
            matches!(
                status.did_not_run,
                Some(LspDidNotRun::MemoryLimitExceeded {
                    limit_bytes: 1,
                    observed_bytes
                }) if observed_bytes > 1
            ),
            "{status:?}"
        );
        let lines = report.status_lines().join("\n");
        assert!(lines.contains("memory_limit_exceeded"), "{lines}");
    }

    #[cfg(all(feature = "parse", unix))]
    #[test]
    fn transient_json_rpc_error_retries_and_recovers_without_aborting() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = super::uris_and_positions::Scratch::new("ra-retry");
        let root = scratch.0.join("repo");
        let bin = scratch.0.join("bin");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&bin).unwrap();

        let source = "fn target() {}\nfn main() { a.run(); }\n";
        std::fs::write(root.join("main.rs"), source).unwrap();
        let answer = file_uri(&root.canonicalize().unwrap().join("main.rs")).unwrap();

        // Fails the first definition request with ContentModified (-32801),
        // succeeds on the retry.
        let script = format!(
            r#"#!/bin/sh
answer='{answer}'
count=0
while :; do
  len=""
  while IFS= read -r line; do
    line=$(printf '%s' "$line" | tr -d '\r')
    [ -z "$line" ] && break
    case "$line" in
      Content-Length:*) len=$(printf '%s' "${{line#Content-Length:}}" | tr -d ' ') ;;
    esac
  done
  [ -z "$len" ] && exit 0
  body=$(dd bs=1 count="$len" 2>/dev/null)
  case "$body" in
    *'"method":"exit"'*) exit 0 ;;
  esac
  id=$(printf '%s' "$body" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$body" in
    *'"method":"textDocument/definition"'*)
      count=$((count + 1))
      if [ "$count" -eq 1 ]; then
        resp='{{"jsonrpc":"2.0","id":'"$id"',"error":{{"code":-32801,"message":"content modified"}}}}'
      else
        resp='{{"jsonrpc":"2.0","id":'"$id"',"result":[{{"uri":"'"$answer"'","range":{{"start":{{"line":0,"character":3}},"end":{{"line":0,"character":9}}}}}}]}}'
      fi ;;
    *) resp='{{"jsonrpc":"2.0","id":'"$id"',"result":null}}' ;;
  esac
  printf 'Content-Length: %s\r\n\r\n%s' "$(printf '%s' "$resp" | wc -c | tr -d ' ')" "$resp"
done
"#
        );
        let server = bin.join("retry-lsp");
        std::fs::write(&server, script).unwrap();
        std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755)).unwrap();

        let extractions = [devmap_extract::extract_file("main.rs", source)];
        let mut resolver = crate::resolver::Resolver::new();
        resolver.index_extractions(&extractions);
        let mut resolution = resolver.resolve_all(&extractions).unwrap();

        let spec = LspServerSpec {
            binary: "retry-lsp",
            args: &[],
            extensions: &[".rs"],
        };
        let sources = BTreeMap::from([("main.rs".to_string(), source.to_string())]);
        let report = enrich_with_servers_configured(
            &[spec],
            Some(bin.as_os_str()),
            &root,
            &extractions,
            &sources,
            &mut resolution,
            &LspEnrichmentConfig::default(),
            &AtomicBool::new(false),
        );

        assert!(report.servers[0].ran, "{:?}", report.status_lines());
        assert_eq!(report.edges_added, 1);
    }
}

#[cfg(test)]
mod polyglot_coverage_tests {
    use super::*;

    #[test]
    fn lsp_servers_covers_all_ten_major_ecosystems() {
        let binaries: Vec<&str> = LSP_SERVERS.iter().map(|s| s.binary).collect();
        assert_eq!(
            binaries,
            vec![
                "rust-analyzer",
                "gopls",
                "pyright",
                "typescript-language-server",
                "clangd",
                "jdtls",
                "kotlin-language-server",
                "csharp-ls",
                "ruby-lsp",
                "sourcekit-lsp",
            ]
        );

        let sample_paths = [
            ("src/lib.rs", "rust-analyzer"),
            ("pkg/main.go", "gopls"),
            ("app/mod.py", "pyright"),
            ("app/types.pyi", "pyright"),
            ("web/index.ts", "typescript-language-server"),
            ("web/App.tsx", "typescript-language-server"),
            ("web/util.mjs", "typescript-language-server"),
            ("native/core.c", "clangd"),
            ("native/core.h", "clangd"),
            ("native/engine.cpp", "clangd"),
            ("native/engine.cc", "clangd"),
            ("native/engine.cxx", "clangd"),
            ("native/engine.C", "clangd"),
            ("native/engine.hpp", "clangd"),
            ("native/bridge.m", "clangd"),
            ("native/bridge.mm", "clangd"),
            ("native/shader.metal", "clangd"),
            ("native/kernel.cu", "clangd"),
            ("native/kernel.cuh", "clangd"),
            ("jvm/App.java", "jdtls"),
            ("jvm/App.kt", "kotlin-language-server"),
            ("jvm/build.kts", "kotlin-language-server"),
            ("dotnet/Program.cs", "csharp-ls"),
            ("ruby/app.rb", "ruby-lsp"),
            ("ruby/Rakefile.rake", "ruby-lsp"),
            ("ios/App.swift", "sourcekit-lsp"),
        ];
        for (path, expected_binary) in sample_paths {
            let matched = LSP_SERVERS
                .iter()
                .find(|spec| spec.covers_path(path))
                .map(|spec| spec.binary);
            assert_eq!(
                matched,
                Some(expected_binary),
                "expected {path} to match {expected_binary}"
            );
        }
    }

    #[test]
    fn language_id_for_maps_all_ten_ecosystems_accurately() {
        let cases = [
            ("src/lib.rs", "rust"),
            ("cmd/main.go", "go"),
            ("app/run.py", "python"),
            ("app/stub.pyi", "python"),
            ("web/App.tsx", "typescriptreact"),
            ("web/App.jsx", "javascriptreact"),
            ("web/index.ts", "typescript"),
            ("web/index.mts", "typescript"),
            ("web/index.cts", "typescript"),
            ("web/index.js", "javascript"),
            ("web/index.mjs", "javascript"),
            ("web/index.cjs", "javascript"),
            ("native/a.c", "c"),
            ("native/a.h", "c"),
            ("native/a.C", "cpp"),
            ("native/a.cc", "cpp"),
            ("native/a.cpp", "cpp"),
            ("native/a.cxx", "cpp"),
            ("native/a.hh", "cpp"),
            ("native/a.hpp", "cpp"),
            ("native/a.hxx", "cpp"),
            ("native/a.metal", "cpp"),
            ("native/a.m", "objective-c"),
            ("native/a.mm", "objective-cpp"),
            ("native/a.cu", "cuda-cpp"),
            ("native/a.cuh", "cuda-cpp"),
            ("jvm/Main.java", "java"),
            ("jvm/Main.kt", "kotlin"),
            ("jvm/Build.kts", "kotlin"),
            ("dotnet/App.cs", "csharp"),
            ("ruby/app.rb", "ruby"),
            ("ruby/tasks.rake", "ruby"),
            ("ios/App.swift", "swift"),
        ];
        for (path, expected) in cases {
            assert_eq!(language_id_for(path), expected, "for {path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn resolve_server_binary_uses_fallback_on_missing_and_refuses_in_repo() {
        use std::os::unix::fs::PermissionsExt;

        let scratch = super::uris_and_positions::Scratch::new("lsp-fallback");
        let repo = scratch.0.join("repo");
        let external_bin = scratch.0.join("external-bin");
        let empty_bin = scratch.0.join("empty-bin");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&external_bin).unwrap();
        std::fs::create_dir_all(&empty_bin).unwrap();

        let write_exec = |path: &Path| {
            std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };

        let csharp_spec = LSP_SERVERS
            .iter()
            .copied()
            .find(|s| s.binary == "csharp-ls")
            .unwrap();
        let ruby_spec = LSP_SERVERS
            .iter()
            .copied()
            .find(|s| s.binary == "ruby-lsp")
            .unwrap();

        // Missing primary + missing fallback -> MissingBinary on primary.
        let err =
            resolve_server_binary(csharp_spec, Some(empty_bin.as_os_str()), &repo).unwrap_err();
        assert_eq!(err, ("csharp-ls", LspDidNotRun::MissingBinary));

        // Missing primary + present fallback -> selects fallback with its args.
        write_exec(&external_bin.join("omnisharp"));
        write_exec(&external_bin.join("solargraph"));
        let (eff_cs, _) =
            resolve_server_binary(csharp_spec, Some(external_bin.as_os_str()), &repo).unwrap();
        assert_eq!(eff_cs.binary, "omnisharp");
        assert_eq!(eff_cs.args, &["-lsp"]);

        let (eff_rb, _) =
            resolve_server_binary(ruby_spec, Some(external_bin.as_os_str()), &repo).unwrap();
        assert_eq!(eff_rb.binary, "solargraph");
        assert_eq!(eff_rb.args, &["stdio"]);

        // Refused primary inside repo must fail closed and NOT fall back to omnisharp.
        write_exec(&repo.join("csharp-ls"));
        let combined_path = std::env::join_paths([repo.as_path(), external_bin.as_path()]).unwrap();
        let refused =
            resolve_server_binary(csharp_spec, Some(combined_path.as_os_str()), &repo).unwrap_err();
        assert_eq!(refused.0, "csharp-ls");
        assert!(
            matches!(refused.1, LspDidNotRun::RefusedBinary(_)),
            "in-repo primary must fail closed with RefusedBinary, got: {:?}",
            refused.1
        );
    }

    #[test]
    fn enrich_reports_all_ten_ecosystems_and_explicit_skipped_languages() {
        let scratch = super::uris_and_positions::Scratch::new("lsp-skipped-langs");
        let repo = scratch.0.join("repo");
        let empty_bin = scratch.0.join("empty-bin");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&empty_bin).unwrap();

        let make_unresolved = |file: &str| UnresolvedReference {
            source_file: file.to_string(),
            source_symbol: format!("{file}::f"),
            callee_name: "target".to_string(),
            kind: UnresolvedKind::Call,
            resolution: Arc::new(Resolution::Unresolved {
                reason: "unresolved".into(),
            }),
            class: UnresolvedClass::UninferredReceiver,
            receiver: Some("x".into()),
            site: None,
        };

        let mut resolution = ResolutionResult {
            edges: Vec::new(),
            receiver_types: BTreeMap::new(),
            reexport_chains: BTreeMap::new(),
            unresolved: vec![
                make_unresolved("a.rs"),
                make_unresolved("a.go"),
                make_unresolved("a.py"),
                make_unresolved("a.ts"),
                make_unresolved("a.cpp"),
                make_unresolved("A.java"),
                make_unresolved("A.kt"),
                make_unresolved("A.cs"),
                make_unresolved("a.rb"),
                make_unresolved("A.swift"),
                // Uncovered modeled languages: should appear in skipped_languages.
                make_unresolved("a.php"),
                make_unresolved("b.php"),
                make_unresolved("a.lua"),
            ],
        };

        let config = LspEnrichmentConfig {
            path_override: Some(empty_bin.into_os_string()),
            ..LspEnrichmentConfig::default()
        };
        let outcome = enrich_with_language_servers_with_reuse(
            &repo,
            &[],
            &BTreeMap::new(),
            &mut resolution,
            &config,
            &BTreeSet::new(),
            &AtomicBool::new(false),
        );
        let report = outcome.report;

        // All 10 covered ecosystems report missing_binary.
        assert_eq!(report.servers.len(), 10);
        for server in &report.servers {
            assert_eq!(
                server.did_not_run,
                Some(LspDidNotRun::MissingBinary),
                "expected missing_binary for {}",
                server.binary
            );
            assert_eq!(server.files_considered, 1);
        }

        // Uncovered languages are explicitly reported instead of silently skipped.
        assert_eq!(
            report.skipped_languages,
            vec![
                LspSkippedLanguage {
                    language: "lua".into(),
                    files: 1,
                    sites: 1,
                },
                LspSkippedLanguage {
                    language: "php".into(),
                    files: 2,
                    sites: 2,
                },
            ]
        );
        let status = report.status_lines().join("\n");
        assert!(
            status.contains(
                "lsp: php skipped (no configured server) — 2 file(s), 2 unresolved site(s)"
            ),
            "expected php skipped line in status:\n{status}"
        );
        assert!(
            status.contains(
                "lsp: lua skipped (no configured server) — 1 file(s), 1 unresolved site(s)"
            ),
            "expected lua skipped line in status:\n{status}"
        );
    }
}
