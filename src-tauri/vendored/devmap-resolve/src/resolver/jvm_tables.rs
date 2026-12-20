//! The JVM declaration tables behind [`Resolver::resolve_name`]
//! (`docs/devmap/design/jvm-scope-import-model.md`, section 3.2, and
//! `docs/devmap/design/cstyle-import-using-lookup-rules.md`, §10.2–§10.3).
//!
//! Two tables, both built in `index_extractions`:
//!
//! - [`Resolver::jvm_decls`]: `package.Container.Chain.name` to every
//!   declaration of that name.
//! - [`Resolver::jvm_members`]: `(owning declaration, member name)` to the
//!   members of that name.
//!
//! **Labels are ledger entries, never verdicts.** A row whose placement rests
//! on a fact that can be wrong (a symbol after a parse error, a file that was
//! not parsed) carries a [`Doubt`] label so the unresolved-ledger can say why.
//! The label records; it does not decide.

use super::*;
use std::collections::HashMap;

/// A validated JVM package name: non-empty dotted segments, none empty.
///
/// The one way to spell the head of an FQN, so a headerless file's empty
/// package can never become a leading-dot key.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct Package(String);

impl Package {
    /// `None` for an empty name, an empty segment (`a..b`, `.a`, `a.`) or
    /// whitespace.
    pub fn new(raw: &str) -> Option<Package> {
        let unquoted;
        let raw = if raw.contains('`') {
            unquoted = raw.replace('`', "");
            unquoted.as_str()
        } else {
            raw
        };
        let valid = !raw.is_empty()
            && raw
                .split('.')
                .all(|segment| !segment.is_empty() && !segment.contains(char::is_whitespace));
        valid.then(|| Package(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The Java unnamed package: where a `.java` file with no `package` header
    /// lives. It has no spelling in source (an import cannot name it), so it
    /// gets one no real package can have; every FQN built from it still reads
    /// `<unnamed>.Name` and can never collide with an import's path.
    pub fn unnamed() -> Package {
        Package(UNNAMED_PACKAGE.to_string())
    }
}

/// See [`Package::unnamed`].
const UNNAMED_PACKAGE: &str = "<unnamed>";

/// One declaration's identity: the file and the container chain plus name,
/// rebuilt from spans (`Outer.A.Inner`, `Outer.A.Inner.f`). An extension
/// callable carries its receiver in angle brackets (`<Task>.toItem`).
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct DeclId {
    pub file: Arc<str>,
    pub path: Arc<str>,
}

/// Who owns a member: a declaration the index holds, or a type outside it.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Owner {
    Decl(DeclId),
    External(String),
}

/// Why a row's placement rests on a fact that can be wrong. A ledger note: it
/// never changes what the row binds to and is never a reason to abstain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Doubt {
    /// At or after the first parse-error range: the parent chain may be wrong.
    PartialParse,
    /// The file was not parsed (fallback, failed, skipped): the symbols were
    /// matched by pattern or are absent.
    UnparsedFile,
}

/// How a row's placement was established. [`Placement::Uncertain`] is a ledger
/// label, never a verdict: read it through [`JvmDecl::ledger_label`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Placement {
    Certain,
    Uncertain(Doubt),
}

/// A first row and the rest, so the common single-row key allocates no `Vec`.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct RowList {
    first: usize,
    rest: Vec<usize>,
}

impl RowList {
    fn new(first: usize) -> RowList {
        RowList {
            first,
            rest: Vec::new(),
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        std::iter::once(self.first).chain(self.rest.iter().copied())
    }
}

/// A fast multiplicative hasher (the one `rustc` uses) for the table maps.
#[derive(Default, Clone, Copy)]
pub(super) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::SEED);
    }
}

impl std::hash::Hasher for FxHasher {
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rest) = bytes.as_chunks::<8>();
        for chunk in chunks {
            self.add(u64::from_le_bytes(*chunk));
        }
        if !rest.is_empty() {
            let mut word = [0u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(word) ^ ((rest.len() as u64) << 56));
        }
    }

    fn write_u8(&mut self, byte: u8) {
        self.add(u64::from(byte));
    }

    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    fn finish(&self) -> u64 {
        self.hash
    }
}

pub(super) type FxBuild = std::hash::BuildHasherDefault<FxHasher>;
pub(super) type FxMap<K, V> = HashMap<K, V, FxBuild>;

/// Add `row` under `key`, keeping every row (nothing is dropped or ranked).
fn push_row<K: std::hash::Hash + Eq>(map: &mut FxMap<K, RowList>, key: K, row: usize) {
    match map.entry(key) {
        std::collections::hash_map::Entry::Occupied(mut slot) => slot.get_mut().rest.push(row),
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(RowList::new(row));
        }
    }
}

/// What the facts say about a callable's extension receiver.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Receiver {
    /// Not a callable, or a language without extensions: there is none.
    NotExtension,
    /// A receiver is visible.
    Last(String),
    /// No receiver is visible.
    Unseen,
}

/// A declaration the JVM tables hold.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JvmDecl {
    pub id: DeclId,
    /// The extractor's qualified name, the target of any edge to it. Not an
    /// identity: two declarations in different containers can share it.
    pub symbol: String,
    pub kind: SymbolKind,
    pub package: Package,
    /// Dotted names of the enclosing types, outermost first; empty at the top
    /// of a file. Meaningful only when [`Self::ledger_label`] is `None`.
    pub container: Arc<str>,
    pub(super) top_level: bool,
    /// Byte span of the declaration in its file.
    pub(super) span: (usize, usize),
    pub receiver: Receiver,
    pub(super) placement: Placement,
    /// A Kotlin top-level declaration the extractor marks not exported
    /// (`private`): visible only inside its own file.
    pub(super) private_to_file: bool,
    /// A Java member explicitly marked `private`: never inherited by a
    /// subclass (JLS 8.2), distinct from `protected` which is inherited.
    pub(super) private_member: bool,
    /// A Java `static` method declared on an `interface`: never inherited by
    /// implementing classes or subinterfaces (JLS 8.4.8.2; J-P02 / J-P02b).
    pub(super) interface_static_method: bool,
    /// For a type that names supertypes: the byte offset where its header (the
    /// supertype list and any supertype constructor call) ends, else 0. A name
    /// written at or before it is resolved outside the type's body.
    pub(super) header_end: usize,
    /// Declarations of this id in its file. More than one is a conditional
    /// twin (`expect`/`actual`, a duplicated class) for a type, and an
    /// overload set of one id for a callable.
    pub copies: u32,
}

impl JvmDecl {
    /// Declared directly in the file, not inside a type; `None` when the row
    /// carries a ledger label, because a broken parent chain makes a member look
    /// top-level.
    pub fn top_level(&self) -> Option<bool> {
        matches!(self.placement, Placement::Certain).then_some(self.top_level)
    }

    /// The ledger label of this row, if a fact doubts its placement.
    pub fn ledger_label(&self) -> Option<Doubt> {
        match self.placement {
            Placement::Certain => None,
            Placement::Uncertain(doubt) => Some(doubt),
        }
    }

    /// The enclosing type names, outermost first.
    pub fn container_segments(&self) -> Vec<&str> {
        if self.container.is_empty() {
            Vec::new()
        } else {
            self.container.split('.').collect()
        }
    }
}

pub(super) fn is_type_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Class
            | SymbolKind::Struct
            | SymbolKind::Enum
            | SymbolKind::Interface
            | SymbolKind::Trait
    )
}

fn is_callable_kind(kind: SymbolKind) -> bool {
    matches!(kind, SymbolKind::Function | SymbolKind::Method)
}

/// The prefix the extractor put before the bare name in a qualified name:
/// `Task` in `path::Task.f`, empty in `path::f`.
fn name_prefix<'a>(symbol: &'a ExtractedSymbol, file_path: &str) -> &'a str {
    let local = symbol
        .qualified_name
        .strip_prefix(file_path)
        .and_then(|rest| rest.strip_prefix("::"))
        .or_else(|| {
            symbol
                .qualified_name
                .rsplit_once("::")
                .map(|(_, local)| local)
        })
        .unwrap_or(symbol.qualified_name.as_str());
    local
        .strip_suffix(symbol.name.as_str())
        .map_or("", |head| head.strip_suffix('.').unwrap_or(head))
}

/// A function or class declared inside a callable: in neither table, but
/// visible by name from where it is declared to the end of that callable.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct LocalDecl {
    pub name: String,
    /// The extractor's qualified name, the target of an edge to it.
    pub symbol: String,
    pub is_type: bool,
    /// For a local class, its span: its members are in no table, so a name
    /// written inside it may be one of them.
    pub body: Option<(usize, usize)>,
    /// From the declaration to the end of its enclosing callable.
    pub visible: (usize, usize),
}

/// What a type's header names: its supertypes as `(spelling, byte offset)` and
/// where the header ends.
#[derive(Default)]
struct Heritage {
    supertypes: Vec<(String, usize)>,
    header_end: usize,
}

/// Whether `ext` is a Java extraction written without `TypeQualifier` facts
/// (either a pre-Track-B stored payload with `java_facts: None`, or a synthetic
/// old payload whose `TypeQualifier` references were rewritten back to `Type`).
fn is_pre_qualifier_java_payload(ext: &Extraction) -> bool {
    if ext.language != "java" {
        return false;
    }
    match ext.java_facts.as_ref() {
        None => true,
        Some(facts) => {
            !facts.qualified_types.is_empty()
                && !ext
                    .references
                    .iter()
                    .any(|reference| reference.kind == ReferenceKind::TypeQualifier)
        }
    }
}

/// For a pre-`TypeQualifier` Java payload, find every plain `Type` leaf
/// immediately preceded by another plain `Type` leaf at `prev.end + 1 == leaf.start`
/// (`p.Base`, `a.Repo`), returning sorted `(start_byte, end_byte)` spans of
/// those preceded leaves.
fn pre_qualifier_adjacent_type_leaves(ext: &Extraction) -> Vec<(usize, usize)> {
    let mut leaves: Vec<(usize, usize)> = ext
        .references
        .iter()
        .filter(|reference| {
            reference.kind == ReferenceKind::Type
                && reference
                    .span
                    .end_byte
                    .saturating_sub(reference.span.start_byte)
                    == reference.name.len()
        })
        .map(|reference| (reference.span.start_byte, reference.span.end_byte))
        .collect();
    if leaves.len() < 2 {
        return Vec::new();
    }
    leaves.sort_unstable();
    leaves.dedup();
    let mut adjacent = Vec::new();
    for pair in leaves.windows(2) {
        if pair[0].1 + 1 == pair[1].0 {
            adjacent.push(pair[1]);
        }
    }
    adjacent
}

/// Whether any span in `adjacent` (sorted) lies inside `region`.
pub(super) fn region_has_pre_qualifier_adjacent(
    adjacent: &[(usize, usize)],
    region: &Span,
) -> bool {
    let first = adjacent.partition_point(|&(start, _)| start < region.start_byte);
    adjacent[first..]
        .iter()
        .take_while(|&&(start, _)| start < region.end_byte)
        .any(|&(_, end)| end <= region.end_byte)
}

/// The supertypes each type names, by the declaring type's extractor name.
fn heritage_facts<'a>(
    ext: &'a Extraction,
    qualified: &[QualifiedType],
    pre_qualifier_adjacent: &[(usize, usize)],
) -> HashMap<&'a str, Heritage> {
    let mut heritage: HashMap<&str, Heritage> = HashMap::new();
    let mut java_types: HashMap<&str, Vec<&ExtractedSymbol>> = HashMap::new();
    if ext.language == "java" {
        for symbol in ext
            .symbols
            .iter()
            .filter(|symbol| is_type_kind(symbol.kind))
        {
            java_types
                .entry(symbol.name.as_str())
                .or_default()
                .push(symbol);
        }
    }
    for reference in &ext.references {
        if !matches!(
            reference.kind,
            ReferenceKind::Heritage | ReferenceKind::HeritageInterface
        ) {
            continue;
        }
        if let Some(declaring) = reference.enclosing_symbol.as_deref() {
            let declaring = java_types
                .get(
                    declaring
                        .rsplit("::")
                        .next()
                        .unwrap_or(declaring)
                        .rsplit('.')
                        .next()
                        .unwrap_or(declaring),
                )
                .and_then(|types| {
                    types
                        .iter()
                        .filter(|symbol| {
                            symbol.span.start_byte <= reference.span.start_byte
                                && reference.span.end_byte <= symbol.span.end_byte
                        })
                        .min_by_key(|symbol| symbol.span.end_byte - symbol.span.start_byte)
                })
                .map_or(declaring, |symbol| symbol.qualified_name.as_str());
            let entry = heritage.entry(declaring).or_default();
            // On a pre-`TypeQualifier` payload, a heritage span holding a
            // byte-adjacent plain `Type` leaf (`extends p.Base`) cannot prove
            // its qualifier: mark it opaque so inherited calls never walk a
            // same-package namesake (`q.Base`).
            let spelling = if !pre_qualifier_adjacent.is_empty()
                && region_has_pre_qualifier_adjacent(pre_qualifier_adjacent, &reference.span)
            {
                devmap_extract::model::OPAQUE_BASE
            } else {
                written_spelling(qualified, &reference.span, &reference.name)
                    .unwrap_or(reference.name.as_str())
            };
            entry
                .supertypes
                .push((spelling.to_string(), reference.span.start_byte));
            entry.header_end = entry.header_end.max(reference.span.end_byte);
        }
    }
    if heritage.is_empty() {
        return heritage;
    }
    let starts: HashMap<(&str, usize), ()> = heritage
        .iter()
        .flat_map(|(&declaring, entry)| {
            entry
                .supertypes
                .iter()
                .map(move |(_, start)| ((declaring, *start), ()))
        })
        .collect();
    for reference in &ext.references {
        if !matches!(
            reference.kind,
            ReferenceKind::Constructor | ReferenceKind::Call
        ) {
            continue;
        }
        let Some(declaring) = reference.enclosing_symbol.as_deref() else {
            continue;
        };
        if starts.contains_key(&(declaring, reference.span.start_byte)) {
            if let Some(entry) = heritage.get_mut(declaring) {
                entry.header_end = entry.header_end.max(reference.span.end_byte);
            }
        }
    }
    heritage
}

/// A segment of a Java type written with its qualifier: `(start, end, spelling)`,
/// spelled as written up to and including that segment (`p`, `p.Outer`,
/// `p.Outer.Inner`, `AAClass.BBClass`, `Range.Spans`). Sorted by start.
pub(super) type QualifiedType = (usize, usize, String);

/// The qualified spellings of a Java file's types.
///
/// Fresh extractions supply these directly from `Extraction::java_facts`
/// (collected from tree-sitter `scoped_type_identifier` AST nodes, handling
/// generic `AAClass<String>.BBClass` and annotated `Range.@Nullable Spans`
/// without relying on byte adjacency). Payloads without `java_facts` that
/// still carry `TypeQualifier` references fall back to the adjacency reader.
pub(super) fn qualified_types(ext: &Extraction) -> Vec<QualifiedType> {
    if ext.language != "java" {
        return Vec::new();
    }
    if is_pre_qualifier_java_payload(ext) {
        return Vec::new();
    }
    if let Some(facts) = ext.java_facts.as_ref() {
        if !facts.qualified_types.is_empty() {
            return facts
                .qualified_types
                .iter()
                .map(|entry| (entry.start_byte, entry.end_byte, entry.spelling.clone()))
                .collect();
        }
    }
    let mut qualifiers: Vec<(usize, usize, &str)> = ext
        .references
        .iter()
        .filter(|reference| reference.kind == ReferenceKind::TypeQualifier)
        .map(|reference| {
            (
                reference.span.start_byte,
                reference.span.end_byte,
                reference.name.as_str(),
            )
        })
        .collect();
    if qualifiers.is_empty() {
        return Vec::new();
    }
    qualifiers.sort_unstable();
    let mut found: Vec<QualifiedType> = Vec::new();
    for leaf in ext.references.iter().filter(|reference| {
        matches!(
            reference.kind,
            ReferenceKind::Type | ReferenceKind::TypeQualifier
        ) && reference.span.end_byte - reference.span.start_byte == reference.name.len()
    }) {
        let is_qualifier = leaf.kind == ReferenceKind::TypeQualifier;
        let mut parts: Vec<&str> = vec![leaf.name.as_str()];
        let mut at = leaf.span.start_byte;
        while parts.len() <= MAX_NESTING {
            let before = qualifiers.partition_point(|qualifier| qualifier.0 < at);
            match before.checked_sub(1).map(|index| qualifiers[index]) {
                Some((start, end, name)) if end + 1 == at => {
                    parts.push(name);
                    at = start;
                }
                _ => break,
            }
        }
        if parts.len() > 1 || is_qualifier {
            parts.reverse();
            found.push((leaf.span.start_byte, leaf.span.end_byte, parts.join(".")));
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

/// The spelling, as written, of the type named `name` inside `region`, when it
/// was written with a qualifier.
pub(super) fn written_spelling<'a>(
    qualified: &'a [QualifiedType],
    region: &Span,
    name: &str,
) -> Option<&'a str> {
    let first = qualified.partition_point(|entry| entry.0 < region.start_byte);
    qualified[first..]
        .iter()
        .take_while(|entry| entry.0 < region.end_byte)
        .find(|entry| entry.1 <= region.end_byte && entry.2.rsplit('.').next() == Some(name))
        .map(|entry| entry.2.as_str())
}

/// One open enclosing symbol during the sweep.
struct Frame<'a> {
    symbol: &'a ExtractedSymbol,
    /// Where members of this symbol live: its own chain plus name.
    path: Arc<str>,
    local: bool,
    row: Option<usize>,
    placement: Placement,
}

/// Nesting beyond this is not indexed.
const MAX_NESTING: usize = 64;

impl Resolver {
    /// Add one Kotlin/Java file's declarations to the two tables.
    pub(super) fn index_jvm_decls(&mut self, ext: &Extraction, package: &Package) {
        let first_error = match &ext.parse_outcome {
            ParseOutcome::Partial { error_ranges, .. } => {
                error_ranges.iter().map(|range| range.start_byte).min()
            }
            _ => None,
        };
        let file_doubt = |symbol: &ExtractedSymbol| -> Option<Doubt> {
            match &ext.parse_outcome {
                ParseOutcome::Clean => None,
                ParseOutcome::Partial { .. } => match first_error {
                    Some(first) if symbol.span.end_byte <= first => None,
                    _ => Some(Doubt::PartialParse),
                },
                _ => Some(Doubt::UnparsedFile),
            }
        };
        if !matches!(ext.parse_outcome, ParseOutcome::Clean) {
            self.jvm_unsure_packages
                .insert(package.as_str().to_string());
        }

        let file: Arc<str> = Arc::from(ext.file_path.as_str());
        let pre_qualifier = is_pre_qualifier_java_payload(ext);
        let pre_qualifier_adjacent = if pre_qualifier {
            self.jvm_pre_qualifier_files.insert(file.clone());
            pre_qualifier_adjacent_type_leaves(ext)
        } else {
            Vec::new()
        };
        if !pre_qualifier_adjacent.is_empty() {
            self.jvm_pre_qualifier_adjacent
                .insert(file.clone(), pre_qualifier_adjacent.clone());
        }

        let qualified = qualified_types(ext);
        let heritage = heritage_facts(ext, &qualified, &pre_qualifier_adjacent);

        let private_members: &[String] = ext
            .java_facts
            .as_ref()
            .filter(|_| !pre_qualifier)
            .map_or(&[], |facts| facts.private_members.as_slice());
        let interface_static_methods: &[String] = ext
            .java_facts
            .as_ref()
            .filter(|_| !pre_qualifier)
            .map_or(&[], |facts| facts.interface_static_methods.as_slice());

        if let Some(facts) = ext.java_facts.as_ref().filter(|_| !pre_qualifier) {
            self.jvm_files_with_java_facts.insert(file.clone());
            if !facts.type_parameters.is_empty() {
                self.jvm_type_params
                    .insert(file.clone(), facts.type_parameters.clone());
            }
            if !facts.constructor_type_spans.is_empty() {
                self.jvm_ctor_type_spans
                    .insert(file.clone(), facts.constructor_type_spans.clone());
            }
            if !facts.static_receiver_sites.is_empty() {
                self.jvm_static_receiver_sites
                    .insert(file.clone(), facts.static_receiver_sites.clone());
            }
        }

        let mut order: Vec<&ExtractedSymbol> = ext
            .symbols
            .iter()
            .filter(|symbol| symbol.kind != SymbolKind::File)
            .collect();
        let outermost_first = |a: &&ExtractedSymbol, b: &&ExtractedSymbol| {
            a.span
                .start_byte
                .cmp(&b.span.start_byte)
                .then(b.span.end_byte.cmp(&a.span.end_byte))
        };
        if !order
            .windows(2)
            .all(|pair| outermost_first(&pair[0], &pair[1]).is_le())
        {
            order.sort_by(outermost_first);
        }

        let empty: Arc<str> = Arc::from("");
        let mut scratch = String::new();
        let mut file_index: FxMap<Arc<str>, usize> = FxMap::default();
        if !self.jvm_known_packages.contains(package.as_str()) {
            self.jvm_known_packages.insert(package.as_str().to_string());
        }
        self.index_jvm_imports(ext, &file);
        if !qualified.is_empty() {
            self.jvm_qualified_types.insert(file.clone(), qualified);
        }
        let mut stack: Vec<Frame> = Vec::new();
        for symbol in order {
            while let Some(top) = stack.last() {
                let contains = top.symbol.span.start_byte <= symbol.span.start_byte
                    && symbol.span.end_byte <= top.symbol.span.end_byte
                    && (top.symbol.span.start_byte, top.symbol.span.end_byte)
                        != (symbol.span.start_byte, symbol.span.end_byte);
                if contains {
                    break;
                }
                stack.pop();
            }
            let too_deep = stack.len() > MAX_NESTING;
            if too_deep {
                self.jvm_unsure_packages
                    .insert(package.as_str().to_string());
            }
            let is_java_enum_constant_body = ext.language == "java"
                && stack.len() >= 2
                && stack.last().is_some_and(|parent| {
                    !parent.local && parent.symbol.kind == SymbolKind::Field && parent.row.is_some()
                })
                && stack[stack.len() - 2].symbol.kind == SymbolKind::Enum;
            let (container, owner_row, local, inherited) = match stack.last() {
                _ if too_deep => (empty.clone(), None, true, None),
                None => (empty.clone(), None, false, None),
                Some(parent) if parent.local => (empty.clone(), None, true, None),
                Some(parent) if is_type_kind(parent.symbol.kind) || is_java_enum_constant_body => {
                    if is_java_enum_constant_body {
                        if let Some(body_row) = parent.row {
                            let file_types = self.jvm_file_types.entry(file.clone()).or_default();
                            if !file_types.contains(&body_row) {
                                file_types.push(body_row);
                            }
                        }
                    }
                    let inherited = match parent.placement {
                        Placement::Uncertain(doubt) => Some(doubt),
                        Placement::Certain => None,
                    };
                    (parent.path.clone(), parent.row, false, inherited)
                }
                Some(_) => (empty.clone(), None, true, None),
            };

            let mut row = None;
            let mut placement = Placement::Certain;
            let mut path: Arc<str> = empty.clone();
            if local && !too_deep && (is_callable_kind(symbol.kind) || is_type_kind(symbol.kind)) {
                if let Some(callable) = stack
                    .last()
                    .filter(|frame| is_callable_kind(frame.symbol.kind))
                {
                    self.jvm_local_decls
                        .entry(file.clone())
                        .or_default()
                        .push(LocalDecl {
                            name: symbol.name.clone(),
                            symbol: symbol.qualified_name.clone(),
                            is_type: is_type_kind(symbol.kind),
                            body: is_type_kind(symbol.kind)
                                .then_some((symbol.span.start_byte, symbol.span.end_byte)),
                            visible: (symbol.span.start_byte, callable.symbol.span.end_byte),
                        });
                }
            }
            if !local {
                placement = match inherited.or_else(|| file_doubt(symbol)) {
                    Some(doubt) => Placement::Uncertain(doubt),
                    None => Placement::Certain,
                };
                let receiver = if ext.language == "kotlin" && is_callable_kind(symbol.kind) {
                    let prefix = name_prefix(symbol, &ext.file_path);
                    let own_type = stack
                        .last()
                        .filter(|parent| is_type_kind(parent.symbol.kind))
                        .map(|parent| parent.symbol.name.as_str());
                    if prefix.is_empty() || Some(prefix) == own_type {
                        Receiver::Unseen
                    } else {
                        Receiver::Last(prefix.to_string())
                    }
                } else {
                    Receiver::NotExtension
                };
                scratch.clear();
                if !container.is_empty() {
                    scratch.push_str(&container);
                    scratch.push('.');
                }
                if let Receiver::Last(receiver) = &receiver {
                    scratch.push('<');
                    scratch.push_str(receiver);
                    scratch.push_str(">.");
                }
                scratch.push_str(&symbol.name);
                path = Arc::from(scratch.as_str());
                let is_type = is_type_kind(symbol.kind);
                let mut found = file_index.get(&path).copied();
                if let Some(existing) = found {
                    let existing_is_type = is_type_kind(self.jvm_decl_rows[existing].kind);
                    if existing_is_type != is_type {
                        let callable_path: Arc<str> = Arc::from(format!("{path}()"));
                        if is_type {
                            file_index.remove(&path);
                            file_index.insert(callable_path.clone(), existing);
                            self.jvm_decl_rows[existing].id.path = callable_path;
                            found = None;
                        } else {
                            path = callable_path;
                            found = file_index.get(&path).copied();
                        }
                    }
                }
                let is_private_member = (ext.language == "java"
                    && private_members
                        .binary_search(&symbol.qualified_name)
                        .is_ok())
                    || (ext.language == "kotlin" && owner_row.is_some() && !symbol.is_exported);
                let is_interface_static = ext.language == "java"
                    && interface_static_methods
                        .binary_search(&symbol.qualified_name)
                        .is_ok();
                let index = match found {
                    Some(index) => {
                        let existing = &mut self.jvm_decl_rows[index];
                        existing.copies += 1;
                        if matches!(placement, Placement::Uncertain(_)) {
                            existing.placement = placement;
                        }
                        if !is_private_member {
                            existing.private_member = false;
                        }
                        if !is_interface_static {
                            existing.interface_static_method = false;
                        }
                        index
                    }
                    None => {
                        let index = self.jvm_decl_rows.len();
                        file_index.insert(path.clone(), index);
                        let fqn = if container.is_empty() {
                            format!("{}.{}", package.as_str(), symbol.name)
                        } else {
                            format!("{}.{container}.{}", package.as_str(), symbol.name)
                        };
                        let mut header_end = 0;
                        if is_type {
                            self.jvm_file_types
                                .entry(file.clone())
                                .or_default()
                                .push(index);
                            if let Some(named) = heritage.get(symbol.qualified_name.as_str()) {
                                self.jvm_heritage.insert(index, named.supertypes.clone());
                                header_end = named.header_end;
                            }
                        }
                        self.jvm_decl_rows.push(JvmDecl {
                            id: DeclId {
                                file: file.clone(),
                                path: path.clone(),
                            },
                            symbol: symbol.qualified_name.clone(),
                            kind: symbol.kind,
                            package: package.clone(),
                            container: container.clone(),
                            top_level: owner_row.is_none(),
                            span: (symbol.span.start_byte, symbol.span.end_byte),
                            receiver,
                            placement,
                            private_to_file: owner_row.is_none()
                                && !symbol.is_exported
                                && ext.language == "kotlin",
                            private_member: is_private_member,
                            interface_static_method: is_interface_static,
                            header_end,
                            copies: 1,
                        });
                        push_row(&mut self.jvm_decl_by_fqn, fqn, index);
                        if let Some(owner) = owner_row {
                            push_row(&mut self.jvm_members, (owner, symbol.name.clone()), index);
                        }
                        index
                    }
                };
                row = Some(index);
            }
            let member_path = if local { empty.clone() } else { path };
            stack.push(Frame {
                symbol,
                path: member_path,
                local,
                row,
                placement,
            });
        }

        // Anonymous subclasses (`new Base() { ... }`): register each anonymous
        // body as a synthetic lexical type scope carrying its supertype so bare
        // calls and member-type uses inside the body walk the superclass
        // hierarchy (FIX #5 and §10.3 anonymous-subclass recall). Never added
        // to `jvm_decl_by_fqn` so no import or external lookup can name it.
        if let Some(facts) = ext.java_facts.as_ref().filter(|_| !pre_qualifier) {
            for anon in &facts.anonymous_subclasses {
                let anon_path: Arc<str> = Arc::from(format!("<anon@{}>", anon.body_start));
                let index = self.jvm_decl_rows.len();
                file_index.insert(anon_path.clone(), index);
                self.jvm_file_types
                    .entry(file.clone())
                    .or_default()
                    .push(index);
                self.jvm_heritage
                    .insert(index, vec![(anon.supertype.clone(), anon.type_start)]);
                self.jvm_decl_rows.push(JvmDecl {
                    id: DeclId {
                        file: file.clone(),
                        path: anon_path,
                    },
                    symbol: format!("{}::<anon@{}>", ext.file_path, anon.body_start),
                    kind: SymbolKind::Class,
                    package: package.clone(),
                    container: empty.clone(),
                    top_level: false,
                    span: (anon.body_start, anon.body_end),
                    receiver: Receiver::NotExtension,
                    placement: Placement::Certain,
                    private_to_file: false,
                    private_member: false,
                    interface_static_method: false,
                    header_end: 0,
                    copies: 1,
                });
            }
        }

        self.jvm_decl_index.insert(file, file_index);
    }

    /// Empty every JVM table and the verdict memo, keeping their capacity.
    pub(super) fn clear_jvm_tables(&mut self) {
        self.jvm_decl_by_fqn.clear();
        self.jvm_members.clear();
        self.jvm_decl_rows.clear();
        self.jvm_decl_index.clear();
        self.jvm_unsure_packages.clear();
        self.jvm_file_types.clear();
        self.jvm_known_packages.clear();
        self.jvm_local_decls.clear();
        self.jvm_heritage.clear();
        self.jvm_qualified_types.clear();
        self.jvm_imports.clear();
        self.jvm_type_params.clear();
        self.jvm_ctor_type_spans.clear();
        self.jvm_pre_qualifier_files.clear();
        self.jvm_pre_qualifier_adjacent.clear();
        self.jvm_files_with_java_facts.clear();
        self.jvm_static_receiver_sites.clear();
        self.name_memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Whether `name` is declared as a Java type parameter in any enclosing
    /// class, interface, record, enum, constructor, or method scope containing
    /// `byte_offset`.
    pub(super) fn java_in_scope_type_parameter(
        &self,
        file: &str,
        byte_offset: usize,
        name: &str,
    ) -> bool {
        self.jvm_type_params.get(file).is_some_and(|params| {
            params.iter().any(|tp| {
                tp.name == name && tp.scope_start <= byte_offset && byte_offset < tp.scope_end
            })
        })
    }

    /// Whether `file` was extracted with fresh `JavaFacts` (capability marker).
    pub(super) fn file_has_java_facts(&self, file: &str) -> bool {
        self.jvm_files_with_java_facts.contains(file)
    }

    /// Whether `region` in a pre-`TypeQualifier` Java payload holds a plain
    /// `Type` leaf immediately preceded by another plain `Type` leaf
    /// (`p.Base` / `a.Repo`), requiring fail-closed abstention.
    pub(super) fn is_pre_qualifier_adjacent(&self, file: &str, region: &Span) -> bool {
        self.jvm_pre_qualifier_adjacent
            .get(file)
            .is_some_and(|adjacent| region_has_pre_qualifier_adjacent(adjacent, region))
    }

    /// Every JVM declaration spelled `fqn` (`package.Container.name`).
    pub fn jvm_decls(&self, fqn: &str) -> Vec<&JvmDecl> {
        deps::record_bucket(deps::whole_bucket_id(deps::TableId::JvmTables));
        self.jvm_decl_by_fqn.get(fqn).map_or_else(Vec::new, |rows| {
            rows.iter().map(|row| &self.jvm_decl_rows[row]).collect()
        })
    }

    /// The declaration with this identity.
    pub fn jvm_decl(&self, id: &DeclId) -> Option<&JvmDecl> {
        deps::record_bucket(deps::whole_bucket_id(deps::TableId::JvmTables));
        self.jvm_row_of(id).map(|row| &self.jvm_decl_rows[row])
    }

    /// The row of the declaration with this identity.
    pub(super) fn jvm_row_of(&self, id: &DeclId) -> Option<usize> {
        deps::record_bucket(deps::whole_bucket_id(deps::TableId::JvmTables));
        self.jvm_decl_index.get(&id.file)?.get(&id.path).copied()
    }

    /// The members named `name` that `owner` declares directly.
    pub fn jvm_members(&self, owner: &Owner, name: &str) -> Vec<&JvmDecl> {
        deps::record_bucket(deps::whole_bucket_id(deps::TableId::JvmTables));
        let Owner::Decl(id) = owner else {
            return Vec::new();
        };
        let Some(owner_row) = self.jvm_row_of(id) else {
            return Vec::new();
        };
        self.jvm_members
            .get(&(owner_row, name.to_string()))
            .map_or_else(Vec::new, |rows| {
                rows.iter().map(|row| &self.jvm_decl_rows[row]).collect()
            })
    }

    /// A package one of whose files was not cleanly parsed, or whose nesting
    /// passed the cap: it may declare names no row records.
    pub fn jvm_package_is_unsure(&self, package: &Package) -> bool {
        deps::record_bucket(deps::whole_bucket_id(deps::TableId::JvmTables));
        self.jvm_unsure_packages.contains(package.as_str())
    }
}
